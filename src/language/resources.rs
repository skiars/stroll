mod builtin;
mod config_lexer;
mod textmate_tokens;

use std::{
    collections::{HashMap, HashSet},
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::{Context as _, Result, ensure};
use gpui::SharedString;
use gpui_component::{
    highlighter::LanguageRegistry,
    input::{
        AutoClosingPair, BracketPair, IndentationRules, Rope, RopeExt, SyntaxContext,
        language_config::LanguageConfig,
    },
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::packs::{
    JSON_LIMIT, MAX_CONTRIBUTIONS, MAX_EXTENSIONS, RemoteLanguagePack, decode_jsonc as decode,
    normalize_relative, read_contained, read_local, relative,
};
use crate::repository::Repository;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Settings {
    language_extension_paths: Vec<PathBuf>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Manifest {
    contributes: Contributions,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Contributions {
    languages: Vec<Value>,
    grammars: Vec<Value>,
}

#[derive(Deserialize)]
pub(crate) struct Language {
    id: String,
    #[serde(default)]
    extensions: Vec<String>,
    #[serde(default)]
    filenames: Vec<String>,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default, rename = "firstLine")]
    first_line: Option<String>,
    configuration: Option<PathBuf>,
    #[serde(skip)]
    first_line_regex: Option<regex::Regex>,
    #[serde(skip)]
    editing: Option<LanguageConfig>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TextMateGrammar {
    language: Option<String>,
    scope_name: String,
    path: PathBuf,
    inject_to: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LanguageOption {
    pub id: String,
    pub label: SharedString,
    pub aliases: Vec<String>,
}

#[derive(Default)]
pub(crate) struct LanguageResources {
    languages: Vec<Language>,
    names: HashMap<String, SharedString>,
    source_languages: HashSet<String>,
    registered: Vec<SharedString>,
    code_languages: Option<gpui_component::text::CodeLanguages>,
    markdown_syntax: Option<SharedString>,
}

impl Drop for LanguageResources {
    fn drop(&mut self) {
        for name in &self.registered {
            LanguageRegistry::singleton().unregister(name);
        }
    }
}

impl LanguageResources {
    pub(crate) fn initialize(cx: &mut gpui::App) {
        builtin::install(cx);
    }

    pub(crate) fn builtin_for_path(path: &Path) -> Option<&'static str> {
        builtin::for_path(path)
    }

    pub(crate) fn for_file<'a>(repo: Option<&'a Repository>, path: &Path) -> &'a Self {
        if let Some(repo) = repo.filter(|_| !path.is_absolute()) {
            repo.language_resources()
        } else {
            Self::installed()
        }
    }

    pub(crate) fn installed() -> &'static Self {
        static INSTALLED: std::sync::OnceLock<LanguageResources> = std::sync::OnceLock::new();
        INSTALLED.get_or_init(|| Self::load(None))
    }

    pub(crate) fn load(repo: Option<&Repository>) -> Self {
        Self::load_with_home(repo, crate::language::language_home().as_deref())
    }

    pub(crate) fn load_with_home(repo: Option<&Repository>, home: Option<&Path>) -> Self {
        builtin::register_grammars();
        let mut result = Self::default();
        let mut textmate = TextMate::default();
        let settings_path = Path::new(".stroll.json");
        if let Some(repo) = repo.filter(|repo| repo.exists(settings_path)) {
            match read_repo(repo, settings_path, JSON_LIMIT)
                .and_then(|bytes| decode::<Settings>(&bytes))
            {
                Ok(settings) => {
                    for path in settings
                        .language_extension_paths
                        .into_iter()
                        .take(MAX_EXTENSIONS)
                    {
                        result.load_extension(&path, Some(repo), &mut textmate);
                    }
                }
                Err(error) => eprintln!("Could not read {settings_path:?}: {error:#}"),
            }
        }
        if let Some(ssh) = repo.and_then(|repo| repo.ssh.as_ref()) {
            match ssh.remote_language_packs() {
                Ok(Some(packs)) => {
                    for pack in packs.into_iter().take(MAX_EXTENSIONS) {
                        result.load_remote_pack(&pack, &mut textmate);
                    }
                }
                Ok(None) => {}
                Err(error) => eprintln!("Could not load remote language packs: {error:#}"),
            }
        }
        if let Some(home) = home
            && let Ok(entries) = std::fs::read_dir(home.join("language-packs"))
        {
            let mut paths: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
            paths.sort();
            for path in paths
                .into_iter()
                .filter(|path| path.is_dir())
                .take(MAX_EXTENSIONS)
            {
                result.load_extension(&path, None, &mut textmate);
            }
        }
        result.register_textmate(textmate);
        if !result.names.is_empty() {
            let mut names = std::collections::BTreeMap::new();
            for (name, key) in &result.names {
                names.insert(SharedString::from(name.clone()), key.clone());
            }
            for language in &result.languages {
                if let Some(key) = result.names.get(&language.id) {
                    for alias in &language.aliases {
                        names
                            .entry(SharedString::from(alias.clone()))
                            .or_insert_with(|| key.clone());
                    }
                }
            }
            for (name, grammar) in names.clone() {
                names.entry(name.to_lowercase().into()).or_insert(grammar);
            }
            let names = Arc::new(names);
            let syntax = result.register_key();
            LanguageRegistry::singleton().register_scoped_markdown(&syntax, names.clone());
            result.markdown_syntax = Some(syntax);
            result.code_languages = Some(names);
        }
        result
    }

    fn load_extension(&mut self, root: &Path, repo: Option<&Repository>, textmate: &mut TextMate) {
        let label = format!("{root:?}");
        self.load_extension_with(&label, textmate, |path, size| match repo {
            Some(repo) if repo.ssh.is_some() => {
                ensure!(relative(path), "Invalid extension resource path");
                ensure!(
                    relative(root),
                    "Remote extensions must be inside the worktree"
                );
                let path = root
                    .components()
                    .chain(path.components())
                    .filter_map(|part| match part {
                        Component::Normal(name) => Some(name),
                        _ => None,
                    })
                    .collect::<PathBuf>();
                read_repo(repo, &path, size)
            }
            _ => {
                let root = if let Some(repo) = repo {
                    repo.root.join(root)
                } else {
                    root.to_owned()
                };
                read_contained(&root, path, size)
            }
        });
    }

    fn load_remote_pack(&mut self, pack: &RemoteLanguagePack, textmate: &mut TextMate) {
        let label = format!("remote pack {:?}", pack.name);
        self.load_extension_with(&label, textmate, |path, size| {
            let key = normalize_relative(path)?;
            let bytes = if key == "package.json" {
                &pack.manifest.0
            } else {
                pack.files
                    .get(&key)
                    .with_context(|| format!("Missing remote extension resource {key:?}"))?
                    .0
                    .as_slice()
            };
            ensure!(bytes.len() <= size, "Language resource exceeds size limit");
            Ok(bytes.to_vec())
        });
    }

    fn load_extension_with(
        &mut self,
        label: &str,
        textmate: &mut TextMate,
        read: impl Fn(&Path, usize) -> Result<Vec<u8>>,
    ) {
        let manifest = read(Path::new("package.json"), JSON_LIMIT)
            .and_then(|bytes| decode::<Manifest>(&bytes));
        let contributions = match manifest {
            Ok(manifest) => manifest.contributes,
            Err(error) => {
                eprintln!("Could not load language extension {label}: {error:#}");
                return;
            }
        };

        for entry in contributions.languages.into_iter().take(MAX_CONTRIBUTIONS) {
            let language = (|| -> Result<_> {
                let mut language: Language = serde_json::from_value(entry)?;
                if let Some(pattern) = language
                    .first_line
                    .as_deref()
                    .filter(|pattern| pattern.len() <= 1000)
                {
                    language.first_line_regex = regex::Regex::new(pattern).ok();
                }
                if let Some(path) = &language.configuration {
                    let configuration = read(path, JSON_LIMIT)
                        .and_then(|bytes| decode::<EditorConfiguration>(&bytes))?;
                    language.editing = Some(configuration.into_config());
                }
                Ok(language)
            })();
            match language {
                Ok(language)
                    if valid_name(&language.id)
                        && language
                            .extensions
                            .iter()
                            .chain(&language.filenames)
                            .all(|name| valid_name(name)) =>
                {
                    self.languages.push(language);
                }
                Ok(_) => eprintln!("Invalid language contribution in {label}"),
                Err(error) => eprintln!("Could not load a language from {label}: {error:#}"),
            }
        }

        for entry in contributions.grammars.into_iter().take(MAX_CONTRIBUTIONS) {
            let result = (|| {
                let grammar: TextMateGrammar = serde_json::from_value(entry)?;
                ensure!(
                    grammar.inject_to.is_none(),
                    "TextMate grammar injections are unsupported"
                );
                ensure!(
                    grammar.path.extension().is_some_and(|ext| ext == "json"),
                    "Expected a JSON TextMate grammar"
                );
                let value = decode::<Value>(&read(&grammar.path, JSON_LIMIT)?)?;
                textmate.add(grammar, value)
            })();
            if let Err(error) = result {
                eprintln!("Could not load a TextMate grammar from {label}: {error:#}");
            }
        }
    }

    fn register_key(&mut self) -> SharedString {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let key: SharedString =
            format!("stroll-language-{}", NEXT.fetch_add(1, Ordering::Relaxed)).into();
        self.registered.push(key.clone());
        key
    }

    fn register_name(&mut self, language: &str) -> SharedString {
        let key = self.register_key();
        self.names.insert(language.to_owned(), key.clone());
        key
    }

    fn register_textmate(&mut self, mut textmate: TextMate) {
        if textmate.languages.is_empty() {
            return;
        }
        let palette = match init_textmate_registry(&mut textmate.registry) {
            Ok(palette) => palette,
            Err(error) => {
                eprintln!("Could not initialize TextMate scopes: {error}");
                return;
            }
        };
        let registry = Arc::new(textmate.registry);
        for (language, (name, is_source)) in textmate.languages {
            let key = self.register_name(&language);
            let tokenizer = textmate_tokens::Tokenizer {
                registry: registry.clone(),
                grammar: name,
                palette: palette.clone(),
            };
            LanguageRegistry::singleton().register_incremental_tokenizer(
                &key,
                Arc::new(move |source, previous, cancelled| {
                    tokenizer.tokenize(source, previous, cancelled)
                }),
            );
            if is_source {
                self.source_languages.insert(language);
            }
        }
    }

    pub(crate) fn code_languages(&self) -> Option<gpui_component::text::CodeLanguages> {
        self.code_languages.clone()
    }

    pub(crate) fn scoped_syntax(&self, id: &str) -> Option<SharedString> {
        (id == "markdown")
            .then(|| self.markdown_syntax.clone())
            .flatten()
    }

    pub(crate) fn is_textmate_syntax(&self, syntax: &SharedString) -> bool {
        self.names.values().any(|name| name == syntax)
    }

    fn match_path(&self, path: &Path) -> Option<&Language> {
        let name = path.file_name()?.to_str()?;
        let exact = self
            .languages
            .iter()
            .find(|language| language.filenames.iter().any(|file| file == name));
        let language = exact.or_else(|| {
            self.languages
                .iter()
                .flat_map(|language| language.extensions.iter().map(move |ext| (language, ext)))
                .filter(|(_, ext)| ext.starts_with('.') && name.ends_with(ext.as_str()))
                .fold(None, |best, (language, suffix)| match best {
                    Some((_, length)) if length >= suffix.len() => best,
                    _ => Some((language, suffix.len())),
                })
                .map(|(language, _)| language)
        })?;
        Some(language)
    }

    fn matched_grammar(&self, path: &Path) -> Option<(&Language, &SharedString)> {
        let language = self.match_path(path)?;
        Some((language, self.names.get(&language.id)?))
    }

    pub(crate) fn for_path(&self, path: &Path) -> Option<SharedString> {
        self.matched_grammar(path)
            .map(|(_, name)| name.clone())
            .or_else(|| Self::builtin_for_path(path).map(Into::into))
    }

    pub(crate) fn for_path_with_id(&self, path: &Path) -> Option<(&str, SharedString)> {
        if let Some((language, name)) = self.matched_grammar(path) {
            return Some((language.id.as_str(), name.clone()));
        }
        Self::builtin_for_path(path).map(|id| (id, SharedString::from(id)))
    }

    pub(crate) fn match_first_line(&self, first_line: &str) -> Option<&Language> {
        let line = first_line
            .trim_start_matches('\u{feff}')
            .trim_end_matches(['\r', '\n']);
        self.languages.iter().find(|language| {
            language
                .first_line_regex
                .as_ref()
                .is_some_and(|regex| regex.is_match(line))
        })
    }

    pub(crate) fn for_first_line(&self, first_line: &str) -> Option<(&str, SharedString)> {
        let language = self.match_first_line(first_line)?;
        let syntax = self.names.get(&language.id)?.clone();
        Some((language.id.as_str(), syntax))
    }

    pub(crate) fn builtin_for_modeline_source(source: &Rope) -> Option<&'static str> {
        scan_modeline_source(
            source,
            gpui_component::highlighter::resolve_builtin_modeline,
        )
    }

    pub(crate) fn for_modeline_line(&self, line: &str) -> Option<(&str, SharedString)> {
        gpui_component::highlighter::modeline_token(line)
            .and_then(|token| self.resolve_modeline_token(token))
    }

    pub(crate) fn for_modeline_source(&self, source: &Rope) -> Option<(&str, SharedString)> {
        scan_modeline_source(source, |token| self.resolve_modeline_token(token))
    }

    fn resolve_modeline_token(&self, token: &str) -> Option<(&str, SharedString)> {
        let trimmed = strip_mode_suffix(token.trim());
        if trimmed.is_empty() {
            return None;
        }
        if let Some(custom) = self.match_custom_modeline(trimmed) {
            return Some(custom);
        }
        if trimmed.contains('.') {
            for segment in trimmed.split('.') {
                if let Some(custom) = self.match_custom_modeline(segment) {
                    return Some(custom);
                }
            }
        }
        let id = gpui_component::highlighter::resolve_builtin_modeline(trimmed)?;
        Some((id, self.syntax_for_language(id)))
    }

    fn match_custom_modeline(&self, candidate: &str) -> Option<(&str, SharedString)> {
        self.languages.iter().find_map(|language| {
            let syntax = self.names.get(&language.id)?;
            let matches = language.id.eq_ignore_ascii_case(candidate)
                || language
                    .aliases
                    .iter()
                    .any(|alias| alias.trim().eq_ignore_ascii_case(candidate));
            matches.then(|| (language.id.as_str(), syntax.clone()))
        })
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn display_name_for_first_line(&self, first_line: &str) -> Option<SharedString> {
        let language = self.match_first_line(first_line)?;
        self.names.get(&language.id)?;
        let display_name = language
            .aliases
            .iter()
            .map(|alias| alias.trim())
            .find(|alias| !alias.is_empty())
            .unwrap_or(&language.id);
        Some(display_name.to_owned().into())
    }

    pub(crate) fn syntax_for_id(&self, id: &str) -> Option<SharedString> {
        self.names
            .get(id)
            .cloned()
            .or_else(|| self.scoped_syntax(id))
            .or_else(|| {
                LanguageRegistry::singleton()
                    .language(id)
                    .map(|grammar| grammar.name)
            })
    }

    pub(crate) fn display_name_for_path(&self, path: &Path) -> Option<SharedString> {
        let (language, _) = self.matched_grammar(path)?;
        let display_name = language
            .aliases
            .iter()
            .map(|alias| alias.trim())
            .find(|alias| !alias.is_empty())
            .unwrap_or(&language.id);
        Some(display_name.to_owned().into())
    }

    pub(crate) fn is_source_file(&self, path: &Path) -> bool {
        self.match_path(path)
            .is_some_and(|language| self.source_languages.contains(&language.id))
    }

    pub(crate) fn is_source_language(&self, id: &str) -> bool {
        if self.names.contains_key(id) {
            self.source_languages.contains(id)
        } else {
            !matches!(id, "text" | "plaintext")
        }
    }

    pub(crate) fn configure_editor_for_id(&self, id: &str, cx: &mut gpui::App) {
        let Some(language) = self.languages.iter().find(|language| language.id == id) else {
            return;
        };
        if let (Some(key), Some(editing)) = (self.names.get(&language.id), &language.editing) {
            gpui_component::input::set_language_config(key, editing.clone(), cx);
            gpui_component::input::set_language_config(&language.id, editing.clone(), cx);
        }
    }

    pub(crate) fn display_name_for_id(&self, id: &str) -> SharedString {
        if id == "text" {
            return "Plain Text".into();
        }
        if id == "svg" {
            return "SVG".into();
        }
        if let Some(language) = self.languages.iter().find(|language| language.id == id) {
            let display = language
                .aliases
                .iter()
                .map(|alias| alias.trim())
                .find(|alias| !alias.is_empty())
                .unwrap_or(&language.id);
            return display.to_owned().into();
        }
        match id {
            "lean4" => "Lean 4".into(),
            "ini" => "INI".into(),
            "dotenv" => "Dotenv".into(),
            "conf" => "Config".into(),
            "ignore" => "Ignore".into(),
            "diff" => "Diff".into(),
            _ => id.to_owned().into(),
        }
    }

    pub(crate) fn available_languages(&self) -> Vec<LanguageOption> {
        let mut by_id = std::collections::BTreeMap::<String, LanguageOption>::new();
        by_id.insert(
            "text".into(),
            LanguageOption {
                id: "text".into(),
                label: "Plain Text".into(),
                aliases: Vec::new(),
            },
        );
        for name in LanguageRegistry::singleton().languages() {
            let id = name.as_ref();
            if id.starts_with("stroll-language-") || id == "lean" {
                continue;
            }
            by_id
                .entry(id.to_owned())
                .or_insert_with(|| LanguageOption {
                    id: id.to_owned(),
                    label: self.display_name_for_id(id),
                    aliases: Vec::new(),
                });
        }
        for id in [
            "rust",
            "typescript",
            "tsx",
            "javascript",
            "json",
            "jsonc",
            "toml",
            "yaml",
            "python",
            "c",
            "cpp",
            "css",
            "html",
            "bash",
            "cmake",
            "markdown",
            "svg",
            "xml",
            "dtd",
            "less",
            "scss",
            "vue",
            "lean4",
            "ini",
            "dotenv",
            "conf",
            "ignore",
            "diff",
        ] {
            let aliases = builtin_search_aliases(id);
            let option = by_id
                .entry(id.to_owned())
                .or_insert_with(|| LanguageOption {
                    id: id.to_owned(),
                    label: self.display_name_for_id(id),
                    aliases: Vec::new(),
                });
            if option.aliases.is_empty() && !aliases.is_empty() {
                option.aliases = aliases.iter().map(|&alias| alias.to_owned()).collect();
            }
        }
        let mut seen_custom = HashSet::new();
        for language in &self.languages {
            if !self.names.contains_key(&language.id) || !seen_custom.insert(language.id.as_str()) {
                continue;
            }
            let label = language
                .aliases
                .iter()
                .map(|alias| alias.trim())
                .find(|alias| !alias.is_empty())
                .unwrap_or(&language.id);
            by_id.insert(
                language.id.clone(),
                LanguageOption {
                    id: language.id.clone(),
                    label: SharedString::from(label.to_owned()),
                    aliases: language.aliases.clone(),
                },
            );
        }
        let mut options: Vec<_> = by_id.into_values().collect();
        options.sort_by(|left, right| {
            (left.id != "text")
                .cmp(&(right.id != "text"))
                .then_with(|| {
                    left.label
                        .to_ascii_lowercase()
                        .cmp(&right.label.to_ascii_lowercase())
                })
        });
        options
    }

    pub(crate) fn syntax_for_language(&self, id: &str) -> SharedString {
        if id == "svg" {
            return "xml".into();
        }
        self.names
            .get(id)
            .cloned()
            .or_else(|| self.scoped_syntax(id))
            .unwrap_or_else(|| SharedString::from(id.to_owned()))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EditorConfiguration {
    brackets: Option<Vec<[String; 2]>>,
    auto_closing_pairs: Option<Vec<ClosingPair>>,
    auto_close_before: Option<String>,
    indentation_rules: Option<Indentation>,
    comments: Option<Comments>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Comments {
    line_comment: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ClosingPair {
    Pair([String; 2]),
    Config {
        open: String,
        close: String,
        #[serde(default, rename = "notIn")]
        not_in: Vec<String>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Indentation {
    increase_indent_pattern: String,
    decrease_indent_pattern: String,
}

impl EditorConfiguration {
    fn into_config(self) -> LanguageConfig {
        let mut config = LanguageConfig::default();
        if let Some(marker) = self.comments.and_then(|comments| comments.line_comment) {
            config = config.line_comment(marker);
        }
        if let Some(brackets) = self.brackets {
            config = config.brackets(brackets.into_iter().take(128).filter_map(|[open, close]| {
                (open.encode_utf16().count() == 1
                    && close.encode_utf16().count() == 1
                    && open != close)
                    .then(|| BracketPair::new(open, close))
            }));
        }
        if let Some(pairs) = self.auto_closing_pairs {
            config = config.auto_closing_pairs(pairs.into_iter().take(128).filter_map(|pair| {
                let (open, close, contexts) = match pair {
                    ClosingPair::Pair([open, close]) => (open, close, Vec::new()),
                    ClosingPair::Config {
                        open,
                        close,
                        not_in,
                    } => (open, close, not_in),
                };
                (open.encode_utf16().count() == 1 && close.encode_utf16().count() == 1).then(|| {
                    AutoClosingPair::new(open, close).not_in(contexts.iter().filter_map(
                        |context| match context.as_str() {
                            "string" => Some(SyntaxContext::String),
                            "comment" => Some(SyntaxContext::Comment),
                            _ => None,
                        },
                    ))
                })
            }));
        }
        if let Some(before) = self.auto_close_before {
            config = config.auto_close_before(before);
        }
        if let Some(rules) = self.indentation_rules
            && rules.increase_indent_pattern.len() <= 1000
            && rules.decrease_indent_pattern.len() <= 1000
            && let (Ok(increase), Ok(decrease)) = (
                regex::Regex::new(&rules.increase_indent_pattern),
                regex::Regex::new(&rules.decrease_indent_pattern),
            )
        {
            config = config.indentation_rules(IndentationRules::new(increase, decrease));
        }
        config
    }
}

#[derive(Default)]
struct TextMate {
    registry: giallo::Registry,
    languages: HashMap<String, (String, bool)>,
    scopes: HashSet<String>,
}

impl TextMate {
    fn add(&mut self, contribution: TextMateGrammar, mut value: Value) -> Result<()> {
        ensure!(
            valid_name(&contribution.scope_name)
                && value["scopeName"].as_str() == Some(&contribution.scope_name)
                && value["patterns"].is_array(),
            "Invalid TextMate scope or patterns"
        );
        if self.scopes.contains(&contribution.scope_name) {
            return Ok(());
        }
        let name = format!("grammar-{}", self.scopes.len());
        value["name"] = json!(&name);
        self.registry
            .add_grammar_from_bytes(value.to_string().as_bytes())?;
        let is_source = contribution.scope_name.starts_with("source.");
        self.scopes.insert(contribution.scope_name);
        if let Some(language) = contribution.language {
            self.languages.entry(language).or_insert((name, is_source));
        }
        Ok(())
    }
}

pub(super) const SCOPE_STYLES: &[(&str, &str)] = &[
    ("comment", "comment"),
    ("comment.block.documentation", "comment.doc"),
    ("string", "string"),
    ("constant.numeric", "number"),
    ("constant.language", "constant"),
    ("keyword.control.sorry", "lean.sorry"),
    ("keyword", "keyword"),
    ("keyword.operator", "operator"),
    ("storage", "keyword"),
    ("support.type", "type"),
    ("entity.name.type", "type"),
    ("entity.name.function", "function"),
    ("entity.name.function.member", "function.method"),
    ("entity.other.attribute-name", "attribute"),
    ("variable", "variable"),
    ("variable.other.property", "property"),
    ("entity.name.namespace", "namespace"),
    ("entity.name.tag", "tag"),
    ("punctuation.definition.tag", "punctuation.bracket"),
    ("meta.interpolation", ""),
    ("invalid", ""),
];

pub(super) fn init_textmate_registry(
    registry: &mut giallo::Registry,
) -> std::result::Result<Arc<HashMap<giallo::Color, SharedString>>, giallo::Error> {
    let palette = SCOPE_STYLES
        .iter()
        .enumerate()
        .filter(|(_, (_, name))| !name.is_empty())
        .map(|(index, &(_, name))| {
            (
                giallo::Color::from_hex(&format!("#{:06x}", index + 1)).unwrap(),
                SharedString::new_static(name),
            )
        })
        .collect();
    let rules: Vec<_> = SCOPE_STYLES
        .iter()
        .enumerate()
        .map(|(index, &(scope, _))| {
            json!({"scope": scope, "settings": {"foreground": format!("#{:06x}", index + 1)}})
        })
        .collect();
    let theme = json!({
        "name": "stroll",
        "colors": {"editor.foreground": "#000000", "editor.background": "#ffffff"},
        "tokenColors": rules,
    });
    registry.add_theme_from_bytes(theme.to_string().as_bytes())?;
    registry.link_grammars();
    Ok(Arc::new(palette))
}

fn read_repo(repo: &Repository, path: &Path, size: usize) -> Result<Vec<u8>> {
    if repo.ssh.is_none() {
        return read_local(&repo.resolve(path)?, size);
    }
    let bytes = repo.bytes(path, false)?;
    ensure!(bytes.len() <= size, "Language resource exceeds size limit");
    Ok(bytes)
}

fn valid_name(value: &str) -> bool {
    !value.is_empty() && value.len() <= 4096 && !value.contains(['/', '\\', '\0'])
}

const MAX_MODELINE_LINE_LEN: usize = 512;

fn strip_mode_suffix(value: &str) -> &str {
    if value.len() > 5 && value.as_bytes()[value.len() - 5..].eq_ignore_ascii_case(b"-mode") {
        &value[..value.len() - 5]
    } else {
        value
    }
}

fn effective_line_count(source: &Rope) -> usize {
    if source.len() == 0 {
        return 0;
    }
    let lines = source.lines_len();
    if lines > 1 && source.slice_line(lines - 1).len() == 0 {
        lines - 1
    } else {
        lines
    }
}

fn capped_line_prefix(source: &Rope, row: usize) -> Option<String> {
    let line = source.slice_line(row);
    if line.len() > MAX_MODELINE_LINE_LEN {
        return None;
    }
    Some(line.to_string())
}

fn scan_modeline_source<T>(source: &Rope, mut resolve: impl FnMut(&str) -> Option<T>) -> Option<T> {
    let effective_lines = effective_line_count(source);
    if effective_lines == 0 {
        return None;
    }
    let top_end = effective_lines.min(5);
    for row in 0..top_end {
        if let Some(line) = capped_line_prefix(source, row)
            && let Some(token) = gpui_component::highlighter::modeline_token(&line)
            && let Some(resolved) = resolve(token)
        {
            return Some(resolved);
        }
    }
    let bottom_start = effective_lines.saturating_sub(5).max(top_end);
    for row in bottom_start..effective_lines {
        if let Some(line) = capped_line_prefix(source, row)
            && let Some(token) = gpui_component::highlighter::modeline_token(&line)
            && let Some(resolved) = resolve(token)
        {
            return Some(resolved);
        }
    }
    let footer_start = effective_lines.saturating_sub(15);
    let footer_lines: Vec<String> = (footer_start..effective_lines)
        .map(|row| capped_line_prefix(source, row).unwrap_or_default())
        .collect();
    let footer_refs: Vec<&str> = footer_lines.iter().map(String::as_str).collect();
    gpui_component::highlighter::emacs_local_variables_mode(&footer_refs).and_then(resolve)
}

fn builtin_search_aliases(id: &str) -> &'static [&'static str] {
    match id {
        "lean4" => &["lean"],
        "ini" => &["dosini", "systemd", "gitconfig", "editorconfig", "cfg"],
        "dotenv" => &["env", "properties"],
        "conf" => &["config", "nginx", "ssh", "tmux"],
        "ignore" => &["gitignore", "dockerignore"],
        "diff" => &["patch"],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{HighlightStyle, rgb};
    use gpui_base::input::HighlightStyleResolver;
    use gpui_component::{
        Rope,
        highlighter::{HighlightTheme, SyntaxHighlighter},
    };

    #[test]
    fn xml_and_dtd_highlight_their_native_syntax() {
        builtin::register_grammars();
        let resources = LanguageResources::default();
        for file in [
            "logo.SVG",
            "feed.rss",
            "feed.atom",
            "schema.xsd",
            "style.xslt",
            "page.xhtml",
            "MainWindow.xaml",
            "Program.csproj.user",
            "Ui.vcxproj.filters",
            "Info.plist",
            "messages.xlf",
            "Web.config",
            ".classpath",
        ] {
            assert_eq!(
                resources.for_path(Path::new(file)).as_deref(),
                Some("xml"),
                "{file}"
            );
        }
        assert_eq!(
            resources.for_path(Path::new("chars.ent")).as_deref(),
            Some("dtd")
        );
        for file in [
            "go.mod",
            "config",
            "settings.config",
            "logo.svgz",
            "archive.docx",
        ] {
            assert!(resources.for_path(Path::new(file)).is_none(), "{file}");
        }

        struct Mark<'a>(&'a str);
        impl HighlightStyleResolver for Mark<'_> {
            fn style(&self, name: &str) -> Option<HighlightStyle> {
                (name == self.0).then_some(HighlightStyle {
                    color: Some(rgb(0xffffff).into()),
                    ..Default::default()
                })
            }
        }

        let svg = r#"<?xml version="1.0"?>
<svg xmlns:art="urn:art">
  <!-- caption -->
  <art:shape fill="red" />
  <text><![CDATA[a < b]]></text>
</svg>"#;
        let dtd = r#"<!ELEMENT artwork (#PCDATA)>
<!ENTITY color "blue">"#;
        for (file, source, tokens) in [
            (
                "logo.svg",
                svg,
                &[
                    ("xml", "keyword"),
                    ("art:shape", "tag"),
                    ("xmlns:art", "property"),
                    ("red", "string"),
                    ("caption", "comment"),
                    ("a < b", "markup.raw"),
                ][..],
            ),
            (
                "artwork.dtd",
                dtd,
                &[
                    ("artwork", "tag"),
                    ("color", "constant"),
                    ("blue", "string"),
                ][..],
            ),
        ] {
            let language = resources.for_path(Path::new(file)).unwrap();
            let mut syntax = SyntaxHighlighter::new(&language);
            assert!(syntax.update(None, &Rope::from(source), None));
            for &(token, capture) in tokens {
                let offset = source.find(token).unwrap();
                assert!(
                    syntax
                        .styles(&(0..source.len()), &Mark(capture))
                        .iter()
                        .any(|(range, _)| range.contains(&offset)),
                    "missing {capture} for {token} in {file}",
                );
            }
        }
    }

    #[gpui::test]
    fn vue_highlighting_resolves_embedded_syntax(cx: &mut gpui::TestAppContext) {
        struct Mark(&'static str);
        impl HighlightStyleResolver for Mark {
            fn style(&self, name: &str) -> Option<HighlightStyle> {
                (name == self.0 || name.starts_with(&format!("{}.", self.0))).then_some(
                    HighlightStyle {
                        color: Some(rgb(0xffffff).into()),
                        ..Default::default()
                    },
                )
            }
        }

        let source = r#"<script>
let plainJs = 23
</script>
<script setup lang="ts">
const count: number = 42
</script>
<script lang="jsx">
export const jsxElement = <Button />
</script>
<script lang="tsx">
export const render = (visible: boolean) => <div>{visible}</div>
</script>
<template>
  <Panel v-if="count > 1">{{ count + 99 }}</Panel>
</template>
<style scoped>
  .panel { color: red; }
</style>
<style lang="scss">
  $ink: red;
</style>
<style lang="less">
  @accent: blue;
</style>"#;
        cx.update(LanguageResources::initialize);
        let resources = LanguageResources::default();
        let language = resources.for_path(Path::new("App.vue")).unwrap();
        assert_eq!(language, "vue");
        for (language, document) in [
            (language.as_ref(), source.to_string()),
            ("markdown", format!("```vue\n{source}\n```")),
        ] {
            let mut syntax = SyntaxHighlighter::new(language);
            assert!(syntax.update(None, &Rope::from(document.as_str()), None));
            for (token, capture) in [
                ("let", "keyword"),
                ("const", "keyword"),
                ("number", "type"),
                ("Button", "type"),
                ("boolean", "type"),
                ("v-if", "keyword"),
                ("99", "number"),
                ("color", "property"),
                ("$ink", "variable"),
                ("@accent", "variable"),
            ] {
                let offset = document.find(token).unwrap();
                let ranges = syntax.styles(&(0..document.len()), &Mark(capture));
                assert!(
                    ranges.iter().any(|(range, _)| range.contains(&offset)),
                    "missing {capture} for {token} in {language}: {ranges:?}",
                );
            }
        }
    }

    #[test]
    fn textmate_extension_uses_worktree_scoped_utf8_highlights() -> Result<()> {
        let directory = tempfile::tempdir()?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(directory.path())
                .status()?
                .success()
        );
        let extension = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/textmate");
        std::fs::write(
            directory.path().join(".stroll.json"),
            format!(
                "{{\n // Worktree language configuration\n \"languageExtensionPaths\": [{}],\n}}",
                json!(extension)
            ),
        )?;
        let repo = Repository::open(directory.path())?;
        let resources = repo.language_resources();
        let lang = resources
            .for_path(Path::new("sample.example"))
            .context("Example grammar")?;
        let languages = resources
            .code_languages()
            .context("Code block language mappings")?;
        assert_eq!(languages.get("example"), Some(&lang));
        let mut syntax = SyntaxHighlighter::new(&lang);
        let source = "# 示例 🧪\r\nlet value = 1\r\nreturn value\r\n";
        let theme = HighlightTheme::default_dark();
        assert!(syntax.update(None, &Rope::from(source), None));
        let styles = syntax.styles(&(0..source.len()), theme.as_ref());
        for keyword in ["let", "return"] {
            let start = source.find(keyword).unwrap();
            assert!(
                styles.iter().any(|(range, style)| {
                    range.start <= start
                        && range.end >= start + keyword.len()
                        && Some(*style) == theme.style("keyword")
                }),
                "{keyword}: {styles:?}"
            );
        }
        let markdown = "```EXAMPLE\nlet x = 1\n```\n\n```PYTHON\ndef a(): pass\n```\n\n```python3\ndef b(): pass\n```\n";
        let mut scoped = SyntaxHighlighter::new(&resources.syntax_for_language("markdown"));
        let mut unscoped = SyntaxHighlighter::new("markdown");
        let markdown_rope = Rope::from(markdown);
        scoped.update(None, &markdown_rope, None);
        unscoped.update(None, &markdown_rope, None);
        let keyword_in = |syntax: &SyntaxHighlighter, word: &str| {
            let start = markdown.find(word).unwrap();
            let range = start..start + word.split_whitespace().next().unwrap().len();
            syntax
                .styles(&range, theme.as_ref())
                .iter()
                .any(|(span, style)| span == &range && Some(*style) == theme.style("keyword"))
        };
        assert!(keyword_in(&scoped, "let"));
        assert!(!keyword_in(&unscoped, "let"));
        assert!(keyword_in(&scoped, "def a"));
        assert!(keyword_in(&unscoped, "def b"));
        assert_ne!(SyntaxHighlighter::new("example").language(), &lang);
        let second = tempfile::tempdir()?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(second.path())
                .status()?
                .success()
        );
        assert!(
            Repository::open(second.path())?
                .language_resources()
                .for_path(Path::new("sample.example"))
                .is_none()
        );
        Ok(())
    }

    fn example_textmate_resources() -> Result<LanguageResources> {
        let mut textmate = TextMate::default();
        textmate.add(
            TextMateGrammar {
                language: Some("example".into()),
                scope_name: "source.example".into(),
                path: PathBuf::new(),
                inject_to: None,
            },
            serde_json::from_str(include_str!(
                "../../tests/fixtures/textmate/example.tmLanguage.json"
            ))?,
        )?;
        let mut resources = LanguageResources::default();
        resources.register_textmate(textmate);
        Ok(resources)
    }

    #[test]
    fn textmate_keeps_untouched_comment_styles_while_edits_are_pending() -> Result<()> {
        use gpui::FontStyle;
        use tree_sitter::{InputEdit, Point};

        struct Comments;
        impl HighlightStyleResolver for Comments {
            fn style(&self, name: &str) -> Option<HighlightStyle> {
                (name == "comment").then_some(HighlightStyle {
                    font_style: Some(FontStyle::Italic),
                    ..Default::default()
                })
            }
        }

        let resources = example_textmate_resources()?;
        let language = resources
            .syntax_for_id("example")
            .context("Example grammar")?;
        let original = "# before ☀\n# changed 🧪\n# after 雪\n";
        let start = original.find("# changed").unwrap();
        let intermediate = original.replacen("# changed", "x changed", 1);
        let final_text = intermediate.replacen("x changed", "x changed\nlet x = 0", 1);
        let mut highlighter = SyntaxHighlighter::new(&language);
        assert!(highlighter.update(None, &Rope::from(original), None));

        let italic_lines = |highlighter: &SyntaxHighlighter, source: &str| {
            let styles = highlighter.styles(&(0..source.len()), &Comments);
            source
                .split_inclusive('\n')
                .scan(0, |start, line| {
                    let italic = styles.iter().any(|(range, style)| {
                        range.contains(start) && style.font_style == Some(FontStyle::Italic)
                    });
                    *start += line.len();
                    Some(italic)
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(italic_lines(&highlighter, original), [true, true, true]);
        highlighter.edit_tree(
            Some(InputEdit {
                start_byte: start,
                old_end_byte: start + 1,
                new_end_byte: start + 1,
                start_position: Point::new(1, 0),
                old_end_position: Point::new(1, 1),
                new_end_position: Point::new(1, 1),
            }),
            &Rope::from(intermediate.as_str()),
        );
        assert_eq!(
            italic_lines(&highlighter, &intermediate),
            [true, false, true]
        );

        let column = "x changed".len();
        highlighter.edit_tree(
            Some(InputEdit {
                start_byte: start + column,
                old_end_byte: start + column,
                new_end_byte: start + column + "\nlet x = 0".len(),
                start_position: Point::new(1, column),
                old_end_position: Point::new(1, column),
                new_end_position: Point::new(2, "let x = 0".len()),
            }),
            &Rope::from(final_text.as_str()),
        );
        assert_eq!(
            italic_lines(&highlighter, &final_text),
            [true, false, false, true]
        );

        let mut refreshed = SyntaxHighlighter::new(&language);
        assert!(refreshed.update(None, &Rope::from(final_text.as_str()), None));
        assert_eq!(
            italic_lines(&refreshed, &final_text),
            [true, false, false, true]
        );
        Ok(())
    }

    #[gpui::test]
    fn textmate_batch_edits_keep_untouched_comment_styles(cx: &mut gpui::TestAppContext) {
        use gpui::{
            AppContext as _, Context, Entity, Render, Styled as _, UnderlineStyle, Window, px,
        };
        use gpui_component::{
            Root, Theme,
            input::{Editor, EditorState},
        };
        use std::time::Duration;

        struct SourceEditor(Entity<EditorState>);
        impl Render for SourceEditor {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
                Editor::new(&self.0).size_full()
            }
        }

        const ORIGINAL: &str = "# top ☀\n# kept middle\n# change 🧪\n# kept tail\n";
        const INSERTED: &str = "# inserted comment is longer than the old first line\n";
        let resources = example_textmate_resources().unwrap();
        let language = resources.syntax_for_id("example").unwrap();
        let mut editor = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            gpui_component::init(cx);
            let mut theme = (*HighlightTheme::default_dark()).clone();
            theme.style.syntax.comment.as_mut().unwrap().underline = Some(UnderlineStyle {
                thickness: px(1.),
                ..Default::default()
            });
            Theme::global_mut(cx).highlight_theme = Arc::new(theme);
            let state = cx.new(|cx| {
                let mut state = EditorState::new(window, cx)
                    .language(language)
                    .default_value(ORIGINAL);
                state.ensure_highlighter_factory(
                    gpui_component::highlighter::input_highlighter_factory(),
                );
                state.prepare_language(window, cx);
                state
            });
            editor = Some(state.clone());
            Root::new(cx.new(|_| SourceEditor(state)), window, cx)
        });
        let editor = editor.unwrap();
        let underlined_rows = |visual: &mut gpui::VisualTestContext| {
            visual.update(|window, cx| {
                window.draw(cx).clear(cx);
                let state = editor.read(cx);
                let underlines = window.painted_underlines();
                state
                    .text()
                    .to_string()
                    .split_inclusive('\n')
                    .scan(0, |start, line| {
                        let row = state.range_to_bounds(&(*start..*start + 1)).unwrap();
                        *start += line.len();
                        Some(underlines.iter().any(|underline| {
                            let y = px(underline.bounds.origin.y.0 / window.scale_factor());
                            (row.top()..row.bottom()).contains(&y)
                        }))
                    })
                    .collect::<Vec<_>>()
            })
        };

        visual.run_until_parked();
        assert_eq!(underlined_rows(visual), [true, true, true, true]);

        let lower = ORIGINAL.find("# change").unwrap();
        visual.update(|window, cx| {
            editor.update(cx, |state, cx| {
                state.edit_ranges(
                    &[(0..1, INSERTED.into()), (lower..lower + 1, "x".into())],
                    window,
                    cx,
                );
            });
        });
        // The lower edit is applied first. Using the final snapshot for it
        // would make the next edit discard the untouched middle comment.
        assert_eq!(underlined_rows(visual), [false, false, true, false, true]);

        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(100));
        visual.run_until_parked();
        assert_eq!(underlined_rows(visual), [true, false, true, false, true]);
    }

    #[test]
    fn textmate_source_files_use_the_same_language_match_as_highlighting() -> Result<()> {
        let mut resources = LanguageResources::default();
        resources.languages = serde_json::from_value(json!([
            {"id": "code", "extensions": [".example"], "aliases": ["Example", "example"]},
            {"id": "prose", "filenames": ["README.example"]},
            {"id": "unregistered", "extensions": [".incomplete.example"]}
        ]))?;
        let mut textmate = TextMate::default();
        for (id, scope) in [("code", "source.example"), ("prose", "text.example")] {
            textmate.add(
                TextMateGrammar {
                    language: Some(id.into()),
                    scope_name: scope.into(),
                    path: PathBuf::new(),
                    inject_to: None,
                },
                json!({"scopeName": scope, "patterns": []}),
            )?;
        }
        resources.register_textmate(textmate);

        assert!(resources.is_source_file(Path::new("sample.example")));
        assert_eq!(
            resources
                .display_name_for_path(Path::new("sample.example"))
                .as_deref(),
            Some("Example")
        );
        assert!(!resources.is_source_file(Path::new("sample.txt")));
        assert!(
            resources
                .display_name_for_path(Path::new("sample.txt"))
                .is_none()
        );
        let prose = Path::new("README.example");
        assert!(resources.for_path(prose).is_some());
        assert_eq!(
            resources.display_name_for_path(prose).as_deref(),
            Some("prose")
        );
        assert!(!resources.is_source_file(prose));
        let unregistered = Path::new("sample.incomplete.example");
        assert!(resources.for_path(unregistered).is_none());
        assert!(resources.display_name_for_path(unregistered).is_none());
        assert!(!resources.is_source_file(unregistered));
        Ok(())
    }

    fn write_test_pack(dir: &Path, id: &str, ext: &str, alias: &str, keyword: &str) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        std::fs::write(
            dir.join("package.json"),
            json!({
                "contributes": {
                    "languages": [{
                        "id": id,
                        "extensions": [ext],
                        "aliases": [alias],
                        "configuration": "./language-configuration.json"
                    }],
                    "grammars": [{
                        "language": id,
                        "scopeName": format!("source.{id}"),
                        "path": "./grammar.tmLanguage.json"
                    }]
                }
            })
            .to_string(),
        )?;
        std::fs::write(
            dir.join("language-configuration.json"),
            r##"{"comments":{"lineComment":"#"},"autoClosingPairs":[["[","]"]]}"##,
        )?;
        std::fs::write(
            dir.join("grammar.tmLanguage.json"),
            json!({
                "scopeName": format!("source.{id}"),
                "patterns": [{
                    "name": format!("keyword.control.{id}"),
                    "match": format!("\\b{keyword}\\b")
                }]
            })
            .to_string(),
        )?;
        Ok(())
    }

    fn connect_ssh_fixture(
        worktree: &Path,
        remote_home: Option<&Path>,
        supports_remote_packs: bool,
    ) -> Result<Repository> {
        use crate::remote::{SshSession, SshTarget};
        let packs_file = worktree.join(".remote-packs.json");
        let packs = super::super::packs::load_from_home(remote_home);
        std::fs::write(&packs_file, serde_json::to_vec(&packs)?)?;
        let mut helper =
            std::process::Command::new(if cfg!(windows) { "python" } else { "python3" });
        helper
            .arg("-u")
            .arg("-c")
            .arg(
                r#"
import base64
import json
from pathlib import Path
import struct
import sys

root = Path(sys.argv[1])
packs_file = Path(sys.argv[2])
supports_packs = sys.argv[3] == "1"
remote_packs_version = int(sys.argv[4])
reader = sys.stdin.buffer
writer = sys.stdout.buffer
while header := reader.read(4):
    call = json.loads(reader.read(struct.unpack(">I", header)[0]))
    req = call["request"]
    if "Hello" in req:
        ver = req["Hello"]
        if ver == remote_packs_version and not supports_packs:
            reply = {"Err": "Unsupported"}
        else:
            reply = {"Ok": ver}
    elif "OpenWorkspace" in req:
        reply = {"Ok": {
            "identity": "lang-pack-fixture", "root": str(root),
            "common_dir": str(root / ".git"), "name": "fixture",
            "branch": "main", "children": {},
        }}
    elif "Exists" in req:
        reply = {"Ok": (root / req["Exists"]).exists()}
    elif "Read" in req:
        path, _ = req["Read"]
        try:
            reply = {"Ok": base64.b64encode((root / path).read_bytes()).decode()}
        except OSError as error:
            reply = {"Err": str(error)}
    elif req == "RemoteLanguagePacks":
        reply = {"Ok": json.loads(packs_file.read_bytes())}
    else:
        reply = {"Err": f"Unexpected request: {req}"}
    data = json.dumps({"id": call["id"], "result": reply}).encode()
    writer.write(struct.pack(">I", len(data)) + data)
    writer.flush()
"#,
            )
            .arg(worktree)
            .arg(&packs_file)
            .arg(if supports_remote_packs { "1" } else { "0" })
            .arg(crate::remote::REMOTE_LANGUAGE_PACKS_VERSION.to_string());
        let session = SshSession::connect_test_helper(
            SshTarget {
                host: "fixture".into(),
                port: None,
                path: worktree.to_owned(),
            },
            helper,
        )?;
        Repository::open_ssh(session, worktree.to_owned())
    }

    fn highlights_keyword(syntax_name: &str, text: &str, keyword: &str) -> bool {
        let theme = HighlightTheme::default_dark();
        let mut syntax = SyntaxHighlighter::new(syntax_name);
        assert!(syntax.update(None, &Rope::from(text), None));
        let start = text.find(keyword).unwrap();
        let range = start..start + keyword.len();
        syntax
            .styles(&range, theme.as_ref())
            .iter()
            .any(|(span, style)| span == &range && Some(*style) == theme.style("keyword"))
    }

    #[test]
    fn remote_language_packs_work_without_local_packs() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let worktree = fixture.path().join("repo");
        let remote_home = fixture.path().join("remote-home");
        let local_home = fixture.path().join("local-home");
        std::fs::create_dir_all(worktree.join(".git"))?;
        std::fs::create_dir_all(&local_home)?;
        write_test_pack(
            &remote_home.join("language-packs/remoteonly"),
            "remoteonly",
            ".ronly",
            "Remote Only",
            "when",
        )?;

        let repo = connect_ssh_fixture(&worktree, Some(&remote_home), true)?;
        let resources = LanguageResources::load_with_home(Some(&repo), Some(&local_home));
        let lang = resources
            .for_path(Path::new("sample.ronly"))
            .context("missing remote pack language")?;
        assert_eq!(
            resources
                .display_name_for_path(Path::new("sample.ronly"))
                .as_deref(),
            Some("Remote Only")
        );
        assert!(
            resources
                .match_path(Path::new("sample.ronly"))
                .and_then(|language| language.editing.as_ref())
                .is_some()
        );
        assert!(
            resources
                .available_languages()
                .iter()
                .any(|option| option.id == "remoteonly" && option.label == "Remote Only")
        );
        let code_languages = resources.code_languages().context("code languages")?;
        assert_eq!(code_languages.get("remoteonly"), Some(&lang));
        assert!(highlights_keyword(&lang, "when ok\n", "when"));
        assert!(highlights_keyword(
            &resources.syntax_for_language("markdown"),
            "```remoteonly\nwhen ok\n```\n",
            "when"
        ));
        Ok(())
    }

    #[test]
    fn remote_language_packs_respect_worktree_remote_local_precedence_and_fallback() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let worktree = fixture.path().join("repo");
        let remote_home = fixture.path().join("remote-home");
        let local_home = fixture.path().join("local-home");
        std::fs::create_dir_all(worktree.join(".git"))?;

        write_test_pack(
            &worktree.join("editors/example"),
            "example",
            ".example",
            "Worktree Example",
            "wtkw",
        )?;
        std::fs::write(
            worktree.join(".stroll.json"),
            json!({"languageExtensionPaths": ["./editors/example"]}).to_string(),
        )?;

        write_test_pack(
            &remote_home.join("language-packs/01-example"),
            "example",
            ".example",
            "Remote Example",
            "rmkw",
        )?;
        write_test_pack(
            &remote_home.join("language-packs/02-remote"),
            "remotelang",
            ".rem",
            "Remote Lang",
            "rmonly",
        )?;

        write_test_pack(
            &local_home.join("language-packs/01-example"),
            "example",
            ".example",
            "Local Example",
            "lckw",
        )?;
        write_test_pack(
            &local_home.join("language-packs/02-remote"),
            "remotelang",
            ".rem",
            "Local Override",
            "lcover",
        )?;
        write_test_pack(
            &local_home.join("language-packs/03-local"),
            "locallang",
            ".loc",
            "Local Fallback",
            "lconly",
        )?;

        let repo = connect_ssh_fixture(&worktree, Some(&remote_home), true)?;
        let resources = LanguageResources::load_with_home(Some(&repo), Some(&local_home));

        let example_lang = resources.for_path(Path::new("a.example")).unwrap();
        assert_eq!(
            resources
                .display_name_for_path(Path::new("a.example"))
                .as_deref(),
            Some("Worktree Example")
        );
        assert!(highlights_keyword(&example_lang, "wtkw rmkw lckw", "wtkw"));
        assert!(!highlights_keyword(&example_lang, "wtkw rmkw lckw", "rmkw"));
        assert!(!highlights_keyword(&example_lang, "wtkw rmkw lckw", "lckw"));

        let remote_lang = resources.for_path(Path::new("b.rem")).unwrap();
        assert_eq!(
            resources
                .display_name_for_path(Path::new("b.rem"))
                .as_deref(),
            Some("Remote Lang")
        );
        assert!(highlights_keyword(&remote_lang, "rmonly lcover", "rmonly"));
        assert!(!highlights_keyword(&remote_lang, "rmonly lcover", "lcover"));

        let local_lang = resources.for_path(Path::new("c.loc")).unwrap();
        assert_eq!(
            resources
                .display_name_for_path(Path::new("c.loc"))
                .as_deref(),
            Some("Local Fallback")
        );
        assert!(highlights_keyword(&local_lang, "lconly", "lconly"));

        let options = resources.available_languages();
        assert_eq!(
            options
                .iter()
                .find(|option| option.id == "example")
                .map(|option| option.label.as_ref()),
            Some("Worktree Example")
        );
        assert_eq!(
            options
                .iter()
                .find(|option| option.id == "remotelang")
                .map(|option| option.label.as_ref()),
            Some("Remote Lang")
        );
        Ok(())
    }

    #[test]
    fn remote_stroll_json_rejects_outside_worktree_paths_and_old_helper_falls_back_to_local()
    -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let worktree = fixture.path().join("repo");
        let outside = fixture.path().join("outside-ext");
        let local_home = fixture.path().join("local-home");
        std::fs::create_dir_all(worktree.join(".git"))?;
        write_test_pack(&outside, "outside", ".out", "Outside", "outkw")?;
        write_test_pack(
            &local_home.join("language-packs/local"),
            "locallang",
            ".loc",
            "Local Fallback",
            "lconly",
        )?;
        std::fs::write(
            worktree.join(".stroll.json"),
            json!({
                "languageExtensionPaths": [
                    outside,
                    "../outside-ext"
                ]
            })
            .to_string(),
        )?;

        let repo = connect_ssh_fixture(&worktree, None, false)?;
        let resources = LanguageResources::load_with_home(Some(&repo), Some(&local_home));
        assert!(resources.for_path(Path::new("file.out")).is_none());
        assert!(resources.for_path(Path::new("file.loc")).is_some());
        Ok(())
    }

    #[test]
    fn textmate_first_line_matches_and_ignores_invalid_or_oversized_patterns() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let home = fixture.path();
        let pack_dir = home.join("language-packs/first-line");
        std::fs::create_dir_all(&pack_dir)?;
        let oversized = "a".repeat(1001);
        std::fs::write(
            pack_dir.join("package.json"),
            json!({
                "contributes": {
                    "languages": [
                        {
                            "id": "rubyscript",
                            "aliases": ["Ruby Script"],
                            "firstLine": "^#!.*\\bruby\\b"
                        },
                        {
                            "id": "brokenregex",
                            "aliases": ["Broken"],
                            "firstLine": "[unclosed"
                        },
                        {
                            "id": "toolong",
                            "aliases": ["Too Long"],
                            "firstLine": oversized
                        },
                        {
                            "id": "nogrammar",
                            "aliases": ["No Grammar"],
                            "firstLine": "^#!.*\\bnogrammar\\b"
                        }
                    ],
                    "grammars": [
                        {
                            "language": "rubyscript",
                            "scopeName": "source.rubyscript",
                            "path": "./grammar.tmLanguage.json"
                        },
                        {
                            "language": "brokenregex",
                            "scopeName": "source.brokenregex",
                            "path": "./grammar.tmLanguage.json"
                        },
                        {
                            "language": "toolong",
                            "scopeName": "source.toolong",
                            "path": "./grammar.tmLanguage.json"
                        }
                    ]
                }
            })
            .to_string(),
        )?;
        std::fs::write(
            pack_dir.join("grammar.tmLanguage.json"),
            json!({
                "scopeName": "source.rubyscript",
                "patterns": [{
                    "name": "keyword.control.rubyscript",
                    "match": "\\bdef\\b"
                }]
            })
            .to_string(),
        )?;

        // Also test a distinct grammar file for the invalid/oversized packs so their grammars load.
        let extra_pack = home.join("language-packs/extra-first-line");
        std::fs::create_dir_all(&extra_pack)?;
        std::fs::write(
            extra_pack.join("package.json"),
            json!({
                "contributes": {
                    "languages": [
                        {
                            "id": "fallbackid",
                            "firstLine": "^#\\s*-\\*-\\s*fallbackid\\s*-\\*-"
                        }
                    ],
                    "grammars": [
                        {
                            "language": "fallbackid",
                            "scopeName": "source.fallbackid",
                            "path": "./grammar.tmLanguage.json"
                        }
                    ]
                }
            })
            .to_string(),
        )?;
        std::fs::write(
            extra_pack.join("grammar.tmLanguage.json"),
            json!({
                "scopeName": "source.fallbackid",
                "patterns": []
            })
            .to_string(),
        )?;

        let resources = LanguageResources::load_with_home(None, Some(home));

        let line = "\u{feff}#!/usr/bin/env ruby\r\n";
        assert_eq!(
            resources
                .match_first_line(line)
                .map(|lang| lang.id.as_str()),
            Some("rubyscript")
        );
        let (id, syntax) = resources
            .for_first_line(line)
            .context("firstLine should resolve syntax key")?;
        assert_eq!(id, "rubyscript");
        assert!(resources.is_textmate_syntax(&syntax));
        assert_eq!(
            resources.display_name_for_first_line(line).as_deref(),
            Some("Ruby Script")
        );
        assert!(highlights_keyword(&syntax, "def greet\nend\n", "def"));

        assert_eq!(
            resources
                .for_first_line("# -*- fallbackid -*-")
                .map(|(id, _)| id),
            Some("fallbackid")
        );
        assert_eq!(
            resources
                .display_name_for_first_line("# -*- fallbackid -*-")
                .as_deref(),
            Some("fallbackid")
        );

        assert!(
            resources
                .match_first_line("#!/usr/bin/env nogrammar")
                .is_some()
        );
        assert!(
            resources
                .for_first_line("#!/usr/bin/env nogrammar")
                .is_none()
        );
        assert!(
            resources
                .display_name_for_first_line("#!/usr/bin/env nogrammar")
                .is_none()
        );

        assert!(resources.for_first_line("[unclosed").is_none());
        assert!(resources.for_first_line(&oversized).is_none());
        Ok(())
    }

    #[test]
    fn linux_config_and_diff_paths_and_markdown_fences_highlight_with_overrides() -> Result<()> {
        builtin::register_grammars();
        let default_resources = LanguageResources::default();

        for (file, expected) in [
            ("Cargo.lock", "toml"),
            ("Pipfile", "toml"),
            ("poetry.lock", "toml"),
            ("uv.lock", "toml"),
            ("pdm.lock", "toml"),
            (".clang-format", "yaml"),
            (".clang-tidy", "yaml"),
            (".clangd", "yaml"),
            (".yamllint", "yaml"),
            (".ansible-lint", "yaml"),
            ("/home/user/.kube/config", "yaml"),
            ("/home/user/.cargo/config", "toml"),
            ("flake.lock", "json"),
            ("composer.lock", "json"),
            (".eslintrc", "jsonc"),
            (".babelrc", "jsonc"),
            (".prettierrc", "jsonc"),
            ("bun.lock", "jsonc"),
            (".gitconfig", "ini"),
            (".gitmodules", "ini"),
            (".editorconfig", "ini"),
            (".hgrc", "ini"),
            (".flake8", "ini"),
            ("app.service", "ini"),
            ("php.ini", "ini"),
            ("/home/user/.aws/credentials", "ini"),
            ("repo/.git/config", "ini"),
            (".env", "dotenv"),
            (".env.local", "dotenv"),
            (".flaskenv", "dotenv"),
            ("app.properties", "dotenv"),
            ("os-release", "dotenv"),
            ("nginx.conf", "conf"),
            ("/home/user/.ssh/config", "conf"),
            ("ssh_config", "conf"),
            ("hosts", "conf"),
            ("fstab", "conf"),
            ("tmux.conf", "conf"),
            ("custom.conf", "conf"),
            (".gdbinit", "conf"),
            ("CODEOWNERS", "conf"),
            (".gitignore", "ignore"),
            (".dockerignore", "ignore"),
            (".clang-format-ignore", "ignore"),
            ("repo/.git/info/exclude", "ignore"),
            ("BUILD.bazel", "python"),
            ("rules.bzl", "python"),
            ("SConstruct", "python"),
            ("changes.diff", "diff"),
            ("fix.patch", "diff"),
            ("Web.config", "xml"),
            ("app.config", "xml"),
            ("App.exe.config", "xml"),
        ] {
            assert_eq!(
                default_resources.for_path(Path::new(file)).as_deref(),
                Some(expected),
                "{file}"
            );
        }
        for file in ["config", "settings.config"] {
            assert!(
                default_resources.for_path(Path::new(file)).is_none(),
                "{file}"
            );
        }

        let available = default_resources.available_languages();
        for (id, label, alias) in [
            ("ini", "INI", "dosini"),
            ("dotenv", "Dotenv", "env"),
            ("conf", "Config", "ssh"),
            ("ignore", "Ignore", "gitignore"),
            ("diff", "Diff", "patch"),
        ] {
            let opt = available
                .iter()
                .find(|opt| opt.id == id)
                .with_context(|| format!("missing language option {id}"))?;
            assert_eq!(opt.label.as_ref(), label);
            assert!(opt.aliases.iter().any(|item| item == alias), "{opt:?}");
        }

        let theme = HighlightTheme::default_dark();
        let md = "\
```diff
--- a/app.conf
+++ b/app.conf
@@ -1 +1 @@
-old
+new
```

```patch
+added line
```

```ini
[Unit]
Description=Test
```

```conf
listen 443;
```

```dotenv
export PORT=8080
```

```gitignore
!keep/*.log
```
";
        let mut md_highlighter = SyntaxHighlighter::new("markdown");
        assert!(md_highlighter.update(None, &Rope::from(md), None));
        let has_style = |needle: &str, capture: &str| {
            let start = md.find(needle).unwrap();
            let range = start..start + needle.len();
            md_highlighter
                .styles(&range, theme.as_ref())
                .iter()
                .any(|(span, style)| {
                    span.start <= range.start
                        && span.end >= range.end
                        && Some(*style) == theme.style(capture)
                })
        };
        assert!(has_style("--- a/app.conf", "title"));
        assert!(has_style("-old", "constant.diff.minus"));
        assert!(has_style("+new", "string.diff.plus"));
        assert!(has_style("+added line", "string.diff.plus"));
        assert!(has_style("Unit", "title"));
        assert!(has_style("Description", "property"));
        assert!(has_style("listen", "keyword"));
        assert!(has_style("443", "number"));
        assert!(has_style("export", "keyword"));
        assert!(has_style("PORT", "property"));
        assert!(has_style("*", "attribute"));

        // TextMate language packs override built-in ini/conf grammars cleanly.
        let fixture = tempfile::tempdir()?;
        let pack = fixture.path().join("language-packs").join("ini-override");
        write_test_pack(&pack, "ini", ".ini", "Custom INI", "customkw")?;
        let overridden = LanguageResources::load_with_home(None, Some(fixture.path()));
        let syntax = overridden
            .for_path(Path::new("settings.ini"))
            .context("override syntax")?;
        assert!(overridden.is_textmate_syntax(&syntax));
        assert!(highlights_keyword(&syntax, "customkw value\n", "customkw"));
        Ok(())
    }

    #[test]
    fn lean4_highlights_source_markdown_fences_and_picker_options() -> Result<()> {
        builtin::register_grammars();
        let resources = LanguageResources::default();
        assert_eq!(
            resources.for_path(Path::new("Proof.lean")).as_deref(),
            Some("lean4")
        );
        assert_eq!(resources.display_name_for_id("lean4"), "Lean 4");

        let available = resources.available_languages();
        let lean_options: Vec<_> = available.iter().filter(|opt| opt.id == "lean4").collect();
        assert_eq!(lean_options.len(), 1);
        assert_eq!(lean_options[0].label, "Lean 4");
        assert!(lean_options[0].aliases.iter().any(|alias| alias == "lean"));
        assert!(available.iter().all(|opt| opt.id != "lean"));

        let source = r#"/-- Doc comment -/
/- outer /- inner -/ after_inner -/
-- line comment
import Std
open Nat
namespace Demo
@[simp]
theorem add_demo (n : Nat) : ∀ m : Nat, n + m = m + n := by
  intro m
  · simpa only [Nat.add_comm] using m
  unfold Nat.add
  by_cases h : m = 0
  · split
    · change m = 0
    · nomatch h
  rw [Nat.add_comm]
  sorry
def helper (x' : Bool) : Prop :=
  let f := λ y => y
  let c := 'a'
  let s := "ok\n"
  let k := 42
  x' = true ∧ True
lemma todo_lemma : ∃ x : Nat, x = 0 := by
  generalizing k
  admit
#check helper
end Demo
"#;
        struct Capture<'a>(&'a str);
        impl HighlightStyleResolver for Capture<'_> {
            fn style(&self, name: &str) -> Option<HighlightStyle> {
                (name == self.0).then_some(HighlightStyle {
                    color: Some(rgb(0xffffff).into()),
                    ..Default::default()
                })
            }
        }

        let mut syntax = SyntaxHighlighter::new("lean4");
        assert!(syntax.update(None, &Rope::from(source), None));
        let has_capture =
            |highlighter: &SyntaxHighlighter, text: &str, needle: &str, capture: &str| {
                let start = text.find(needle).unwrap();
                let range = start..start + needle.len();
                highlighter
                    .styles(&range, &Capture(capture))
                    .iter()
                    .any(|(span, _)| span.start <= range.start && span.end >= range.end)
            };

        for (needle, capture) in [
            ("Doc comment", "comment.doc"),
            ("after_inner", "comment"),
            ("line comment", "comment"),
            ("import", "keyword"),
            ("open", "keyword"),
            ("namespace", "keyword"),
            ("simp", "attribute"),
            ("theorem", "keyword"),
            ("add_demo", "function"),
            ("Nat", "type"),
            ("∀", "keyword"),
            (":=", "operator"),
            ("by", "keyword"),
            ("intro", "keyword"),
            ("·", "keyword"),
            ("simpa", "keyword"),
            ("only", "keyword"),
            ("using", "keyword"),
            ("unfold", "keyword"),
            ("by_cases", "keyword"),
            ("split", "keyword"),
            ("change", "keyword"),
            ("nomatch", "keyword"),
            ("generalizing", "keyword"),
            ("rw", "keyword"),
            ("sorry", "lean.sorry"),
            ("def", "keyword"),
            ("Prop", "type"),
            ("λ", "keyword"),
            ("=>", "operator"),
            ("'a'", "string"),
            ("ok", "string"),
            ("42", "number"),
            ("∧", "operator"),
            ("lemma", "keyword"),
            ("∃", "keyword"),
            ("admit", "lean.sorry"),
            ("#check", "keyword"),
            ("end", "keyword"),
        ] {
            assert!(
                has_capture(&syntax, source, needle, capture),
                "missing {capture} for {needle}"
            );
        }

        let md = "\
```lean
theorem fence_lean : Nat := by
  rfl
```

```lean4
/- block -/
def fence_lean4 : Prop := sorry
```
";
        let mut md_highlighter = SyntaxHighlighter::new("markdown");
        assert!(md_highlighter.update(None, &Rope::from(md), None));
        for (needle, capture) in [
            ("theorem", "keyword"),
            ("rfl", "keyword"),
            ("block", "comment"),
            ("def", "keyword"),
            ("Prop", "type"),
            ("sorry", "lean.sorry"),
        ] {
            assert!(
                has_capture(&md_highlighter, md, needle, capture),
                "missing {capture} for {needle} in markdown fence"
            );
        }
        assert!(highlights_keyword("lean4", source, "theorem"));
        assert!(highlights_keyword("markdown", md, "theorem"));

        let doc_source = r#"-- plain `--` comment with `not_code` # NotHeading
/- plain block with `not_code2` -/
/-- # Section Title
Uses `Nat.add_comm`, **bold**, [Lean](https://lean-lang.org), $\alpha + \beta$, and {lean}`1 + 1`.
/- nested comment with `ignored_code` # IgnoredHeading -/
```lean
theorem doc_fence : Nat := by
  sorry
```
-/
/-! Module doc with `Nat.zero` -/
"#;
        let mut doc_syntax = SyntaxHighlighter::new("lean4");
        assert!(doc_syntax.update(None, &Rope::from(doc_source), None));
        for (needle, capture) in [
            ("Section Title", "title.markdown"),
            ("Nat.add_comm", "text.code.span.doc"),
            ("bold", "emphasis.strong"),
            ("Lean", "link_text"),
            ("https://lean-lang.org", "link_uri"),
            ("\\alpha + \\beta", "string.special"),
            ("lean", "attribute"),
            ("1 + 1", "text.code.span.doc"),
            ("theorem", "keyword"),
            ("sorry", "lean.sorry"),
            ("Nat.zero", "text.code.span.doc"),
        ] {
            assert!(
                has_capture(&doc_syntax, doc_source, needle, capture),
                "missing {capture} for {needle} in lean4 doc comment"
            );
        }
        for ignored in ["not_code", "not_code2", "ignored_code"] {
            let start = doc_source.find(ignored).unwrap();
            let range = start..start + ignored.len();
            assert!(
                doc_syntax
                    .styles(&range, &Capture("text.code.span.doc"))
                    .iter()
                    .all(|(_, style)| style.color.is_none()),
                "unexpected doc markup highlight on {ignored}"
            );
        }
        Ok(())
    }

    #[test]
    fn modeline_source_resolves_top_bottom_footer_and_custom_grammars() -> Result<()> {
        builtin::register_grammars();
        let home = tempfile::tempdir()?;
        let ext = home.path().join("language-packs/example");
        std::fs::create_dir_all(ext.join("syntaxes"))?;
        std::fs::write(
            ext.join("package.json"),
            json!({
                "contributes": {
                    "languages": [{
                        "id": "example",
                        "aliases": ["Example Lang", "exlang"],
                        "extensions": [".example"]
                    }],
                    "grammars": [{
                        "language": "example",
                        "scopeName": "source.example",
                        "path": "./syntaxes/example.tmLanguage.json"
                    }]
                }
            })
            .to_string(),
        )?;
        std::fs::write(
            ext.join("syntaxes/example.tmLanguage.json"),
            json!({
                "name": "Example",
                "scopeName": "source.example",
                "patterns": []
            })
            .to_string(),
        )?;

        let resources = LanguageResources::load_with_home(None, Some(home.path()));

        let top_vim =
            Rope::from("# comment\n# vim: set ft=yaml et:\nCompileFlags:\n  Add: [-Wall]\n");
        assert_eq!(
            resources.for_modeline_source(&top_vim),
            Some(("yaml", SharedString::from("yaml")))
        );

        let top_emacs = Rope::from("# -*- mode: toml -*-\nkey = 'value'\n");
        assert_eq!(
            resources.for_modeline_source(&top_emacs),
            Some(("toml", SharedString::from("toml")))
        );

        let bottom_vim = Rope::from(format!("{}# vim: ft=python\n", "line\n".repeat(12)));
        assert_eq!(
            resources.for_modeline_source(&bottom_vim),
            Some(("python", SharedString::from("python")))
        );

        let footer_emacs = Rope::from(format!(
            "{}# Local Variables:\n# mode: yaml\n# End:\n",
            "line\n".repeat(12)
        ));
        assert_eq!(
            resources.for_modeline_source(&footer_emacs),
            Some(("yaml", SharedString::from("yaml")))
        );

        let custom_alias = Rope::from("# vim: ft=exlang\n");
        let custom_syntax = resources.names.get("example").unwrap().clone();
        assert_eq!(
            resources.for_modeline_source(&custom_alias),
            Some(("example", custom_syntax))
        );

        let coding_only = Rope::from("# -*- coding: utf-8 -*-\nhello\n");
        assert_eq!(resources.for_modeline_source(&coding_only), None);
        let plain = Rope::from("just plain text\nwithout any modeline\n");
        assert_eq!(resources.for_modeline_source(&plain), None);

        let cjk_footer = Rope::from(format!(
            "{}012345678901234567890123通012345678901234\n",
            "line\n".repeat(12)
        ));
        assert_eq!(resources.for_modeline_source(&cjk_footer), None);
        assert_eq!(resources.for_modeline_line("# -*- 中文汉字 -*-"), None);
        assert_eq!(
            resources.for_modeline_line("# -*- mode: 中文汉字 -*-"),
            None
        );
        assert_eq!(
            resources.for_modeline_source(&Rope::from("# -*- 中文汉字 -*-\nhello\n")),
            None
        );
        Ok(())
    }
}

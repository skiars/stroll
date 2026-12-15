use std::{
    path::{Component, Path},
    sync::{Arc, Once},
};

use gpui_component::{
    highlighter::{GrammarConfig, IncrementalLanguageTokenizer, LanguageRegistry},
    input::{
        AutoClosingPair, BracketPair, IndentationRules, SyntaxContext,
        language_config::LanguageConfig,
    },
};

use super::{
    config_lexer::{self, ConfigKind},
    init_textmate_registry, textmate_tokens,
};

pub(super) fn for_path(path: &Path) -> Option<&'static str> {
    let filename = path.file_name()?.to_str()?.to_ascii_lowercase();
    if matches!(
        filename.as_str(),
        ".classpath"
            | ".cproject"
            | ".factorypath"
            | ".project"
            | "app.config"
            | "nuget.config"
            | "web.config"
    ) {
        return Some("xml");
    }
    if let Some((_, ext)) = filename.rsplit_once('.') {
        match ext {
            "dtd" | "ent" => return Some("dtd"),
            "ant" | "application" | "appxmanifest" | "ascx" | "atom" | "axml" | "bpmn"
            | "collada" | "cpt" | "csl" | "csproj" | "dae" | "dita" | "ditamap" | "djxml"
            | "dtml" | "fb2" | "fodg" | "fodp" | "fods" | "fodt" | "fsproj" | "fxml" | "glade"
            | "gpx" | "iml" | "isml" | "jats" | "jmx" | "kml" | "launch" | "manifest"
            | "mathml" | "menu" | "mxml" | "nuspec" | "opf" | "opml" | "osm" | "owl" | "plist"
            | "proj" | "props" | "pt" | "pubxml" | "qrc" | "rbxlx" | "rbxmx" | "rdf" | "resx"
            | "rng" | "rss" | "sch" | "shproj" | "sitemap" | "slnx" | "storyboard" | "svg"
            | "targets" | "tld" | "tmx" | "ui" | "vbproj" | "vcxproj" | "wixproj" | "wsdl"
            | "wxi" | "wxl" | "wxs" | "xaml" | "xbl" | "xht" | "xhtml" | "xib" | "xlf"
            | "xliff" | "xml" | "xoml" | "xpage" | "xpdl" | "xsd" | "xsl" | "xslt" | "xspf"
            | "xul" => return Some("xml"),
            "config" if filename.ends_with(".exe.config") || filename.ends_with(".dll.config") => {
                return Some("xml");
            }
            "filters" if filename.ends_with(".vcxproj.filters") => return Some("xml"),
            "user" if filename.ends_with(".csproj.user") || filename.ends_with(".pubxml.user") => {
                return Some("xml");
            }
            "vue" if path.extension().is_some_and(|extension| extension == "vue") => {
                return Some("vue");
            }
            _ => {}
        }
    }
    if let Some(language) = match_tail_components(path) {
        return Some(language);
    }
    match filename.as_str() {
        "cargo.lock" | "pipfile" | "poetry.lock" | "uv.lock" | "pdm.lock" | "gopkg.lock" => {
            return Some("toml");
        }
        ".clang-format" | ".clang-tidy" | ".clangd" | ".yamllint" | ".ansible-lint" | ".gemrc"
        | ".condarc" => return Some("yaml"),
        "flake.lock" | ".watchmanconfig" | ".firebaserc" | ".bowerrc" | ".markdownlintrc"
        | "composer.lock" | "pipfile.lock" => return Some("json"),
        ".eslintrc" | ".babelrc" | ".prettierrc" | "bun.lock" | ".jshintrc" | ".swcrc"
        | ".parcelrc" | ".stylelintrc" | ".nycrc" => return Some("jsonc"),
        ".gitconfig" | ".gitmodules" | ".editorconfig" | "php.ini" | "my.cnf" | "smb.conf"
        | "pacman.conf" | "pip.conf" | "pypirc" | ".pypirc" | ".hgrc" | "hgrc" | ".flake8"
        | ".pylintrc" | "pylintrc" | ".coveragerc" | ".pycodestyle" => return Some("ini"),
        ".env" | "os-release" | "lsb-release" | "machine-info" | "locale.conf"
        | "vconsole.conf" | "environment" | ".flaskenv" => return Some("dotenv"),
        "ssh_config" | "sshd_config" | "nginx.conf" | "haproxy.cfg" | "tmux.conf"
        | ".tmux.conf" | "resolv.conf" | "hosts" | "hosts.allow" | "hosts.deny" | "fstab"
        | "crypttab" | "crontab" | "sudoers" | "nsswitch.conf" | "limits.conf"
        | "logrotate.conf" | "ld.so.conf" | "sysctl.conf" | ".npmrc" | ".yarnrc" | ".curlrc"
        | ".wgetrc" | ".inputrc" | ".screenrc" | ".nanorc" | ".dircolors" | "xresources"
        | ".xresources" | ".gitattributes" | ".gdbinit" | ".lldbinit" | ".ripgreprc"
        | "codeowners" => return Some("conf"),
        ".gitignore"
        | ".dockerignore"
        | ".ignore"
        | ".rgignore"
        | ".fdignore"
        | ".npmignore"
        | ".eslintignore"
        | ".prettierignore"
        | ".hgignore"
        | ".clang-format-ignore"
        | ".agignore"
        | ".stylelintignore"
        | ".helmignore"
        | ".terraformignore"
        | ".gcloudignore"
        | ".vercelignore"
        | ".cursorignore"
        | ".vscodeignore"
        | ".bzrignore"
        | ".cvsignore"
        | ".p4ignore"
        | ".stignore" => return Some("ignore"),
        "sconstruct" | "sconscript" | "wscript" | "build.bazel" | "workspace.bazel"
        | "module.bazel" | "tiltfile" => return Some("python"),
        _ if filename.starts_with(".env.") => return Some("dotenv"),
        _ => {}
    }
    match filename.rsplit_once('.')?.1 {
        "ini" | "cfg" | "inf" | "reg" | "desktop" | "directory" | "flatpakref" | "service"
        | "socket" | "timer" | "mount" | "automount" | "swap" | "target" | "path" | "slice"
        | "scope" | "network" | "netdev" | "link" | "dnssd" | "nspawn" => Some("ini"),
        "env" | "properties" | "sysctl" => Some("dotenv"),
        "conf" | "cnf" => Some("conf"),
        "diff" | "patch" => Some("diff"),
        "lean" => Some("lean4"),
        "bzl" => Some("python"),
        _ => None,
    }
}

fn match_tail_components(path: &Path) -> Option<&'static str> {
    let mut parts = path
        .components()
        .rev()
        .filter_map(|component| match component {
            Component::Normal(name) => name.to_str().map(str::to_ascii_lowercase),
            _ => None,
        });
    let file = parts.next()?;
    let parent = parts.next();
    let grandparent = parts.next();
    match (grandparent.as_deref(), parent.as_deref(), file.as_str()) {
        (_, Some(".ssh" | "ssh"), "config") => Some("conf"),
        (_, Some(".git" | "git"), "config") => Some("ini"),
        (Some(".git"), Some("info"), "exclude") => Some("ignore"),
        (_, Some(".aws"), "config" | "credentials") => Some("ini"),
        (_, Some(".kube"), "config") => Some("yaml"),
        (_, Some(".cargo"), "config" | "credentials") => Some("toml"),
        _ => None,
    }
}

pub(super) fn register_grammars() {
    static GRAMMARS: Once = Once::new();
    GRAMMARS.call_once(|| {
        let registry = LanguageRegistry::singleton();
        registry.register(
            "vue",
            &GrammarConfig::new(
                "vue",
                tree_sitter_vue_next::LANGUAGE.into(),
                ["javascript", "typescript", "tsx", "css", "scss", "less"]
                    .map(Into::into)
                    .to_vec(),
                include_str!("vue_highlights.scm"),
                include_str!("vue_injections.scm"),
                "",
            ),
        );
        registry.register(
            "scss",
            &GrammarConfig::new(
                "scss",
                arborium_scss::language().into(),
                vec![],
                &arborium_scss::HIGHLIGHTS_QUERY,
                "",
                "",
            ),
        );
        registry.register(
            "less",
            &GrammarConfig::new(
                "less",
                tree_sitter_less::language(),
                vec![],
                tree_sitter_less::HIGHLIGHTS_QUERY,
                "",
                "",
            ),
        );
        for (name, language, highlights) in [
            (
                "xml",
                tree_sitter_xml::LANGUAGE_XML,
                tree_sitter_xml::XML_HIGHLIGHT_QUERY,
            ),
            (
                "dtd",
                tree_sitter_xml::LANGUAGE_DTD,
                tree_sitter_xml::DTD_HIGHLIGHT_QUERY,
            ),
        ] {
            registry.register(
                name,
                &GrammarConfig::new(name, language.into(), vec![], highlights, "", ""),
            );
        }
        for (id, kind) in [
            ("ini", ConfigKind::Ini),
            ("dotenv", ConfigKind::Dotenv),
            ("conf", ConfigKind::Conf),
            ("ignore", ConfigKind::Ignore),
            ("diff", ConfigKind::Diff),
        ] {
            registry.register(id, &GrammarConfig::plain(id));
            registry.register_incremental_tokenizer(id, config_lexer::tokenizer(kind));
        }
        let mut lean_registry = giallo::Registry::default();
        lean_registry
            .add_grammar_from_bytes(include_bytes!("lean4.tmLanguage.json"))
            .expect("valid built-in Lean 4 TextMate grammar");
        let palette =
            init_textmate_registry(&mut lean_registry).expect("valid built-in TextMate scopes");
        let tokenizer = textmate_tokens::Tokenizer {
            registry: Arc::new(lean_registry),
            grammar: "lean4".into(),
            palette,
        };
        let lean_tokenize: IncrementalLanguageTokenizer =
            Arc::new(move |source, previous, cancelled| {
                tokenizer.tokenize(source, previous, cancelled)
            });
        for id in ["lean4", "lean"] {
            registry.register(id, &GrammarConfig::plain(id));
            registry.register_incremental_tokenizer(id, lean_tokenize.clone());
        }
    });
}

pub(super) fn install(cx: &mut gpui::App) {
    register_grammars();
    gpui_component::input::set_language_config("vue", vue_editing(), cx);
    gpui_component::input::set_language_config("lean4", lean4_editing(), cx);
    let hash_config = hash_comment_editing();
    for id in ["ini", "dotenv", "conf", "ignore"] {
        gpui_component::input::set_language_config(id, hash_config.clone(), cx);
    }
}

fn lean4_editing() -> LanguageConfig {
    LanguageConfig::default()
        .line_comment("--")
        .brackets([
            BracketPair::new("(", ")"),
            BracketPair::new("{", "}"),
            BracketPair::new("[", "]"),
            BracketPair::new("⟨", "⟩"),
            BracketPair::new("«", "»"),
        ])
        .auto_closing_pairs(
            [
                AutoClosingPair::new("(", ")"),
                AutoClosingPair::new("[", "]"),
                AutoClosingPair::new("{", "}"),
                AutoClosingPair::new("⟨", "⟩"),
                AutoClosingPair::new("«", "»"),
                AutoClosingPair::new("\"", "\""),
            ]
            .into_iter()
            .map(|pair| pair.not_in([SyntaxContext::String, SyntaxContext::Comment])),
        )
        .indentation_rules(IndentationRules::new(
            regex::Regex::new(
                r"^\s*(?:(?:[^-\s]|-[^-])(?:[^-]|-[^-])*)?(?:\b(?:by|where|do|with)\b|:=|=>|[({\[]|⟨)\s*(?:--.*)?$",
            )
            .unwrap(),
            regex::Regex::new(r"^\s*[)}\]⟩]").unwrap(),
        ))
}

fn hash_comment_editing() -> LanguageConfig {
    let mut config = LanguageConfig::default().line_comment("#");
    config.brackets.extend([
        BracketPair::new("[", "]"),
        BracketPair::new("{", "}"),
        BracketPair::new("(", ")"),
    ]);
    config.auto_closing_pairs.as_mut().unwrap().extend([
        AutoClosingPair::new("\"", "\"").not_in([SyntaxContext::String, SyntaxContext::Comment]),
        AutoClosingPair::new("'", "'").not_in([SyntaxContext::String, SyntaxContext::Comment]),
        AutoClosingPair::new("[", "]").not_in([SyntaxContext::String, SyntaxContext::Comment]),
        AutoClosingPair::new("{", "}").not_in([SyntaxContext::String, SyntaxContext::Comment]),
    ]);
    config
}

fn vue_editing() -> LanguageConfig {
    let mut config = LanguageConfig::default();
    config.brackets.push(BracketPair::new(">", "</"));
    config.auto_closing_pairs.as_mut().unwrap().extend([
        AutoClosingPair::new("`", "`").not_in([SyntaxContext::String, SyntaxContext::Comment]),
        AutoClosingPair::new("<!--", "-->").not_in([SyntaxContext::String, SyntaxContext::Comment]),
    ]);
    config.indentation_rules(IndentationRules::new(
        regex::Regex::new(r#"(?:[({\[]|<[A-Za-z][A-Za-z0-9_.:-]*(?:\s+[^<>]*[^/<>])?>)\s*$"#)
            .unwrap(),
        regex::Regex::new(r"^\s*(?:[)}\]]|</)").unwrap(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lean4_indentation_rules_match_proof_and_block_openers() {
        let rules = lean4_editing().indentation_rules.unwrap();
        let increase = rules.increase_indent_pattern.as_ref().unwrap();
        let decrease = rules.decrease_indent_pattern.as_ref().unwrap();
        for line in [
            "theorem foo : True := by",
            "theorem foo : True := by -- start proof",
            "def f (x : Nat) : Nat :=",
            "  | 0 =>",
            "  match x with",
            "  where",
            "  do",
            "  ⟨",
        ] {
            assert!(
                increase.is_match(line),
                "expected increase match for {line:?}"
            );
        }
        for line in [
            "-- theorem foo : True := by",
            "  -- comment ending with where",
            "def f : Nat := 42",
            "  | 0 => x",
            "theorem foo : True := trivial",
        ] {
            assert!(
                !increase.is_match(line),
                "did not expect increase match for {line:?}"
            );
        }
        for line in ["}", "  )", "  ]", "  ⟩"] {
            assert!(
                decrease.is_match(line),
                "expected decrease match for {line:?}"
            );
        }
    }
}

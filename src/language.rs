pub(crate) mod external;
pub(crate) mod packs;
#[cfg(feature = "desktop")]
pub(crate) mod resources;
pub(crate) mod tools;
mod vue;
pub(crate) mod worktree;

use serde_json::{Value, json};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::Command,
};

pub(crate) fn language_home() -> Option<PathBuf> {
    std::env::var_os("STROLL_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".stroll")))
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum LanguageServer {
    Rust,
    Clangd,
    TypeScript,
    Python,
    Vue,
    Html,
    Json,
    Tombi,
    Yaml,
    Marksman,
    Lean,
}

#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct BuiltinProject {
    pub(crate) server: LanguageServer,
    pub(crate) root: PathBuf,
    pub(crate) language_id: String,
}

impl BuiltinProject {
    pub(crate) fn resolve(
        repository: &Path,
        file: &Path,
        excluded: &[LanguageServer],
        language: Option<&str>,
    ) -> Option<Self> {
        let (server, language_id) = if let Some(language) = language {
            LanguageServer::ALL.into_iter().find_map(|server| {
                server
                    .languages()
                    .iter()
                    .find_map(|(_, id)| (*id == language).then_some((server, *id)))
            })?
        } else {
            LanguageServer::for_path(file)?
        };
        if server == LanguageServer::TypeScript
            && !excluded.contains(&LanguageServer::Vue)
            && let Some(root) = vue::project_root(repository, file)
        {
            return Some(Self {
                server: LanguageServer::Vue,
                root,
                language_id: language_id.into(),
            });
        }
        (!excluded.contains(&server)).then(|| Self {
            server,
            root: server.project_root(repository, file),
            language_id: language_id.into(),
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn resolve_standalone(
        file: &Path,
        excluded: &[LanguageServer],
        language: Option<&str>,
    ) -> Option<Self> {
        let (server, language_id) = if let Some(language) = language {
            LanguageServer::ALL.into_iter().find_map(|server| {
                server
                    .languages()
                    .iter()
                    .find_map(|(_, id)| (*id == language).then_some((server, *id)))
            })?
        } else {
            LanguageServer::for_path(file)?
        };
        if server == LanguageServer::TypeScript
            && !excluded.contains(&LanguageServer::Vue)
            && let Some(root) = vue::standalone_project_root(file)
        {
            return Some(Self {
                server: LanguageServer::Vue,
                root,
                language_id: language_id.into(),
            });
        }
        if excluded.contains(&server) {
            return None;
        }
        let root = server.standalone_project_root(file)?;
        Some(Self {
            server,
            root,
            language_id: language_id.into(),
        })
    }
}

#[cfg(feature = "desktop")]
pub(crate) fn lsp_language_id(editor_language: &str) -> &str {
    match editor_language {
        "tsx" => "typescriptreact",
        _ => editor_language,
    }
}

#[cfg(feature = "desktop")]
pub(crate) enum CommandSource {
    Environment(&'static str),
    Config,
    Path,
}

impl LanguageServer {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Rust => "rust-analyzer",
            Self::Clangd => "clangd",
            Self::TypeScript => "tsc",
            Self::Python => "pylsp",
            Self::Vue => "vue-language-server",
            Self::Html => "vscode-html-language-server",
            Self::Json => "vscode-json-language-server",
            Self::Tombi => "tombi",
            Self::Yaml => "yaml-language-server",
            Self::Marksman => "marksman",
            Self::Lean => "lake",
        }
    }

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Yaml => "yaml",
            Self::Lean => "lean4",
            _ => self.name(),
        }
    }

    pub(crate) const ALL: [Self; 11] = [
        Self::Rust,
        Self::Clangd,
        Self::TypeScript,
        Self::Python,
        Self::Vue,
        Self::Html,
        Self::Json,
        Self::Tombi,
        Self::Yaml,
        Self::Marksman,
        Self::Lean,
    ];

    pub(crate) fn languages(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Rust => &[(".rs", "rust")],
            Self::Clangd => &[
                (".c", "c"),
                (".C", "cpp"),
                (".cc", "cpp"),
                (".cpp", "cpp"),
                (".cxx", "cpp"),
                (".h", "cpp"),
                (".hh", "cpp"),
                (".hpp", "cpp"),
                (".hxx", "cpp"),
                (".m", "objective-c"),
                (".mm", "objective-cpp"),
            ],
            Self::TypeScript => &[
                (".ts", "typescript"),
                (".mts", "typescript"),
                (".cts", "typescript"),
                (".tsx", "typescriptreact"),
                (".js", "javascript"),
                (".mjs", "javascript"),
                (".cjs", "javascript"),
                (".jsx", "javascriptreact"),
            ],
            Self::Python => &[(".py", "python"), (".pyi", "python")],
            Self::Vue => &[(".vue", "vue")],
            Self::Html => &[(".html", "html"), (".htm", "html")],
            Self::Json => &[(".json", "json"), (".jsonc", "jsonc")],
            Self::Tombi => &[(".toml", "toml")],
            Self::Yaml => &[(".yaml", "yaml"), (".yml", "yaml")],
            Self::Marksman => &[(".md", "markdown"), (".markdown", "markdown")],
            Self::Lean => &[(".lean", "lean4")],
        }
    }

    pub fn for_path(path: &Path) -> Option<(Self, &'static str)> {
        let extension = path.extension()?.to_str()?;
        Self::ALL.into_iter().find_map(|server| {
            server.languages().iter().find_map(|(suffix, id)| {
                let suffix = suffix.strip_prefix('.')?;
                (suffix == extension
                    || (server == Self::Marksman && suffix.eq_ignore_ascii_case(extension)))
                .then_some((server, *id))
            })
        })
    }

    #[cfg(feature = "desktop")]
    pub fn command(self) -> Command {
        self.local_command("").expect("valid default LSP command").0
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn local_command(self, configured: &str) -> Option<(Command, CommandSource)> {
        if let Some(variable) = self.executable_variable()
            && let Some(value) = std::env::var_os(variable)
        {
            return Some((
                self.environment_command(value),
                CommandSource::Environment(variable),
            ));
        }
        if !configured.is_empty() {
            let words = parse_command_line(configured)?;
            let (program, args) = words.split_first()?;
            let mut command = crate::process::background(program);
            command.args(args);
            return Some((command, CommandSource::Config));
        }
        Some((self.default_command(), CommandSource::Path))
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn local_display_name_for_root(self, configured: &str, root: &Path) -> String {
        let (command, source) = self
            .local_command(configured)
            .expect("startup LSP configuration was validated");
        let command = match source {
            CommandSource::Path => self.default_command_for_root(root),
            _ => command,
        };
        command.get_program().to_string_lossy().into_owned()
    }

    pub(crate) fn executable_variable(self) -> Option<&'static str> {
        Some(match self {
            Self::Rust => "STROLL_RUST_ANALYZER",
            Self::Clangd => "STROLL_CLANGD",
            Self::TypeScript => "STROLL_TYPESCRIPT_LSP",
            Self::Python => "STROLL_PYTHON_LSP",
            Self::Vue => return None,
            Self::Html => "STROLL_HTML_LSP",
            Self::Json => "STROLL_JSON_LSP",
            Self::Tombi => "STROLL_TOMBI_LSP",
            Self::Yaml => "STROLL_YAML_LSP",
            Self::Marksman => "STROLL_MARKSMAN",
            Self::Lean => "STROLL_LEAN_LSP",
        })
    }

    pub(crate) fn command_for(self, executable: OsString) -> Command {
        let mut command = crate::process::background(executable);
        command.args(self.default_arguments());
        command
    }

    pub(crate) fn environment_command(self, executable: OsString) -> Command {
        if self == Self::TypeScript {
            let mut command = crate::process::background(executable);
            command.arg("--stdio");
            command
        } else if self == Self::Lean {
            let args: &[&str] = match Path::new(&executable)
                .file_stem()
                .and_then(|stem| stem.to_str())
            {
                Some(stem) if stem.eq_ignore_ascii_case("lake") => &["serve"],
                Some(stem) if stem.eq_ignore_ascii_case("lean") => &["--server"],
                _ => self.default_arguments(),
            };
            let mut command = crate::process::background(executable);
            command.args(args);
            command
        } else {
            self.command_for(executable)
        }
    }

    pub(crate) fn default_command(self) -> Command {
        match self {
            Self::Html | Self::Json | Self::Yaml if cfg!(windows) => {
                self.command_for(format!("{}.cmd", self.name()).into())
            }
            _ => self.command_for(self.name().into()),
        }
    }

    pub(crate) fn default_command_for_root(self, root: &Path) -> Command {
        if self == Self::Lean {
            if root.join("lakefile.toml").is_file() || root.join("lakefile.lean").is_file() {
                return self.command_for("lake".into());
            }
            let mut command = crate::process::background("lean");
            command.arg("--server");
            return command;
        }
        self.default_command()
    }

    pub(crate) fn default_arguments(self) -> &'static [&'static str] {
        match self {
            Self::TypeScript => &["--lsp", "--stdio"],
            Self::Html | Self::Json | Self::Yaml | Self::Vue => &["--stdio"],
            Self::Tombi => &["lsp"],
            Self::Marksman => &["server"],
            Self::Lean => &["serve"],
            _ => &[],
        }
    }

    pub(crate) fn workspace_settings(self) -> Option<Value> {
        (self == Self::Yaml).then(|| json!({"yaml": {"format": {"enable": true}}}))
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn lsp_options(self) -> crate::lsp::ServerOptions {
        let mut options = crate::lsp::ServerOptions::new(
            self.initialization_options(),
            self.workspace_settings(),
            true,
        );
        if self == Self::Lean {
            options.request_timeout = std::time::Duration::from_secs(30);
        }
        options
    }

    pub fn project_root(self, repository: &Path, file: &Path) -> PathBuf {
        if self == Self::Vue {
            return vue::project_root(repository, file).unwrap_or_else(|| repository.to_owned());
        }
        let markers: &[_] = match self {
            Self::Rust | Self::Html | Self::Json | Self::Tombi | Self::Yaml => {
                return repository.to_owned();
            }
            Self::Clangd => &["compile_commands.json", "compile_flags.txt", ".clangd"],
            Self::TypeScript => &["tsconfig.json", "jsconfig.json", "package.json"],
            Self::Python => &["pyproject.toml", "setup.py"],
            Self::Marksman => &[".marksman.toml"],
            Self::Lean => &["lakefile.toml", "lakefile.lean", "lean-toolchain"],
            Self::Vue => unreachable!(),
        };
        // Let rust-analyzer discover the whole Cargo workspace. For other servers,
        // prefer the nearest project configuration, staying inside the repository.
        for directory in repository
            .join(file)
            .ancestors()
            .skip(1)
            .take_while(|path| *path != repository)
        {
            if markers
                .iter()
                .any(|marker| directory.join(marker).is_file())
            {
                return directory.to_owned();
            }
        }
        repository.to_owned()
    }

    #[cfg(feature = "desktop")]
    pub fn standalone_project_root(self, file: &Path) -> Option<PathBuf> {
        if self == Self::Rust {
            if is_toolchain_cache_path(file) {
                return None;
            }
            let mut nearest_cargo: Option<PathBuf> = None;
            let mut workspace_cargo: Option<PathBuf> = None;
            for directory in file.ancestors().skip(1) {
                let manifest = directory.join("Cargo.toml");
                if manifest.is_file() {
                    if nearest_cargo.is_none() {
                        nearest_cargo = Some(directory.to_owned());
                    }
                    if std::fs::read_to_string(&manifest)
                        .is_ok_and(|content| content.contains("[workspace]"))
                    {
                        workspace_cargo = Some(directory.to_owned());
                    }
                }
            }
            return workspace_cargo
                .or(nearest_cargo)
                .or_else(|| file.parent().map(Path::to_owned));
        }
        if self == Self::Vue {
            return vue::standalone_project_root(file)
                .or_else(|| file.parent().map(Path::to_owned));
        }
        let markers: &[_] = match self {
            Self::Html | Self::Json | Self::Tombi | Self::Yaml => {
                return standalone_git_root(file).or_else(|| file.parent().map(Path::to_owned));
            }
            Self::Clangd => &["compile_commands.json", "compile_flags.txt", ".clangd"],
            Self::TypeScript => &["tsconfig.json", "jsconfig.json", "package.json"],
            Self::Python => &["pyproject.toml", "setup.py"],
            Self::Marksman => &[".marksman.toml"],
            Self::Lean => &["lakefile.toml", "lakefile.lean", "lean-toolchain"],
            Self::Rust | Self::Vue => unreachable!(),
        };
        for directory in file.ancestors().skip(1) {
            if markers
                .iter()
                .any(|marker| directory.join(marker).is_file())
            {
                return Some(directory.to_owned());
            }
            if directory.join(".git").exists() {
                return Some(directory.to_owned());
            }
        }
        file.parent().map(Path::to_owned)
    }

    pub fn initialization_options(self) -> Value {
        match self {
            Self::Rust => json!({
                "checkOnSave": false,
                "cargo": { "buildScripts": { "enable": false } },
                "procMacro": { "enable": false }
            }),
            Self::TypeScript => json!({ "disableAutomaticTypingAcquisition": true }),
            Self::Html | Self::Json => json!({ "provideFormatter": true }),
            _ => Value::Null,
        }
    }
}

#[cfg(feature = "desktop")]
fn standalone_git_root(file: &Path) -> Option<PathBuf> {
    file.ancestors()
        .skip(1)
        .find(|directory| directory.join(".git").exists())
        .map(Path::to_owned)
}

#[cfg(feature = "desktop")]
fn is_toolchain_cache_path(path: &Path) -> bool {
    let parts: Vec<_> = path
        .components()
        .filter_map(|part| match part {
            std::path::Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect();
    parts.windows(2).any(|pair| {
        matches!(
            pair,
            [".cargo", "registry" | "git"] | [".rustup", "toolchains"]
        )
    })
}

#[cfg(feature = "desktop")]
pub(crate) fn parse_command_line(line: &str) -> Option<Vec<String>> {
    if line.contains(char::is_control) {
        return None;
    }
    let words = shlex::split(line)?;
    let program = words.first().filter(|program| !program.trim().is_empty())?;
    let program = Path::new(program);
    (program.is_absolute() || program.file_name() == Some(program.as_os_str())).then_some(words)
}

#[cfg(all(test, feature = "desktop"))]
mod tests {
    use super::*;
    use anyhow::Result;

    #[test]
    fn builtin_project_routes_files_with_their_package_and_respects_overrides() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let repository = fixture.path();
        let app = repository.join("packages/app");
        let plain = repository.join("packages/plain");
        std::fs::create_dir_all(app.join("src"))?;
        std::fs::create_dir_all(&plain)?;
        std::fs::write(
            app.join("package.json"),
            r#"{"devDependencies":{"nuxt":"^4"}}"#,
        )?;
        std::fs::write(plain.join("tsconfig.json"), "{}")?;

        let resolve = |path: &str, excluded: &[LanguageServer]| {
            BuiltinProject::resolve(repository, Path::new(path), excluded, None)
        };
        for (file, language_id) in [
            ("packages/app/src/App.vue", "vue"),
            ("packages/app/src/main.ts", "typescript"),
            ("packages/app/src/View.tsx", "typescriptreact"),
            ("packages/app/src/init.js", "javascript"),
        ] {
            assert_eq!(
                resolve(file, &[]),
                Some(BuiltinProject {
                    server: LanguageServer::Vue,
                    root: app.clone(),
                    language_id: language_id.into(),
                })
            );
        }
        for (file, root, excluded) in [
            ("packages/plain/main.ts", plain, &[][..]),
            ("packages/app/src/main.ts", app, &[LanguageServer::Vue]),
        ] {
            assert_eq!(
                resolve(file, excluded),
                Some(BuiltinProject {
                    server: LanguageServer::TypeScript,
                    root,
                    language_id: "typescript".into(),
                })
            );
        }
        assert!(resolve("packages/app/src/App.vue", &[LanguageServer::Vue]).is_none());
        assert!(resolve("packages/plain/main.ts", &[LanguageServer::TypeScript]).is_none());
        let manual = BuiltinProject::resolve(
            repository,
            Path::new("packages/plain/component.txt"),
            &[],
            Some(lsp_language_id("tsx")),
        )
        .unwrap();
        assert_eq!(manual.server, LanguageServer::TypeScript);
        assert_eq!(manual.language_id, "typescriptreact");
        assert_eq!(manual.root, repository.join("packages/plain"));
        Ok(())
    }

    #[test]
    fn marksman_uses_the_nearest_project_marker() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path();
        let docs = root.join("docs");
        std::fs::create_dir_all(docs.join("guide"))?;
        std::fs::write(docs.join(".marksman.toml"), "")?;
        for (path, expected) in [("README.md", root), ("docs/guide/part.MARKDOWN", &docs)] {
            let path = Path::new(path);
            let project = BuiltinProject::resolve(root, path, &[], None).unwrap();
            assert_eq!(project.server, LanguageServer::Marksman);
            assert_eq!(project.language_id, "markdown");
            assert_eq!(project.root, expected);
            assert!(
                BuiltinProject::resolve(root, path, &[LanguageServer::Marksman], None).is_none()
            );
        }
        assert_eq!(LanguageServer::Marksman.default_arguments(), ["server"]);
        Ok(())
    }

    #[test]
    fn html_is_a_builtin_stdio_server_for_html_documents() {
        let root = Path::new("/worktree");
        let server = LanguageServer::Html;
        for file in ["public/index.html", "public/about.htm"] {
            let path = Path::new(file);
            let project = BuiltinProject::resolve(root, path, &[], None).unwrap();
            assert_eq!(project.server, server);
            assert_eq!(project.language_id, "html");
            assert_eq!(project.root, root);
            assert!(BuiltinProject::resolve(root, path, &[server], None).is_none());
        }
        assert!(LanguageServer::for_path(Path::new("page.xhtml")).is_none());
        let command = server.default_command();
        assert_eq!(command.get_args().collect::<Vec<_>>(), ["--stdio"]);
        assert_eq!(server.initialization_options()["provideFormatter"], true);
    }

    #[test]
    fn parses_lsp_program_and_arguments() {
        let executable = if cfg!(windows) {
            r"C:\Program Files\Node\tsc.cmd"
        } else {
            "/opt/Node Tools/tsc"
        };
        let command = format!("'{executable}' --lsp --stdio --log 'name with spaces'");
        assert_eq!(
            parse_command_line(&command).unwrap(),
            [executable, "--lsp", "--stdio", "--log", "name with spaces"]
        );
        assert_eq!(
            parse_command_line("tsc --lsp --stdio").unwrap(),
            ["tsc", "--lsp", "--stdio"]
        );
        for invalid in [
            "'' --stdio",
            "'  ' --stdio",
            "tsc \"--stdio",
            "tsc\n--stdio",
            "",
        ] {
            assert!(parse_command_line(invalid).is_none(), "{invalid:?}");
        }
    }

    #[test]
    fn lean_resolves_project_markers_and_selects_lake_or_lean_server() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path();
        let pkg_toml = root.join("pkg_toml");
        let pkg_lean = root.join("pkg_lean");
        let pkg_toolchain = root.join("pkg_toolchain");
        let standalone = root.join("standalone");
        for dir in [&pkg_toml, &pkg_lean, &pkg_toolchain, &standalone] {
            std::fs::create_dir_all(dir.join("src"))?;
        }
        std::fs::write(pkg_toml.join("lakefile.toml"), "")?;
        std::fs::write(pkg_lean.join("lakefile.lean"), "")?;
        std::fs::write(
            pkg_toolchain.join("lean-toolchain"),
            "leanprover/lean4:v4.14.0\n",
        )?;

        for (file, expected_root) in [
            ("pkg_toml/src/Main.lean", &pkg_toml),
            ("pkg_lean/src/Main.lean", &pkg_lean),
            ("pkg_toolchain/src/Main.lean", &pkg_toolchain),
            ("standalone/src/Main.lean", &root.to_path_buf()),
        ] {
            let path = Path::new(file);
            let project = BuiltinProject::resolve(root, path, &[], None).unwrap();
            assert_eq!(project.server, LanguageServer::Lean);
            assert_eq!(project.language_id, "lean4");
            assert_eq!(project.root, *expected_root);
            assert!(BuiltinProject::resolve(root, path, &[LanguageServer::Lean], None).is_none());
        }

        let cmd_args = |cmd: &Command| -> (String, Vec<String>) {
            (
                cmd.get_program().to_string_lossy().into_owned(),
                cmd.get_args()
                    .map(|arg| arg.to_string_lossy().into_owned())
                    .collect(),
            )
        };
        assert_eq!(
            cmd_args(&LanguageServer::Lean.default_command_for_root(&pkg_toml)),
            ("lake".into(), vec!["serve".into()])
        );
        assert_eq!(
            cmd_args(&LanguageServer::Lean.default_command_for_root(&pkg_lean)),
            ("lake".into(), vec!["serve".into()])
        );
        assert_eq!(
            cmd_args(&LanguageServer::Lean.default_command_for_root(&pkg_toolchain)),
            ("lean".into(), vec!["--server".into()])
        );
        assert_eq!(
            cmd_args(&LanguageServer::Lean.default_command_for_root(root)),
            ("lean".into(), vec!["--server".into()])
        );
        assert_eq!(
            cmd_args(&LanguageServer::Lean.environment_command("/opt/bin/lake".into())),
            ("/opt/bin/lake".into(), vec!["serve".into()])
        );
        assert_eq!(
            cmd_args(&LanguageServer::Lean.environment_command("/opt/bin/lean".into())),
            ("/opt/bin/lean".into(), vec!["--server".into()])
        );
        assert_eq!(
            cmd_args(&LanguageServer::Lean.environment_command("/opt/bin/lean-wrapper".into())),
            ("/opt/bin/lean-wrapper".into(), vec!["serve".into()])
        );
        let lean_options = LanguageServer::Lean.lsp_options();
        assert_eq!(lean_options.initialize_timeout, None);
        assert_eq!(
            lean_options.slow_startup_delay,
            std::time::Duration::from_secs(30)
        );
        assert_eq!(
            lean_options.request_timeout,
            std::time::Duration::from_secs(30)
        );
        if std::env::var_os("STROLL_LEAN_LSP").is_none() {
            assert_eq!(
                LanguageServer::Lean.local_display_name_for_root("", &pkg_toml),
                "lake"
            );
            assert_eq!(
                LanguageServer::Lean.local_display_name_for_root("", root),
                "lean"
            );
            assert_eq!(
                LanguageServer::Lean.local_display_name_for_root("/custom/lean-lsp", root),
                "/custom/lean-lsp"
            );
        }
        let rust_options = LanguageServer::Rust.lsp_options();
        assert_eq!(rust_options.initialize_timeout, None);
        assert_eq!(
            rust_options.slow_startup_delay,
            std::time::Duration::from_secs(30)
        );
        assert_eq!(
            rust_options.request_timeout,
            std::time::Duration::from_secs(4)
        );
        Ok(())
    }

    #[test]
    fn standalone_rust_prefers_cargo_workspace_root_and_excludes_toolchain_caches() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path();

        let ws_root = root.join("workspace");
        let member = ws_root.join("crates/app");
        let member_src = member.join("src");
        std::fs::create_dir_all(&member_src)?;
        std::fs::write(
            ws_root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/app\"]\n",
        )?;
        std::fs::write(
            member.join("Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        )?;
        let main_rs = member_src.join("main.rs");
        std::fs::write(&main_rs, "fn main() {}\n")?;

        let project = BuiltinProject::resolve_standalone(&main_rs, &[], None).unwrap();
        assert_eq!(project.server, LanguageServer::Rust);
        assert_eq!(project.language_id, "rust");
        assert_eq!(project.root, ws_root);

        let single = root.join("single/src");
        std::fs::create_dir_all(&single)?;
        std::fs::write(
            root.join("single/Cargo.toml"),
            "[package]\nname = \"single\"\n",
        )?;
        let lib_rs = single.join("lib.rs");
        std::fs::write(&lib_rs, "pub fn hi() {}\n")?;
        let single_proj = BuiltinProject::resolve_standalone(&lib_rs, &[], None).unwrap();
        assert_eq!(single_proj.root, root.join("single"));

        for cached in [
            root.join("home/.cargo/registry/src/index/foo-0.1.0/src/lib.rs"),
            root.join("home/.cargo/git/checkouts/bar/abc/src/lib.rs"),
            root.join(
                "home/.rustup/toolchains/stable/lib/rustlib/src/rust/library/core/src/lib.rs",
            ),
        ] {
            std::fs::create_dir_all(cached.parent().unwrap())?;
            std::fs::write(&cached, "pub fn dep() {}\n")?;
            assert!(
                BuiltinProject::resolve_standalone(&cached, &[], None).is_none(),
                "expected toolchain cache path {cached:?} to be excluded from standalone LSP"
            );
        }
        Ok(())
    }
}

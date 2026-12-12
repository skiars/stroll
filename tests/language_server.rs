use std::{fs, process::Command, time::Duration};

use anyhow::{Context, Result, ensure};
use futures_lite::future::{block_on, race};
use gpui_component::input::Rope;
use lsp_types::{HoverContents, Position, Range};
use serde_json::Value;
use stroll::lsp::{Client, LanguageServer};

#[test]
fn synchronizes_two_buffers_and_requests_language_features() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let first = dir.path().join("甲 #.rs");
    let second = dir.path().join("definition.rs");
    let original = Rope::from("😀 old\n");
    let edited = Rope::from("😀 调用()\n");
    fs::write(&first, original.to_string())?;
    fs::write(&second, "pub fn definition() {}\n")?;

    let mut command = Command::new(if cfg!(windows) { "python" } else { "python3" });
    command.args(["-u", "-c", include_str!("fixtures/language_server.py")]);
    let client = Client::start(command, dir.path().to_owned(), Value::Null)?;
    let (definition, _) = client.open_document(
        &second,
        "rust",
        Rope::from("pub fn definition() {}\n"),
        Rope::from("pub fn definition() {}\n"),
    )?;
    let (document, refresh) = client.open_document(&first, "rust", original.clone(), original)?;

    let (timeout, timed_out) = async_channel::bounded::<()>(1);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(5));
        _ = timeout.try_send(());
    });
    block_on(race(
        async {
            refresh
                .recv()
                .await
                .context("server stopped before semantic refresh")
        },
        async {
            _ = timed_out.recv().await;
            anyhow::bail!("missing semantic refresh")
        },
    ))?;
    let hover = block_on(document.hover(edited.clone(), "😀 ".len()))?.context("missing hover")?;
    assert_eq!(
        hover.range,
        Some(Range::new(Position::new(0, 3), Position::new(0, 5)))
    );
    let HoverContents::Markup(markup) = hover.contents else {
        panic!("expected Markdown documentation");
    };
    assert_eq!(markup.value, "**跨文件文档**");

    let (tokens, legend) =
        block_on(document.semantic_tokens(edited.clone()))?.context("missing tokens")?;
    assert_eq!(legend.token_types[0].as_str(), "function");
    assert_eq!(tokens.data[0].delta_start, 3);
    let links = block_on(document.definitions(edited.clone(), "😀 ".len()))?;
    assert_eq!(links.len(), 1);
    assert!(links[0].target_uri.as_str().ends_with("/definition.rs"));
    assert_eq!(links[0].target_selection_range.start, Position::new(0, 7));

    document.saved(edited);
    drop(document);
    drop(definition);
    drop(client);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let marker = dir.path().join("server-exited");
    while !marker.exists() {
        ensure!(
            std::time::Instant::now() < deadline,
            "server did not shut down cleanly"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

#[test]
fn selects_language_ids_and_nearest_typescript_project() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("repo");
    let package = root.join("packages/app");
    fs::create_dir_all(package.join("src"))?;
    fs::write(package.join("tsconfig.json"), "{}")?;
    let file = std::path::Path::new("packages/app/src/Editor.tsx");
    let (server, language) = LanguageServer::for_path(file).unwrap();
    assert_eq!(server, LanguageServer::TypeScript);
    assert_eq!(language, "typescriptreact");
    assert_eq!(server.project_root(&root, file), package);
    assert_eq!(
        LanguageServer::for_path(std::path::Path::new("README.md")),
        Some((LanguageServer::Marksman, "markdown"))
    );
    assert!(LanguageServer::for_path(std::path::Path::new("notes.txt")).is_none());
    Ok(())
}

#[cfg(unix)]
#[test]
fn remote_helper_uses_the_managed_typescript_executable() -> Result<()> {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    ensure!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&root)
            .status()?
            .success()
    );
    let shell = root.join("login-shell");
    let path = root.join("path");
    let home = root.join("home");
    let version = "7.0.2";
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    let bundle = home
        .join("lsp-tools/typescript")
        .join(format!("{version}-{platform}"));
    fs::create_dir(&path)?;
    fs::create_dir_all(bundle.join("lib"))?;
    for (file, script) in [
        (
            &shell,
            "#!/bin/sh\nprintf '\\0stroll-env\\0PATH=%s\\0STROLL_HOME=%s\\0' \"$TEST_LSP_PATH\" \"$TEST_STROLL_HOME\"\n",
        ),
        (
            &path.join("tsc"),
            "#!/bin/sh\nprintf 'TypeScript on PATH'\n",
        ),
        (
            &bundle.join("lib/tsc"),
            "#!/bin/sh\n[ \"$*\" = '--lsp --stdio' ] || exit 2\nprintf 'managed LSP stream'\n",
        ),
    ] {
        fs::write(file, script)?;
        fs::set_permissions(file, fs::Permissions::from_mode(0o755))?;
    }
    fs::write(
        bundle.join("lib/lib.d.ts"),
        "declare const fixture: boolean;",
    )?;
    let installed = serde_json::json!({"bundle":"typescript","version":version});
    fs::write(
        bundle.join("install.json"),
        serde_json::to_vec(&serde_json::json!({
            "bundle": "typescript", "version": version, "platform": platform,
        }))?,
    )?;

    let launch = |managed: Option<&Value>| -> Result<_> {
        let options = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&serde_json::json!({
            "repository": root, "project": root, "server": "TypeScript", "managed": managed,
        }))?);
        Ok(Command::new(env!("CARGO_BIN_EXE_stroll-remote"))
            .args(["--lsp", &options])
            .env("SHELL", &shell)
            .env("TEST_LSP_PATH", &path)
            .env("TEST_STROLL_HOME", &home)
            .output()?)
    };
    let failed = launch(None)?;
    assert!(!failed.status.success());
    assert!(failed.stdout.is_empty());
    assert!(
        std::str::from_utf8(&failed.stderr)?
            .contains("Managed language tools have not been installed")
    );

    let started = launch(Some(&installed))?;
    assert!(started.status.success(), "{:?}", started.stderr);
    assert_eq!(started.stdout, b"managed LSP stream");
    assert!(started.stderr.is_empty());
    Ok(())
}

#[cfg(unix)]
#[test]
fn remote_helper_resolves_configured_language_server_on_the_interactive_login_path() -> Result<()> {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    ensure!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&root)
            .status()?
            .success()
    );
    let shell = root.join("login-shell");
    let home = root.join("home");
    let bin = home.join(".local/bin");
    fs::create_dir_all(&bin)?;
    let server = bin.join("lace-lsp");
    for (path, script) in [
        (
            &shell,
            r#"#!/bin/sh
printf 'shell startup output\n'
PATH=/usr/bin:/bin
if [ "$1" = -ilc ]; then
    PATH="$HOME/.local/bin:$PATH"
fi
export PATH
exec /bin/sh -c "$2"
"#,
        ),
        (
            &server,
            "#!/bin/sh\n[ \"$1\" = --stdio ] && [ \"$LSP_TEST\" = yes ] || exit 2\nprintf 'language server stream'\n",
        ),
    ] {
        fs::write(path, script)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    }
    let config = root.join("lsp-test.json");
    fs::write(
        &config,
        serde_json::to_vec(&serde_json::json!([{
            "id": "example",
            "languages": {".example": "example"},
            "server": {"command": "lace-lsp", "args": ["--stdio"], "env": {"LSP_TEST": "yes"}}
        }]))?,
    )?;
    for (id, expected) in [("example", true), ("unregistered", false)] {
        let request = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&serde_json::json!({
            "repository": root, "project": root, "server": {"id": id}
        }))?);
        let result = Command::new(env!("CARGO_BIN_EXE_stroll-remote"))
            .args(["--lsp", &request])
            .env("SHELL", &shell)
            .env("HOME", &home)
            .env("STROLL_LSP_CONFIG", &config)
            .output()?;
        assert_eq!(result.status.success(), expected, "{:?}", result.stderr);
        if expected {
            assert_eq!(result.stdout, b"language server stream");
        } else {
            assert!(result.stdout.is_empty());
        }
    }
    Ok(())
}

#[test]
fn remote_helper_serves_language_packs_and_external_lsp_from_remote_home() -> Result<()> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use std::io::{Read as _, Write as _};
    use std::process::Stdio;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    ensure!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&root)
            .status()?
            .success()
    );
    fs::write(root.join("main.example"), "example\n")?;
    let home = root.join("remote-home");
    let pack = home.join("language-packs/example");
    fs::create_dir_all(pack.join("syntaxes"))?;
    let outside = root.join("outside.tmLanguage.json");
    fs::write(&outside, r#"{"scopeName":"source.outside","patterns":[]}"#)?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, pack.join("syntaxes/escaped.tmLanguage.json"))?;

    let manifest = serde_json::json!({
        "contributes": {
            "languages": [{
                "id": "example",
                "extensions": [".example"],
                "configuration": "./language-configuration.json"
            }, {
                "id": "traversal",
                "extensions": [".trav"],
                "configuration": "../outside.tmLanguage.json"
            }],
            "grammars": [{
                "language": "example",
                "scopeName": "source.example",
                "path": "./syntaxes/example.tmLanguage.json"
            }, {
                "language": "ignored-plist",
                "scopeName": "source.plist",
                "path": "./syntaxes/ignored.tmLanguage"
            }, {
                "language": "escaped",
                "scopeName": "source.escaped",
                "path": "./syntaxes/escaped.tmLanguage.json"
            }]
        }
    })
    .to_string();
    let config_bytes = br##"{"comments":{"lineComment":"#"}}"##;
    let grammar_bytes = br#"{"scopeName":"source.example","patterns":[]}"#;
    fs::write(pack.join("package.json"), &manifest)?;
    fs::write(pack.join("language-configuration.json"), config_bytes)?;
    fs::write(pack.join("syntaxes/example.tmLanguage.json"), grammar_bytes)?;
    fs::write(pack.join("syntaxes/ignored.tmLanguage"), "<plist/>")?;
    fs::write(
        home.join("lsp.json"),
        serde_json::to_vec(&serde_json::json!([{
            "id": "example",
            "languages": {".example": "example"},
            "server": {
                "command": "example-lsp",
                "args": ["--stdio"],
                "env": {"SECRET": "1"},
                "initializationOptions": {"remote": true}
            }
        }]))?,
    )?;

    let mut child = Command::new(env!("CARGO_BIN_EXE_stroll-remote"))
        .env("STROLL_HOME", &home)
        .env_remove("STROLL_LSP_CONFIG")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();

    let call = |id: u64,
                request: Value,
                stdin: &mut std::process::ChildStdin,
                stdout: &mut std::process::ChildStdout|
     -> Result<Value> {
        let frame = serde_json::to_vec(&serde_json::json!({"id": id, "request": request}))?;
        stdin.write_all(&(frame.len() as u32).to_be_bytes())?;
        stdin.write_all(&frame)?;
        stdin.flush()?;
        let mut len = [0u8; 4];
        stdout.read_exact(&mut len)?;
        let mut buf = vec![0u8; u32::from_be_bytes(len) as usize];
        stdout.read_exact(&mut buf)?;
        let reply: Value = serde_json::from_slice(&buf)?;
        assert_eq!(reply["id"], id);
        let ok = reply["result"]
            .get("Ok")
            .cloned()
            .with_context(|| format!("RPC {id} failed: {reply}"))?;
        Ok(ok)
    };

    assert_eq!(
        call(1, serde_json::json!({"Hello": 1}), &mut stdin, &mut stdout)?,
        1
    );
    assert_eq!(
        call(2, serde_json::json!({"Hello": 52}), &mut stdin, &mut stdout)?,
        52
    );
    let opened = call(
        3,
        serde_json::json!({"OpenWorkspace": root}),
        &mut stdin,
        &mut stdout,
    )?;
    assert!(opened.is_object());

    let packs = call(
        4,
        serde_json::json!("RemoteLanguagePacks"),
        &mut stdin,
        &mut stdout,
    )?;
    let packs = packs.as_array().context("expected pack array")?;
    assert_eq!(packs.len(), 1);
    assert_eq!(packs[0]["name"], "example");
    assert_eq!(
        STANDARD.decode(packs[0]["manifest"].as_str().unwrap())?,
        manifest.as_bytes()
    );
    let files = packs[0]["files"].as_object().unwrap();
    assert_eq!(
        STANDARD.decode(files["language-configuration.json"].as_str().unwrap())?,
        config_bytes
    );
    assert_eq!(
        STANDARD.decode(files["syntaxes/example.tmLanguage.json"].as_str().unwrap())?,
        grammar_bytes
    );
    assert!(!files.contains_key("syntaxes/ignored.tmLanguage"));
    assert!(!files.contains_key("syntaxes/escaped.tmLanguage.json"));
    assert!(!files.contains_key("../outside.tmLanguage.json"));

    let project = call(
        5,
        serde_json::json!({"RemoteLspProject": ["main.example", [], []]}),
        &mut stdin,
        &mut stdout,
    )?;
    let external = &project["External"];
    assert_eq!(external["language_id"], "example");
    assert_eq!(external["server"]["id"], "example");
    assert_eq!(
        external["server"]["server"]["initializationOptions"]["remote"],
        true
    );
    assert_eq!(external["server"]["server"]["args"], serde_json::json!([]));
    assert_eq!(external["server"]["server"]["env"], serde_json::json!({}));

    drop(stdin);
    let status = child.wait()?;
    assert!(status.success());
    Ok(())
}

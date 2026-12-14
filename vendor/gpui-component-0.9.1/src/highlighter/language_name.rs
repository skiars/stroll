use gpui::SharedString;

/// Built-in aliases for editing defaults when no exact grammar name is registered.
/// Availability of a parser does not change what a language name means.
pub(crate) fn language_name(name: &str) -> SharedString {
    let name = name.to_lowercase();
    match name.as_str() {
        "plain" | "plaintext" => "text".into(),
        "jsonc" => "json".into(),
        "sh" | "zsh" | "ksh" | "ash" | "dash" | "shell" => "bash".into(),
        "dosini" | "cfg" | "systemd" | "gitconfig" | "editorconfig" => "ini".into(),
        "env" | "properties" => "dotenv".into(),
        "config" | "sshconfig" | "ssh_config" | "nginx" => "conf".into(),
        "gitignore" | "dockerignore" => "ignore".into(),
        "patch" => "diff".into(),
        "c++" => "cpp".into(),
        "cs" => "csharp".into(),
        "scss" => "css".into(),
        "ex" => "elixir".into(),
        "js" => "javascript".into(),
        "kt" => "kotlin".into(),
        "kts" => "kotlin".into(),
        "ktm" => "kotlin".into(),
        "makefile" => "make".into(),
        "md" | "mdown" | "mkd" | "mdx" => "markdown".into(),
        "markdown-inline" => "markdown_inline".into(),
        "php3" => "php".into(),
        "php4" => "php".into(),
        "php5" => "php".into(),
        "phtml" => "php".into(),
        "protobuf" => "proto".into(),
        "py" | "python3" => "python".into(),
        "rb" => "ruby".into(),
        "rs" => "rust".into(),
        "ts" => "typescript".into(),
        "yml" => "yaml".into(),
        "pyi" => "python".into(),
        _ => name.into(),
    }
}

/// Recognizes Bash filenames and script interpreter declarations.
pub fn is_bash_source(name: &str, first_line: Option<&str>) -> bool {
    if matches!(
        name.to_ascii_lowercase().as_str(),
        ".bashrc"
            | ".bash_profile"
            | ".bash_login"
            | ".bash_logout"
            | ".bash_aliases"
            | "bashrc"
            | "bash.bashrc"
            | ".profile"
            | "profile"
            | ".zshrc"
            | ".zprofile"
            | ".zshenv"
            | ".zlogin"
            | ".zlogout"
            | "zshrc"
            | "zprofile"
            | "zshenv"
            | ".kshrc"
            | ".mkshrc"
            | ".ashrc"
            | ".envrc"
            | "pkgbuild"
            | "apkbuild"
    ) || name.rsplit_once('.').is_some_and(|(_, suffix)| {
        matches!(
            suffix.to_ascii_lowercase().as_str(),
            "sh" | "bash" | "zsh" | "ksh" | "ash" | "dash"
        )
    }) {
        return true;
    }
    if std::path::Path::new(name).extension().is_some() {
        return false;
    }
    first_line.is_some_and(|line| shebang_language(line) == Some("bash"))
}

/// Detects a built-in highlighter language ID from a `#!` shebang line.
pub fn shebang_language(first_line: &str) -> Option<&'static str> {
    let line = first_line
        .trim_start_matches('\u{feff}')
        .trim_end_matches(['\r', '\n']);
    let rest = line.strip_prefix("#!")?;
    let mut tokens: std::collections::VecDeque<&str> = split_tokens_quote_aware(rest).into();
    let first = unquote_matching(tokens.pop_front()?);
    let first_base = strip_exe_suffix(path_basename(first));

    let (interp_token, args): (&str, Vec<&str>) = if first_base.eq_ignore_ascii_case("env") {
        let mut end_of_options = false;
        let mut split_next = false;
        let mut interp = None;
        while let Some(raw) = tokens.pop_front() {
            if split_next {
                split_next = false;
                let inner = unquote_matching(raw);
                if inner.len() != raw.len() {
                    for sub in split_tokens_quote_aware(inner).into_iter().rev() {
                        tokens.push_front(sub);
                    }
                    continue;
                }
            }
            if !end_of_options {
                match raw {
                    "--" => {
                        end_of_options = true;
                        continue;
                    }
                    "-S" | "--split-string" => {
                        split_next = true;
                        continue;
                    }
                    "-i" | "--ignore-environment" | "-0" | "--null" | "-v" | "--debug" => continue,
                    "-u" | "--unset" | "-C" | "--chdir" | "-P" => {
                        let _ = tokens.pop_front();
                        continue;
                    }
                    _ => {}
                }
                if let Some(inline) = raw
                    .strip_prefix("--split-string=")
                    .or_else(|| raw.strip_prefix("-S").filter(|rest| !rest.is_empty()))
                {
                    let inner = unquote_matching(inline);
                    for sub in split_tokens_quote_aware(inner).into_iter().rev() {
                        tokens.push_front(sub);
                    }
                    continue;
                }
                if raw.starts_with("--unset=") || raw.starts_with("--chdir=") {
                    continue;
                }
                if raw.contains('=') && !raw.starts_with('-') {
                    continue;
                }
            }
            interp = Some(unquote_matching(raw));
            break;
        }
        (interp?, tokens.into_iter().collect())
    } else {
        (first, tokens.into_iter().collect())
    };

    let interp_base = strip_exe_suffix(path_basename(interp_token)).to_ascii_lowercase();
    match interp_base.as_str() {
        "sh" | "bash" | "zsh" | "dash" | "ash" | "ksh" | "mksh" | "pdksh" | "rbash" => Some("bash"),
        "python" | "python2" | "python3" | "pypy" | "pypy3" => Some("python"),
        name if is_versioned_python(name) => Some("python"),
        "uv" if args.iter().any(|arg| *arg == "run") => Some("python"),
        "node" | "nodejs" | "qjs" | "gjs" | "rhino" => Some("javascript"),
        "ts-node" | "tsx" | "deno" | "bun" => Some("typescript"),
        "rust-script" => Some("rust"),
        "cargo" if args.iter().any(|arg| arg.starts_with("-Zscript")) => Some("rust"),
        "cmake" => Some("cmake"),
        _ => None,
    }
}

fn is_versioned_python(name: &str) -> bool {
    ["python2.", "python3.", "pypy3."].iter().any(|prefix| {
        name.strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn strip_exe_suffix(name: &str) -> &str {
    if name
        .as_bytes()
        .get(name.len().saturating_sub(4)..)
        .is_some_and(|suffix| suffix.eq_ignore_ascii_case(b".exe"))
    {
        &name[..name.len() - 4]
    } else {
        name
    }
}

fn path_basename(token: &str) -> &str {
    token.rsplit(['/', '\\']).next().unwrap_or(token)
}

fn unquote_matching(value: &str) -> &str {
    if value.len() >= 2
        && ((value.starts_with('"') && value.ends_with('"'))
            || (value.starts_with('\'') && value.ends_with('\'')))
    {
        &value[1..value.len() - 1]
    } else {
        value
    }
}

fn split_tokens_quote_aware(input: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        let mut quote: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
                i += 1;
            } else if b.is_ascii_whitespace() {
                break;
            } else if b == b'"' || b == b'\'' {
                if bytes[i + 1..].contains(&b) {
                    quote = Some(b);
                }
                i += 1;
            } else {
                i += 1;
            }
        }
        tokens.push(&input[start..i]);
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shebang_language_parses_direct_and_env_interpreters() {
        for (line, expected) in [
            ("#!/bin/sh", Some("bash")),
            ("#!/bin/bash", Some("bash")),
            ("#!/bin/zsh", Some("bash")),
            ("#!/usr/bin/env dash", Some("bash")),
            ("#!/usr/bin/env ash", Some("bash")),
            ("#!/usr/bin/env ksh", Some("bash")),
            ("#!/usr/bin/env mksh", Some("bash")),
            ("#!/usr/bin/env pdksh", Some("bash")),
            ("#!/usr/bin/env rbash", Some("bash")),
            ("\u{feff}#!/usr/bin/env -S bash -eu\r\n", Some("bash")),
            ("#!/usr/bin/python", Some("python")),
            ("#!/usr/bin/python2", Some("python")),
            ("#!/usr/bin/env python3", Some("python")),
            ("#!/usr/bin/env pypy", Some("python")),
            ("#!/usr/bin/env pypy3", Some("python")),
            ("#!/usr/bin/env python2.7", Some("python")),
            ("#!/usr/bin/env python3.12", Some("python")),
            ("#!/usr/bin/env pypy3.10", Some("python")),
            ("#!/usr/bin/env python3.x", None),
            ("#!/usr/bin/env -S uv run --script", Some("python")),
            ("#!/usr/bin/env uv", None),
            ("#!/usr/bin/env node", Some("javascript")),
            ("#!/usr/bin/env nodejs", Some("javascript")),
            ("#!/usr/bin/env qjs", Some("javascript")),
            ("#!/usr/bin/env gjs", Some("javascript")),
            ("#!/usr/bin/env rhino", Some("javascript")),
            ("#!/usr/bin/env ts-node", Some("typescript")),
            ("#!/usr/bin/env tsx", Some("typescript")),
            ("#!/usr/bin/env deno", Some("typescript")),
            ("#!/usr/bin/env bun", Some("typescript")),
            ("#!/usr/bin/env rust-script", Some("rust")),
            ("#!/usr/bin/env -S cargo +nightly -Zscript", Some("rust")),
            ("#!/usr/bin/cargo -Zscript=edition2024", Some("rust")),
            ("#!/usr/bin/env cargo build", None),
            ("#!/usr/bin/env cmake -P", Some("cmake")),
            (
                "#!/usr/bin/env -i -0 -v --debug -u FOO --unset BAR -C /tmp --chdir /opt -P /usr/bin KEY=1 -- python3",
                Some("python"),
            ),
            ("#!/usr/bin/env -S KEY=1 python3.12", Some("python")),
            ("#!/usr/bin/env -Spython3", Some("python")),
            (
                "#!/usr/bin/env --split-string=\"KEY=1 python3\"",
                Some("python"),
            ),
            ("#! C:\\Python312\\PYTHON.EXE -u", Some("python")),
            ("#!/usr/bin/env -- -i", None),
            ("#!/usr/bin/env nonexistent-interp", None),
            ("#!", None),
            ("not a shebang", None),
        ] {
            assert_eq!(shebang_language(line), expected, "{line:?}");
        }
    }

    #[test]
    fn is_bash_source_handles_names_and_shebangs() {
        assert!(is_bash_source(".bashrc", None));
        assert!(is_bash_source(".profile", None));
        assert!(is_bash_source(".zshrc", None));
        assert!(is_bash_source(".envrc", None));
        assert!(is_bash_source("PKGBUILD", None));
        assert!(is_bash_source("APKBUILD", None));
        assert!(is_bash_source("run.sh", None));
        assert!(is_bash_source("run.zsh", None));
        assert!(is_bash_source("run.ksh", None));
        assert!(is_bash_source("run", Some("#!/bin/zsh")));
        assert!(!is_bash_source("run", Some("#!/usr/bin/env python3")));
        assert!(!is_bash_source("run.txt", Some("#!/bin/bash")));
    }

    #[test]
    fn language_name_resolves_config_and_diff_aliases() {
        for (alias, expected) in [
            ("zsh", "bash"),
            ("dosini", "ini"),
            ("systemd", "ini"),
            ("gitconfig", "ini"),
            ("env", "dotenv"),
            ("properties", "dotenv"),
            ("sshconfig", "conf"),
            ("nginx", "conf"),
            ("gitignore", "ignore"),
            ("patch", "diff"),
        ] {
            assert_eq!(language_name(alias).as_ref(), expected, "{alias}");
        }
    }
}

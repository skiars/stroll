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
            | ".direnvrc"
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

const MAX_MODELINE_LINE_LEN: usize = 512;

/// Extracts a raw language/mode token from a Vim or Emacs inline modeline.
pub fn modeline_token(line: &str) -> Option<&str> {
    let line = line
        .trim_start_matches('\u{feff}')
        .trim_end_matches(['\r', '\n']);
    if line.len() > MAX_MODELINE_LINE_LEN {
        return None;
    }
    parse_vim_modeline(line).or_else(|| parse_emacs_modeline(line))
}

/// Extracts a mode token from an Emacs `Local Variables:` footer block.
pub fn emacs_local_variables_mode<'a>(lines: &[&'a str]) -> Option<&'a str> {
    const HEADER: &str = "Local Variables:";
    for (start, raw) in lines.iter().enumerate() {
        let line = raw
            .trim_start_matches('\u{feff}')
            .trim_end_matches(['\r', '\n']);
        if line.len() > MAX_MODELINE_LINE_LEN {
            continue;
        }
        let trimmed = line.trim_end();
        let Some(prefix_len) = trimmed.len().checked_sub(HEADER.len()) else {
            continue;
        };
        if !trimmed.as_bytes()[prefix_len..].eq_ignore_ascii_case(HEADER.as_bytes()) {
            continue;
        }
        let prefix = &trimmed[..prefix_len];
        let trimmed_prefix = prefix.trim_end();
        let mut mode = None;
        for raw_entry in &lines[start + 1..] {
            let entry = raw_entry.trim_end_matches(['\r', '\n']);
            if entry.len() > MAX_MODELINE_LINE_LEN {
                continue;
            }
            let rest = if !prefix.is_empty() && entry.starts_with(prefix) {
                &entry[prefix.len()..]
            } else if !trimmed_prefix.is_empty() && entry.starts_with(trimmed_prefix) {
                &entry[trimmed_prefix.len()..]
            } else {
                entry
            };
            let body = rest.trim();
            if body.eq_ignore_ascii_case("End:") {
                return mode;
            }
            if let Some((key, val)) = body.split_once(':')
                && key.trim().eq_ignore_ascii_case("mode")
            {
                let candidate = strip_mode_suffix(val.trim());
                if is_valid_modeline_value(candidate) {
                    mode = Some(candidate);
                }
            }
        }
    }
    None
}

/// Resolves a modeline language/mode token to a canonical built-in language ID.
pub fn resolve_builtin_modeline(token: &str) -> Option<&'static str> {
    let trimmed = strip_mode_suffix(token.trim());
    if trimmed.is_empty() {
        return None;
    }
    if let Some(language) = resolve_single_builtin_modeline(trimmed) {
        return Some(language);
    }
    if trimmed.contains('.') {
        for segment in trimmed.split('.') {
            if let Some(language) = resolve_single_builtin_modeline(segment) {
                return Some(language);
            }
        }
    }
    None
}

/// Detects a canonical built-in language ID from a Vim or Emacs inline modeline.
pub fn modeline_language(line: &str) -> Option<&'static str> {
    modeline_token(line).and_then(resolve_builtin_modeline)
}

fn resolve_single_builtin_modeline(token: &str) -> Option<&'static str> {
    match token.to_ascii_lowercase().as_str() {
        "rust" | "rs" => Some("rust"),
        "typescript" | "ts" => Some("typescript"),
        "tsx" | "typescriptreact" | "typescript.tsx" => Some("tsx"),
        "javascript" | "js" | "jsx" | "javascriptreact" | "javascript.jsx" | "ecmascript"
        | "es6" | "mjs" | "cjs" | "node" => Some("javascript"),
        "json" => Some("json"),
        "jsonc" | "json5" => Some("jsonc"),
        "toml" => Some("toml"),
        "yaml" | "yml" => Some("yaml"),
        "python" | "py" | "python2" | "python3" | "pyi" | "starlark" | "bzl" => Some("python"),
        "c" => Some("c"),
        "cpp" | "c++" | "cxx" | "cc" | "hpp" | "hxx" | "hh" => Some("cpp"),
        "css" => Some("css"),
        "scss" => Some("scss"),
        "less" => Some("less"),
        "html" | "htm" => Some("html"),
        "bash" | "sh" | "shell" | "shell-script" | "zsh" | "ksh" | "ash" | "dash" | "mksh" => {
            Some("bash")
        }
        "cmake" => Some("cmake"),
        "markdown" | "md" | "mdown" | "mkd" | "mdx" | "gfm" => Some("markdown"),
        "xml" | "xhtml" | "xsl" | "xslt" | "xsd" => Some("xml"),
        "svg" => Some("svg"),
        "dtd" => Some("dtd"),
        "vue" => Some("vue"),
        "lean4" | "lean" => Some("lean4"),
        "ini" | "dosini" | "cfg" | "systemd" | "gitconfig" | "editorconfig" => Some("ini"),
        "dotenv" | "env" | "properties" | "jproperties" | "conf-javaprop" => Some("dotenv"),
        "conf" | "config" | "conf-unix" | "conf-space" | "conf-colon" | "sshconfig"
        | "ssh_config" | "nginx" | "tmux" | "haproxy" | "fstab" | "resolv" | "hosts" => {
            Some("conf")
        }
        "ignore" | "gitignore" | "dockerignore" => Some("ignore"),
        "diff" | "patch" => Some("diff"),
        "text" | "plain" | "plaintext" | "txt" | "fundamental" => Some("text"),
        _ => None,
    }
}

fn is_valid_modeline_value(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+'))
}

fn strip_mode_suffix(value: &str) -> &str {
    if value.len() > 5 && value.as_bytes()[value.len() - 5..].eq_ignore_ascii_case(b"-mode") {
        &value[..value.len() - 5]
    } else {
        value
    }
}

fn parse_vim_modeline(line: &str) -> Option<&str> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i == 0 || matches!(bytes[i - 1], b' ' | b'\t') {
            if let Some(after) = match_vim_keyword(&line[i..]) {
                if let Some(token) = parse_vim_options(after) {
                    return Some(token);
                }
            }
        }
        i += 1;
        while i < bytes.len() && !line.is_char_boundary(i) {
            i += 1;
        }
    }
    None
}

fn match_vim_keyword(slice: &str) -> Option<&str> {
    for prefix in ["vim:", "Vim:", "vi:", "ex:"] {
        if let Some(rest) = slice.strip_prefix(prefix) {
            return Some(rest);
        }
    }
    let after_vim = slice.strip_prefix("vim")?;
    let mut rest = after_vim;
    if let Some(stripped) = rest
        .strip_prefix("<=")
        .or_else(|| rest.strip_prefix(">="))
        .or_else(|| rest.strip_prefix('<'))
        .or_else(|| rest.strip_prefix('>'))
        .or_else(|| rest.strip_prefix('='))
    {
        rest = stripped;
    }
    let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    rest[digits..].strip_prefix(':')
}

fn parse_vim_options(after: &str) -> Option<&str> {
    let rest = after.trim_start_matches([' ', '\t']);
    let set_body = rest
        .strip_prefix("set")
        .or_else(|| rest.strip_prefix("se"))
        .filter(|tail| tail.starts_with([' ', '\t']));

    let mut primary = None;
    let mut fallback = None;

    if let Some(tail) = set_body {
        let opts = tail.trim_start_matches([' ', '\t']);
        let end = find_unescaped_colon(opts).unwrap_or(opts.len());
        for option in opts[..end].split(|ch| matches!(ch, ' ' | '\t')) {
            record_vim_option(option, &mut primary, &mut fallback);
        }
    } else {
        for option in rest.split(|ch| matches!(ch, ' ' | '\t' | ':')) {
            record_vim_option(option, &mut primary, &mut fallback);
        }
    }

    primary.or(fallback)
}

fn find_unescaped_colon(input: &str) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut backslashes = 0usize;
    for (idx, &byte) in bytes.iter().enumerate() {
        if byte == b'\\' {
            backslashes += 1;
            continue;
        }
        if byte == b':' && backslashes % 2 == 0 {
            return Some(idx);
        }
        backslashes = 0;
    }
    None
}

fn record_vim_option<'a>(
    option: &'a str,
    primary: &mut Option<&'a str>,
    fallback: &mut Option<&'a str>,
) {
    let Some((key, val)) = option.split_once('=') else {
        return;
    };
    if !is_valid_modeline_value(val) {
        return;
    }
    match key {
        "ft" | "filetype" => *primary = Some(val),
        "syn" | "syntax" => *fallback = Some(val),
        _ => {}
    }
}

fn parse_emacs_modeline(line: &str) -> Option<&str> {
    let start = line.find("-*-")?;
    let after_open = &line[start + 3..];
    let end = after_open.find("-*-")?;
    let inner = after_open[..end].trim();
    if inner.is_empty() {
        return None;
    }
    if !inner.contains(':') {
        if inner.bytes().any(|b| b.is_ascii_whitespace() || b == b';') {
            return None;
        }
        let mode = strip_mode_suffix(inner);
        return is_valid_modeline_value(mode).then_some(mode);
    }
    for pair in inner.split(';') {
        let Some((key, val)) = pair.split_once(':') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("mode") {
            let mode = strip_mode_suffix(val.trim());
            if is_valid_modeline_value(mode) {
                return Some(mode);
            }
        }
    }
    None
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

    #[test]
    fn is_bash_source_recognizes_direnvrc() {
        assert!(is_bash_source(".direnvrc", None));
    }

    #[test]
    fn modeline_parses_vim_forms_and_rejects_non_keywords() {
        for (line, expected) in [
            ("# vim: ft=yaml", Some("yaml")),
            ("# vi: filetype=python", Some("python")),
            ("/* ex: syn=cpp */", Some("cpp")),
            ("// Vim: syntax=rust", Some("rust")),
            ("# vim: set ft=yaml et ts=2:", Some("yaml")),
            ("# vim: se ft=toml :", Some("toml")),
            ("# vim: set statusline=a\\:b ft=yaml:", Some("yaml")),
            ("# vim: set syn=ini ft=conf: extra text", Some("conf")),
            ("# vim: set ft=yaml\\:extra:", None),
            ("# vim>=800: set ft=jsonc:", Some("jsonc")),
            ("# vim800: ft=bash", Some("bash")),
            ("# vim<900: set filetype=markdown:", Some("markdown")),
            ("# vim: ft=yaml.ansible", Some("yaml")),
            ("# vim: ft=typescript.tsx", Some("tsx")),
            ("# navi: ft=yaml", None),
            ("# https://vi: ft=yaml", None),
            ("# vim: set ft=yaml", Some("yaml")),
        ] {
            assert_eq!(modeline_language(line), expected, "{line:?}");
        }
        let oversized = format!("# vim: ft=yaml {}", "x".repeat(520));
        assert_eq!(modeline_language(&oversized), None);
    }

    #[test]
    fn modeline_parses_emacs_inline_and_local_variables_blocks() {
        for (line, expected) in [
            ("# -*- yaml -*-", Some("yaml")),
            ("# -*- yaml-mode -*-", Some("yaml")),
            ("// -*- mode: c++; indent-tabs-mode: nil -*-", Some("cpp")),
            ("; -*- Mode: Shell-Script-Mode -*-", Some("bash")),
            ("# -*- coding: utf-8 -*-", None),
            ("# -*- -*-", None),
            ("# -*- invalid syntax -*-", None),
        ] {
            assert_eq!(modeline_language(line), expected, "{line:?}");
        }

        let block = [
            "# Local Variables:",
            "# mode: yaml",
            "# indent-tabs-mode: nil",
            "# End:",
        ];
        assert_eq!(
            emacs_local_variables_mode(&block).and_then(resolve_builtin_modeline),
            Some("yaml")
        );

        let block_compact = ["# Local Variables:", "#mode: python-mode", "#End:"];
        assert_eq!(
            emacs_local_variables_mode(&block_compact).and_then(resolve_builtin_modeline),
            Some("python")
        );

        let unclosed = ["# Local Variables:", "# mode: yaml"];
        assert_eq!(emacs_local_variables_mode(&unclosed), None);
    }

    #[test]
    fn modeline_and_local_variables_handle_multibyte_utf8_boundaries() {
        let cjk_line = "012345678901234567890123通012345678901234";
        assert_eq!(cjk_line.len(), 42);
        assert!(!cjk_line.is_char_boundary(cjk_line.len() - "Local Variables:".len()));
        assert_eq!(emacs_local_variables_mode(&[cjk_line]), None);

        let non_ascii_prefix_block = [
            "# 中文 Local Variables:",
            "# 中文 mode: yaml",
            "# 中文 End:",
        ];
        assert_eq!(
            emacs_local_variables_mode(&non_ascii_prefix_block).and_then(resolve_builtin_modeline),
            Some("yaml")
        );

        let non_ascii_mode_block = ["# Local Variables:", "# mode: 中文汉字", "# End:"];
        assert_eq!(emacs_local_variables_mode(&non_ascii_mode_block), None);

        let cjk_token = "中文汉字";
        assert!(!cjk_token.is_char_boundary(cjk_token.len() - 5));
        assert_eq!(resolve_builtin_modeline(cjk_token), None);
        assert_eq!(modeline_language("# -*- 中文汉字 -*-"), None);
        assert_eq!(modeline_language("# -*- mode: 中文汉字 -*-"), None);
    }
}

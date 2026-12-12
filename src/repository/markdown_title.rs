#[cfg(feature = "desktop")]
use std::path::PathBuf;
use std::{fs::File, io::Read, path::Path, time::SystemTime};

use anyhow::{Result, ensure};
use rust_i18n::t;

#[cfg(feature = "desktop")]
use super::resolve_local_file;
use super::{Repository, has_binary_signature, unicode_encoding};

pub(crate) const MARKDOWN_TITLE_PROBE_BYTES: u64 = 8 * 1024;
pub(crate) const MARKDOWN_TITLE_BATCH: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
enum FrontmatterKind {
    Yaml,
    Toml,
}

/// Extract a YAML or TOML frontmatter `title` field from the beginning of a Markdown document.
#[cfg(any(feature = "desktop", test))]
pub(crate) fn extract_frontmatter_title(text: &str) -> Option<String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let (title, _) = parse_frontmatter(text);
    title
}

/// Extract a Markdown document's display title using frontmatter `title` first,
/// falling back to the first Markdown heading.
pub(crate) fn extract_markdown_title(text: &str) -> Option<String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let (frontmatter_title, rest) = parse_frontmatter(text);
    if frontmatter_title.is_some() {
        return frontmatter_title;
    }
    extract_first_heading(rest?)
}

fn parse_frontmatter(text: &str) -> (Option<String>, Option<&str>) {
    let mut lines = LineScanner::new(text);
    let Some((first_line, _)) = lines.next_line() else {
        return (None, Some(""));
    };
    let trimmed = trim_line_end(first_line);
    let kind = if trimmed == "---" {
        FrontmatterKind::Yaml
    } else if trimmed == "+++" {
        FrontmatterKind::Toml
    } else {
        return (None, Some(text));
    };

    let mut title = None;
    while let Some((line, next_offset)) = lines.next_line() {
        let trimmed = trim_line_end(line);
        let closed = match kind {
            FrontmatterKind::Yaml => trimmed == "---" || trimmed == "...",
            FrontmatterKind::Toml => trimmed == "+++",
        };
        if closed {
            return (title, Some(&text[next_offset..]));
        }
        if title.is_none() {
            title = match kind {
                FrontmatterKind::Yaml => parse_yaml_title_line(line),
                FrontmatterKind::Toml => parse_toml_title_line(line),
            };
        }
    }
    // Unclosed frontmatter within the probed prefix: do not scan inside it for `#` comments.
    (title, None)
}

fn trim_line_end(line: &str) -> &str {
    line.trim_end_matches([' ', '\t'])
}

fn parse_yaml_title_line(line: &str) -> Option<String> {
    let rest = line.strip_prefix("title")?;
    let rest = rest.trim_start_matches([' ', '\t']);
    let value = rest.strip_prefix(':')?;
    if !value.is_empty() && !value.starts_with([' ', '\t']) {
        return None;
    }
    let value = value.trim();
    if value.is_empty() || matches!(value, "|" | "|-" | "|+" | ">" | ">-" | ">+" | "~") {
        return None;
    }
    let parsed = if let Some(inner) = strip_quoted_yaml(value) {
        inner
    } else {
        let unquoted = strip_inline_yaml_comment(value).trim();
        unquoted.to_owned()
    };
    normalize_title(&parsed)
}

fn parse_toml_title_line(line: &str) -> Option<String> {
    let rest = line.strip_prefix("title")?;
    let rest = rest.trim_start_matches([' ', '\t']);
    let value = rest.strip_prefix('=')?;
    let value = value.trim();
    let parsed = if let Some(inner) = strip_quoted_toml(value) {
        inner
    } else {
        return None;
    };
    normalize_title(&parsed)
}

fn strip_quoted_yaml(value: &str) -> Option<String> {
    if let Some(rest) = value.strip_prefix('"') {
        return parse_double_quoted(rest);
    }
    if let Some(rest) = value.strip_prefix('\'') {
        return parse_single_quoted_yaml(rest);
    }
    None
}

fn strip_quoted_toml(value: &str) -> Option<String> {
    if let Some(rest) = value.strip_prefix('"') {
        return parse_double_quoted(rest);
    }
    if let Some(rest) = value.strip_prefix('\'') {
        let end = rest.find('\'')?;
        return Some(rest[..end].to_owned());
    }
    None
}

fn parse_double_quoted(rest: &str) -> Option<String> {
    let mut out = String::with_capacity(rest.len());
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' | 'r' | 't' => out.push(' '),
                other => out.push(other),
            },
            other => out.push(other),
        }
    }
    None
}

fn parse_single_quoted_yaml(rest: &str) -> Option<String> {
    let mut out = String::with_capacity(rest.len());
    let mut chars = rest.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\'' {
            if chars.peek() == Some(&'\'') {
                chars.next();
                out.push('\'');
            } else {
                return Some(out);
            }
        } else {
            out.push(ch);
        }
    }
    None
}

fn strip_inline_yaml_comment(value: &str) -> &str {
    for (idx, ch) in value.char_indices() {
        if ch == '#'
            && idx > 0
            && value[..idx]
                .chars()
                .next_back()
                .is_some_and(char::is_whitespace)
        {
            return &value[..idx];
        }
    }
    value
}

fn extract_first_heading(text: &str) -> Option<String> {
    let mut lines = LineScanner::new(text);
    let mut fence: Option<(char, usize)> = None;
    let mut in_html_comment = false;
    let mut setext_candidate: Option<&str> = None;

    while let Some((line, _)) = lines.next_line() {
        if in_html_comment {
            if let Some(end) = line.find("-->") {
                in_html_comment = false;
                let after = line[end + 3..].trim();
                if !after.is_empty() && !after.starts_with("<!--") {
                    setext_candidate = None;
                }
            }
            continue;
        }

        if let Some((fence_ch, fence_len)) = fence {
            if is_closing_fence(line, fence_ch, fence_len) {
                fence = None;
            }
            setext_candidate = None;
            continue;
        }

        if let Some(opening) = parse_opening_fence(line) {
            fence = Some(opening);
            setext_candidate = None;
            continue;
        }

        let stripped = strip_up_to_three_spaces(line);
        if let Some(comment_start) = stripped.find("<!--") {
            let before = stripped[..comment_start].trim();
            if before.is_empty() {
                if !stripped[comment_start + 4..].contains("-->") {
                    in_html_comment = true;
                }
                setext_candidate = None;
                continue;
            }
        }

        if let Some(candidate) = setext_candidate
            && is_setext_underline(line)
            && let Some(title) = clean_heading_text(candidate)
        {
            return Some(title);
        }

        if let Some(raw_atx) = parse_atx_heading(stripped) {
            if let Some(title) = clean_heading_text(raw_atx) {
                return Some(title);
            }
            setext_candidate = None;
            continue;
        }

        setext_candidate = is_setext_candidate(stripped).then_some(stripped.trim());
    }
    None
}

fn strip_up_to_three_spaces(line: &str) -> &str {
    let spaces = line.bytes().take(3).take_while(|&b| b == b' ').count();
    &line[spaces..]
}

fn parse_opening_fence(line: &str) -> Option<(char, usize)> {
    let stripped = strip_up_to_three_spaces(line);
    let ch = stripped.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let count = stripped.bytes().take_while(|&b| b == ch as u8).count();
    if count < 3 {
        return None;
    }
    let info = &stripped[count..];
    if ch == '`' && info.contains('`') {
        return None;
    }
    Some((ch, count))
}

fn is_closing_fence(line: &str, ch: char, min_len: usize) -> bool {
    let stripped = strip_up_to_three_spaces(line);
    let count = stripped.bytes().take_while(|&b| b == ch as u8).count();
    count >= min_len && stripped[count..].trim().is_empty()
}

fn parse_atx_heading(stripped: &str) -> Option<&str> {
    let hashes = stripped.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &stripped[hashes..];
    if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
        return None;
    }
    let mut content = rest.trim();
    // CommonMark optional closing `#` sequence preceded by space/tab.
    let without_trailing_hashes = content.trim_end_matches('#');
    if without_trailing_hashes.len() < content.len()
        && (without_trailing_hashes.is_empty() || without_trailing_hashes.ends_with([' ', '\t']))
    {
        content = without_trailing_hashes.trim_end();
    }
    Some(content)
}

fn is_setext_underline(line: &str) -> bool {
    let stripped = trim_line_end(strip_up_to_three_spaces(line));
    let Some(first) = stripped.chars().next() else {
        return false;
    };
    (first == '=' || first == '-') && stripped.chars().all(|ch| ch == first)
}

fn is_setext_candidate(stripped: &str) -> bool {
    let trimmed = stripped.trim();
    if trimmed.is_empty()
        || trimmed.starts_with(['>', '#', '<'])
        || trimmed.starts_with("- ")
        || trimmed.starts_with("* ")
        || trimmed.starts_with("+ ")
        || is_thematic_break(trimmed)
    {
        return false;
    }
    // Exclude ordered list items such as "1. item" or "1) item".
    let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0
        && digits <= 9
        && trimmed[digits..].starts_with(['.', ')'])
        && trimmed[digits + 1..].starts_with([' ', '\t'])
    {
        return false;
    }
    true
}

fn is_thematic_break(trimmed: &str) -> bool {
    let mut marker = None;
    let mut count = 0usize;
    for ch in trimmed.chars() {
        if ch == ' ' || ch == '\t' {
            continue;
        }
        if !matches!(ch, '-' | '*' | '_') {
            return false;
        }
        if marker.is_some_and(|prev| prev != ch) {
            return false;
        }
        marker = Some(ch);
        count += 1;
    }
    count >= 3
}

fn clean_heading_text(raw: &str) -> Option<String> {
    let without_comments = strip_html_comments(raw);
    let without_links = strip_markdown_links(&without_comments);
    let stripped = strip_inline_markup(&without_links);
    normalize_title(&stripped)
}

fn strip_html_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        if let Some(end) = rest[start + 4..].find("-->") {
            rest = &rest[start + 4 + end + 3..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn strip_markdown_links(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' && index + 1 < bytes.len() {
            let next = input[index + 1..].chars().next().unwrap();
            out.push(next);
            index += 1 + next.len_utf8();
            continue;
        }
        let image = bytes[index] == b'!' && bytes.get(index + 1) == Some(&b'[');
        let bracket_start = if image {
            index + 1
        } else if bytes[index] == b'[' {
            index
        } else {
            let ch = input[index..].chars().next().unwrap();
            out.push(ch);
            index += ch.len_utf8();
            continue;
        };
        if let Some((label_end, after)) = parse_markdown_link(&input[bracket_start..]) {
            out.push_str(&strip_markdown_links(
                &input[bracket_start + 1..bracket_start + label_end],
            ));
            index = bracket_start + after;
        } else {
            let ch = input[index..].chars().next().unwrap();
            out.push(ch);
            index += ch.len_utf8();
        }
    }
    out
}

fn parse_markdown_link(slice: &str) -> Option<(usize, usize)> {
    let bytes = slice.as_bytes();
    if bytes.first() != Some(&b'[') {
        return None;
    }
    let mut depth = 0usize;
    let mut label_end = None;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' && index + 1 < bytes.len() {
            index += 2;
            continue;
        }
        match bytes[index] {
            b'[' => depth += 1,
            b']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    label_end = Some(index);
                    break;
                }
            }
            _ => {}
        }
        index += 1;
    }
    let label_end = label_end?;
    let rest = &slice[label_end + 1..];
    if let Some(after_paren) = rest.strip_prefix('(') {
        let mut parens = 1usize;
        let mut idx = 0;
        let rbytes = after_paren.as_bytes();
        while idx < rbytes.len() {
            if rbytes[idx] == b'\\' && idx + 1 < rbytes.len() {
                idx += 2;
                continue;
            }
            match rbytes[idx] {
                b'(' => parens += 1,
                b')' => {
                    parens -= 1;
                    if parens == 0 {
                        return Some((label_end, label_end + 2 + idx + 1));
                    }
                }
                _ => {}
            }
            idx += 1;
        }
    } else if let Some(after_ref) = rest.strip_prefix('[')
        && let Some(close) = after_ref.find(']')
    {
        return Some((label_end, label_end + 2 + close + 1));
    }
    None
}

fn strip_inline_markup(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        match ch {
            '`' | '*' => {
                index += 1;
            }
            '~' if chars.get(index + 1) == Some(&'~') => {
                index += 2;
            }
            '_' => {
                let prev_alnum = index > 0 && chars[index - 1].is_alphanumeric();
                let next_alnum = chars.get(index + 1).is_some_and(|c| c.is_alphanumeric());
                if prev_alnum && next_alnum {
                    out.push('_');
                }
                index += 1;
            }
            _ => {
                out.push(ch);
                index += 1;
            }
        }
    }
    out
}

fn normalize_title(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    for word in raw.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    (!out.is_empty()).then_some(out)
}

struct LineScanner<'a> {
    text: &'a str,
    offset: usize,
}

impl<'a> LineScanner<'a> {
    fn new(text: &'a str) -> Self {
        Self { text, offset: 0 }
    }

    fn next_line(&mut self) -> Option<(&'a str, usize)> {
        if self.offset >= self.text.len() {
            return None;
        }
        let start = self.offset;
        let rest = &self.text[start..];
        let (line_end, next_offset) = match rest.find('\n') {
            Some(pos) => (start + pos, start + pos + 1),
            None => (self.text.len(), self.text.len()),
        };
        let line = self.text[start..line_end]
            .strip_suffix('\r')
            .unwrap_or(&self.text[start..line_end]);
        self.offset = next_offset;
        Some((line, next_offset))
    }
}

fn open_probe_file(path: &Path) -> Result<File> {
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    ensure!(file.metadata()?.is_file(), t!("storage.regular_file"));
    Ok(file)
}

fn decode_probe_prefix(bytes: &[u8]) -> Option<&str> {
    if unicode_encoding(bytes).is_some() || has_binary_signature(bytes) || bytes.contains(&0) {
        return None;
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => Some(text),
        Err(error) if error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()]).ok()
        }
        Err(_) => None,
    }
}

pub(crate) fn probe_markdown_title_with_meta_at(
    path: &Path,
) -> Result<(Option<SystemTime>, u64, Option<String>)> {
    let file = open_probe_file(path)?;
    let metadata = file.metadata()?;
    let modified = metadata.modified().ok();
    let len = metadata.len();
    let mut bytes = Vec::new();
    file.take(MARKDOWN_TITLE_PROBE_BYTES)
        .read_to_end(&mut bytes)?;
    let title = decode_probe_prefix(&bytes).and_then(extract_markdown_title);
    Ok((modified, len, title))
}

pub(crate) fn probe_markdown_title_at(path: &Path) -> Result<Option<String>> {
    Ok(probe_markdown_title_with_meta_at(path)?.2)
}

impl Repository {
    pub(crate) fn probe_markdown_title_local(&self, path: &Path) -> Option<String> {
        self.resolve(path)
            .and_then(|path| probe_markdown_title_at(&path))
            .ok()
            .flatten()
    }
}

#[cfg(feature = "desktop")]
pub(crate) fn probe_markdown_titles(
    repo: Option<&Repository>,
    paths: &[PathBuf],
) -> Result<Vec<Option<String>>> {
    if let Some(ssh) = repo.and_then(|repo| repo.ssh.as_ref())
        && paths.iter().all(|path| !path.is_absolute())
    {
        if !ssh.supports_markdown_titles() {
            return Ok(vec![None; paths.len()]);
        }
        let paths = paths
            .iter()
            .map(|path| crate::remote::RepoPath::from_local(path))
            .collect::<Result<Vec<_>>>()?;
        return ssh.call(crate::remote::Request::MarkdownTitles(paths));
    }
    Ok(paths
        .iter()
        .map(|path| {
            if path.is_absolute() {
                resolve_local_file(path)
                    .and_then(|path| probe_markdown_title_at(&path))
                    .ok()
                    .flatten()
            } else {
                repo.filter(|repo| repo.ssh.is_none())
                    .and_then(|repo| repo.probe_markdown_title_local(path))
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_frontmatter_title_over_heading() {
        let doc = "---\ntitle: \"Frontmatter Title\"\ndate: 2026-11-30\n---\n\n# Heading Title\n";
        assert_eq!(
            extract_markdown_title(doc).as_deref(),
            Some("Frontmatter Title")
        );
        assert_eq!(
            extract_frontmatter_title(doc).as_deref(),
            Some("Frontmatter Title")
        );
    }

    #[test]
    fn handles_yaml_and_toml_frontmatter_variants() {
        assert_eq!(
            extract_markdown_title("---\ntitle: 'Single ''Quoted'' Title'\n---\n# Heading")
                .as_deref(),
            Some("Single 'Quoted' Title")
        );
        assert_eq!(
            extract_markdown_title("---\ntitle: Unquoted Title # inline comment\n---\n").as_deref(),
            Some("Unquoted Title")
        );
        assert_eq!(
            extract_markdown_title("+++\ntitle = \"TOML \\\"Title\\\"\"\n+++\n# Heading")
                .as_deref(),
            Some("TOML \"Title\"")
        );
        assert_eq!(
            extract_markdown_title("---\n# YAML comment\nauthor: agent\n---\n# Real Heading")
                .as_deref(),
            Some("Real Heading")
        );
        assert_eq!(
            extract_markdown_title("---\n# Unclosed YAML comment\nauthor: agent\n"),
            None
        );
    }

    #[test]
    fn extracts_atx_and_setext_headings_and_skips_fences_and_comments() {
        let doc = "\u{feff}<!--\n# Commented Heading\n-->\n\n```rust\n# Code Comment\n```\n\n~~~md\n# Tilde Fence\n~~~\n\n## **API** `Auth` [Guide](https://example.com) ###\n";
        assert_eq!(
            extract_markdown_title(doc).as_deref(),
            Some("API Auth Guide")
        );
        assert_eq!(
            extract_markdown_title("Intro text\n\nSetext *Document* Title\n===\n").as_deref(),
            Some("Setext Document Title")
        );
        assert_eq!(
            extract_markdown_title("snake_case_identifier\n---\n").as_deref(),
            Some("snake_case_identifier")
        );
    }

    #[test]
    fn probes_prefix_safely_at_utf8_boundary_and_large_files() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let large = temp.path().join("large.md");
        let mut content = String::from("# 大文件标题\n\n");
        content.push_str(&"正文内容。".repeat(300_000));
        std::fs::write(&large, content)?;
        assert_eq!(
            probe_markdown_title_at(&large)?.as_deref(),
            Some("大文件标题")
        );

        // Truncate a 3-byte CJK char across the 8 KiB probe boundary.
        let boundary = temp.path().join("boundary.md");
        let mut raw = vec![b' '; MARKDOWN_TITLE_PROBE_BYTES as usize - 1];
        raw.extend_from_slice("中".as_bytes());
        std::fs::write(&boundary, raw)?;
        assert_eq!(probe_markdown_title_at(&boundary)?, None);

        let binary = temp.path().join("binary.md");
        std::fs::write(&binary, b"\x7fELF\0# Fake")?;
        assert_eq!(probe_markdown_title_at(&binary)?, None);
        Ok(())
    }
}

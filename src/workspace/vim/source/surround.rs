use std::ops::Range;

use gpui_component::input::{Rope, TabSize};

use super::{block::indent_text, clip_to_char, line, line_end, previous};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Pair {
    pub(super) open: char,
    pub(super) close: char,
    pub(super) pad: bool,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum SurroundTarget {
    Pair(Pair),
    AnyQuote,
    Tag,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum SurroundSpec {
    Pair(Pair),
    Tag {
        open: String,
        close: String,
        preserve_attrs: bool,
    },
}

#[derive(Clone, Debug)]
pub(super) struct TagMatch {
    pub(super) outer: Range<usize>,
    pub(super) inner: Range<usize>,
    pub(super) attrs: String,
}

#[derive(Clone, Debug)]
pub(super) struct ExistingMatch {
    pub(super) outer: Range<usize>,
    pub(super) inner: Range<usize>,
    pub(super) trim_padding: bool,
    pub(super) attrs: String,
}

impl ExistingMatch {
    pub(super) fn body_range(&self, text: &Rope, trim_line_breaks: bool) -> Range<usize> {
        if !self.trim_padding {
            return self.inner.clone();
        }
        let body = text.slice(self.inner.clone()).to_string();
        let padding =
            |ch| matches!(ch, ' ' | '\t') || (trim_line_breaks && matches!(ch, '\r' | '\n'));
        let leading = body.len() - body.trim_start_matches(padding).len();
        let start = self.inner.start + leading;
        start..start + body[leading..].trim_end_matches(padding).len()
    }

    pub(super) fn deletion_ranges(&self, text: &Rope) -> [Range<usize>; 2] {
        let open_row = line(text, self.outer.start).start;
        let close_row = line(text, self.outer.end.saturating_sub(1)).start;
        let multiline = open_row != close_row;
        let body = self.body_range(text, multiline);
        let mut open = self.outer.start..body.start;
        let mut close = body.end..self.outer.end;

        if multiline {
            let open_line_end = line_end(text, open.start);
            let close_line_end = line_end(text, close_row);
            if horizontal_space(text, open_row..open.start)
                && horizontal_space(text, self.inner.start..open_line_end)
            {
                open.start = open_row;
                open.end = open.end.max(line(text, open_row).end);
            }
            if horizontal_space(text, close_row..self.inner.end)
                && horizontal_space(text, close.end..close_line_end)
            {
                close.start = close.start.min(previous(text, close_row));
                close.end = close_line_end;
            }
        }

        if open.end >= close.start {
            [open.start..close.end, close.end..close.end]
        } else {
            [open, close]
        }
    }
}

fn horizontal_space(text: &Rope, range: Range<usize>) -> bool {
    range.start <= range.end && text.slice(range).chars().all(|ch| matches!(ch, ' ' | '\t'))
}

impl Pair {
    pub(super) fn for_target_key(key: char) -> Option<Self> {
        let (open, close) = match key {
            '(' | ')' | 'b' => ('(', ')'),
            '[' | ']' | 'r' => ('[', ']'),
            '{' | '}' | 'B' => ('{', '}'),
            '<' | '>' | 'a' => ('<', '>'),
            '\'' | '"' | '`' => (key, key),
            _ if key.is_ascii_punctuation() => (key, key),
            _ => return None,
        };
        Some(Self {
            open,
            close,
            pad: key == open && open != close,
        })
    }

    pub(super) fn for_add_key(key: char) -> Option<Self> {
        Self::for_target_key(key)
    }

    pub(super) fn enclosing(self, text: &Rope, at: usize, count: usize) -> Option<Range<usize>> {
        if self.open == self.close {
            find_symmetric_in_line(text, self.open, at, count)
        } else {
            find_bracket(text, self.open, self.close, at, count)
        }
    }

    #[cfg(test)]
    pub(super) fn body(self, text: &Rope, range: Range<usize>) -> String {
        let start = range.start + self.open.len_utf8();
        let end = range.end.saturating_sub(self.close.len_utf8());
        if start > end {
            return String::new();
        }
        let body = text.slice(start..end).to_string();
        if self.pad {
            body.trim_matches([' ', '\t']).to_owned()
        } else {
            body
        }
    }
}

impl SurroundTarget {
    pub(super) fn for_key(key: char) -> Option<Self> {
        match key {
            'q' => Some(Self::AnyQuote),
            't' | 'T' => Some(Self::Tag),
            _ => Pair::for_target_key(key).map(Self::Pair),
        }
    }

    pub(super) fn find(&self, text: &Rope, at: usize, count: usize) -> Option<ExistingMatch> {
        match self {
            Self::Pair(pair) => {
                let outer = pair.enclosing(text, at, count)?;
                let start = outer.start + pair.open.len_utf8();
                let end = outer.end.saturating_sub(pair.close.len_utf8());
                Some(ExistingMatch {
                    outer,
                    inner: start..end.max(start),
                    trim_padding: pair.pad,
                    attrs: String::new(),
                })
            }
            Self::AnyQuote => {
                let (outer, quote) = find_any_quote_in_line(text, at, count)?;
                let len = quote.len_utf8();
                Some(ExistingMatch {
                    outer: outer.clone(),
                    inner: (outer.start + len)..outer.end.saturating_sub(len),
                    trim_padding: false,
                    attrs: String::new(),
                })
            }
            Self::Tag => {
                let tag = find_tag(text, at, count)?;
                Some(ExistingMatch {
                    outer: tag.outer,
                    inner: tag.inner,
                    trim_padding: false,
                    attrs: tag.attrs,
                })
            }
        }
    }
}

impl SurroundSpec {
    pub(super) fn from_add_key(key: char) -> Option<Self> {
        Pair::for_add_key(key).map(Self::Pair)
    }

    pub(super) fn from_tag_input(input: &str, preserve_attrs: bool) -> Option<Self> {
        let (open, close) = parse_tag_input(input, "", false)?;
        Some(Self::Tag {
            open,
            close,
            preserve_attrs,
        })
    }

    pub(super) fn delimiters<'a>(&'a self, existing_attrs: &str) -> (String, String) {
        match self {
            Self::Pair(pair) => {
                let pad = if pair.pad { " " } else { "" };
                (
                    format!("{}{pad}", pair.open),
                    format!("{pad}{}", pair.close),
                )
            }
            Self::Tag {
                open,
                close,
                preserve_attrs,
            } => {
                if *preserve_attrs && !existing_attrs.is_empty() {
                    let trimmed = open.strip_prefix('<').and_then(|s| s.strip_suffix('>'));
                    if let Some(inner) = trimmed
                        && !inner.contains(char::is_whitespace)
                    {
                        return (format!("<{inner}{existing_attrs}>"), close.clone());
                    }
                }
                (open.clone(), close.clone())
            }
        }
    }

    pub(super) fn wrap(&self, value: &str, existing_attrs: &str) -> String {
        let (open, close) = self.delimiters(existing_attrs);
        format!("{open}{value}{close}")
    }

    pub(super) fn wrap_lines(
        &self,
        value: &str,
        existing_attrs: &str,
        line_indent: &str,
        tab: TabSize,
        line_ending: &str,
        is_linewise: bool,
    ) -> String {
        let (open, close) = self.delimiters(existing_attrs);
        wrap_delimited_lines(
            open.trim_end_matches(' '),
            close.trim_start_matches(' '),
            value,
            line_indent,
            tab,
            line_ending,
            is_linewise,
        )
    }
}

pub(super) fn buffer_line_ending(text: &Rope) -> &'static str {
    let sample_end = clip_to_char(text, 4096);
    if text.slice(0..sample_end).to_string().contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

fn wrap_delimited_lines(
    open: &str,
    close: &str,
    value: &str,
    line_indent: &str,
    tab: TabSize,
    line_ending: &str,
    is_linewise: bool,
) -> String {
    let (body, trailing_ending) = if let Some(stripped) = value.strip_suffix("\r\n") {
        (stripped, "\r\n")
    } else if let Some(stripped) = value.strip_suffix('\n') {
        (stripped, "\n")
    } else {
        (value, "")
    };
    let step = indent_text(tab, 0, tab.tab_size);
    let inner_indent = format!("{line_indent}{step}");
    let mut indented = String::new();
    let lines: Vec<&str> = body.split('\n').collect();
    for (idx, line_part) in lines.iter().enumerate() {
        let clean = line_part.strip_suffix('\r').unwrap_or(line_part);
        if idx > 0 {
            indented.push_str(line_ending);
        }
        if !clean.is_empty() {
            if idx == 0 && !is_linewise {
                indented.push_str(&inner_indent);
                indented.push_str(clean.trim_start_matches([' ', '\t']));
            } else {
                indented.push_str(&step);
                indented.push_str(clean);
            }
        }
    }
    let prefix = if is_linewise { line_indent } else { "" };
    format!(
        "{prefix}{open}{line_ending}{indented}{line_ending}{line_indent}{close}{trailing_ending}"
    )
}

pub(super) fn parse_tag_input(
    input: &str,
    existing_attrs: &str,
    preserve_attrs: bool,
) -> Option<(String, String)> {
    let trimmed = input.trim();
    let trimmed = trimmed.strip_prefix('<').unwrap_or(trimmed);
    let trimmed = trimmed.strip_suffix('>').unwrap_or(trimmed).trim();
    if trimmed.is_empty() {
        return None;
    }
    let self_closing = trimmed.ends_with('/');
    let core = trimmed.trim_end_matches('/').trim();
    let name = core
        .split(|ch: char| ch.is_whitespace() || ch == '/')
        .next()
        .filter(|name| !name.is_empty())?;
    let has_attrs = core.len() > name.len();
    let open = if preserve_attrs && !has_attrs && !existing_attrs.is_empty() {
        format!("<{name}{existing_attrs}>")
    } else if self_closing {
        format!("<{core} />")
    } else {
        format!("<{core}>")
    };
    let close = if self_closing {
        String::new()
    } else {
        format!("</{name}>")
    };
    Some((open, close))
}

fn is_apostrophe(line_bytes: &[u8], idx: usize) -> bool {
    let prev = idx
        .checked_sub(1)
        .and_then(|i| line_bytes.get(i))
        .is_some_and(u8::is_ascii_alphanumeric);
    let next = line_bytes
        .get(idx + 1)
        .is_some_and(u8::is_ascii_alphanumeric);
    prev && next
}

fn find_symmetric_in_line(
    text: &Rope,
    delim: char,
    at: usize,
    count: usize,
) -> Option<Range<usize>> {
    if count > 1 {
        return None;
    }
    let row = line(text, at);
    let end = line_end(text, at);
    let content = text.slice(row.start..end).to_string();
    let bytes = content.as_bytes();
    let mut positions = Vec::new();
    let mut escaped = false;
    let mut offset = 0usize;
    for ch in content.chars() {
        let len = ch.len_utf8();
        if escaped {
            escaped = false;
        } else if ch == '\\' && delim != '\\' {
            escaped = true;
        } else if ch == delim && !(delim == '\'' && is_apostrophe(bytes, offset)) {
            positions.push((row.start + offset, row.start + offset + len));
        }
        offset += len;
    }
    let mut pairs = positions.chunks_exact(2).map(|pair| pair[0].0..pair[1].1);
    let mut fallback = None;
    for pair in &mut pairs {
        if (pair.start..pair.end).contains(&at) {
            return Some(pair);
        }
        if fallback.is_none() && pair.start > at {
            fallback = Some(pair);
        }
    }
    fallback
}

fn find_any_quote_in_line(text: &Rope, at: usize, count: usize) -> Option<(Range<usize>, char)> {
    if count > 1 {
        return None;
    }
    let row = line(text, at);
    let end = line_end(text, at);
    let content = text.slice(row.start..end).to_string();
    let bytes = content.as_bytes();
    let mut spans: Vec<(Range<usize>, char)> = Vec::new();
    let mut open: Option<(usize, char)> = None;
    let mut escaped = false;
    let mut offset = 0usize;
    for ch in content.chars() {
        let len = ch.len_utf8();
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if let Some((start, q)) = open {
            if ch == q && !(q == '\'' && is_apostrophe(bytes, offset)) {
                spans.push((row.start + start..row.start + offset + len, q));
                open = None;
            }
        } else if matches!(ch, '"' | '\'' | '`') && !(ch == '\'' && is_apostrophe(bytes, offset)) {
            open = Some((offset, ch));
        }
        offset += len;
    }
    let mut fallback = None;
    for (range, q) in spans {
        if (range.start..range.end).contains(&at) {
            return Some((range, q));
        }
        if fallback.is_none() && range.start > at {
            fallback = Some((range, q));
        }
    }
    fallback
}

fn looks_like_char_or_str(bytes: &[u8], start: usize) -> bool {
    let mut i = start + 1;
    let limit = (start + 12).min(bytes.len());
    let mut escaped = false;
    while i < limit {
        let b = bytes[i];
        if escaped {
            escaped = false;
        } else if b == b'\\' {
            escaped = true;
        } else if b == b'\'' {
            return true;
        } else if b == b'\n' {
            return false;
        }
        i += 1;
    }
    false
}

/// Scans `text` while skipping strings and `//` / `/* */` comments that do not contain `at`.
fn next_code_tokens(source: &str, at: usize) -> Vec<(usize, char)> {
    let bytes = source.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            let mut end = i + 2;
            while end < bytes.len() && bytes[end] != b'\n' {
                end += 1;
            }
            if !(i..end).contains(&at) {
                i = end;
                continue;
            }
        }
        if b == b'/'
            && bytes.get(i + 1) == Some(&b'*')
            && let Some(rel) = source[i + 2..].find("*/")
        {
            let end = i + 2 + rel + 2;
            if !(i..end).contains(&at) {
                i = end;
                continue;
            }
        }
        if (b == b'"' || b == b'`')
            && let Some(end) = find_closing_quote_same_line(bytes, i, b)
            && !(i..=end).contains(&at)
        {
            i = end + 1;
            continue;
        }
        if b == b'\''
            && !is_apostrophe(bytes, i)
            && looks_like_char_or_str(bytes, i)
            && let Some(end) = find_closing_quote_same_line(bytes, i, b'\'')
            && !(i..=end).contains(&at)
        {
            i = end + 1;
            continue;
        }
        let ch = source[i..].chars().next().unwrap();
        out.push((i, ch));
        i += ch.len_utf8();
    }
    out
}

fn find_closing_quote_same_line(bytes: &[u8], start: usize, quote: u8) -> Option<usize> {
    let mut i = start + 1;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            return None;
        }
        if escaped {
            escaped = false;
        } else if b == b'\\' {
            escaped = true;
        } else if b == quote {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_bracket(
    text: &Rope,
    open: char,
    close: char,
    at: usize,
    count: usize,
) -> Option<Range<usize>> {
    let source = text.to_string();
    let tokens = next_code_tokens(&source, at);
    let mut opens = Vec::new();
    let mut remaining = count;
    for &(index, ch) in &tokens {
        if ch == close && !opens.is_empty() {
            let start = opens.pop().unwrap();
            if (start..=index).contains(&at) {
                remaining -= 1;
                if remaining == 0 {
                    return Some(start..index + ch.len_utf8());
                }
            }
        } else if ch == open {
            opens.push(index);
        }
    }
    if count == 1 {
        let row_end = line_end(text, at);
        let mut depth = 0usize;
        let mut start = None;
        for &(index, ch) in &tokens {
            if index <= at {
                continue;
            }
            if start.is_none() {
                if index >= row_end {
                    break;
                }
                if ch == open {
                    start = Some(index);
                    depth = 1;
                }
            } else if ch == open {
                depth += 1;
            } else if ch == close {
                depth -= 1;
                if depth == 0 {
                    return Some(start.unwrap()..index + ch.len_utf8());
                }
            }
        }
    }
    None
}

fn is_void_html_tag(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

pub(super) fn find_tag(text: &Rope, at: usize, count: usize) -> Option<TagMatch> {
    let source = text.to_string();
    let bytes = source.as_bytes();
    let mut stack: Vec<(usize, usize, String, String)> = Vec::new();
    let mut remaining = count;
    let mut forward_candidate: Option<TagMatch> = None;
    let row_end = line_end(text, at);

    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if source[i..].starts_with("<!--") {
            if let Some(end) = source[i + 4..].find("-->") {
                i = i + 4 + end + 3;
                continue;
            }
            break;
        }
        let closing = bytes.get(i + 1) == Some(&b'/');
        let name_start = i + if closing { 2 } else { 1 };
        if !bytes
            .get(name_start)
            .is_some_and(|b| b.is_ascii_alphabetic())
        {
            i += 1;
            continue;
        }
        let mut name_end = name_start;
        while name_end < bytes.len()
            && (bytes[name_end].is_ascii_alphanumeric()
                || matches!(bytes[name_end], b'-' | b'_' | b':'))
        {
            name_end += 1;
        }
        let name = &source[name_start..name_end];
        if name_end < bytes.len()
            && !bytes[name_end].is_ascii_whitespace()
            && bytes[name_end] != b'>'
            && !(bytes[name_end] == b'/' && bytes.get(name_end + 1) == Some(&b'>'))
        {
            i += 1;
            continue;
        }
        let mut j = name_end;
        let mut quote: Option<u8> = None;
        let mut tag_end = None;
        while j < bytes.len() {
            let b = bytes[j];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b'>' {
                tag_end = Some(j + 1);
                break;
            } else if b == b'<' {
                break;
            }
            j += 1;
        }
        let Some(tag_end) = tag_end else {
            i += 1;
            continue;
        };

        if closing {
            let close_name = name.to_ascii_lowercase();
            if let Some(pos) = stack.iter().rposition(|item| item.2 == close_name) {
                let (open_start, inner_start, _, attrs) = stack.remove(pos);
                stack.truncate(pos);
                let m = TagMatch {
                    outer: open_start..tag_end,
                    inner: inner_start..i,
                    attrs,
                };
                if (open_start..tag_end).contains(&at) {
                    remaining -= 1;
                    if remaining == 0 {
                        return Some(m);
                    }
                } else if count == 1
                    && forward_candidate.is_none()
                    && open_start > at
                    && open_start < row_end
                {
                    forward_candidate = Some(m);
                }
            }
        } else {
            let self_closing = source[name_end..tag_end - 1].trim_end().ends_with('/');
            if !self_closing && !is_void_html_tag(name) {
                let attrs = source[name_end..tag_end - 1].to_owned();
                stack.push((i, tag_end, name.to_ascii_lowercase(), attrs));
            }
        }
        i = tag_end;
    }

    forward_candidate
}

pub(super) fn matching(text: &Rope, at: usize) -> Option<usize> {
    let row_end = line(text, at).end;
    let source = text.to_string();
    let tokens = next_code_tokens(&source, at);
    let pos = tokens.iter().position(|&(idx, ch)| {
        idx >= at && idx < row_end && matches!(ch, '(' | '[' | '{' | ')' | ']' | '}')
    })?;
    let (from, ch) = tokens[pos];
    let (open, close, forward) = match ch {
        '(' => ('(', ')', true),
        '[' => ('[', ']', true),
        '{' => ('{', '}', true),
        ')' => (')', '(', false),
        ']' => (']', '[', false),
        '}' => ('}', '{', false),
        _ => return None,
    };

    let mut depth = 0usize;
    let mut visit = |c| {
        if c == open {
            depth += 1;
        } else if c == close {
            depth -= 1;
        }
        depth == 0
    };
    if forward {
        for &(offset, c) in &tokens[pos..] {
            if visit(c) {
                return Some(offset);
            }
        }
    } else {
        for &(offset, c) in tokens[..=pos].iter().rev() {
            if offset > from {
                continue;
            }
            if visit(c) {
                return Some(offset);
            }
        }
    }
    None
}

pub(super) fn unmatched_bracket(
    text: &Rope,
    open: char,
    close: char,
    forward: bool,
    at: usize,
    count: usize,
) -> Option<usize> {
    let source = text.to_string();
    let tokens = next_code_tokens(&source, at);
    let mut remaining = count.max(1);
    let mut balance = 0usize;
    if forward {
        for &(offset, ch) in tokens.iter().filter(|&&(idx, _)| idx > at) {
            if ch == open {
                balance += 1;
            } else if ch == close {
                if balance == 0 {
                    remaining -= 1;
                    if remaining == 0 {
                        return Some(offset);
                    }
                } else {
                    balance -= 1;
                }
            }
        }
    } else {
        for &(offset, ch) in tokens.iter().filter(|&&(idx, _)| idx < at).rev() {
            if ch == close {
                balance += 1;
            } else if ch == open {
                if balance == 0 {
                    remaining -= 1;
                    if remaining == 0 {
                        return Some(offset);
                    }
                } else {
                    balance -= 1;
                }
            }
        }
    }
    None
}

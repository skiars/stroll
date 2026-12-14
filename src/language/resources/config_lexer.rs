use std::{borrow::Cow, ops::Range, sync::Arc};

use gpui::SharedString;
use gpui_base::input::{LineType, Rope};
use gpui_component::highlighter::{IncrementalLanguageTokenizer, TokenizedSource, TokenizerState};

const LINES_PER_BLOCK: usize = 128;
const LINE_TYPE: LineType = LineType::LF_CR;
type Captures = [(Range<usize>, SharedString)];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ConfigKind {
    Ini,
    Dotenv,
    Conf,
    Ignore,
    Diff,
}

#[derive(Clone, Copy)]
struct ValueOpts {
    semicolon_comment: bool,
    percent_specifier: bool,
}

#[derive(Clone)]
struct Block {
    len: usize,
    captures: Arc<Captures>,
}

#[derive(Default)]
struct Snapshot {
    text: Rope,
    blocks: Vec<Block>,
}

pub(super) fn tokenizer(kind: ConfigKind) -> IncrementalLanguageTokenizer {
    Arc::new(move |text, previous, cancelled| tokenize(kind, text, previous, cancelled))
}

fn tokenize(
    kind: ConfigKind,
    text: &Rope,
    previous: Option<&TokenizerState>,
    cancelled: &dyn Fn() -> bool,
) -> Option<TokenizedSource> {
    let empty = Snapshot::default();
    let old = previous
        .and_then(|state| state.downcast_ref::<Snapshot>())
        .unwrap_or(&empty);

    let mut blocks = Vec::with_capacity(old.blocks.len());
    let mut start = 0;
    for block in &old.blocks {
        if cancelled() {
            return None;
        }
        if !same_block(text, start, &old.text, start, block.len) {
            break;
        }
        start += block.len;
        blocks.push(block.clone());
    }

    let mut suffix = old.blocks.len();
    let mut suffix_start = text.len();
    let mut old_end = old.text.len();
    while suffix > blocks.len() {
        if cancelled() {
            return None;
        }
        let len = old.blocks[suffix - 1].len;
        if len > suffix_start - start
            || !same_block(text, suffix_start - len, &old.text, old_end - len, len)
        {
            break;
        }
        suffix -= 1;
        suffix_start -= len;
        old_end -= len;
    }

    while start < suffix_start {
        let row = text.byte_to_line_idx(start, LINE_TYPE);
        let end_row = (row + LINES_PER_BLOCK).min(text.len_lines(LINE_TYPE));
        let end = text.line_to_byte_idx(end_row, LINE_TYPE).min(suffix_start);
        if end <= start {
            break;
        }
        blocks.push(parse_block(kind, text, start..end, cancelled)?);
        start = end;
    }

    if suffix < old.blocks.len() {
        blocks.extend_from_slice(&old.blocks[suffix..]);
    }

    let mut captures = Vec::new();
    let mut base = 0;
    for block in &blocks {
        if cancelled() {
            return None;
        }
        captures.extend(
            block
                .captures
                .iter()
                .map(|(range, name)| (base + range.start..base + range.end, name.clone())),
        );
        base += block.len;
    }

    Some(TokenizedSource {
        captures,
        state: Arc::new(Snapshot {
            text: text.clone(),
            blocks,
        }),
    })
}

fn parse_block(
    kind: ConfigKind,
    text: &Rope,
    range: Range<usize>,
    cancelled: &dyn Fn() -> bool,
) -> Option<Block> {
    let mut captures = Vec::new();
    let mut offset = 0;
    for line in text.slice(range.clone()).lines(LINE_TYPE) {
        if offset == range.len() {
            break;
        }
        if cancelled() {
            return None;
        }
        let line = Cow::from(line);
        let content = line.strip_suffix('\n').unwrap_or(&line);
        let content = content.strip_suffix('\r').unwrap_or(content);
        lex_line(kind, content, offset, &mut captures);
        offset += line.len();
    }
    Some(Block {
        len: range.len(),
        captures: captures.into(),
    })
}

fn same_block(text: &Rope, start: usize, old: &Rope, old_start: usize, len: usize) -> bool {
    let end = start + len;
    let line_boundary = |offset| {
        offset == 0
            || offset == text.len()
            || text.byte(offset - 1) == b'\n'
            || (text.byte(offset - 1) == b'\r' && text.byte(offset) != b'\n')
    };
    end <= text.len()
        && line_boundary(start)
        && line_boundary(end)
        && text.slice(start..end) == old.slice(old_start..old_start + len)
}

fn push_capture(
    captures: &mut Vec<(Range<usize>, SharedString)>,
    base: usize,
    start: usize,
    end: usize,
    name: &'static str,
) {
    if start < end {
        captures.push((base + start..base + end, SharedString::new_static(name)));
    }
}

fn leading_ws(line: &str) -> usize {
    line.bytes()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(line.len())
}

fn lex_line(
    kind: ConfigKind,
    line: &str,
    base: usize,
    captures: &mut Vec<(Range<usize>, SharedString)>,
) {
    match kind {
        ConfigKind::Diff => lex_diff_line(line, base, captures),
        ConfigKind::Ignore => lex_ignore_line(line, base, captures),
        ConfigKind::Ini => lex_ini_line(line, base, captures),
        ConfigKind::Dotenv => lex_dotenv_line(line, base, captures),
        ConfigKind::Conf => lex_conf_line(line, base, captures),
    }
}

fn lex_diff_line(line: &str, base: usize, captures: &mut Vec<(Range<usize>, SharedString)>) {
    let len = line.len();
    if len == 0 {
        return;
    }
    if line.starts_with("diff --git ")
        || line.starts_with("diff -")
        || line.starts_with("--- ")
        || line.starts_with("+++ ")
    {
        push_capture(captures, base, 0, len, "title");
        return;
    }
    if let Some(rest) = line.strip_prefix("@@ ") {
        if let Some(rel) = rest.find(" @@") {
            let header_end = 3 + rel + 3;
            push_capture(captures, base, 0, header_end, "attribute");
            if header_end < len {
                push_capture(captures, base, header_end, len, "comment");
            }
        } else {
            push_capture(captures, base, 0, len, "attribute");
        }
        return;
    }
    if line.starts_with("@@") {
        push_capture(captures, base, 0, len, "attribute");
        return;
    }
    if line.starts_with('+') {
        push_capture(captures, base, 0, len, "string.diff.plus");
        return;
    }
    if line.starts_with('-') {
        push_capture(captures, base, 0, len, "constant.diff.minus");
        return;
    }
    const META_PREFIXES: &[&str] = &[
        "index ",
        "old mode ",
        "new mode ",
        "new file mode ",
        "deleted file mode ",
        "similarity index ",
        "dissimilarity index ",
        "rename from ",
        "rename to ",
        "copy from ",
        "copy to ",
        "Binary files ",
        "GIT binary patch",
        "\\ No newline at end of file",
    ];
    if META_PREFIXES.iter().any(|prefix| line.starts_with(prefix)) {
        push_capture(captures, base, 0, len, "comment");
    }
}

fn lex_ignore_line(line: &str, base: usize, captures: &mut Vec<(Range<usize>, SharedString)>) {
    let bytes = line.as_bytes();
    let ws = leading_ws(line);
    if ws == bytes.len() {
        return;
    }
    if bytes[ws] == b'#' {
        push_capture(captures, base, ws, bytes.len(), "comment");
        return;
    }
    let mut i = ws;
    if bytes[i] == b'!' {
        push_capture(captures, base, i, i + 1, "operator");
        i += 1;
    }
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => {
                let next_len = line[i + 1..].chars().next().map_or(0, char::len_utf8);
                let end = i + 1 + next_len;
                push_capture(captures, base, i, end, "string.escape");
                i = end;
            }
            b'*' => {
                let end = if i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                    i + 2
                } else {
                    i + 1
                };
                push_capture(captures, base, i, end, "attribute");
                i = end;
            }
            b'?' => {
                push_capture(captures, base, i, i + 1, "attribute");
                i += 1;
            }
            b'[' => {
                if let Some(close_end) = find_ignore_bracket_end(line, i + 1) {
                    push_capture(captures, base, i, close_end, "attribute");
                    i = close_end;
                } else {
                    i += 1;
                }
            }
            b'/' => {
                push_capture(captures, base, i, i + 1, "punctuation.delimiter");
                i += 1;
            }
            _ => {
                i += line[i..].chars().next().map_or(1, char::len_utf8);
            }
        }
    }
}

fn find_ignore_bracket_end(line: &str, mut i: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    if i < bytes.len() && matches!(bytes[i], b'!' | b'^') {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b']' {
        i += 1;
    }
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => {
                let next_len = line[i + 1..].chars().next().map_or(0, char::len_utf8);
                i += 1 + next_len;
            }
            b']' => return Some(i + 1),
            _ => i += line[i..].chars().next().map_or(1, char::len_utf8),
        }
    }
    None
}

fn lex_ini_line(line: &str, base: usize, captures: &mut Vec<(Range<usize>, SharedString)>) {
    let bytes = line.as_bytes();
    let ws = leading_ws(line);
    if ws == bytes.len() {
        return;
    }
    if matches!(bytes[ws], b'#' | b';') {
        push_capture(captures, base, ws, bytes.len(), "comment");
        return;
    }
    let opts = ValueOpts {
        semicolon_comment: true,
        percent_specifier: true,
    };
    if bytes[ws] == b'[' && lex_section_header(line, ws, opts, base, captures) {
        return;
    }
    if let Some(sep_idx) = find_unquoted_separator(line, ws, &[b'=', b':'], &[b'#', b';']) {
        let key = line[ws..sep_idx].trim_end();
        if !key.is_empty() && !key.starts_with(['"', '\'']) {
            push_capture(captures, base, ws, ws + key.len(), "property");
            push_capture(captures, base, sep_idx, sep_idx + 1, "operator");
            scan_value_tokens(line, sep_idx + 1, opts, base, captures);
            return;
        }
    }
    scan_value_tokens(line, ws, opts, base, captures);
}

fn lex_dotenv_line(line: &str, base: usize, captures: &mut Vec<(Range<usize>, SharedString)>) {
    let bytes = line.as_bytes();
    let ws = leading_ws(line);
    if ws == bytes.len() {
        return;
    }
    if matches!(bytes[ws], b'#' | b'!') {
        push_capture(captures, base, ws, bytes.len(), "comment");
        return;
    }
    let mut pos = ws;
    if line[ws..].starts_with("export") {
        let after = ws + "export".len();
        if bytes.get(after).is_some_and(u8::is_ascii_whitespace) {
            push_capture(captures, base, ws, after, "keyword");
            pos = after + leading_ws(&line[after..]);
        }
    }
    let sep_idx = find_unquoted_separator(line, pos, &[b'='], &[b'#'])
        .or_else(|| find_unquoted_separator(line, pos, &[b':'], &[b'#']));
    if let Some(sep_idx) = sep_idx {
        let key = line[pos..sep_idx].trim_end();
        if !key.is_empty() && !key.starts_with(['"', '\'']) {
            push_capture(captures, base, pos, pos + key.len(), "property");
            push_capture(captures, base, sep_idx, sep_idx + 1, "operator");
            let opts = ValueOpts {
                semicolon_comment: false,
                percent_specifier: false,
            };
            scan_value_tokens(line, sep_idx + 1, opts, base, captures);
            return;
        }
    }
    let opts = ValueOpts {
        semicolon_comment: false,
        percent_specifier: false,
    };
    scan_value_tokens(line, pos, opts, base, captures);
}

fn lex_conf_line(line: &str, base: usize, captures: &mut Vec<(Range<usize>, SharedString)>) {
    let bytes = line.as_bytes();
    let ws = leading_ws(line);
    if ws == bytes.len() {
        return;
    }
    if matches!(bytes[ws], b'#' | b';') {
        push_capture(captures, base, ws, bytes.len(), "comment");
        return;
    }
    let opts = ValueOpts {
        semicolon_comment: false,
        percent_specifier: true,
    };
    if bytes[ws] == b'[' && lex_section_header(line, ws, opts, base, captures) {
        return;
    }
    if let Some(eq_idx) = find_unquoted_separator(line, ws, &[b'='], &[b'#', b'{', b'}', b';']) {
        let key = line[ws..eq_idx].trim_end();
        if !key.is_empty()
            && !key
                .bytes()
                .any(|b| b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b'{' | b'}'))
        {
            push_capture(captures, base, ws, ws + key.len(), "property");
            push_capture(captures, base, eq_idx, eq_idx + 1, "operator");
            scan_value_tokens(line, eq_idx + 1, opts, base, captures);
            return;
        }
    }
    let mut tok_end = ws;
    while tok_end < bytes.len() {
        let b = bytes[tok_end];
        if b.is_ascii_whitespace() || matches!(b, b'{' | b'}' | b';' | b'#') {
            break;
        }
        tok_end += line[tok_end..].chars().next().map_or(1, char::len_utf8);
    }
    if tok_end > ws {
        let tok = &line[ws..tok_end];
        let first = bytes[ws];
        if (first.is_ascii_alphabetic() || matches!(first, b'_' | b'@' | b'%'))
            && !tok.contains("://")
            && !tok.contains('/')
            && !is_boolean_word(tok)
            && !is_constant_word(tok)
        {
            push_capture(captures, base, ws, tok_end, "keyword");
            scan_value_tokens(line, tok_end, opts, base, captures);
            return;
        }
    }
    scan_value_tokens(line, ws, opts, base, captures);
}

fn lex_section_header(
    line: &str,
    ws: usize,
    opts: ValueOpts,
    base: usize,
    captures: &mut Vec<(Range<usize>, SharedString)>,
) -> bool {
    let bytes = line.as_bytes();
    let mut i = ws + 1;
    let mut quote: Option<u8> = None;
    let mut close_idx = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                let next_len = line[i + 1..].chars().next().map_or(0, char::len_utf8);
                i += 1 + next_len;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
        } else if matches!(b, b'"' | b'\'') {
            quote = Some(b);
            i += 1;
        } else if b == b']' {
            close_idx = Some(i);
            break;
        } else {
            i += line[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    let Some(close_idx) = close_idx else {
        return false;
    };
    push_capture(captures, base, ws, ws + 1, "punctuation.bracket");
    let mut cursor = ws + 1;
    while cursor < close_idx {
        cursor += leading_ws(&line[cursor..close_idx]);
        if cursor >= close_idx {
            break;
        }
        if matches!(bytes[cursor], b'"' | b'\'') {
            cursor = scan_quoted_string(
                line,
                cursor,
                close_idx,
                bytes[cursor],
                false,
                base,
                captures,
            );
        } else {
            let start = cursor;
            while cursor < close_idx && !matches!(bytes[cursor], b'"' | b'\'') {
                cursor += line[cursor..close_idx]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8);
            }
            let trimmed_len = line[start..cursor].trim_end().len();
            push_capture(captures, base, start, start + trimmed_len, "title");
        }
    }
    push_capture(
        captures,
        base,
        close_idx,
        close_idx + 1,
        "punctuation.bracket",
    );
    scan_value_tokens(line, close_idx + 1, opts, base, captures);
    true
}

fn find_unquoted_separator(
    line: &str,
    start: usize,
    seps: &[u8],
    stop_comments: &[u8],
) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut i = start;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                let next_len = line[i + 1..].chars().next().map_or(0, char::len_utf8);
                i += 1 + next_len;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
        } else if matches!(b, b'"' | b'\'') {
            quote = Some(b);
            i += 1;
        } else if stop_comments.contains(&b) {
            return None;
        } else if seps.contains(&b) {
            return Some(i);
        } else {
            i += line[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    None
}

fn scan_value_tokens(
    line: &str,
    start: usize,
    opts: ValueOpts,
    base: usize,
    captures: &mut Vec<(Range<usize>, SharedString)>,
) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = start;
    while i < len {
        i += leading_ws(&line[i..]);
        if i >= len {
            break;
        }
        let at_boundary = i == start || bytes[i - 1].is_ascii_whitespace();
        let b = bytes[i];
        if at_boundary && (b == b'#' || (opts.semicolon_comment && b == b';')) {
            push_capture(captures, base, i, len, "comment");
            break;
        }
        if matches!(b, b'"' | b'\'') {
            i = scan_quoted_string(line, i, len, b, b == b'"', base, captures);
            continue;
        }
        if matches!(b, b'(' | b')' | b'[' | b']' | b'{' | b'}') {
            push_capture(captures, base, i, i + 1, "punctuation.bracket");
            i += 1;
            continue;
        }
        if b == b',' || (b == b';' && !opts.semicolon_comment) {
            push_capture(captures, base, i, i + 1, "punctuation.delimiter");
            i += 1;
            continue;
        }
        if b == b'=' {
            push_capture(captures, base, i, i + 1, "operator");
            i += 1;
            continue;
        }
        if b == b'$'
            && let Some(var_end) = scan_dollar_var(line, i, len)
        {
            push_capture(captures, base, i, var_end, "variable.special");
            i = var_end;
            continue;
        }
        if opts.percent_specifier
            && b == b'%'
            && (i == start || matches!(bytes[i - 1], b' ' | b'\t' | b'/' | b'=' | b':' | b','))
            && let Some(&next) = bytes.get(i + 1)
            && (next.is_ascii_alphabetic() || next == b'%')
            && !bytes.get(i + 2).is_some_and(u8::is_ascii_alphanumeric)
        {
            push_capture(captures, base, i, i + 2, "variable.special");
            i += 2;
            continue;
        }
        if is_url_or_path_start(line, i, bytes, start) {
            let mut end = i;
            while end < len {
                let ch = bytes[end];
                if ch.is_ascii_whitespace()
                    || matches!(
                        ch,
                        b';' | b',' | b'"' | b'\'' | b'(' | b')' | b'[' | b']' | b'{' | b'}'
                    )
                {
                    break;
                }
                end += line[end..].chars().next().map_or(1, char::len_utf8);
            }
            push_capture(captures, base, i, end, "string.special");
            i = end;
            continue;
        }

        let word_start = i;
        while i < len {
            let ch = bytes[i];
            if ch.is_ascii_whitespace()
                || matches!(
                    ch,
                    b';' | b',' | b'=' | b'(' | b')' | b'[' | b']' | b'{' | b'}' | b'"' | b'\''
                )
            {
                break;
            }
            i += line[i..].chars().next().map_or(1, char::len_utf8);
        }
        if i == word_start {
            i += line[i..].chars().next().map_or(1, char::len_utf8);
            continue;
        }
        let token = &line[word_start..i];
        if is_boolean_word(token) {
            push_capture(captures, base, word_start, i, "boolean");
        } else if is_constant_word(token) {
            push_capture(captures, base, word_start, i, "constant");
        } else if is_number_like(token) {
            push_capture(captures, base, word_start, i, "number");
        }
    }
}

fn scan_quoted_string(
    line: &str,
    start: usize,
    limit: usize,
    quote: u8,
    interpolate: bool,
    base: usize,
    captures: &mut Vec<(Range<usize>, SharedString)>,
) -> usize {
    let bytes = line.as_bytes();
    let mut i = start + 1;
    let mut seg_start = start;
    while i < limit {
        let b = bytes[i];
        if b == b'\\' && i + 1 < limit {
            let next_len = line[i + 1..limit].chars().next().map_or(0, char::len_utf8);
            let esc_end = i + 1 + next_len;
            push_capture(captures, base, seg_start, i, "string");
            push_capture(captures, base, i, esc_end, "string.escape");
            seg_start = esc_end;
            i = esc_end;
            continue;
        }
        if interpolate
            && b == b'$'
            && let Some(var_end) = scan_dollar_var(line, i, limit)
        {
            push_capture(captures, base, seg_start, i, "string");
            push_capture(captures, base, i, var_end, "variable.special");
            seg_start = var_end;
            i = var_end;
            continue;
        }
        if b == quote {
            let end = i + 1;
            push_capture(captures, base, seg_start, end, "string");
            return end;
        }
        i += line[i..limit].chars().next().map_or(1, char::len_utf8);
    }
    push_capture(captures, base, seg_start, limit, "string");
    limit
}

fn scan_dollar_var(line: &str, start: usize, limit: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    if start + 1 >= limit {
        return None;
    }
    if bytes[start + 1] == b'{' {
        let close = line[start + 2..limit].find('}')?;
        return Some(start + 2 + close + 1);
    }
    let mut end = start + 1;
    if !(bytes[end].is_ascii_alphabetic() || bytes[end] == b'_') {
        return None;
    }
    while end < limit && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
        end += 1;
    }
    Some(end)
}

fn is_url_or_path_start(line: &str, i: usize, bytes: &[u8], start: usize) -> bool {
    let rest = &line[i..];
    if rest.starts_with("http://")
        || rest.starts_with("https://")
        || rest.starts_with("unix:")
        || rest.starts_with("ws://")
        || rest.starts_with("wss://")
        || rest.starts_with("ftp://")
    {
        return true;
    }
    let at_sep =
        i == start || bytes[i - 1].is_ascii_whitespace() || matches!(bytes[i - 1], b'=' | b':');
    if !at_sep {
        return false;
    }
    (rest.starts_with('/') && rest.len() > 1)
        || rest.starts_with("~/")
        || rest.starts_with("./")
        || rest.starts_with("../")
}

fn is_boolean_word(token: &str) -> bool {
    token.eq_ignore_ascii_case("true")
        || token.eq_ignore_ascii_case("false")
        || token.eq_ignore_ascii_case("yes")
        || token.eq_ignore_ascii_case("no")
        || token.eq_ignore_ascii_case("on")
        || token.eq_ignore_ascii_case("off")
}

fn is_constant_word(token: &str) -> bool {
    token.eq_ignore_ascii_case("null")
        || token.eq_ignore_ascii_case("none")
        || token.eq_ignore_ascii_case("nil")
}

fn is_number_like(token: &str) -> bool {
    if is_ipv4_like(token) {
        return true;
    }
    let s = token
        .strip_prefix('-')
        .or_else(|| token.strip_prefix('+'))
        .unwrap_or(token);
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit() || b == b'_');
    }
    if let Some(bin) = s.strip_prefix("0b").or_else(|| s.strip_prefix("0B")) {
        return !bin.is_empty() && bin.bytes().all(|b| matches!(b, b'0' | b'1' | b'_'));
    }
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut digits = 0;
    let mut seen_dot = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_digit() {
            digits += 1;
            i += 1;
        } else if b == b'.'
            && !seen_dot
            && digits > 0
            && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)
        {
            seen_dot = true;
            i += 1;
        } else {
            break;
        }
    }
    if digits == 0 {
        return false;
    }
    let suffix = &s[i..];
    if suffix.is_empty() {
        return true;
    }
    matches!(
        suffix.to_ascii_lowercase().as_str(),
        "b" | "k"
            | "m"
            | "g"
            | "t"
            | "p"
            | "kb"
            | "mb"
            | "gb"
            | "tb"
            | "kib"
            | "mib"
            | "gib"
            | "tib"
            | "ms"
            | "us"
            | "ns"
            | "s"
            | "min"
            | "h"
            | "d"
            | "w"
            | "%"
    )
}

fn is_ipv4_like(token: &str) -> bool {
    let base = token
        .split_once('/')
        .and_then(|(ip, mask)| {
            (!mask.is_empty() && mask.bytes().all(|b| b.is_ascii_digit())).then_some(ip)
        })
        .or_else(|| {
            token.split_once(':').and_then(|(ip, port)| {
                (!port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())).then_some(ip)
            })
        })
        .unwrap_or(token);
    let mut parts = base.split('.');
    let Some(a) = parts.next() else {
        return false;
    };
    let Some(b) = parts.next() else {
        return false;
    };
    let Some(c) = parts.next() else {
        return false;
    };
    let Some(d) = parts.next() else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    [a, b, c, d].into_iter().all(|octet| {
        !octet.is_empty() && octet.len() <= 3 && octet.bytes().all(|b| b.is_ascii_digit())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_capture(kind: ConfigKind, source: &str, needle: &str, expected: &str) {
        let tok = tokenizer(kind);
        let rope = Rope::from(source);
        let result = tok(&rope, None, &|| false).expect("tokenized");
        assert_valid_captures(&rope, &result.captures);
        let start = source
            .find(needle)
            .unwrap_or_else(|| panic!("missing {needle:?}"));
        let range = start..start + needle.len();
        assert!(
            result
                .captures
                .iter()
                .any(|(span, name)| span == &range && name.as_ref() == expected),
            "{kind:?}: expected {needle:?} ({range:?}) to be {expected:?}, got {:?}",
            result.captures
        );
    }

    fn assert_valid_captures(rope: &Rope, captures: &[(Range<usize>, SharedString)]) {
        let mut prev_end = 0;
        for (range, _) in captures {
            assert!(range.start < range.end, "empty range {range:?}");
            assert!(range.end <= rope.len(), "oob range {range:?}");
            assert!(
                range.start >= prev_end,
                "overlapping/out-of-order {range:?} < {prev_end}"
            );
            assert!(
                rope.is_char_boundary(range.start),
                "start boundary {range:?}"
            );
            assert!(rope.is_char_boundary(range.end), "end boundary {range:?}");
            prev_end = range.end;
        }
    }

    #[test]
    fn ini_captures_sections_keys_comments_specifiers_and_values() {
        let source = "\
; header comment
[Unit]
Description=\"My Service\"
ExecStart=/usr/bin/app --port 8080 --unit=%i
Restart=always
TimeoutSec=30s # inline comment
Enabled=yes

[branch \"main\"]
\tmerge = true
";
        assert_capture(ConfigKind::Ini, source, "; header comment", "comment");
        assert_capture(ConfigKind::Ini, source, "Unit", "title");
        assert_capture(ConfigKind::Ini, source, "Description", "property");
        assert_capture(ConfigKind::Ini, source, "\"My Service\"", "string");
        assert_capture(ConfigKind::Ini, source, "/usr/bin/app", "string.special");
        assert_capture(ConfigKind::Ini, source, "8080", "number");
        assert_capture(ConfigKind::Ini, source, "%i", "variable.special");
        assert_capture(ConfigKind::Ini, source, "30s", "number");
        assert_capture(ConfigKind::Ini, source, "# inline comment", "comment");
        assert_capture(ConfigKind::Ini, source, "yes", "boolean");
        assert_capture(ConfigKind::Ini, source, "branch", "title");
        assert_capture(ConfigKind::Ini, source, "\"main\"", "string");
        assert_capture(ConfigKind::Ini, source, "true", "boolean");
    }

    #[test]
    fn dotenv_captures_export_keys_interpolation_and_properties() {
        let source = "\
! java properties comment
# env comment
export API_URL=\"https://example.com/${STAGE}/v1\\n\"
RAW_KEY='literal ${NO_INTERP}'
PORT=8080 # trailing
logging.level: DEBUG
ENABLED=false
";
        assert_capture(
            ConfigKind::Dotenv,
            source,
            "! java properties comment",
            "comment",
        );
        assert_capture(ConfigKind::Dotenv, source, "# env comment", "comment");
        assert_capture(ConfigKind::Dotenv, source, "export", "keyword");
        assert_capture(ConfigKind::Dotenv, source, "API_URL", "property");
        assert_capture(ConfigKind::Dotenv, source, "${STAGE}", "variable.special");
        assert_capture(ConfigKind::Dotenv, source, "\\n", "string.escape");
        assert_capture(
            ConfigKind::Dotenv,
            source,
            "'literal ${NO_INTERP}'",
            "string",
        );
        assert_capture(ConfigKind::Dotenv, source, "8080", "number");
        assert_capture(ConfigKind::Dotenv, source, "# trailing", "comment");
        assert_capture(ConfigKind::Dotenv, source, "logging.level", "property");
        assert_capture(ConfigKind::Dotenv, source, "false", "boolean");
    }

    #[test]
    fn conf_captures_directives_blocks_hosts_and_ini_style_conf() {
        let source = "\
# nginx and ssh
server {
    listen 443;
    proxy_pass http://127.0.0.1:8080;
}
Host *.prod
    UserKnownHostsFile ~/.ssh/known_hosts
127.0.0.2 localhost
[Journal]
SystemMaxUse=512M
";
        assert_capture(ConfigKind::Conf, source, "# nginx and ssh", "comment");
        assert_capture(ConfigKind::Conf, source, "server", "keyword");
        assert_capture(ConfigKind::Conf, source, "listen", "keyword");
        assert_capture(ConfigKind::Conf, source, "443", "number");
        assert_capture(
            ConfigKind::Conf,
            source,
            "http://127.0.0.1:8080",
            "string.special",
        );
        assert_capture(ConfigKind::Conf, source, "Host", "keyword");
        assert_capture(
            ConfigKind::Conf,
            source,
            "~/.ssh/known_hosts",
            "string.special",
        );
        assert_capture(ConfigKind::Conf, source, "127.0.0.2", "number");
        assert_capture(ConfigKind::Conf, source, "Journal", "title");
        assert_capture(ConfigKind::Conf, source, "SystemMaxUse", "property");
        assert_capture(ConfigKind::Conf, source, "512M", "number");
    }

    #[test]
    fn ignore_and_diff_captures_cover_patterns_hunks_and_unicode_boundaries() {
        let ignore_src = "# 忽略中文 🚀\n!keep/**/file_[0-9]?.txt\n\\#literal\n";
        assert_capture(ConfigKind::Ignore, ignore_src, "# 忽略中文 🚀", "comment");
        assert_capture(ConfigKind::Ignore, ignore_src, "!", "operator");
        assert_capture(ConfigKind::Ignore, ignore_src, "**", "attribute");
        assert_capture(ConfigKind::Ignore, ignore_src, "[0-9]", "attribute");
        assert_capture(ConfigKind::Ignore, ignore_src, "?", "attribute");
        assert_capture(ConfigKind::Ignore, ignore_src, "\\#", "string.escape");

        let diff_src = "\
diff --git a/foo b/foo
index 1234567..89abcdef 100644
--- a/foo
+++ b/foo
@@ -1,3 +1,3 @@ fn context()
 context line
-old value 🚀
+new value 中文
\\ No newline at end of file
";
        assert_capture(
            ConfigKind::Diff,
            diff_src,
            "diff --git a/foo b/foo",
            "title",
        );
        assert_capture(
            ConfigKind::Diff,
            diff_src,
            "index 1234567..89abcdef 100644",
            "comment",
        );
        assert_capture(ConfigKind::Diff, diff_src, "--- a/foo", "title");
        assert_capture(ConfigKind::Diff, diff_src, "+++ b/foo", "title");
        assert_capture(ConfigKind::Diff, diff_src, "@@ -1,3 +1,3 @@", "attribute");
        assert_capture(ConfigKind::Diff, diff_src, " fn context()", "comment");
        assert_capture(
            ConfigKind::Diff,
            diff_src,
            "-old value 🚀",
            "constant.diff.minus",
        );
        assert_capture(
            ConfigKind::Diff,
            diff_src,
            "+new value 中文",
            "string.diff.plus",
        );
        assert_capture(
            ConfigKind::Diff,
            diff_src,
            "\\ No newline at end of file",
            "comment",
        );
    }

    #[test]
    fn incremental_tokenizer_reuses_unchanged_suffix_blocks_and_honors_cancel() {
        let tok = tokenizer(ConfigKind::Conf);
        let mut lines = String::new();
        for idx in 0..300 {
            lines.push_str(&format!("key_{idx} = {idx}\r\n"));
        }
        let rope = Rope::from(lines.as_str());
        assert!(tok(&rope, None, &|| true).is_none());

        let initial = tok(&rope, None, &|| false).expect("initial");
        assert_valid_captures(&rope, &initial.captures);

        let changed = Rope::from(lines.replacen("key_0 = 0", "key_0 = 999", 1).as_str());
        let edited = tok(&changed, Some(&initial.state), &|| false).expect("edited");
        assert_valid_captures(&changed, &edited.captures);

        let initial_last = initial
            .state
            .downcast_ref::<Snapshot>()
            .unwrap()
            .blocks
            .last()
            .unwrap()
            .captures
            .clone();
        let edited_last = edited
            .state
            .downcast_ref::<Snapshot>()
            .unwrap()
            .blocks
            .last()
            .unwrap()
            .captures
            .clone();
        assert!(Arc::ptr_eq(&initial_last, &edited_last));
    }
}

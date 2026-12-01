use std::{ops::Range, path::Path};

use gpui::{Context, HighlightStyle, SharedString, Window};
use gpui_base::input::{
    EditorState, FoldRange, HighlightStyleResolver, InputEdit, InputHighlighter, Rope,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LexicalKind {
    Json,
    Log,
}

impl LexicalKind {
    pub(crate) fn for_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "json" | "jsonc" | "jsonl" | "ndjson" => Some(Self::Json),
            "log" | "txt" | "out" | "err" | "trace" => Some(Self::Log),
            _ => None,
        }
    }

    pub(crate) fn language_id(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Log => "log",
        }
    }
}

pub(crate) fn tokenize_line_slice(
    kind: LexicalKind,
    slice: &str,
    starts_mid_line: bool,
) -> Vec<(Range<usize>, &'static str)> {
    match kind {
        LexicalKind::Json => tokenize_json_slice(slice, starts_mid_line),
        LexicalKind::Log => tokenize_log_slice(slice),
    }
}

fn tokenize_json_slice(slice: &str, starts_mid_line: bool) -> Vec<(Range<usize>, &'static str)> {
    let bytes = slice.as_bytes();
    let len = bytes.len();
    let mut tokens = Vec::new();
    let mut i = 0usize;

    if starts_mid_line && len > 0 {
        if let Some(handled_end) = try_consume_mid_string_prefix(bytes, &mut tokens) {
            i = handled_end;
        }
    }

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match b {
            b'"' => {
                let start = i;
                i += 1;
                while i < len {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(len);
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
                let mut lookahead = i;
                while lookahead < len && bytes[lookahead].is_ascii_whitespace() {
                    lookahead += 1;
                }
                let capture = if lookahead < len && bytes[lookahead] == b':' {
                    "property"
                } else {
                    "string"
                };
                tokens.push((start..i, capture));
            }
            b'{' | b'}' | b'[' | b']' => {
                tokens.push((i..i + 1, "punctuation.bracket"));
                i += 1;
            }
            b':' | b',' => {
                tokens.push((i..i + 1, "punctuation.delimiter"));
                i += 1;
            }
            b'/' if i + 1 < len && bytes[i + 1] == b'/' => {
                tokens.push((i..len, "comment"));
                break;
            }
            b'/' if i + 1 < len && bytes[i + 1] == b'*' => {
                let start = i;
                i += 2;
                while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = if i + 1 < len { i + 2 } else { len };
                tokens.push((start..i, "comment"));
            }
            b'-' | b'0'..=b'9' => {
                let start = i;
                if bytes[i] == b'-' {
                    i += 1;
                }
                let mut has_digit = false;
                while i < len {
                    let ch = bytes[i];
                    if ch.is_ascii_digit() {
                        has_digit = true;
                        i += 1;
                    } else if matches!(ch, b'.' | b'e' | b'E' | b'+' | b'-') {
                        i += 1;
                    } else {
                        break;
                    }
                }
                if has_digit {
                    tokens.push((start..i, "number"));
                } else {
                    i = start + 1;
                }
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let start = i;
                while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let word = &bytes[start..i];
                if matches!(word, b"true" | b"false" | b"null") {
                    tokens.push((start..i, "constant.builtin"));
                }
            }
            _ => {
                let ch_len = slice[i..].chars().next().map_or(1, char::len_utf8);
                i += ch_len;
            }
        }
    }

    tokens
}

fn try_consume_mid_string_prefix(
    bytes: &[u8],
    tokens: &mut Vec<(Range<usize>, &'static str)>,
) -> Option<usize> {
    let mut i = 0usize;
    let limit = bytes.len().min(512);
    while i < limit {
        match bytes[i] {
            b'\\' => i = (i + 2).min(limit),
            b'"' => {
                let end = i + 1;
                let mut after = end;
                while after < bytes.len() && bytes[after].is_ascii_whitespace() {
                    after += 1;
                }
                if after < bytes.len() && matches!(bytes[after], b':' | b',' | b'}' | b']') {
                    let capture = if bytes[after] == b':' {
                        "property"
                    } else {
                        "string"
                    };
                    tokens.push((0..end, capture));
                    return Some(end);
                }
                return None;
            }
            b'{' | b'}' | b'[' | b']' | b':' | b',' => return None,
            _ => i += 1,
        }
    }
    None
}

fn tokenize_log_slice(slice: &str) -> Vec<(Range<usize>, &'static str)> {
    let bytes = slice.as_bytes();
    let len = bytes.len();
    let mut tokens = Vec::new();
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => {
                let quote = b;
                let start = i;
                i += 1;
                while i < len {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(len);
                    } else if bytes[i] == quote {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
                tokens.push((start..i, "string"));
            }
            b'[' | b']' | b'{' | b'}' => {
                tokens.push((i..i + 1, "punctuation.bracket"));
                i += 1;
            }
            b'0'..=b'9' => {
                let start = i;
                if let Some(ts_end) = match_timestamp(bytes, i) {
                    tokens.push((start..ts_end, "constant"));
                    i = ts_end;
                    continue;
                }
                if i + 2 <= len && bytes[i] == b'0' && matches!(bytes[i + 1], b'x' | b'X') {
                    i += 2;
                    while i < len && bytes[i].is_ascii_hexdigit() {
                        i += 1;
                    }
                    tokens.push((start..i, "number"));
                    continue;
                }
                while i < len
                    && (bytes[i].is_ascii_digit()
                        || (bytes[i] == b'.' && i + 1 < len && bytes[i + 1].is_ascii_digit()))
                {
                    i += 1;
                }
                tokens.push((start..i, "number"));
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let start = i;
                while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let word = &slice[start..i];
                let capture = match_log_keyword(word);
                if let Some(capture) = capture {
                    tokens.push((start..i, capture));
                }
            }
            _ => {
                let ch_len = slice[i..].chars().next().map_or(1, char::len_utf8);
                i += ch_len;
            }
        }
    }

    tokens
}

fn match_timestamp(bytes: &[u8], start: usize) -> Option<usize> {
    let rem = &bytes[start..];
    // YYYY-MM-DD[T ]HH:MM:SS...
    if rem.len() >= 19
        && rem[0..4].iter().all(u8::is_ascii_digit)
        && rem[4] == b'-'
        && rem[5..7].iter().all(u8::is_ascii_digit)
        && rem[7] == b'-'
        && rem[8..10].iter().all(u8::is_ascii_digit)
        && matches!(rem[10], b'T' | b' ')
        && rem[11..13].iter().all(u8::is_ascii_digit)
        && rem[13] == b':'
        && rem[14..16].iter().all(u8::is_ascii_digit)
        && rem[16] == b':'
        && rem[17..19].iter().all(u8::is_ascii_digit)
    {
        let mut end = start + 19;
        while end < bytes.len()
            && (bytes[end].is_ascii_digit()
                || matches!(bytes[end], b'.' | b',' | b'Z' | b'+' | b'-' | b':'))
        {
            end += 1;
        }
        return Some(end);
    }
    // HH:MM:SS(.mmm)?
    if rem.len() >= 8
        && rem[0..2].iter().all(u8::is_ascii_digit)
        && rem[2] == b':'
        && rem[3..5].iter().all(u8::is_ascii_digit)
        && rem[5] == b':'
        && rem[6..8].iter().all(u8::is_ascii_digit)
    {
        let mut end = start + 8;
        if end < bytes.len() && matches!(bytes[end], b'.' | b',') {
            end += 1;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
        }
        return Some(end);
    }
    None
}

fn match_log_keyword(word: &str) -> Option<&'static str> {
    if word.eq_ignore_ascii_case("error")
        || word.eq_ignore_ascii_case("fatal")
        || word.eq_ignore_ascii_case("panic")
        || word.eq_ignore_ascii_case("critical")
        || word.eq_ignore_ascii_case("fail")
        || word.eq_ignore_ascii_case("failed")
    {
        Some("keyword")
    } else if word.eq_ignore_ascii_case("warn") || word.eq_ignore_ascii_case("warning") {
        Some("type")
    } else if word.eq_ignore_ascii_case("info") || word.eq_ignore_ascii_case("notice") {
        Some("property")
    } else if word.eq_ignore_ascii_case("debug") || word.eq_ignore_ascii_case("trace") {
        Some("comment")
    } else if matches!(
        word,
        "true" | "false" | "null" | "None" | "Some" | "Ok" | "Err"
    ) {
        Some("constant.builtin")
    } else {
        None
    }
}

pub(crate) struct ViewportLexicalHighlighter {
    kind: LexicalKind,
    rope: Rope,
}

impl ViewportLexicalHighlighter {
    pub(crate) fn new(kind: LexicalKind) -> Self {
        Self {
            kind,
            rope: Rope::new(),
        }
    }
}

impl InputHighlighter for ViewportLexicalHighlighter {
    fn language(&self) -> SharedString {
        self.kind.language_id().into()
    }

    fn update(
        &mut self,
        _edit: Option<InputEdit>,
        text: &Rope,
        _folding: bool,
        _window: &mut Window,
        _cx: &mut Context<EditorState>,
    ) {
        self.rope = text.clone();
    }

    fn styles(
        &self,
        range: &Range<usize>,
        resolver: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        let len = self.rope.len();
        let lo = range.start.min(len);
        let hi = range.end.min(len);
        if lo >= hi {
            return Vec::new();
        }
        let lo = self.rope.floor_char_boundary(lo);
        let hi = self.rope.ceil_char_boundary(hi);
        if lo >= hi {
            return Vec::new();
        }

        let starts_mid_line = lo > 0 && self.rope.byte(lo - 1) != b'\n';
        let text = self.rope.slice(lo..hi).to_string();
        let mut out = Vec::new();
        let mut line_start = 0usize;
        let bytes = text.as_bytes();

        while line_start < text.len() {
            let line_end = bytes[line_start..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(text.len(), |rel| line_start + rel + 1);
            let sub = &text[line_start..line_end];
            let mid = line_start == 0 && starts_mid_line;
            let tokens = tokenize_line_slice(self.kind, sub, mid);
            let mut cursor = line_start;
            for (tok_range, capture) in tokens {
                let abs_start = line_start + tok_range.start;
                let abs_end = line_start + tok_range.end;
                if cursor < abs_start {
                    out.push((lo + cursor..lo + abs_start, HighlightStyle::default()));
                }
                let style = resolver.style(capture).unwrap_or_default();
                if abs_start < abs_end {
                    out.push((lo + abs_start..lo + abs_end, style));
                }
                cursor = abs_end;
            }
            if cursor < line_end {
                out.push((lo + cursor..lo + line_end, HighlightStyle::default()));
            }
            line_start = line_end;
        }

        out
    }

    fn fold_ranges(&self, _text: &Rope) -> Vec<FoldRange> {
        Vec::new()
    }

    fn supports_long_lines(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestResolver;

    impl HighlightStyleResolver for TestResolver {
        fn style(&self, name: &str) -> Option<HighlightStyle> {
            let color = match name {
                "property" => gpui::rgb(0x112233),
                "string" => gpui::rgb(0x223344),
                "number" => gpui::rgb(0x334455),
                "constant.builtin" => gpui::rgb(0x445566),
                "keyword" => gpui::rgb(0x556677),
                _ => return None,
            };
            Some(HighlightStyle {
                color: Some(color.into()),
                ..Default::default()
            })
        }
    }

    #[test]
    fn json_slice_distinguishes_keys_strings_numbers_and_mid_line() {
        let sample = r#"{"name":"paint","ts":1234,"ok":true}"#;
        let tokens = tokenize_json_slice(sample, false);
        assert!(tokens.contains(&(1..7, "property")));
        assert!(tokens.contains(&(8..15, "string")));
        assert!(tokens.contains(&(21..25, "number")));
        assert!(tokens.contains(&(31..35, "constant.builtin")));

        let mid = r#"int","ts":42}"#;
        let mid_tokens = tokenize_json_slice(mid, true);
        assert_eq!(mid_tokens.first(), Some(&(0..4, "string")));
    }

    #[test]
    fn log_slice_highlights_timestamps_levels_and_numbers() {
        let line = "2026-12-01T08:00:00.123Z ERROR [worker] failed 0x2a after 15 ms";
        let tokens = tokenize_log_slice(line);
        assert!(
            tokens
                .iter()
                .any(|(r, k)| *k == "constant" && &line[r.clone()] == "2026-12-01T08:00:00.123Z")
        );
        assert!(
            tokens
                .iter()
                .any(|(r, k)| *k == "keyword" && &line[r.clone()] == "ERROR")
        );
        assert!(
            tokens
                .iter()
                .any(|(r, k)| *k == "number" && &line[r.clone()] == "0x2a")
        );
    }

    #[test]
    fn highlighter_styles_cover_exact_requested_range() {
        let mut hl = ViewportLexicalHighlighter::new(LexicalKind::Json);
        hl.rope = Rope::from_str("{\"alpha\":123,\n\"beta\":\"ok\"}");
        assert!(hl.supports_long_lines());
        let range = 3..hl.rope.len() - 2;
        let runs = hl.styles(&range, &TestResolver);
        let mut cursor = range.start;
        for (r, _) in &runs {
            assert_eq!(r.start, cursor);
            cursor = r.end;
        }
        assert_eq!(cursor, range.end);
    }
}

use std::ops::Range;

use gpui::SharedString;
use ropey::Rope;
use tree_sitter::{InputEdit, Node, Tree};

use super::LanguageRegistry;
use super::highlighter::{
    HighlightItem, INJECTION_PARSE_TIMEOUT, InjectionLayer, SyntaxHighlighter,
};

const MAX_DOC_BLOCKS: usize = 2048;
const MAX_DOC_BYTES: usize = 512 * 1024;
const MAX_FENCED_CODE_BLOCKS: usize = 256;
const MAX_FENCED_CODE_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug)]
pub(crate) struct DocCommentBlock {
    pub(crate) byte_range: Range<usize>,
    pub(crate) captures: Vec<HighlightItem>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DocDialect {
    doxygen: bool,
    jsdoc: bool,
    markdown: bool,
    latex_math: bool,
    lean_verso: bool,
    default_fence_lang: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineDocKind {
    TripleSlash,
    SlashBang,
}

#[derive(Clone, Debug)]
struct DocLine {
    content_start: usize,
    content: String,
}

#[derive(Clone, Debug)]
struct RawDocBlock {
    byte_range: Range<usize>,
    lines: Vec<DocLine>,
    excluded: Vec<Range<usize>>,
}

struct FenceParseBudget {
    blocks_used: usize,
    bytes_used: usize,
}

impl FenceParseBudget {
    fn new() -> Self {
        Self {
            blocks_used: 0,
            bytes_used: 0,
        }
    }

    fn try_consume(&mut self, bytes: usize) -> bool {
        if self.blocks_used >= MAX_FENCED_CODE_BLOCKS
            || self.bytes_used.saturating_add(bytes) > MAX_FENCED_CODE_BYTES
        {
            return false;
        }
        self.blocks_used += 1;
        self.bytes_used += bytes;
        true
    }
}

pub(crate) fn supports_doc_comments(language: &str) -> bool {
    dialect_for(language).is_some()
}

fn dialect_for(language: &str) -> Option<DocDialect> {
    if language.eq_ignore_ascii_case("c") {
        return Some(DocDialect {
            doxygen: true,
            jsdoc: false,
            markdown: true,
            latex_math: true,
            lean_verso: false,
            default_fence_lang: Some("c"),
        });
    }
    if language.eq_ignore_ascii_case("cpp")
        || language.eq_ignore_ascii_case("c++")
        || language.eq_ignore_ascii_case("objc")
        || language.eq_ignore_ascii_case("objective-c")
    {
        return Some(DocDialect {
            doxygen: true,
            jsdoc: false,
            markdown: true,
            latex_math: true,
            lean_verso: false,
            default_fence_lang: Some("cpp"),
        });
    }
    if language.eq_ignore_ascii_case("lean4") || language.eq_ignore_ascii_case("lean") {
        return Some(DocDialect {
            doxygen: false,
            jsdoc: false,
            markdown: true,
            latex_math: true,
            lean_verso: true,
            default_fence_lang: Some("lean4"),
        });
    }
    if language.eq_ignore_ascii_case("rust") || language.eq_ignore_ascii_case("rs") {
        return Some(DocDialect {
            doxygen: false,
            jsdoc: false,
            markdown: true,
            latex_math: false,
            lean_verso: false,
            default_fence_lang: Some("rust"),
        });
    }
    if language.eq_ignore_ascii_case("javascript")
        || language.eq_ignore_ascii_case("js")
        || language.eq_ignore_ascii_case("jsx")
    {
        return Some(DocDialect {
            doxygen: false,
            jsdoc: true,
            markdown: true,
            latex_math: false,
            lean_verso: false,
            default_fence_lang: Some("javascript"),
        });
    }
    if language.eq_ignore_ascii_case("typescript") || language.eq_ignore_ascii_case("ts") {
        return Some(DocDialect {
            doxygen: false,
            jsdoc: true,
            markdown: true,
            latex_math: false,
            lean_verso: false,
            default_fence_lang: Some("typescript"),
        });
    }
    if language.eq_ignore_ascii_case("tsx") {
        return Some(DocDialect {
            doxygen: false,
            jsdoc: true,
            markdown: true,
            latex_math: false,
            lean_verso: false,
            default_fence_lang: Some("tsx"),
        });
    }
    None
}

pub(crate) fn compute_tree_doc_comments(
    text: &Rope,
    language: &str,
    tree: &Tree,
    injection_layers: &[InjectionLayer],
    code_languages: Option<&crate::text::CodeLanguages>,
    cancelled: &dyn Fn() -> bool,
) -> Option<Vec<DocCommentBlock>> {
    let mut blocks = Vec::new();
    let mut total_bytes = 0usize;
    let mut budget = FenceParseBudget::new();

    if let Some(dialect) = dialect_for(language) {
        collect_tree_blocks_for_dialect(
            text,
            language,
            dialect,
            tree,
            code_languages,
            &mut total_bytes,
            &mut budget,
            &mut blocks,
            cancelled,
        )?;
    }

    for layer in injection_layers {
        if cancelled() {
            return None;
        }
        if let Some(dialect) = dialect_for(&layer.language_name) {
            collect_tree_blocks_for_dialect(
                text,
                &layer.language_name,
                dialect,
                &layer.tree,
                code_languages,
                &mut total_bytes,
                &mut budget,
                &mut blocks,
                cancelled,
            )?;
        }
    }

    normalize_blocks(blocks)
}

pub(crate) fn compute_external_doc_comments(
    text: &Rope,
    language: &str,
    external_captures: &[HighlightItem],
    code_languages: Option<&crate::text::CodeLanguages>,
    cancelled: &dyn Fn() -> bool,
) -> Option<Vec<DocCommentBlock>> {
    let Some(dialect) = dialect_for(language) else {
        return Some(Vec::new());
    };
    if !dialect.lean_verso {
        return Some(Vec::new());
    }

    let mut raw_blocks = Vec::new();
    let mut total_bytes = 0usize;
    let mut covered_until = 0usize;

    for (idx, capture) in external_captures.iter().enumerate() {
        if idx & 31 == 0 && cancelled() {
            return None;
        }
        if raw_blocks.len() >= MAX_DOC_BLOCKS || total_bytes >= MAX_DOC_BYTES {
            break;
        }
        if capture.range.start < covered_until || capture.name.as_ref() != "comment.doc" {
            continue;
        }
        if !valid_range(text, &capture.range) {
            continue;
        }
        let prefix = text.slice(capture.range.clone()).to_string();
        if !prefix.starts_with("/--") && !prefix.starts_with("/-!") {
            continue;
        }
        let raw_block = extract_lean_doc_block(text, capture.range.start);
        covered_until = raw_block.byte_range.end;
        total_bytes = total_bytes.saturating_add(raw_block.byte_range.len());
        if total_bytes > MAX_DOC_BYTES {
            break;
        }
        raw_blocks.push(raw_block);
    }

    let mut budget = FenceParseBudget::new();
    let mut blocks = Vec::with_capacity(raw_blocks.len());
    for (idx, raw) in raw_blocks.into_iter().enumerate() {
        if idx & 15 == 0 && cancelled() {
            return None;
        }
        if let Some(block) =
            highlight_raw_block(text, raw, dialect, code_languages, &mut budget, cancelled)?
        {
            blocks.push(block);
        }
    }
    normalize_blocks(blocks)
}

pub(crate) fn edit_doc_comments(blocks: &mut Vec<DocCommentBlock>, edit: Option<&InputEdit>) {
    let Some(edit) = edit else {
        blocks.clear();
        return;
    };
    let shift = edit.new_end_byte as isize - edit.old_end_byte as isize;
    blocks.retain_mut(|block| {
        if block.byte_range.end <= edit.start_byte {
            return true;
        }
        if block.byte_range.start < edit.old_end_byte
            || (edit.start_byte == edit.old_end_byte && block.byte_range.start <= edit.start_byte)
        {
            return false;
        }
        block.byte_range.start = block.byte_range.start.saturating_add_signed(shift);
        block.byte_range.end = block.byte_range.end.saturating_add_signed(shift);
        for capture in &mut block.captures {
            capture.range.start = capture.range.start.saturating_add_signed(shift);
            capture.range.end = capture.range.end.saturating_add_signed(shift);
        }
        true
    });
}

pub(crate) fn extend_visible(
    blocks: &[DocCommentBlock],
    range: &Range<usize>,
    out: &mut Vec<HighlightItem>,
) {
    if blocks.is_empty() || range.is_empty() {
        return;
    }
    let start = blocks.partition_point(|block| block.byte_range.end <= range.start);
    for block in &blocks[start..] {
        if block.byte_range.start >= range.end {
            break;
        }
        for capture in &block.captures {
            if capture.range.end > range.start && capture.range.start < range.end {
                out.push(capture.clone());
            }
        }
    }
}

fn normalize_blocks(mut blocks: Vec<DocCommentBlock>) -> Option<Vec<DocCommentBlock>> {
    blocks.retain(|block| !block.captures.is_empty());
    blocks.sort_by_key(|block| (block.byte_range.start, block.byte_range.end));
    let mut deduped: Vec<DocCommentBlock> = Vec::with_capacity(blocks.len());
    for block in blocks {
        if let Some(prev) = deduped.last()
            && block.byte_range.start < prev.byte_range.end
        {
            continue;
        }
        deduped.push(block);
    }
    Some(deduped)
}

#[allow(clippy::too_many_arguments)]
fn collect_tree_blocks_for_dialect(
    text: &Rope,
    language: &str,
    dialect: DocDialect,
    tree: &Tree,
    code_languages: Option<&crate::text::CodeLanguages>,
    total_bytes: &mut usize,
    budget: &mut FenceParseBudget,
    out: &mut Vec<DocCommentBlock>,
    cancelled: &dyn Fn() -> bool,
) -> Option<()> {
    let raw_blocks =
        collect_tree_raw_blocks(text, language, dialect, tree, total_bytes, cancelled)?;
    for (idx, raw) in raw_blocks.into_iter().enumerate() {
        if idx & 15 == 0 && cancelled() {
            return None;
        }
        if out.len() >= MAX_DOC_BLOCKS {
            break;
        }
        if let Some(block) =
            highlight_raw_block(text, raw, dialect, code_languages, budget, cancelled)?
        {
            out.push(block);
        }
    }
    Some(())
}

fn is_comment_node(language: &str, kind: &str) -> bool {
    if language.eq_ignore_ascii_case("rust") || language.eq_ignore_ascii_case("rs") {
        matches!(kind, "line_comment" | "block_comment")
    } else {
        kind == "comment"
    }
}

fn collect_tree_raw_blocks(
    text: &Rope,
    language: &str,
    dialect: DocDialect,
    tree: &Tree,
    total_bytes: &mut usize,
    cancelled: &dyn Fn() -> bool,
) -> Option<Vec<RawDocBlock>> {
    let mut nodes: Vec<Node<'_>> = Vec::new();
    let mut stack = vec![tree.root_node()];
    let mut steps = 0usize;

    while let Some(node) = stack.pop() {
        steps += 1;
        if steps & 63 == 0 && cancelled() {
            return None;
        }
        let kind = node.kind();
        if is_comment_node(language, kind) {
            nodes.push(node);
            continue;
        }
        let mut cursor = node.walk();
        let start = stack.len();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
        if stack.len() > start + 1 {
            stack[start..].reverse();
        }
    }

    let mut raw_blocks = Vec::new();
    let mut pending_line_group: Option<(LineDocKind, usize, RawDocBlock)> = None;

    let flush_pending = |pending: &mut Option<(LineDocKind, usize, RawDocBlock)>,
                         raw_blocks: &mut Vec<RawDocBlock>| {
        if let Some((_, _, block)) = pending.take() {
            raw_blocks.push(block);
        }
    };

    for (idx, node) in nodes.into_iter().enumerate() {
        if idx & 31 == 0 && cancelled() {
            return None;
        }
        if raw_blocks.len() >= MAX_DOC_BLOCKS || *total_bytes >= MAX_DOC_BYTES {
            break;
        }
        let range = node.byte_range();
        if !valid_range(text, &range) {
            continue;
        }
        let raw_str = text.slice(range.clone()).to_string();
        let trimmed = raw_str.trim_end_matches(['\r', '\n']);

        if let Some((line_kind, is_trailing_marker, line)) =
            parse_line_doc_comment(text, range.start, trimmed, dialect)
        {
            let full_line = has_only_horizontal_ws_before(text, range.start);
            let row = node.start_position().row;
            let trimmed_end = range.start + trimmed.len();
            *total_bytes = total_bytes.saturating_add(trimmed.len());
            if *total_bytes > MAX_DOC_BYTES {
                break;
            }

            if !is_trailing_marker
                && full_line
                && let Some((prev_kind, prev_row, ref mut block)) = pending_line_group
                && prev_kind == line_kind
                && row == prev_row + 1
            {
                block.byte_range.end = trimmed_end;
                block.lines.push(line);
                pending_line_group.as_mut().unwrap().1 = row;
                continue;
            }

            flush_pending(&mut pending_line_group, &mut raw_blocks);
            let new_block = RawDocBlock {
                byte_range: range.start..trimmed_end,
                lines: vec![line],
                excluded: Vec::new(),
            };
            if !is_trailing_marker && full_line {
                pending_line_group = Some((line_kind, row, new_block));
            } else {
                raw_blocks.push(new_block);
            }
            continue;
        }

        flush_pending(&mut pending_line_group, &mut raw_blocks);

        if let Some(block) = parse_block_doc_comment(range.start, trimmed, dialect) {
            *total_bytes = total_bytes.saturating_add(trimmed.len());
            if *total_bytes > MAX_DOC_BYTES {
                break;
            }
            raw_blocks.push(block);
        }
    }

    flush_pending(&mut pending_line_group, &mut raw_blocks);
    Some(raw_blocks)
}

fn has_only_horizontal_ws_before(text: &Rope, byte_offset: usize) -> bool {
    let row = text.byte_to_line_idx(byte_offset, gpui_base::input::LineType::LF_CR);
    let line_start = text.line_to_byte_idx(row, gpui_base::input::LineType::LF_CR);
    if line_start > byte_offset {
        return false;
    }
    text.slice(line_start..byte_offset)
        .bytes()
        .all(|b| matches!(b, b' ' | b'\t'))
}

fn parse_line_doc_comment(
    _text: &Rope,
    raw_start: usize,
    raw: &str,
    dialect: DocDialect,
) -> Option<(LineDocKind, bool, DocLine)> {
    if dialect.jsdoc && !dialect.doxygen {
        return None;
    }
    let bytes = raw.as_bytes();
    if bytes.len() < 3 {
        return None;
    }
    let (kind, mut strip_len, trailing_marker) = if bytes.starts_with(b"///") {
        // Reject `////` banner comments.
        if bytes.get(3) == Some(&b'/') {
            return None;
        }
        let trailing = bytes.get(3) == Some(&b'<');
        (
            LineDocKind::TripleSlash,
            if trailing { 4 } else { 3 },
            trailing,
        )
    } else if bytes.starts_with(b"//!") {
        let trailing = bytes.get(3) == Some(&b'<') && dialect.doxygen;
        (
            LineDocKind::SlashBang,
            if trailing { 4 } else { 3 },
            trailing,
        )
    } else {
        return None;
    };

    if bytes.get(strip_len) == Some(&b' ') {
        strip_len += 1;
    }
    let content = raw[strip_len..].to_string();
    Some((
        kind,
        trailing_marker,
        DocLine {
            content_start: raw_start + strip_len,
            content,
        },
    ))
}

fn parse_block_doc_comment(
    raw_start: usize,
    raw: &str,
    dialect: DocDialect,
) -> Option<RawDocBlock> {
    let bytes = raw.as_bytes();
    if bytes.len() < 5 || !bytes.ends_with(b"*/") {
        return None;
    }
    let open_len = if bytes.starts_with(b"/**") {
        // Reject `/**/` (len 4) and `/***...` decorative banners.
        if bytes.get(3) == Some(&b'*') {
            return None;
        }
        if dialect.doxygen && bytes.get(3) == Some(&b'<') {
            4
        } else {
            3
        }
    } else if (dialect.doxygen || !dialect.jsdoc) && bytes.starts_with(b"/*!") {
        if dialect.doxygen && bytes.get(3) == Some(&b'<') {
            4
        } else {
            3
        }
    } else {
        return None;
    };

    let raw_lines: Vec<&str> = raw.split('\n').collect();
    let total_lines = raw_lines.len();
    let mut lines = Vec::with_capacity(total_lines);
    let mut offset = raw_start;

    for (idx, raw_line) in raw_lines.into_iter().enumerate() {
        let line_no_cr = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let is_first = idx == 0;
        let is_last = idx + 1 == total_lines;
        let mut start = 0usize;
        let mut end = line_no_cr.len();

        if is_last {
            end = end.saturating_sub(2);
        }
        if is_first {
            start = start.saturating_add(open_len).min(end);
            if line_no_cr.as_bytes().get(start) == Some(&b' ') && start < end {
                start += 1;
            }
        } else {
            let line_bytes = line_no_cr.as_bytes();
            let mut ws_end = start;
            while ws_end < end && matches!(line_bytes[ws_end], b' ' | b'\t') {
                ws_end += 1;
            }
            if ws_end < end && line_bytes[ws_end] == b'*' {
                let after_star = ws_end + 1;
                if after_star == end || !matches!(line_bytes[after_star], b'*' | b'/') {
                    start = after_star;
                    if start < end && line_bytes[start] == b' ' {
                        start += 1;
                    }
                }
            } else if is_last && ws_end == end {
                start = end;
            }
        }

        if is_last && line_no_cr[start..end].trim().is_empty() {
            start = end;
        }
        lines.push(DocLine {
            content_start: offset + start,
            content: line_no_cr[start..end].to_string(),
        });
        offset += raw_line.len() + 1;
    }

    Some(RawDocBlock {
        byte_range: raw_start..raw_start + raw.len(),
        lines,
        excluded: Vec::new(),
    })
}

fn extract_lean_doc_block(text: &Rope, block_start: usize) -> RawDocBlock {
    let mut depth = 1usize;
    let mut nested_start: Option<usize> = None;
    let mut excluded = Vec::new();
    let mut block_end = text.len();

    let mut scan_limit = block_start.saturating_add(MAX_DOC_BYTES).min(text.len());
    while scan_limit > block_start && !text.is_char_boundary(scan_limit) {
        scan_limit -= 1;
    }
    let slice_str = text.slice(block_start..scan_limit).to_string();
    let bytes = slice_str.as_bytes();
    let mut i = 3usize.min(bytes.len());
    while i + 1 < bytes.len() {
        if bytes[i] == b'/' && bytes[i + 1] == b'-' {
            if depth == 1 {
                nested_start = Some(block_start + i);
            }
            depth += 1;
            i += 2;
            continue;
        }
        if bytes[i] == b'-' && bytes[i + 1] == b'/' {
            depth -= 1;
            i += 2;
            if depth == 1
                && let Some(start) = nested_start.take()
            {
                excluded.push(start..block_start + i);
            }
            if depth == 0 {
                block_end = block_start + i;
                break;
            }
            continue;
        }
        let step = slice_str[i..]
            .chars()
            .next()
            .map(char::len_utf8)
            .unwrap_or(1);
        i += step;
    }
    if depth > 1
        && let Some(start) = nested_start.take()
    {
        excluded.push(start..scan_limit);
    }
    if depth > 0 {
        block_end = scan_limit;
    }

    let raw = text.slice(block_start..block_end).to_string();
    let has_close = depth == 0 && raw.ends_with("-/") && raw.len() >= 5;
    let raw_lines: Vec<&str> = raw.split('\n').collect();
    let total_lines = raw_lines.len();
    let mut lines = Vec::with_capacity(total_lines);
    let mut offset = block_start;

    for (idx, raw_line) in raw_lines.into_iter().enumerate() {
        let line_no_cr = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let is_first = idx == 0;
        let is_last = idx + 1 == total_lines;
        let mut start = 0usize;
        let mut end = line_no_cr.len();

        if is_last && has_close {
            end = end.saturating_sub(2);
        }
        if is_first {
            start = start.saturating_add(3).min(end);
            if line_no_cr.as_bytes().get(start) == Some(&b' ') && start < end {
                start += 1;
            }
        }
        if is_last && line_no_cr[start..end].trim().is_empty() {
            start = end;
        }
        lines.push(DocLine {
            content_start: offset + start,
            content: line_no_cr[start..end].to_string(),
        });
        offset += raw_line.len() + 1;
    }

    RawDocBlock {
        byte_range: block_start..block_end,
        lines,
        excluded,
    }
}

fn highlight_raw_block(
    text: &Rope,
    raw: RawDocBlock,
    dialect: DocDialect,
    code_languages: Option<&crate::text::CodeLanguages>,
    budget: &mut FenceParseBudget,
    cancelled: &dyn Fn() -> bool,
) -> Option<Option<DocCommentBlock>> {
    let mut captures = Vec::new();
    let excluded = &raw.excluded;
    let lines = &raw.lines;
    let mut idx = 0usize;

    while idx < lines.len() {
        if cancelled() {
            return None;
        }
        let line = &lines[idx];

        if let Some(fence) = parse_markdown_fence(&line.content) {
            push_line_capture(
                &mut captures,
                line,
                fence.marker_range.clone(),
                "punctuation.delimiter.code",
                excluded,
            );
            if let Some(info) = &fence.info_range {
                push_line_capture(&mut captures, line, info.clone(), "attribute", excluded);
            }
            let body_start = idx + 1;
            let mut body_end = lines.len();
            let mut close_idx = None;
            for (j, candidate) in lines.iter().enumerate().skip(body_start) {
                if let Some(close_range) =
                    parse_markdown_closing_fence(&candidate.content, fence.ch, fence.len)
                {
                    body_end = j;
                    close_idx = Some((j, close_range));
                    break;
                }
            }
            highlight_fenced_body(
                &lines[body_start..body_end],
                fence.lang_hint(line),
                dialect,
                code_languages,
                budget,
                excluded,
                &mut captures,
                cancelled,
            )?;
            if let Some((cj, close_range)) = close_idx {
                push_line_capture(
                    &mut captures,
                    &lines[cj],
                    close_range,
                    "punctuation.delimiter.code",
                    excluded,
                );
                idx = cj + 1;
            } else {
                idx = lines.len();
            }
            continue;
        }

        if dialect.doxygen
            && let Some(doxy_fence) = parse_doxygen_code_open(&line.content)
        {
            push_line_capture(
                &mut captures,
                line,
                doxy_fence.cmd_range,
                "keyword",
                excluded,
            );
            if let Some(open_brace) = doxy_fence.open_brace {
                push_line_capture(
                    &mut captures,
                    line,
                    open_brace..open_brace + 1,
                    "punctuation.bracket",
                    excluded,
                );
            }
            if let Some(lang_range) = &doxy_fence.lang_range {
                push_line_capture(
                    &mut captures,
                    line,
                    lang_range.clone(),
                    "attribute",
                    excluded,
                );
            }
            if let Some(close_brace) = doxy_fence.close_brace {
                push_line_capture(
                    &mut captures,
                    line,
                    close_brace..close_brace + 1,
                    "punctuation.bracket",
                    excluded,
                );
            }

            let body_start = idx + 1;
            let mut body_end = lines.len();
            let mut close_idx = None;
            for (j, candidate) in lines.iter().enumerate().skip(body_start) {
                if let Some(end_range) = parse_doxygen_code_close(&candidate.content) {
                    body_end = j;
                    close_idx = Some((j, end_range));
                    break;
                }
            }
            let lang_hint = doxy_fence
                .lang_range
                .as_ref()
                .map(|r| &line.content[r.clone()]);
            highlight_fenced_body(
                &lines[body_start..body_end],
                lang_hint,
                dialect,
                code_languages,
                budget,
                excluded,
                &mut captures,
                cancelled,
            )?;
            if let Some((cj, end_range)) = close_idx {
                push_line_capture(&mut captures, &lines[cj], end_range, "keyword", excluded);
                idx = cj + 1;
            } else {
                idx = lines.len();
            }
            continue;
        }

        if dialect.latex_math
            && let Some(open_range) = parse_display_math_fence(&line.content)
        {
            push_line_capture(
                &mut captures,
                line,
                open_range,
                "punctuation.delimiter.code",
                excluded,
            );
            let mut j = idx + 1;
            while j < lines.len() {
                if let Some(close_range) = parse_display_math_fence(&lines[j].content) {
                    push_line_capture(
                        &mut captures,
                        &lines[j],
                        close_range,
                        "punctuation.delimiter.code",
                        excluded,
                    );
                    j += 1;
                    break;
                }
                if !lines[j].content.is_empty() {
                    push_line_capture(
                        &mut captures,
                        &lines[j],
                        0..lines[j].content.len(),
                        "string.special",
                        excluded,
                    );
                }
                j += 1;
            }
            idx = j;
            continue;
        }

        highlight_prose_line(line, dialect, excluded, &mut captures);
        idx += 1;
    }

    captures.retain(|item| valid_range(text, &item.range));
    if captures.is_empty() {
        return Some(None);
    }
    Some(Some(DocCommentBlock {
        byte_range: raw.byte_range,
        captures,
    }))
}

struct MarkdownFence {
    ch: u8,
    len: usize,
    marker_range: Range<usize>,
    info_range: Option<Range<usize>>,
}

impl MarkdownFence {
    fn lang_hint<'a>(&self, line: &'a DocLine) -> Option<&'a str> {
        self.info_range.as_ref().map(|r| &line.content[r.clone()])
    }
}

fn parse_markdown_fence(line: &str) -> Option<MarkdownFence> {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && i < 3 && bytes[i] == b' ' {
        i += 1;
    }
    let ch = *bytes.get(i)?;
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let marker_start = i;
    while i < bytes.len() && bytes[i] == ch {
        i += 1;
    }
    let len = i - marker_start;
    if len < 3 {
        return None;
    }
    let rest = &line[i..];
    if ch == b'`' && rest.contains('`') {
        return None;
    }
    let trimmed_end = line.trim_end_matches([' ', '\t']).len();
    let mut info_start = i;
    while info_start < trimmed_end && matches!(bytes[info_start], b' ' | b'\t') {
        info_start += 1;
    }
    let info_range = (info_start < trimmed_end).then_some(info_start..trimmed_end);
    Some(MarkdownFence {
        ch,
        len,
        marker_range: marker_start..i,
        info_range,
    })
}

fn parse_markdown_closing_fence(line: &str, ch: u8, min_len: usize) -> Option<Range<usize>> {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && i < 3 && bytes[i] == b' ' {
        i += 1;
    }
    let start = i;
    while i < bytes.len() && bytes[i] == ch {
        i += 1;
    }
    if i - start < min_len {
        return None;
    }
    if line[i..].bytes().all(|b| matches!(b, b' ' | b'\t')) {
        Some(start..i)
    } else {
        None
    }
}

struct DoxygenCodeOpen {
    cmd_range: Range<usize>,
    open_brace: Option<usize>,
    lang_range: Option<Range<usize>>,
    close_brace: Option<usize>,
}

fn parse_doxygen_code_open(line: &str) -> Option<DoxygenCodeOpen> {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    if !matches!(bytes.get(i), Some(b'@' | b'\\')) {
        return None;
    }
    let cmd_start = i;
    if !line[cmd_start + 1..].starts_with("code") {
        return None;
    }
    let after_cmd = cmd_start + 5;
    if bytes
        .get(after_cmd)
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return None;
    }
    let mut open_brace = None;
    let mut lang_range = None;
    let mut close_brace = None;
    let mut j = after_cmd;
    while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
        j += 1;
    }
    if bytes.get(j) == Some(&b'{')
        && let Some(rel_close) = line[j + 1..].find('}')
    {
        open_brace = Some(j);
        let inner_start = j + 1;
        let inner_end = inner_start + rel_close;
        close_brace = Some(inner_end);
        if inner_start < inner_end {
            lang_range = Some(inner_start..inner_end);
        }
    }
    Some(DoxygenCodeOpen {
        cmd_range: cmd_start..after_cmd,
        open_brace,
        lang_range,
        close_brace,
    })
}

fn parse_doxygen_code_close(line: &str) -> Option<Range<usize>> {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    if !matches!(bytes.get(i), Some(b'@' | b'\\')) {
        return None;
    }
    if !line[i + 1..].starts_with("endcode") {
        return None;
    }
    let end = i + 8;
    if line[end..].trim().is_empty() {
        Some(i..end)
    } else {
        None
    }
}

fn parse_display_math_fence(line: &str) -> Option<Range<usize>> {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    if line[i..].starts_with("$$") && line[i + 2..].trim().is_empty() {
        Some(i..i + 2)
    } else {
        None
    }
}

fn resolve_fence_language(
    hint: Option<&str>,
    dialect: DocDialect,
    code_languages: Option<&crate::text::CodeLanguages>,
) -> Option<SharedString> {
    let candidate = hint
        .map(|raw| {
            let trimmed = raw.trim();
            let trimmed = trimmed
                .strip_prefix('{')
                .and_then(|s| s.strip_suffix('}'))
                .unwrap_or(trimmed)
                .trim();
            let trimmed = trimmed.strip_prefix('.').unwrap_or(trimmed);
            let token = trimmed
                .split(|c: char| c.is_ascii_whitespace() || c == ',' || c == ';')
                .next()
                .unwrap_or("");
            if dialect.default_fence_lang == Some("rust")
                && matches!(
                    token,
                    "" | "no_run"
                        | "ignore"
                        | "should_panic"
                        | "compile_fail"
                        | "edition2015"
                        | "edition2018"
                        | "edition2021"
                        | "edition2024"
                )
            {
                "rust"
            } else {
                token
            }
        })
        .filter(|tok| !tok.is_empty())
        .or(dialect.default_fence_lang)?;

    let resolved =
        super::scoped_code_language(code_languages, SharedString::from(candidate.to_string()));
    let registry = LanguageRegistry::singleton();
    if registry.has_parser(&resolved) || registry.tokenizer(&resolved).is_some() {
        Some(resolved)
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn highlight_fenced_body(
    body_lines: &[DocLine],
    hint: Option<&str>,
    dialect: DocDialect,
    code_languages: Option<&crate::text::CodeLanguages>,
    budget: &mut FenceParseBudget,
    excluded: &[Range<usize>],
    out: &mut Vec<HighlightItem>,
    cancelled: &dyn Fn() -> bool,
) -> Option<()> {
    if body_lines.is_empty() {
        return Some(());
    }

    for line in body_lines {
        if !line.content.is_empty() {
            push_line_capture(
                out,
                line,
                0..line.content.len(),
                "text.literal.doc",
                excluded,
            );
        }
    }

    let Some(lang) = resolve_fence_language(hint, dialect, code_languages) else {
        return Some(());
    };

    let mut joined = String::new();
    let mut line_spans = Vec::with_capacity(body_lines.len());
    for (idx, line) in body_lines.iter().enumerate() {
        if idx > 0 {
            joined.push('\n');
        }
        let start = joined.len();
        joined.push_str(&line.content);
        let end = joined.len();
        line_spans.push((start..end, line));
    }

    if joined.is_empty() || !budget.try_consume(joined.len()) {
        return Some(());
    }
    if cancelled() {
        return None;
    }

    let mut nested = SyntaxHighlighter::new_without_doc_comments(&lang);
    let rope = Rope::from(joined.as_str());
    nested.update(None, &rope, Some(INJECTION_PARSE_TIMEOUT));
    let nested_items = nested.match_styles(0..joined.len());

    for item in nested_items {
        if item.range.start >= item.range.end || item.range.end > joined.len() {
            continue;
        }
        let start_line_idx = line_spans.partition_point(|(span, _)| span.end <= item.range.start);
        for (span, doc_line) in &line_spans[start_line_idx..] {
            if span.start >= item.range.end {
                break;
            }
            let overlap_start = item.range.start.max(span.start);
            let overlap_end = item.range.end.min(span.end);
            if overlap_start >= overlap_end {
                continue;
            }
            let rel_start = overlap_start - span.start;
            let rel_end = overlap_end - span.start;
            if doc_line.content.is_char_boundary(rel_start)
                && doc_line.content.is_char_boundary(rel_end)
            {
                push_line_capture(
                    out,
                    doc_line,
                    rel_start..rel_end,
                    item.name.clone(),
                    excluded,
                );
            }
        }
    }
    Some(())
}

fn highlight_prose_line(
    line: &DocLine,
    dialect: DocDialect,
    excluded: &[Range<usize>],
    out: &mut Vec<HighlightItem>,
) {
    let s = line.content.as_str();
    let len = s.len();
    if len == 0 {
        return;
    }
    let bytes = s.as_bytes();
    let mut scan_start = 0usize;

    if dialect.markdown {
        let mut ws = 0usize;
        while ws < len && ws < 3 && bytes[ws] == b' ' {
            ws += 1;
        }
        if ws < len && bytes[ws] == b'#' {
            let mut hashes = ws;
            while hashes < len && bytes[hashes] == b'#' {
                hashes += 1;
            }
            let count = hashes - ws;
            if (1..=6).contains(&count) && (hashes == len || matches!(bytes[hashes], b' ' | b'\t'))
            {
                push_line_capture(
                    out,
                    line,
                    ws..hashes,
                    "punctuation.special.markdown_heading",
                    excluded,
                );
                let mut text_start = hashes;
                while text_start < len && matches!(bytes[text_start], b' ' | b'\t') {
                    text_start += 1;
                }
                if text_start < len {
                    push_line_capture(out, line, text_start..len, "title.markdown", excluded);
                    scan_inline(line, text_start..len, dialect, excluded, out);
                }
                return;
            }
        }

        let mut i = 0usize;
        while i < len && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if i < len && bytes[i] == b'>' && (i + 1 == len || matches!(bytes[i + 1], b' ' | b'\t')) {
            push_line_capture(out, line, i..i + 1, "punctuation.special", excluded);
            i += 1;
            while i < len && matches!(bytes[i], b' ' | b'\t') {
                i += 1;
            }
            scan_start = i;
        }

        if let Some((marker_range, after_marker)) = parse_list_marker(s, i) {
            push_line_capture(out, line, marker_range, "punctuation.list_marker", excluded);
            scan_start = after_marker;
        }
    } else {
        while scan_start < len && matches!(bytes[scan_start], b' ' | b'\t') {
            scan_start += 1;
        }
    }

    if dialect.doxygen
        && let Some(after_tag) = parse_doxygen_line_command(line, scan_start, excluded, out)
    {
        scan_start = after_tag;
    } else if dialect.jsdoc
        && let Some(after_tag) = parse_jsdoc_line_tag(line, scan_start, excluded, out)
    {
        scan_start = after_tag;
    }

    if scan_start < len {
        scan_inline(line, scan_start..len, dialect, excluded, out);
    }
}

fn parse_list_marker(s: &str, start: usize) -> Option<(Range<usize>, usize)> {
    let bytes = s.as_bytes();
    let len = bytes.len();
    if start >= len {
        return None;
    }
    if matches!(bytes[start], b'-' | b'*' | b'+') {
        if start + 1 < len && matches!(bytes[start + 1], b' ' | b'\t') {
            return Some((start..start + 1, start + 2));
        }
        return None;
    }
    if bytes[start].is_ascii_digit() {
        let mut i = start;
        while i < len && bytes[i].is_ascii_digit() && i - start < 9 {
            i += 1;
        }
        if i + 1 < len && matches!(bytes[i], b'.' | b')') && matches!(bytes[i + 1], b' ' | b'\t') {
            return Some((start..i + 1, i + 2));
        }
    }
    None
}

fn is_doxygen_block_command(cmd: &str) -> bool {
    matches!(
        cmd,
        "brief"
            | "short"
            | "details"
            | "param"
            | "tparam"
            | "return"
            | "returns"
            | "result"
            | "retval"
            | "note"
            | "warning"
            | "attention"
            | "important"
            | "remark"
            | "remarks"
            | "pre"
            | "post"
            | "invariant"
            | "deprecated"
            | "since"
            | "version"
            | "author"
            | "authors"
            | "date"
            | "copyright"
            | "license"
            | "todo"
            | "bug"
            | "test"
            | "par"
            | "paragraph"
            | "see"
            | "sa"
            | "ref"
            | "copydoc"
            | "copybrief"
            | "copydetails"
            | "ingroup"
            | "addtogroup"
            | "defgroup"
            | "page"
            | "subpage"
            | "section"
            | "subsection"
            | "subsubsection"
            | "throw"
            | "throws"
            | "exception"
            | "class"
            | "struct"
            | "union"
            | "enum"
            | "namespace"
            | "interface"
            | "extends"
            | "implements"
            | "file"
            | "dir"
            | "fn"
            | "var"
            | "def"
            | "typedef"
            | "overload"
            | "inheritdoc"
            | "cond"
            | "endcond"
            | "internal"
            | "private"
            | "protected"
            | "public"
            | "static"
            | "pure"
            | "example"
            | "snippet"
            | "include"
            | "verbatim"
            | "endverbatim"
    )
}

fn parse_doxygen_line_command(
    line: &DocLine,
    start: usize,
    excluded: &[Range<usize>],
    out: &mut Vec<HighlightItem>,
) -> Option<usize> {
    let s = line.content.as_str();
    let bytes = s.as_bytes();
    let mut i = start;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    if !matches!(bytes.get(i), Some(b'@' | b'\\')) {
        return None;
    }
    let tag_start = i;
    let mut cmd_end = i + 1;
    while cmd_end < bytes.len()
        && (bytes[cmd_end].is_ascii_alphanumeric() || bytes[cmd_end] == b'_')
    {
        cmd_end += 1;
    }
    if cmd_end == tag_start + 1 {
        return None;
    }
    let cmd = &s[tag_start + 1..cmd_end];
    if !is_doxygen_block_command(cmd) {
        return None;
    }
    push_line_capture(out, line, tag_start..cmd_end, "keyword", excluded);
    i = cmd_end;

    match cmd {
        "param" => {
            i = skip_hws(bytes, i);
            if bytes.get(i) == Some(&b'[')
                && let Some(rel_close) = s[i + 1..].find(']')
            {
                let close = i + 1 + rel_close;
                push_line_capture(out, line, i..i + 1, "punctuation.bracket", excluded);
                let mut inner_pos = i + 1;
                for part in s[i + 1..close].split(',') {
                    let trimmed_start = inner_pos + (part.len() - part.trim_start().len());
                    let trimmed_end = inner_pos + part.trim_end().len();
                    if trimmed_start < trimmed_end {
                        let word = &s[trimmed_start..trimmed_end];
                        let capture = if matches!(word, "in" | "out") {
                            "keyword.modifier"
                        } else {
                            "attribute"
                        };
                        push_line_capture(out, line, trimmed_start..trimmed_end, capture, excluded);
                    }
                    let next_comma = inner_pos + part.len();
                    if next_comma < close {
                        push_line_capture(
                            out,
                            line,
                            next_comma..next_comma + 1,
                            "punctuation.delimiter",
                            excluded,
                        );
                    }
                    inner_pos = next_comma + 1;
                }
                push_line_capture(out, line, close..close + 1, "punctuation.bracket", excluded);
                i = close + 1;
            }
            i = skip_hws(bytes, i);
            if let Some(ident_end) = scan_ident_end(s, i) {
                push_line_capture(out, line, i..ident_end, "variable.parameter", excluded);
                i = ident_end;
            }
        }
        "tparam" => {
            i = skip_hws(bytes, i);
            if let Some(ident_end) = scan_ident_end(s, i) {
                push_line_capture(out, line, i..ident_end, "type.parameter", excluded);
                i = ident_end;
            }
        }
        "throw" | "throws" | "exception" | "class" | "struct" | "union" | "enum" | "namespace"
        | "interface" | "extends" | "implements" => {
            i = skip_hws(bytes, i);
            if let Some(sym_end) = scan_qualified_symbol_end(s, i) {
                push_line_capture(out, line, i..sym_end, "type", excluded);
                i = sym_end;
            }
        }
        "see" | "sa" | "ref" | "copydoc" | "copybrief" | "copydetails" | "ingroup"
        | "addtogroup" | "defgroup" | "page" | "subpage" | "section" => {
            i = skip_hws(bytes, i);
            if let Some(sym_end) = scan_qualified_symbol_end(s, i) {
                push_line_capture(out, line, i..sym_end, "link_text", excluded);
                i = sym_end;
            }
        }
        "retval" => {
            i = skip_hws(bytes, i);
            if let Some(val_end) = scan_non_ws_token_end(s, i) {
                push_line_capture(out, line, i..val_end, "constant", excluded);
                i = val_end;
            }
        }
        _ => {}
    }

    Some(i)
}

fn is_jsdoc_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "param"
            | "arg"
            | "argument"
            | "returns"
            | "return"
            | "type"
            | "typedef"
            | "template"
            | "typeParam"
            | "typeparam"
            | "throws"
            | "throw"
            | "exception"
            | "property"
            | "prop"
            | "enum"
            | "augments"
            | "extends"
            | "implements"
            | "satisfies"
            | "this"
            | "yields"
            | "yield"
            | "constant"
            | "const"
            | "var"
            | "member"
            | "default"
            | "see"
            | "deprecated"
            | "since"
            | "version"
            | "author"
            | "example"
            | "remarks"
            | "summary"
            | "privateRemarks"
            | "public"
            | "private"
            | "protected"
            | "internal"
            | "readonly"
            | "override"
            | "virtual"
            | "abstract"
            | "async"
            | "callback"
            | "class"
            | "interface"
            | "namespace"
            | "module"
            | "packageDocumentation"
            | "beta"
            | "alpha"
            | "experimental"
            | "sealed"
            | "eventProperty"
            | "defaultValue"
            | "inheritDoc"
            | "inheritdoc"
            | "license"
            | "todo"
    )
}

fn jsdoc_tag_accepts_type(tag: &str) -> bool {
    matches!(
        tag,
        "param"
            | "arg"
            | "argument"
            | "returns"
            | "return"
            | "type"
            | "typedef"
            | "template"
            | "typeParam"
            | "typeparam"
            | "throws"
            | "throw"
            | "exception"
            | "property"
            | "prop"
            | "enum"
            | "augments"
            | "extends"
            | "implements"
            | "satisfies"
            | "this"
            | "yields"
            | "yield"
            | "constant"
            | "const"
            | "var"
            | "member"
            | "default"
    )
}

fn parse_jsdoc_line_tag(
    line: &DocLine,
    start: usize,
    excluded: &[Range<usize>],
    out: &mut Vec<HighlightItem>,
) -> Option<usize> {
    let s = line.content.as_str();
    let bytes = s.as_bytes();
    let mut i = skip_hws(bytes, start);
    if bytes.get(i) != Some(&b'@') {
        return None;
    }
    let tag_start = i;
    let mut tag_end = i + 1;
    while tag_end < bytes.len()
        && (bytes[tag_end].is_ascii_alphanumeric() || bytes[tag_end] == b'_')
    {
        tag_end += 1;
    }
    if tag_end == tag_start + 1 {
        return None;
    }
    let tag = &s[tag_start + 1..tag_end];
    if !is_jsdoc_block_tag(tag) {
        return None;
    }
    push_line_capture(out, line, tag_start..tag_end, "keyword", excluded);
    i = tag_end;

    if jsdoc_tag_accepts_type(tag) {
        let after_ws = skip_hws(bytes, i);
        if bytes.get(after_ws) == Some(&b'{')
            && let Some(close) = find_matching_brace(s, after_ws)
        {
            push_line_capture(
                out,
                line,
                after_ws..after_ws + 1,
                "punctuation.bracket",
                excluded,
            );
            if after_ws + 1 < close {
                push_line_capture(out, line, after_ws + 1..close, "type", excluded);
            }
            push_line_capture(out, line, close..close + 1, "punctuation.bracket", excluded);
            i = close + 1;
        }
    }

    match tag {
        "param" | "arg" | "argument" | "property" | "prop" => {
            i = skip_hws(bytes, i);
            if bytes.get(i) == Some(&b'[')
                && let Some(rel_close) = s[i + 1..].find(']')
            {
                let close = i + 1 + rel_close;
                push_line_capture(out, line, i..i + 1, "punctuation.bracket", excluded);
                let inner_start = skip_hws(bytes, i + 1);
                if let Some(name_end) = scan_dotted_ident_end(s, inner_start, close) {
                    push_line_capture(
                        out,
                        line,
                        inner_start..name_end,
                        "variable.parameter",
                        excluded,
                    );
                    let eq_pos = skip_hws(bytes, name_end);
                    if eq_pos < close && bytes[eq_pos] == b'=' {
                        push_line_capture(out, line, eq_pos..eq_pos + 1, "operator", excluded);
                    }
                }
                push_line_capture(out, line, close..close + 1, "punctuation.bracket", excluded);
                i = close + 1;
            } else if let Some(name_end) = scan_dotted_ident_end(s, i, bytes.len()) {
                push_line_capture(out, line, i..name_end, "variable.parameter", excluded);
                i = name_end;
            }
        }
        "template" | "typeParam" | "typeparam" => {
            i = skip_hws(bytes, i);
            while let Some(name_end) = scan_ident_end(s, i) {
                push_line_capture(out, line, i..name_end, "type.parameter", excluded);
                let after = skip_hws(bytes, name_end);
                if bytes.get(after) == Some(&b',') {
                    push_line_capture(
                        out,
                        line,
                        after..after + 1,
                        "punctuation.delimiter",
                        excluded,
                    );
                    i = skip_hws(bytes, after + 1);
                } else {
                    i = name_end;
                    break;
                }
            }
        }
        "typedef" | "callback" | "class" | "interface" | "enum" | "namespace" => {
            i = skip_hws(bytes, i);
            if let Some(name_end) = scan_dotted_ident_end(s, i, bytes.len()) {
                push_line_capture(out, line, i..name_end, "type", excluded);
                i = name_end;
            }
        }
        "see" => {
            i = skip_hws(bytes, i);
            if !s[i..].starts_with("{@")
                && !s[i..].starts_with("http://")
                && !s[i..].starts_with("https://")
                && let Some(sym_end) = scan_qualified_symbol_end(s, i)
            {
                push_line_capture(out, line, i..sym_end, "link_text", excluded);
                i = sym_end;
            }
        }
        _ => {}
    }

    Some(i)
}

fn scan_inline(
    line: &DocLine,
    range: Range<usize>,
    dialect: DocDialect,
    excluded: &[Range<usize>],
    out: &mut Vec<HighlightItem>,
) {
    let s = line.content.as_str();
    let bytes = s.as_bytes();
    let end = range.end.min(bytes.len());
    let mut i = range.start.min(end);

    while i < end {
        let b = bytes[i];

        if b == b'\\' {
            if dialect.doxygen
                && let Some(next_i) = parse_inline_doxygen_command(line, i, end, excluded, out)
            {
                i = next_i;
                continue;
            }
            if i + 1 < end && bytes[i + 1].is_ascii_punctuation() {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }

        if dialect.jsdoc
            && b == b'{'
            && s[i..end].starts_with("{@")
            && let Some(next_i) = parse_jsdoc_inline_tag(line, i, end, excluded, out)
        {
            i = next_i;
            continue;
        }

        if dialect.lean_verso
            && b == b'{'
            && let Some(next_i) = parse_lean_verso_role(line, i, end, excluded, out)
        {
            i = next_i;
            continue;
        }

        if dialect.doxygen
            && b == b'@'
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
            && let Some(next_i) = parse_inline_doxygen_command(line, i, end, excluded, out)
        {
            i = next_i;
            continue;
        }

        if b == b'`'
            && let Some(next_i) = parse_code_span(line, i, end, excluded, out)
        {
            i = next_i;
            continue;
        }

        if dialect.latex_math
            && b == b'$'
            && let Some(next_i) = parse_inline_math(line, i, end, excluded, out)
        {
            i = next_i;
            continue;
        }

        if b == b'['
            && let Some(next_i) = parse_link_or_shortcut(line, i, end, dialect, excluded, out)
        {
            i = next_i;
            continue;
        }

        if b == b'<'
            && let Some(next_i) = parse_autolink(line, i, end, excluded, out)
        {
            i = next_i;
            continue;
        }

        if (b == b'h')
            && (s[i..end].starts_with("https://") || s[i..end].starts_with("http://"))
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
            && let Some(next_i) = parse_bare_url(line, i, end, excluded, out)
        {
            i = next_i;
            continue;
        }

        if matches!(b, b'*' | b'_')
            && let Some(next_i) = parse_emphasis(line, i, end, dialect, excluded, out)
        {
            i = next_i;
            continue;
        }

        let step = s[i..end].chars().next().map(char::len_utf8).unwrap_or(1);
        i += step;
    }
}

fn parse_inline_doxygen_command(
    line: &DocLine,
    start: usize,
    end: usize,
    excluded: &[Range<usize>],
    out: &mut Vec<HighlightItem>,
) -> Option<usize> {
    let s = line.content.as_str();
    let bytes = s.as_bytes();
    if bytes[start] == b'\\' && s[start..end].starts_with("\\f$") {
        let body_start = start + 3;
        if let Some(rel_close) = s[body_start..end].find("\\f$") {
            let close = body_start + rel_close;
            push_line_capture(
                out,
                line,
                start..body_start,
                "punctuation.delimiter.code",
                excluded,
            );
            if body_start < close {
                push_line_capture(out, line, body_start..close, "string.special", excluded);
            }
            push_line_capture(
                out,
                line,
                close..close + 3,
                "punctuation.delimiter.code",
                excluded,
            );
            return Some(close + 3);
        }
    }
    if bytes[start] == b'\\' && s[start..end].starts_with("\\f[") {
        let body_start = start + 3;
        if let Some(rel_close) = s[body_start..end].find("\\f]") {
            let close = body_start + rel_close;
            push_line_capture(
                out,
                line,
                start..body_start,
                "punctuation.delimiter.code",
                excluded,
            );
            if body_start < close {
                push_line_capture(out, line, body_start..close, "string.special", excluded);
            }
            push_line_capture(
                out,
                line,
                close..close + 3,
                "punctuation.delimiter.code",
                excluded,
            );
            return Some(close + 3);
        }
    }

    let mut cmd_end = start + 1;
    while cmd_end < end && bytes[cmd_end].is_ascii_alphabetic() {
        cmd_end += 1;
    }
    if cmd_end == start + 1 {
        return None;
    }
    let cmd = &s[start + 1..cmd_end];
    let capture = match cmd {
        "p" | "a" => "variable.parameter",
        "c" => "text.code.span.doc",
        "b" => "emphasis.strong",
        "e" | "em" => "emphasis",
        "ref" => "link_text",
        _ => return None,
    };
    if cmd_end >= end || !matches!(bytes[cmd_end], b' ' | b'\t') {
        return None;
    }
    let arg_start = skip_hws(bytes, cmd_end);
    if arg_start >= end {
        return None;
    }
    let arg_end = if cmd == "ref" {
        scan_qualified_symbol_end(s, arg_start).unwrap_or(arg_start)
    } else {
        scan_inline_arg_end(s, arg_start, end)
    };
    if arg_end <= arg_start {
        return None;
    }
    push_line_capture(out, line, start..cmd_end, "keyword", excluded);
    push_line_capture(out, line, arg_start..arg_end, capture, excluded);
    Some(arg_end)
}

fn parse_jsdoc_inline_tag(
    line: &DocLine,
    start: usize,
    end: usize,
    excluded: &[Range<usize>],
    out: &mut Vec<HighlightItem>,
) -> Option<usize> {
    let s = line.content.as_str();
    let bytes = s.as_bytes();
    let mut tag_end = start + 2;
    while tag_end < end && bytes[tag_end].is_ascii_alphabetic() {
        tag_end += 1;
    }
    let tag = &s[start + 2..tag_end];
    if !matches!(tag, "link" | "linkcode" | "linkplain" | "tutorial" | "code") {
        return None;
    }
    let rel_close = s[tag_end..end].find('}')?;
    let close = tag_end + rel_close;
    push_line_capture(out, line, start..start + 1, "punctuation.bracket", excluded);
    push_line_capture(out, line, start + 1..tag_end, "keyword", excluded);
    let body_start = skip_hws(bytes, tag_end).min(close);
    let mut body_end = close;
    while body_end > body_start && matches!(bytes[body_end - 1], b' ' | b'\t') {
        body_end -= 1;
    }
    if body_start < body_end {
        let body = &s[body_start..body_end];
        let capture = if matches!(tag, "linkcode" | "code") {
            "text.code.span.doc"
        } else if body.starts_with("https://") || body.starts_with("http://") {
            "link_uri"
        } else {
            "link_text"
        };
        push_line_capture(out, line, body_start..body_end, capture, excluded);
    }
    push_line_capture(out, line, close..close + 1, "punctuation.bracket", excluded);
    Some(close + 1)
}

fn parse_lean_verso_role(
    line: &DocLine,
    start: usize,
    end: usize,
    excluded: &[Range<usize>],
    out: &mut Vec<HighlightItem>,
) -> Option<usize> {
    let s = line.content.as_str();
    let bytes = s.as_bytes();
    let rel_close = s[start + 1..end].find('}')?;
    if rel_close == 0 || rel_close > 32 {
        return None;
    }
    let close = start + 1 + rel_close;
    let role = &s[start + 1..close];
    if !role.as_bytes()[0].is_ascii_alphabetic()
        || !role
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return None;
    }
    if close + 1 >= end || bytes[close + 1] != b'`' {
        return None;
    }
    let mut role_out = Vec::new();
    let next_i = parse_code_span(line, close + 1, end, excluded, &mut role_out)?;
    push_line_capture(out, line, start..start + 1, "punctuation.bracket", excluded);
    push_line_capture(out, line, start + 1..close, "attribute", excluded);
    push_line_capture(out, line, close..close + 1, "punctuation.bracket", excluded);
    out.extend(role_out);
    Some(next_i)
}

fn parse_code_span(
    line: &DocLine,
    start: usize,
    end: usize,
    excluded: &[Range<usize>],
    out: &mut Vec<HighlightItem>,
) -> Option<usize> {
    let bytes = line.content.as_bytes();
    let mut open_end = start;
    while open_end < end && bytes[open_end] == b'`' {
        open_end += 1;
    }
    let tick_len = open_end - start;
    if tick_len == 0 {
        return None;
    }
    let mut i = open_end;
    while i < end {
        if bytes[i] == b'`' {
            let run_start = i;
            while i < end && bytes[i] == b'`' {
                i += 1;
            }
            if i - run_start == tick_len {
                push_line_capture(
                    out,
                    line,
                    start..open_end,
                    "punctuation.delimiter.code",
                    excluded,
                );
                if open_end < run_start {
                    push_line_capture(
                        out,
                        line,
                        open_end..run_start,
                        "text.code.span.doc",
                        excluded,
                    );
                }
                push_line_capture(
                    out,
                    line,
                    run_start..i,
                    "punctuation.delimiter.code",
                    excluded,
                );
                return Some(i);
            }
        } else {
            let step = line.content[i..end]
                .chars()
                .next()
                .map(char::len_utf8)
                .unwrap_or(1);
            i += step;
        }
    }
    None
}

fn parse_inline_math(
    line: &DocLine,
    start: usize,
    end: usize,
    excluded: &[Range<usize>],
    out: &mut Vec<HighlightItem>,
) -> Option<usize> {
    let s = line.content.as_str();
    let bytes = s.as_bytes();
    if start > 0 && bytes[start - 1] == b'$' {
        return None;
    }
    let delim_len = if start + 1 < end && bytes[start + 1] == b'$' {
        2
    } else {
        1
    };
    let body_start = start + delim_len;
    if body_start >= end {
        return None;
    }
    if delim_len == 1 && matches!(bytes[body_start], b' ' | b'\t') {
        return None;
    }
    let mut i = body_start;
    while i + delim_len <= end {
        if bytes[i] == b'\\' && i + 1 < end {
            i += 2;
            continue;
        }
        if bytes[i] == b'$' {
            if delim_len == 2 {
                if i + 1 < end && bytes[i + 1] == b'$' && i > body_start {
                    push_line_capture(
                        out,
                        line,
                        start..body_start,
                        "punctuation.delimiter.code",
                        excluded,
                    );
                    push_line_capture(out, line, body_start..i, "string.special", excluded);
                    push_line_capture(out, line, i..i + 2, "punctuation.delimiter.code", excluded);
                    return Some(i + 2);
                }
            } else if i > body_start
                && !matches!(bytes[i - 1], b' ' | b'\t')
                && bytes.get(i + 1) != Some(&b'$')
                && !bytes.get(i + 1).is_some_and(u8::is_ascii_digit)
            {
                push_line_capture(
                    out,
                    line,
                    start..body_start,
                    "punctuation.delimiter.code",
                    excluded,
                );
                push_line_capture(out, line, body_start..i, "string.special", excluded);
                push_line_capture(out, line, i..i + 1, "punctuation.delimiter.code", excluded);
                return Some(i + 1);
            }
        }
        let step = s[i..end].chars().next().map(char::len_utf8).unwrap_or(1);
        i += step;
    }
    None
}

fn parse_link_or_shortcut(
    line: &DocLine,
    start: usize,
    end: usize,
    dialect: DocDialect,
    excluded: &[Range<usize>],
    out: &mut Vec<HighlightItem>,
) -> Option<usize> {
    let s = line.content.as_str();
    let bytes = s.as_bytes();
    let mut i = start + 1;
    let mut bracket_depth = 1usize;
    let mut close_bracket = None;

    while i < end {
        match bytes[i] {
            b'\\' if i + 1 < end => i += 2,
            b'`' => {
                let mut ticks = 0usize;
                while i + ticks < end && bytes[i + ticks] == b'`' {
                    ticks += 1;
                }
                if let Some(after) = find_closing_ticks(s, i + ticks, end, ticks) {
                    i = after;
                } else {
                    i += ticks;
                }
            }
            b'[' => {
                bracket_depth += 1;
                i += 1;
            }
            b']' => {
                bracket_depth -= 1;
                if bracket_depth == 0 {
                    close_bracket = Some(i);
                    break;
                }
                i += 1;
            }
            _ => {
                i += s[i..end].chars().next().map(char::len_utf8).unwrap_or(1);
            }
        }
    }

    let close = close_bracket?;
    if close <= start + 1 {
        return None;
    }

    if close + 1 < end && bytes[close + 1] == b'(' {
        let url_start = close + 2;
        let mut p = url_start;
        let mut paren_depth = 1usize;
        let mut close_paren = None;
        while p < end {
            match bytes[p] {
                b'\\' if p + 1 < end => p += 2,
                b'(' => {
                    paren_depth += 1;
                    p += 1;
                }
                b')' => {
                    paren_depth -= 1;
                    if paren_depth == 0 {
                        close_paren = Some(p);
                        break;
                    }
                    p += 1;
                }
                _ => {
                    p += s[p..end].chars().next().map(char::len_utf8).unwrap_or(1);
                }
            }
        }
        if let Some(close_p) = close_paren {
            push_line_capture(
                out,
                line,
                start..start + 1,
                "punctuation.delimiter",
                excluded,
            );
            emit_link_label(line, start + 1..close, excluded, out);
            push_line_capture(
                out,
                line,
                close..close + 2,
                "punctuation.delimiter",
                excluded,
            );
            if url_start < close_p {
                push_line_capture(out, line, url_start..close_p, "link_uri", excluded);
            }
            push_line_capture(
                out,
                line,
                close_p..close_p + 1,
                "punctuation.delimiter",
                excluded,
            );
            return Some(close_p + 1);
        }
    }

    if close + 1 < end && bytes[close + 1] == b'[' {
        let ref_start = close + 2;
        if let Some(rel_ref_close) = s[ref_start..end].find(']') {
            let ref_close = ref_start + rel_ref_close;
            push_line_capture(
                out,
                line,
                start..start + 1,
                "punctuation.delimiter",
                excluded,
            );
            emit_link_label(line, start + 1..close, excluded, out);
            push_line_capture(
                out,
                line,
                close..close + 2,
                "punctuation.delimiter",
                excluded,
            );
            if ref_start < ref_close {
                push_line_capture(out, line, ref_start..ref_close, "link_uri", excluded);
            }
            push_line_capture(
                out,
                line,
                ref_close..ref_close + 1,
                "punctuation.delimiter",
                excluded,
            );
            return Some(ref_close + 1);
        }
    }

    // Intra-doc shortcut link [`Symbol`] (Rust / Lean / Markdown).
    let _ = dialect;
    if bytes[start + 1] == b'`' && bytes[close - 1] == b'`' && close > start + 3 {
        let mut ticks = 0usize;
        while start + 1 + ticks < close && bytes[start + 1 + ticks] == b'`' {
            ticks += 1;
        }
        let inner_start = start + 1 + ticks;
        let inner_end = close - ticks;
        if inner_start < inner_end && bytes[close - ticks..close].iter().all(|&b| b == b'`') {
            push_line_capture(
                out,
                line,
                start..start + 1,
                "punctuation.delimiter",
                excluded,
            );
            push_line_capture(
                out,
                line,
                start + 1..inner_start,
                "punctuation.delimiter.code",
                excluded,
            );
            push_line_capture(out, line, inner_start..inner_end, "link_text", excluded);
            push_line_capture(
                out,
                line,
                inner_end..close,
                "punctuation.delimiter.code",
                excluded,
            );
            push_line_capture(
                out,
                line,
                close..close + 1,
                "punctuation.delimiter",
                excluded,
            );
            return Some(close + 1);
        }
    }

    None
}

fn emit_link_label(
    line: &DocLine,
    range: Range<usize>,
    excluded: &[Range<usize>],
    out: &mut Vec<HighlightItem>,
) {
    let s = line.content.as_str();
    let bytes = s.as_bytes();
    if range.len() >= 3 && bytes[range.start] == b'`' && bytes[range.end - 1] == b'`' {
        let mut ticks = 0usize;
        while range.start + ticks < range.end && bytes[range.start + ticks] == b'`' {
            ticks += 1;
        }
        let inner_start = range.start + ticks;
        let inner_end = range.end - ticks;
        if inner_start < inner_end && bytes[inner_end..range.end].iter().all(|&b| b == b'`') {
            push_line_capture(
                out,
                line,
                range.start..inner_start,
                "punctuation.delimiter.code",
                excluded,
            );
            push_line_capture(out, line, inner_start..inner_end, "link_text", excluded);
            push_line_capture(
                out,
                line,
                inner_end..range.end,
                "punctuation.delimiter.code",
                excluded,
            );
            return;
        }
    }
    push_line_capture(out, line, range, "link_text", excluded);
}

fn find_closing_ticks(s: &str, from: usize, end: usize, tick_len: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = from;
    while i < end {
        if bytes[i] == b'`' {
            let run_start = i;
            while i < end && bytes[i] == b'`' {
                i += 1;
            }
            if i - run_start == tick_len {
                return Some(i);
            }
        } else {
            i += s[i..end].chars().next().map(char::len_utf8).unwrap_or(1);
        }
    }
    None
}

fn parse_autolink(
    line: &DocLine,
    start: usize,
    end: usize,
    excluded: &[Range<usize>],
    out: &mut Vec<HighlightItem>,
) -> Option<usize> {
    let s = line.content.as_str();
    let rest = &s[start + 1..end];
    if !rest.starts_with("https://") && !rest.starts_with("http://") {
        return None;
    }
    let rel_close = rest.find('>')?;
    let url = &rest[..rel_close];
    if url.is_empty()
        || url
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b == b'<' || b == b'>')
    {
        return None;
    }
    let close = start + 1 + rel_close;
    push_line_capture(
        out,
        line,
        start..start + 1,
        "punctuation.delimiter",
        excluded,
    );
    push_line_capture(out, line, start + 1..close, "link_uri", excluded);
    push_line_capture(
        out,
        line,
        close..close + 1,
        "punctuation.delimiter",
        excluded,
    );
    Some(close + 1)
}

fn parse_bare_url(
    line: &DocLine,
    start: usize,
    end: usize,
    excluded: &[Range<usize>],
    out: &mut Vec<HighlightItem>,
) -> Option<usize> {
    let s = line.content.as_str();
    let bytes = s.as_bytes();
    let mut i = start;
    let mut paren_depth = 0usize;
    while i < end {
        let b = bytes[i];
        if b.is_ascii_whitespace() || matches!(b, b'<' | b'>' | b'"' | b'`') {
            break;
        }
        if b == b'(' {
            paren_depth += 1;
        } else if b == b')' {
            if paren_depth == 0 {
                break;
            }
            paren_depth -= 1;
        }
        i += s[i..end].chars().next().map(char::len_utf8).unwrap_or(1);
    }
    while i > start
        && matches!(
            bytes[i - 1],
            b'.' | b',' | b';' | b':' | b'!' | b'?' | b'\''
        )
    {
        i -= 1;
    }
    let scheme_len = if s[start..i].starts_with("https://") {
        8
    } else {
        7
    };
    if i <= start + scheme_len {
        return None;
    }
    push_line_capture(out, line, start..i, "link_uri", excluded);
    Some(i)
}

fn parse_emphasis(
    line: &DocLine,
    start: usize,
    end: usize,
    dialect: DocDialect,
    excluded: &[Range<usize>],
    out: &mut Vec<HighlightItem>,
) -> Option<usize> {
    let s = line.content.as_str();
    let bytes = s.as_bytes();
    let marker = bytes[start];
    let is_double = start + 1 < end && bytes[start + 1] == marker;
    let delim_len = if is_double { 2 } else { 1 };
    let inner_start = start + delim_len;
    if inner_start >= end {
        return None;
    }
    if bytes[inner_start].is_ascii_whitespace() {
        return None;
    }
    if marker == b'_'
        && start > 0
        && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_')
    {
        return None;
    }
    if !is_double && bytes[inner_start] == marker {
        return None;
    }

    let mut i = inner_start;
    while i + delim_len <= end {
        if bytes[i] == b'\\' && i + 1 < end {
            i += 2;
            continue;
        }
        if bytes[i] == b'`' {
            let mut ticks = 0usize;
            while i + ticks < end && bytes[i + ticks] == b'`' {
                ticks += 1;
            }
            if let Some(after) = find_closing_ticks(s, i + ticks, end, ticks) {
                i = after;
                continue;
            }
            i += ticks;
            continue;
        }
        if bytes[i] == marker {
            if is_double {
                if i + 1 < end
                    && bytes[i + 1] == marker
                    && i > inner_start
                    && !bytes[i - 1].is_ascii_whitespace()
                    && (marker != b'_'
                        || i + 2 >= end
                        || !(bytes[i + 2].is_ascii_alphanumeric() || bytes[i + 2] == b'_'))
                {
                    push_line_capture(
                        out,
                        line,
                        start..inner_start,
                        "punctuation.delimiter",
                        excluded,
                    );
                    push_line_capture(out, line, inner_start..i, "emphasis.strong", excluded);
                    scan_inline(line, inner_start..i, dialect, excluded, out);
                    push_line_capture(out, line, i..i + 2, "punctuation.delimiter", excluded);
                    return Some(i + 2);
                }
            } else if i > inner_start
                && !bytes[i - 1].is_ascii_whitespace()
                && bytes.get(i + 1) != Some(&marker)
                && (marker != b'_'
                    || i + 1 >= end
                    || !(bytes[i + 1].is_ascii_alphanumeric() || bytes[i + 1] == b'_'))
            {
                push_line_capture(
                    out,
                    line,
                    start..inner_start,
                    "punctuation.delimiter",
                    excluded,
                );
                push_line_capture(out, line, inner_start..i, "emphasis", excluded);
                scan_inline(line, inner_start..i, dialect, excluded, out);
                push_line_capture(out, line, i..i + 1, "punctuation.delimiter", excluded);
                return Some(i + 1);
            }
        }
        i += s[i..end].chars().next().map(char::len_utf8).unwrap_or(1);
    }
    None
}

fn skip_hws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    i
}

fn scan_ident_end(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    if start >= bytes.len() || !(bytes[start].is_ascii_alphabetic() || bytes[start] == b'_') {
        return None;
    }
    let mut i = start + 1;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
        i += 1;
    }
    Some(i)
}

fn scan_dotted_ident_end(s: &str, start: usize, limit: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let end = limit.min(bytes.len());
    if start >= end || !(bytes[start].is_ascii_alphabetic() || matches!(bytes[start], b'_' | b'$'))
    {
        return None;
    }
    let mut i = start + 1;
    while i < end && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'$' | b'.')) {
        i += 1;
    }
    while i > start && bytes[i - 1] == b'.' {
        i -= 1;
    }
    (i > start).then_some(i)
}

fn scan_qualified_symbol_end(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    if start >= bytes.len()
        || bytes[start].is_ascii_whitespace()
        || matches!(bytes[start], b',' | b';' | b')' | b']' | b'}')
    {
        return None;
    }
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() || matches!(b, b',' | b';' | b')' | b']' | b'}' | b'<') {
            break;
        }
        i += s[i..].chars().next().map(char::len_utf8).unwrap_or(1);
    }
    while i > start && matches!(bytes[i - 1], b'.' | b':') {
        i -= 1;
    }
    (i > start).then_some(i)
}

fn scan_non_ws_token_end(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    if start >= bytes.len() || bytes[start].is_ascii_whitespace() {
        return None;
    }
    let mut i = start;
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
        i += s[i..].chars().next().map(char::len_utf8).unwrap_or(1);
    }
    while i > start && matches!(bytes[i - 1], b',' | b';' | b'.') {
        i -= 1;
    }
    (i > start).then_some(i)
}

fn scan_inline_arg_end(s: &str, start: usize, end: usize) -> usize {
    let bytes = s.as_bytes();
    let mut i = start;
    while i < end && !bytes[i].is_ascii_whitespace() {
        i += s[i..end].chars().next().map(char::len_utf8).unwrap_or(1);
    }
    while i > start
        && matches!(
            bytes[i - 1],
            b'.' | b',' | b';' | b':' | b'!' | b'?' | b')' | b']'
        )
    {
        i -= 1;
    }
    i
}

fn find_matching_brace(s: &str, open: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = open + 1;
    let mut depth = 1usize;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += s[i..].chars().next().map(char::len_utf8).unwrap_or(1);
    }
    None
}

fn push_line_capture(
    out: &mut Vec<HighlightItem>,
    line: &DocLine,
    rel: Range<usize>,
    name: impl Into<SharedString>,
    excluded: &[Range<usize>],
) {
    if rel.start >= rel.end
        || rel.end > line.content.len()
        || !line.content.is_char_boundary(rel.start)
        || !line.content.is_char_boundary(rel.end)
    {
        return;
    }
    let abs = (line.content_start + rel.start)..(line.content_start + rel.end);
    let name = name.into();
    if excluded.is_empty() {
        out.push(HighlightItem::new(abs, name));
        return;
    }
    let mut cursor = abs.start;
    for excl in excluded {
        if excl.end <= cursor {
            continue;
        }
        if excl.start >= abs.end {
            break;
        }
        if excl.start > cursor {
            out.push(HighlightItem::new(cursor..excl.start, name.clone()));
        }
        cursor = cursor.max(excl.end);
        if cursor >= abs.end {
            break;
        }
    }
    if cursor < abs.end {
        out.push(HighlightItem::new(cursor..abs.end, name));
    }
}

fn valid_range(text: &Rope, range: &Range<usize>) -> bool {
    range.start < range.end
        && range.end <= text.len()
        && text.is_char_boundary(range.start)
        && text.is_char_boundary(range.end)
}

#[cfg(test)]
mod tests {
    use gpui::HighlightStyle;
    use gpui_base::input::HighlightStyleResolver;
    use tree_sitter::Point;

    use super::*;

    struct CaptureMatch<'a>(&'a str);

    impl HighlightStyleResolver for CaptureMatch<'_> {
        fn style(&self, name: &str) -> Option<HighlightStyle> {
            (name == self.0).then_some(HighlightStyle {
                color: Some(gpui::rgb(0x112233).into()),
                ..Default::default()
            })
        }
    }

    fn has_capture_after(
        highlighter: &SyntaxHighlighter,
        source: &str,
        anchor: &str,
        needle: &str,
        capture: &str,
    ) -> bool {
        let anchor_pos = source.find(anchor).unwrap();
        let start = anchor_pos + source[anchor_pos..].find(needle).unwrap();
        let range = start..start + needle.len();
        let styles = highlighter.styles(&range, &CaptureMatch(capture));
        styles.iter().any(|(span, style)| {
            span.start <= range.start && span.end >= range.end && style.color.is_some()
        })
    }

    fn has_capture_at(
        highlighter: &SyntaxHighlighter,
        source: &str,
        needle: &str,
        occurrence: usize,
        capture: &str,
    ) -> bool {
        let mut search_from = 0usize;
        let mut found = None;
        for _ in 0..=occurrence {
            let rel = source[search_from..].find(needle).unwrap();
            let pos = search_from + rel;
            found = Some(pos);
            search_from = pos + needle.len();
        }
        let start = found.unwrap();
        let range = start..start + needle.len();
        let styles = highlighter.styles(&range, &CaptureMatch(capture));
        styles.iter().any(|(span, style)| {
            span.start <= range.start && span.end >= range.end && style.color.is_some()
        })
    }

    #[test]
    fn cpp_doxygen_and_markdown_highlight_and_ignore_plain_comments() {
        let source = r#"
// plain @brief `code` # Heading
/* plain block @param x `y` */
//// decorative banner @brief
/**/
/*** banner ***/

/// @brief Computes value for `input`.
/// # Overview
/// Use @c fast_path and **bold** or *italic* with $x + y$.
/// @param[in,out] count Number of items
/// @tparam T Element type
/// @return Result value
/// @throws std::runtime_error on failure
/// @see Helper::run
/// @code{.cpp}
/// int ans = 42;
/// @endcode
/// ```cpp
/// return 7;
/// ```
int foo(int count);

/**
 * \brief Block doc comment
 * @retval nullptr When empty
 * @param ptr Pointer arg
 */
void* bar(void* ptr);

int trailing; ///< @brief Inline `member` doc
"#;
        let mut hl = SyntaxHighlighter::new("cpp");
        assert!(hl.update(None, &Rope::from(source), None));

        for (anchor, needle, capture) in [
            ("/// @brief Computes", "@brief", "keyword"),
            ("/// @brief Computes", "input", "text.code.span.doc"),
            (
                "/// # Overview",
                "#",
                "punctuation.special.markdown_heading",
            ),
            ("/// # Overview", "Overview", "title.markdown"),
            ("Use @c fast_path", "@c", "keyword"),
            ("Use @c fast_path", "fast_path", "text.code.span.doc"),
            ("Use @c fast_path", "bold", "emphasis.strong"),
            ("Use @c fast_path", "italic", "emphasis"),
            ("Use @c fast_path", "x + y", "string.special"),
            ("/// @param[in,out]", "@param", "keyword"),
            ("/// @param[in,out]", "in", "keyword.modifier"),
            ("/// @param[in,out]", "out", "keyword.modifier"),
            ("/// @param[in,out]", "count", "variable.parameter"),
            ("/// @tparam T", "@tparam", "keyword"),
            ("/// @tparam T", "T", "type.parameter"),
            ("/// @return", "@return", "keyword"),
            ("/// @throws", "@throws", "keyword"),
            ("/// @throws", "std::runtime_error", "type"),
            ("/// @see", "@see", "keyword"),
            ("/// @see", "Helper::run", "link_text"),
            ("/// @code{.cpp}", "@code", "keyword"),
            ("/// @code{.cpp}", ".cpp", "attribute"),
            ("/// int ans = 42;", "int", "type"),
            ("/// int ans = 42;", "42", "number"),
            ("/// @endcode", "@endcode", "keyword"),
            ("/// return 7;", "return", "keyword"),
            ("/// return 7;", "7", "number"),
            ("\\brief Block", "\\brief", "keyword"),
            ("@retval nullptr", "@retval", "keyword"),
            ("@retval nullptr", "nullptr", "constant"),
            ("@param ptr", "ptr", "variable.parameter"),
            ("///< @brief Inline", "@brief", "keyword"),
            ("///< @brief Inline", "member", "text.code.span.doc"),
        ] {
            assert!(
                has_capture_after(&hl, source, anchor, needle, capture),
                "missing {capture} for {needle} after {anchor}"
            );
        }

        // Plain comments must NOT get doc markup captures; `///` prefix must stay `comment`.
        let plain_brief = source.find("// plain @brief").unwrap() + "// plain ".len();
        assert!(
            hl.styles(&(plain_brief..plain_brief + 6), &CaptureMatch("keyword"))
                .iter()
                .all(|(_, s)| s.color.is_none())
        );
        let prefix_pos = source.find("/// @brief").unwrap();
        assert!(
            hl.styles(&(prefix_pos..prefix_pos + 3), &CaptureMatch("comment"))
                .iter()
                .any(|(r, s)| r.start <= prefix_pos
                    && r.end >= prefix_pos + 3
                    && s.color.is_some())
        );
        let block_plain_param =
            source.find("/* plain block @param").unwrap() + "/* plain block ".len();
        assert!(
            hl.styles(
                &(block_plain_param..block_plain_param + 6),
                &CaptureMatch("keyword")
            )
            .iter()
            .all(|(_, s)| s.color.is_none())
        );
    }

    #[test]
    fn rust_doc_comments_and_fences_highlight() {
        let source = r#"
//// plain banner `not_code`
//! Module doc with [`Vec::push`] and `inline`.
/// # Examples
/// ```rust,no_run
/// let x = 1;
/// ```
fn demo() {}
"#;
        let mut hl = SyntaxHighlighter::new("rust");
        assert!(hl.update(None, &Rope::from(source), None));

        assert!(has_capture_at(&hl, source, "Vec::push", 0, "link_text"));
        assert!(has_capture_at(
            &hl,
            source,
            "inline",
            0,
            "text.code.span.doc"
        ));
        assert!(has_capture_at(&hl, source, "Examples", 0, "title.markdown"));
        assert!(has_capture_at(&hl, source, "rust,no_run", 0, "attribute"));
        let let_pos = source.find("let x = 1").unwrap();
        assert!(
            hl.styles(&(let_pos..let_pos + 3), &CaptureMatch("keyword"))
                .iter()
                .any(|(r, s)| r.start <= let_pos && r.end >= let_pos + 3 && s.color.is_some())
        );

        let not_code = source.find("not_code").unwrap();
        assert!(
            hl.styles(
                &(not_code..not_code + 8),
                &CaptureMatch("text.code.span.doc")
            )
            .iter()
            .all(|(_, s)| s.color.is_none())
        );
    }

    #[test]
    fn jsdoc_and_tsdoc_highlight_and_guard_false_positives() {
        let source = r#"
/**
 * Contact user@example.com for $5 or $10 and snake_case_var.
 * @template T
 * @param {string} [name="ok"] The `name` param {@link helper}
 * @returns {Promise<void>}
 * ```ts
 * const n: number = 1;
 * ```
 */
function f(name) {}
"#;
        let mut hl = SyntaxHighlighter::new("typescript");
        assert!(hl.update(None, &Rope::from(source), None));

        assert!(has_capture_at(&hl, source, "@template", 0, "keyword"));
        assert!(has_capture_at(&hl, source, "@param", 0, "keyword"));
        assert!(has_capture_at(&hl, source, "string", 0, "type"));
        assert!(has_capture_at(&hl, source, "name", 0, "variable.parameter"));
        assert!(has_capture_at(&hl, source, "@link", 0, "keyword"));
        assert!(has_capture_at(&hl, source, "helper", 0, "link_text"));
        assert!(has_capture_at(&hl, source, "@returns", 0, "keyword"));
        assert!(has_capture_at(&hl, source, "Promise<void>", 0, "type"));
        assert!(has_capture_at(&hl, source, "const", 0, "keyword"));

        // Email `@example`, `$5`, and `snake_case_var` must not trigger doc markup.
        let email = source.find("example").unwrap();
        assert!(
            hl.styles(&(email..email + 7), &CaptureMatch("keyword"))
                .iter()
                .all(|(_, s)| s.color.is_none())
        );
        let snake = source.find("case").unwrap();
        assert!(
            hl.styles(&(snake..snake + 4), &CaptureMatch("emphasis"))
                .iter()
                .all(|(_, s)| s.color.is_none())
        );
    }

    #[test]
    fn incremental_edit_shifts_untouched_doc_blocks_and_handles_utf8() {
        let source = "/// 第一行 `code1` 🚀\nint a;\n\n/// 第二行 `code2` α\nint b;\n";
        let mut hl = SyntaxHighlighter::new("cpp");
        let rope = Rope::from(source);
        assert!(hl.update(None, &rope, None));

        // Insert `x` on line 1 (`int ax;`), which is before the second doc block.
        let edit_pos = source.find("a;").unwrap();
        let mut edited_str = source.to_string();
        edited_str.insert(edit_pos, 'x');
        let edit = InputEdit {
            start_byte: edit_pos,
            old_end_byte: edit_pos,
            new_end_byte: edit_pos + 1,
            start_position: Point::new(1, 4),
            old_end_position: Point::new(1, 4),
            new_end_position: Point::new(1, 5),
        };
        let edited_rope = Rope::from(edited_str.as_str());
        hl.edit_tree(Some(edit), &edited_rope);
        assert!(has_capture_at(
            &hl,
            &edited_str,
            "code1",
            0,
            "text.code.span.doc"
        ));
        assert!(has_capture_at(
            &hl,
            &edited_str,
            "code2",
            0,
            "text.code.span.doc"
        ));
    }

    #[test]
    fn extract_lean_doc_block_floors_scan_limit_on_char_boundary() {
        // Place a 3-byte UTF-8 character straddling `MAX_DOC_BYTES`.
        let mut source = String::from("/-- ");
        source.push_str(&"a".repeat(MAX_DOC_BYTES - source.len() - 1));
        source.push('∀');
        source.push_str(" -/\n");

        let rope = Rope::from(source.as_str());
        assert!(!rope.is_char_boundary(MAX_DOC_BYTES));

        let block = extract_lean_doc_block(&rope, 0);
        assert_eq!(block.byte_range.start, 0);
        assert_eq!(block.byte_range.end, MAX_DOC_BYTES - 1);
        assert!(rope.is_char_boundary(block.byte_range.end));
    }

    #[test]
    fn mismatched_backticks_with_utf8_links_do_not_panic() {
        let source = "/// [```中文`]\n/// [```中文`](https://example.com)\nfn f() {}\n";
        let mut hl = SyntaxHighlighter::new("rust");
        let rope = Rope::from(source);
        assert!(hl.update(None, &rope, None));
    }
}

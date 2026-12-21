use std::{collections::HashSet, ops::Range};

use gpui_component::text::MarkdownExtensions;
use markdown::{
    mdast::{Math, Node, Paragraph},
    unist::{Point, Position},
};

use super::visit;

/// Rewrites standard LaTeX delimiters (`\[ ... \]` for display math and
/// `\( ... \)` for inline math) into `Node::Math` / `Node::InlineMath` while
/// preserving exact byte offsets against the original `source`.
///
/// The replacement bytes (`$$`) have the exact same 2-byte width as `\[`, `\]`,
/// `\(`, and `\)`, so line numbers, columns, and byte offsets remain identical
/// without any offset remapping.
pub(super) fn recover(source: &str, root: &Node, parser: &MarkdownExtensions) -> Option<Node> {
    if !source.contains("\\[") && !source.contains("\\(") {
        return None;
    }

    let protected = collect_protected_ranges(root, source);
    let block_protected = collect_block_protected_ranges(root);
    let (augmented, display_spans) = rewrite_delimiters(source, &protected, &block_protected)?;

    let mut reparsed = parser.parse_mdast(&augmented).ok()?;

    if !display_spans.is_empty() {
        promote_display_math(&mut reparsed, &display_spans);
    }

    // Preserve the existing table pipe repair when reparsing a document that
    // also contains tight single-dollar math inside a table cell.
    Some(super::table_math::recover_body_rows(
        &augmented, reparsed, parser,
    ))
}

fn collect_protected_ranges(root: &Node, source: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    visit_protected(root, source, &mut ranges);
    ranges.sort_unstable_by_key(|range| (range.start, range.end));
    merge_ranges(ranges)
}

fn visit_protected(node: &Node, source: &str, ranges: &mut Vec<Range<usize>>) {
    let Some(pos) = node.position() else {
        return;
    };
    let range = pos.start.offset..pos.end.offset;
    match node {
        Node::Code(_)
        | Node::InlineCode(_)
        | Node::Html(_)
        | Node::Math(_)
        | Node::InlineMath(_)
        | Node::Yaml(_)
        | Node::Toml(_)
        | Node::Definition(_)
        | Node::Image(_)
        | Node::ImageReference(_) => {
            ranges.push(range);
        }
        Node::Link(link) => {
            // Protect the `(url "title")` suffix while still allowing `\( ... \)`
            // inside link label text.
            if let Some(last_child) = link.children.last()
                && let Some(child_pos) = last_child.position()
                && child_pos.end.offset < range.end
            {
                ranges.push(child_pos.end.offset..range.end);
            } else if link.children.is_empty() && range.start < range.end {
                ranges.push(range);
            }
            for child in &link.children {
                visit_protected(child, source, ranges);
            }
        }
        _ => {
            if let Some(children) = node.children() {
                for child in children {
                    visit_protected(child, source, ranges);
                }
            }
        }
    }
}

fn collect_block_protected_ranges(root: &Node) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    visit(root, &mut |node| {
        if matches!(
            node,
            Node::Code(_) | Node::Math(_) | Node::Yaml(_) | Node::Toml(_) | Node::Definition(_)
        ) && let Some(pos) = node.position()
        {
            ranges.push(pos.start.offset..pos.end.offset);
        }
    });
    ranges.sort_unstable_by_key(|range| (range.start, range.end));
    merge_ranges(ranges)
}

fn merge_ranges(ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges {
        if let Some(last) = merged.last_mut()
            && range.start <= last.end
        {
            last.end = last.end.max(range.end);
        } else {
            merged.push(range);
        }
    }
    merged
}

fn range_containing(ranges: &[Range<usize>], offset: usize) -> Option<&Range<usize>> {
    let idx = ranges.partition_point(|range| range.end <= offset);
    ranges.get(idx).filter(|range| range.contains(&offset))
}

fn has_range_between(ranges: &[Range<usize>], start: usize, end: usize) -> bool {
    let idx = ranges.partition_point(|range| range.end <= start);
    ranges.get(idx).is_some_and(|range| range.start < end)
}

fn is_unescaped(bytes: &[u8], offset: usize) -> bool {
    let backslashes = bytes[..offset]
        .iter()
        .rev()
        .take_while(|&&byte| byte == b'\\')
        .count();
    backslashes % 2 == 0
}

/// Counts leading blockquote markers (`>`) on the line containing `offset` and
/// returns `(blockquote_depth, only_prefix_before_offset)`.
fn line_prefix_info(bytes: &[u8], offset: usize) -> (usize, bool) {
    let line_start = bytes[..offset]
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |idx| idx + 1);
    let mut depth = 0;
    for &byte in &bytes[line_start..offset] {
        match byte {
            b' ' | b'\t' => {}
            b'>' => depth += 1,
            _ => return (depth, false),
        }
    }
    (depth, true)
}

fn is_only_trailing_line_whitespace(bytes: &[u8], offset: usize) -> bool {
    for &byte in &bytes[offset..] {
        match byte {
            b'\n' | b'\r' => return true,
            b' ' | b'\t' => {}
            _ => return false,
        }
    }
    true
}

fn find_display_close(
    bytes: &[u8],
    start: usize,
    open_depth: usize,
    protected: &[Range<usize>],
    block_protected: &[Range<usize>],
) -> Option<usize> {
    let mut i = start;
    while i + 1 < bytes.len() {
        if let Some(range) = range_containing(protected, i) {
            i = range.end;
            continue;
        }
        if bytes[i] == b'\\' && bytes[i + 1] == b']' && is_unescaped(bytes, i) {
            let (close_depth, _) = line_prefix_info(bytes, i);
            if close_depth == open_depth
                && is_only_trailing_line_whitespace(bytes, i + 2)
                && !has_range_between(block_protected, start, i)
            {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn find_inline_close(
    bytes: &[u8],
    start: usize,
    open_depth: usize,
    protected: &[Range<usize>],
    block_protected: &[Range<usize>],
) -> Option<usize> {
    let mut i = start;
    while i + 1 < bytes.len() {
        if let Some(range) = range_containing(protected, i) {
            // Do not span inline math across a block-level protected node.
            if has_range_between(block_protected, start, range.end) {
                return None;
            }
            i = range.end;
            continue;
        }
        if bytes[i] == b'\n' {
            // Abort on blank lines (paragraph boundaries) or blockquote depth changes.
            let mut next = i + 1;
            let mut next_depth = 0;
            while next < bytes.len() {
                match bytes[next] {
                    b' ' | b'\t' | b'\r' => next += 1,
                    b'>' => {
                        next_depth += 1;
                        next += 1;
                    }
                    b'\n' => return None,
                    _ => break,
                }
            }
            if next_depth != open_depth {
                return None;
            }
        }
        if bytes[i] == b'\\'
            && bytes[i + 1] == b')'
            && is_unescaped(bytes, i)
            && !has_range_between(block_protected, start, i)
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn has_non_whitespace_formula_content(bytes: &[u8], start: usize, end: usize) -> bool {
    bytes[start..end]
        .iter()
        .any(|&b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b'>'))
}

fn is_single_line_or_non_flow_display(bytes: &[u8], open_after: usize) -> bool {
    for &byte in &bytes[open_after..] {
        match byte {
            b' ' | b'\t' => {}
            b'\n' | b'\r' => return false,
            _ => return true,
        }
    }
    false
}

fn is_inline_opener_safe_for_math_text(bytes: &[u8], open_after: usize) -> bool {
    // If `\(` were followed immediately by a newline, rewriting it to `$$`
    // could trigger `math_flow` instead of inline math.
    for &byte in &bytes[open_after..] {
        match byte {
            b' ' | b'\t' => {}
            b'\n' | b'\r' => return false,
            _ => return true,
        }
    }
    false
}

fn rewrite_delimiters(
    source: &str,
    protected: &[Range<usize>],
    block_protected: &[Range<usize>],
) -> Option<(String, HashSet<Range<usize>>)> {
    let bytes = source.as_bytes();
    let mut output = bytes.to_vec();
    let mut display_spans = HashSet::new();
    let mut changed = false;

    let mut i = 0;
    while i + 1 < bytes.len() {
        if let Some(range) = range_containing(protected, i) {
            i = range.end;
            continue;
        }
        if bytes[i] == b'\\' && is_unescaped(bytes, i) {
            match bytes[i + 1] {
                b'[' => {
                    let (open_depth, at_line_start) = line_prefix_info(bytes, i);
                    if at_line_start
                        && let Some(close) =
                            find_display_close(bytes, i + 2, open_depth, protected, block_protected)
                        && has_non_whitespace_formula_content(bytes, i + 2, close)
                    {
                        output[i] = b'$';
                        output[i + 1] = b'$';
                        output[close] = b'$';
                        output[close + 1] = b'$';
                        if is_single_line_or_non_flow_display(bytes, i + 2) {
                            display_spans.insert(i..close + 2);
                        }
                        changed = true;
                        i = close + 2;
                        continue;
                    }
                }
                b'(' if is_inline_opener_safe_for_math_text(bytes, i + 2) => {
                    let (open_depth, _) = line_prefix_info(bytes, i);
                    if let Some(close) =
                        find_inline_close(bytes, i + 2, open_depth, protected, block_protected)
                        && has_non_whitespace_formula_content(bytes, i + 2, close)
                    {
                        output[i] = b'$';
                        output[i + 1] = b'$';
                        output[close] = b'$';
                        output[close + 1] = b'$';
                        changed = true;
                        i = close + 2;
                        continue;
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }

    if !changed {
        return None;
    }

    Some((
        String::from_utf8(output).expect("only ASCII delimiter bytes are replaced"),
        display_spans,
    ))
}

fn promote_display_math(node: &mut Node, display_spans: &HashSet<Range<usize>>) {
    match node {
        Node::Root(root) => {
            root.children =
                split_container_children(std::mem::take(&mut root.children), display_spans);
        }
        Node::Blockquote(quote) => {
            quote.children =
                split_container_children(std::mem::take(&mut quote.children), display_spans);
        }
        Node::ListItem(item) => {
            item.children =
                split_container_children(std::mem::take(&mut item.children), display_spans);
        }
        _ => {
            if let Some(children) = node.children_mut() {
                for child in children {
                    promote_display_math(child, display_spans);
                }
            }
        }
    }
}

fn split_container_children(
    children: Vec<Node>,
    display_spans: &HashSet<Range<usize>>,
) -> Vec<Node> {
    let mut output = Vec::with_capacity(children.len());
    for mut child in children {
        if let Node::Paragraph(paragraph) = child {
            output.extend(split_paragraph(paragraph, display_spans));
        } else {
            promote_display_math(&mut child, display_spans);
            output.push(child);
        }
    }
    output
}

fn split_paragraph(mut paragraph: Paragraph, display_spans: &HashSet<Range<usize>>) -> Vec<Node> {
    let has_promoted = paragraph.children.iter().any(|child| {
        matches!(child, Node::InlineMath(math) if math.position.as_ref().is_some_and(|pos| {
            display_spans.contains(&(pos.start.offset..pos.end.offset))
        }))
    });
    if !has_promoted {
        return vec![Node::Paragraph(paragraph)];
    }

    let mut blocks = Vec::new();
    let mut current: Vec<Node> = Vec::new();
    let mut after_display = false;

    for mut child in paragraph.children.drain(..) {
        if let Node::InlineMath(math) = &child
            && let Some(pos) = math.position.clone()
            && display_spans.contains(&(pos.start.offset..pos.end.offset))
        {
            trim_trailing_line_break(&mut current);
            if let Some(block) = build_paragraph(std::mem::take(&mut current)) {
                blocks.push(block);
            }
            blocks.push(Node::Math(Math {
                value: math.value.trim().to_owned(),
                meta: None,
                position: Some(pos),
            }));
            after_display = true;
            continue;
        }

        if after_display {
            trim_leading_line_break(&mut child);
            after_display = false;
            if is_empty_text(&child) {
                continue;
            }
        }
        current.push(child);
    }

    if let Some(block) = build_paragraph(current) {
        blocks.push(block);
    }
    blocks
}

fn is_empty_text(node: &Node) -> bool {
    matches!(node, Node::Text(text) if text.value.is_empty())
}

fn trim_trailing_line_break(children: &mut Vec<Node>) {
    if let Some(Node::Text(text)) = children.last_mut() {
        let orig_len = text.value.len();
        let trimmed = text.value.trim_end_matches([' ', '\t']);
        let trimmed = trimmed
            .strip_suffix("\r\n")
            .or_else(|| trimmed.strip_suffix('\n'))
            .unwrap_or(trimmed);
        let removed = orig_len - trimmed.len();
        if removed > 0 {
            let had_newline = text.value[trimmed.len()..].contains('\n');
            text.value.truncate(trimmed.len());
            if let Some(pos) = &mut text.position {
                pos.end.offset -= removed;
                if had_newline {
                    // Best-effort column update when a trailing newline is removed.
                    let last_line_len = text.value.rsplit('\n').next().map_or(0, str::len);
                    pos.end.line = pos.end.line.saturating_sub(1);
                    pos.end.column = last_line_len + 1;
                } else {
                    pos.end.column = pos.end.column.saturating_sub(removed);
                }
            }
        }
        if text.value.is_empty() {
            children.pop();
        }
    }
}

fn trim_leading_line_break(node: &mut Node) {
    if let Node::Text(text) = node {
        let orig_len = text.value.len();
        let trimmed = text.value.trim_start_matches([' ', '\t']);
        let trimmed = trimmed
            .strip_prefix("\r\n")
            .or_else(|| trimmed.strip_prefix('\n'))
            .unwrap_or(trimmed);
        let removed = orig_len - trimmed.len();
        if removed > 0 {
            let had_newline = text.value[..removed].contains('\n');
            text.value = trimmed.to_owned();
            if let Some(pos) = &mut text.position {
                pos.start.offset += removed;
                if had_newline {
                    pos.start.line += 1;
                    pos.start.column = 1;
                } else {
                    pos.start.column += removed;
                }
            }
        }
    }
}

fn build_paragraph(children: Vec<Node>) -> Option<Node> {
    if children.is_empty()
        || children
            .iter()
            .all(|node| matches!(node, Node::Text(text) if text.value.trim().is_empty()))
    {
        return None;
    }
    let start = children
        .first()
        .and_then(|node| node.position().map(|pos| pos.start.clone()))?;
    let end = children
        .last()
        .and_then(|node| node.position().map(|pos| pos.end.clone()))?;
    Some(Node::Paragraph(Paragraph {
        children,
        position: Some(Position {
            start: Point { ..start },
            end: Point { ..end },
        }),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docs::markdown_alerts;

    fn parse(source: &str) -> Node {
        let parser = markdown_alerts::parser();
        let root = parser.parse_mdast(source).unwrap();
        recover(source, &root, parser).unwrap_or(root)
    }

    #[test]
    fn parses_multiline_and_singleline_display_math() {
        let source = "Before\n\\[\nx = \\frac{-b \\pm \\sqrt{b^2 - 4ac}}{2a}\n\\]\nAfter";
        let root = parse(source);
        let children = root.children().unwrap();
        assert_eq!(children.len(), 3, "{children:#?}");
        assert!(matches!(&children[0], Node::Paragraph(_)));
        let Node::Math(math) = &children[1] else {
            panic!("expected Node::Math, got {:?}", children[1]);
        };
        assert_eq!(math.value, r"x = \frac{-b \pm \sqrt{b^2 - 4ac}}{2a}");
        let pos = math.position.as_ref().unwrap();
        assert_eq!(
            &source[pos.start.offset..pos.end.offset],
            "\\[\nx = \\frac{-b \\pm \\sqrt{b^2 - 4ac}}{2a}\n\\]"
        );
        assert!(matches!(&children[2], Node::Paragraph(_)));

        let single = "Intro\n\\[ E = mc^2 \\]\nOutro";
        let root = parse(single);
        let children = root.children().unwrap();
        assert_eq!(children.len(), 3, "{children:#?}");
        let Node::Math(math) = &children[1] else {
            panic!("expected Node::Math, got {:?}", children[1]);
        };
        assert_eq!(math.value, "E = mc^2");
        let pos = math.position.as_ref().unwrap();
        assert_eq!(&single[pos.start.offset..pos.end.offset], r"\[ E = mc^2 \]");
        let Node::Paragraph(intro) = &children[0] else {
            panic!("expected intro paragraph");
        };
        let intro_pos = intro.position.as_ref().unwrap();
        assert_eq!(
            &single[intro_pos.start.offset..intro_pos.end.offset],
            "Intro"
        );
        let Node::Paragraph(outro) = &children[2] else {
            panic!("expected outro paragraph");
        };
        let outro_pos = outro.position.as_ref().unwrap();
        assert_eq!(
            &single[outro_pos.start.offset..outro_pos.end.offset],
            "Outro"
        );
    }

    #[test]
    fn parses_inline_latex_math_with_underscores_and_backslashes() {
        let source = r"When \(a_i + b_i \neq 0\), we have \(x = \frac{1}{2}\).";
        let root = parse(source);
        let mut formulas = Vec::new();
        visit(&root, &mut |node| {
            if let Node::InlineMath(math) = node {
                let pos = math.position.as_ref().unwrap();
                formulas.push((
                    math.value.clone(),
                    source[pos.start.offset..pos.end.offset].to_owned(),
                ));
            }
        });
        assert_eq!(
            formulas,
            vec![
                (
                    r"a_i + b_i \neq 0".to_owned(),
                    r"\(a_i + b_i \neq 0\)".to_owned()
                ),
                (
                    r"x = \frac{1}{2}".to_owned(),
                    r"\(x = \frac{1}{2}\)".to_owned()
                ),
            ]
        );
    }

    #[test]
    fn skips_code_escaped_brackets_and_unmatched_delimiters() {
        for source in [
            "Use \\[x\\] in prose.",
            "```latex\n\\[\nx = 1\n\\]\n```",
            "Inline code `\\(a + b\\)` and `\\[c\\]`.",
            "> \\[!CAUTION]\n> Escaped marker",
            "| \\[x\\] | escaped |",
            "\\[\n   \n\\]",
            "\\(   \\)",
            "\\\\[a = 1\\\\]",
        ] {
            let root = parse(source);
            let mut math_nodes = 0;
            visit(&root, &mut |node| {
                if matches!(node, Node::Math(_) | Node::InlineMath(_)) {
                    math_nodes += 1;
                }
            });
            assert_eq!(math_nodes, 0, "unexpected math in {source:?}: {root:#?}");
        }
    }

    #[test]
    fn handles_consecutive_display_blocks_and_matrices() {
        let source = "\\[\na = 1\n\\]\n\\[\nb = 2\n\\]\n\\[ \\begin{pmatrix} a & b \\\\ c & d \\end{pmatrix} \\]\n\\[ x = 1 \\]\n\\[ y = 2 \\]";
        let root = parse(source);
        let mut display = Vec::new();
        visit(&root, &mut |node| {
            if let Node::Math(math) = node {
                display.push(math.value.clone());
            }
        });
        assert_eq!(
            display,
            vec![
                "a = 1",
                "b = 2",
                r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}",
                "x = 1",
                "y = 2",
            ]
        );
    }

    #[test]
    fn handles_blockquotes_list_items_and_table_cells() {
        let source = "> Note:\n> \\[\n> a = 1\n> \\]\n> and \\(b = 2\\).\n\n- Item:\n  \\[\n  c = 3\n  \\]\n\n| Formula | Value |\n| --- | --- |\n| \\(x^2\\) | 4 |\n";
        let root = parse(source);
        let mut display = Vec::new();
        let mut inline = Vec::new();
        visit(&root, &mut |node| match node {
            Node::Math(math) => display.push(math.value.clone()),
            Node::InlineMath(math) => inline.push(math.value.clone()),
            _ => {}
        });
        assert_eq!(display, vec!["a = 1", "c = 3"]);
        assert_eq!(inline, vec!["b = 2", "x^2"]);
    }

    #[test]
    fn preserves_utf8_offsets_and_table_math_recovery() {
        let source = "说明：\n\\[ E = mc^2 \\]\n其中 \\(m\\) 为质量。\n\n| A | B |\n| --- | --- |\n| $O(|x|)$ | \\(y_1\\) |\n";
        let root = parse(source);
        let children = root.children().unwrap();
        let Node::Paragraph(intro) = &children[0] else {
            panic!("expected intro paragraph");
        };
        let intro_pos = intro.position.as_ref().unwrap();
        assert_eq!(
            &source[intro_pos.start.offset..intro_pos.end.offset],
            "说明："
        );
        let Node::Math(math) = &children[1] else {
            panic!("expected Node::Math");
        };
        assert_eq!(math.value, "E = mc^2");
        let math_pos = math.position.as_ref().unwrap();
        assert_eq!(
            &source[math_pos.start.offset..math_pos.end.offset],
            r"\[ E = mc^2 \]"
        );
        let Node::Paragraph(outro) = &children[2] else {
            panic!("expected outro paragraph");
        };
        let outro_pos = outro.position.as_ref().unwrap();
        assert_eq!(
            &source[outro_pos.start.offset..outro_pos.end.offset],
            r"其中 \(m\) 为质量。"
        );
        let mut inline = Vec::new();
        visit(&root, &mut |node| {
            if let Node::InlineMath(math) = node {
                inline.push(math.value.clone());
            }
        });
        assert_eq!(inline, vec!["m", "O(|x|)", "y_1"]);
    }
}

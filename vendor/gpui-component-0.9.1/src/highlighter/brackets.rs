use std::ops::Range;

use ropey::Rope;
use tree_sitter::{InputEdit, Node, Tree};

use super::highlighter::HighlightItem;

pub(crate) const BRACKET_CAPTURE_NAMES: [&str; 4] = [
    "bracket.depth0",
    "bracket.depth1",
    "bracket.depth2",
    "bracket.depth3",
];
pub(crate) const BRACKET_UNMATCHED_CAPTURE: &str = "bracket.unmatched";

const UNMATCHED_DEPTH: u8 = u8::MAX;
const UNMATCHED_PARTNER: u32 = u32::MAX;
const MAX_BRACKET_SCAN_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BracketToken {
    pub offset: u32,
    pub partner: u32,
    pub depth: u8,
}

pub(crate) fn supports_rainbow_brackets(language: &str) -> bool {
    !language.is_empty()
        && !language.eq_ignore_ascii_case("text")
        && !language.eq_ignore_ascii_case("plaintext")
        && !language.eq_ignore_ascii_case("markdown")
        && !language.eq_ignore_ascii_case("markdown_inline")
        && !language.eq_ignore_ascii_case("diff")
        && !language.eq_ignore_ascii_case("ignore")
}

#[inline]
pub(crate) fn is_bracket_byte(byte: u8) -> bool {
    matches!(byte, b'(' | b')' | b'[' | b']' | b'{' | b'}')
}

#[inline]
pub(crate) fn bracket_capture_name(depth: u8) -> &'static str {
    BRACKET_CAPTURE_NAMES
        .get(depth as usize)
        .copied()
        .unwrap_or(BRACKET_UNMATCHED_CAPTURE)
}

fn is_comment_kind(kind: &str) -> bool {
    kind.contains("comment")
}

fn is_non_interpolated_literal_kind(kind: &str) -> bool {
    kind.contains("char_literal")
        || kind.contains("character_literal")
        || kind.contains("rune_literal")
        || kind == "character"
        || kind.contains("regex")
}

fn is_string_container_kind(kind: &str) -> bool {
    kind.contains("string") || kind == "heredoc_body"
}

fn is_interpolation_kind(kind: &str) -> bool {
    kind.contains("interpolation")
        || kind == "template_substitution"
        || kind == "command_substitution"
        || kind == "expansion"
}

fn is_string_leaf_kind(kind: &str) -> bool {
    kind.contains("string_fragment") || kind.contains("string_content") || kind == "escape_sequence"
}

fn push_children_reverse<'a>(stack: &mut Vec<(Node<'a>, bool)>, node: Node<'a>, in_excluded: bool) {
    let count = node.child_count();
    let mut cursor = node.walk();
    let start = stack.len();
    for child in node.children(&mut cursor) {
        stack.push((child, in_excluded));
    }
    if count > 1 && stack.len() > start + 1 {
        stack[start..].reverse();
    }
}

pub(crate) fn collect_tree_excluded_ranges(
    tree: &Tree,
    language: &str,
    out: &mut Vec<Range<usize>>,
) {
    let is_markup = matches!(language, "html" | "xml" | "vue");
    let mut stack = vec![(tree.root_node(), false)];

    while let Some((node, in_excluded)) = stack.pop() {
        let kind = node.kind();
        if is_comment_kind(kind) || is_non_interpolated_literal_kind(kind) {
            out.push(node.byte_range());
            continue;
        }
        if is_markup && node.is_named() && kind == "text" {
            out.push(node.byte_range());
            continue;
        }
        if in_excluded {
            if is_interpolation_kind(kind) {
                push_children_reverse(&mut stack, node, false);
            } else if node.child_count() == 0 || is_string_leaf_kind(kind) {
                out.push(node.byte_range());
            } else {
                push_children_reverse(&mut stack, node, true);
            }
        } else if is_string_container_kind(kind) {
            if node.child_count() == 0 {
                out.push(node.byte_range());
            } else {
                push_children_reverse(&mut stack, node, true);
            }
        } else {
            push_children_reverse(&mut stack, node, false);
        }
    }
}

pub(crate) fn collect_external_excluded_ranges(
    captures: &[HighlightItem],
    out: &mut Vec<Range<usize>>,
) {
    for capture in captures {
        let name = capture.name.as_ref();
        if name.starts_with("comment") || name.starts_with("string") || name == "escape" {
            out.push(capture.range.clone());
        }
    }
}

fn merge_excluded_ranges(excluded: &mut Vec<Range<usize>>) {
    excluded.retain(|range| !range.is_empty());
    if excluded.len() <= 1 {
        return;
    }
    excluded.sort_unstable_by(|a, b| a.start.cmp(&b.start).then_with(|| a.end.cmp(&b.end)));
    let mut write = 0usize;
    for read in 1..excluded.len() {
        if excluded[read].start <= excluded[write].end {
            excluded[write].end = excluded[write].end.max(excluded[read].end);
        } else {
            write += 1;
            excluded[write] = excluded[read].clone();
        }
    }
    excluded.truncate(write + 1);
}

pub(crate) fn scan_brackets(
    text: &Rope,
    excluded: &mut Vec<Range<usize>>,
    cancelled: &dyn Fn() -> bool,
) -> Option<Vec<BracketToken>> {
    if text.len() > MAX_BRACKET_SCAN_BYTES || text.len() > u32::MAX as usize {
        return Some(Vec::new());
    }
    merge_excluded_ranges(excluded);

    let mut chunk_start = 0usize;
    let mut excl_idx = 0usize;
    let mut stack: Vec<(u8, u32, usize)> = Vec::new();
    let mut tokens: Vec<BracketToken> = Vec::new();

    for (chunk_num, chunk) in text.chunks().enumerate() {
        if chunk_num & 31 == 0 && cancelled() {
            return None;
        }
        let bytes = chunk.as_bytes();
        let chunk_end = chunk_start + bytes.len();
        let mut pos = chunk_start;
        while pos < chunk_end {
            while excl_idx < excluded.len() && excluded[excl_idx].end <= pos {
                excl_idx += 1;
            }
            if excl_idx < excluded.len() && excluded[excl_idx].start <= pos {
                pos = excluded[excl_idx].end.min(chunk_end);
                continue;
            }
            let scan_end = if excl_idx < excluded.len() {
                excluded[excl_idx].start.min(chunk_end)
            } else {
                chunk_end
            };
            let slice = &bytes[pos - chunk_start..scan_end - chunk_start];
            for (rel, &byte) in slice.iter().enumerate() {
                if !is_bracket_byte(byte) {
                    continue;
                }
                let offset = (pos + rel) as u32;
                match byte {
                    b'(' | b'[' | b'{' => {
                        let depth = (stack.len() % BRACKET_CAPTURE_NAMES.len()) as u8;
                        let idx = tokens.len();
                        tokens.push(BracketToken {
                            offset,
                            partner: UNMATCHED_PARTNER,
                            depth,
                        });
                        stack.push((byte, offset, idx));
                    }
                    b')' | b']' | b'}' => {
                        let expected = match byte {
                            b')' => b'(',
                            b']' => b'[',
                            b'}' => b'{',
                            _ => unreachable!(),
                        };
                        if let Some(pos_in_stack) =
                            stack.iter().rposition(|&(open, _, _)| open == expected)
                        {
                            for (_, _, unclosed_idx) in stack.drain(pos_in_stack + 1..) {
                                tokens[unclosed_idx].depth = UNMATCHED_DEPTH;
                                tokens[unclosed_idx].partner = UNMATCHED_PARTNER;
                            }
                            let (_, open_offset, open_idx) =
                                stack.pop().expect("matched bracket exists in stack");
                            let depth = tokens[open_idx].depth;
                            tokens[open_idx].partner = offset;
                            tokens.push(BracketToken {
                                offset,
                                partner: open_offset,
                                depth,
                            });
                        } else {
                            tokens.push(BracketToken {
                                offset,
                                partner: UNMATCHED_PARTNER,
                                depth: UNMATCHED_DEPTH,
                            });
                        }
                    }
                    _ => unreachable!(),
                }
            }
            pos = scan_end;
        }
        chunk_start = chunk_end;
    }

    for (_, _, unclosed_idx) in stack {
        tokens[unclosed_idx].depth = UNMATCHED_DEPTH;
        tokens[unclosed_idx].partner = UNMATCHED_PARTNER;
    }

    Some(tokens)
}

pub(crate) fn edit_brackets(brackets: &mut Vec<BracketToken>, edit: Option<&InputEdit>) {
    let Some(edit) = edit else {
        brackets.clear();
        return;
    };
    let old_start = edit.start_byte;
    let old_end = edit.old_end_byte;
    let shift = edit.new_end_byte as isize - edit.old_end_byte as isize;
    let shift_offset = |offset: usize| -> Option<u32> {
        offset
            .checked_add_signed(shift)
            .and_then(|value| u32::try_from(value).ok())
    };

    brackets.retain_mut(|token| {
        let offset = token.offset as usize;
        if old_start <= offset && offset < old_end {
            return false;
        }
        if offset >= old_end {
            let Some(shifted) = shift_offset(offset) else {
                return false;
            };
            token.offset = shifted;
        }
        if token.partner != UNMATCHED_PARTNER {
            let partner = token.partner as usize;
            if old_start <= partner && partner < old_end {
                token.partner = UNMATCHED_PARTNER;
            } else if partner >= old_end {
                token.partner = shift_offset(partner).unwrap_or(UNMATCHED_PARTNER);
            }
        }
        true
    });
}

pub(crate) fn matching_bracket_pair(
    brackets: &[BracketToken],
    text: &Rope,
    offset: usize,
    check_before: bool,
) -> Option<(Range<usize>, Range<usize>, &'static str)> {
    let lookup = |pos: usize| -> Option<(Range<usize>, Range<usize>, &'static str)> {
        let idx = brackets
            .binary_search_by_key(&pos, |token| token.offset as usize)
            .ok()?;
        let token = brackets[idx];
        if token.partner == UNMATCHED_PARTNER {
            return None;
        }
        let a = token.offset as usize;
        let b = token.partner as usize;
        if a < text.len()
            && b < text.len()
            && is_bracket_byte(text.byte(a))
            && is_bracket_byte(text.byte(b))
        {
            Some((a..a + 1, b..b + 1, bracket_capture_name(token.depth)))
        } else {
            None
        }
    };

    lookup(offset).or_else(|| {
        (check_before && offset > 0)
            .then(|| lookup(offset - 1))
            .flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::highlighter::SyntaxHighlighter;

    #[test]
    fn scans_four_color_cycle_and_partner_offsets() {
        let src = "([{({})}])";
        let rope = Rope::from_str(src);
        let mut excluded = Vec::new();
        let tokens = scan_brackets(&rope, &mut excluded, &|| false).unwrap();
        let summary: Vec<(usize, u32, u8)> = tokens
            .iter()
            .map(|t| (t.offset as usize, t.partner, t.depth))
            .collect();
        assert_eq!(
            summary,
            vec![
                (0, 9, 0),
                (1, 8, 1),
                (2, 7, 2),
                (3, 6, 3),
                (4, 5, 0),
                (5, 4, 0),
                (6, 3, 3),
                (7, 2, 2),
                (8, 1, 1),
                (9, 0, 0),
            ]
        );
    }

    #[test]
    fn recovers_from_mismatched_and_unclosed_brackets() {
        let src = "{ foo(bar } { a]b }";
        let rope = Rope::from_str(src);
        let mut excluded = Vec::new();
        let tokens = scan_brackets(&rope, &mut excluded, &|| false).unwrap();

        // Outer `{}` at 0..10 and 12..18 still pair cleanly; `(` at 5 and `]` at 15 are unmatched.
        let by_offset = |off: usize| tokens.iter().find(|t| t.offset as usize == off).copied();
        assert_eq!(by_offset(0).unwrap().partner, 10);
        assert_eq!(by_offset(0).unwrap().depth, 0);
        assert_eq!(by_offset(5).unwrap().depth, UNMATCHED_DEPTH);
        assert_eq!(by_offset(5).unwrap().partner, UNMATCHED_PARTNER);
        assert_eq!(by_offset(10).unwrap().partner, 0);
        assert_eq!(by_offset(10).unwrap().depth, 0);
        assert_eq!(by_offset(12).unwrap().partner, 18);
        assert_eq!(by_offset(12).unwrap().depth, 0);
        assert_eq!(by_offset(15).unwrap().depth, UNMATCHED_DEPTH);
        assert_eq!(by_offset(18).unwrap().partner, 12);
    }

    #[test]
    fn edit_brackets_shifts_offsets_and_clears_broken_partners() {
        let src = "fn a() { (x) }";
        let rope = Rope::from_str(src);
        let mut tokens = scan_brackets(&rope, &mut Vec::new(), &|| false).unwrap();
        // Delete `(` at byte 9..10.
        let edit = InputEdit {
            start_byte: 9,
            old_end_byte: 10,
            new_end_byte: 9,
            start_position: tree_sitter::Point::new(0, 9),
            old_end_position: tree_sitter::Point::new(0, 10),
            new_end_position: tree_sitter::Point::new(0, 9),
        };
        edit_brackets(&mut tokens, Some(&edit));
        assert!(tokens.iter().all(|t| t.offset != 9 || t.depth == 1));
        // `)` shifted from 11 -> 10 and lost its partner; `}` shifted from 13 -> 12 and still pairs with 7.
        let close_paren = tokens.iter().find(|t| t.offset == 10).unwrap();
        assert_eq!(close_paren.partner, UNMATCHED_PARTNER);
        let close_brace = tokens.iter().find(|t| t.offset == 12).unwrap();
        assert_eq!(close_brace.partner, 7);
    }

    #[test]
    fn matching_bracket_pair_respects_check_before_and_adjacent_brackets() {
        let src = "((a))";
        let rope = Rope::from_str(src);
        let tokens = scan_brackets(&rope, &mut Vec::new(), &|| false).unwrap();
        // At index 1 (second `(`): always matches 1 <-> 3, even when check_before is true.
        assert_eq!(
            matching_bracket_pair(&tokens, &rope, 1, true),
            Some((1..2, 3..4, "bracket.depth1"))
        );
        assert_eq!(
            matching_bracket_pair(&tokens, &rope, 1, false),
            Some((1..2, 3..4, "bracket.depth1"))
        );
        // At index 2 (`a`): check_before = true matches preceding `(` at 1 <-> 3; false returns None.
        assert_eq!(
            matching_bracket_pair(&tokens, &rope, 2, true),
            Some((1..2, 3..4, "bracket.depth1"))
        );
        assert_eq!(matching_bracket_pair(&tokens, &rope, 2, false), None);
        // At EOF (5): check_before = true matches preceding `)` at 4 <-> 0.
        assert_eq!(
            matching_bracket_pair(&tokens, &rope, 5, true),
            Some((4..5, 0..1, "bracket.depth0"))
        );
        assert_eq!(matching_bracket_pair(&tokens, &rope, 5, false), None);
    }

    #[test]
    fn external_captures_exclude_strings_and_comments() {
        let src = r#"fn f() { /* ( */ let s = "["; }"#;
        let rope = Rope::from_str(src);
        let captures = vec![
            HighlightItem::new(9..16, "comment"),
            HighlightItem::new(25..28, "string"),
        ];
        let mut excluded = Vec::new();
        collect_external_excluded_ranges(&captures, &mut excluded);
        let tokens = scan_brackets(&rope, &mut excluded, &|| false).unwrap();
        let offsets: Vec<usize> = tokens.iter().map(|t| t.offset as usize).collect();
        assert_eq!(offsets, vec![4, 5, 7, 30]);
    }

    #[cfg(feature = "tree-sitter-rust")]
    #[test]
    fn rust_skips_strings_raw_strings_chars_and_comments() {
        let src = r##"fn main() { let c = '('; let s = "(["; let r = r#"("#; /* { */ // ]
}"##;
        let rope = Rope::from_str(src);
        let mut hl = SyntaxHighlighter::new("rust").with_bracket_colorization(true);
        hl.update(None, &rope, None);
        let captures = hl.capture_names(&rope);
        let bracket_offsets: Vec<(usize, &str)> = captures
            .iter()
            .filter(|(_, name)| name.starts_with("bracket."))
            .map(|(r, name)| (r.start, name.as_ref()))
            .collect();
        assert_eq!(
            bracket_offsets,
            vec![
                (7, "bracket.depth0"),
                (8, "bracket.depth0"),
                (10, "bracket.depth0"),
                (src.len() - 1, "bracket.depth0"),
            ]
        );
    }

    #[cfg(feature = "tree-sitter-javascript")]
    #[test]
    fn javascript_colors_template_interpolations_and_skips_regex_and_strings() {
        let src = "const s = `a ${foo(bar)} )`; const re = /\\(/;";
        let rope = Rope::from_str(src);
        let mut hl = SyntaxHighlighter::new("javascript").with_bracket_colorization(true);
        hl.update(None, &rope, None);
        let interp_open = src.find("${").unwrap() + 1;
        let call_open = src.find('(').unwrap();
        let call_close = src.find(')').unwrap();
        let interp_close = src.find('}').unwrap();
        assert_eq!(
            hl.matching_bracket_pair(call_open, false),
            Some((
                call_open..call_open + 1,
                call_close..call_close + 1,
                "bracket.depth1"
            ))
        );
        assert_eq!(
            hl.matching_bracket_pair(interp_open, false),
            Some((
                interp_open..interp_open + 1,
                interp_close..interp_close + 1,
                "bracket.depth0"
            ))
        );
        // Trailing `)` in template literal text and `\(` in regex must be excluded.
        let text_paren = src.find(" )`").unwrap() + 1;
        let regex_paren = src.find("/\\(").unwrap() + 2;
        let pairs: Vec<_> = hl.brackets.iter().map(|t| t.offset as usize).collect();
        assert!(!pairs.contains(&text_paren));
        assert!(!pairs.contains(&regex_paren));
    }

    #[cfg(feature = "tree-sitter-python")]
    #[test]
    fn python_colors_f_string_interpolations() {
        let src = "x = f\"({items[0]})\"";
        let rope = Rope::from_str(src);
        let mut hl = SyntaxHighlighter::new("python").with_bracket_colorization(true);
        hl.update(None, &rope, None);
        let offsets: Vec<(usize, u8)> = hl
            .brackets
            .iter()
            .map(|t| (t.offset as usize, t.depth))
            .collect();
        let open_brace = src.find('{').unwrap();
        let open_bracket = src.find('[').unwrap();
        let close_bracket = src.find(']').unwrap();
        let close_brace = src.find('}').unwrap();
        assert_eq!(
            offsets,
            vec![
                (open_brace, 0),
                (open_bracket, 1),
                (close_bracket, 1),
                (close_brace, 0),
            ]
        );
    }

    #[cfg(feature = "tree-sitter-html")]
    #[test]
    fn html_skips_prose_text_brackets() {
        let src = "<script>fn(a[0])</script><p>prose (not code)</p>";
        let rope = Rope::from_str(src);
        let mut hl = SyntaxHighlighter::new("html").with_bracket_colorization(true);
        hl.update(None, &rope, None);
        let offsets: Vec<usize> = hl.brackets.iter().map(|t| t.offset as usize).collect();
        let prose_open = src.find("(not").unwrap();
        assert!(!offsets.contains(&prose_open));
        assert!(offsets.contains(&src.find("(a").unwrap()));
    }

    #[cfg(feature = "tree-sitter-markdown")]
    #[test]
    fn markdown_and_plain_text_never_enable_brackets() {
        for lang in ["markdown", "markdown_inline", "text", "plaintext", ""] {
            let mut hl = SyntaxHighlighter::new(lang).with_bracket_colorization(true);
            let rope = Rope::from_str("```rust\nfn main() {}\n```\n(a)");
            hl.update(None, &rope, None);
            assert!(
                hl.brackets.is_empty(),
                "language {lang:?} must not color brackets"
            );
            assert_eq!(hl.matching_bracket_pair(15, true), None);
        }
    }
}

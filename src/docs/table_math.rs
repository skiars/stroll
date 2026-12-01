use std::{collections::HashMap, ops::Range};

use gpui_component::text::MarkdownExtensions;
use markdown::mdast::{Node, TableRow};

use super::visit;

struct RowRepair {
    columns: usize,
    preceding_escapes: usize,
    escapes: Vec<usize>,
}

pub(super) fn recover_body_rows(source: &str, mut root: Node, parser: &MarkdownExtensions) -> Node {
    if !source.contains('$') {
        return root;
    }

    let mut repairs = HashMap::new();
    let mut augmented = String::new();
    let mut copied = 0;
    visit(&root, &mut |node| {
        let Node::Table(table) = node else { return };
        let columns = table.align.len();
        for row in table.children.iter().skip(1) {
            let Node::TableRow(row) = row else { continue };
            let Some(position) = &row.position else {
                continue;
            };
            let pipes = split_math_pipes(source, row, columns);
            if pipes.is_empty() {
                continue;
            }

            let preceding_escapes = augmented.len() - copied;
            let mut escapes = Vec::with_capacity(pipes.len());
            for pipe in pipes {
                augmented.push_str(&source[copied..pipe]);
                escapes.push(augmented.len());
                augmented.push('\\');
                copied = pipe;
            }
            repairs.insert(
                position.start.offset + preceding_escapes,
                RowRepair {
                    columns,
                    preceding_escapes,
                    escapes,
                },
            );
        }
    });
    if repairs.is_empty() {
        return root;
    }
    augmented.push_str(&source[copied..]);

    // Reparse with the document's definitions in scope, then transplant only verified rows.
    let Ok(reparsed) = parser.parse_mdast(&augmented) else {
        return root;
    };
    let mut replacements = HashMap::new();
    visit(&reparsed, &mut |node| {
        let Node::TableRow(row) = node else { return };
        let Some(position) = &row.position else {
            return;
        };
        let Some(repair) = repairs.get(&position.start.offset) else {
            return;
        };
        if row.children.len() != repair.columns {
            return;
        }
        let math = inline_math_ranges(node, &augmented);
        if repair.escapes.iter().all(|offset| in_math(&math, *offset)) {
            let mut replacement = node.clone();
            restore_positions(&mut replacement, repair);
            replacements.insert(
                position.start.offset - repair.preceding_escapes,
                replacement,
            );
        }
    });
    replace_rows(&mut root, &mut replacements);
    root
}

fn split_math_pipes(source: &str, row: &TableRow, columns: usize) -> Vec<usize> {
    let Some(excess) = row.children.len().checked_sub(columns).filter(|n| *n > 0) else {
        return Vec::new();
    };
    let Some(position) = &row.position else {
        return Vec::new();
    };
    let start = position.start.offset;
    let line = &source[start..position.end.offset];
    if !line.contains('$') {
        return Vec::new();
    }

    // Give the inline parser the whole row as a paragraph so it can see across
    // the misplaced cell boundaries and still recognize code and escaped dollars.
    let probe = format!("x {line}");
    let mut options = markdown::ParseOptions::gfm();
    options.constructs.math_text = true;
    let Ok(root) = markdown::to_mdast(&probe, &options) else {
        return Vec::new();
    };
    let math = inline_math_ranges(&root, &probe);
    let pipes: Vec<_> = row
        .children
        .iter()
        .skip(1)
        .filter_map(|cell| Some(cell.position()?.start.offset))
        .filter(|pipe| source.as_bytes()[*pipe] == b'|' && in_math(&math, pipe - start + 2))
        .collect();
    if pipes.len() == excess {
        pipes
    } else {
        Vec::new()
    }
}

fn inline_math_ranges(node: &Node, source: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    visit(node, &mut |node| {
        let Node::InlineMath(math) = node else { return };
        let Some(position) = &math.position else {
            return;
        };
        let range = position.start.offset..position.end.offset;
        let raw = &source[range.clone()];
        // Tight single-dollar delimiters keep adjacent prices from matching
        // across a real column boundary.
        if let Some(inner) = raw
            .strip_prefix('$')
            .and_then(|text| text.strip_suffix('$'))
            && !inner.starts_with(['$', ' ', '\t'])
            && !inner.ends_with(['$', ' ', '\t'])
            && !source
                .as_bytes()
                .get(range.end)
                .is_some_and(u8::is_ascii_digit)
        {
            ranges.push(range);
        }
    });
    ranges
}

fn in_math(ranges: &[Range<usize>], offset: usize) -> bool {
    let index = ranges.partition_point(|range| range.end <= offset);
    ranges
        .get(index)
        .is_some_and(|range| range.contains(&offset))
}

fn restore_positions(node: &mut Node, repair: &RowRepair) {
    if let Some(position) = node.position_mut() {
        for point in [&mut position.start, &mut position.end] {
            let count = repair
                .escapes
                .partition_point(|offset| *offset < point.offset);
            point.offset -= repair.preceding_escapes + count;
            point.column -= count;
        }
    }
    if let Some(children) = node.children_mut() {
        for child in children {
            restore_positions(child, repair);
        }
    }
}

fn replace_rows(node: &mut Node, replacements: &mut HashMap<usize, Node>) {
    if let Node::TableRow(row) = node {
        if let Some(position) = &row.position
            && let Some(replacement) = replacements.remove(&position.start.offset)
            && replacement.position() == row.position.as_ref()
        {
            *node = replacement;
        }
    } else if let Some(children) = node.children_mut() {
        for child in children {
            replace_rows(child, replacements);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docs::{markdown_alerts, parse_markdown};

    #[test]
    fn repairs_report_rows_and_preserves_source_positions() {
        let fixture = include_str!("../../tests/fixtures/markdown-table-math.md");
        let source = fixture.replace('\n', "\r\n");
        let root = parse_markdown(&source).unwrap();
        let tables = root.children().unwrap();

        for (node, columns, formula_column, raw_formula) in [
            (&tables[0], 4, 3, r"$O(|\Delta| \log N)$"),
            (&tables[1], 5, 3, r"$O(|\Delta|\log N)$"),
        ] {
            let cells = node.children().unwrap()[1].children().unwrap();
            assert_eq!(cells.len(), columns);
            let formula = cells[formula_column]
                .children()
                .unwrap()
                .iter()
                .find(|node| matches!(node, Node::InlineMath(math) if math.value == raw_formula.trim_matches('$')))
                .unwrap();
            let position = formula.position().unwrap();
            let offset = source.find(raw_formula).unwrap();
            let line_start = source[..offset].rfind('\n').unwrap() + 1;
            assert_eq!(
                position.start.line,
                source[..offset].matches('\n').count() + 1
            );
            assert_eq!(position.start.column, offset - line_start + 1);
            assert_eq!(position.start.offset, offset);
            assert_eq!(position.end.offset, offset + raw_formula.len());
            assert_eq!(
                position.end.column,
                position.start.column + raw_formula.len()
            );
        }
        let last_cell = &tables[1].children().unwrap()[1].children().unwrap()[4];
        assert_eq!(last_cell.to_string(), "PASS");
        let position = last_cell.children().unwrap()[0].position().unwrap();
        assert_eq!(&source[position.start.offset..position.end.offset], "PASS");
    }

    #[test]
    fn preserves_rows_without_a_clear_math_repair() {
        for row in [
            "| $5|$10 | tail |",
            "| `$x|y$` | tail |",
            r"| `a\|b` | $O(\|x\|)$ |",
            r"| a\|b | tail |",
            r"| \$x|y\$ | tail |",
            "| $O(|x|)$ | tail | extra |",
            "| $O(|x|)$ | tail | $x|y |",
            "| $x | tail |",
        ] {
            let source = format!("| Header | Tail |\n| --- | --- |\n{row}\n");
            let original = markdown_alerts::parser().parse_mdast(&source).unwrap();
            assert_eq!(parse_markdown(&source).unwrap(), original, "{row}");
        }
    }

    #[test]
    fn keeps_document_link_references_in_repaired_rows() {
        let source = "> A | B\n> --- | ---\n> [Guide][ref] $O(|x|)$ | Tail\n\n[ref]: ./guide.md\n";
        let root = parse_markdown(source).unwrap();
        let row = &root.children().unwrap()[0].children().unwrap()[0]
            .children()
            .unwrap()[1];
        let cells = row.children().unwrap();
        let first = cells[0].children().unwrap();
        assert_eq!(cells.len(), 2);
        assert!(matches!(first[0], Node::LinkReference(_)));
        assert!(matches!(&first[2], Node::InlineMath(math) if math.value == "O(|x|)"));
        assert_eq!(cells[1].to_string(), "Tail");
    }
}

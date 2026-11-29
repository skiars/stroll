use std::sync::LazyLock;

use gpui::SharedString;
use regex::Regex;
use unicode_normalization::UnicodeNormalization as _;

use super::{Heading, Node, visit};

pub(super) fn assign(ast: &Node, headings: &mut [Heading]) {
    if headings.is_empty() || has_manual_heading(ast) {
        return;
    }

    let has_title =
        headings[0].depth == 1 && headings.iter().filter(|heading| heading.depth == 1).count() == 1;
    let mut sections = Vec::<Section>::new();
    let mut roots = 0;
    for heading in &mut headings[usize::from(has_title)..] {
        // Skipped Markdown levels do not create phantom ancestors.
        while sections
            .last()
            .is_some_and(|parent| parent.depth >= heading.depth)
        {
            sections.pop();
        }
        let number: SharedString = if let Some(parent) = sections.last_mut() {
            parent.children += 1;
            format!("{}.{}", parent.number, parent.children).into()
        } else {
            roots += 1;
            roots.to_string().into()
        };
        heading.number = Some(number.clone());
        sections.push(Section {
            depth: heading.depth,
            number,
            children: 0,
        });
    }
}

struct Section {
    depth: u8,
    number: SharedString,
    children: usize,
}

fn has_manual_heading(node: &Node) -> bool {
    if matches!(node, Node::Heading(_)) {
        let mut text = String::new();
        visit(node, &mut |inline| match inline {
            Node::Text(node) => text.push_str(&node.value),
            Node::InlineCode(node) => text.push_str(&node.value),
            Node::Image(node) => text.push_str(&node.alt),
            Node::ImageReference(node) => text.push_str(&node.alt),
            _ => {}
        });
        return has_manual_number(&text);
    }
    node.children()
        .is_some_and(|children| children.iter().any(has_manual_heading))
}

fn has_manual_number(text: &str) -> bool {
    // Keep the same section label patterns as the Web reader.
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| {
        let chinese = "一二三四五六七八九十百千万零〇两";
        Regex::new(&format!(
            r"(?x)^(?:
                [0-9]+(?:\.[0-9]+)*\.(?:\s+\S|\p{{L}})
                | [0-9]+(?:\.[0-9]+)*[)、:：]\s*\S
                | [0-9]+(?:\.[0-9]+)+(?:$|\s|\p{{Script=Han}})
                | [0-9]{{1,3}}\s+\S
                | [{chinese}]+[、.):：]\s*\S
                | 第\s*[0-9{chinese}]+\s*[章节篇部卷回]
                | \(\s*(?:[0-9]+(?:\.[0-9]+)*|[{chinese}]+|(?i-u:[ivxlcdm]+|[a-z]))\s*\)\s*\S
                | (?i:[ivxlcdm]+|[a-z])[.)、](?:\s+\S|\p{{Script=Han}})
                | (?i-u:chapter|section|part|appendix)\s+(?:[0-9]+(?:\.[0-9]+)*|(?i-u:[ivxlcdm]+|[a-z]))(?-u:\b)
            )"
        ))
        .expect("valid section label patterns")
    });

    let text = text.trim();
    let mut chars = text.chars();
    // Compatibility normalization turns circled digits into ordinary digits.
    (matches!(chars.next(), Some('①'..='⑳' | '❶'..='❿')) && !chars.as_str().trim().is_empty())
        || NUMBER.is_match(&text.nfkc().collect::<String>())
}

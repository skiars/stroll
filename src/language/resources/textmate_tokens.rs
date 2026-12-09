use std::{borrow::Cow, collections::HashMap, ops::Range, sync::Arc};

use gpui::SharedString;
use gpui_base::input::{LineType, Rope};
use gpui_component::highlighter::{TokenizedSource, TokenizerState};

const LINES_PER_BLOCK: usize = 128;
const LINE_TYPE: LineType = LineType::LF_CR;
type Captures = [(Range<usize>, SharedString)];

#[derive(Clone)]
struct Block {
    len: usize,
    end_state: giallo::LineCheckpoint,
    captures: Arc<Captures>,
}

#[derive(Default)]
struct Snapshot {
    text: Rope,
    blocks: Vec<Block>,
}

pub(super) struct Tokenizer {
    pub registry: Arc<giallo::Registry>,
    pub grammar: String,
    pub palette: Arc<HashMap<giallo::Color, SharedString>>,
}

impl Tokenizer {
    pub fn tokenize(
        &self,
        text: &Rope,
        previous: Option<&TokenizerState>,
        cancelled: &dyn Fn() -> bool,
    ) -> Option<TokenizedSource> {
        let empty = Snapshot::default();
        let old = previous
            .and_then(|state| state.downcast_ref::<Snapshot>())
            .unwrap_or(&empty);
        let mut highlighter = self
            .registry
            .line_highlighter(&self.grammar, "stroll")
            .ok()?;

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
        if let Some(block) = blocks.last() {
            highlighter.restore(&block.end_state);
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
            blocks.push(self.parse_block(text, start..end, &mut highlighter, cancelled)?);
            start = end;
        }

        for index in suffix..old.blocks.len() {
            if let Some(previous) = index.checked_sub(1).and_then(|index| old.blocks.get(index))
                && highlighter.checkpoint() == previous.end_state
            {
                // The unchanged suffix receives exactly its previous input state.
                blocks.extend_from_slice(&old.blocks[index..]);
                break;
            }
            let end = start + old.blocks[index].len;
            blocks.push(self.parse_block(text, start..end, &mut highlighter, cancelled)?);
            start = end;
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
        &self,
        text: &Rope,
        range: Range<usize>,
        highlighter: &mut giallo::LineHighlighter<'_>,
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
            for (span, style) in highlighter.highlight_line(content) {
                if let Some(name) = self.palette.get(&style.foreground) {
                    captures.push((offset + span.start..offset + span.end, name.clone()));
                }
            }
            offset += line.len();
        }
        Some(Block {
            len: range.len(),
            end_state: highlighter.checkpoint(),
            captures: captures.into(),
        })
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn textmate_blocks_keep_multiline_state_and_reuse_the_unchanged_suffix() -> anyhow::Result<()> {
        let mut registry = giallo::Registry::default();
        let mut grammar: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/textmate/example.tmLanguage.json"
        ))?;
        grammar["name"] = "example".into();
        registry.add_grammar_from_bytes(grammar.to_string().as_bytes())?;
        registry.add_theme_from_bytes(
            br##"{
            "name":"stroll", "colors":{"editor.foreground":"#000000", "editor.background":"#ffffff"},
            "tokenColors":[{"scope":"comment", "settings":{"foreground":"#000001"}}]
        }"##,
        )?;
        registry.link_grammars();
        let tokenizer = Tokenizer {
            registry: Arc::new(registry),
            grammar: "example".into(),
            palette: Arc::new(HashMap::from([(
                giallo::Color::from_hex("#000001")?,
                "comment".into(),
            )])),
        };
        let padding = format!("{}\r\n", "古".repeat(220));
        let source = format!(
            "/*\r\n{}中间标记\r\n{}*/\r\nlet tail\r\n",
            padding.repeat(460),
            padding.repeat(460)
        );
        assert!(source.len() > 512 * 1024);
        let needle = source.find("中间标记").unwrap();
        let initial = tokenizer
            .tokenize(&Rope::from(source.as_str()), None, &|| false)
            .unwrap();
        let has_comment = |result: &TokenizedSource, offset| {
            result
                .captures
                .iter()
                .any(|(range, name)| range.contains(&offset) && name == "comment")
        };
        assert!(has_comment(&initial, needle));
        assert!(!has_comment(&initial, source.find("let tail").unwrap()));

        let changed = Rope::from(source.replacen("中间标记", "新的标记", 1).as_str());
        let edited = tokenizer
            .tokenize(&changed, Some(&initial.state), &|| false)
            .unwrap();
        assert!(has_comment(&edited, needle));
        let last_block = |result: &TokenizedSource| {
            result
                .state
                .downcast_ref::<Snapshot>()
                .unwrap()
                .blocks
                .last()
                .unwrap()
                .captures
                .clone()
        };
        assert!(Arc::ptr_eq(&last_block(&initial), &last_block(&edited)));

        let changed = Rope::from(source.replacen("/*", "xx", 1).as_str());
        let edited = tokenizer
            .tokenize(&changed, Some(&initial.state), &|| false)
            .unwrap();
        assert!(!has_comment(&edited, needle));
        assert!(
            tokenizer
                .tokenize(&changed, Some(&initial.state), &|| true)
                .is_none()
        );
        Ok(())
    }
}

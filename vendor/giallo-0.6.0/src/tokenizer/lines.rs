use std::ops::Range;

use crate::grammars::{GlobalRuleRef, GrammarId};
use crate::highlight::match_scope_style;
use crate::scope::{EMPTY_SCOPE_LIST, Scope};
use crate::{CompiledTheme, Registry, Style};

use super::{
    Tokenizer,
    stack::{StackFrame, StateStack},
};

/// The grammar state at a line boundary, independent of a session's scope cache.
#[derive(Clone, PartialEq, Eq)]
pub struct LineCheckpoint {
    frames: Vec<CheckpointFrame>,
    first_line: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct CheckpointFrame {
    rule_ref: GlobalRuleRef,
    name_scopes: Vec<Scope>,
    content_scopes: Vec<Scope>,
    end_pattern: Option<String>,
    begin_rule_has_captured_eol: bool,
}

/// Highlights consecutive logical lines while retaining multiline grammar state.
pub struct LineHighlighter<'a> {
    tokenizer: Tokenizer<'a>,
    theme: &'a CompiledTheme,
    stack: Option<StateStack>,
    first_line: bool,
    styles: Vec<Option<Style>>,
}

impl<'a> LineHighlighter<'a> {
    pub(crate) fn new(
        registry: &'a Registry,
        grammar: GrammarId,
        theme: &'a CompiledTheme,
    ) -> Self {
        let mut tokenizer = Tokenizer::new(grammar, registry);
        let stack = Some(tokenizer.initial_stack());
        Self {
            tokenizer,
            theme,
            stack,
            first_line: true,
            styles: Vec::new(),
        }
    }

    /// Saves the state needed to resume at the next line.
    pub fn checkpoint(&self) -> LineCheckpoint {
        let interner = &self.tokenizer.scope_interner;
        LineCheckpoint {
            first_line: self.first_line,
            frames: self
                .stack
                .as_ref()
                .unwrap()
                .frames
                .iter()
                .map(|frame| CheckpointFrame {
                    rule_ref: frame.rule_ref,
                    name_scopes: interner.get_scopes(frame.name_scopes),
                    content_scopes: interner.get_scopes(frame.content_scopes),
                    end_pattern: frame.end_pattern.clone(),
                    begin_rule_has_captured_eol: frame.begin_rule_has_captured_eol,
                })
                .collect(),
        }
    }

    /// Resumes from a checkpoint created with the same registry and grammar.
    pub fn restore(&mut self, checkpoint: &LineCheckpoint) {
        let interner = &mut self.tokenizer.scope_interner;
        self.first_line = checkpoint.first_line;
        self.stack = Some(StateStack {
            frames: checkpoint
                .frames
                .iter()
                .map(|frame| StackFrame {
                    rule_ref: frame.rule_ref,
                    name_scopes: interner.extend(EMPTY_SCOPE_LIST, &frame.name_scopes),
                    content_scopes: interner.extend(EMPTY_SCOPE_LIST, &frame.content_scopes),
                    end_pattern: frame.end_pattern.clone(),
                    end_regex: None,
                    matcher: None,
                    begin_rule_has_captured_eol: frame.begin_rule_has_captured_eol,
                    anchor_position: None,
                    enter_position: None,
                })
                .collect(),
        });
    }

    /// Highlights one line without its newline and returns line-relative UTF-8 ranges.
    pub fn highlight_line(&mut self, line: &str) -> Vec<(Range<usize>, Style)> {
        let (tokens, stack) =
            self.tokenizer
                .tokenize_next_line(self.stack.take().unwrap(), line, self.first_line);
        self.stack = Some(stack);
        self.first_line = false;
        tokens
            .into_iter()
            .map(|token| {
                let style = match_scope_style(
                    self.theme,
                    &self.tokenizer.scope_interner,
                    &mut self.styles,
                    token.scopes,
                );
                (token.span, style)
            })
            .collect()
    }
}

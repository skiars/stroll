use std::{
    collections::HashSet,
    ops::{Deref, Range},
};

use gpui::SharedString;
use ropey::Rope;
use sum_tree::SumTree;

use crate::input::{Position, RopeExt as _};

use super::decorations::adjust_range_for_edit;

pub type DiagnosticRelatedInformation = lsp_types::DiagnosticRelatedInformation;
pub(super) type CodeDescription = lsp_types::CodeDescription;
pub type RelatedInformation = lsp_types::DiagnosticRelatedInformation;
pub type DiagnosticTag = lsp_types::DiagnosticTag;

#[derive(Debug, Eq, PartialEq, Clone, Default)]
pub struct Diagnostic {
    /// The range [`Position`] at which the message applies.
    ///
    /// This is the column, character range within a single line.
    pub range: Range<Position>,

    /// The diagnostic's severity. Can be omitted. If omitted it is up to the
    /// client to interpret diagnostics as error, warning, info or hint.
    pub severity: DiagnosticSeverity,

    /// The diagnostic's code. Can be omitted.
    pub code: Option<SharedString>,

    pub code_description: Option<CodeDescription>,

    /// A human-readable string describing the source of this
    /// diagnostic, e.g. 'typescript' or 'super lint'.
    pub source: Option<SharedString>,

    /// The diagnostic's message.
    pub message: SharedString,

    /// An array of related diagnostic information, e.g. when symbol-names within
    /// a scope collide all definitions can be marked via this property.
    pub related_information: Option<Vec<DiagnosticRelatedInformation>>,

    /// Additional metadata about the diagnostic.
    pub tags: Option<Vec<DiagnosticTag>>,

    /// A data entry field that is preserved between a `textDocument/publishDiagnostics`
    /// notification and `textDocument/codeAction` request.
    ///
    /// @since 3.16.0
    pub data: Option<serde_json::Value>,
}

impl From<lsp_types::Diagnostic> for Diagnostic {
    fn from(value: lsp_types::Diagnostic) -> Self {
        Self {
            range: value.range.start..value.range.end,
            severity: value
                .severity
                .map(Into::into)
                .unwrap_or(DiagnosticSeverity::Info),
            code: value.code.map(|c| match c {
                lsp_types::NumberOrString::Number(n) => SharedString::from(n.to_string()),
                lsp_types::NumberOrString::String(s) => SharedString::from(s),
            }),
            code_description: value.code_description,
            source: value.source.map(|s| s.into()),
            message: value.message.into(),
            related_information: value.related_information,
            tags: value.tags,
            data: value.data,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiagnosticSeverity {
    #[default]
    Hint,
    Error,
    Warning,
    Info,
}

impl From<lsp_types::DiagnosticSeverity> for DiagnosticSeverity {
    fn from(value: lsp_types::DiagnosticSeverity) -> Self {
        match value {
            lsp_types::DiagnosticSeverity::ERROR => Self::Error,
            lsp_types::DiagnosticSeverity::WARNING => Self::Warning,
            lsp_types::DiagnosticSeverity::INFORMATION => Self::Info,
            lsp_types::DiagnosticSeverity::HINT => Self::Hint,
            _ => Self::Info, // Default to Info if unknown
        }
    }
}

impl Diagnostic {
    pub fn new(range: Range<impl Into<Position>>, message: impl Into<SharedString>) -> Self {
        Self {
            range: range.start.into()..range.end.into(),
            message: message.into(),
            ..Default::default()
        }
    }

    pub fn with_severity(mut self, severity: impl Into<DiagnosticSeverity>) -> Self {
        self.severity = severity.into();
        self
    }

    pub fn with_code(mut self, code: impl Into<SharedString>) -> Self {
        self.code = Some(code.into());
        self
    }

    pub fn with_source(mut self, source: impl Into<SharedString>) -> Self {
        self.source = Some(source.into());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DiagnosticEntry {
    /// The byte range of the diagnostic in the rope.
    pub range: Range<usize>,
    pub diagnostic: Diagnostic,
}

// Keep a diagnostic attached to surviving text while the server analyzes the edit.
pub(super) fn adjust_diagnostic_range(
    range: &Range<usize>,
    edited: &Range<usize>,
    inserted_len: usize,
) -> Option<Range<usize>> {
    if range.is_empty() {
        let point = range.start;
        if point < edited.start {
            return Some(range.clone());
        }
        return (point >= edited.end).then(|| {
            let offset = point - edited.len() + inserted_len;
            offset..offset
        });
    }
    if edited.start <= range.start && range.end <= edited.end {
        return None;
    }
    Some(adjust_range_for_edit(range, edited, inserted_len))
}

impl Deref for DiagnosticEntry {
    type Target = Diagnostic;

    fn deref(&self) -> &Self::Target {
        &self.diagnostic
    }
}

#[derive(Debug, Default, Clone)]
pub struct DiagnosticSummary {
    count: usize,
    start: usize,
    end: usize,
}

impl sum_tree::Item for DiagnosticEntry {
    type Summary = DiagnosticSummary;
    fn summary(&self, _cx: &()) -> Self::Summary {
        DiagnosticSummary {
            count: 1,
            start: self.range.start,
            end: self.range.end,
        }
    }
}

impl sum_tree::Summary for DiagnosticSummary {
    type Context<'a> = &'a ();
    fn zero(_: Self::Context<'_>) -> Self {
        DiagnosticSummary {
            count: 0,
            start: usize::MAX,
            end: usize::MIN,
        }
    }

    fn add_summary(&mut self, other: &Self, _: Self::Context<'_>) {
        self.start = self.start.min(other.start);
        self.end = self.end.max(other.end);
        self.count += other.count;
    }
}

#[derive(Debug, Clone)]
pub struct DiagnosticSet {
    text: Rope,
    diagnostics: SumTree<DiagnosticEntry>,
    pub(crate) revision: u64,
}

impl DiagnosticSet {
    pub fn new(text: &Rope) -> Self {
        Self {
            text: text.clone(),
            diagnostics: SumTree::new(&()),
            revision: 0,
        }
    }

    pub fn reset(&mut self, text: &Rope) {
        self.text = text.clone();
        self.clear();
    }

    pub fn equals_lsp(&self, text: &Rope, diagnostics: &[lsp_types::Diagnostic]) -> bool {
        if self.len() != diagnostics.len() {
            return false;
        }
        self.diagnostics
            .iter()
            .zip(diagnostics)
            .all(|(existing, next)| {
                let diagnostic = Diagnostic::from(next.clone());
                let start = text.position_to_offset(&diagnostic.range.start);
                let end = text.position_to_offset(&diagnostic.range.end);
                existing.range == (start..end) && existing.diagnostic == diagnostic
            })
    }

    pub fn contains_all_lsp(&self, text: &Rope, diagnostics: &[lsp_types::Diagnostic]) -> bool {
        diagnostics.iter().all(|next| {
            let diagnostic = Diagnostic::from(next.clone());
            let start = text.position_to_offset(&diagnostic.range.start);
            let end = text.position_to_offset(&diagnostic.range.end);
            self.range(start..end.saturating_add(1))
                .any(|existing| existing.range == (start..end) && existing.diagnostic == diagnostic)
        })
    }

    pub fn retain_lines(&mut self, lines: &HashSet<u32>) -> bool {
        let before = self.len();
        let retained: Vec<_> = self
            .diagnostics
            .iter()
            .filter(|entry| lines.contains(&entry.diagnostic.range.start.line))
            .cloned()
            .collect();
        if retained.len() == before {
            return false;
        }
        self.diagnostics = SumTree::from_iter(retained, &());
        self.revision = self.revision.wrapping_add(1);
        true
    }

    pub(in crate::input) fn adjust_for_edit(
        &mut self,
        text: &Rope,
        edited: &Range<usize>,
        inserted_len: usize,
    ) {
        if self.is_empty() {
            self.text = text.clone();
            return;
        }

        let retained = self.diagnostics.iter().filter_map(|entry| {
            let range = adjust_diagnostic_range(&entry.range, edited, inserted_len)?;
            if entry.range.end <= edited.start && entry.range.start < edited.start {
                return Some(entry.clone());
            }
            let mut entry = entry.clone();
            entry.diagnostic.range =
                text.offset_to_position(range.start)..text.offset_to_position(range.end);
            entry.range = range;
            Some(entry)
        });
        self.diagnostics = SumTree::from_iter(retained, &());
        self.text = text.clone();
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn push(&mut self, diagnostic: impl Into<Diagnostic>) {
        self.revision = self.revision.wrapping_add(1);
        let diagnostic = diagnostic.into();
        let start = self.text.position_to_offset(&diagnostic.range.start);
        let end = self.text.position_to_offset(&diagnostic.range.end);

        self.diagnostics.push(
            DiagnosticEntry {
                range: start..end,
                diagnostic,
            },
            &(),
        );
    }

    pub fn extend<D, I>(&mut self, diagnostics: D)
    where
        D: IntoIterator<Item = I>,
        I: Into<Diagnostic>,
    {
        for diagnostic in diagnostics {
            self.push(diagnostic.into());
        }
    }

    pub fn len(&self) -> usize {
        self.diagnostics.summary().count
    }

    pub fn clear(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.diagnostics = SumTree::new(&());
    }

    pub fn is_empty(&self) -> bool {
        self.diagnostics.is_empty()
    }

    pub fn range(&self, range: Range<usize>) -> impl Iterator<Item = &DiagnosticEntry> {
        self.diagnostics.filter::<_, ()>(&(), move |summary| {
            summary.start < range.end && summary.end >= range.start
        })
    }

    pub fn for_offset(&self, offset: usize) -> Option<&DiagnosticEntry> {
        self.at_offset(offset).next()
    }

    pub(in crate::input) fn at_offset(
        &self,
        offset: usize,
    ) -> impl Iterator<Item = &DiagnosticEntry> {
        self.range(offset..offset.saturating_add(1))
            .filter(move |entry| {
                entry.range.contains(&offset)
                    || (entry.range.is_empty() && entry.range.start == offset)
            })
    }

    #[allow(unused)]
    pub fn iter(&self) -> impl Iterator<Item = &DiagnosticEntry> {
        self.diagnostics.iter()
    }
}

#[cfg(test)]
mod tests {
    use crate::input::Position;

    #[test]
    fn test_diagnostic() {
        use ropey::Rope;

        use super::{Diagnostic, DiagnosticSet, DiagnosticSeverity};

        let text = Rope::from("Hello, 你好warld!\nThis is a test.\nGoodbye, world!");
        let mut diagnostics = DiagnosticSet::new(&text);

        diagnostics.push(
            Diagnostic::new(
                Position::new(0, 7)..Position::new(0, 17),
                "Spelling mistake",
            )
            .with_severity(DiagnosticSeverity::Warning),
        );
        diagnostics.push(
            Diagnostic::new(Position::new(2, 9)..Position::new(2, 14), "Syntax error")
                .with_severity(DiagnosticSeverity::Error),
        );

        assert_eq!(diagnostics.len(), 2);
        let items = diagnostics.iter().collect::<Vec<_>>();

        assert_eq!(items[0].message.as_str(), "Spelling mistake");
        assert_eq!(items[0].range, 7..19);

        assert_eq!(items[1].message.as_str(), "Syntax error");
        assert_eq!(items[1].range, 45..50);

        let items = diagnostics.range(6..48).collect::<Vec<_>>();
        assert_eq!(items.len(), 2);

        let item = diagnostics.for_offset(10).unwrap();
        assert_eq!(item.message.as_str(), "Spelling mistake");

        let item = diagnostics.for_offset(30);
        assert!(item.is_none());

        let item = diagnostics.for_offset(46).unwrap();
        assert_eq!(item.message.as_str(), "Syntax error");

        diagnostics.push(
            Diagnostic::new(Position::new(1, 5)..Position::new(1, 7), "Info message")
                .with_severity(DiagnosticSeverity::Info),
        );
        assert_eq!(diagnostics.len(), 3);

        diagnostics.clear();
        assert_eq!(diagnostics.len(), 0);
    }
}

use crate::input::InputModeKind;
use crate::input::{
    Indent, IndentInline, InputBaseState, Outdent, OutdentInline, RopeExt, cursor::CursorSelection,
    element::TextElement, layout::LastLayout, mode::LayoutMode,
};
use gpui::{
    Bounds, Context, Hsla, Pixels, SharedString, TextRun, TextStyle, Window, point, px, size,
};
use ropey::RopeSlice;

#[derive(Debug, Copy, Clone)]
pub struct TabSize {
    /// Default is 2
    pub tab_size: usize,
    /// Set true to use `\t` as tab indent, default is false
    pub hard_tabs: bool,
}

impl Default for TabSize {
    fn default() -> Self {
        Self {
            tab_size: 2,
            hard_tabs: false,
        }
    }
}

impl TabSize {
    pub(super) fn to_string(&self) -> SharedString {
        if self.hard_tabs {
            "\t".into()
        } else {
            " ".repeat(self.tab_size).into()
        }
    }

    /// Count the indent size of the line in spaces.
    pub fn indent_count(&self, line: &RopeSlice) -> usize {
        let mut count = 0;
        for ch in line.chars() {
            match ch {
                '\t' => {
                    if self.tab_size > 0 {
                        count += self.tab_size - count % self.tab_size;
                    }
                }
                ' ' => count += 1,
                _ => break,
            }
        }
        count
    }
}

impl LayoutMode {
    /// Whether this layout indents blocks.
    ///
    /// Callers gate this on the input being multi-line: indenting a one-line
    /// text field has nothing to indent.
    #[inline]
    pub(super) fn is_indentable(&self) -> bool {
        matches!(
            self,
            LayoutMode::PlainText { .. }
                | LayoutMode::AutoGrow { .. }
                | LayoutMode::CodeEditor { .. }
        )
    }

    #[inline]
    pub(super) fn has_indent_guides(&self) -> bool {
        match self {
            LayoutMode::CodeEditor { indent_guides, .. } => *indent_guides,
            _ => false,
        }
    }

    #[inline]
    pub(super) fn tab_size(&self) -> TabSize {
        match self {
            LayoutMode::PlainText { tab, .. } => *tab,
            LayoutMode::CodeEditor { tab, .. } => *tab,
            _ => TabSize::default(),
        }
    }
}

impl<M: InputModeKind> TextElement<M> {
    /// Measure the indent width in pixels for given column count.
    fn measure_indent_width(&self, style: &TextStyle, column: usize, window: &Window) -> Pixels {
        let font_size = style.font_size.to_pixels(window.rem_size());
        let layout = window.text_system().shape_line(
            SharedString::from(" ".repeat(column)),
            font_size,
            &[TextRun {
                len: column,
                font: style.font(),
                color: Hsla::default(),
                background_color: None,
                strikethrough: None,
                underline: None,
            }],
            None,
        );

        layout.width
    }

    pub(super) fn layout_indent_guides(
        &self,
        state: &InputBaseState<M>,
        bounds: &Bounds<Pixels>,
        last_layout: &LastLayout,
        text_style: &TextStyle,
        window: &mut Window,
    ) -> Vec<Bounds<Pixels>> {
        if !state.is_multi_line() || !state.mode.has_indent_guides() {
            return Vec::new();
        }

        let tab_size = state.mode.tab_size();
        let step = tab_size.tab_size.max(1);
        let indent_width = self.measure_indent_width(text_style, step, window);
        let mut guides = Vec::new();
        let mut previous_count = 0;
        for (ix, &buffer_line) in last_layout.visible_buffer_lines.iter().enumerate() {
            let line = state.text.slice_line(buffer_line);
            if line.len() > 0 {
                previous_count = tab_size.indent_count(&line);
            }
            let y = last_layout.line_top(ix);
            for column in (0..previous_count).step_by(step) {
                let x = last_layout.line_number_width + indent_width * column as f32 / step as f32;
                guides.push(Bounds::new(
                    bounds.origin + point(x - px(0.5), y),
                    size(px(1.), last_layout.line_height),
                ));
            }
        }
        guides
    }
}

/// Indent guides are a code-editor affordance.
impl InputBaseState<crate::input::EditorMode> {
    /// Set whether to show indent guides, default is true.
    #[doc(hidden)]
    pub fn indent_guides(mut self, indent_guides: bool) -> Self {
        if let LayoutMode::CodeEditor {
            indent_guides: l, ..
        } = &mut self.mode
        {
            *l = indent_guides;
        }
        self
    }

    /// Set indent guides at runtime.
    pub fn set_indent_guides(
        &mut self,
        indent_guides: bool,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let LayoutMode::CodeEditor {
            indent_guides: l, ..
        } = &mut self.mode
        {
            *l = indent_guides;
        }
        cx.notify();
    }
}

impl<M: InputModeKind> InputBaseState<M> {
    pub(super) fn indent_inline(
        &mut self,
        action: &IndentInline,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let revision = self.document_revision;
        if (M::CODE_EDITOR
            && self.is_editable()
            && !self.is_composing()
            && M::handle_context_menu_action(self, Box::new(action.clone()), window, cx))
            || M::accept_inline_completion(self, window, cx)
        {
            self.reveal_after_interactive_edit(revision);
            return;
        }
        if self.is_editable()
            && self.is_multi_line()
            && self.mode.is_indentable()
            && self.selections.is_single()
            && self.active_selection().is_empty()
            && self
                .newline_edit_at(self.cursor())
                .is_some_and(|edit| edit.empty_marker.is_some())
        {
            self.indent(true, window, cx);
            return;
        }
        self.indent(false, window, cx);
    }

    pub(super) fn indent_block(&mut self, _: &Indent, window: &mut Window, cx: &mut Context<Self>) {
        self.indent(true, window, cx);
    }

    pub(super) fn outdent_inline(
        &mut self,
        _: &OutdentInline,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.outdent(false, window, cx);
    }

    pub(super) fn outdent_block(
        &mut self,
        _: &Outdent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.outdent(true, window, cx);
    }

    pub(super) fn indent(&mut self, block: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_indent(IndentDirection::Indent, block, window, cx);
    }

    pub(super) fn outdent(&mut self, block: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_indent(IndentDirection::Outdent, block, window, cx);
    }

    /// Apply an indent or outdent across all selections as one batch edit.
    ///
    /// A batch keeps the whole operation a single undo transaction (instead of
    /// one push per line) and restores the correct multi-selection extents on
    /// undo/redo.
    fn apply_indent(
        &mut self,
        direction: IndentDirection,
        block: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_editable() || !self.is_multi_line() || !self.mode.is_indentable() {
            cx.propagate();
            return;
        }

        let has_non_collapsed = self.selections.iter().any(|sel| !sel.is_collapsed());
        let use_block = has_non_collapsed || block;

        let before: Vec<CursorSelection> = self.selections.iter().copied().collect();

        let (edits, new_selections) = if use_block {
            self.compute_block_indent(direction)
        } else {
            self.compute_inline_indent(direction)
        };

        if edits.is_empty() {
            return;
        }

        let revision = self.document_revision;
        self.undo_manager.begin_transaction();
        self.replace_text_in_ranges(&edits, window, cx);
        self.selections.replace_all(new_selections);
        self.selections.merge_overlapping();
        let after: Vec<CursorSelection> = self.selections.iter().copied().collect();
        self.undo_manager.record_selections(before, after);
        self.undo_manager.commit_transaction();

        if self.is_code_editor() {
            self.reveal_after_interactive_edit(revision);
        } else {
            self.scroll_to(self.cursor(), None, cx);
        }
        cx.notify();
    }

    /// Build the per-line edits and resulting selections for a block
    /// indent/outdent across every selection.
    fn compute_block_indent(
        &self,
        direction: IndentDirection,
    ) -> (Vec<(std::ops::Range<usize>, String)>, Vec<CursorSelection>) {
        let mut rows: std::collections::HashSet<usize> = std::collections::HashSet::new();
        for sel in self.selections.iter() {
            let start_row = self.text.offset_to_point(sel.start).row;
            let end_point = self.text.offset_to_point(sel.end);
            let end_row = if !sel.is_empty() && end_point.column == 0 && end_point.row > start_row {
                end_point.row - 1
            } else {
                end_point.row
            };
            for row in start_row..=end_row {
                rows.insert(row);
            }
        }

        let mut rows: Vec<usize> = rows.into_iter().collect();
        rows.sort_unstable();

        let tab = self.mode.tab_size();
        let tab_indent = tab.to_string();
        let skip_empty_lines =
            rows.len() > 1 || self.selections.iter().any(|sel| !sel.is_collapsed());

        let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
        for row in rows {
            match direction {
                IndentDirection::Indent => {
                    let line_start = self.text.line_start_offset(row);
                    if skip_empty_lines && self.line_content_end(row) == line_start {
                        continue;
                    }
                    edits.push((line_start..line_start, tab_indent.to_string()));
                }
                IndentDirection::Outdent => {
                    if let Some(edit) = self.outdent_line_edit(row, tab) {
                        edits.push(edit);
                    }
                }
            }
        }

        let new_selections = self
            .selections
            .iter()
            .map(|sel| {
                let mut selection = *sel;
                selection.start = remap_offset_for_edits(&edits, sel.start);
                selection.end = remap_offset_for_edits(&edits, sel.end);
                selection.column_anchor = None;
                selection
            })
            .collect();

        (edits, new_selections)
    }

    /// Build the per-cursor edits and resulting cursors for a collapsed inline
    /// indent/outdent.
    fn compute_inline_indent(
        &self,
        direction: IndentDirection,
    ) -> (Vec<(std::ops::Range<usize>, String)>, Vec<CursorSelection>) {
        let tab = self.mode.tab_size();
        let tab_size = tab.tab_size.max(1);
        let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();

        match direction {
            IndentDirection::Indent => {
                let mut cursors: Vec<usize> = self
                    .selections
                    .iter()
                    .map(|sel| sel.cursor_offset())
                    .collect();
                cursors.sort_unstable();
                cursors.dedup();
                for cursor in cursors {
                    let text = if tab.hard_tabs {
                        "\t".to_string()
                    } else {
                        let row = self.text.offset_to_point(cursor).row;
                        let line_start = self.text.line_start_offset(row);
                        let col = self.visual_column_at(line_start, cursor, tab_size);
                        " ".repeat(tab_size - (col % tab_size))
                    };
                    edits.push((cursor..cursor, text));
                }
            }
            IndentDirection::Outdent => {
                let mut rows: Vec<usize> = self
                    .selections
                    .iter()
                    .map(|sel| self.text.offset_to_point(sel.cursor_offset()).row)
                    .collect();
                rows.sort_unstable();
                rows.dedup();
                for row in rows {
                    if let Some(edit) = self.outdent_line_edit(row, tab) {
                        edits.push(edit);
                    }
                }
            }
        }

        let new_selections = self
            .selections
            .iter()
            .map(|sel| {
                let new_offset = remap_offset_for_edits(&edits, sel.cursor_offset());
                let mut selection = CursorSelection::new(sel.id, new_offset, new_offset);
                selection.column_anchor = None;
                selection
            })
            .collect();

        (edits, new_selections)
    }

    /// Compute the minimal edit to outdent `row` by one visual tab stop.
    pub(super) fn outdent_line_edit(
        &self,
        row: usize,
        tab: TabSize,
    ) -> Option<(std::ops::Range<usize>, String)> {
        let line_start = self.text.line_start_offset(row);
        let line = self.text.slice_line(row);
        let (cut, ws_len, replacement) = outdent_whitespace_slice(line, tab)?;
        Some((line_start + cut..line_start + ws_len, replacement))
    }

    /// Compute the visual column of `offset` relative to `line_start`.
    fn visual_column_at(&self, line_start: usize, offset: usize, tab_size: usize) -> usize {
        let tab_size = tab_size.max(1);
        let prefix = self.text.slice(line_start..offset);
        let mut col = 0usize;
        if prefix.len() == prefix.len_chars() {
            for ch in prefix.chars() {
                if ch == '\t' {
                    col += tab_size - (col % tab_size);
                } else {
                    col += 1;
                }
            }
        } else {
            use unicode_segmentation::UnicodeSegmentation;
            let text = prefix.to_string();
            for grapheme in text.graphemes(true) {
                if grapheme == "\t" {
                    col += tab_size - (col % tab_size);
                } else {
                    col += 1;
                }
            }
        }
        col
    }
}

/// Compute `(cut_byte_offset, ws_len, replacement)` to outdent leading
/// whitespace in `slice` back by one visual tab stop.
pub(super) fn outdent_whitespace_slice(
    slice: RopeSlice<'_>,
    tab: TabSize,
) -> Option<(usize, usize, String)> {
    let tab_size = tab.tab_size.max(1);
    let mut ws_len = 0usize;
    let mut col = 0usize;
    let mut cols: Vec<usize> = Vec::new();
    for ch in slice.chars() {
        match ch {
            ' ' => {
                col += 1;
                ws_len += 1;
                cols.push(col);
            }
            '\t' => {
                col += tab_size - (col % tab_size);
                ws_len += 1;
                cols.push(col);
            }
            _ => break,
        }
    }
    if col == 0 {
        return None;
    }
    let target_col = ((col - 1) / tab_size) * tab_size;
    let mut cut = ws_len;
    let mut replacement = String::new();
    for i in (0..ws_len).rev() {
        let col_before = if i == 0 { 0 } else { cols[i - 1] };
        cut = i;
        if col_before <= target_col {
            if col_before < target_col {
                replacement = " ".repeat(target_col - col_before);
            }
            break;
        }
    }
    Some((cut, ws_len, replacement))
}

/// Remap a pre-edit byte offset across sorted, disjoint `(range, replacement)`
/// edits, clamping offsets inside replaced/deleted ranges to the end of the
/// replacement.
fn remap_offset_for_edits(edits: &[(std::ops::Range<usize>, String)], offset: usize) -> usize {
    let mut delta = 0isize;
    for (range, replacement) in edits {
        if range.is_empty() {
            if range.start <= offset {
                delta += replacement.len() as isize;
            } else {
                break;
            }
        } else if range.end <= offset {
            delta += replacement.len() as isize - range.len() as isize;
        } else if range.start < offset {
            let new_start = range.start.saturating_add_signed(delta);
            return new_start + replacement.len();
        } else {
            break;
        }
    }
    offset.saturating_add_signed(delta)
}

#[derive(Debug, Copy, Clone, PartialEq)]
enum IndentDirection {
    Indent,
    Outdent,
}

#[cfg(test)]
mod tests {
    use ropey::RopeSlice;

    use super::TabSize;

    #[test]
    fn test_tab_size() {
        let tab = TabSize {
            tab_size: 2,
            hard_tabs: false,
        };
        assert_eq!(tab.to_string(), "  ");
        let tab = TabSize {
            tab_size: 4,
            hard_tabs: false,
        };
        assert_eq!(tab.to_string(), "    ");

        let tab = TabSize {
            tab_size: 2,
            hard_tabs: true,
        };
        assert_eq!(tab.to_string(), "\t");
        let tab = TabSize {
            tab_size: 4,
            hard_tabs: true,
        };
        assert_eq!(tab.to_string(), "\t");
    }

    #[test]
    fn test_tab_size_indent_count() {
        let tab = TabSize {
            tab_size: 4,
            hard_tabs: false,
        };
        assert_eq!(tab.indent_count(&RopeSlice::from("abc")), 0);
        assert_eq!(tab.indent_count(&RopeSlice::from("  abc")), 2);
        assert_eq!(tab.indent_count(&RopeSlice::from("    abc")), 4);
        assert_eq!(tab.indent_count(&RopeSlice::from("\tabc")), 4);
        assert_eq!(tab.indent_count(&RopeSlice::from("  \tabc")), 4);
        assert_eq!(tab.indent_count(&RopeSlice::from(" \t abc  ")), 5);
        assert_eq!(tab.indent_count(&RopeSlice::from(" \t \tabc")), 8);
        assert_eq!(tab.indent_count(&RopeSlice::from("    \tabc")), 8);
        assert_eq!(tab.indent_count(&RopeSlice::from("abc")), 0);
    }

    #[test]
    fn test_outdent_whitespace_slice() {
        use super::outdent_whitespace_slice;

        let tab = TabSize {
            tab_size: 4,
            hard_tabs: false,
        };
        assert_eq!(outdent_whitespace_slice(RopeSlice::from("abc"), tab), None);
        assert_eq!(
            outdent_whitespace_slice(RopeSlice::from("    abc"), tab),
            Some((0, 4, String::new()))
        );
        assert_eq!(
            outdent_whitespace_slice(RopeSlice::from("\tabc"), tab),
            Some((0, 1, String::new()))
        );
        assert_eq!(
            outdent_whitespace_slice(RopeSlice::from("  \tabc"), tab),
            Some((0, 3, String::new()))
        );
        assert_eq!(
            outdent_whitespace_slice(RopeSlice::from("     abc"), tab),
            Some((4, 5, String::new()))
        );
        assert_eq!(
            outdent_whitespace_slice(RopeSlice::from("\t  abc"), tab),
            Some((1, 3, String::new()))
        );
        assert_eq!(
            outdent_whitespace_slice(RopeSlice::from(" \t\tabc"), tab),
            Some((2, 3, String::new()))
        );
    }

    #[test]
    fn test_remap_offset_for_edits() {
        use super::remap_offset_for_edits;

        let edits = vec![(1..1, "   ".to_string()), (4..4, " ".to_string())];
        assert_eq!(remap_offset_for_edits(&edits, 0), 0);
        assert_eq!(remap_offset_for_edits(&edits, 1), 4);
        assert_eq!(remap_offset_for_edits(&edits, 3), 6);
        assert_eq!(remap_offset_for_edits(&edits, 4), 8);
        assert_eq!(remap_offset_for_edits(&edits, 6), 10);

        let outdent_edits = vec![(2..4, String::new()), (10..11, "  ".to_string())];
        assert_eq!(remap_offset_for_edits(&outdent_edits, 1), 1);
        assert_eq!(remap_offset_for_edits(&outdent_edits, 2), 2);
        assert_eq!(remap_offset_for_edits(&outdent_edits, 3), 2);
        assert_eq!(remap_offset_for_edits(&outdent_edits, 4), 2);
        assert_eq!(remap_offset_for_edits(&outdent_edits, 10), 8);
        assert_eq!(remap_offset_for_edits(&outdent_edits, 11), 10);
    }
}

/// Tab size only means something where there is more than one line to indent.
impl<M: crate::input::MultiLineMode> InputBaseState<M> {
    /// Set the tab size for the input.
    #[doc(hidden)]
    pub fn tab_size(mut self, tab: TabSize) -> Self {
        match &mut self.mode {
            LayoutMode::PlainText { tab: t, .. } => *t = tab,
            LayoutMode::CodeEditor { tab: t, .. } => *t = tab,
            _ => {}
        }
        self
    }

    pub fn set_tab_size(&mut self, tab: TabSize, cx: &mut Context<Self>) {
        match &mut self.mode {
            LayoutMode::PlainText { tab: value, .. }
            | LayoutMode::CodeEditor { tab: value, .. } => *value = tab,
            _ => {}
        }
        cx.notify();
    }
}

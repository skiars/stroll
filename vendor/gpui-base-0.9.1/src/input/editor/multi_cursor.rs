use std::{
    collections::{HashSet, VecDeque},
    ops::Range,
};

use gpui::{Context, Pixels, Window};
use sum_tree::Bias;

use crate::input::{
    InputBaseState, InputModeKind, RopeExt as _,
    cursor::{CursorId, CursorSelection},
    selection::TextSelector,
    state::{
        AddCursorAbove, AddCursorBelow, AddCursorsToLineEnds, RedoCursor, SelectAllOccurrences,
        SelectNextOccurrence, SkipNextOccurrence, UndoCursor,
    },
};

pub(crate) const MAX_MULTI_CURSORS: usize = 10_000;
const SELECTION_HISTORY_LIMIT: usize = 64;

#[derive(Clone)]
pub(in crate::input) struct VerticalCursorExtension {
    direction: isize,
    added_steps: Vec<Vec<CursorId>>,
}

#[derive(Clone, Debug)]
pub(in crate::input) enum AltDragMode {
    Char(CursorId, usize),
    Word(CursorId, Range<usize>),
    Line(CursorId, Range<usize>),
}

#[derive(Clone)]
struct SelectionSnapshot {
    selections: Vec<CursorSelection>,
    revision: u64,
    vertical_ext: Option<VerticalCursorExtension>,
    occurrence_whole_word: bool,
}

#[derive(Default)]
pub(in crate::input) struct SelectionHistory {
    undo_stack: VecDeque<SelectionSnapshot>,
    redo_stack: VecDeque<SelectionSnapshot>,
}

impl SelectionHistory {
    pub(in crate::input) fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    fn push(&mut self, snapshot: SelectionSnapshot) {
        self.redo_stack.clear();
        if self.undo_stack.len() == SELECTION_HISTORY_LIMIT {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(snapshot);
    }
}

fn is_identifier_word_char(ch: char) -> bool {
    ch == '_'
        || ch.is_ascii_alphanumeric()
        || matches!(
            ch,
            '\u{00C0}'..='\u{024F}'
                | '\u{0400}'..='\u{04FF}'
                | '\u{1E00}'..='\u{1EFF}'
                | '\u{0300}'..='\u{036F}'
        )
}

fn is_occurrence_word_char(ch: char) -> bool {
    is_identifier_word_char(ch) || ch.is_alphanumeric()
}

fn ranges_overlap(a: &Range<usize>, b: &Range<usize>) -> bool {
    if a.is_empty() && b.is_empty() {
        a.start == b.start
    } else if a.is_empty() {
        a.start >= b.start && a.start < b.end
    } else if b.is_empty() {
        b.start >= a.start && b.start < a.end
    } else {
        a.start < b.end && b.start < a.end
    }
}

impl<M: InputModeKind> InputBaseState<M> {
    #[inline]
    pub(in crate::input) fn supports_multi_cursor(&self) -> bool {
        self.is_code_editor() && !self.modal_editing && !self.masked
    }

    pub(in crate::input) fn reset_multi_cursor_modes(&mut self) {
        self.vertical_cursor_ext = None;
        self.occurrence_whole_word = false;
        self.column_select_anchor = None;
    }

    pub(in crate::input) fn clear_selection_history(&mut self) {
        self.selection_history.clear();
        self.reset_multi_cursor_modes();
    }

    pub(in crate::input) fn push_selection_history(&mut self) {
        if !self.supports_multi_cursor() {
            return;
        }
        let snapshot = SelectionSnapshot {
            selections: self.selections.iter().copied().collect(),
            revision: self.document_revision,
            vertical_ext: self.vertical_cursor_ext.clone(),
            occurrence_whole_word: self.occurrence_whole_word,
        };
        self.selection_history.push(snapshot);
    }

    fn current_selection_snapshot(&self) -> SelectionSnapshot {
        SelectionSnapshot {
            selections: self.selections.iter().copied().collect(),
            revision: self.document_revision,
            vertical_ext: self.vertical_cursor_ext.clone(),
            occurrence_whole_word: self.occurrence_whole_word,
        }
    }

    fn restore_selection_snapshot(&mut self, snapshot: SelectionSnapshot, cx: &mut Context<Self>) {
        let len = self.text.len();
        let restored: Vec<CursorSelection> = snapshot
            .selections
            .into_iter()
            .map(|mut sel| {
                sel.start = self.cursor_boundary(sel.start.min(len), Bias::Left);
                sel.end = self.cursor_boundary(sel.end.min(len), Bias::Left);
                if sel.start == sel.end {
                    sel.reversed = false;
                }
                sel
            })
            .collect();
        self.modal_head = None;
        self.modal_block = None;
        self.cursor_line_end_affinity = false;
        self.find_generated_selection = None;
        self.selected_word_range = None;
        self.selections.replace_all(restored);
        self.selections.merge_overlapping();
        self.vertical_cursor_ext = snapshot.vertical_ext;
        self.occurrence_whole_word = snapshot.occurrence_whole_word;
        self.column_select_anchor = None;
        let reveal_offset = self.selections.newest().cursor_offset();
        self.scroll_to(reveal_offset, None, cx);
        self.pause_blink_cursor(cx);
        cx.notify();
    }

    pub(in crate::input) fn add_cursor_above(
        &mut self,
        _: &AddCursorAbove,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.add_cursor_vertical(-1, cx);
    }

    pub(in crate::input) fn add_cursor_below(
        &mut self,
        _: &AddCursorBelow,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.add_cursor_vertical(1, cx);
    }

    /// Add a new cursor one display line above (`move_lines < 0`) or below each
    /// existing cursor, preserving the column (Zed-style: pressing the opposite
    /// direction shrinks back one step at a time until returning to the anchor).
    fn add_cursor_vertical(&mut self, move_lines: isize, cx: &mut Context<Self>) {
        if !self.supports_multi_cursor() {
            return;
        }

        self.pause_blink_cursor(cx);
        self.undo_manager.break_transaction_coalescing();
        self.occurrence_whole_word = false;
        self.column_select_anchor = None;

        // Zed-style shrink when reversing vertical cursor extension direction.
        if self
            .vertical_cursor_ext
            .as_ref()
            .is_some_and(|ext| ext.direction == -move_lines && !ext.added_steps.is_empty())
        {
            self.push_selection_history();
            let step_ids = self
                .vertical_cursor_ext
                .as_mut()
                .and_then(|ext| ext.added_steps.pop());
            if let Some(step_ids) = step_ids {
                self.selections.remove_ids(&step_ids);
            }
            if self
                .vertical_cursor_ext
                .as_ref()
                .is_some_and(|ext| ext.added_steps.is_empty())
            {
                self.vertical_cursor_ext = None;
            }
            let reveal_offset = self.selections.newest().cursor_offset();
            self.scroll_to(reveal_offset, None, cx);
            cx.notify();
            return;
        }

        let sources: Vec<(usize, Option<(Pixels, usize)>, bool)> = self
            .selections
            .iter()
            .map(|sel| {
                (
                    sel.cursor_offset(),
                    sel.column_anchor,
                    self.line_end_affinity_for(sel),
                )
            })
            .collect();
        let mut offsets: HashSet<usize> = sources.iter().map(|(offset, _, _)| *offset).collect();
        let mut pending_adds: Vec<CursorSelection> = Vec::new();
        let mut step_ids: Vec<CursorId> = Vec::new();
        let mut newest_offset: Option<usize> = None;

        for (offset, anchor, line_end_affinity) in sources {
            if self.selections.len() + pending_adds.len() >= MAX_MULTI_CURSORS {
                break;
            }
            let anchor = anchor.or_else(|| self.preferred_column_for(offset));
            let (target, _) = self.vertical_target(offset, anchor, line_end_affinity, move_lines);
            if target == offset || offsets.contains(&target) {
                continue;
            }
            offsets.insert(target);
            let id = self.selections.generate_id();
            let mut cursor = CursorSelection::new(id, target, target);
            cursor.column_anchor = anchor;
            pending_adds.push(cursor);
            step_ids.push(id);
            newest_offset = Some(target);
        }

        if pending_adds.is_empty() {
            return;
        }

        self.push_selection_history();
        for cursor in pending_adds {
            self.selections.add(cursor);
        }
        match &mut self.vertical_cursor_ext {
            Some(ext) if ext.direction == move_lines => {
                ext.added_steps.push(step_ids);
            }
            _ => {
                self.vertical_cursor_ext = Some(VerticalCursorExtension {
                    direction: move_lines,
                    added_steps: vec![step_ids],
                });
            }
        }

        if let Some(newest) = newest_offset {
            self.scroll_to(newest, None, cx);
        }
        cx.notify();
    }

    /// Add an additional collapsed cursor at `offset`.
    ///
    /// Rejected when `offset` lands inside an existing selection or exactly on
    /// an existing cursor.
    #[cfg(test)]
    pub(in crate::input) fn add_cursor_at(&mut self, offset: usize, cx: &mut Context<Self>) {
        if !self.supports_multi_cursor() {
            return;
        }

        for sel in self.selections.iter() {
            if sel.contains(offset) {
                return;
            }
            if sel.is_collapsed() && sel.cursor_offset() == offset {
                return;
            }
        }

        self.push_selection_history();
        self.reset_multi_cursor_modes();
        self.undo_manager.break_transaction_coalescing();
        let id = self.selections.generate_id();
        let mut selection = CursorSelection::new(id, offset, offset);
        selection.column_anchor = self.preferred_column_for(offset);
        self.selections.add(selection);
        cx.notify();
    }

    pub(in crate::input) fn select_next_occurrence(
        &mut self,
        _: &SelectNextOccurrence,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.supports_multi_cursor() {
            return;
        }

        self.pause_blink_cursor(cx);
        self.undo_manager.break_transaction_coalescing();

        let newest = *self.selections.newest();
        if newest.is_empty() && self.selections.iter().all(|sel| sel.is_empty()) {
            let Some((range, whole_word)) = self.word_range_for_occurrence(newest.cursor_offset())
            else {
                return;
            };
            self.push_selection_history();
            self.vertical_cursor_ext = None;
            self.occurrence_whole_word = whole_word;
            self.column_select_anchor = None;
            self.find_generated_selection = None;
            self.selected_word_range = None;
            let column_anchor = self.preferred_column_for(range.end);
            if let Some(sel) = self.selections.find_mut(newest.id) {
                sel.start = range.start;
                sel.end = range.end;
                sel.reversed = false;
                sel.column_anchor = column_anchor;
            }
            self.scroll_to(range.end, None, cx);
            cx.notify();
            return;
        }

        let reference = if !newest.is_empty() {
            newest
        } else if let Some(non_empty) = self.selections.iter().find(|sel| !sel.is_empty()).copied()
        {
            non_empty
        } else {
            return;
        };
        if self.selections.len() >= MAX_MULTI_CURSORS {
            return;
        }
        let needle = self.text.slice(reference.start..reference.end).to_string();
        if needle.is_empty() {
            return;
        }

        let existing: Vec<Range<usize>> = self.selections.iter().map(|s| s.start..s.end).collect();
        let Some(next_range) = self.find_next_non_overlapping_match(
            &needle,
            self.occurrence_whole_word,
            reference.end,
            &existing,
        ) else {
            return;
        };

        self.push_selection_history();
        self.vertical_cursor_ext = None;
        self.column_select_anchor = None;
        let id = self.selections.generate_id();
        let mut selection = CursorSelection::new(id, next_range.start, next_range.end);
        selection.column_anchor = self.preferred_column_for(next_range.end);
        self.selections.add(selection);
        self.scroll_to(next_range.end, None, cx);
        cx.notify();
    }

    pub(in crate::input) fn skip_next_occurrence(
        &mut self,
        _: &SkipNextOccurrence,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.supports_multi_cursor() {
            return;
        }

        let newest = *self.selections.newest();
        if newest.is_empty() {
            self.select_next_occurrence(&SelectNextOccurrence, window, cx);
            return;
        }

        self.pause_blink_cursor(cx);
        self.undo_manager.break_transaction_coalescing();

        let needle = self.text.slice(newest.start..newest.end).to_string();
        if needle.is_empty() {
            return;
        }

        let other_ranges: Vec<Range<usize>> = self
            .selections
            .iter()
            .filter(|sel| sel.id != newest.id)
            .map(|sel| sel.start..sel.end)
            .collect();
        let mut blocked = other_ranges;
        blocked.push(newest.start..newest.end);

        let Some(next_range) = self.find_next_non_overlapping_match(
            &needle,
            self.occurrence_whole_word,
            newest.end,
            &blocked,
        ) else {
            return;
        };

        self.push_selection_history();
        self.vertical_cursor_ext = None;
        self.column_select_anchor = None;
        let new_id = self.selections.generate_id();
        let mut replacement = CursorSelection::new(new_id, next_range.start, next_range.end);
        replacement.column_anchor = self.preferred_column_for(next_range.end);
        if let Some(slot) = self.selections.find_mut(newest.id) {
            *slot = replacement;
        }
        self.scroll_to(next_range.end, None, cx);
        cx.notify();
    }

    pub(in crate::input) fn select_all_occurrences(
        &mut self,
        _: &SelectAllOccurrences,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.supports_multi_cursor() {
            return;
        }

        self.pause_blink_cursor(cx);
        self.undo_manager.break_transaction_coalescing();

        let newest = *self.selections.newest();
        let (needle, whole_word, anchor_range) = if !newest.is_empty() {
            (
                self.text.slice(newest.start..newest.end).to_string(),
                self.occurrence_whole_word,
                newest.start..newest.end,
            )
        } else if let Some(non_empty) = self.selections.iter().find(|sel| !sel.is_empty()).copied()
        {
            (
                self.text.slice(non_empty.start..non_empty.end).to_string(),
                self.occurrence_whole_word,
                non_empty.start..non_empty.end,
            )
        } else if let Some((range, whole_word)) = self.word_range_for_occurrence(self.cursor()) {
            (
                self.text.slice(range.clone()).to_string(),
                whole_word,
                range,
            )
        } else {
            return;
        };

        if needle.is_empty() {
            return;
        }

        let matches = self.find_literal_matches_in_rope(&needle, whole_word, MAX_MULTI_CURSORS);
        if matches.is_empty() {
            return;
        }

        let active_ix = matches
            .iter()
            .position(|range| *range == anchor_range || ranges_overlap(range, &anchor_range))
            .unwrap_or(0);

        self.push_selection_history();
        self.vertical_cursor_ext = None;
        self.occurrence_whole_word = whole_word;
        self.column_select_anchor = None;
        self.find_generated_selection = None;
        self.selected_word_range = None;

        let mut new_selections = Vec::with_capacity(matches.len());
        let active_range = &matches[active_ix];
        let mut active_sel = CursorSelection::new(
            self.selections.generate_id(),
            active_range.start,
            active_range.end,
        );
        active_sel.column_anchor = self.preferred_column_for(active_range.end);
        new_selections.push(active_sel);

        for (ix, range) in matches.iter().enumerate() {
            if ix == active_ix {
                continue;
            }
            let mut sel =
                CursorSelection::new(self.selections.generate_id(), range.start, range.end);
            sel.column_anchor = self.preferred_column_for(range.end);
            new_selections.push(sel);
        }

        self.selections.replace_all(new_selections);
        self.selections.merge_overlapping();
        let reveal_offset = self.active_selection().cursor_offset();
        self.scroll_to(reveal_offset, None, cx);
        cx.notify();
    }

    pub(in crate::input) fn add_cursors_to_line_ends(
        &mut self,
        _: &AddCursorsToLineEnds,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.supports_multi_cursor() {
            return;
        }

        self.pause_blink_cursor(cx);
        self.undo_manager.break_transaction_coalescing();

        let active_head_row = self
            .text
            .offset_to_point(self.active_selection().cursor_offset())
            .row;
        let mut rows: Vec<usize> = Vec::new();
        for sel in self.selections.iter() {
            let first_row = self.text.offset_to_point(sel.start).row;
            let end_point = self.text.offset_to_point(sel.end);
            let mut last_row = end_point.row;
            if !sel.is_empty() && end_point.column == 0 && last_row > first_row {
                last_row -= 1;
            }
            for row in first_row..=last_row {
                rows.push(row);
            }
        }
        rows.sort_unstable();
        rows.dedup();
        if rows.is_empty() {
            return;
        }
        rows.truncate(MAX_MULTI_CURSORS);

        let active_row = if rows.contains(&active_head_row) {
            active_head_row
        } else {
            rows[0]
        };

        self.push_selection_history();
        self.reset_multi_cursor_modes();
        self.find_generated_selection = None;
        self.selected_word_range = None;
        self.cursor_line_end_affinity = false;

        let mut new_selections = Vec::with_capacity(rows.len());
        let active_offset = self.cursor_boundary(self.line_content_end(active_row), Bias::Left);
        let mut active_sel =
            CursorSelection::new(self.selections.generate_id(), active_offset, active_offset);
        active_sel.column_anchor = self.preferred_column_for(active_offset);
        new_selections.push(active_sel);

        for row in rows {
            if row == active_row {
                continue;
            }
            let offset = self.cursor_boundary(self.line_content_end(row), Bias::Left);
            let mut sel = CursorSelection::new(self.selections.generate_id(), offset, offset);
            sel.column_anchor = self.preferred_column_for(offset);
            new_selections.push(sel);
        }

        self.selections.replace_all(new_selections);
        self.selections.merge_overlapping();
        self.scroll_to(self.cursor(), None, cx);
        cx.notify();
    }

    pub(in crate::input) fn undo_cursor(
        &mut self,
        _: &UndoCursor,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.supports_multi_cursor() {
            return;
        }
        while let Some(snapshot) = self.selection_history.undo_stack.pop_back() {
            if snapshot.revision != self.document_revision {
                continue;
            }
            let current = self.current_selection_snapshot();
            self.selection_history.redo_stack.push_back(current);
            self.restore_selection_snapshot(snapshot, cx);
            return;
        }
    }

    pub(in crate::input) fn redo_cursor(
        &mut self,
        _: &RedoCursor,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.supports_multi_cursor() {
            return;
        }
        while let Some(snapshot) = self.selection_history.redo_stack.pop_back() {
            if snapshot.revision != self.document_revision {
                continue;
            }
            let current = self.current_selection_snapshot();
            if self.selection_history.undo_stack.len() == SELECTION_HISTORY_LIMIT {
                self.selection_history.undo_stack.pop_front();
            }
            self.selection_history.undo_stack.push_back(current);
            self.restore_selection_snapshot(snapshot, cx);
            return;
        }
    }

    fn word_range_for_occurrence(&self, offset: usize) -> Option<(Range<usize>, bool)> {
        let offset = self.text.clip_offset(offset, Bias::Left);
        if let Some(ch) = self.text.char_at(offset)
            && is_occurrence_word_char(ch)
            && let Some(range) = TextSelector::word_range(&self.text, offset)
        {
            return Some((range, is_identifier_word_char(ch)));
        }

        let prev = self.previous_boundary(offset);
        if prev < offset
            && let Some(ch) = self.text.char_at(prev)
            && is_occurrence_word_char(ch)
            && let Some(range) = TextSelector::word_range(&self.text, prev)
        {
            return Some((range, is_identifier_word_char(ch)));
        }
        None
    }

    fn is_whole_word_match(&self, range: &Range<usize>) -> bool {
        let before_is_word = range.start > 0
            && self
                .text
                .chars_at(range.start)
                .reversed()
                .next()
                .is_some_and(is_identifier_word_char);
        let after_is_word = range.end < self.text.len()
            && self
                .text
                .chars_at(range.end)
                .next()
                .is_some_and(is_identifier_word_char);
        !before_is_word && !after_is_word
    }

    fn find_next_non_overlapping_match(
        &self,
        needle: &str,
        whole_word: bool,
        start_after: usize,
        existing: &[Range<usize>],
    ) -> Option<Range<usize>> {
        let matches = self.find_literal_matches_in_rope(needle, whole_word, usize::MAX);
        if matches.is_empty() {
            return None;
        }
        let split = matches.partition_point(|range| range.start < start_after);
        matches[split..]
            .iter()
            .chain(matches[..split].iter())
            .find(|candidate| !existing.iter().any(|sel| ranges_overlap(candidate, sel)))
            .cloned()
    }

    pub(in crate::input) fn find_literal_matches_in_rope(
        &self,
        needle: &str,
        whole_word: bool,
        limit: usize,
    ) -> Vec<Range<usize>> {
        if needle.is_empty() || limit == 0 || self.text.len() < needle.len() {
            return Vec::new();
        }
        let needle_bytes = needle.as_bytes();
        let needle_len = needle_bytes.len();
        let overlap_len = needle_len.saturating_sub(1);
        let mut overlap = Vec::<u8>::with_capacity(overlap_len);
        let mut chunk_offset = 0usize;
        let mut next_min_start = 0usize;
        let mut ranges = Vec::new();

        for chunk in self.text.chunks() {
            let chunk_bytes = chunk.as_bytes();
            if !overlap.is_empty() {
                let take = chunk_bytes.len().min(overlap_len);
                let mut bridge = Vec::with_capacity(overlap.len() + take);
                bridge.extend_from_slice(&overlap);
                bridge.extend_from_slice(&chunk_bytes[..take]);
                let bridge_base = chunk_offset - overlap.len();
                let mut pos = 0;
                while pos + needle_len <= bridge.len() {
                    if let Some(rel) = bridge[pos..]
                        .windows(needle_len)
                        .position(|window| window == needle_bytes)
                    {
                        let start = bridge_base + pos + rel;
                        let stop = start + needle_len;
                        if start >= next_min_start {
                            let candidate = start..stop;
                            if !whole_word || self.is_whole_word_match(&candidate) {
                                ranges.push(candidate);
                                if ranges.len() >= limit {
                                    return ranges;
                                }
                                next_min_start = stop;
                            }
                        }
                        pos += rel + 1;
                    } else {
                        break;
                    }
                }
            }

            let mut pos = next_min_start.saturating_sub(chunk_offset);
            while pos + needle_len <= chunk_bytes.len() {
                if let Some(rel) = chunk_bytes[pos..]
                    .windows(needle_len)
                    .position(|window| window == needle_bytes)
                {
                    let start = chunk_offset + pos + rel;
                    let stop = start + needle_len;
                    let candidate = start..stop;
                    if !whole_word || self.is_whole_word_match(&candidate) {
                        ranges.push(candidate);
                        if ranges.len() >= limit {
                            return ranges;
                        }
                        next_min_start = stop;
                        pos += rel + needle_len.max(1);
                    } else {
                        pos += rel + 1;
                    }
                } else {
                    break;
                }
            }

            chunk_offset += chunk_bytes.len();
            if overlap_len > 0 {
                if chunk_bytes.len() >= overlap_len {
                    overlap.clear();
                    overlap.extend_from_slice(&chunk_bytes[chunk_bytes.len() - overlap_len..]);
                } else {
                    let combined = overlap.len() + chunk_bytes.len();
                    if combined > overlap_len {
                        let drop = combined - overlap_len;
                        overlap.drain(..drop);
                    }
                    overlap.extend_from_slice(chunk_bytes);
                }
            }
        }

        ranges
    }
}

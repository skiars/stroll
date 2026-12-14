use gpui_component::input::{Enter, InputEditsEvent, RopeExt as _};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::workspace::clipboard_images;

use super::{
    App, BLOCKWISE, Block, CaseOp, CaseTarget, Change, ClipboardItem, Context, EditorState, Indent,
    IndentTarget, InsertRecording, InsertReplay, InsertSession, InsertStep, LINEWISE, MacroStep,
    Mode, Motion, Range, Register, ReplaceSession, Rope, Row, SelectionShape, Source,
    SubstituteCommand, SurroundEdit, Target, Window, block, clip_to_char, first_non_blank,
    last_row, line, line_end, move_cursor, next, previous, row_boundary, selection_motion,
    selection_range, surround,
};

/// Parameters for executing a Vim operator across a resolved buffer range.
pub(super) struct OperateRequest {
    pub(super) operator: char,
    pub(super) range: Range<usize>,
    pub(super) linewise: bool,
    pub(super) motion: Motion,
    pub(super) reg: Option<char>,
}

/// Parameters for executing a Vim block-mode operator or replacement.
pub(super) struct BlockEditRequest<'a> {
    pub(super) span: Block,
    pub(super) key: char,
    pub(super) replacement: Option<&'a str>,
    pub(super) reg: Option<char>,
}

/// Parameters for incrementing or decrementing numbers across a visual selection.
struct VisualIncrementRequest {
    delta: i64,
    shape: SelectionShape,
    is_block: bool,
    progressive: bool,
}

impl Source {
    fn apply_edits(
        &mut self,
        editor: &mut EditorState,
        edits: &[(Range<usize>, String)],
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        if edits.is_empty() {
            return;
        }
        let visual = self
            .selection
            .filter(|_| self.mode != Mode::VisualBlock)
            .map(|(anchor, head)| {
                let text = editor.text();
                let start = anchor.min(head);
                let end = anchor.max(head);
                let range = if self.mode == Mode::VisualLine {
                    line(text, start).start..line(text, end).end
                } else {
                    start..next(text, end)
                };
                (range, anchor > head)
            });
        let first_start = edits[0].0.start;
        let last_end_after = edits.iter().fold(0isize, |delta, (r, s)| {
            delta + s.len() as isize - r.len() as isize
        });
        let raw_last_end = edits.last().unwrap().0.end;
        let revision = editor.document_revision();
        editor.edit_ranges(edits, window, cx);
        if editor.document_revision() == revision {
            return;
        }
        let text = editor.text();
        let new_len = text.len();
        let map = |offset, after_insert| {
            let offset = adjust_offset(
                offset,
                edits
                    .iter()
                    .map(|(range, replacement)| (range.clone(), replacement.len())),
                after_insert,
            );
            clip_to_char(text, offset)
        };
        self.adjust_positions(map);
        self.positions_revision = Some(editor.document_revision());
        if let Some((range, reversed)) = visual {
            let mut start = map(range.start, false);
            let end = map(range.end, true);
            if start < end {
                let mut last = previous(text, end).max(start);
                if self.mode == Mode::VisualLine {
                    start = first_non_blank(text, start);
                    last = first_non_blank(text, last);
                }
                self.selection = Some(if reversed {
                    (last, start)
                } else {
                    (start, last)
                });
            }
        }
        let end_after = raw_last_end
            .saturating_add_signed(last_end_after)
            .min(new_len);
        self.last_change_pos = Some(first_start.min(new_len));
        self.last_change_span = Some((
            first_start.min(new_len),
            previous(editor.text(), end_after).max(first_start.min(new_len)),
        ));
    }

    fn adjust_positions(&mut self, map: impl Fn(usize, bool) -> usize) {
        let adjust = |offset: &mut usize| {
            *offset = map(*offset, true);
        };
        for mark in &mut self.marks {
            if let Some(pos) = mark {
                adjust(pos);
            }
        }
        if let Some(pos) = &mut self.last_jump {
            adjust(pos);
        }
        if let Some(pos) = &mut self.last_insert {
            adjust(pos);
        }
        if let Some(pos) = &mut self.last_change_pos {
            adjust(pos);
        }
        if let Some((start, end)) = &mut self.last_change_span {
            adjust(start);
            adjust(end);
        }
        if let Some(last) = &mut self.last_visual {
            last.start = map(last.start, last.mode != Mode::Visual);
            last.end = map(last.end, true);
        }
    }

    pub(in crate::workspace) fn track_input_edits(
        &mut self,
        event: &InputEditsEvent,
        editor: &EditorState,
    ) {
        let revision = editor.document_revision();
        if self
            .positions_revision
            .is_none_or(|known| known == revision)
            || event.edits().is_empty()
        {
            return;
        }
        for (edit, after) in event.edits() {
            let change = (
                edit.start_byte..edit.old_end_byte,
                edit.new_end_byte - edit.start_byte,
            );
            self.adjust_positions(|offset, after_insert| {
                clip_to_char(
                    after,
                    adjust_offset(offset, std::iter::once(change.clone()), after_insert),
                )
            });
        }
        if event
            .edits()
            .last()
            .is_some_and(|(_, after)| after == editor.text())
        {
            self.positions_revision = Some(revision);
        }
    }

    pub(super) fn finish_insert(
        &mut self,
        editor: &mut EditorState,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) -> usize {
        let at = editor.cursor();
        let Some(session) = self.insert.take() else {
            self.last_insert = Some(at);
            return previous(editor.text(), at).max(line(editor.text(), at).start);
        };
        let block = session.block.map(|(block, _)| block);
        let suffix = session.baseline.len() - session.start;
        let text = editor.text();
        let open_line = matches!(session.key, 'o' | 'O');
        let input = if let Some(mut recording) = session.newlines {
            recording.record_edit(editor);
            Some(InsertReplay::Steps(recording.steps))
        } else {
            if let Some(range) = inserted_range(&session.baseline, session.start, text) {
                Some(InsertReplay::Text(text.slice(range).to_string()))
            } else if open_line {
                let mut recording = InsertRecording::new(&session);
                recording.record_edit(editor);
                Some(InsertReplay::Steps(recording.steps))
            } else {
                None
            }
        };
        let mut at = at;
        if let Some(input) = input {
            if self.replaying_macro == 0
                && let Some((_, keys)) = &mut self.recording_macro
            {
                keys.push(MacroStep::Insert(input.clone()));
            }
            if let Some((block, insert)) = session.block {
                if let InsertReplay::Text(text) = input
                    && !text.contains('\n')
                {
                    if !text.is_empty() {
                        let tab = editor.tab_width();
                        let mut edits = insert.edits(editor.text(), insert.first + 1, tab, &text);
                        let top = Row::new(&session.baseline, insert.first, tab);
                        let column = insert.column.unwrap_or(top.width);
                        let correction = top.insertion_offset(column);
                        if correction > 0
                            && let Some((range, replacement)) =
                                top.insert(Some(column), insert.pad, &text)
                        {
                            edits.insert(0, (range.start..range.end + text.len(), replacement));
                            at += correction;
                        }
                        self.apply_edits(editor, &edits, window, cx);
                    }
                    if !text.is_empty() || session.key == 'c' {
                        self.last_change = Some(Change::BlockEdit {
                            shape: block.shape(),
                            key: session.key,
                            text,
                        });
                    }
                }
            } else if !matches!(&input, InsertReplay::Text(text) if text.is_empty())
                || session.motion.is_some()
                || open_line
            {
                if session.count > 1 {
                    if open_line {
                        let first_line = line(&session.baseline, session.start).start;
                        let indent = leading_indent(&session.baseline, first_line);
                        let continue_markup = session.start > first_line + indent.len();
                        let end = editor.text().len().saturating_sub(suffix).max(at);
                        editor.set_selected_range(end..end, cx);
                        at = self.repeat_open_lines(
                            editor,
                            &input,
                            continue_markup,
                            session.count - 1,
                            &indent,
                            window,
                            cx,
                        );
                    } else if let InsertReplay::Text(text) = &input {
                        let extra = text.repeat(session.count - 1);
                        let end = session.start + text.len();
                        at = end + extra.len();
                        self.apply_edits(editor, &[(end..end, extra)], window, cx);
                    } else {
                        for _ in 1..session.count.min(10_000) {
                            self.replay_insert(editor, &input, window, cx);
                        }
                        at = editor.cursor();
                    }
                }
                self.last_change_pos = Some(session.start.min(editor.text().len()));
                self.last_change_span = Some((
                    session.start.min(editor.text().len()),
                    previous(editor.text(), at.min(editor.text().len()))
                        .max(session.start.min(editor.text().len())),
                ));
                self.last_change = Some(Change::Insert {
                    key: session.key,
                    motion: session.motion,
                    count: session.count,
                    input,
                });
            }
        }
        self.last_insert = Some(at.min(editor.text().len()));
        if let Some(block) = block {
            Row::new(editor.text(), block.first, editor.tab_width()).offset(block.left)
        } else {
            previous(editor.text(), at).max(line(editor.text(), at).start)
        }
    }

    pub(super) fn start_insert(
        &mut self,
        editor: &mut EditorState,
        start: usize,
        key: char,
        motion: Option<Motion>,
        count: usize,
        cx: &mut Context<EditorState>,
    ) {
        self.remember_visual(editor.text());
        editor.set_selected_range(start..start, cx);
        editor.set_modal_editing(false, cx);
        self.mode = Mode::Insert;
        self.clear_selection();
        self.goal_column = None;
        self.insert = Some(InsertSession {
            baseline: editor.text().clone(),
            start,
            revision: editor.document_revision(),
            key,
            motion,
            count,
            block: None,
            newlines: None,
        });
    }

    pub(super) fn insert_newline(
        &mut self,
        editor: &mut EditorState,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        if !editor.is_editable() || !self.allows_edit(&[editor.selected_range()], cx) {
            return;
        }
        let mut recording = self
            .insert
            .as_mut()
            .filter(|session| session.block.is_none())
            .map(|session| {
                session
                    .newlines
                    .take()
                    .unwrap_or_else(|| InsertRecording::new(session))
            });
        if let Some(recording) = &mut recording {
            recording.record_edit(editor);
        }
        let revision = editor.document_revision();
        editor.enter(
            &Enter {
                secondary: false,
                shift,
            },
            window,
            cx,
        );
        if let Some(mut recording) = recording {
            if editor.document_revision() != revision {
                recording.steps.push(InsertStep::Newline { shift });
            }
            recording.baseline = editor.text().clone();
            recording.start = editor.cursor();
            recording.revision = editor.document_revision();
            self.insert.as_mut().unwrap().newlines = Some(recording);
        }
    }

    pub(super) fn replay_insert(
        &mut self,
        editor: &mut EditorState,
        input: &InsertReplay,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        if !editor.is_editable() {
            return;
        }
        match input {
            InsertReplay::Text(value) => {
                let at = editor.cursor();
                if !value.is_empty() && self.allows_edit(&[at..at], cx) {
                    self.apply_edits(editor, &[(at..at, value.clone())], window, cx);
                }
            }
            InsertReplay::Steps(steps) => {
                for step in steps {
                    match step {
                        InsertStep::Newline { shift } => {
                            self.insert_newline(editor, *shift, window, cx);
                        }
                        InsertStep::Edit {
                            range,
                            value,
                            selection,
                            reversed,
                        } => {
                            let text = editor.text();
                            let anchor = text.byte_to_char_idx(editor.cursor());
                            let Some(start) = anchor.checked_add_signed(range.start) else {
                                break;
                            };
                            let Some(end) = anchor.checked_add_signed(range.end) else {
                                break;
                            };
                            if end > text.len_chars() {
                                break;
                            }
                            let range = text.char_to_byte_idx(start)..text.char_to_byte_idx(end);
                            if !self.allows_edit(std::slice::from_ref(&range), cx) {
                                break;
                            }
                            if !range.is_empty() || !value.is_empty() {
                                self.apply_edits(editor, &[(range, value.clone())], window, cx);
                            }
                            let text = editor.text();
                            let byte = |delta| {
                                text.char_to_byte_idx(
                                    start.saturating_add_signed(delta).min(text.len_chars()),
                                )
                            };
                            editor.set_selected_range_with_direction(
                                byte(selection.start)..byte(selection.end),
                                *reversed,
                                cx,
                            );
                        }
                    }
                }
            }
        }
    }

    pub(super) fn insert_point(
        &mut self,
        editor: &mut EditorState,
        key: char,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) -> Option<usize> {
        let text = editor.text();
        let at = editor.cursor();
        Some(match key {
            'a' => next(text, at).min(line_end(text, at)),
            'I' => first_non_blank(text, at),
            'A' => line_end(text, at),
            'o' | 'O' => {
                let above = key == 'O';
                let offset = if above {
                    line(text, at).start
                } else {
                    line_end(text, at)
                };
                let prefix = if !above
                    && let Some(edit) = editor.newline_edit_at(offset)
                    && edit.empty_marker.is_none()
                {
                    edit.continuation
                } else {
                    editor.open_line_indent(offset, above, cx)
                };
                self.open_line(editor, offset, above, &prefix, window, cx)?
            }
            _ => at,
        })
    }

    fn open_line(
        &mut self,
        editor: &mut EditorState,
        offset: usize,
        above: bool,
        prefix: &str,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) -> Option<usize> {
        let range = offset..offset;
        if !self.allows_edit(std::slice::from_ref(&range), cx) {
            return None;
        }
        let value = if above {
            format!("{prefix}\n")
        } else {
            format!("\n{prefix}")
        };
        let revision = editor.document_revision();
        self.apply_edits(editor, &[(range, value)], window, cx);
        if editor.document_revision() == revision {
            return None;
        }
        Some(if above {
            offset + prefix.len()
        } else {
            editor.cursor()
        })
    }

    fn repeat_open_lines(
        &mut self,
        editor: &mut EditorState,
        input: &InsertReplay,
        continue_markup: bool,
        additional: usize,
        indent: &str,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) -> usize {
        let mut head = editor.cursor();
        let mut end = head;
        for _ in 0..additional.min(9_999) {
            let offset = line_end(editor.text(), end);
            // These lines already belong to the counted open, even if the
            // repeated input leaves an empty marker on the preceding line.
            let continuation = continue_markup
                .then(|| editor.newline_edit_at(offset))
                .flatten();
            let prefix = continuation
                .as_ref()
                .map_or(indent, |edit| &edit.continuation);
            let Some(start) = self.open_line(editor, offset, false, prefix, window, cx) else {
                break;
            };
            editor.set_selected_range(start..start, cx);
            let suffix = editor.text().len() - start;
            self.replay_insert(editor, input, window, cx);
            head = editor.cursor();
            end = editor.text().len().saturating_sub(suffix).max(head);
        }
        head
    }

    pub(super) fn start_replace(
        &mut self,
        editor: &mut EditorState,
        count: usize,
        cx: &mut Context<EditorState>,
    ) {
        let start = editor.cursor();
        editor.begin_edit_transaction();
        editor.set_selected_range(start..start, cx);
        editor.set_modal_editing(false, cx);
        self.mode = Mode::Replace;
        self.clear_selection();
        self.goal_column = None;
        self.replace = Some(ReplaceSession {
            count: count.max(1),
            entered: String::new(),
            overwritten: Vec::new(),
        });
    }

    pub(super) fn replace_type_char(
        &mut self,
        editor: &mut EditorState,
        ch: char,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let at = editor.cursor();
        let text = editor.text();
        let end = line_end(text, at);
        let (range, original) = if ch != '\n' && at < end {
            let g_end = next(text, at);
            (at..g_end, Some(text.slice(at..g_end).to_string()))
        } else {
            (at..at, None)
        };
        if !self.allows_edit(std::slice::from_ref(&range), cx) {
            return;
        }
        let rep = ch.to_string();
        let next_at = range.start + rep.len();
        self.apply_edits(editor, &[(range, rep)], window, cx);
        editor.set_selected_range(next_at..next_at, cx);
        if let Some(session) = &mut self.replace {
            session.entered.push(ch);
            session.overwritten.push(original);
        }
    }

    pub(super) fn replace_backspace(
        &mut self,
        editor: &mut EditorState,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let Some(original) = self.replace.as_mut().and_then(|session| {
            let item = session.overwritten.pop()?;
            session.entered.pop();
            Some(item)
        }) else {
            return;
        };
        let at = editor.cursor();
        if at == 0 {
            return;
        }
        let prev = previous(editor.text(), at);
        let range = prev..at;
        if !self.allows_edit(std::slice::from_ref(&range), cx) {
            return;
        }
        let rep = original.unwrap_or_default();
        self.apply_edits(editor, &[(range, rep)], window, cx);
        editor.set_selected_range(prev..prev, cx);
    }

    pub(super) fn finish_replace(
        &mut self,
        editor: &mut EditorState,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) -> usize {
        let mut at = editor.cursor();
        if let Some(session) = self.replace.take() {
            if session.count > 1 && !session.entered.is_empty() {
                for _ in 1..session.count {
                    at = self.apply_replace_str(editor, at, &session.entered, window, cx);
                }
            }
            if !session.entered.is_empty() {
                self.last_change = Some(Change::ReplaceMode {
                    count: session.count,
                    text: session.entered,
                });
            }
        }
        self.last_insert = Some(at.min(editor.text().len()));
        previous(editor.text(), at).max(line(editor.text(), at).start)
    }

    fn apply_replace_str(
        &mut self,
        editor: &mut EditorState,
        mut at: usize,
        value: &str,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) -> usize {
        for ch in value.chars() {
            let text = editor.text();
            let end = line_end(text, at);
            let range = if ch != '\n' && at < end {
                at..next(text, at)
            } else {
                at..at
            };
            if !self.allows_edit(std::slice::from_ref(&range), cx) {
                break;
            }
            let rep = ch.to_string();
            let next_at = range.start + rep.len();
            self.apply_edits(editor, &[(range, rep)], window, cx);
            at = next_at;
        }
        at
    }

    pub(super) fn insert_delete_word(
        &mut self,
        editor: &mut EditorState,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let at = editor.cursor();
        if at == 0 {
            return;
        }
        let text = editor.text();
        let row_start = line(text, at).start;
        let del_start = if at == row_start {
            previous(text, at)
        } else {
            let mut pos = at;
            while pos > row_start && matches!(text.char_at(previous(text, pos)), Some(' ' | '\t')) {
                pos = previous(text, pos);
            }
            if pos > row_start {
                let target_class = insert_word_class(text.char_at(previous(text, pos)));
                while pos > row_start
                    && insert_word_class(text.char_at(previous(text, pos))) == target_class
                {
                    pos = previous(text, pos);
                }
            }
            pos
        };
        let range = del_start..at;
        if self.allows_edit(std::slice::from_ref(&range), cx) {
            self.apply_edits(editor, &[(range, String::new())], window, cx);
            editor.set_selected_range(del_start..del_start, cx);
        }
    }

    pub(super) fn insert_delete_to_line_start(
        &mut self,
        editor: &mut EditorState,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let at = editor.cursor();
        let text = editor.text();
        let row_start = line(text, at).start;
        let fnb = first_non_blank(text, at);
        let del_start = if at > fnb {
            fnb
        } else if at > row_start {
            row_start
        } else {
            return;
        };
        let range = del_start..at;
        if self.allows_edit(std::slice::from_ref(&range), cx) {
            self.apply_edits(editor, &[(range, String::new())], window, cx);
            editor.set_selected_range(del_start..del_start, cx);
        }
    }

    pub(super) fn insert_delete_char_back(
        &mut self,
        editor: &mut EditorState,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let at = editor.cursor();
        if at == 0 {
            return;
        }
        let range = editor
            .soft_tab_backspace_range(at)
            .unwrap_or_else(|| previous(editor.text(), at)..at);
        let next_cursor = range.start;
        if self.allows_edit(std::slice::from_ref(&range), cx) {
            self.apply_edits(editor, &[(range, String::new())], window, cx);
            editor.set_selected_range(next_cursor..next_cursor, cx);
        }
    }

    pub(super) fn insert_indent_line(
        &mut self,
        editor: &mut EditorState,
        right: bool,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let at = editor.cursor();
        let text = editor.text();
        let tab = editor.tab_settings();
        let row = text.offset_to_point(at).row;
        let start = text.line_start_offset(row);
        let end = line_end(text, start);
        let line_slice = text.slice(start..end);
        let whitespace = line_slice
            .bytes()
            .take_while(|byte| matches!(byte, b' ' | b'\t'))
            .count();
        let current = tab.indent_count(&line_slice);
        let shifted = if right {
            current.saturating_add(tab.tab_size)
        } else {
            current.saturating_sub(tab.tab_size)
        };
        if shifted == current {
            return;
        }
        let replacement = block::indent_text(tab, 0, shifted);
        let delta = replacement.len() as isize - whitespace as isize;
        let range = start..start + whitespace;
        if self.allows_edit(std::slice::from_ref(&range), cx) {
            self.apply_edits(editor, &[(range, replacement)], window, cx);
            let next_at = if at < start + whitespace {
                start + (whitespace as isize + delta).max(0) as usize
            } else {
                at.saturating_add_signed(delta)
            }
            .min(editor.text().len());
            editor.set_selected_range(next_at..next_at, cx);
        }
    }

    pub(super) fn run_operator(
        &mut self,
        editor: &mut EditorState,
        operator: char,
        motion: Motion,
        reg: Option<char>,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let at = editor.cursor();
        if let Some((range, linewise)) = self.resolve_motion_range(editor, motion, at, cx) {
            self.operate(
                editor,
                OperateRequest {
                    operator,
                    range,
                    linewise,
                    motion,
                    reg,
                },
                window,
                cx,
            );
        }
    }

    pub(super) fn operate(
        &mut self,
        editor: &mut EditorState,
        request: OperateRequest,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let OperateRequest {
            operator,
            range,
            linewise,
            motion,
            reg,
        } = request;
        if range.is_empty() && operator != 'c' && !linewise {
            if self.mode.visual() {
                self.leave_visual(editor, range.start, cx);
            }
            return;
        }
        let edit = match operator {
            'c' => Some(change_edit(editor.text(), range.clone(), linewise, "")),
            'd' => Some((
                delete_range(editor.text(), range.clone(), linewise),
                String::new(),
            )),
            _ => None,
        };
        if let Some((range, _)) = &edit
            && !self.allows_edit(std::slice::from_ref(range), cx)
        {
            return;
        }
        let value = editor.text().slice(range.clone()).to_string();
        self.write_register(
            if linewise {
                Register::Lines(value)
            } else {
                Register::Characters(value)
            },
            reg,
            operator == 'y',
            cx,
        );
        let at = editor.cursor();
        if operator == 'c' {
            let edit = edit.unwrap();
            let start = edit.0.start;
            editor.begin_edit_transaction();
            self.apply_edits(editor, &[edit], window, cx);
            self.start_insert(editor, start, 'i', Some(motion), 1, cx);
        } else if operator == 'd' {
            let edit = edit.unwrap();
            let start = edit.0.start;
            self.apply_edits(editor, &[edit], window, cx);
            let at = if linewise {
                let text = editor.text();
                let row = text.offset_to_point(start).row.min(last_row(text));
                first_non_blank(text, text.line_start_offset(row))
            } else {
                start
            };
            self.leave_visual(editor, at, cx);
            self.last_change = Some(Change::Delete(motion, reg));
        } else {
            let head = if self.mode.visual() { range.start } else { at };
            self.leave_visual(editor, head, cx);
            self.highlight_yank(editor, [range], cx);
        }
    }

    pub(super) fn indent_selection(
        &mut self,
        editor: &mut EditorState,
        right: bool,
        levels: usize,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let text = editor.text();
        let (target, at) = if let Some(block) = self.block(editor) {
            let at = Row::new(text, block.first, editor.tab_width()).offset(block.left);
            (IndentTarget::Block(block.shape()), at)
        } else if let Some((anchor, head)) = self.selection {
            let first = text.offset_to_point(anchor.min(head)).row;
            let last = text.offset_to_point(anchor.max(head)).row;
            let target = IndentTarget::Motion(Motion {
                target: Target::Lines,
                count: last - first + 1,
                explicit: true,
            });
            (target, text.line_start_offset(first))
        } else {
            return;
        };
        self.indent(
            editor,
            Indent {
                target,
                right,
                levels,
            },
            at,
            window,
            cx,
        );
    }

    pub(super) fn indent(
        &mut self,
        editor: &mut EditorState,
        indent: Indent,
        at: usize,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let tab = editor.tab_settings();
        let columns = indent.levels.saturating_mul(tab.tab_size);
        let (row, column, edits) = match indent.target {
            IndentTarget::Motion(motion) => {
                let Some((range, _)) = self.resolve_motion_range(editor, motion, at, cx) else {
                    return;
                };
                let text = editor.text();
                let first = text.offset_to_point(range.start).row;
                let last = text
                    .offset_to_point(previous(text, range.end).max(range.start))
                    .row;
                let edits = (first..=last)
                    .filter_map(|row| {
                        let start = text.line_start_offset(row);
                        let end = line_end(text, start);
                        if start == end {
                            return None;
                        }
                        let line = text.slice(start..end);
                        let whitespace = line
                            .bytes()
                            .take_while(|byte| matches!(byte, b' ' | b'\t'))
                            .count();
                        let current = tab.indent_count(&line);
                        let shifted = if indent.right {
                            current.saturating_add(columns)
                        } else {
                            current.saturating_sub(columns)
                        };
                        (shifted != current).then(|| {
                            (
                                start..start + whitespace,
                                block::indent_text(tab, 0, shifted),
                            )
                        })
                    })
                    .collect::<Vec<_>>();
                (first, None, edits)
            }
            IndentTarget::Block(shape) => {
                let text = editor.text();
                let row = text.offset_to_point(at).row;
                let column = if self.mode == Mode::VisualBlock {
                    self.block(editor).map_or(0, |block| block.left)
                } else {
                    Row::new(text, row, tab.tab_size).column(at)
                };
                let span = shape.at(row, column, text);
                let edits = (span.first..=span.last)
                    .filter_map(|row| {
                        Row::new(text, row, tab.tab_size).shift_indent(
                            column,
                            indent.right,
                            columns,
                            tab,
                        )
                    })
                    .collect::<Vec<_>>();
                (row, Some(column), edits)
            }
        };
        if !self.allows_edits(&edits, cx) {
            return;
        }
        if !edits.is_empty() {
            let revision = editor.document_revision();
            self.apply_edits(editor, &edits, window, cx);
            if editor.document_revision() != revision {
                self.last_change = Some(Change::Indent(indent));
            }
        }
        let text = editor.text();
        let head = column.map_or_else(
            || first_non_blank(text, text.line_start_offset(row)),
            |column| Row::new(text, row, tab.tab_size).offset(column),
        );
        self.leave_visual(editor, head, cx);
    }

    pub(super) fn block_edit(
        &mut self,
        editor: &mut EditorState,
        request: BlockEditRequest<'_>,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let BlockEditRequest {
            span,
            key,
            replacement,
            reg,
        } = request;
        let tab = editor.tab_width();
        if matches!(key, 'd' | 'c' | 'y') {
            let slices = span.slices(editor.text(), tab).collect::<Vec<_>>();
            let edits = if key != 'y' {
                let edits = slices
                    .iter()
                    .filter(|slice| !slice.range.is_empty())
                    .map(|slice| slice.edit(""))
                    .collect::<Vec<_>>();
                if !self.allows_edits(&edits, cx) {
                    return;
                }
                edits
            } else {
                Vec::new()
            };
            self.write_register(
                Register::Block(
                    slices.iter().map(|slice| slice.selected.clone()).collect(),
                    span.right.map(|right| right - span.left),
                ),
                reg,
                key == 'y',
                cx,
            );
            if key == 'y' {
                self.highlight_yank(editor, slices.into_iter().map(|slice| slice.range), cx);
            }
            if key == 'c' {
                editor.begin_edit_transaction();
            }
            if !edits.is_empty() {
                self.apply_edits(editor, &edits, window, cx);
            }
        }
        let shape = span.shape();
        if matches!(key, 'c' | 'I' | 'A') {
            let mut insertion = span.insertion(key);
            if key == 'I' {
                let Some(first) = (insertion.first..=insertion.last)
                    .find(|row| Row::new(editor.text(), *row, tab).width >= span.left)
                else {
                    return;
                };
                insertion.first = first;
            }
            if key != 'c' {
                editor.begin_edit_transaction();
            }
            let row = Row::new(editor.text(), insertion.first, tab);
            let column = insertion.column.unwrap_or(row.width);
            let start = row.offset(column);
            if let Some(text) = replacement {
                let edits = insertion.edits(editor.text(), insertion.first, tab, text);
                self.apply_edits(editor, &edits, window, cx);
                let at = Row::new(editor.text(), span.first, tab).offset(span.left);
                self.leave_visual(editor, at, cx);
                editor.end_edit_transaction();
            } else {
                self.start_insert(editor, start, key, None, 1, cx);
                self.insert.as_mut().unwrap().block = Some((span, insertion));
            }
        } else {
            let at = Row::new(editor.text(), span.first, tab).offset(span.left);
            self.leave_visual(editor, at, cx);
            if key == 'd' {
                self.last_change = Some(Change::BlockEdit {
                    shape,
                    key,
                    text: String::new(),
                });
            }
        }
    }

    fn allows_edits(&self, edits: &[(Range<usize>, String)], cx: &App) -> bool {
        self.edit_guard.is_none()
            || self.allows_edit(
                &edits
                    .iter()
                    .map(|(range, _)| range.clone())
                    .collect::<Vec<_>>(),
                cx,
            )
    }

    pub(super) fn join(
        &mut self,
        editor: &mut EditorState,
        count: usize,
        spaced: bool,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let text = editor.text();
        let row = self.selection.map_or(
            text.offset_to_point(editor.cursor()).row,
            |(anchor, head)| text.offset_to_point(anchor.min(head)).row,
        );
        let edits = join_edits(text, row, count, spaced);
        if let Some((first, _)) = edits.first()
            && self.allows_edits(&edits, cx)
        {
            // Vim puts the cursor at the final join, after earlier corrections.
            let at = edits
                .iter()
                .take(edits.len() - 1)
                .fold(edits.last().unwrap().0.start, |at, (range, value)| {
                    at - range.len() + value.len()
                });
            let at = at.max(first.start);
            self.apply_edits(editor, &edits, window, cx);
            self.leave_visual(editor, at, cx);
            self.last_change = Some(Change::Join(count, spaced));
        }
    }

    pub(super) fn replace_selection_or_count(
        &mut self,
        editor: &mut EditorState,
        key: char,
        count: usize,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        if let Some(block) = self.block(editor) {
            if key == '\n' {
                return;
            }
            let shape = block.shape();
            self.replace_block(editor, block, key, shape, window, cx);
        } else {
            let motion = if self.mode.visual() {
                selection_motion(editor, self.mode)
            } else {
                Motion {
                    target: Target::Key('l'),
                    count,
                    explicit: true,
                }
            };
            let range = if self.mode.visual() {
                editor.selected_range()
            } else if let Some((range, _)) = motion.range(editor.text(), editor.cursor()) {
                if editor
                    .text()
                    .slice(range.clone())
                    .to_string()
                    .graphemes(true)
                    .count()
                    < count
                {
                    return;
                }
                range
            } else {
                return;
            };
            if let Some(at) = replace(self, editor, key, range, self.mode.visual(), window, cx) {
                self.leave_visual(editor, at, cx);
                self.last_change = Some(Change::Replace(key, motion));
            }
        }
    }

    fn replace_block(
        &mut self,
        editor: &mut EditorState,
        block: Block,
        key: char,
        shape: block::Shape,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let tab = editor.tab_width();
        let edits = block
            .slices(editor.text(), tab)
            .filter(|slice| !slice.range.is_empty())
            .map(|slice| {
                let value = key
                    .to_string()
                    .repeat(slice.selected.graphemes(true).count());
                slice.edit(&value)
            })
            .collect::<Vec<_>>();
        let at = Row::new(editor.text(), block.first, tab).offset(block.left);
        if self.allows_edits(&edits, cx) {
            self.apply_edits(editor, &edits, window, cx);
            self.leave_visual(editor, at, cx);
            self.last_change = Some(Change::BlockReplace(shape, key));
        }
    }

    pub(super) fn toggle_case(
        &mut self,
        editor: &mut EditorState,
        count: usize,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let motion = Motion {
            target: Target::Key('l'),
            count,
            explicit: true,
        };
        let Some((range, _)) = motion.range(editor.text(), editor.cursor()) else {
            return;
        };
        if range.is_empty() || !self.allows_edit(std::slice::from_ref(&range), cx) {
            return;
        }

        let value = editor.text().slice(range.clone()).to_string();
        let replacement = transform_case(&value, CaseOp::Toggle);
        let head = range.start + replacement.len();
        if value != replacement {
            self.apply_edits(editor, &[(range, replacement)], window, cx);
        }
        self.last_change = Some(Change::ToggleCase(count));
        self.leave_visual(editor, head, cx);
    }

    pub(super) fn case_selection(
        &mut self,
        editor: &mut EditorState,
        op: CaseOp,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        if let Some(block) = self.block(editor) {
            let shape = block.shape();
            self.apply_case_block(editor, op, block, shape, window, cx);
        } else {
            let motion = selection_motion(editor, self.mode);
            let range = editor.selected_range();
            self.apply_case_range(editor, op, range, CaseTarget::Motion(motion), window, cx);
        }
    }

    pub(super) fn case_motion(
        &mut self,
        editor: &mut EditorState,
        op: CaseOp,
        motion: Motion,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let at = editor.cursor();
        let Some((range, _)) = self.resolve_motion_range(editor, motion, at, cx) else {
            return;
        };
        self.apply_case_range(editor, op, range, CaseTarget::Motion(motion), window, cx);
    }

    fn apply_case_range(
        &mut self,
        editor: &mut EditorState,
        op: CaseOp,
        range: Range<usize>,
        target: CaseTarget,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        if range.is_empty() || !self.allows_edit(std::slice::from_ref(&range), cx) {
            self.leave_visual(editor, range.start, cx);
            return;
        }
        let value = editor.text().slice(range.clone()).to_string();
        let replacement = transform_case(&value, op);
        let start = range.start;
        if value != replacement {
            self.apply_edits(editor, &[(range, replacement)], window, cx);
        }
        self.last_change = Some(Change::Case(op, target));
        self.leave_visual(editor, start, cx);
    }

    fn apply_case_block(
        &mut self,
        editor: &mut EditorState,
        op: CaseOp,
        block: Block,
        shape: block::Shape,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let tab = editor.tab_width();
        let edits = block
            .slices(editor.text(), tab)
            .filter(|slice| !slice.range.is_empty())
            .map(|slice| slice.edit(&transform_case(&slice.selected, op)))
            .collect::<Vec<_>>();
        let at = Row::new(editor.text(), block.first, tab).offset(block.left);
        if self.allows_edits(&edits, cx) {
            self.apply_edits(editor, &edits, window, cx);
            self.leave_visual(editor, at, cx);
            self.last_change = Some(Change::Case(op, CaseTarget::Block(shape)));
        }
    }

    pub(super) fn comment_selection(
        &mut self,
        editor: &mut EditorState,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let text = editor.text();
        let (first, last) = if let Some(block) = self.block(editor) {
            (block.first, block.last)
        } else if let Some((anchor, head)) = self.selection {
            (
                text.offset_to_point(anchor.min(head)).row,
                text.offset_to_point(anchor.max(head)).row,
            )
        } else {
            let row = text.offset_to_point(editor.cursor()).row;
            (row, row)
        };
        let motion = Motion {
            target: Target::Lines,
            count: last - first + 1,
            explicit: true,
        };
        let start = text.line_start_offset(first);
        let end = row_boundary(text, last + 1);
        self.comment_range(editor, start..end, motion, window, cx);
    }

    pub(super) fn comment_motion(
        &mut self,
        editor: &mut EditorState,
        motion: Motion,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let at = editor.cursor();
        let Some((range, _)) = self.resolve_motion_range(editor, motion, at, cx) else {
            return;
        };
        let text = editor.text();
        let first = text.offset_to_point(range.start).row;
        let last = text
            .offset_to_point(previous(text, range.end).max(range.start))
            .row;
        let start = text.line_start_offset(first);
        let end = row_boundary(text, last + 1);
        self.comment_range(editor, start..end, motion, window, cx);
    }

    fn comment_range(
        &mut self,
        editor: &mut EditorState,
        range: Range<usize>,
        motion: Motion,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        if !self.allows_edit(std::slice::from_ref(&range), cx) {
            return;
        }
        let first_row = editor.text().offset_to_point(range.start).row;
        let revision = editor.document_revision();
        editor.set_selected_range(range, cx);
        editor.toggle_line_comment(window, cx);
        if editor.document_revision() != revision {
            self.last_change = Some(Change::Comment(motion));
        }
        let text = editor.text();
        let head = first_non_blank(text, text.line_start_offset(first_row.min(last_row(text))));
        self.leave_visual(editor, head, cx);
    }

    pub(super) fn increment_number(
        &mut self,
        editor: &mut EditorState,
        sign: i64,
        count: usize,
        progressive: bool,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let delta = sign.saturating_mul(count as i64);
        if self.mode.visual() {
            let (shape, is_block) = if let Some(block) = self.block(editor) {
                (SelectionShape::Lines(block.last - block.first + 1), true)
            } else {
                let Target::Selection(shape) = selection_motion(editor, self.mode).target else {
                    unreachable!()
                };
                (shape, false)
            };
            self.apply_increment_visual(
                editor,
                VisualIncrementRequest {
                    delta,
                    shape,
                    is_block,
                    progressive,
                },
                window,
                cx,
            );
            return;
        }
        self.apply_increment_normal(editor, delta, window, cx);
    }

    fn apply_increment_normal(
        &mut self,
        editor: &mut EditorState,
        delta: i64,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let at = editor.cursor();
        let text = editor.text();
        let row_start = line(text, at).start;
        let row_end = line_end(text, at);
        let slice = text.slice(row_start..row_end).to_string();
        let Some((local_range, replacement, cursor_local)) =
            increment_number_in_slice(&slice, at - row_start, delta)
        else {
            return;
        };
        let range = row_start + local_range.start..row_start + local_range.end;
        if !self.allows_edit(std::slice::from_ref(&range), cx) {
            return;
        }
        let head = row_start + cursor_local;
        self.apply_edits(editor, &[(range, replacement)], window, cx);
        move_cursor(editor, head, cx);
        self.last_change = Some(Change::Increment {
            delta,
            shape: None,
            progressive: false,
        });
    }

    fn apply_increment_visual(
        &mut self,
        editor: &mut EditorState,
        request: VisualIncrementRequest,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let VisualIncrementRequest {
            delta,
            shape,
            is_block,
            progressive,
        } = request;
        let text = editor.text();
        let mut edits = Vec::new();
        let mut step = 1i64;
        let head;
        if is_block && let Some(block) = self.block(editor) {
            let tab = editor.tab_width();
            head = Row::new(text, block.first, tab).offset(block.left);
            for slice in block.slices(text, tab) {
                if slice.range.is_empty() {
                    continue;
                }
                let d = if progressive {
                    delta.saturating_mul(step)
                } else {
                    delta
                };
                if let Some((local_range, replacement, _)) =
                    increment_number_in_slice(&slice.selected, 0, d)
                {
                    let mut updated = slice.selected.clone();
                    updated.replace_range(local_range, &replacement);
                    edits.push(slice.edit(&updated));
                    step += 1;
                }
            }
        } else {
            let range = if self.mode.visual() {
                editor.selected_range()
            } else if let Some((r, _)) = selection_range(text, editor.cursor(), shape) {
                r
            } else {
                return;
            };
            head = range.start;
            let first_row = text.offset_to_point(range.start).row;
            let last_row_ix = text
                .offset_to_point(previous(text, range.end).max(range.start))
                .row;
            for row in first_row..=last_row_ix {
                let row_start = text.line_start_offset(row);
                let row_end = line_end(text, row_start);
                let seg_start = if row == first_row {
                    range.start.max(row_start)
                } else {
                    row_start
                };
                let seg_end = if row == last_row_ix {
                    range.end.min(row_end)
                } else {
                    row_end
                };
                if seg_start >= seg_end {
                    continue;
                }
                let slice = text.slice(seg_start..seg_end).to_string();
                let d = if progressive {
                    delta.saturating_mul(step)
                } else {
                    delta
                };
                if let Some((local_range, replacement, _)) = increment_number_in_slice(&slice, 0, d)
                {
                    edits.push((
                        seg_start + local_range.start..seg_start + local_range.end,
                        replacement,
                    ));
                    step += 1;
                }
            }
        }
        if !edits.is_empty() && self.allows_edits(&edits, cx) {
            self.apply_edits(editor, &edits, window, cx);
            self.last_change = Some(Change::Increment {
                delta,
                shape: Some((shape, is_block)),
                progressive,
            });
        }
        self.leave_visual(editor, head, cx);
    }

    pub(super) fn surround(
        &mut self,
        editor: &mut EditorState,
        edit: SurroundEdit,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let origin = editor.cursor();
        let tab = editor.tab_width();
        let tab_settings = editor.tab_settings();
        let (edits, at) = match &edit {
            SurroundEdit::Add {
                motion,
                spec,
                visual_lines,
                multiline,
            } => {
                let Some((mut range, linewise)) = (if self.mode.visual() {
                    Some((editor.selected_range(), *visual_lines))
                } else {
                    self.resolve_motion_range(editor, *motion, origin, cx)
                }) else {
                    return;
                };
                let text = editor.text();
                let row_start = line(text, range.start).start;
                let line_indent = text
                    .slice(row_start..first_non_blank(text, row_start))
                    .to_string();
                if linewise && !*multiline {
                    range.start = first_non_blank(text, range.start);
                    range.end = line_end(text, previous(text, range.end));
                }
                if range.is_empty() {
                    return;
                }
                let at = range.start;
                if *multiline || *visual_lines {
                    let value = text.slice(range.clone()).to_string();
                    let result = spec.wrap_lines(
                        &value,
                        "",
                        &line_indent,
                        tab_settings,
                        surround::buffer_line_ending(text),
                        linewise,
                    );
                    (vec![(range, result)], at)
                } else {
                    let (open, close) = spec.delimiters("");
                    (vec![(at..at, open), (range.end..range.end, close)], at)
                }
            }
            SurroundEdit::Existing {
                from,
                to,
                count,
                multiline,
            } => {
                let text = editor.text();
                let Some(matched) = from.find(text, origin, *count) else {
                    return;
                };
                let at = matched.outer.start;
                match to {
                    None => {
                        let ranges = matched.deletion_ranges(text);
                        let at = ranges[0].start;
                        let edits = ranges
                            .into_iter()
                            .filter(|range| !range.is_empty())
                            .map(|range| (range, String::new()))
                            .collect();
                        (edits, at)
                    }
                    Some(to) if *multiline => {
                        let body = text.slice(matched.body_range(text, false)).to_string();
                        let row_start = line(text, at).start;
                        let line_indent = text
                            .slice(row_start..first_non_blank(text, row_start))
                            .to_string();
                        let value = to.wrap_lines(
                            &body,
                            &matched.attrs,
                            &line_indent,
                            tab_settings,
                            surround::buffer_line_ending(text),
                            false,
                        );
                        (vec![(matched.outer, value)], at)
                    }
                    Some(to) => {
                        let body = matched.body_range(text, false);
                        let (open, close) = to.delimiters(&matched.attrs);
                        (
                            vec![(at..body.start, open), (body.end..matched.outer.end, close)],
                            at,
                        )
                    }
                }
            }
            SurroundEdit::Block { shape, spec } => {
                let text = editor.text();
                let block = self.block(editor).unwrap_or_else(|| {
                    let row = text.offset_to_point(origin).row;
                    shape.at(row, Row::new(text, row, tab).column(origin), text)
                });
                let edits = block
                    .slices(text, tab)
                    .filter(|slice| !slice.range.is_empty())
                    .map(|slice| slice.edit(&spec.wrap(&slice.selected, "")))
                    .collect::<Vec<_>>();
                let at = edits.first().map_or(origin, |(range, _)| range.start);
                (edits, at)
            }
        };
        if !self.allows_edits(&edits, cx) {
            return;
        }
        self.apply_edits(editor, &edits, window, cx);
        self.leave_visual(editor, at, cx);
        self.last_change = Some(Change::Surround(edit));
    }

    pub(super) fn repeat(
        &mut self,
        editor: &mut EditorState,
        override_count: Option<usize>,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let Some(change) = self.last_change.clone() else {
            return;
        };
        let at = editor.cursor();
        self.goal_column = None;
        match change {
            Change::Delete(mut motion, reg) => {
                if let Some(c) = override_count {
                    motion.count = c;
                    motion.explicit = true;
                }
                self.run_operator(editor, 'd', motion, reg, window, cx);
            }
            Change::Indent(mut indent) => {
                if let Some(c) = override_count {
                    match &mut indent.target {
                        IndentTarget::Motion(motion) => {
                            motion.count = c;
                            motion.explicit = true;
                        }
                        IndentTarget::Block(_) => indent.levels = c,
                    }
                }
                self.indent(editor, indent, editor.cursor(), window, cx);
            }
            Change::Insert {
                key,
                mut motion,
                mut count,
                input,
            } => {
                if let Some(c) = override_count {
                    if let Some(m) = &mut motion {
                        m.count = c;
                        m.explicit = true;
                    } else {
                        count = c;
                    }
                }
                let edit = if let Some(motion) = motion {
                    let Some((range, linewise)) = self.resolve_motion_range(editor, motion, at, cx)
                    else {
                        return;
                    };
                    let insert = match &input {
                        InsertReplay::Text(text) => text,
                        InsertReplay::Steps(_) => "",
                    };
                    let edit = change_edit(editor.text(), range, linewise, insert);
                    if !self.allows_edit(std::slice::from_ref(&edit.0), cx) {
                        return;
                    }
                    Some(edit)
                } else {
                    None
                };
                editor.begin_edit_transaction();
                let head = if let Some(edit) = edit {
                    let start = edit.0.start;
                    self.apply_edits(editor, &[edit], window, cx);
                    match &input {
                        InsertReplay::Text(text) => start + text.len(),
                        InsertReplay::Steps(_) => {
                            editor.set_selected_range(start..start, cx);
                            self.replay_insert(editor, &input, window, cx);
                            editor.cursor()
                        }
                    }
                } else if let Some(start) = self.insert_point(editor, key, window, cx) {
                    editor.set_selected_range(start..start, cx);
                    if matches!(key, 'o' | 'O') {
                        let first_line = line(editor.text(), start).start;
                        let indent = leading_indent(editor.text(), first_line);
                        let continue_markup = start > first_line + indent.len();
                        let suffix = editor.text().len() - start;
                        self.replay_insert(editor, &input, window, cx);
                        if count <= 1 {
                            editor.cursor()
                        } else {
                            let end = editor
                                .text()
                                .len()
                                .saturating_sub(suffix)
                                .max(editor.cursor());
                            editor.set_selected_range(end..end, cx);
                            self.repeat_open_lines(
                                editor,
                                &input,
                                continue_markup,
                                count - 1,
                                &indent,
                                window,
                                cx,
                            )
                        }
                    } else if let InsertReplay::Text(text) = &input {
                        let value = text.repeat(count);
                        let end = start + value.len();
                        if self.allows_edit(&[start..start], cx) {
                            self.apply_edits(editor, &[(start..start, value)], window, cx);
                            end
                        } else {
                            start
                        }
                    } else {
                        for _ in 0..count.min(10_000) {
                            self.replay_insert(editor, &input, window, cx);
                        }
                        editor.cursor()
                    }
                } else {
                    at
                };
                editor.end_edit_transaction();
                move_cursor(
                    editor,
                    previous(editor.text(), head).max(line(editor.text(), head).start),
                    cx,
                );
            }
            Change::ReplaceMode { count, text } => {
                let count = override_count.unwrap_or(count);
                editor.begin_edit_transaction();
                let mut cur = at;
                for _ in 0..count.max(1) {
                    cur = self.apply_replace_str(editor, cur, &text, window, cx);
                }
                editor.end_edit_transaction();
                move_cursor(
                    editor,
                    previous(editor.text(), cur).max(line(editor.text(), cur).start),
                    cx,
                );
            }
            Change::Put(register, after, count, stay_after) => {
                self.put(
                    editor,
                    register,
                    after,
                    override_count.unwrap_or(count),
                    stay_after,
                    window,
                    cx,
                );
            }
            Change::IndentedPut(register, after, count) => {
                self.put_indented(
                    editor,
                    register,
                    after,
                    override_count.unwrap_or(count),
                    window,
                    cx,
                );
            }
            Change::VisualPut(register, shape) => {
                if let Some((range, linewise)) = selection_range(editor.text(), at, shape) {
                    self.put_visual(editor, register, range, linewise, shape, window, cx);
                }
            }
            Change::BlockPut(register, shape, count) => {
                let row = editor.text().offset_to_point(at).row;
                let col = Row::new(editor.text(), row, editor.tab_width()).column(at);
                let block = shape.at(row, col, editor.text());
                self.put_block(
                    editor,
                    register,
                    block,
                    override_count.unwrap_or(count),
                    window,
                    cx,
                );
            }
            Change::BlockEdit { shape, key, text } => {
                let row = editor.text().offset_to_point(at).row;
                let col = Row::new(editor.text(), row, editor.tab_width()).column(at);
                let block = shape.at(row, col, editor.text());
                self.block_edit(
                    editor,
                    BlockEditRequest {
                        span: block,
                        key,
                        replacement: Some(&text),
                        reg: None,
                    },
                    window,
                    cx,
                );
            }
            Change::BlockReplace(shape, key) => {
                let row = editor.text().offset_to_point(at).row;
                let col = Row::new(editor.text(), row, editor.tab_width()).column(at);
                let block = shape.at(row, col, editor.text());
                self.replace_block(editor, block, key, shape, window, cx);
            }
            Change::Join(count, spaced) => {
                self.join(
                    editor,
                    override_count.map_or(count, |c| c.max(2)),
                    spaced,
                    window,
                    cx,
                );
            }
            Change::Replace(key, mut motion) => {
                if let Some(c) = override_count {
                    motion.count = c;
                    motion.explicit = true;
                }
                if let Some((range, _)) = motion.range(editor.text(), at)
                    && (!matches!(motion.target, Target::Key('l'))
                        || editor
                            .text()
                            .slice(range.clone())
                            .to_string()
                            .graphemes(true)
                            .count()
                            == motion.count)
                    && let Some(at) = replace(
                        self,
                        editor,
                        key,
                        range,
                        matches!(motion.target, Target::Selection(_)),
                        window,
                        cx,
                    )
                {
                    move_cursor(editor, at, cx);
                }
            }
            Change::ToggleCase(count) => {
                self.toggle_case(editor, override_count.unwrap_or(count), window, cx);
            }
            Change::Case(op, target) => match target {
                CaseTarget::Motion(mut motion) => {
                    if let Some(c) = override_count {
                        motion.count = c;
                        motion.explicit = true;
                    }
                    self.case_motion(editor, op, motion, window, cx);
                }
                CaseTarget::Block(shape) => {
                    let row = editor.text().offset_to_point(at).row;
                    let col = Row::new(editor.text(), row, editor.tab_width()).column(at);
                    let block = shape.at(row, col, editor.text());
                    self.apply_case_block(editor, op, block, shape, window, cx);
                }
            },
            Change::Comment(mut motion) => {
                if let Some(c) = override_count {
                    motion.count = c;
                    motion.explicit = true;
                }
                self.comment_motion(editor, motion, window, cx);
            }
            Change::Increment {
                delta,
                shape,
                progressive,
            } => {
                let delta = override_count.map_or(delta, |c| delta.signum() * c as i64);
                if let Some((shape, is_block)) = shape {
                    self.apply_increment_visual(
                        editor,
                        VisualIncrementRequest {
                            delta,
                            shape,
                            is_block,
                            progressive,
                        },
                        window,
                        cx,
                    );
                } else {
                    self.apply_increment_normal(editor, delta, window, cx);
                }
            }
            Change::Surround(mut edit) => {
                if let Some(c) = override_count {
                    match &mut edit {
                        SurroundEdit::Add { motion, .. } => {
                            motion.count = c;
                            motion.explicit = true;
                        }
                        SurroundEdit::Existing { count, .. } => *count = c,
                        SurroundEdit::Block { .. } => {}
                    }
                }
                self.surround(editor, edit, window, cx);
            }
        }
    }

    pub(super) fn run_substitute(
        &mut self,
        editor: &mut EditorState,
        sub: SubstituteCommand,
        visual_rows: Option<(usize, usize)>,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let pattern_str = if sub.pattern.is_empty() {
            editor.search_session().query.clone()
        } else {
            sub.pattern.clone()
        };
        if pattern_str.is_empty() {
            return;
        }
        let case_insensitive = sub
            .case_insensitive
            .unwrap_or_else(|| editor.search_session().case_insensitive);
        let text = editor.text();
        let (first_row, last_row_ix) = if sub.all_lines {
            (0, last_row(text))
        } else if let Some((r1, r2)) = visual_rows {
            (r1.min(last_row(text)), r2.min(last_row(text)))
        } else {
            let row = text.offset_to_point(editor.cursor()).row;
            (row, row)
        };
        let Some(edits) = compute_substitute_edits(
            text,
            first_row..=last_row_ix,
            &pattern_str,
            &sub.replacement,
            sub.global,
            case_insensitive,
        ) else {
            return;
        };
        if edits.is_empty() || !self.allows_edits(&edits, cx) {
            return;
        }
        let last_edit_row = text.offset_to_point(edits.last().unwrap().0.start).row;
        self.apply_edits(editor, &edits, window, cx);
        let text = editor.text();
        let head = first_non_blank(
            text,
            text.line_start_offset(last_edit_row.min(last_row(text))),
        );
        self.leave_visual(editor, head, cx);
    }

    pub(super) fn read_register(
        &self,
        reg: Option<char>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Register> {
        match reg {
            Some('_') => None,
            Some('0') => self.registers.yank.clone(),
            Some(c @ ('a'..='z' | 'A'..='Z')) => {
                let idx = (c.to_ascii_lowercase() as u8 - b'a') as usize;
                self.registers.named[idx].clone()
            }
            Some('+' | '*' | '"') | None => {
                let item = cx.read_from_clipboard();
                if let Some(item) = &item
                    && item.entries().iter().any(clipboard_images::is_image)
                    && item.text().is_none()
                {
                    clipboard_images::show_paste_hint(window, cx);
                    return None;
                }
                let register = item.and_then(read_clipboard_register);
                if matches!(reg, Some('+' | '*')) {
                    register
                } else {
                    register.or_else(|| self.registers.unnamed.clone())
                }
            }
            _ => None,
        }
    }

    fn write_register(&mut self, value: Register, reg: Option<char>, is_yank: bool, cx: &App) {
        match reg {
            Some('_') => {}
            Some(c @ 'a'..='z') => {
                let idx = (c as u8 - b'a') as usize;
                self.registers.named[idx] = Some(value.clone());
                self.registers.unnamed = Some(value);
            }
            Some(c @ 'A'..='Z') => {
                let idx = (c as u8 - b'A') as usize;
                let merged = match self.registers.named[idx].take() {
                    Some(existing) => append_register(existing, value),
                    None => value,
                };
                self.registers.named[idx] = Some(merged.clone());
                self.registers.unnamed = Some(merged);
            }
            Some('+' | '*') => {
                write_clipboard_register(&value, cx);
                self.registers.unnamed = Some(value);
            }
            None | Some('"') => {
                if is_yank {
                    self.registers.yank = Some(value.clone());
                }
                write_clipboard_register(&value, cx);
                self.registers.unnamed = Some(value);
            }
            _ => {}
        }
    }
}

impl Source {
    pub(super) fn put(
        &mut self,
        editor: &mut EditorState,
        register: Register,
        after: bool,
        count: usize,
        stay_after: bool,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        if let Some(block) = self.block(editor) {
            self.put_block(editor, register, block, count, window, cx);
            return;
        }
        if self.mode.visual() {
            let range = editor.selected_range();
            let Target::Selection(shape) = selection_motion(editor, self.mode).target else {
                unreachable!()
            };
            let register = match register {
                Register::Characters(value) => Register::Characters(value.repeat(count)),
                Register::Lines(value) => Register::Lines(linewise_value(&value, count)),
                Register::Block(rows, width) => Register::Block(
                    rows.iter()
                        .map(|row| block::repeated(row, width, count))
                        .collect(),
                    width.map(|width| width * count),
                ),
            };
            self.put_visual(
                editor,
                register,
                range,
                self.mode == Mode::VisualLine,
                shape,
                window,
                cx,
            );
            return;
        }
        match &register {
            Register::Characters(value) => self.paste(
                editor,
                &value.repeat(count),
                false,
                after,
                stay_after,
                window,
                cx,
            ),
            Register::Lines(value) => self.paste(
                editor,
                &linewise_value(value, count),
                true,
                after,
                stay_after,
                window,
                cx,
            ),
            Register::Block(rows, width) => {
                let at = editor.cursor();
                let head = if after {
                    next(editor.text(), at).min(line_end(editor.text(), at))
                } else {
                    at
                };
                let edits = block::put(
                    editor.text(),
                    at,
                    rows,
                    *width,
                    count,
                    after,
                    editor.tab_width(),
                );
                if self.allows_edits(&edits, cx) {
                    self.apply_edits(editor, &edits, window, cx);
                    move_cursor(editor, head, cx);
                }
            }
        }
        self.last_change = Some(Change::Put(register, after, count, stay_after));
    }

    pub(super) fn put_indented(
        &mut self,
        editor: &mut EditorState,
        register: Register,
        after: bool,
        count: usize,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let text = editor.text();
        let at = editor.cursor();
        let row_start = line(text, at).start;
        let target_indent = text
            .slice(row_start..first_non_blank(text, row_start))
            .to_string();
        let raw = match &register {
            Register::Characters(s) | Register::Lines(s) => s.clone(),
            Register::Block(rows, _) => rows.join("\n"),
        };
        let reindented = reindent_lines(&raw, &target_indent);
        let value = linewise_value(&reindented, count);
        self.paste(editor, &value, true, after, false, window, cx);
        let head = first_non_blank(editor.text(), editor.cursor());
        move_cursor(editor, head, cx);
        self.last_change = Some(Change::IndentedPut(register, after, count));
    }

    fn paste(
        &mut self,
        editor: &mut EditorState,
        value: &str,
        linewise: bool,
        after: bool,
        stay_after: bool,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let at = editor.cursor();
        let text = editor.text();
        let row = line(text, at);
        let (offset, inserted, head, after_end) = if linewise {
            let value = value.strip_suffix('\n').unwrap_or(value);
            if after && line_end(text, at) == text.len() {
                let ins = format!("\n{value}");
                let end = row.end + ins.len();
                (row.end, ins, row.end + 1, end)
            } else {
                let offset = if after { row.end } else { row.start };
                let ins = format!("{value}\n");
                let end = offset + ins.len();
                (offset, ins, offset, end)
            }
        } else {
            let offset = if after {
                next(text, at).min(line_end(text, at))
            } else {
                at
            };
            let end = offset + value.len();
            (offset, value.to_owned(), end, end)
        };
        let edit = (offset..offset, inserted);
        if !self.allows_edit(std::slice::from_ref(&edit.0), cx) {
            return;
        }
        self.apply_edits(editor, &[edit], window, cx);
        let target = if stay_after {
            if linewise {
                after_end.min(editor.text().len())
            } else {
                after_end.min(line_end(editor.text(), after_end))
            }
        } else if linewise {
            head
        } else {
            previous(editor.text(), head)
        };
        move_cursor(editor, target, cx);
    }

    fn put_visual(
        &mut self,
        editor: &mut EditorState,
        register: Register,
        range: Range<usize>,
        linewise: bool,
        shape: SelectionShape,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        if !self.allows_edit(std::slice::from_ref(&range), cx) {
            return;
        }
        let at = range.start;
        if let Register::Block(rows, width) = &register
            && !linewise
        {
            editor.begin_edit_transaction();
            self.apply_edits(editor, &[(range, String::new())], window, cx);
            let edits = block::put(
                editor.text(),
                at,
                rows,
                *width,
                1,
                false,
                editor.tab_width(),
            );
            self.apply_edits(editor, &edits, window, cx);
            editor.end_edit_transaction();
            self.leave_visual(editor, at, cx);
        } else {
            let (value, is_lines) = match &register {
                Register::Characters(value) => (value.clone(), linewise),
                Register::Lines(value) => (linewise_value(value, 1), true),
                Register::Block(rows, _) => (rows.join("\n"), true),
            };
            let value = if linewise {
                if editor.text().char_at(previous(editor.text(), range.end)) == Some('\n') {
                    linewise_value(&value, 1)
                } else {
                    value.strip_suffix('\n').unwrap_or(&value).to_owned()
                }
            } else if is_lines {
                let body = linewise_value(&value, 1);
                if range.start == line(editor.text(), at).start {
                    body
                } else {
                    format!("\n{body}")
                }
            } else {
                value
            };
            let head = at + value.len();
            self.apply_edits(editor, &[(range, value)], window, cx);
            self.leave_visual(
                editor,
                if is_lines {
                    first_non_blank(editor.text(), at)
                } else {
                    previous(editor.text(), head).max(at)
                },
                cx,
            );
        }
        self.last_change = Some(Change::VisualPut(register, shape));
    }

    fn put_block(
        &mut self,
        editor: &mut EditorState,
        register: Register,
        span: Block,
        count: usize,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        let tab = editor.tab_width();
        let text = editor.text();
        let slices = span.slices(text, tab).collect::<Vec<_>>();
        let mut edits = Vec::new();
        match &register {
            Register::Lines(value) => {
                edits.extend(
                    slices
                        .iter()
                        .filter(|slice| !slice.range.is_empty())
                        .map(|slice| slice.edit("")),
                );
                let at = row_boundary(text, span.last + 1);
                let value = linewise_value(value, count);
                let value = if at == text.len() && text.char_at(previous(text, at)) != Some('\n') {
                    format!("\n{}", value.strip_suffix('\n').unwrap_or(&value))
                } else {
                    value
                };
                edits.push((at..at, value));
            }
            Register::Characters(_) | Register::Block(_, _) => {
                let rows;
                let (values, width) = match &register {
                    Register::Characters(value) => {
                        rows = value.split('\n').map(str::to_owned).collect::<Vec<_>>();
                        (rows.as_slice(), None)
                    }
                    Register::Block(rows, width) => (rows.as_slice(), *width),
                    Register::Lines(_) => unreachable!(),
                };
                for (index, slice) in slices.iter().enumerate() {
                    let value = if matches!(register, Register::Characters(_)) && values.len() == 1
                    {
                        values.first()
                    } else {
                        values.get(index)
                    };
                    if let Some(value) = value {
                        let value = block::repeated(value, width, count);
                        if slice.range.is_empty() && !value.is_empty() {
                            let row = Row::new(text, span.first + index, tab);
                            edits.extend(row.insert(Some(span.left), true, &value));
                        } else if !slice.range.is_empty() {
                            edits.push(slice.edit(&value));
                        }
                    } else if !slice.range.is_empty() {
                        edits.push(slice.edit(""));
                    }
                }
                if values.len() > slices.len() {
                    edits.extend(block::put_at_column(
                        text,
                        span.last + 1,
                        span.left,
                        &values[slices.len()..],
                        width,
                        count,
                        tab,
                    ));
                }
            }
        }
        if !self.allows_edits(&edits, cx) {
            return;
        }
        self.apply_edits(editor, &edits, window, cx);
        let at = Row::new(editor.text(), span.first, tab).offset(span.left);
        self.leave_visual(editor, at, cx);
        self.last_change = Some(Change::BlockPut(register, span.shape(), count));
    }
}

fn adjust_offset(
    offset: usize,
    edits: impl Iterator<Item = (Range<usize>, usize)>,
    after_insert: bool,
) -> usize {
    let mut delta = 0isize;
    for (range, replacement_len) in edits {
        if offset < range.start || (offset == range.start && range.is_empty() && !after_insert) {
            break;
        }
        if offset < range.end {
            return range.start.saturating_add_signed(delta)
                + replacement_len.min(offset - range.start);
        }
        delta += replacement_len as isize - range.len() as isize;
    }
    offset.saturating_add_signed(delta)
}

fn append_register(existing: Register, added: Register) -> Register {
    match (existing, added) {
        (Register::Lines(mut a), Register::Lines(b)) => {
            if !a.ends_with('\n') {
                a.push('\n');
            }
            a.push_str(&b);
            Register::Lines(a)
        }
        (Register::Lines(mut a), Register::Characters(b)) => {
            if !a.ends_with('\n') {
                a.push('\n');
            }
            a.push_str(&b);
            Register::Lines(a)
        }
        (Register::Characters(mut a), Register::Lines(b)) => {
            if !a.ends_with('\n') {
                a.push('\n');
            }
            a.push_str(&b);
            Register::Lines(a)
        }
        (Register::Characters(mut a), Register::Characters(b)) => {
            a.push_str(&b);
            Register::Characters(a)
        }
        (Register::Block(mut a, wa), Register::Block(b, wb)) => {
            a.extend(b);
            Register::Block(a, wa.zip(wb).map(|(x, y)| x.max(y)))
        }
        (a, b) => {
            let mut s = super::register_as_text(&a);
            s.push_str(&super::register_as_text(&b));
            Register::Characters(s)
        }
    }
}

impl InsertRecording {
    fn new(session: &InsertSession) -> Self {
        Self {
            steps: Vec::new(),
            baseline: session.baseline.clone(),
            start: session.start,
            revision: session.revision,
        }
    }

    fn record_edit(&mut self, editor: &EditorState) {
        let current = editor.text();
        let selection = editor.selected_range();
        let anchor = self.baseline.byte_to_char_idx(self.start);
        let (prefix, suffix) = if editor.document_revision() == self.revision {
            if selection == (self.start..self.start) {
                return;
            }
            (anchor, self.baseline.len_chars() - anchor)
        } else if inserted_range(&self.baseline, self.start, current).is_some() {
            (anchor, self.baseline.len_chars() - anchor)
        } else {
            // Keep the common text on both sides of the insertion anchor when
            // possible. A deletion of auto-generated markup can start before it.
            let prefix = self
                .baseline
                .slice(..self.start)
                .chars()
                .zip(current.chars())
                .take_while(|(before, after)| before == after)
                .count();
            let suffix = self
                .baseline
                .chars_at(self.baseline.len())
                .reversed()
                .zip(current.chars_at(current.len()).reversed())
                .take((self.baseline.len_chars() - anchor).min(current.len_chars() - prefix))
                .take_while(|(before, after)| before == after)
                .count();
            (prefix, suffix)
        };
        let before_end = self.baseline.len_chars() - suffix;
        let after_end = current.len_chars() - suffix;
        let relative = |offset| current.byte_to_char_idx(offset) as isize - prefix as isize;
        self.steps.push(InsertStep::Edit {
            range: (prefix as isize - anchor as isize)..(before_end as isize - anchor as isize),
            value: current
                .slice(current.char_to_byte_idx(prefix)..current.char_to_byte_idx(after_end))
                .to_string(),
            selection: relative(selection.start)..relative(selection.end),
            reversed: editor.is_selection_reversed(),
        });
    }
}

fn inserted_range(baseline: &Rope, start: usize, text: &Rope) -> Option<Range<usize>> {
    let end = text.len().checked_sub(baseline.len() - start)?;
    (end >= start
        && text.is_char_boundary(start)
        && text.is_char_boundary(end)
        && text.slice(..start) == baseline.slice(..start)
        && text.slice(end..) == baseline.slice(start..))
    .then_some(start..end)
}

fn leading_indent(text: &Rope, start: usize) -> String {
    text.slice(start..)
        .chars()
        .take_while(|c| matches!(c, ' ' | '\t'))
        .collect()
}

fn insert_word_class(ch: Option<char>) -> u8 {
    match ch {
        None => 0,
        Some(ch) if ch.is_whitespace() => 0,
        Some(ch) if ch.is_alphanumeric() || ch == '_' => 1,
        Some(_) => 2,
    }
}

fn transform_case(value: &str, op: CaseOp) -> String {
    let mut replacement = String::with_capacity(value.len());
    for glyph in value.graphemes(true) {
        let mut chars = glyph.chars();
        let ch = chars.next().unwrap();
        match op {
            CaseOp::Lower => replacement.extend(ch.to_lowercase()),
            CaseOp::Upper => replacement.extend(ch.to_uppercase()),
            CaseOp::Toggle => {
                if ch.is_uppercase() {
                    replacement.extend(ch.to_lowercase());
                } else {
                    replacement.extend(ch.to_uppercase());
                }
            }
        }
        replacement.push_str(chars.as_str());
    }
    replacement
}

fn reindent_lines(value: &str, target_indent: &str) -> String {
    let stripped = value.strip_suffix('\n').unwrap_or(value);
    let lines: Vec<&str> = stripped.split('\n').collect();
    let min_indent = lines
        .iter()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.len() - line.trim_start_matches([' ', '\t']).len())
        .min()
        .unwrap_or(0);
    lines
        .into_iter()
        .map(|line| {
            if line.trim().is_empty() {
                String::new()
            } else {
                format!("{target_indent}{}", &line[min_indent.min(line.len())..])
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Finds the first number at or after `col_byte` in `slice`, adds `delta`, and
/// returns `(byte_range, formatted_replacement, cursor_byte_offset_on_last_digit)`.
pub(super) fn increment_number_in_slice(
    slice: &str,
    col_byte: usize,
    delta: i64,
) -> Option<(Range<usize>, String, usize)> {
    let bytes = slice.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i < len {
        // Check hex 0x / 0X
        if bytes[i] == b'0'
            && matches!(bytes.get(i + 1), Some(b'x' | b'X'))
            && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit)
        {
            let prefix = &slice[i..i + 2];
            let digits_start = i + 2;
            let mut end = digits_start;
            while end < len && bytes[end].is_ascii_hexdigit() {
                end += 1;
            }
            if end > col_byte {
                let digits = &slice[digits_start..end];
                let val = u64::from_str_radix(digits, 16).ok()?;
                let next_val = (val as i128 + delta as i128).rem_euclid(1i128 << 64) as u64;
                let upper = digits.bytes().any(|b| b.is_ascii_uppercase());
                let pad_width = if digits.starts_with('0') && digits.len() > 1 {
                    digits.len()
                } else {
                    0
                };
                let formatted = if upper {
                    if pad_width > 0 {
                        format!("{prefix}{next_val:0pad_width$X}")
                    } else {
                        format!("{prefix}{next_val:X}")
                    }
                } else if pad_width > 0 {
                    format!("{prefix}{next_val:0pad_width$x}")
                } else {
                    format!("{prefix}{next_val:x}")
                };
                let cursor = i + formatted.len().saturating_sub(1);
                return Some((i..end, formatted, cursor));
            }
            i = end;
            continue;
        }
        // Check binary 0b / 0B
        if bytes[i] == b'0'
            && matches!(bytes.get(i + 1), Some(b'b' | b'B'))
            && bytes.get(i + 2).is_some_and(|b| matches!(b, b'0' | b'1'))
        {
            let prefix = &slice[i..i + 2];
            let digits_start = i + 2;
            let mut end = digits_start;
            while end < len && matches!(bytes[end], b'0' | b'1') {
                end += 1;
            }
            if end > col_byte {
                let digits = &slice[digits_start..end];
                let val = u64::from_str_radix(digits, 2).ok()?;
                let next_val = (val as i128 + delta as i128).rem_euclid(1i128 << 64) as u64;
                let pad_width = if digits.starts_with('0') && digits.len() > 1 {
                    digits.len()
                } else {
                    0
                };
                let formatted = if pad_width > 0 {
                    format!("{prefix}{next_val:0pad_width$b}")
                } else {
                    format!("{prefix}{next_val:b}")
                };
                let cursor = i + formatted.len().saturating_sub(1);
                return Some((i..end, formatted, cursor));
            }
            i = end;
            continue;
        }
        // Check decimal (optional leading '-')
        let signed_start = if bytes[i] == b'-' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
            Some((i, i + 1))
        } else if bytes[i].is_ascii_digit() {
            Some((i, i))
        } else {
            None
        };
        if let Some((start, digits_start)) = signed_start {
            let mut end = digits_start;
            while end < len && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if end > col_byte {
                let digits = &slice[digits_start..end];
                let parsed = slice[start..end].parse::<i128>().ok()?;
                let next_val = parsed + delta as i128;
                let pad_width = if digits.starts_with('0') && digits.len() > 1 {
                    digits.len()
                } else {
                    0
                };
                let formatted = if pad_width > 0 {
                    if next_val < 0 {
                        format!("-{:0pad_width$}", next_val.unsigned_abs())
                    } else {
                        format!("{:0pad_width$}", next_val)
                    }
                } else {
                    format!("{next_val}")
                };
                let cursor = start + formatted.len().saturating_sub(1);
                return Some((start..end, formatted, cursor));
            }
            i = end;
            continue;
        }
        i += 1;
    }
    None
}

pub(super) fn compute_substitute_edits(
    text: &Rope,
    rows: std::ops::RangeInclusive<usize>,
    pattern: &str,
    replacement: &str,
    global: bool,
    case_insensitive: bool,
) -> Option<Vec<(Range<usize>, String)>> {
    let regex = regex::RegexBuilder::new(pattern)
        .case_insensitive(case_insensitive)
        .build()
        .ok()?;
    let mut edits = Vec::new();
    for row in rows {
        let start = text.line_start_offset(row);
        let end = line_end(text, start);
        let content = text.slice(start..end).to_string();
        let replaced = if global {
            regex.replace_all(&content, replacement)
        } else {
            regex.replace(&content, replacement)
        };
        if replaced != content {
            edits.push((start..end, replaced.into_owned()));
        }
    }
    Some(edits)
}

fn linewise_value(value: &str, count: usize) -> String {
    if value.ends_with('\n') {
        value.repeat(count)
    } else {
        format!("{value}\n").repeat(count)
    }
}

fn read_clipboard_register(item: ClipboardItem) -> Option<Register> {
    let value = item.text()?;
    Some(match item.metadata().map(String::as_str) {
        Some(LINEWISE) => Register::Lines(value),
        Some(tag) if tag.starts_with(BLOCKWISE) => {
            let width = tag[BLOCKWISE.len()..].parse().ok();
            Register::Block(value.split('\n').map(str::to_owned).collect(), width)
        }
        _ => Register::Characters(value),
    })
}

fn write_clipboard_register(register: &Register, cx: &App) {
    let item = match register {
        Register::Characters(value) => ClipboardItem::new_string(value.clone()),
        Register::Lines(value) => {
            ClipboardItem::new_string_with_metadata(value.clone(), LINEWISE.into())
        }
        Register::Block(rows, width) => {
            let width = width.map_or_else(String::new, |width| width.to_string());
            ClipboardItem::new_string_with_metadata(rows.join("\n"), format!("{BLOCKWISE}{width}"))
        }
    };
    cx.write_to_clipboard(item);
}

fn delete_range(text: &Rope, mut range: Range<usize>, linewise: bool) -> Range<usize> {
    if linewise
        && range.end == text.len()
        && range.start > 0
        && !text.slice(range.clone()).to_string().ends_with('\n')
    {
        range.start = previous(text, range.start);
    }
    range
}

fn change_edit(
    text: &Rope,
    range: Range<usize>,
    linewise: bool,
    value: &str,
) -> (Range<usize>, String) {
    let indent_end = if linewise {
        let first = first_non_blank(text, range.start);
        if first == range.start
            && text
                .char_at(first)
                .is_some_and(|ch| matches!(ch, ' ' | '\t'))
        {
            line_end(text, first)
        } else {
            first
        }
    } else {
        range.start
    };
    let newline = if linewise
        && range.end > range.start
        && text.char_at(previous(text, range.end)) == Some('\n')
    {
        "\n"
    } else {
        ""
    };
    (indent_end..range.end, format!("{value}{newline}"))
}

fn join_edits(text: &Rope, row: usize, count: usize, spaced: bool) -> Vec<(Range<usize>, String)> {
    let end_row = row.saturating_add(count - 1).min(last_row(text));
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    let mut last = None;
    for row in row..end_row {
        let start = text.line_start_offset(row);
        let end = line_end(text, start);
        let next = text.line_start_offset(row + 1);
        let next_end = line_end(text, next);
        let next_start = if spaced {
            next + text
                .slice(next..next_end)
                .chars()
                .take_while(|ch| matches!(ch, ' ' | '\t'))
                .count()
        } else {
            next
        };
        if end > start {
            last = Some(previous(text, end));
        }
        let head = text.char_at(next_start);
        let space = spaced
            && next_start < next_end
            && head != Some(')')
            && last
                .and_then(|at| text.char_at(at))
                .is_some_and(|ch| !matches!(ch, ' ' | '\t'));
        if let Some((range, _)) = edits.last_mut().filter(|(range, _)| range.end == end) {
            range.end = next_start;
            if space {
                edits.last_mut().unwrap().1.push(' ');
            }
        } else {
            edits.push((
                end..next_start,
                if space { " ".to_owned() } else { String::new() },
            ));
        }
    }
    edits
}

fn replace(
    vim: &mut Source,
    editor: &mut EditorState,
    key: char,
    range: Range<usize>,
    visual: bool,
    window: &mut Window,
    cx: &mut Context<EditorState>,
) -> Option<usize> {
    if range.is_empty() || !vim.allows_edit(std::slice::from_ref(&range), cx) {
        return None;
    }
    let value = editor.text().slice(range.clone()).to_string();
    let replacement = if key == '\n' && !visual {
        let start = line(editor.text(), range.start).start;
        let indent = editor
            .text()
            .slice(start..first_non_blank(editor.text(), start))
            .to_string();
        format!("\n{indent}")
    } else {
        let mut replacement = String::new();
        for glyph in value.graphemes(true) {
            if matches!(glyph, "\n" | "\r\n") {
                replacement.push_str(glyph);
            } else {
                replacement.push(key);
            }
        }
        replacement
    };
    let start = range.start;
    let end = start + replacement.len();
    vim.apply_edits(editor, &[(range, replacement)], window, cx);
    Some(if visual {
        start
    } else if key == '\n' {
        end
    } else {
        previous(editor.text(), end)
    })
}

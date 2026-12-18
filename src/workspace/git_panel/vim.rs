use std::path::{Path, PathBuf};

use gpui::*;
use gpui_component::{
    diff::DiffLinePosition,
    input::{self, EditorState, RopeExt as _},
};

use super::{GitPanel, review::has_live_target};
use crate::session::{FilePosition, GitHistoryPane, SourceLocation};
use crate::workspace::{
    CopyPathAndLine, DiffSource, DocumentNavigation, SaveFile, SourcePosition,
    session::{restore_file_selection, source_file_position},
    vim::{
        plain_key,
        source::{Action, EditGuard, Find, Mode, Source},
    },
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Column {
    #[default]
    Modified,
    Original,
    Snapshot,
    Conflict,
}

pub(super) struct DiffVim {
    enabled: bool,
    columns: [Source; 4],
    active: Column,
    hunk_prefix: Option<char>,
    find: Option<Find>,
    insert_source: Option<Entity<EditorState>>,
}

impl DiffVim {
    pub(super) fn new(guard: EditGuard) -> Self {
        let mut columns = std::array::from_fn(|_| Source::default());
        columns[Column::Modified as usize].set_edit_guard(guard);
        Self {
            enabled: false,
            columns,
            active: Column::Modified,
            hunk_prefix: None,
            find: None,
            insert_source: None,
        }
    }
}

impl GitPanel {
    fn diff_editor(&self, column: Column) -> Option<&Entity<EditorState>> {
        match column {
            Column::Original => Some(self.editor.original_state()),
            Column::Modified => Some(self.editor.modified_state()),
            Column::Snapshot => self.snapshot.as_ref()?.editor.as_ref(),
            Column::Conflict => self
                .conflict
                .file
                .as_ref()
                .and_then(|_| self.conflict.editor.as_ref()),
        }
    }

    fn focused_diff_column(&self, window: &Window, cx: &App) -> Option<Column> {
        let editor = self.search_editor(window, cx);
        if !editor.read(cx).focus_handle(cx).is_focused(window) {
            return None;
        }
        if self.snapshot.is_some() {
            return self.diff_editor(Column::Snapshot).map(|_| Column::Snapshot);
        }
        if self.conflict.file.is_some() {
            return self.diff_editor(Column::Conflict).map(|_| Column::Conflict);
        }
        self.review.as_ref()?;
        Some(if &editor == self.editor.original_state() {
            Column::Original
        } else {
            Column::Modified
        })
    }

    fn conflict_editor_locked(&self) -> bool {
        self.conflict.file.is_none() || self.conflict.editor.is_none() || self.conflict.locked
    }

    pub(in crate::workspace) fn navigation_history_location(
        &self,
        window: &Window,
        cx: &App,
    ) -> SourceLocation {
        let pane = if let Some(column) = self.focused_diff_column(window, cx) {
            match column {
                Column::Original => GitHistoryPane::Original,
                Column::Modified => GitHistoryPane::Modified,
                Column::Snapshot => GitHistoryPane::Snapshot,
                Column::Conflict => GitHistoryPane::Review,
            }
        } else if self.history_focus.is_focused(window) {
            GitHistoryPane::History
        } else if self.vim.focus.is_focused(window) {
            GitHistoryPane::ChangedFiles
        } else {
            GitHistoryPane::Review
        };
        let position = self
            .history_diff_editor(pane)
            .map(|editor| source_file_position(editor.read(cx), None));
        SourceLocation {
            path: if pane == GitHistoryPane::ChangedFiles {
                self.vim.path.as_deref().map(PathBuf::from)
            } else {
                None
            },
            position,
            document: None,
            editor_preview: None,
            git: Some(pane),
        }
    }

    pub(in crate::workspace) fn restore_history_location(
        &mut self,
        pane: GitHistoryPane,
        path: Option<&Path>,
        position: Option<FilePosition>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.history_diff_editor(pane) {
            editor.update(cx, |editor, cx| {
                if let Some(position) = position {
                    use gpui_component::input::Position;
                    restore_file_selection(editor, position, cx);
                    editor.scroll_to_viewport_anchor(
                        Position::new(position.top.0, position.top.1),
                        px(position.inset),
                        px(position.horizontal),
                        false,
                        cx,
                    );
                }
                editor.focus(window, cx);
            });
            return;
        }
        match pane {
            GitHistoryPane::History => self.history_focus.focus(window, cx),
            GitHistoryPane::ChangedFiles => {
                self.focus_vim_file_tree_at(path.and_then(Path::to_str), window, cx);
            }
            _ => self.focus(window, cx),
        }
    }

    fn history_diff_editor(&self, pane: GitHistoryPane) -> Option<&Entity<EditorState>> {
        let column = match pane {
            GitHistoryPane::Original => Column::Original,
            GitHistoryPane::Modified => Column::Modified,
            GitHistoryPane::Snapshot => Column::Snapshot,
            _ => return None,
        };
        self.diff_editor(column)
    }

    pub(super) fn observe_vim_diff(
        editor: &Entity<EditorState>,
        column: Column,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> [Subscription; 4] {
        let focus = editor.read(cx).focus_handle(cx);
        [
            cx.on_focus(&focus, window, move |panel, _, cx| {
                if panel.vim.diff_vim.enabled && panel.vim.diff_vim.active != column {
                    panel.vim.diff_vim.active = column;
                    App::notify(cx, panel.workspace.entity_id());
                }
            }),
            cx.on_focus_out(&focus, window, |panel, _, _, cx| {
                panel.finish_diff_insert_history(cx);
                if panel.clear_diff_vim_keys() {
                    App::notify(cx, panel.workspace.entity_id());
                }
            }),
            cx.observe_in(editor, window, move |panel, editor, window, cx| {
                if !panel.vim.diff_vim.enabled
                    || !editor.read(cx).focus_handle(cx).is_focused(window)
                {
                    return;
                }
                let vim = &mut panel.vim.diff_vim.columns[column as usize];
                if vim.sync_selection(editor.read(cx)) {
                    editor.update(cx, |editor, cx| vim.adopt_selection(editor, cx));
                    App::notify(cx, panel.workspace.entity_id());
                }
            }),
            cx.subscribe(
                editor,
                move |panel, editor, event: &gpui_component::input::InputEditsEvent, cx| {
                    panel.vim.diff_vim.columns[column as usize]
                        .track_input_edits(event, editor.read(cx));
                },
            ),
        ]
    }

    pub(super) fn vim_tree_keyboard_focused(&self, window: &Window) -> bool {
        self.vim.diff_vim.enabled && self.vim.focus.is_focused(window)
    }

    pub(in crate::workspace) fn set_diff_vim(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.vim.diff_vim.enabled = enabled;
        if !enabled {
            self.vim.blur = None;
            if self.vim.path.take().is_some() {
                App::notify(cx, self.tree_pane.entity_id());
            }
        }
        self.reset_diff_vim(cx);
    }

    pub(super) fn reset_diff_vim(&mut self, cx: &mut Context<Self>) {
        self.finish_diff_insert_history(cx);
        self.vim.diff_vim.find = None;
        self.vim.diff_vim.hunk_prefix = None;
        let enabled = self.vim.diff_vim.enabled;
        for column in [
            Column::Original,
            Column::Modified,
            Column::Snapshot,
            Column::Conflict,
        ] {
            if let Some(editor) = self.diff_editor(column).cloned() {
                self.vim.diff_vim.columns[column as usize].reset(&editor, cx);
                editor.update(cx, |editor, cx| editor.set_modal_editing(enabled, cx));
            }
        }
        App::notify(cx, self.review_pane.entity_id());
    }

    pub(super) fn focus_loaded_vim_diff(&self, window: &mut Window, cx: &mut App) {
        if self.vim.diff_vim.enabled && self.focus.is_focused(window) {
            self.editor.focus(window, cx);
        }
    }

    pub(super) fn group_diff_insert_history(&mut self, editor: &Entity<EditorState>, cx: &mut App) {
        if self.vim.diff_vim.columns[Column::Modified as usize].mode() == Mode::Insert
            && self.vim.diff_vim.insert_source.as_ref() != Some(editor)
        {
            self.finish_diff_insert_history(cx);
            editor.update(cx, |editor, _| editor.begin_edit_transaction());
            self.vim.diff_vim.insert_source = Some(editor.clone());
        }
    }

    fn finish_diff_insert_history(&mut self, cx: &mut App) {
        if let Some(editor) = self.vim.diff_vim.insert_source.take() {
            editor.update(cx, |editor, _| editor.end_edit_transaction());
        }
    }

    pub(super) fn install_snapshot_vim(
        &mut self,
        editor: &Entity<EditorState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> [Subscription; 4] {
        self.vim.diff_vim.columns[Column::Snapshot as usize] = Source::default();
        self.vim.diff_vim.find = None;
        editor.update(cx, |editor, cx| {
            editor.set_modal_editing(self.vim.diff_vim.enabled, cx)
        });
        Self::observe_vim_diff(editor, Column::Snapshot, window, cx)
    }

    pub(super) fn install_conflict_vim(
        &mut self,
        editor: &Entity<EditorState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> [Subscription; 4] {
        self.vim.diff_vim.columns[Column::Conflict as usize] = Source::default();
        self.vim.diff_vim.find = None;
        editor.update(cx, |editor, cx| {
            editor.set_modal_editing(self.vim.diff_vim.enabled, cx)
        });
        Self::observe_vim_diff(editor, Column::Conflict, window, cx)
    }

    pub(in crate::workspace) fn clear_diff_vim_keys(&mut self) -> bool {
        let mut changed = self.vim.diff_vim.hunk_prefix.take().is_some();
        for vim in &mut self.vim.diff_vim.columns {
            changed |= vim.clear_pending();
        }
        changed
    }

    pub(in crate::workspace) fn vim_diff_accepts_leader(&self, window: &Window, cx: &App) -> bool {
        self.focused_diff_column(window, cx).is_some_and(|column| {
            self.vim.diff_vim.hunk_prefix.is_none()
                && self.vim.diff_vim.columns[column as usize].accepts_leader()
                && self.diff_editor(column).is_some_and(|editor| {
                    let editor = editor.read(cx);
                    !editor.is_composing()
                        && !editor.completion_menu_state().open
                        && !editor.code_action_menu_state().open
                })
        })
    }

    pub(in crate::workspace) fn vim_copy_diff_line(
        &self,
        window: &Window,
        cx: &App,
    ) -> Option<CopyPathAndLine> {
        let column = self.focused_diff_column(window, cx)?;
        if column == Column::Snapshot {
            return None;
        }
        let editor = self.diff_editor(column)?.read(cx);
        let offset = self.vim.diff_vim.columns[column as usize].caret_offset(editor);
        let row = editor.text().offset_to_point(offset).row;
        if column == Column::Conflict {
            let path = self.conflict.file.as_deref()?;
            return Some(CopyPathAndLine::new(Path::new(path), row + 1));
        }
        self.copy_diff_line_at_row(row, column == Column::Original)
    }

    pub(in crate::workspace) fn vim_diff_go_available(
        &self,
        join: bool,
        window: &Window,
        cx: &App,
    ) -> bool {
        let editor = self.search_editor(window, cx);
        let editor = editor.read(cx);
        if join {
            editor.is_editable()
                && (self.editing_path(window, cx).is_some()
                    || (self.focused_diff_column(window, cx) == Some(Column::Conflict)
                        && !self.conflict_editor_locked()))
        } else {
            editor.context_menu_capabilities().has_definition()
        }
    }

    pub(in crate::workspace) fn vim_changed_file(&self, window: &Window, cx: &App) -> Option<&str> {
        if !self.vim.focus.is_focused(window) {
            return None;
        }
        let review = self.review.as_ref()?;
        let path = match self.vim.path.as_deref() {
            Some(path) => path,
            None => &review.detail.files[self.active_file(cx)?].path,
        };
        self.openable_review_file(path)?;
        Some(path)
    }

    pub(in crate::workspace) fn vim_agent_attach_target(
        &self,
        window: &Window,
        cx: &App,
    ) -> Option<PathBuf> {
        if self.vim.focus.is_focused(window) {
            let review = self.review.as_ref()?;
            return match self.vim.path.as_deref() {
                Some(path) => {
                    let is_file = review.detail.files.iter().any(|file| file.path == path);
                    if !is_file && !path.is_empty() && !path.ends_with('/') {
                        Some(PathBuf::from(format!("{path}/")))
                    } else {
                        Some(PathBuf::from(path))
                    }
                }
                None => review
                    .detail
                    .files
                    .get(self.active_file(cx)?)
                    .map(|file| PathBuf::from(&file.path)),
            };
        }
        if self.snapshot.is_none()
            && let Some(path) = self.conflict.file.as_deref()
        {
            return Some(PathBuf::from(path));
        }
        if let Some(snapshot) = &self.snapshot {
            return snapshot
                .detail
                .files
                .get(snapshot.file)
                .map(|file| PathBuf::from(&file.path));
        }
        let review = self.review.as_ref()?;
        review
            .detail
            .files
            .get(self.active_file(cx)?)
            .map(|file| PathBuf::from(&file.path))
    }

    fn vim_diff_file(
        &self,
        window: &Window,
        cx: &App,
    ) -> Option<(usize, Option<DiffLinePosition>)> {
        let column = self.focused_diff_column(window, cx)?;
        let review = self.review.as_ref()?;
        if let Some(snapshot) = &self.snapshot {
            let ix = self.openable_review_file(&snapshot.detail.files[snapshot.file].path)?;
            return Some((ix, None));
        }
        if let Some(path) = &self.conflict.file {
            let ix = self.openable_review_file(path)?;
            return Some((ix, None));
        }
        let (position, header) = self.editor.source_at_caret(self.diff_editor(column)?, cx);
        let index = if let Some(position) = &position {
            self.openable_review_file(position.path())?
        } else if let Some(path) = header {
            self.openable_review_file(path)?
        } else {
            self.active_file(cx).filter(|&ix| review.openable[ix])?
        };
        Some((index, position))
    }

    pub(in crate::workspace) fn vim_diff_has_file(&self, window: &Window, cx: &App) -> bool {
        self.vim_diff_file(window, cx).is_some()
    }

    pub(in crate::workspace) fn vim_open_git_file(
        &mut self,
        docs: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let from = self.navigation_history_location(window, cx);
        if let Some(path) = self.vim_changed_file(window, cx) {
            let path = path.to_owned();
            if docs {
                let Some(ix) = self.openable_review_file(&path) else {
                    return;
                };
                self.pending_editor_open = None;
                self.open_worktree_file(ix, window, cx, move |workspace, path, window, cx| {
                    workspace.open_doc_request(
                        path,
                        None,
                        None,
                        None,
                        Some(DocumentNavigation::Record(Some(from))),
                        window,
                        cx,
                    );
                });
            } else {
                self.open_review_file_in_editor(&path, Some(from), window, cx);
            }
            return;
        }
        let Some((ix, position)) = self.vim_diff_file(window, cx) else {
            return;
        };
        let source = if let Some(snapshot) = &self.snapshot {
            let editor = snapshot.editor.as_ref().unwrap().read(cx);
            Some(DiffSource {
                row: editor.text().offset_to_point(editor.cursor()).row,
                snapshot: Some(Task::ready(Some(editor.text().clone()))),
            })
        } else {
            position
                .as_ref()
                .and_then(|position| self.diff_source(position, cx))
        };
        if let Some(source) = source {
            self.pending_editor_open = None;
            self.open_worktree_file(ix, window, cx, move |workspace, path, window, cx| {
                workspace.open_source_jump(
                    path,
                    Some(SourcePosition::Diff(source)),
                    from,
                    window,
                    cx,
                );
            });
        } else if let Some(review) = &self.review {
            let path = review.detail.files[ix].path.clone();
            self.open_review_file_in_editor(&path, Some(from), window, cx);
        }
    }

    pub(in crate::workspace) fn vim_diff_command_mode(&self, window: &Window, cx: &App) -> bool {
        self.focused_diff_column(window, cx)
            .is_some_and(|column| self.vim.diff_vim.columns[column as usize].mode() != Mode::Insert)
    }

    pub(in crate::workspace) fn vim_diff_composing(&self, window: &Window, cx: &App) -> bool {
        self.focused_diff_column(window, cx).is_some()
            && self.search_editor(window, cx).read(cx).is_composing()
    }

    pub(in crate::workspace) fn vim_diff_key(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let editor = self.search_editor(window, cx);
        if !key.modifiers.modified()
            && matches!(key.key.as_str(), "enter" | "escape")
            && self
                .vim
                .diff_vim
                .find
                .as_ref()
                .is_some_and(|find| find.is_active(&editor, window, cx))
        {
            let find = self.vim.diff_vim.find.take().unwrap();
            let vim = &mut self.vim.diff_vim.columns[self.vim.diff_vim.active as usize];
            find.finish(vim, key.key == "enter", window, cx);
            App::notify(cx, self.workspace.entity_id());
            return true;
        }
        let Some(column) = self.focused_diff_column(window, cx) else {
            return false;
        };
        let mode = self.vim.diff_vim.columns[column as usize].mode();
        let input_mode = matches!(mode, Mode::Insert | Mode::Replace);
        let is_escape = crate::workspace::vim::is_escape_key(key);
        let dismiss_completion_ctrl_e = mode == Mode::Insert
            && key.modifiers
                == (Modifiers {
                    control: true,
                    ..Modifiers::none()
                })
            && key.key == "e";
        let state = editor.read(cx);
        if state.is_composing() || state.code_action_menu_state().open {
            return false;
        }
        if dismiss_completion_ctrl_e && state.completion_menu_state().open {
            editor.update(cx, |editor, cx| editor.dismiss_completion_overlay(cx));
            return true;
        }
        if (!(input_mode && is_escape) && state.completion_menu_state().open)
            || (!input_mode && is_escape && state.has_language_hover())
        {
            return false;
        }
        self.vim.diff_vim.active = column;
        if plain_key(key) == Some(' ') && self.vim_diff_accepts_leader(window, cx) {
            return false;
        }
        let locked = match column {
            Column::Modified => self
                .review
                .as_ref()
                .is_none_or(|review| !has_live_target(&review.detail.comparison)),
            Column::Conflict => self.conflict_editor_locked(),
            Column::Original | Column::Snapshot => true,
        };
        let handled = if is_escape {
            if input_mode {
                editor.update(cx, |editor, cx| {
                    crate::workspace::vim::dismiss_insert_overlays(editor, window, cx);
                });
            }
            let vim = &mut self.vim.diff_vim.columns[column as usize];
            let insert = vim.mode() == Mode::Insert;
            let escaped =
                self.vim.diff_vim.hunk_prefix.take().is_some() || vim.escape(&editor, window, cx);
            if escaped
                && insert
                && let Some(source) = self.vim.diff_vim.insert_source.take()
            {
                // Escape can generate a final edit. Commit after it reaches the source.
                cx.defer(move |cx| source.update(cx, |editor, _| editor.end_edit_transaction()));
            }
            escaped
        } else if self.vim.diff_vim.columns[column as usize].mode() == Mode::Insert {
            false
        } else {
            let vim = &mut self.vim.diff_vim.columns[column as usize];
            let previous = self.vim.diff_vim.hunk_prefix.take();
            match (previous, plain_key(key)) {
                (None, Some(prefix @ ('[' | ']')))
                    if column != Column::Snapshot && vim.pending().is_empty() =>
                {
                    self.vim.diff_vim.hunk_prefix = Some(prefix);
                    true
                }
                (Some(prefix), Some('c')) if column == Column::Conflict => {
                    if prefix == '[' {
                        window.dispatch_action(
                            Box::new(super::super::conflict_editor::PreviousConflict),
                            cx,
                        );
                    } else {
                        window.dispatch_action(
                            Box::new(super::super::conflict_editor::NextConflict),
                            cx,
                        );
                    }
                    true
                }
                (Some(prefix), Some('c')) => {
                    self.pending_file_reveal = None;
                    self.pending_hunk_navigation = None;
                    self.diff.update(cx, |diff, cx| {
                        if prefix == '[' {
                            diff.previous_change(cx);
                        } else {
                            diff.next_change(cx);
                        }
                    });
                    let diff = self.diff.read(cx);
                    if diff.has_projected_navigation()
                        && let Some(offset) = self
                            .editor
                            .hunk_caret_offset(&editor, diff.editor_viewport_position().0)
                    {
                        editor.update(cx, |editor, cx| vim.jump_head(editor, offset, cx));
                    }
                    true
                }
                (Some(_), _) => true,
                _ => match vim.key_down(&editor, locked, key, self.layout.wrap, window, cx) {
                    Some(action) => {
                        match action {
                            Action::Find(backward) => {
                                self.vim.diff_vim.find = Some(Find::capture(&editor, backward, cx));
                                self.find(window, cx);
                            }
                            Action::Definition => {
                                window.dispatch_action(Box::new(input::GoToDefinition), cx)
                            }
                            Action::Save if !locked => {
                                window.dispatch_action(Box::new(SaveFile), cx)
                            }
                            _ => {}
                        }
                        true
                    }
                    None => {
                        !key.modifiers.modified() && matches!(key.key.as_str(), "tab" | "enter")
                    }
                },
            }
        };
        if handled {
            App::notify(cx, self.workspace.entity_id());
        }
        handled
    }
}

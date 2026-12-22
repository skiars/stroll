use gpui_component::input::RopeExt as _;

use super::model::*;
use crate::session::SourceLocation;
use crate::workspace::editor_git::{HunkDirection, HunkNavigationAnchor};
use crate::workspace::git_panel::*;
use crate::workspace::{SourcePosition, Workspace, WorkspaceView};

impl GitPanel {
    pub(in crate::workspace::git_panel) fn is_path_conflicted(
        &self,
        path: &str,
        _cx: &App,
    ) -> bool {
        let in_review = self.review.as_ref().is_some_and(|review| {
            review.is_uncommitted()
                && review
                    .by_path
                    .get(path)
                    .is_some_and(|&ix| review.detail.files[ix].conflict())
        });
        if in_review {
            return true;
        }
        self.conflict
            .last_session
            .as_ref()
            .is_some_and(|session| session.unresolved.iter().any(|entry| entry.path == path))
    }

    pub(in crate::workspace::git_panel) fn open_conflict_file(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_conflict_file_with_focus(path, true, window, cx);
    }

    pub(in crate::workspace::git_panel) fn open_conflict_file_with_focus(
        &mut self,
        path: &str,
        focus_editor: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(review) = &mut self.review
            && let Some(&ix) = review.by_path.get(path)
        {
            review.active = Some(ix);
        }
        self.snapshot = None;
        self.snapshot_task = Task::ready(());
        self.pending_file_reveal = None;
        self.pending_hunk_navigation = None;
        self.pending_position = None;
        self.pending_review_anchor = None;
        self.pending_editor_open = None;

        if self.conflict.file.as_deref() != Some(path) {
            self.conflict.editor = None;
            self.conflict.vim_subscriptions = None;
        }
        self.conflict.file = Some(path.to_owned());
        self.conflict.loading = true;
        self.conflict.error = None;

        let panel = cx.weak_entity();
        let workspace = self.workspace.clone();
        let path_owned = path.to_owned();
        let path_buf = self.workspace_path(path);
        window.defer(cx, move |window, cx| {
            let valid = panel
                .read_with(cx, |panel, _| {
                    panel.conflict.file.as_deref() == Some(path_owned.as_str())
                })
                .unwrap_or(false);
            if !valid {
                return;
            }
            _ = workspace.update(cx, |workspace, cx| {
                workspace.ensure_conflict_file_data(&path_buf, window, cx);
                if workspace.is_special_conflict(&path_buf) {
                    _ = panel.update(cx, |panel, cx| {
                        if panel.conflict.file.as_deref() == Some(path_owned.as_str()) {
                            panel.conflict.loading = false;
                            panel.conflict.locked = false;
                            panel.conflict.editor = None;
                            panel.conflict.vim_subscriptions = None;
                            App::notify(cx, panel.review_pane.entity_id());
                            App::notify(cx, panel.tree_pane.entity_id());
                            cx.notify();
                        }
                    });
                    return;
                }
                workspace.ensure_review_buffer(
                    path_buf.clone(),
                    window,
                    cx,
                    move |workspace, result, window, cx| {
                        let still_selected = panel
                            .read_with(cx, |panel, _| {
                                panel.conflict.file.as_deref() == Some(path_owned.as_str())
                            })
                            .unwrap_or(false);
                        if !still_selected {
                            return;
                        }
                        let is_special = workspace.is_special_conflict(&path_buf);
                        workspace.sync_conflict_decorations(&path_buf, cx);
                        let first_line = workspace.files.get(&path_buf).and_then(|file| {
                            file.conflict.parse.as_ref().and_then(|p| {
                                p.conflicts
                                    .first()
                                    .map(|c| c.opening_line)
                                    .or_else(|| p.malformed_marker_lines.first().copied())
                            })
                        });
                        if !is_special {
                            if focus_editor {
                                if let Some(line) = first_line {
                                    workspace.jump_to_conflict_line(&path_buf, line, window, cx);
                                } else if let Some(file) = workspace.files.get(&path_buf) {
                                    file.editor
                                        .update(cx, |editor, cx| editor.focus(window, cx));
                                }
                            } else if let Some(line) = first_line
                                && let Some(file) = workspace.files.get(&path_buf)
                            {
                                file.editor.update(cx, |editor, cx| {
                                    let text = editor.text();
                                    let clamped = line.min(text.lines_len().saturating_sub(1));
                                    let offset = text.line_start_offset(clamped);
                                    editor.unfold_at(text.offset_to_position(offset), cx);
                                    editor.set_selected_range(offset..offset, cx);
                                    editor.scroll_to_caret_with_context(4, Some(clamped), cx);
                                });
                            }
                        }
                        let (editor, locked) = workspace
                            .files
                            .get(&path_buf)
                            .map(|file| {
                                (
                                    Some(file.editor.clone()),
                                    workspace.file_editor_locked(file),
                                )
                            })
                            .unwrap_or((None, false));
                        _ = panel.update(cx, |panel, cx| {
                            if panel.conflict.file.as_deref() != Some(path_owned.as_str()) {
                                return;
                            }
                            panel.conflict.loading = false;
                            panel.conflict.locked = locked;
                            match result {
                                Ok(()) => {
                                    panel.conflict.error = None;
                                    if !is_special && let Some(editor) = editor {
                                        panel.attach_conflict_editor(
                                            &path_owned,
                                            editor,
                                            window,
                                            cx,
                                        );
                                    } else {
                                        panel.conflict.editor = None;
                                        panel.conflict.vim_subscriptions = None;
                                    }
                                }
                                Err(err) => {
                                    panel.conflict.error = Some(err.to_string());
                                    panel.conflict.editor = None;
                                    panel.conflict.vim_subscriptions = None;
                                }
                            }
                            App::notify(cx, panel.review_pane.entity_id());
                            App::notify(cx, panel.tree_pane.entity_id());
                            cx.notify();
                        });
                    },
                );
            });
        });
        App::notify(cx, self.tree_pane.entity_id());
        cx.notify();
    }

    pub(in crate::workspace::git_panel) fn reveal_file(
        &mut self,
        ix: usize,
        expand: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear_conflict_file();
        let Some(review) = &mut self.review else {
            return;
        };
        let file = &review.detail.files[ix];
        let path = file.path.clone();
        let clear_filter = self.only_matching && !super::super::tree::matches(file, &self.filter);
        let switch_file = self.single_file && review.active != Some(ix);
        review.active = Some(ix);
        if expand {
            self.pending_editor_open = None;
            Arc::make_mut(&mut review.collapsed).remove(&path);
        }
        self.snapshot = None;
        self.snapshot_task = Task::ready(());
        self.pending_file_reveal = None;
        self.pending_hunk_navigation = None;
        self.pending_position = None;
        self.pending_review_anchor = None;
        if clear_filter {
            self.only_matching = false;
        }
        if clear_filter || switch_file {
            self.sync_documents(cx);
        }
        self.diff.update(cx, |diff, cx| {
            if expand {
                diff.set_file_collapsed(&path, false, cx);
            }
            diff.scroll_to_file(&path, cx);
        });
        if expand {
            self.request_visible_patch(ix, window, cx);
        }
        App::notify(cx, self.tree_pane.entity_id());
        cx.notify();
    }

    pub(in crate::workspace::git_panel) fn reveal_tree_file(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reveal_tree_file_with_focus(path, true, window, cx);
    }

    pub(in crate::workspace::git_panel) fn reveal_tree_file_with_focus(
        &mut self,
        path: &str,
        focus_conflict: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.review.as_ref().is_some_and(Review::is_uncommitted)
            && self.is_path_conflicted(path, cx)
        {
            self.open_conflict_file_with_focus(path, focus_conflict, window, cx);
            return;
        }
        let Some(review) = &self.review else {
            return;
        };
        let Some(&ix) = review.by_path.get(path) else {
            return;
        };
        let scroll = if matches!(
            review.patches[ix],
            PatchState::Pending | PatchState::Loading
        ) && review.patch_display[ix].truncated.is_none()
        {
            FileRevealScroll::Immediate
        } else {
            FileRevealScroll::Animate
        };
        self.reveal_file(ix, true, window, cx);
        self.pending_file_reveal = Some(FileReveal {
            path: path.to_owned(),
            scroll,
        });
    }

    pub(in crate::workspace::git_panel) fn adjacent_hunk_file(
        &self,
        from: &str,
        direction: HunkDirection,
    ) -> Option<(usize, HunkTarget)> {
        let review = self.review.as_ref().filter(|_| !self.single_file)?;
        let mut index = *review.by_path.get(from)?;
        while let Some(next) = direction.neighbor(index) {
            let file = review.detail.files.get(next)?;
            index = next;
            if self.only_matching && !super::super::tree::matches(file, &self.filter) {
                continue;
            }
            if review.documents[index].hunk_locations().next().is_some() {
                return Some((index, HunkTarget::FileEdge(direction)));
            }
            if matches!(
                review.patches[index],
                PatchState::Pending | PatchState::Loading
            ) && !change_stat(&review.stats, file).binary
            {
                return Some((index, HunkTarget::Load(direction)));
            }
        }
        None
    }

    pub(in crate::workspace::git_panel) fn navigate_hunk_in_file(
        &mut self,
        path: SharedString,
        index: usize,
        anchor: HunkNavigationAnchor,
        cx: &mut Context<Self>,
    ) {
        self.reveal_hunk(
            HunkNavigation {
                path,
                target: HunkTarget::Index(index),
                anchor,
            },
            cx,
        );
    }

    pub(in crate::workspace::git_panel) fn navigate_hunk_across_files(
        &mut self,
        from: &str,
        direction: HunkDirection,
        anchor: HunkNavigationAnchor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((index, target)) = self.adjacent_hunk_file(from, direction) else {
            return;
        };
        let path = self.review.as_ref().unwrap().detail.files[index]
            .path
            .clone()
            .into();
        let jump = HunkNavigation {
            path,
            target,
            anchor,
        };
        if matches!(jump.target, HunkTarget::Load(_)) {
            self.pending_file_reveal = None;
            self.pending_hunk_navigation = Some(jump);
            self.request_patch(index, window, cx);
        } else {
            self.reveal_hunk(jump, cx);
        }
    }

    pub(super) fn reveal_hunk(&mut self, jump: HunkNavigation, cx: &mut Context<Self>) {
        if let Some(review) = &mut self.review
            && Arc::make_mut(&mut review.collapsed).remove(jump.path.as_str())
        {
            self.diff.update(cx, |diff, cx| {
                diff.set_file_collapsed(&jump.path, false, cx)
            });
        }
        self.confirm_restore = None;
        self.pending_file_reveal = None;
        self.pending_hunk_navigation = Some(jump);
        App::notify(cx, self.review_pane.entity_id());
        App::notify(cx, self.tree_pane.entity_id());
    }

    pub(super) fn hunk_load_path(&self) -> Option<&str> {
        let jump = self.pending_hunk_navigation.as_ref()?;
        matches!(jump.target, HunkTarget::Load(_)).then_some(jump.path.as_str())
    }

    pub(super) fn resume_hunk_navigation(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let review = self.review.as_ref().unwrap();
        if self.hunk_load_path() != Some(review.detail.files[ix].path.as_str()) {
            return;
        }
        match review.patches[ix] {
            PatchState::Pending => {
                self.request_patch(ix, window, cx);
                return;
            }
            PatchState::Loading => return,
            PatchState::Ready | PatchState::Failed => {}
        }
        let has_hunks = review.documents[ix].hunk_locations().next().is_some();
        let Some(jump) = self.pending_hunk_navigation.take() else {
            return;
        };
        let HunkTarget::Load(direction) = jump.target else {
            return;
        };
        if has_hunks {
            self.reveal_hunk(
                HunkNavigation {
                    target: HunkTarget::FileEdge(direction),
                    ..jump
                },
                cx,
            );
        } else {
            self.navigate_hunk_across_files(jump.path.as_str(), direction, jump.anchor, window, cx);
        }
    }

    pub(in crate::workspace::git_panel) fn openable_review_file(
        &self,
        path: &str,
    ) -> Option<usize> {
        let review = self.review.as_ref()?;
        let ix = *review.by_path.get(path)?;
        review.openable[ix].then_some(ix)
    }

    pub(in crate::workspace::git_panel) fn open_diff_file_in_editor(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_review_file_in_editor(path, None, window, cx);
    }

    pub(in crate::workspace::git_panel) fn open_review_file_in_editor(
        &mut self,
        path: &str,
        from: Option<SourceLocation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_editor_open = None;
        if let Some(ix) = self.openable_review_file(path) {
            self.open_first_hunk_in_editor(ix, from, window, cx);
        }
    }

    pub(super) fn open_first_hunk_in_editor(
        &mut self,
        ix: usize,
        from: Option<SourceLocation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(review) = self.review.as_ref().filter(|review| review.openable[ix]) else {
            return;
        };
        if self.detail_loading
            || matches!(
                review.patches[ix],
                PatchState::Pending | PatchState::Loading
            )
        {
            self.pending_editor_open = Some(PendingEditorOpen {
                path: review.detail.files[ix].path.clone(),
                from,
            });
            self.request_patch(ix, window, cx);
            return;
        }
        let source = if matches!(review.patches[ix], PatchState::Ready) {
            let doc = &review.documents[ix];
            doc.hunk_locations()
                .next()
                .and_then(|_| {
                    let (side, line, _) = doc.patch_source_lines().next()?;
                    let position = DiffLinePosition::new(doc.path().clone(), side, line);
                    self.diff_source(&position, cx)
                })
                .map(SourcePosition::Diff)
        } else {
            None
        };
        self.open_worktree_file(ix, window, cx, move |workspace, path, window, cx| {
            if let Some(from) = from {
                workspace.open_source_jump(path, source, from, window, cx);
            } else {
                workspace.open_document_source_at(path, source, window, cx);
            }
        });
    }

    pub(in crate::workspace::git_panel) fn open_diff_row_in_editor(
        &mut self,
        position: &DiffLinePosition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_editor_open = None;
        let Some(ix) = self.openable_review_file(position.path()) else {
            return;
        };
        let source = self.diff_source(position, cx).map(SourcePosition::Diff);
        self.open_worktree_file(ix, window, cx, move |workspace, path, window, cx| {
            workspace.open_document_source_at(path, source, window, cx);
        });
    }

    pub(in crate::workspace::git_panel) fn open_diff_markdown(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_editor_open = None;
        if let Some(ix) = self.openable_review_file(path) {
            self.open_worktree_file(ix, window, cx, Workspace::open_markdown_in_docs);
        }
    }

    pub(in crate::workspace::git_panel) fn open_worktree_file(
        &self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
        open: impl FnOnce(&mut Workspace, PathBuf, &mut Window, &mut Context<Workspace>) + 'static,
    ) {
        let path = self.workspace_path(&self.review.as_ref().unwrap().detail.files[ix].path);
        let root = self.root.clone();
        let workspace = self.workspace.clone();
        // Switching views reads this panel to save its session.
        window.defer(cx, move |window, cx| {
            _ = workspace.update(cx, |workspace, cx| {
                if workspace.view == WorkspaceView::Git
                    && workspace
                        .repository
                        .as_ref()
                        .is_some_and(|repo| repo.root == root)
                {
                    open(workspace, path, window, cx);
                }
            });
        });
    }

    pub(in crate::workspace::git_panel) fn toggle_whitespace(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.layout.whitespace = !self.layout.whitespace;
        if let Some(selection) = self.selection.clone() {
            self.load_review(selection, true, window, cx);
        }
    }

    pub(in crate::workspace::git_panel) fn set_files_collapsed(
        &mut self,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(review) = &mut self.review else {
            return;
        };
        let paths = Arc::make_mut(&mut review.collapsed);
        if collapsed {
            paths.extend(review.detail.files.iter().map(|file| file.path.clone()));
        } else {
            paths.retain(|path| !review.by_path.contains_key(path));
        }
        self.sync_file_disclosures(cx);
    }

    pub(super) fn collapse_closed_folder_diffs(&mut self, cx: &mut Context<Self>) {
        let Some(review) = &mut self.review else {
            return;
        };
        let paths = Arc::make_mut(&mut review.collapsed);
        let before = paths.len();
        paths.extend(review.detail.files.iter().filter_map(|file| {
            file.path
                .match_indices('/')
                .any(|(end, _)| review.directories.contains(&file.path[..end]))
                .then(|| file.path.clone())
        }));
        if paths.len() != before {
            self.sync_file_disclosures(cx);
        }
    }

    pub(super) fn sync_file_disclosures(&mut self, cx: &mut Context<Self>) {
        let review = self.review.as_ref().unwrap();
        self.pending_hunk_navigation = None;
        self.confirm_restore = None;
        self.diff.update(cx, |diff, cx| {
            diff.restore_collapsed_files(review.collapsed.iter().cloned(), cx);
            diff.invalidate_visible_files(cx);
        });
        cx.notify();
    }

    pub(in crate::workspace::git_panel) fn active_file(&self, cx: &App) -> Option<usize> {
        let review = self.review.as_ref()?;
        if let Some(snapshot) = &self.snapshot {
            return review
                .by_path
                .get(&snapshot.detail.files[snapshot.file].path)
                .copied();
        }
        if let Some(path) = &self.conflict.file {
            return review.by_path.get(path.as_str()).copied();
        }
        review.active.or_else(|| {
            self.diff
                .read(cx)
                .top_file()
                .and_then(|path| review.by_path.get(path.as_str()).copied())
        })
    }

    pub(in crate::workspace::git_panel) fn follow_review_viewport(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        if self.single_file
            || self.snapshot.is_some()
            || self.conflict.file.is_some()
            || self.pending_file_reveal.is_some()
        {
            return;
        }
        let Some(review) = &mut self.review else {
            return;
        };
        let active = self
            .diff
            .read(cx)
            .top_file()
            .and_then(|path| review.by_path.get(path.as_str()).copied());
        if review.active == active {
            return;
        }
        let loading_notice =
            |ix: usize| !review.image_files[ix] && review.patch_display[ix].truncated.is_none();
        let update_notice =
            review.active.is_some_and(loading_notice) || active.is_some_and(loading_notice);
        review.active = active;
        App::notify(cx, self.tree_pane.entity_id());
        if update_notice {
            App::notify(cx, self.review_pane.entity_id());
        }
    }

    pub(in crate::workspace::git_panel) fn toggle_single_file(&mut self, cx: &mut Context<Self>) {
        let anchor = self.editor.change_anchor(self.diff.read(cx), cx);
        self.single_file = !self.single_file;
        self.pending_file_reveal = None;
        self.pending_hunk_navigation = None;
        self.sync_review_documents(true, cx);
        if let Some(anchor) = anchor {
            self.diff.read(cx).restore_viewport_anchor(&anchor);
            self.editor.restore_viewport();
        }
        cx.notify();
    }

    pub(in crate::workspace) fn toggle_wrap(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.layout.wrap = !self.layout.wrap;
        if let Some(editor) = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.editor.as_ref())
        {
            editor.update(cx, |editor, cx| {
                editor.set_soft_wrap(self.layout.wrap, window, cx)
            });
        }
        cx.notify();
    }

    pub(in crate::workspace) fn find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.search_editor(window, cx);
        self.editor.close_other_search(&state, cx);
        state.update(cx, |editor, cx| {
            editor.focus(window, cx);
            editor.open_search(false, cx);
        });
    }

    pub(in crate::workspace::git_panel) fn search_editor(
        &self,
        window: &Window,
        cx: &App,
    ) -> Entity<EditorState> {
        self.snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.editor.clone())
            .or_else(|| {
                self.conflict
                    .file
                    .as_ref()
                    .and_then(|_| self.conflict.editor.clone())
            })
            .unwrap_or_else(|| self.editor.focused_column(window, cx).clone())
    }

    pub(in crate::workspace::git_panel) fn jump_to_line(
        &mut self,
        position: DiffLinePosition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(review) = &self.review else { return };
        let Some(&ix) = review.by_path.get(position.path().as_str()) else {
            return;
        };
        let loaded = review.patch_display[ix].truncated.is_some();
        self.reveal_file(ix, true, window, cx);
        if loaded {
            self.diff
                .update(cx, |diff, cx| diff.scroll_to_line(position, cx));
        } else {
            self.pending_position = Some(position);
            if self
                .review
                .as_ref()
                .is_some_and(|review| matches!(review.patches[ix], PatchState::Failed))
            {
                self.reload_patch(ix, false, window, cx);
            } else {
                self.request_patch(ix, window, cx);
            }
        }
    }
}

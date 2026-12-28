use super::*;
fn previous_snapshot_changed(workspace: &Workspace, repo: &Repository, tree: &Repository) -> bool {
    let current = workspace.repository_snapshot.as_deref().unwrap_or(repo);
    current.children != tree.children || current.branch != tree.branch
}

use crate::{
    git::watch::{DEBOUNCE, RepoChanges, RepoWatcher},
    remote::Request,
    repository::files::{DocumentBatch, DocumentScan},
};
use gpui_component::input::RopeExt as _;
use similar::{DiffTag, TextDiff};
use std::ops::Range;

static NEXT_DOCUMENT_SCAN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[derive(Clone)]
pub(super) struct TreeRevealTarget {
    pub(super) path: PathBuf,
    pub(super) directory: bool,
    pub(super) expand_target: bool,
    pub(super) focus_tree: bool,
    pub(super) from_active_tab: bool,
}

impl TreeRevealTarget {
    pub(super) fn active_tab(path: PathBuf) -> Self {
        Self {
            path,
            directory: false,
            expand_target: false,
            focus_tree: false,
            from_active_tab: true,
        }
    }

    pub(super) fn explicit(
        path: PathBuf,
        directory: bool,
        expand_target: bool,
        focus_tree: bool,
    ) -> Self {
        Self {
            path,
            directory,
            expand_target,
            focus_tree,
            from_active_tab: false,
        }
    }
}

impl std::ops::Deref for TreeRevealTarget {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        &self.path
    }
}

pub(super) struct TreeOperationReveal {
    pub(super) path: Rc<Path>,
    pub(super) directory: bool,
    pub(super) expand_target: bool,
    pub(super) focus_tree: bool,
    refreshed: bool,
}

impl TreeOperationReveal {
    pub(super) fn new(path: &Path) -> Self {
        Self::with_options(path, false, false, false)
    }

    pub(super) fn with_options(
        path: &Path,
        directory: bool,
        expand_target: bool,
        focus_tree: bool,
    ) -> Self {
        Self {
            path: Rc::from(path),
            directory,
            expand_target,
            focus_tree,
            refreshed: false,
        }
    }
}

pub(crate) struct ReloadEdits {
    before: Rope,
    edits: Vec<(Range<usize>, String)>,
    changes: Vec<(Range<usize>, usize)>,
}

impl ReloadEdits {
    pub(crate) fn new(before: Rope, after: &str) -> Self {
        let original = before.to_string();
        let diff = TextDiff::configure()
            .timeout(Duration::from_millis(25))
            .diff_lines(original.as_str(), after);
        let mut edits = Vec::new();
        let mut offset = 0;
        for op in diff.ops() {
            let old = &diff.old_slices()[op.old_range()];
            if op.tag() != DiffTag::Equal {
                let new = &diff.new_slices()[op.new_range()];
                let (range, text) = editor_git::restore_text_edit(&old.concat(), &new.concat());
                edits.push((offset + range.start..offset + range.end, text));
            }
            offset += old.iter().map(|line| line.len()).sum::<usize>();
        }
        let changes = language_actions::language_edit_changes(&before, &edits);
        Self {
            before,
            edits,
            changes,
        }
    }

    pub(crate) fn map_offset(&self, after: &Rope, offset: usize, after_insert: bool) -> usize {
        language_actions::map_language_edit_offset(
            &self.before,
            after,
            &self.changes,
            offset,
            after_insert,
        )
    }

    pub(crate) fn map_anchor(&self, after: &Rope, offset: usize) -> (usize, bool) {
        let deleted = self
            .changes
            .iter()
            .any(|(range, length)| *length == 0 && range.contains(&offset));
        (self.map_offset(after, offset, true), deleted)
    }

    fn apply(&self, editor: &mut EditorState, window: &mut Window, cx: &mut Context<EditorState>) {
        let viewport = editor.viewport_anchor();
        let scroll = editor.scroll_offset();
        editor.edit_ranges_mapping_selection_ranges(
            &self.edits,
            None,
            |after, selection| {
                let start = self.map_offset(after, selection.start, true);
                let end = if selection.is_empty() {
                    start
                } else {
                    self.map_offset(after, selection.end, false).max(start)
                };
                start..end
            },
            window,
            cx,
        );
        if let Some((position, inset)) = viewport {
            let offset = self.map_offset(
                editor.text(),
                self.before.position_to_offset(&position),
                true,
            );
            editor.restore_viewport_anchor(
                editor.text().offset_to_position(offset),
                inset,
                scroll.x,
                cx,
            );
        } else {
            editor.set_scroll_offset(scroll, cx);
        }
    }
}

impl OpenFile {
    pub(super) fn apply_synced_document(
        &mut self,
        mut disk: Document,
        reload: Option<ReloadEdits>,
        reload_large: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.saved = if disk.large_file {
            Rope::new()
        } else {
            Rope::from(disk.saved_text.as_str())
        };
        let large_rope = if disk.large_file && reload_large {
            Some((disk.into_rope(), disk.longest_row, disk.max_line_bytes))
        } else {
            None
        };
        if let Some((rope, longest_row, longest_len)) = large_rope {
            self.document = disk;
            self.large_file = self.document.large_file;
            self.committed = rope.clone();
            self.committed_invalid_utf8 = self.document.saved_invalid_utf8.clone();
            self.wrap_may_lag =
                super::compute_wrap_may_lag(self.large_file, &self.document, &self.committed);
            self.unconfirmed_save = None;
            self.external = None;
            self.missing = false;
            self.dirty = false;
            self.pending_draft = false;
            self.revision += 1;
            self.saved_revision = self.revision;
            self.editor.update(cx, |editor, cx| {
                editor.replace_file_rope(rope, longest_row, longest_len, cx);
                editor.set_file_invalid_utf8(self.committed_invalid_utf8.clone(), cx);
            });
            return;
        }
        self.committed = if reload.is_some() {
            self.saved.clone()
        } else {
            self.editor.read(cx).text().clone()
        };
        self.document = disk;
        if let Some(reload) = reload {
            self.committed_invalid_utf8 = self.document.saved_invalid_utf8.clone();
            self.editor.update(cx, |editor, cx| {
                reload.apply(editor, window, cx);
                editor.set_file_invalid_utf8(self.committed_invalid_utf8.clone(), cx);
            });
        }
        self.large_file = self.document.large_file;
        self.wrap_may_lag =
            super::compute_wrap_may_lag(self.large_file, &self.document, &self.committed);
        self.unconfirmed_save = None;
        self.external = None;
        self.missing = false;
        self.dirty = if self.large_file {
            false
        } else {
            self.has_unsaved_changes()
        };
        if self.large_file {
            self.saved_revision = self.revision;
            self.pending_draft = false;
        } else {
            self.pending_draft = true;
        }
        self.revision += 1;
        if let Some(server) = &self.language_server {
            server.document.changed(self.committed.clone());
            server.document.saved(self.saved.clone());
        }
    }
}

impl Workspace {
    pub(super) fn reset_workspace_tree(&mut self, cx: &mut Context<Self>) {
        self.clear_editor_commit_markers(cx);
        self.tree.tree_status_task = Task::ready(());
        self.docs_state.doc_sync = Task::ready(());
        self.docs_state.doc_refresh_after_open = None;
        self.repository_snapshot = None;
        self.tree.tree_load_pending.clear();
        self.tree.tree_reveal = None;
        self.tree.tree_operation_reveal = None;
        self.tree.tree_selected = None;
        self.tree.tree_keyboard_path.clear();
        self.tree.tree_selection.clear();
        self.tree.tree_selection_anchor = None;
        self.tree.tree_clipboard = None;
        self.docs_state.docs_tree = Rc::default();
        self.docs_state.docs_tree_reveal = None;
        self.docs_state.docs_tree_seeded = false;
        self.docs_state.docs_tree_complete = false;
        self.docs_state.docs_scan_pending = false;
        self.repository_watch_pending = false;
        self.docs_state.docs_tree_task = Task::ready(());
        self.docs_state.docs_tree_loading = false;
        self.docs_state.docs_tree_dirty = true;
        self.workspace_refresh = Task::ready(());
        self.workspace_refresh_pending = Default::default();
        self.workspace_refreshing = false;
        self.tree.tree_status = Rc::default();
        self.tree.tree_edit = None;
        self.tree_busy = false;
        self.markdown_titles.clear();
    }

    pub(super) fn load_expanded_tree_directories(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.tree_snapshot() else {
            return;
        };
        let directories: Vec<_> = self
            .expanded
            .iter()
            .filter(|path| {
                self.tree_directory_is_expanded(path) && !repo.children.contains_key(*path)
            })
            .cloned()
            .collect();
        self.tree.tree_load_pending.extend(directories);
        self.queue_workspace_refresh(Default::default(), window, cx);
    }

    fn tree_directory_is_expanded(&self, path: &Path) -> bool {
        path.ancestors()
            .take_while(|ancestor| !ancestor.as_os_str().is_empty())
            .all(|ancestor| self.expanded.contains(ancestor))
    }

    pub(super) fn tree_snapshot(&self) -> Option<&Repository> {
        self.repository_snapshot
            .as_deref()
            .or(self.repository.as_deref())
    }

    pub(super) fn reveal_file_in_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = self
            .tabs
            .active()
            .filter(|path| !path.is_absolute() && !untitled::is_untitled(path));
        if self.tree.tree_selected.as_deref() != active {
            if self
                .tree
                .tree_operation_reveal
                .as_ref()
                .is_some_and(|reveal| !active.is_some_and(|path| path.starts_with(&reveal.path)))
            {
                self.tree.tree_operation_reveal = None;
            }
            self.tree.tree_selected = active.map(Path::to_owned);
            if !self
                .tree
                .tree_reveal
                .as_ref()
                .is_some_and(|reveal| !reveal.from_active_tab)
            {
                self.tree.tree_reveal = self
                    .tree
                    .tree_selected
                    .clone()
                    .map(TreeRevealTarget::active_tab);
            }
        }
        self.resume_tree_reveal(window, cx);
    }

    pub(super) fn resume_tree_reveal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.view == WorkspaceView::Docs {
            self.resume_document_tree_reveal(window, cx);
        } else {
            self.finish_tree_reveal(&BTreeSet::new(), window, cx);
        }
    }

    pub(super) fn cancel_tree_operation_reveal(&mut self) {
        if let Some(reveal) = self.tree.tree_operation_reveal.take() {
            if self
                .loading_file
                .as_ref()
                .is_some_and(|(path, _)| path == reveal.path.as_ref())
            {
                self.cancel_file_open();
            }
            self.tree.tree_reveal = None;
        }
    }

    fn finish_tree_reveal(
        &mut self,
        attempted: &BTreeSet<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view != WorkspaceView::Editor
            || !self.session.panels.editor_tree
            || self.tree.tree_edit.is_some()
        {
            return;
        }
        if let Some(reveal) = &self.tree.tree_operation_reveal {
            if !reveal.refreshed {
                return;
            }
            let reveal = self.tree.tree_operation_reveal.take().unwrap();
            self.tree.tree_reveal = None;
            if reveal.directory
                && reveal.expand_target
                && self.tree_snapshot().is_some_and(|repo| {
                    repo.lazy_tree && !repo.children.contains_key(reveal.path.as_ref())
                })
            {
                let target = reveal.path.to_path_buf();
                self.expanded.insert(target.clone());
                self.tree.tree_load_pending.insert(target.clone());
                self.tree.tree_reveal = Some(TreeRevealTarget::explicit(
                    target,
                    true,
                    true,
                    reveal.focus_tree,
                ));
                self.queue_workspace_refresh(Default::default(), window, cx);
                return;
            }
            if self.reveal_tree_path_with_expand(
                &reveal.path,
                reveal.directory && reveal.expand_target,
                cx,
            ) {
                self.tree.tree_keyboard_path = reveal.path.to_path_buf();
                if reveal.focus_tree
                    && !window.has_active_dialog(cx)
                    && !self.locator.open
                    && !self.repository_overlay_open()
                    && !self.tab_bar.confirming_close
                {
                    self.tree.tree_focus.focus(window, cx);
                }
            }
            return;
        }
        let Some(target) = self.tree.tree_reveal.clone().filter(|target| {
            !target.from_active_tab || self.tabs.active() == Some(target.path.as_path())
        }) else {
            return;
        };
        if target.path.as_os_str().is_empty() {
            self.tree.tree_reveal = None;
            if target.focus_tree {
                self.tree.tree_keyboard_path.clear();
                if !window.has_active_dialog(cx)
                    && !self.locator.open
                    && !self.repository_overlay_open()
                    && !self.tab_bar.confirming_close
                {
                    self.tree.tree_focus.focus(window, cx);
                }
                cx.notify();
            }
            return;
        }
        let Some(repo) = self.tree_snapshot() else {
            return;
        };
        let mut chain: Vec<_> = target.path.ancestors().collect();
        chain.reverse();
        let mut missing = BTreeSet::new();
        for pair in chain.windows(2) {
            let directory = pair[1] != target.path.as_path() || target.directory;
            let listed = repo.children.get(pair[0]).is_some_and(|entries| {
                entries
                    .iter()
                    .any(|entry| entry.path == pair[1] && entry.directory == directory)
            });
            if !listed {
                if !repo.lazy_tree
                    || (attempted.contains(pair[0])
                        && !self.workspace_refresh_pending.directories.contains(pair[0]))
                {
                    self.tree.tree_reveal = None;
                    return;
                }
                missing.insert(pair[0].to_owned());
            }
        }
        if target.directory
            && target.expand_target
            && repo.lazy_tree
            && !repo.children.contains_key(&target.path)
            && !(attempted.contains(&target.path)
                && !self
                    .workspace_refresh_pending
                    .directories
                    .contains(&target.path))
        {
            missing.insert(target.path.clone());
        }
        if !missing.is_empty() {
            if target.directory && target.expand_target {
                self.expanded.insert(target.path.clone());
            }
            self.tree.tree_load_pending.extend(missing);
            self.queue_workspace_refresh(Default::default(), window, cx);
            return;
        }
        self.tree.tree_reveal = None;
        if self.reveal_tree_path_with_expand(
            &target.path,
            target.directory && target.expand_target,
            cx,
        ) && target.focus_tree
        {
            self.tree.tree_keyboard_path = target.path;
            if !window.has_active_dialog(cx)
                && !self.locator.open
                && !self.repository_overlay_open()
                && !self.tab_bar.confirming_close
            {
                self.tree.tree_focus.focus(window, cx);
            }
        }
    }

    pub(super) fn resume_document_tree_reveal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view != WorkspaceView::Docs || !self.session.panels.docs_tree {
            return;
        }
        let Some(target) = self.docs_state.docs_tree_reveal.as_ref() else {
            return;
        };
        if target.from_active_tab && self.session.document.as_ref() != Some(&target.path) {
            self.docs_state.docs_tree_reveal = None;
            return;
        }
        let listed = if target.path.as_os_str().is_empty() {
            true
        } else {
            target
                .path
                .parent()
                .and_then(|parent| self.docs_state.docs_tree.children.get(parent))
                .is_some_and(|entries| {
                    entries.iter().any(|entry| {
                        entry.path == target.path && entry.directory == target.directory
                    })
                })
        };
        if listed {
            let target = self.docs_state.docs_tree_reveal.take().unwrap();
            if self.reveal_tree_path_with_expand(
                &target.path,
                target.directory && target.expand_target,
                cx,
            ) && target.focus_tree
            {
                self.tree.tree_keyboard_path = target.path;
                if !window.has_active_dialog(cx)
                    && !self.locator.open
                    && !self.repository_overlay_open()
                    && !self.tab_bar.confirming_close
                {
                    self.tree.tree_focus.focus(window, cx);
                }
            }
        } else if !self.docs_state.docs_tree_loading && !self.docs_state.docs_tree_dirty {
            self.docs_state.docs_tree_reveal = None;
        }
    }

    pub(super) fn load_docs_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.view != WorkspaceView::Docs
            || !self.docs_state.docs_tree_dirty
            || self.docs_state.docs_tree_loading
        {
            return;
        }
        let Some(repo) = self.repository.clone() else {
            return;
        };
        self.docs_state.docs_tree_loading = true;
        if self.docs_state.docs_tree_seeded {
            self.docs_state.docs_scan_pending = true;
            cx.notify();
            return;
        }
        let source = repo.clone();
        let task = cx.background_spawn(async move {
            if source.supports_document_batches() {
                source
                    .fast_document_paths()
                    .map(DocumentTree::from_fast_paths)
            } else {
                Ok(DocumentTree::default())
            }
        });
        self.docs_state.docs_tree_task = cx.spawn_in(window, async move |this, cx| {
            let tree = task.await.unwrap_or_default();
            _ = this.update_in(cx, |this, window, cx| {
                if this
                    .repository
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &repo))
                {
                    this.publish_docs_tree(tree, false, window, cx);
                    this.docs_state.docs_scan_pending = true;
                }
            });
        });
    }

    pub(super) fn scan_docs_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = self.repository.clone() else {
            return;
        };
        self.docs_state.docs_tree_dirty = false;
        let source = repo.clone();
        let incremental = !self.docs_state.docs_tree_complete;
        let mut shown: BTreeSet<_> = self
            .docs_state
            .docs_tree
            .children
            .values()
            .flatten()
            .filter(|entry| !entry.directory)
            .map(|entry| entry.path.clone())
            .collect();
        let fast_paths = self.docs_state.docs_tree.fast_paths.clone();
        let work = cx.background_spawn(async move { source.supports_document_batches() });
        self.docs_state.docs_tree_task = cx.spawn_in(window, async move |this, cx| {
            let result: Result<()> = async {
                if !work.await {
                    let source = repo.clone();
                    let fast_paths = fast_paths.clone();
                    let tree = cx
                        .background_spawn(async move {
                            match source.document_paths()? {
                                Some(paths) => {
                                    Ok(DocumentTree::from_paths_with_fast(paths, fast_paths))
                                }
                                None => source
                                    .complete_tree()
                                    .map(|tree| DocumentTree::from_repo(&tree)),
                            }
                        })
                        .await?;
                    _ = this.update_in(cx, |this, window, cx| {
                        if this
                            .repository
                            .as_ref()
                            .is_some_and(|current| Arc::ptr_eq(current, &repo))
                        {
                            this.publish_docs_tree(tree, true, window, cx);
                        }
                    });
                    return Ok(());
                }

                let generation =
                    NEXT_DOCUMENT_SCAN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let mut cursor = DocumentScan::default();
                let mut paths = Vec::new();
                loop {
                    let source = repo.clone();
                    let (next, batch) = cx
                        .background_spawn(async move {
                            let batch: Result<DocumentBatch> = if let Some(ssh) = &source.ssh {
                                ssh.call(Request::DocumentBatch(generation))
                            } else {
                                cursor.next(&source.root)
                            };
                            (cursor, batch)
                        })
                        .await;
                    cursor = next;
                    let batch = batch?;
                    paths.extend(batch.paths.iter().cloned());
                    let done = batch.done;
                    let mut additions = 0;
                    if incremental && !done {
                        for path in batch.paths {
                            additions += usize::from(shown.insert(path));
                        }
                    }
                    if done || additions > 0 {
                        let listing = if done {
                            std::mem::take(&mut paths)
                        } else {
                            shown.iter().cloned().collect()
                        };
                        let fast_paths = fast_paths.clone();
                        let tree = cx
                            .background_spawn(async move {
                                DocumentTree::from_paths_with_fast(listing, fast_paths)
                            })
                            .await;
                        let published = this
                            .update_in(cx, |this, window, cx| {
                                if this
                                    .repository
                                    .as_ref()
                                    .is_none_or(|current| !Arc::ptr_eq(current, &repo))
                                {
                                    return false;
                                }
                                this.publish_docs_tree(tree, done, window, cx);
                                true
                            })
                            .unwrap_or(false);
                        if !published {
                            break;
                        }
                    }
                    if done {
                        break;
                    }
                }
                Ok(())
            }
            .await;
            _ = this.update_in(cx, |this, window, cx| {
                if this
                    .repository
                    .as_ref()
                    .is_none_or(|current| !Arc::ptr_eq(current, &repo))
                {
                    return;
                }
                this.docs_state.docs_tree_loading = false;
                if let Err(error) = result
                    && this.view == WorkspaceView::Docs
                {
                    this.show_error(error, window, cx);
                }
                this.load_docs_tree(window, cx);
                this.resume_document_tree_reveal(window, cx);
                cx.notify();
            });
        });
    }

    fn publish_docs_tree(
        &mut self,
        tree: DocumentTree,
        complete: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.docs_state.docs_tree = Rc::new(tree);
        self.docs_state.docs_tree_seeded = true;
        self.docs_state.docs_tree_complete = complete;
        if self.view == WorkspaceView::Docs {
            self.rebuild_refreshed_tree(&self.rows.clone(), cx);
            self.resume_document_tree_reveal(window, cx);
            if self.doc.is_none()
                && self.docs_state.doc_loading.is_none()
                && !self.docs_state.doc_open_failed
                && let Some(path) = self.initial_document()
            {
                self.open_doc(path, None, window, cx);
            }
            self.refresh_open_docs_locator(window, cx);
        }
        cx.notify();
    }

    fn rebuild_refreshed_tree(&mut self, previous: &Rc<Vec<TreeRow>>, cx: &App) {
        self.rebuild_tree();
        if self.view == WorkspaceView::Editor {
            self.prune_tree_selection_to_rows();
        }
        self.tree_motion.get_mut().refresh(
            previous,
            &self.rows,
            |row| row.entry.path.clone(),
            self.tree.tree_edit.is_none().then_some(&self.tree_scroll),
            cx,
        );
    }

    pub(super) fn rescan_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(repo) = self.repository.clone() {
            self.apply_repository_changes(
                &repo,
                RepoChanges {
                    rescan: true,
                    refs: true,
                    ..Default::default()
                },
                window,
                cx,
            );
        } else if self.standalone_state.standalone {
            self.sync_document_paths(
                self.files
                    .keys()
                    .filter(|path| !untitled::is_untitled(path))
                    .cloned()
                    .collect(),
                window,
                cx,
            );
            self.refresh_selected_document(window, cx);
        }
    }

    pub(super) fn refresh_tree_paths(
        &mut self,
        directories: impl IntoIterator<Item = PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(repo) = self.repository.clone() {
            self.apply_repository_changes(
                &repo,
                RepoChanges {
                    directories: directories.into_iter().collect(),
                    structure: true,
                    ..Default::default()
                },
                window,
                cx,
            );
        }
    }

    fn queue_workspace_refresh(
        &mut self,
        changes: RepoChanges,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace_refresh_pending.merge(changes);
        if self.workspace_refreshing
            || (self.workspace_refresh_pending.is_empty() && self.tree.tree_load_pending.is_empty())
        {
            return;
        }
        let Some(repo) = self.repository.clone() else {
            return;
        };
        self.workspace_refreshing = true;
        let changes = std::mem::take(&mut self.workspace_refresh_pending);
        let snapshot = self
            .repository_snapshot
            .clone()
            .unwrap_or_else(|| repo.clone());
        let source = repo.clone();
        let renames: Vec<_> = changes
            .renames
            .iter()
            .enumerate()
            .map(|(index, (from, to))| {
                (
                    from.clone(),
                    final_rename_destination(to, &changes.renames[index + 1..]).clone(),
                )
            })
            .filter(|(from, to)| from != to)
            .collect();
        let status_needed = !changes.is_empty();
        let refresh_all = changes.rescan
            || changes.index
            || changes.refs
            || (changes.structure && changes.directories.is_empty());
        let mut directories = std::mem::take(&mut self.tree.tree_load_pending);
        let mut invalidate = BTreeSet::new();
        let visible = |path: &Path| self.tree_directory_is_expanded(path);
        let changed: BTreeSet<_> = if refresh_all {
            snapshot
                .children
                .keys()
                .cloned()
                .chain(self.expanded.iter().filter(|path| visible(path)).cloned())
                .collect()
        } else {
            changes.directories
        };
        for path in changed {
            if visible(&path) {
                directories.insert(path);
            } else if snapshot.children.contains_key(&path) {
                invalidate.insert(path);
            }
        }
        let operation_path = self
            .tree
            .tree_operation_reveal
            .as_ref()
            .filter(|reveal| !reveal.refreshed)
            .map(|reveal| reveal.path.clone());
        // A refresh already in flight cannot acknowledge an operation queued after it began.
        if let Some(path) = &operation_path {
            for parent in path.ancestors().skip(1) {
                invalidate.remove(parent);
                directories.insert(parent.to_owned());
            }
        }
        if status_needed && (refresh_all || !directories.is_empty()) {
            directories.extend(
                self.expanded
                    .iter()
                    .filter(|path| visible(path) && !snapshot.children.contains_key(*path))
                    .cloned(),
            );
        }
        // Read an expanded subtree at its destination before publishing the rename.
        for (from, to) in &renames {
            let (from, to) = (Path::new(from), Path::new(to));
            let expanded = self.expanded.contains(from);
            if expanded || self.tabs.paths().iter().any(|path| path.starts_with(from)) {
                directories.extend(
                    [from.parent(), to.parent()]
                        .into_iter()
                        .flatten()
                        .map(Path::to_owned),
                );
            }
            if expanded && to.parent().is_some_and(visible) {
                directories.extend(self.expanded.iter().filter_map(|path| {
                    let suffix = path.strip_prefix(from).ok()?;
                    path.ancestors()
                        .take_while(|ancestor| ancestor.starts_with(from))
                        .all(|ancestor| self.expanded.contains(ancestor))
                        .then(|| to.join(suffix))
                }));
            }
        }
        let subrepos = self.subrepos.clone();
        let status_task = status_needed.then(|| {
            cx.background_spawn(async move {
                let root_status = source.git_backend().worktree_status().ok()?;
                let mut sub_statuses = Vec::new();
                for sub in subrepos.iter() {
                    if let Ok(backend) = source.git_backend_for(Some(&sub.rel_path))
                        && let Ok(status) = backend.worktree_status()
                    {
                        sub_statuses.push((sub.rel_path.clone(), status));
                    }
                }
                Some(super::file_tree::TreeStatus::from_repositories(
                    root_status,
                    sub_statuses,
                ))
            })
        });
        let attempted = directories.clone();
        let work = cx.background_spawn(async move {
            if directories.is_empty() && invalidate.is_empty() && !changes.refs {
                return Ok(None);
            }
            snapshot
                .refresh_directories(directories, invalidate, changes.refs)
                .map(Some)
        });
        let tree_repo = repo.clone();
        self.workspace_refresh = cx.spawn_in(window, async move |this, cx| {
            let tree = work.await;
            let repo = tree_repo;
            _ = this.update_in(cx, |this, window, cx| {
                if this
                    .repository
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &repo))
                {
                    this.workspace_refreshing = false;
                    this.tree
                        .tree_load_pending
                        .retain(|path| !attempted.contains(path));
                    let (tree, error) = match tree {
                        Ok(tree) => (tree, None),
                        Err(error) => (None, Some(error)),
                    };
                    if let Some(tree) = tree {
                        let previous = this
                            .repository_snapshot
                            .clone()
                            .unwrap_or_else(|| repo.clone());
                        let contains = |repo: &Repository, path: &Path| {
                            path.parent()
                                .and_then(|parent| repo.children.get(parent))
                                .is_some_and(|entries| {
                                    entries.iter().any(|entry| entry.path == path)
                                })
                        };
                        let (moves, deferred): (Vec<_>, Vec<_>) = renames
                            .into_iter()
                            .filter(|(from, to)| {
                                let (from, to) = (Path::new(from), Path::new(to));
                                (contains(&previous, from)
                                    || this.tabs.paths().iter().any(|path| path.starts_with(from))
                                    || this.expanded.contains(from))
                                    && !contains(&tree, from)
                                    && contains(&tree, to)
                                    && !this.tabs.paths().iter().any(|path| path.starts_with(to))
                            })
                            .partition(|(from, _)| {
                                !this.tree_busy
                                    && !this
                                        .saving
                                        .iter()
                                        .chain(this.git_edit.iter())
                                        .any(|path| path.starts_with(from))
                            });
                        if !deferred.is_empty() {
                            let repo = repo.clone();
                            cx.spawn_in(window, async move |this, cx| {
                                cx.background_executor().timer(DEBOUNCE).await;
                                _ = this.update_in(cx, |this, window, cx| {
                                    if this
                                        .repository
                                        .as_ref()
                                        .is_some_and(|current| Arc::ptr_eq(current, &repo))
                                    {
                                        let directories = deferred
                                            .iter()
                                            .flat_map(|(from, to)| [from, to])
                                            .filter_map(|path| {
                                                Path::new(path).parent().map(Path::to_owned)
                                            })
                                            .collect();
                                        this.queue_workspace_refresh(
                                            RepoChanges {
                                                directories,
                                                renames: deferred,
                                                structure: true,
                                                ..Default::default()
                                            },
                                            window,
                                            cx,
                                        );
                                    }
                                });
                            })
                            .detach();
                        }
                        let previous_rows = this.rows.clone();
                        for (from, to) in &moves {
                            let (from, to) = (Path::new(from), Path::new(to));
                            let affected = this.files_for_external_rename(from);
                            this.relocate_tree_path(from, to, affected, window, cx);
                            let paths = this
                                .files
                                .keys()
                                .filter(|path| path.starts_with(to))
                                .cloned()
                                .collect();
                            this.sync_document_paths(paths, window, cx);
                        }
                        // A collapsed ancestor can evict a directory listing without
                        // deleting the directory. Keep its expansion until a parent
                        // listing confirms the directory is gone.
                        this.expanded.retain(|path| {
                            path.ancestors().all(|ancestor| {
                                ancestor
                                    .parent()
                                    .and_then(|parent| tree.children.get(parent))
                                    .is_none_or(|entries| {
                                        entries
                                            .iter()
                                            .any(|entry| entry.directory && entry.path == ancestor)
                                    })
                            })
                        });
                        if previous_snapshot_changed(this, &repo, &tree) {
                            if this.view == WorkspaceView::Editor
                                && this.expanded.iter().any(|path| {
                                    !previous.children.contains_key(path)
                                        && tree.children.contains_key(path)
                                        && !moves.iter().any(|(_, to)| path.starts_with(to))
                                })
                            {
                                this.tree_motion.get_mut().start();
                            }
                            this.repository_snapshot = Some(Arc::new(tree));
                            if this.view == WorkspaceView::Editor {
                                this.rebuild_refreshed_tree(&previous_rows, cx);
                                if this
                                    .tree
                                    .tree_edit
                                    .as_ref()
                                    .is_some_and(|edit| edit.row(&this.rows).is_none())
                                    && !this.tree_busy
                                {
                                    this.finish_tree_edit(window, cx);
                                }
                            }
                            cx.notify();
                        }
                    }
                    this.workspace_refreshing = false;
                    if let Some(reveal) = &mut this.tree.tree_operation_reveal
                        && operation_path
                            .as_ref()
                            .is_some_and(|path| Rc::ptr_eq(path, &reveal.path))
                    {
                        if error.is_some() {
                            this.tree.tree_operation_reveal = None;
                        } else {
                            reveal.refreshed = true;
                        }
                    }
                    if let Some(error) = error {
                        this.tree.tree_reveal = None;
                        if repo.ssh.as_ref().is_some_and(|ssh| ssh.failure().is_some()) {
                            this.reconnect_ssh(window, cx);
                        } else {
                            this.show_error(error, window, cx);
                        }
                    } else {
                        this.finish_tree_reveal(&attempted, window, cx);
                    }
                    this.queue_workspace_refresh(Default::default(), window, cx);
                }
            });
        });
        if let Some(task) = status_task {
            self.tree.tree_status_task = cx.spawn_in(window, async move |this, cx| {
                if let Some(status) = task.await {
                    _ = this.update_in(cx, |this, _, cx| {
                        if this
                            .repository
                            .as_ref()
                            .is_some_and(|current| Arc::ptr_eq(current, &repo))
                            && *this.tree.tree_status != status
                        {
                            this.tree.tree_status = Rc::new(status);
                            cx.notify();
                        }
                    });
                }
            });
        }
    }

    pub(super) fn standalone_watched_files(&self) -> Vec<PathBuf> {
        let mut paths = BTreeSet::new();
        for path in self
            .tabs
            .paths()
            .iter()
            .chain(self.files.keys())
            .chain(
                self.session
                    .open_documents
                    .iter()
                    .flatten()
                    .map(|doc| &doc.path),
            )
            .chain(self.session.document.iter())
        {
            if path.is_absolute() && !untitled::is_untitled(path) {
                paths.insert(path.clone());
            }
        }
        paths.into_iter().collect()
    }

    pub(super) fn standalone_watch_dirs(paths: &[PathBuf]) -> BTreeSet<PathBuf> {
        paths
            .iter()
            .filter_map(|path| path.parent())
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .collect()
    }

    pub(super) fn sync_standalone_watcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.standalone_state.standalone || self.repository.is_some() {
            return;
        }
        let paths = self.standalone_watched_files();
        let dirs = Self::standalone_watch_dirs(&paths);
        if dirs.is_empty() || dirs == self.standalone_state.standalone_watched_dirs {
            return;
        }
        self.watch_repository(window, cx);
    }

    pub(super) fn watch_repository(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.repository_watch = Task::ready(());
        self.repository_watch_active = false;
        let repo = self.repository.clone();
        let standalone_files = if repo.is_none() && self.standalone_state.standalone {
            let files = self.standalone_watched_files();
            self.standalone_state.standalone_watched_dirs = Self::standalone_watch_dirs(&files);
            files
        } else {
            self.standalone_state.standalone_watched_dirs.clear();
            Vec::new()
        };
        if repo.is_none() && standalone_files.is_empty() {
            return;
        }
        let opening = repo.clone();
        let task = cx.background_spawn(async move {
            let watch = if let Some(repo) = opening {
                if let Some(ssh) = &repo.ssh {
                    return ssh.watch_repository().map(|events| (None, events));
                }
                RepoWatcher::open(&repo.root, &repo.common_dir)?
            } else {
                RepoWatcher::open_files(&standalone_files)?
            };
            let events = watch.events.clone();
            Ok((Some(watch), events))
        });
        self.repository_watch = cx.spawn_in(window, async move |this, cx| {
            let ssh = repo.as_ref().and_then(|repo| repo.ssh.as_ref());
            if let Ok((_watch, events)) = task.await {
                _ = this.update_in(cx, |this, window, cx| {
                    this.repository_watch_active = true;
                    this.rescan_workspace(window, cx);
                    if this.view == WorkspaceView::Editor {
                        this.watch_editor_git(window, cx);
                    }
                });
                while events.wake.recv().await.is_ok() {
                    if ssh.is_none() {
                        cx.background_executor().timer(DEBOUNCE).await;
                    }
                    let mut changes = events.take();
                    if !changes.unpaired_renames.is_empty() && ssh.is_none() {
                        let paths = this.update_in(cx, |this, _, _| {
                            this.files
                                .values()
                                .filter_map(|file| {
                                    let absolute = if let Some(repo) = &repo {
                                        repo.root.join(&file.path)
                                    } else {
                                        file.path.clone()
                                    };
                                    Some((absolute, file.document.identity?))
                                })
                                .collect::<Vec<_>>()
                        });
                        let Ok(paths) = paths else {
                            return;
                        };
                        let candidates = std::mem::take(&mut changes.unpaired_renames);
                        let moves = cx
                            .background_spawn(async move {
                                crate::git::watch::match_unpaired_renames(candidates, paths)
                            })
                            .await;
                        if let Some(repo) = &repo {
                            changes
                                .renames
                                .extend(moves.into_iter().filter_map(|(from, to)| {
                                    let from = from.strip_prefix(&repo.root).ok()?.to_str()?;
                                    let to = to.strip_prefix(&repo.root).ok()?.to_str()?;
                                    Some((from.to_owned(), to.to_owned()))
                                }));
                        } else {
                            changes.local_renames.extend(moves);
                        }
                    }
                    if let Some(repo) = repo.as_ref().filter(|repo| repo.ssh.is_none())
                        && !changes.paths.is_empty()
                    {
                        let root = repo.root.clone();
                        changes = cx
                            .background_spawn(async move {
                                changes.classify_ignored_paths(&root);
                                changes
                            })
                            .await;
                    }
                    if ssh.is_some_and(|ssh| !ssh.supports_workspace_files())
                        && !changes.paths.is_empty()
                    {
                        changes.structure = true;
                    }
                    if events.wake.is_closed() {
                        changes.rescan = true;
                    }
                    if !changes.is_empty()
                        && this
                            .update_in(cx, |this, window, cx| {
                                if let Some(repo) = &repo {
                                    this.apply_repository_changes(repo, changes, window, cx);
                                } else if changes.rescan
                                    || !changes.local_renames.is_empty()
                                    || changes.local_paths.iter().any(|changed| {
                                        this.standalone_watched_files()
                                            .iter()
                                            .any(|file| file.starts_with(changed))
                                    })
                                {
                                    this.apply_standalone_changes(
                                        changes.local_renames,
                                        window,
                                        cx,
                                    );
                                }
                            })
                            .is_err()
                    {
                        return;
                    }
                }
                _ = this.update_in(cx, |this, window, cx| {
                    this.repository_watch_active = false;
                    this.rescan_workspace(window, cx);
                    if this.view == WorkspaceView::Editor {
                        this.watch_editor_git(window, cx);
                    }
                });
            }
            loop {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                if ssh.is_some_and(|ssh| ssh.failure().is_some()) {
                    break;
                }
                if this
                    .update_in(cx, |this, window, cx| {
                        if window.is_window_active() {
                            this.rescan_workspace(window, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
    }

    pub(super) fn apply_standalone_changes(
        &mut self,
        renames: Vec<(PathBuf, PathBuf)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.standalone_state.standalone {
            return;
        }
        let paths: BTreeSet<PathBuf> = self.standalone_watched_files().into_iter().collect();
        let candidates = paths
            .into_iter()
            .filter_map(|path| {
                let target = final_rename_destination(&path, &renames);
                (target != &path).then(|| (path.clone(), target.to_owned()))
            })
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            self.rescan_workspace(window, cx);
            return;
        }
        let check = cx.background_spawn(async move {
            candidates
                .into_iter()
                .filter(|(from, to)| {
                    fs::symlink_metadata(from)
                        .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
                        && crate::repository::canonical_local_file(to).is_ok_and(|path| path == *to)
                })
                .collect::<Vec<_>>()
        });
        cx.spawn_in(window, async move |this, cx| {
            let moves = check.await;
            let retry = this.update_in(cx, |this, window, cx| {
                if !this.standalone_state.standalone {
                    return Vec::new();
                }
                let mut retry = Vec::new();
                for (from, to) in moves {
                    if this.tabs.index(&to).is_some() || this.files.contains_key(&to) {
                        continue;
                    }
                    if this.saving.contains(&from) {
                        retry.push((from, to));
                    } else {
                        let affected = this.files_for_external_rename(&from);
                        this.relocate_tree_path(&from, &to, affected, window, cx);
                    }
                }
                this.rescan_workspace(window, cx);
                retry
            });
            if let Ok(retry) = retry
                && !retry.is_empty()
            {
                cx.background_executor().timer(DEBOUNCE).await;
                _ = this.update_in(cx, |this, window, cx| {
                    this.apply_standalone_changes(retry, window, cx);
                });
            }
        })
        .detach();
    }

    pub(super) fn apply_repository_changes(
        &mut self,
        repo: &Arc<Repository>,
        mut changes: RepoChanges,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .repository
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, repo))
        {
            return;
        }
        if changes.rescan
            || changes
                .paths
                .contains(crate::language::worktree::CONFIG_PATH)
        {
            self.refresh_worktree_language(window, cx);
        }
        let git_rescan = changes.rescan;
        if !self.standalone_state.standalone && (git_rescan || changes.refs) {
            self.refresh_worktrees(cx);
        }
        changes.rescan |= changes.ignored_paths.iter().any(|path| {
            Path::new(path)
                .file_name()
                .is_some_and(|name| name == ".gitignore")
        });
        if changes.index || changes.structure || changes.refs || changes.rescan {
            self.invalidate_locator_paths_for_changes(
                changes.rescan || changes.refs,
                &changes.directories,
                &changes.paths,
            );
        }
        let changed = |path: &Path| {
            !path.is_absolute()
                && !untitled::is_untitled(path)
                && (changes.rescan
                    || changes.refs
                    || changes
                        .paths
                        .iter()
                        .chain(&changes.ignored_paths)
                        .any(|changed| path.starts_with(changed))
                    || (repo.ssh.is_none()
                        && (!changes.paths.is_empty() || !changes.ignored_paths.is_empty())
                        && repo
                            .resolve(path)
                            .ok()
                            .and_then(|target| {
                                target.strip_prefix(&repo.root).ok().map(Path::to_owned)
                            })
                            .is_some_and(|target| {
                                target != path
                                    && changes
                                        .paths
                                        .iter()
                                        .chain(&changes.ignored_paths)
                                        .any(|changed| target.starts_with(changed))
                            }))
                    || changes
                        .local_paths
                        .iter()
                        .any(|changed| path.starts_with(changed)))
        };
        if !changes.paths.is_empty()
            || !changes.ignored_paths.is_empty()
            || !changes.local_paths.is_empty()
            || changes.refs
            || changes.rescan
        {
            self.file_probes.invalidate(changed);
            self.markdown_titles.invalidate(changed);
            self.invalidate_locator_titles(changed);
            cx.notify();
            Rc::make_mut(&mut self.file_formats).retain(|path, _| !changed(path));
            if self.loading_file.is_none()
                && self.view == WorkspaceView::Editor
                && let Some((path, _)) = self.active_file_information()
                && changed(path)
            {
                self.request_file(
                    path.to_owned(),
                    FileOpen::Restore {
                        from: None,
                        preserve_tree: false,
                    },
                    window,
                    cx,
                );
            }
            let paths = self
                .files
                .keys()
                .filter(|path| changed(path))
                .cloned()
                .collect();
            self.sync_document_paths(paths, window, cx);
        }
        if changes.rescan || changes.refs || changes.structure {
            self.docs_state.docs_tree_dirty = true;
            self.load_docs_tree(window, cx);
        }
        if changes.refs || git_rescan {
            self.load_commit_markers(false, window, cx);
        }
        self.queue_workspace_refresh(changes.clone(), window, cx);
        if self.session.document.as_deref().is_some_and(changed) {
            self.refresh_selected_document(window, cx);
        }
        let images: Vec<_> = self
            .images
            .keys()
            .filter(|path| changed(path))
            .cloned()
            .collect();
        for path in images {
            self.load_image_tab(path, window, cx);
        }
        if changes.subrepo_structure || changes.rescan {
            self.refresh_subrepositories(window, cx);
        }
        let active = self.tabs.active();
        let active_in_subrepo = active.is_some_and(|path| self.subrepo_for_path(path).is_some());
        let active_changed = active.is_some_and(|path| {
            changes.index
                || changes.refs
                || changes.rescan
                || (changes.subrepo_git && active_in_subrepo)
                || changes
                    .paths
                    .iter()
                    .any(|changed| path.starts_with(changed))
        });
        if self.view == WorkspaceView::Editor && active_changed {
            self.watch_editor_git(window, cx);
        }
        if changes.index
            || changes.refs
            || changes.rescan
            || !changes.paths.is_empty()
            || !changes.local_paths.is_empty()
        {
            self.refresh_conflict_session(window, cx);
        }
        if let Some(panel) = self.git.as_ref() {
            let subrepos = self.subrepos.clone();
            changes.rescan =
                git_rescan || (!changes.directories.is_empty() && changes.paths.is_empty());
            changes.paths.retain(|path| {
                !changes.ignored_paths.contains(path)
                    || crate::repository::resolve_subrepo_owner(&subrepos, Path::new(path))
                        .is_some()
            });
            changes.ignored_paths.clear();
            changes.directories.clear();
            changes.renames.clear();
            changes.structure = false;
            if !changes.is_empty() {
                panel.update(cx, |panel, cx| {
                    panel.workspace_repository_changed(changes, window, cx)
                });
            }
        }
    }

    pub(in crate::workspace) fn refresh_tree_status_only(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.repository.clone() else {
            return;
        };
        let source = repo.clone();
        let subrepos = self.subrepos.clone();
        let task = cx.background_spawn(async move {
            let root_status = source.git_backend().worktree_status().ok()?;
            let mut sub_statuses = Vec::new();
            for sub in subrepos.iter() {
                if let Ok(backend) = source.git_backend_for(Some(&sub.rel_path))
                    && let Ok(status) = backend.worktree_status()
                {
                    sub_statuses.push((sub.rel_path.clone(), status));
                }
            }
            Some(super::file_tree::TreeStatus::from_repositories(
                root_status,
                sub_statuses,
            ))
        });
        self.tree.tree_status_task = cx.spawn_in(window, async move |this, cx| {
            if let Some(status) = task.await {
                _ = this.update_in(cx, |this, _, cx| {
                    if this
                        .repository
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &repo))
                        && *this.tree.tree_status != status
                    {
                        this.tree.tree_status = Rc::new(status);
                        cx.notify();
                    }
                });
            }
        });
    }
    pub(super) fn refresh_selected_document(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.view != WorkspaceView::Docs {
            return;
        }
        let Some(path) = self.session.document.clone() else {
            return;
        };
        if let Some(open) = &self.docs_state.doc_loading {
            if open.path == path {
                self.docs_state.doc_refresh_after_open = Some(path);
            }
            return;
        }
        if self
            .doc
            .as_ref()
            .is_some_and(|reader| reader.read(cx).path != path)
        {
            return;
        }
        let previous = self
            .doc
            .as_ref()
            .map(|reader| reader.read(cx).source_text());
        let origin = self.repository.clone();
        let repo = origin.clone();
        let local_text = self
            .local_document_text(&path)
            .filter(|_| !self.standalone_state.standalone);
        let root = repo.as_ref().map_or_else(
            || path.parent().unwrap_or(Path::new("")).to_owned(),
            |repo| repo.root.clone(),
        );
        let current = path.clone();
        enum DocumentReload {
            Unchanged,
            Updated(Box<docs::PreparedDocument>, Rope, Option<ReloadEdits>),
        }
        let load = cx.background_spawn(async move {
            let source = if let Some(local_text) = local_text {
                Ok(Some(local_text.to_string()))
            } else {
                docs::read_for_reload(repo.as_deref(), &current)
            };
            source.and_then(|source| {
                let source =
                    source.ok_or_else(|| anyhow::anyhow!(t!("workspace.tree_file_missing")))?;
                if previous.as_ref().is_some_and(|old| old.as_ref() == source) {
                    return Ok(DocumentReload::Unchanged);
                }
                let after = Rope::from(source.as_str());
                let edits = previous.map(|old| ReloadEdits::new(Rope::from(old.as_ref()), &source));
                let remote = repo
                    .as_ref()
                    .filter(|_| !current.is_absolute())
                    .and_then(|repo| repo.remote_resources());
                let document = docs::PreparedDocument::from_source(source, remote)?;
                Ok(DocumentReload::Updated(Box::new(document), after, edits))
            })
        });
        // Replacing the waiter prevents older requests from publishing after a new write.
        self.docs_state.doc_sync = cx.spawn_in(window, async move |this, cx| {
            let can_publish = |this: &Self| {
                this.view == WorkspaceView::Docs
                    && match (&this.repository, &origin) {
                        (Some(current), Some(origin)) => Arc::ptr_eq(current, origin),
                        (None, None) => true,
                        _ => false,
                    }
                    && this.session.document.as_ref() == Some(&path)
                    && this.docs_state.doc_loading.is_none()
            };
            let result = load.await;
            _ = this.update_in(cx, |this, window, cx| {
                if !can_publish(this) {
                    return;
                }
                let (document, after, edits) = match result {
                    Ok(DocumentReload::Updated(document, after, edits)) => {
                        (*document, after, edits)
                    }
                    Ok(DocumentReload::Unchanged) => {
                        this.docs_state.doc_reload_warning = None;
                        return;
                    }
                    Err(error) => {
                        let message = SharedString::from(format!("{error:#}"));
                        if this.docs_state.doc_reload_warning.as_ref() != Some(&message) {
                            toast::warning(window, cx, message.clone());
                            this.docs_state.doc_reload_warning = Some(message);
                        }
                        return;
                    }
                };
                let workspace = cx.weak_entity();
                let reader = cx.new(|cx| {
                    let mut reader =
                        DocReader::new(root, path.clone(), document, None, workspace, window, cx);
                    reader.set_find_history(this.doc_find_history(), cx);
                    reader
                });
                let typography = this.config.current().docs;
                reader.update(cx, |reader, cx| {
                    reader.set_typography(typography, cx);
                    reader.set_outline_layout(
                        this.outline_width,
                        this.outline_visibility,
                        this.standalone_state.standalone,
                    );
                    if let (Some(previous), Some(edits)) = (&this.doc, &edits) {
                        reader.inherit_document(
                            previous,
                            |offset| edits.map_anchor(&after, offset),
                            window,
                            cx,
                        );
                    } else {
                        reader.restore_position(this.session.documents.get(&path).copied());
                    }
                });
                this.update_document_title(&path, reader.read(cx).document_title());
                cx.observe(&reader, |_, _, cx| cx.notify()).detach();
                this.doc = Some(reader);
                this.docs_state.doc_open_failed = false;
                this.docs_state.doc_reload_warning = None;
                cx.notify();
            });
        });
    }

    pub(super) fn sync_document_paths(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for path in &paths {
            if let Some(view) = self.large_files.get(path) {
                view.update(cx, |view, cx| view.mark_stale(cx));
            }
        }
        let paths = paths
            .into_iter()
            .filter_map(|path| {
                if untitled::is_untitled(&path) {
                    return None;
                }
                let file = self.files.get_mut(&path)?;
                let editor = file.editor.read(cx);
                let before = editor.text().clone();
                let invalid_utf8 = editor.invalid_utf8().clone();
                let clean = if file.large_file {
                    !file.is_dirty()
                } else {
                    before == file.saved && invalid_utf8 == file.document.saved_invalid_utf8
                };
                file.sync_revision += 1;
                Some((
                    path,
                    file.editor.entity_id(),
                    file.document.draft_baseline(),
                    file.document.edit_baseline(),
                    file.sync_revision,
                    before,
                    invalid_utf8,
                    clean,
                    file.large_file,
                ))
            })
            .collect::<Vec<_>>();
        if paths.is_empty() {
            return;
        }
        let origin = self.repository.clone();
        let repo = origin.clone();
        let read = cx.background_spawn(async move {
            paths
                .into_iter()
                .map(
                    |(
                        path,
                        editor,
                        baseline,
                        edit_baseline,
                        revision,
                        before,
                        invalid_utf8,
                        clean,
                        is_large,
                    )| {
                        let disk = Document::read_for_editor_sync(repo.as_deref(), &path);
                        let recovered = (!is_large
                            && !clean
                            && baseline != edit_baseline
                            && Document::matches_recovered_baseline(
                                edit_baseline,
                                &before,
                                &invalid_utf8,
                            ))
                        .then(|| (before.clone(), invalid_utf8.clone()));
                        let matches_before = disk
                            .as_ref()
                            .ok()
                            .and_then(Option::as_ref)
                            .is_some_and(|disk| disk.matches_editor_buffer(&before, &invalid_utf8));
                        let reload = disk
                            .as_ref()
                            .ok()
                            .and_then(Option::as_ref)
                            .filter(|disk| {
                                !disk.large_file
                                    && (clean || recovered.is_some())
                                    && !matches_before
                            })
                            .map(|disk| ReloadEdits::new(before, &disk.saved_text));
                        let reload_large = disk
                            .as_ref()
                            .ok()
                            .and_then(Option::as_ref)
                            .is_some_and(|disk| disk.large_file && clean && !matches_before);
                        (
                            path,
                            editor,
                            baseline,
                            revision,
                            disk,
                            reload,
                            reload_large,
                            recovered,
                        )
                    },
                )
                .collect::<Vec<_>>()
        });
        cx.spawn_in(window, async move |this, cx| {
            let documents = read.await;
            let same_repository = |workspace: &Self| match (&workspace.repository, &origin) {
                (Some(current), Some(origin)) => Arc::ptr_eq(current, origin),
                (None, None) => true,
                _ => false,
            };
            let retry = this.update_in(cx, |this, window, cx| {
                if !same_repository(this) {
                    return Vec::new();
                }
                let mut changed = false;
                let mut synced_paths = Vec::new();
                let mut retry = Vec::new();
                for (path, editor_id, baseline, revision, disk, reload, reload_large, recovered) in
                    documents
                {
                    let Some(file) = this.files.get_mut(&path).filter(|file| {
                        file.editor.entity_id() == editor_id && file.sync_revision == revision
                    }) else {
                        continue;
                    };
                    let editor = file.editor.read(cx);
                    if this.git_edit.contains(&path)
                        || this.saving.contains(&path)
                        || file.document.draft_baseline() != baseline
                        || editor.is_composing()
                    {
                        retry.push((path, editor_id, revision));
                        continue;
                    }
                    let clean = if file.large_file {
                        !file.is_dirty()
                    } else {
                        editor.text() == &file.saved
                            && *editor.invalid_utf8() == file.document.saved_invalid_utf8
                            || recovered.as_ref().is_some_and(|(text, markers)| {
                                editor.text() == text && editor.invalid_utf8() == markers
                            })
                    };
                    if let Err(error) = &disk
                        && let Some(&issue) =
                            error.downcast_ref::<crate::repository::FileReadIssue>()
                    {
                        if file.document.disk_issue != Some(issue) {
                            file.document.disk_issue = Some(issue);
                            changed = true;
                        }
                        if issue == crate::repository::FileReadIssue::Binary {
                            Rc::make_mut(&mut this.file_formats)
                                .insert(path, file_icons::KnownFormat::Binary);
                        }
                        continue;
                    }
                    let was_uneditable = disk.is_ok() && file.document.disk_issue.take().is_some();
                    changed |= was_uneditable;
                    let mut disk = match disk {
                        Ok(Some(disk)) => {
                            Rc::make_mut(&mut this.file_formats)
                                .insert(path.clone(), file_icons::KnownFormat::Text);
                            disk
                        }
                        Ok(None) => {
                            if !file.missing {
                                changed = true;
                                file.missing = true;
                                file.external = None;
                                file.pending_draft = true;
                                file.revision += 1;
                                if let Some(panel) = &this.git {
                                    panel.update(cx, |panel, cx| {
                                        panel.repository_source_changed(path, cx)
                                    });
                                }
                            }
                            continue;
                        }
                        Err(_) => continue,
                    };
                    let was_missing = file.missing;
                    file.document.identity = disk.identity;
                    if disk.draft_baseline() == baseline
                        && !was_missing
                        && !was_uneditable
                        && !file.document.conflict
                        && file.unconfirmed_save.is_none()
                    {
                        continue;
                    }
                    let matches_disk =
                        disk.matches_editor_buffer(editor.text(), editor.invalid_utf8());
                    let disk_matches_baseline =
                        disk.draft_baseline() == file.document.edit_baseline();
                    let confirmed = file
                        .unconfirmed_save
                        .as_ref()
                        .is_some_and(|(text, markers)| disk.matches_editor_buffer(text, markers));
                    if !clean && !matches_disk && !disk_matches_baseline && !confirmed {
                        let new_conflict = !file.document.conflict;
                        file.missing = false;
                        file.unconfirmed_save = None;
                        file.document.conflict = true;
                        let disk_baseline = disk.draft_baseline();
                        if file
                            .external
                            .as_ref()
                            .is_none_or(|(baseline, ..)| *baseline != disk_baseline)
                        {
                            let ext_rope = if disk.large_file {
                                Rope::new()
                            } else {
                                disk.into_rope()
                            };
                            file.external =
                                Some((disk_baseline, ext_rope, disk.saved_invalid_utf8));
                        }
                        if !new_conflict && !was_missing {
                            continue;
                        }
                    } else {
                        let reload = if clean && !matches_disk && !confirmed && !reload_large {
                            let Some(reload) =
                                reload.filter(|reload| &reload.before == editor.text())
                            else {
                                retry.push((path, editor_id, revision));
                                continue;
                            };
                            Some(reload)
                        } else {
                            None
                        };
                        file.apply_synced_document(
                            disk,
                            reload,
                            clean && !matches_disk && reload_large,
                            window,
                            cx,
                        );
                        synced_paths.push(path.clone());
                    }
                    changed = true;
                    if let Some(panel) = &this.git {
                        panel.update(cx, |panel, cx| panel.repository_source_changed(path, cx));
                    }
                }
                if changed {
                    for path in synced_paths {
                        this.refresh_auto_language(&path, false, window, cx);
                    }
                    this.queue_drafts(window, cx);
                    this.sync_all_conflict_decorations(cx);
                    if this.view == WorkspaceView::Editor {
                        if this.active_file().is_some_and(|file| {
                            file.document.conflict || this.file_editor_locked(file)
                        }) {
                            this.lsp.language_format = Task::ready(());
                        }
                        this.watch_editor_git(window, cx);
                    }
                    cx.notify();
                }
                retry
            });
            let Ok(retry) = retry else { return };
            if !retry.is_empty() {
                cx.background_executor().timer(DEBOUNCE).await;
                _ = this.update_in(cx, |this, window, cx| {
                    if same_repository(this) {
                        let paths = retry
                            .into_iter()
                            .filter_map(|(path, editor_id, revision)| {
                                let file = this.files.get(&path)?;
                                (file.editor.entity_id() == editor_id
                                    && file.sync_revision == revision)
                                    .then_some(path)
                            })
                            .collect();
                        this.sync_document_paths(paths, window, cx);
                    }
                });
            }
        })
        .detach();
    }
}

fn final_rename_destination<'a, P: PartialEq>(mut path: &'a P, renames: &'a [(P, P)]) -> &'a P {
    for (from, to) in renames {
        if path == from {
            path = to;
        }
    }
    path
}

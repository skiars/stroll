use gpui_component::{
    button::ButtonVariants as _,
    checkbox::Checkbox,
    input::{Input, InputEvent, InputState},
};

use super::*;
use crate::{
    remote::RepoPath,
    repository::files::{FileOperation, valid_name},
};

actions!(
    workspace,
    [
        CopyTreeEntry,
        CutTreeEntry,
        PasteTreeEntry,
        MoveTreeClipboard
    ]
);
#[derive(Clone)]
pub(super) struct TreeDragEntry {
    pub(super) path: PathBuf,
    pub(super) directory: bool,
}

#[derive(Clone)]
pub(super) struct TreeDrag {
    pub(super) repo: Arc<Repository>,
    pub(super) entries: Vec<TreeDragEntry>,
}

impl Render for TreeDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label: SharedString = match self.entries.as_slice() {
            [entry] => file_name(&entry.path).to_owned().into(),
            entries => t!("workspace.tree_drag_many", count = entries.len())
                .into_owned()
                .into(),
        };
        path_drag_label(label, cx)
    }
}

pub(super) fn path_drag_label(label: SharedString, cx: &App) -> Div {
    let palette = Palette::for_mode(cx.theme().mode);
    div()
        .px_2()
        .py_1()
        .rounded_md()
        .bg(palette.elevated)
        .text_color(palette.ink)
        .child(label)
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct TreeClipboard {
    paths: Vec<PathBuf>,
    cut: bool,
}

#[derive(Clone)]
enum Source {
    Worktree(PathBuf),
    Local(PathBuf, Option<Arc<tempfile::TempDir>>),
}

impl Source {
    fn path(&self) -> &Path {
        match self {
            Self::Worktree(path) | Self::Local(path, _) => path,
        }
    }

    fn worktree_path(&self, repo: &Repository) -> Option<PathBuf> {
        match self {
            Self::Worktree(path) => Some(path.clone()),
            Self::Local(path, _) if repo.ssh.is_none() => {
                // Resolve the clipboard path without following a symbolic link at the source entry.
                let parent = path.parent()?.canonicalize().ok()?;
                let relative = parent.strip_prefix(&repo.root).ok()?;
                Some(relative.join(path.file_name()?))
            }
            Self::Local(..) => None,
        }
    }
}

#[derive(Clone)]
enum Paste {
    Internal(TreeClipboard),
    Native { paths: ExternalPaths, cut: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConflictKind {
    None,
    SamePath,
    BatchSource,
    BatchDestination { existing: Option<bool> },
    Existing { dest_is_dir: bool },
}

impl ConflictKind {
    fn from_existing(existing: Option<bool>) -> Self {
        existing.map_or(Self::None, |dest_is_dir| Self::Existing { dest_is_dir })
    }

    fn needs_new_name(self) -> bool {
        matches!(
            self,
            Self::SamePath | Self::BatchSource | Self::BatchDestination { .. }
        )
    }
}

#[derive(Clone)]
struct TransferPlanItem {
    source: Source,
    worktree_source: Option<PathBuf>,
    source_is_dir: bool,
    original_name: String,
    destination: PathBuf,
    conflict: ConflictKind,
    overwrite: bool,
    skip: bool,
}

#[derive(Clone, Copy)]
struct SucceededTransfer {
    source_is_dir: bool,
    dest_is_dir: bool,
    overwrite: bool,
}

impl Workspace {
    pub(super) fn tree_drag_available(&self) -> bool {
        !self.tree_busy
            && self.tree.tree_edit.is_none()
            && self.view == WorkspaceView::Editor
            && self.accepts_file_drop()
    }

    pub(super) fn tree_entry_drag_available(&self) -> bool {
        !self.tree_busy
            && self.tree.tree_edit.is_none()
            && matches!(self.view, WorkspaceView::Editor | WorkspaceView::Docs)
            && self.accepts_file_drop()
    }

    pub(super) fn tree_transfer_available(&self) -> bool {
        self.tree_drag_available()
            && self.repository.as_ref().is_some_and(|repo| {
                repo.ssh
                    .as_ref()
                    .is_none_or(|ssh| ssh.supports_workspace_transfer() && ssh.failure().is_none())
            })
    }

    pub(super) fn tree_clipboard_available(&self, _cx: &App) -> bool {
        self.tree_transfer_available() && self.repository.is_some()
    }

    pub(super) fn tree_paste_available(&self, cx: &App) -> bool {
        self.tree_clipboard_available(cx)
            && (self.tree.tree_clipboard.is_some()
                || (self.can_import_external()
                    && (native_clipboard_available(cx)
                        || cx.read_from_clipboard().is_some_and(|item| {
                            item.entries().iter().any(clipboard_images::is_image)
                        }))))
    }

    fn can_import_external(&self) -> bool {
        self.tree_transfer_available()
            && self.repository.as_ref().is_some_and(|repo| {
                repo.ssh
                    .as_ref()
                    .is_none_or(|ssh| ssh.supports_workspace_import())
            })
    }

    pub(super) fn focus_tree_preserving_selection(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_tree_operation_reveal();
        if self.tree.tree_keyboard_path != path {
            self.vim.dismiss_tree_info();
        }
        self.tree.tree_keyboard_path = path;
        self.tree.tree_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn focus_tree(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tree.tree_selection.clear();
        self.tree.tree_selection_anchor = (!path.as_os_str().is_empty()).then(|| path.clone());
        self.focus_tree_preserving_selection(path, window, cx);
    }

    pub(super) fn tree_key_copy(&mut self, cut: bool, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self.selected_tree_entries();
        if !entries.is_empty() {
            self.tree_copy_entries(&entries, cut, window, cx);
        }
    }

    pub(super) fn tree_copy(
        &mut self,
        entry: &Entry,
        cut: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tree_copy_entries(std::slice::from_ref(entry), cut, window, cx);
    }

    pub(super) fn tree_copy_entries(
        &mut self,
        entries: &[Entry],
        cut: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entries = file_tree::top_level_entries(entries);
        if !self.tree_clipboard_available(cx)
            || entries.is_empty()
            || (!cut && entries.iter().any(|entry| entry.symlink))
        {
            return;
        }
        let repo = self.repository.as_ref().unwrap();
        let relative_paths: Vec<PathBuf> = entries.iter().map(|entry| entry.path.clone()).collect();
        if repo.ssh.is_some() || !native_clipboard_available(cx) {
            if repo
                .ssh
                .as_ref()
                .is_none_or(|ssh| ssh.supports_workspace_import())
                && native_clipboard_available(cx)
                && read_native_clipboard(cx).is_some_and(|item| item.file_list().is_some())
            {
                write_native_clipboard(None, cx);
            }
            self.tree.tree_clipboard = Some(TreeClipboard {
                paths: relative_paths,
                cut,
            });
        } else {
            let paths = relative_paths
                .iter()
                .map(|path| paths::simplified(&repo.root.join(path)))
                .collect();
            let item = ClipboardItem::new_file_list(ExternalPaths(paths), cut);
            if write_native_clipboard(Some(item), cx) {
                self.tree.tree_clipboard = None;
            } else {
                self.tree.tree_clipboard = Some(TreeClipboard {
                    paths: relative_paths,
                    cut,
                });
            }
        }
        cx.notify();
    }

    pub(super) fn tree_key_paste(
        &mut self,
        force_move: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = &self.tree.tree_keyboard_path;
        let directory = if path.as_os_str().is_empty() {
            path.clone()
        } else if let Some(row) = self.rows.iter().find(|row| &row.entry.path == path) {
            if row.entry.directory {
                path.clone()
            } else {
                path.parent().unwrap_or(Path::new("")).to_owned()
            }
        } else {
            return;
        };
        self.tree_paste(directory, force_move, window, cx);
    }

    pub(super) fn tree_paste(
        &mut self,
        directory: PathBuf,
        force_move: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.tree_clipboard_available(cx) {
            return;
        }
        let remote = self.repository.as_ref().unwrap().ssh.is_some();
        let can_import = self.can_import_external();
        let native_files = native_clipboard_available(cx);
        let clipboard = if native_files && can_import {
            read_native_clipboard(cx)
        } else {
            cx.read_from_clipboard()
        };
        if can_import
            && native_files
            && let Some((paths, cut)) = clipboard.as_ref().and_then(ClipboardItem::file_list)
        {
            if remote && (cut || force_move) {
                toast::error(window, cx, t!("workspace.tree_import_copy_only"));
                return;
            }
            self.run_tree_transfer(
                paths
                    .paths()
                    .iter()
                    .cloned()
                    .map(|path| Source::Local(path, None))
                    .collect(),
                directory,
                cut || force_move,
                Some(Paste::Native {
                    paths: paths.clone(),
                    cut,
                }),
                window,
                cx,
            );
            return;
        }
        if !force_move
            && let Some(ClipboardEntry::Image(image)) =
                clipboard.and_then(|item| item.entries.into_iter().find(clipboard_images::is_image))
        {
            if can_import {
                self.prompt_clipboard_image(directory, image, window, cx);
            } else {
                toast::error(window, cx, t!("workspace.tree_import_requires_helper"));
            }
            return;
        }
        if let Some(item) = self.tree.tree_clipboard.clone() {
            let sources = item.paths.iter().cloned().map(Source::Worktree).collect();
            self.run_tree_transfer(
                sources,
                directory,
                item.cut || force_move,
                Some(Paste::Internal(item)),
                window,
                cx,
            );
            return;
        }
        if can_import && native_files {
            toast::transient_info(window, cx, t!("workspace.tree_clipboard_empty"));
        }
    }

    pub(super) fn tree_drop(
        &mut self,
        drag: &TreeDrag,
        directory: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.accepts_tree_drag(drag, &directory) {
            self.run_tree_transfer(
                drag.entries
                    .iter()
                    .map(|entry| Source::Worktree(entry.path.clone()))
                    .collect(),
                directory,
                true,
                None,
                window,
                cx,
            );
        }
    }

    pub(super) fn accepts_tree_drag(&self, drag: &TreeDrag, directory: &Path) -> bool {
        self.tree_transfer_available()
            && !drag.entries.is_empty()
            && self
                .repository
                .as_ref()
                .is_some_and(|repo| Arc::ptr_eq(repo, &drag.repo))
            && drag
                .entries
                .iter()
                .all(|entry| !directory.starts_with(&entry.path))
            && drag
                .entries
                .iter()
                .any(|entry| entry.path.parent() != Some(directory))
    }

    pub(super) fn drop_tree_path_in_editor(
        &mut self,
        drag: &TreeDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.tree_drag_available()
            || !self
                .repository
                .as_ref()
                .is_some_and(|repo| Arc::ptr_eq(repo, &drag.repo))
        {
            return;
        }
        let Some(file) = self
            .active_file()
            .filter(|file| !self.file_editor_locked(file))
        else {
            return;
        };
        let remote = drag.repo.ssh.is_some();
        if remote && file.path.is_absolute() {
            return;
        }
        let Some(directory) = file.path.parent() else {
            return;
        };
        let mut lines = Vec::with_capacity(drag.entries.len());
        for entry in &drag.entries {
            let path = if file.path.is_absolute() {
                paths::relative(&drag.repo.root.join(&entry.path), directory)
            } else {
                paths::relative(&entry.path, directory)
            };
            let Some(path) = path else {
                continue;
            };
            let Some(path) = path.to_str() else {
                continue;
            };
            let text = if remote && cfg!(windows) {
                path.replace('\\', "/")
            } else {
                path.to_owned()
            };
            lines.push(text);
        }
        if lines.is_empty() {
            return;
        }
        let text = lines.join("\n");
        file.editor.update(cx, |editor, cx| {
            if editor.is_editable() {
                editor.insert(text, window, cx);
                editor.focus(window, cx);
            }
        });
    }

    fn import_tree_drop(
        &mut self,
        paths: &ExternalPaths,
        directory: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.can_import_external() {
            self.run_tree_transfer(
                paths
                    .paths()
                    .iter()
                    .cloned()
                    .map(|path| Source::Local(path, None))
                    .collect(),
                directory,
                false,
                None,
                window,
                cx,
            );
        }
    }

    fn accepts_file_offer(&self, offer: &ExternalFileOffer) -> bool {
        self.can_import_external()
            && (!offer.receives_into_destination()
                || self
                    .repository
                    .as_ref()
                    .is_some_and(|repo| repo.ssh.is_none()))
    }

    fn import_file_offer(
        &mut self,
        offer: &ExternalFileOffer,
        directory: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.accepts_file_offer(offer) {
            return;
        }
        let repo = self.repository.as_ref().unwrap().clone();
        let result = if offer.receives_into_destination() {
            (|| {
                let root = repo.root.canonicalize()?;
                let target = root.join(&directory);
                anyhow::ensure!(
                    target.is_dir()
                        && target.starts_with(&root)
                        && target.canonicalize()? == target,
                    "Invalid drop destination"
                );
                Ok((target, None))
            })()
        } else {
            tempfile::Builder::new()
                .prefix("stroll-file-drop-")
                .tempdir()
                .map(|staging| (staging.path().to_owned(), Some(Arc::new(staging))))
                .map_err(anyhow::Error::from)
        };
        let (target, staging) = match result {
            Ok(result) => result,
            Err(error) => {
                toast::error(window, cx, format!("{error:#}"));
                return;
            }
        };
        self.tree_busy = true;
        let receive = offer.receive(target);
        cx.spawn_in(window, async move |this, cx| {
            let result = receive.await;
            _ = this.update_in(cx, |this, window, cx| {
                if !this
                    .repository
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &repo))
                {
                    return;
                }
                this.tree_busy = false;
                match result {
                    Ok(paths) if !paths.is_empty() => {
                        let sources = paths
                            .into_iter()
                            .map(|path| Source::Local(path, staging.clone()))
                            .collect();
                        this.run_tree_transfer(sources, directory, false, None, window, cx);
                    }
                    Ok(_) => {}
                    Err(error) => toast::error(window, cx, format!("{error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn run_tree_transfer(
        &mut self,
        sources: Vec<Source>,
        directory: PathBuf,
        move_entry: bool,
        paste: Option<Paste>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.tree_transfer_available() || sources.is_empty() {
            return;
        }
        let repo = self.repository.as_ref().unwrap().clone();
        if move_entry
            && self
                .saving
                .iter()
                .chain(self.git_edit.iter())
                .any(|pending| {
                    sources.iter().any(|source| match source {
                        Source::Worktree(path) => pending.starts_with(path),
                        Source::Local(path, _) => paths::simplified(&repo.root)
                            .join(pending)
                            .starts_with(path),
                    })
                })
        {
            toast::error(window, cx, t!("workspace.tree_operation_busy"));
            return;
        }
        if move_entry {
            self.cancel_file_open();
        }
        self.tree_busy = true;
        let any_external = sources.iter().any(|source| match source {
            Source::Worktree(_) => false,
            Source::Local(path, _) => repo.ssh.is_some() || !path.starts_with(&repo.root),
        });
        let working = repo.clone();
        let working_dir = directory.clone();
        let preflight = cx.background_spawn(async move {
            let sources: Vec<_> = sources
                .into_iter()
                .map(|source| {
                    let worktree_path = source.worktree_path(&working);
                    (source, worktree_path)
                })
                .collect();
            let worktree_sources: BTreeSet<_> = sources
                .iter()
                .filter_map(|(_, path)| path.clone())
                .collect();
            let mut seen = BTreeSet::new();
            let mut planned_destinations = BTreeSet::new();
            let mut items = Vec::new();
            let mut errors = Vec::new();
            for (source, worktree_source) in sources {
                let raw_path = source.path().to_owned();
                if !seen.insert(raw_path.clone()) {
                    continue;
                }
                let name = match raw_path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .filter(|name| valid_name(name))
                {
                    Some(name) => name.to_owned(),
                    None => {
                        errors.push((raw_path, anyhow::anyhow!(t!("workspace.tree_invalid_name"))));
                        continue;
                    }
                };
                let destination = working_dir.join(&name);
                let source_is_dir = match &source {
                    Source::Worktree(path) => working
                        .entry_exists_for_transfer(path)
                        .ok()
                        .flatten()
                        .unwrap_or(false),
                    Source::Local(path, _) => {
                        path.symlink_metadata().is_ok_and(|meta| meta.is_dir())
                    }
                };
                let same_path = worktree_source.as_ref() == Some(&destination);
                if same_path && move_entry {
                    continue;
                }
                let conflict = if same_path {
                    ConflictKind::SamePath
                } else if worktree_sources.contains(&destination) {
                    ConflictKind::BatchSource
                } else {
                    let existing = match working.entry_exists_for_transfer(&destination) {
                        Ok(existing) => existing,
                        Err(error) => {
                            errors.push((raw_path, error));
                            continue;
                        }
                    };
                    if planned_destinations.contains(&destination) {
                        ConflictKind::BatchDestination { existing }
                    } else {
                        ConflictKind::from_existing(existing)
                    }
                };
                planned_destinations.insert(destination.clone());
                items.push(TransferPlanItem {
                    source,
                    worktree_source,
                    source_is_dir,
                    original_name: name,
                    destination,
                    conflict,
                    overwrite: false,
                    skip: false,
                });
            }
            (items, errors)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (items, errors) = preflight.await;
            _ = this.update_in(cx, |this, window, cx| {
                if !this
                    .repository
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &repo))
                {
                    return;
                }
                let conflict_indices: Vec<_> = items
                    .iter()
                    .enumerate()
                    .filter(|(_, item)| item.conflict != ConflictKind::None)
                    .map(|(index, _)| index)
                    .collect();
                if items.is_empty() {
                    this.tree_busy = false;
                    if !errors.is_empty() {
                        let detail = errors
                            .into_iter()
                            .map(|(path, error)| format!("{} — {error:#}", paths::display(&path)))
                            .collect::<Vec<_>>()
                            .join("\n");
                        toast::error(window, cx, detail);
                    }
                    cx.notify();
                    return;
                }
                let plan = TreeTransferPlan {
                    repo,
                    directory,
                    move_entry,
                    any_external,
                    paste,
                    items,
                    preflight_errors: errors,
                };
                if conflict_indices.is_empty() {
                    this.execute_tree_transfer(plan, window, cx);
                } else {
                    this.open_transfer_conflict_dialog(plan, conflict_indices, window, cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn execute_tree_transfer(
        &mut self,
        plan: TreeTransferPlan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let TreeTransferPlan {
            repo,
            directory,
            move_entry,
            any_external,
            paste,
            items,
            preflight_errors,
        } = plan;
        let active_items: Vec<_> = items.into_iter().filter(|item| !item.skip).collect();
        if active_items.is_empty() {
            self.tree_busy = false;
            if !preflight_errors.is_empty() {
                let detail = preflight_errors
                    .into_iter()
                    .map(|(path, error)| format!("{} — {error:#}", paths::display(&path)))
                    .collect::<Vec<_>>()
                    .join("\n");
                toast::error(window, cx, detail);
            }
            cx.notify();
            return;
        }
        self.tree_busy = true;
        let working = repo.clone();
        let work = cx.background_spawn(async move {
            let mut completed_destinations = BTreeSet::new();
            active_items
                .into_iter()
                .map(|item| {
                    let raw_path = item.source.path().to_owned();
                    let result = (|| -> Result<_> {
                        anyhow::ensure!(
                            !completed_destinations.contains(&item.destination),
                            t!("workspace.tree_destination_exists")
                        );
                        let existing_dir = if item.overwrite {
                            match item.conflict {
                                ConflictKind::Existing { dest_is_dir } => dest_is_dir,
                                _ => working
                                    .entry_exists_for_transfer(&item.destination)?
                                    .unwrap_or(false),
                            }
                        } else {
                            false
                        };
                        let old = match item.source {
                            Source::Worktree(path) => {
                                let version = working.entry_version(&path)?;
                                let operation = FileOperation::Transfer {
                                    destination: RepoPath::from_local(&item.destination)?,
                                    version,
                                    move_entry,
                                    overwrite: item.overwrite,
                                };
                                working.operate(&path, operation)?;
                                Some(path)
                            }
                            Source::Local(path, _staging) => working.import_entry(
                                &path,
                                &item.destination,
                                move_entry,
                                item.overwrite,
                            )?,
                        };
                        completed_destinations.insert(item.destination.clone());
                        Ok((
                            item.destination,
                            old,
                            SucceededTransfer {
                                source_is_dir: item.source_is_dir,
                                dest_is_dir: existing_dir,
                                overwrite: item.overwrite,
                            },
                        ))
                    })();
                    (raw_path, result)
                })
                .collect::<Vec<_>>()
        });
        cx.spawn_in(window, async move |this, cx| {
            let results = work.await;
            _ = this.update_in(cx, |this, window, cx| {
                if !this
                    .repository
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &repo))
                {
                    return;
                }
                this.tree_busy = false;
                let mut refresh = BTreeSet::from([directory.clone()]);
                let mut errors: Vec<String> = preflight_errors
                    .into_iter()
                    .map(|(path, error)| format!("{} — {error:#}", paths::display(&path)))
                    .collect();
                let mut failed = Vec::new();
                let mut succeeded = Vec::new();
                let mut sync_files = Vec::new();
                for (path, result) in results {
                    match result {
                        Ok((destination, old, info)) => {
                            if info.overwrite {
                                this.invalidate_overwritten_target(
                                    OverwrittenTarget {
                                        repo: &repo,
                                        destination: &destination,
                                        source_is_dir: info.source_is_dir,
                                        dest_is_dir: info.dest_is_dir,
                                        reload_file_in_place: old.is_none() || !move_entry,
                                    },
                                    &mut sync_files,
                                    window,
                                    cx,
                                );
                            }
                            if move_entry && let Some(source) = old {
                                refresh.insert(source.parent().unwrap_or(Path::new("")).to_owned());
                                let affected = this.files_for_external_rename(&source);
                                this.relocate_tree_path(
                                    &source,
                                    &destination,
                                    affected,
                                    window,
                                    cx,
                                );
                            }
                            succeeded.push((destination, info.source_is_dir));
                        }
                        Err(error) => {
                            errors.push(format!("{} — {error:#}", paths::display(&path)));
                            failed.push(path);
                        }
                    }
                }
                if !sync_files.is_empty() {
                    this.sync_document_paths(sync_files, window, cx);
                }
                if move_entry {
                    match paste {
                        Some(Paste::Internal(item))
                            if failed.len() < item.paths.len()
                                && this.tree.tree_clipboard.as_ref() == Some(&item) =>
                        {
                            this.tree.tree_clipboard =
                                (!failed.is_empty()).then(|| TreeClipboard {
                                    paths: failed.clone(),
                                    cut: true,
                                });
                        }
                        Some(Paste::Native { paths, cut })
                            if failed.len() < paths.paths().len() =>
                        {
                            let current = read_native_clipboard(cx);
                            if current.as_ref().and_then(ClipboardItem::file_list)
                                == Some((&paths, cut))
                            {
                                let item = (!failed.is_empty()).then(|| {
                                    ClipboardItem::new_file_list(ExternalPaths(failed.into()), true)
                                });
                                write_native_clipboard(item, cx);
                            }
                        }
                        _ => {}
                    }
                }
                if let Some((last_path, last_is_dir)) = succeeded.last() {
                    this.tree.tree_operation_reveal =
                        Some(repo_sync::TreeOperationReveal::with_options(
                            last_path,
                            *last_is_dir,
                            false,
                            true,
                        ));
                    let target_label = if directory.as_os_str().is_empty() {
                        format!("{}/", repo.name)
                    } else {
                        format!("{}/", paths::display(&directory))
                    };
                    let message = if succeeded.len() == 1 {
                        let name = file_name(&succeeded[0].0);
                        if move_entry {
                            t!(
                                "workspace.tree_moved_one",
                                name = name,
                                target = target_label
                            )
                        } else if any_external {
                            t!(
                                "workspace.tree_imported_one",
                                name = name,
                                target = target_label
                            )
                        } else {
                            t!(
                                "workspace.tree_copied_one",
                                name = name,
                                target = target_label
                            )
                        }
                    } else {
                        let count = succeeded.len();
                        if move_entry {
                            t!(
                                "workspace.tree_moved_many",
                                count = count,
                                target = target_label
                            )
                        } else if any_external {
                            t!(
                                "workspace.tree_imported_many",
                                count = count,
                                target = target_label
                            )
                        } else {
                            t!(
                                "workspace.tree_copied_many",
                                count = count,
                                target = target_label
                            )
                        }
                    };
                    toast::info(window, cx, message.into_owned());
                }
                this.refresh_tree_paths(refresh, window, cx);
                if !errors.is_empty() {
                    toast::error(window, cx, errors.join("\n"));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn invalidate_overwritten_target(
        &mut self,
        target: OverwrittenTarget<'_>,
        sync_files: &mut Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let OverwrittenTarget {
            repo,
            destination,
            source_is_dir,
            dest_is_dir,
            reload_file_in_place,
        } = target;
        self.file_probes
            .invalidate(|path| path.starts_with(destination));
        self.markdown_titles
            .invalidate(|path| path.starts_with(destination));
        self.invalidate_locator_titles(|path| path.starts_with(destination));
        Rc::make_mut(&mut self.file_formats).retain(|path, _| !path.starts_with(destination));

        if reload_file_in_place && !source_is_dir && !dest_is_dir {
            let dirty = self.tab_is_dirty(destination);
            if let Err(error) = self.store.discard_draft(repo, destination) {
                self.show_error(error, window, cx);
            }
            if dirty {
                if let Some(file) = self.files.remove(destination) {
                    let mut pending = file.draft_write.lock().unwrap();
                    pending.revision = file.revision;
                }
                if self.tabs.active() == Some(destination) {
                    self.request_file(
                        destination.to_owned(),
                        FileOpen::Restore {
                            from: None,
                            preserve_tree: true,
                        },
                        window,
                        cx,
                    );
                }
            } else if self.files.contains_key(destination) {
                sync_files.push(destination.to_owned());
            }
            if self.images.contains_key(destination) {
                self.load_image_tab(destination.to_owned(), window, cx);
            }
            self.forget_editor_preview(destination);
            return;
        }

        let affected = self.affected_tree_files(destination);
        self.remove_tree_path(repo, destination, affected, window, cx);
    }

    fn open_transfer_conflict_dialog(
        &mut self,
        plan: TreeTransferPlan,
        conflict_indices: Vec<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let move_entry = plan.move_entry;
        let any_external = plan.any_external;
        let workspace = cx.entity().downgrade();
        let dialog_state =
            cx.new(|cx| TransferConflictDialog::new(workspace, plan, conflict_indices, window, cx));
        let title = if move_entry {
            t!("workspace.tree_conflict_move_title")
        } else if any_external {
            t!("workspace.tree_conflict_import_title")
        } else {
            t!("workspace.tree_conflict_copy_title")
        };
        let focus = dialog_state
            .read(cx)
            .rename_mode
            .then(|| dialog_state.read(cx).name_input.read(cx).focus_handle(cx));
        window.open_dialog(cx, move |dialog, _, _| {
            let state = dialog_state.clone();
            let cancel_state = dialog_state.clone();
            let confirm_state = dialog_state.clone();
            dialog
                .centered()
                .width(px(480.))
                .title(title.clone())
                .on_ok(move |_, window, cx| {
                    confirm_state.update(cx, |this, cx| {
                        if this.rename_mode {
                            this.confirm_rename(window, cx);
                        } else if this.can_overwrite() {
                            this.choose_replace(window, cx);
                        }
                    });
                    false
                })
                .on_cancel(move |_, _, cx| {
                    cancel_state.update(cx, |this, cx| this.cancel(cx));
                    true
                })
                .child(state)
        });
        if let Some(focus) = focus {
            window.on_next_frame(move |window, cx| focus.focus(window, cx));
        }
    }
}

/// Resolved batch of file-tree copy or move operations ready to execute or prompt on conflicts.
struct TreeTransferPlan {
    repo: Arc<Repository>,
    directory: PathBuf,
    move_entry: bool,
    any_external: bool,
    paste: Option<Paste>,
    items: Vec<TransferPlanItem>,
    preflight_errors: Vec<(PathBuf, anyhow::Error)>,
}

/// Target entry metadata for cache and buffer invalidation after a tree overwrite.
struct OverwrittenTarget<'a> {
    repo: &'a Arc<Repository>,
    destination: &'a Path,
    source_is_dir: bool,
    dest_is_dir: bool,
    reload_file_in_place: bool,
}

struct TransferConflictDialog {
    workspace: WeakEntity<Workspace>,
    repo: Arc<Repository>,
    directory: PathBuf,
    move_entry: bool,
    any_external: bool,
    paste: Option<Paste>,
    items: Vec<TransferPlanItem>,
    conflict_indices: Vec<usize>,
    preflight_errors: Vec<(PathBuf, anyhow::Error)>,
    cursor: usize,
    rename_mode: bool,
    apply_all: bool,
    checking: bool,
    resolved: bool,
    name_input: Entity<InputState>,
    error: Option<SharedString>,
    _subscription: Subscription,
}

impl TransferConflictDialog {
    fn new(
        workspace: WeakEntity<Workspace>,
        plan: TreeTransferPlan,
        conflict_indices: Vec<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let TreeTransferPlan {
            repo,
            directory,
            move_entry,
            any_external,
            paste,
            items,
            preflight_errors,
        } = plan;
        let name_input = cx.new(|cx| InputState::new(window, cx));
        let subscription =
            cx.subscribe_in(
                &name_input,
                window,
                |this, _, event, window, cx| match event {
                    InputEvent::PressEnter { .. } => {
                        if this.rename_mode {
                            this.confirm_rename(window, cx);
                        }
                    }
                    InputEvent::Change => {
                        if this.error.is_some() {
                            this.error = None;
                            cx.notify();
                        }
                    }
                    _ => {}
                },
            );
        let mut this = Self {
            workspace,
            repo,
            directory,
            move_entry,
            any_external,
            paste,
            items,
            conflict_indices,
            preflight_errors,
            cursor: 0,
            rename_mode: false,
            apply_all: false,
            checking: false,
            resolved: false,
            name_input,
            error: None,
            _subscription: subscription,
        };
        this.load_current(window, cx);
        this
    }

    fn can_overwrite(&self) -> bool {
        self.repo
            .ssh
            .as_ref()
            .is_none_or(|ssh| ssh.supports_workspace_transfer_overwrite())
    }

    fn current_item_index(&self) -> Option<usize> {
        self.conflict_indices.get(self.cursor).copied()
    }

    fn current_item(&self) -> Option<&TransferPlanItem> {
        self.current_item_index().and_then(|ix| self.items.get(ix))
    }

    fn remaining_conflicts(&self) -> usize {
        self.conflict_indices
            .iter()
            .skip(self.cursor + 1)
            .filter(|&&ix| self.items[ix].conflict != ConflictKind::None)
            .count()
    }

    fn dirty_drafts(&self, destination: &Path, cx: &App) -> Vec<String> {
        self.workspace
            .read_with(cx, |workspace, _| {
                workspace
                    .affected_tree_files(destination)
                    .into_iter()
                    .filter(|path| workspace.tab_is_dirty(path))
                    .map(|path| paths::display(&path))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn load_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.current_item().cloned() else {
            return;
        };
        self.rename_mode = item.conflict.needs_new_name();
        self.apply_all = false;
        self.checking = false;
        self.error = None;
        let selection_end = if item.source_is_dir {
            item.original_name.len()
        } else {
            Path::new(&item.original_name)
                .file_stem()
                .filter(|stem| !stem.is_empty())
                .map_or(item.original_name.len(), |stem| stem.len())
        };
        let value = item.original_name;
        self.name_input.update(cx, |state, cx| {
            state.set_value(value, window, cx);
            state.set_selected_range(0..selection_end, cx);
        });
        if self.rename_mode {
            self.name_input.read(cx).focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    fn enter_rename_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.current_item().cloned() else {
            return;
        };
        self.rename_mode = true;
        self.error = None;
        let selection_end = if item.source_is_dir {
            item.original_name.len()
        } else {
            Path::new(&item.original_name)
                .file_stem()
                .filter(|stem| !stem.is_empty())
                .map_or(item.original_name.len(), |stem| stem.len())
        };
        let focus = self.name_input.read(cx).focus_handle(cx);
        self.name_input.update(cx, |state, cx| {
            state.set_value(item.original_name, window, cx);
            state.set_selected_range(0..selection_end, cx);
        });
        focus.focus(window, cx);
        cx.notify();
    }

    fn confirm_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.checking || self.resolved {
            return;
        }
        let Some(current_ix) = self.current_item_index() else {
            return;
        };
        let name = self.name_input.read(cx).value().to_string();
        if !valid_name(&name) {
            self.error = Some(t!("workspace.tree_invalid_name").into());
            cx.notify();
            return;
        }
        let candidate = self.directory.join(&name);
        if self.items[current_ix].worktree_source.as_ref() == Some(&candidate) {
            self.error = Some(t!("workspace.tree_same_file").into());
            cx.notify();
            return;
        }
        if self.destination_reserved(current_ix, &candidate) {
            self.error = Some(t!("workspace.tree_conflict_name_exists", name = &name).into());
            cx.notify();
            return;
        }

        if self.repo.ssh.is_none() {
            match self.repo.entry_exists_for_transfer(&candidate) {
                Ok(Some(_)) => {
                    self.error =
                        Some(t!("workspace.tree_conflict_name_exists", name = &name).into());
                    cx.notify();
                }
                Ok(None) => {
                    self.items[current_ix].destination = candidate;
                    self.items[current_ix].overwrite = false;
                    self.items[current_ix].conflict = ConflictKind::None;
                    self.advance_or_finish(window, cx);
                }
                Err(error) => {
                    self.error = Some(format!("{error:#}").into());
                    cx.notify();
                }
            }
            return;
        }

        self.checking = true;
        cx.notify();
        let repo = self.repo.clone();
        let check_path = candidate.clone();
        let check = cx.background_spawn(async move { repo.entry_exists_for_transfer(&check_path) });
        cx.spawn_in(window, async move |dialog, cx| {
            let result = check.await;
            _ = dialog.update_in(cx, |this, window, cx| {
                this.checking = false;
                if this.resolved {
                    return;
                }
                match result {
                    Ok(Some(_)) => {
                        this.error =
                            Some(t!("workspace.tree_conflict_name_exists", name = &name).into());
                        cx.notify();
                    }
                    Ok(None) => {
                        if let Some(item) = this.items.get_mut(current_ix) {
                            item.destination = candidate;
                            item.overwrite = false;
                            item.conflict = ConflictKind::None;
                        }
                        this.advance_or_finish(window, cx);
                    }
                    Err(error) => {
                        this.error = Some(format!("{error:#}").into());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn destination_reserved(&self, current_ix: usize, destination: &Path) -> bool {
        self.items.iter().enumerate().any(|(ix, item)| {
            ix != current_ix
                && !item.skip
                && item.conflict == ConflictKind::None
                && item.destination == destination
        })
    }

    fn choose_replace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.checking || self.resolved || !self.can_overwrite() {
            return;
        }
        let Some(current_ix) = self.current_item_index() else {
            return;
        };
        if !matches!(
            self.items[current_ix].conflict,
            ConflictKind::Existing { .. }
        ) {
            return;
        }
        self.items[current_ix].overwrite = true;
        self.items[current_ix].conflict = ConflictKind::None;
        if self.apply_all {
            for &ix in self.conflict_indices.iter().skip(self.cursor + 1) {
                if matches!(self.items[ix].conflict, ConflictKind::Existing { .. }) {
                    self.items[ix].overwrite = true;
                    self.items[ix].conflict = ConflictKind::None;
                }
            }
        }
        self.advance_or_finish(window, cx);
    }

    fn choose_skip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.checking || self.resolved {
            return;
        }
        let Some(current_ix) = self.current_item_index() else {
            return;
        };
        self.items[current_ix].skip = true;
        self.items[current_ix].conflict = ConflictKind::None;
        if self.apply_all {
            for &ix in self.conflict_indices.iter().skip(self.cursor + 1) {
                if self.items[ix].conflict != ConflictKind::None {
                    self.items[ix].skip = true;
                    self.items[ix].conflict = ConflictKind::None;
                }
            }
        }
        self.advance_or_finish(window, cx);
    }

    fn advance_or_finish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for next_cursor in (self.cursor + 1)..self.conflict_indices.len() {
            let ix = self.conflict_indices[next_cursor];
            let item = &self.items[ix];
            // An earlier item may have given up this name by choosing a different one or skipping.
            if let ConflictKind::BatchDestination { existing } = item.conflict
                && !self.destination_reserved(ix, &item.destination)
            {
                self.items[ix].conflict = ConflictKind::from_existing(existing);
            }
            if self.items[ix].conflict != ConflictKind::None {
                self.cursor = next_cursor;
                self.load_current(window, cx);
                return;
            }
        }
        self.resolved = true;
        let plan = TreeTransferPlan {
            repo: self.repo.clone(),
            directory: self.directory.clone(),
            move_entry: self.move_entry,
            any_external: self.any_external,
            paste: self.paste.take(),
            items: std::mem::take(&mut self.items),
            preflight_errors: std::mem::take(&mut self.preflight_errors),
        };
        window.close_dialog(cx);
        _ = self.workspace.update(cx, |this, cx| {
            this.execute_tree_transfer(plan, window, cx);
        });
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.resolved {
            return;
        }
        self.resolved = true;
        _ = self.workspace.update(cx, |this, cx| {
            this.tree_busy = false;
            cx.notify();
        });
    }
}

impl Render for TransferConflictDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(item) = self.current_item().cloned() else {
            return div().into_any_element();
        };
        let colors = Palette::for_mode(cx.theme().mode);
        let remaining = self.remaining_conflicts();
        let multiple_items = self.items.len() > 1;
        let can_overwrite = self.can_overwrite();
        let is_checking = self.checking;
        let target_dir = if self.directory.as_os_str().is_empty() {
            format!("{}/", self.repo.name)
        } else {
            format!("{}/", paths::display(&self.directory))
        };
        let dest_display = paths::display(&item.destination);
        let dest_is_dir = matches!(item.conflict, ConflictKind::Existing { dest_is_dir: true });
        let drafts = if !self.rename_mode {
            self.dirty_drafts(&item.destination, cx)
        } else {
            Vec::new()
        };

        let prompt = if matches!(item.conflict, ConflictKind::SamePath) {
            t!(
                "workspace.tree_conflict_same_dir_detail",
                name = item.original_name.as_str()
            )
            .into_owned()
        } else if matches!(
            item.conflict,
            ConflictKind::BatchSource | ConflictKind::BatchDestination { .. }
        ) {
            t!(
                "workspace.tree_conflict_batch_detail",
                name = item.original_name.as_str()
            )
            .into_owned()
        } else if self.rename_mode {
            t!("workspace.tree_conflict_rename_detail", target = target_dir).into_owned()
        } else {
            t!(
                "workspace.tree_conflict_existing_detail",
                path = dest_display.as_str()
            )
            .into_owned()
        };

        v_flex()
            .gap_3()
            .child(div().text_sm().text_color(colors.ink).child(prompt))
            .when(self.rename_mode, |panel| {
                panel
                    .child(
                        div()
                            .debug_selector(|| "tree-conflict-rename-input".into())
                            .child(Input::new(&self.name_input).small()),
                    )
                    .when_some(self.error.clone(), |panel, error| {
                        panel.child(div().text_xs().text_color(colors.danger).child(error))
                    })
            })
            .when(!self.rename_mode && dest_is_dir, |panel| {
                panel.child(
                    div()
                        .text_sm()
                        .text_color(colors.warning)
                        .child(t!("workspace.tree_conflict_replace_dir_warning")),
                )
            })
            .when(!self.rename_mode && !drafts.is_empty(), |panel| {
                panel.child(
                    v_flex()
                        .gap_1()
                        .text_sm()
                        .text_color(colors.danger)
                        .child(t!("workspace.tree_conflict_replace_drafts"))
                        .children(
                            drafts
                                .iter()
                                .take(6)
                                .cloned()
                                .map(|path| div().truncate().child(path)),
                        )
                        .when(drafts.len() > 6, |list| {
                            list.child(t!("workspace.tree_more_drafts", count = drafts.len() - 6))
                        }),
                )
            })
            .when(!self.rename_mode && !can_overwrite, |panel| {
                panel.child(
                    div()
                        .text_sm()
                        .text_color(colors.warning)
                        .child(t!("workspace.tree_overwrite_requires_helper")),
                )
            })
            .when(!self.rename_mode && remaining > 0, |panel| {
                panel.child(
                    Checkbox::new("tree-conflict-apply-all")
                        .debug_selector(|| "tree-conflict-apply-all".into())
                        .small()
                        .label(
                            t!("workspace.tree_conflict_apply_all", count = remaining).into_owned(),
                        )
                        .checked(self.apply_all)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.apply_all = *checked;
                            cx.notify();
                        })),
                )
            })
            .child(
                h_flex()
                    .pt_2()
                    .justify_end()
                    .gap_2()
                    .child(dialog_action_button(
                        action_button("cancel-tree-transfer")
                            .debug_selector(|| "cancel-tree-transfer".into())
                            .secondary()
                            .label(t!("common.cancel")),
                        false,
                        {
                            let dialog = cx.entity();
                            move |window, cx| {
                                dialog.update(cx, |this, cx| this.cancel(cx));
                                window.close_dialog(cx);
                            }
                        },
                    ))
                    .when(multiple_items, |footer| {
                        let dialog = cx.entity();
                        footer.child(dialog_action_button(
                            action_button("skip-tree-transfer")
                                .debug_selector(|| "skip-tree-transfer".into())
                                .secondary()
                                .label(t!("workspace.tree_skip")),
                            is_checking,
                            move |window, cx| {
                                dialog.update(cx, |this, cx| this.choose_skip(window, cx));
                            },
                        ))
                    })
                    .when(!self.rename_mode, |footer| {
                        let rename_dialog = cx.entity();
                        let replace_dialog = cx.entity();
                        footer
                            .child(dialog_action_button(
                                action_button("rename-tree-transfer")
                                    .debug_selector(|| "rename-tree-transfer".into())
                                    .secondary()
                                    .label(t!("workspace.tree_rename_action")),
                                false,
                                move |window, cx| {
                                    rename_dialog.update(cx, |this, cx| {
                                        this.enter_rename_mode(window, cx);
                                    });
                                },
                            ))
                            .child(dialog_action_button(
                                action_button("replace-tree-transfer")
                                    .debug_selector(|| "replace-tree-transfer".into())
                                    .danger()
                                    .label(t!("workspace.tree_replace")),
                                !can_overwrite,
                                move |window, cx| {
                                    replace_dialog.update(cx, |this, cx| {
                                        this.choose_replace(window, cx);
                                    });
                                },
                            ))
                    })
                    .when(self.rename_mode, |footer| {
                        let dialog = cx.entity();
                        footer.child(dialog_action_button(
                            action_button("confirm-tree-transfer-rename")
                                .debug_selector(|| "confirm-tree-transfer-rename".into())
                                .primary()
                                .label(t!("common.confirm")),
                            is_checking,
                            move |window, cx| {
                                dialog.update(cx, |this, cx| {
                                    this.confirm_rename(window, cx);
                                });
                            },
                        ))
                    }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_tree_transfer(
        test: impl FnOnce(&Path, &Entity<Workspace>, &mut VisualTestContext) -> Result<()>,
    ) -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir(&root)?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-qb", "main"])
                .arg(&root)
                .status()?
                .success()
        );
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        cx.update(gpui_component::init);
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut workspace = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1000.), px(640.)));
        visual.update(|window, cx| {
            cx.set_reduce_motion(true);
            window.activate_window();
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: root.clone(),
                        file: None,
                    },
                    window,
                    cx,
                );
            });
        });
        settle(visual, |_, cx| workspace.read(cx).repository_watch_active);
        test(&root, &workspace, visual)
    }

    #[track_caller]
    fn settle(visual: &mut VisualTestContext, ready: impl Fn(&mut Window, &mut App) -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            visual.executor().advance_clock(Duration::from_millis(100));
            visual.run_until_parked();
            if visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
                ready(window, cx)
            }) {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "transfer did not settle"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn start_native_paste(
        root: &Path,
        workspace: &Entity<Workspace>,
        visual: &mut VisualTestContext,
        paths: &[&str],
        directory: &str,
        cut: bool,
    ) {
        let paths = ExternalPaths(paths.iter().map(|path| root.join(path)).collect());
        let sources = paths
            .paths()
            .iter()
            .cloned()
            .map(|path| Source::Local(path, None))
            .collect();
        visual.update(|window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_file_list(paths.clone(), cut));
            workspace.update(cx, |this, cx| {
                this.run_tree_transfer(
                    sources,
                    directory.into(),
                    cut,
                    Some(Paste::Native { paths, cut }),
                    window,
                    cx,
                );
            });
        });
        settle(visual, |window, cx| window.has_active_dialog(cx));
    }

    #[::core::prelude::v1::test]
    fn native_file_paste_in_original_directory_accepts_a_free_name() -> Result<()> {
        with_tree_transfer(|root, workspace, visual| {
            fs::create_dir(root.join("folder"))?;
            fs::write(root.join("folder/source.txt"), "source")?;
            fs::write(root.join("folder/taken.txt"), "existing")?;
            start_native_paste(
                root,
                workspace,
                visual,
                &["folder/source.txt"],
                "folder",
                false,
            );

            visual.simulate_keystrokes("enter");
            visual.update(|window, cx| assert!(window.has_active_dialog(cx)));
            visual.simulate_input("taken");
            visual.simulate_keystrokes("enter");
            visual.update(|window, cx| assert!(window.has_active_dialog(cx)));
            assert_eq!(fs::read(root.join("folder/taken.txt"))?, b"existing");

            visual.simulate_keystrokes(if cfg!(target_os = "macos") {
                "cmd-a"
            } else {
                "ctrl-a"
            });
            visual.simulate_input("copy.txt");
            visual.simulate_keystrokes("enter");
            settle(visual, |_, cx| !workspace.read(cx).tree_busy);
            assert_eq!(fs::read(root.join("folder/copy.txt"))?, b"source");
            assert_eq!(fs::read(root.join("folder/source.txt"))?, b"source");
            Ok(())
        })
    }

    #[::core::prelude::v1::test]
    fn native_file_move_replace_all_preserves_same_batch_destinations() -> Result<()> {
        with_tree_transfer(|root, workspace, visual| {
            for dir in ["left", "right", "target"] {
                fs::create_dir(root.join(dir))?;
            }
            fs::write(root.join("left/dup.txt"), "first")?;
            fs::write(root.join("right/dup.txt"), "second")?;
            fs::write(root.join("left/other.txt"), "third")?;
            fs::write(root.join("target/dup.txt"), "old dup")?;
            fs::write(root.join("target/other.txt"), "old other")?;
            start_native_paste(
                root,
                workspace,
                visual,
                &["left/dup.txt", "right/dup.txt", "left/other.txt"],
                "target",
                true,
            );
            let apply_all = visual
                .debug_bounds("tree-conflict-apply-all")
                .unwrap()
                .center();
            visual.simulate_click(apply_all, Modifiers::default());
            let replace = visual
                .debug_bounds("replace-tree-transfer")
                .unwrap()
                .center();
            visual.simulate_click(replace, Modifiers::default());
            settle(visual, |_, _| true);
            assert!(visual.debug_bounds("replace-tree-transfer").is_none());
            let input = visual.debug_bounds("tree-conflict-rename-input").unwrap();
            assert!(input.size.width > px(0.));

            visual.simulate_keystrokes("enter");
            visual.update(|window, cx| assert!(window.has_active_dialog(cx)));
            visual.simulate_input("dup-second");
            visual.simulate_keystrokes("enter");
            settle(visual, |_, cx| !workspace.read(cx).tree_busy);
            assert_eq!(fs::read(root.join("target/dup.txt"))?, b"first");
            assert_eq!(fs::read(root.join("target/dup-second.txt"))?, b"second");
            assert_eq!(fs::read(root.join("target/other.txt"))?, b"third");
            for source in ["left/dup.txt", "right/dup.txt", "left/other.txt"] {
                assert!(!root.join(source).exists());
            }
            Ok(())
        })
    }

    #[::core::prelude::v1::test]
    fn native_file_paste_reuses_an_unclaimed_destination_after_skip() -> Result<()> {
        with_tree_transfer(|root, workspace, visual| {
            for dir in ["left", "right", "target"] {
                fs::create_dir(root.join(dir))?;
            }
            fs::write(root.join("left/dup.txt"), "first")?;
            fs::write(root.join("right/dup.txt"), "second")?;
            fs::write(root.join("target/dup.txt"), "old")?;
            start_native_paste(
                root,
                workspace,
                visual,
                &["left/dup.txt", "right/dup.txt"],
                "target",
                false,
            );
            let skip = visual.debug_bounds("skip-tree-transfer").unwrap().center();
            visual.simulate_click(skip, Modifiers::default());
            settle(visual, |_, _| true);
            let replace = visual
                .debug_bounds("replace-tree-transfer")
                .unwrap()
                .center();
            visual.simulate_click(replace, Modifiers::default());
            settle(visual, |_, cx| !workspace.read(cx).tree_busy);
            assert_eq!(fs::read(root.join("target/dup.txt"))?, b"second");
            Ok(())
        })
    }

    #[::core::prelude::v1::test]
    fn native_file_batch_protects_original_sources_in_the_destination() -> Result<()> {
        with_tree_transfer(|root, workspace, visual| {
            fs::create_dir(root.join("incoming"))?;
            fs::create_dir(root.join("target"))?;
            fs::write(root.join("incoming/dup.txt"), "incoming")?;
            fs::write(root.join("target/dup.txt"), "original")?;
            start_native_paste(
                root,
                workspace,
                visual,
                &["incoming/dup.txt", "target/dup.txt"],
                "target",
                false,
            );
            assert!(visual.debug_bounds("replace-tree-transfer").is_none());
            visual.simulate_input("dup-incoming");
            visual.simulate_keystrokes("enter");
            settle(visual, |_, _| true);
            visual.simulate_input("dup-original-copy");
            visual.simulate_keystrokes("enter");
            settle(visual, |_, cx| !workspace.read(cx).tree_busy);
            assert_eq!(fs::read(root.join("target/dup.txt"))?, b"original");
            assert_eq!(
                fs::read(root.join("target/dup-original-copy.txt"))?,
                b"original"
            );
            assert_eq!(fs::read(root.join("target/dup-incoming.txt"))?, b"incoming");
            Ok(())
        })
    }
}

pub(super) fn tree_entries_drag_source(
    row: Stateful<Div>,
    entries: Vec<TreeDragEntry>,
    repo: Option<&Arc<Repository>>,
) -> Stateful<Div> {
    let Some(repo) = repo else {
        return row;
    };
    if entries.is_empty() {
        return row;
    }
    row.on_drag(
        TreeDrag {
            repo: repo.clone(),
            entries,
        },
        |drag, _, _, cx| cx.new(|_| drag.clone()),
    )
    .when(repo.ssh.is_none(), |row| {
        row.external_drag_payload(move |drag: &TreeDrag, _, _| {
            let paths: Vec<_> = drag
                .entries
                .iter()
                .filter_map(|entry| {
                    let path = drag.repo.root.join(&entry.path);
                    path.symlink_metadata().ok()?;
                    Some((paths::simplified(&path), entry.directory))
                })
                .collect();
            (!paths.is_empty()).then(|| ExternalDragPayload::Files(FileDragPaths::new(paths)))
        })
    })
}

pub(super) fn tree_path_drag_source(
    row: Stateful<Div>,
    path: PathBuf,
    directory: bool,
    repo: &Arc<Repository>,
) -> Stateful<Div> {
    tree_entries_drag_source(row, vec![TreeDragEntry { path, directory }], Some(repo))
}

pub(super) fn tree_drag_source(
    row: Stateful<Div>,
    entry: &Entry,
    repo: Option<&Arc<Repository>>,
) -> Stateful<Div> {
    let Some(repo) = repo else {
        return row;
    };
    tree_path_drag_source(row, entry.path.clone(), entry.directory, repo)
}

pub(super) type DropHover = Rc<RefCell<Option<(PathBuf, bool)>>>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DropZone {
    Directory,
    File,
    RootContainer,
}

pub(super) fn tree_drop_target(
    row: Stateful<Div>,
    directory: PathBuf,
    zone: DropZone,
    drop_hover: DropHover,
    workspace: WeakEntity<Workspace>,
    colors: Palette,
) -> Stateful<Div> {
    let can_drop = workspace.clone();
    let target = directory.clone();
    let internal = workspace.clone();
    let internal_directory = directory.clone();
    let hover_internal = drop_hover.clone();
    let hover_internal_dir = directory.clone();
    let hover_external = drop_hover.clone();
    let hover_external_dir = directory.clone();
    let hover_offer_dir = directory.clone();
    let offer_workspace = workspace.clone();
    let offer_directory = directory.clone();
    row.can_drop(move |value, _, cx| {
        can_drop
            .read_with(cx, |this, _| {
                if let Some(drag) = value.downcast_ref::<TreeDrag>() {
                    match zone {
                        // Intercept drags on all workspace rows so invalid child rows do not fall
                        // back to the outer root drop zone.
                        DropZone::File | DropZone::Directory => {
                            this.tree_transfer_available()
                                && this
                                    .repository
                                    .as_ref()
                                    .is_some_and(|repo| Arc::ptr_eq(repo, &drag.repo))
                        }
                        DropZone::RootContainer => this.accepts_tree_drag(drag, &target),
                    }
                } else if let Some(offer) = value.downcast_ref::<ExternalFileOffer>() {
                    this.accepts_file_offer(offer)
                } else {
                    value.downcast_ref::<ExternalPaths>().is_some() && this.can_import_external()
                }
            })
            .unwrap_or(false)
    })
    .drag_over::<TreeDrag>(move |style, drag: &TreeDrag, _, _| {
        let valid = !drag.entries.is_empty()
            && drag
                .entries
                .iter()
                .all(|entry| !hover_internal_dir.starts_with(&entry.path))
            && drag
                .entries
                .iter()
                .any(|entry| entry.path.parent() != Some(hover_internal_dir.as_path()));
        if !valid {
            *hover_internal.borrow_mut() = None;
            return style;
        }
        *hover_internal.borrow_mut() = Some((hover_internal_dir.clone(), false));
        match zone {
            DropZone::RootContainer => style,
            DropZone::File => style.bg(colors.accent.opacity(0.08)),
            DropZone::Directory => style.bg(colors.accent.opacity(0.18)),
        }
    })
    .drag_over::<ExternalPaths>(move |style, _, _, _| {
        *hover_external.borrow_mut() = Some((hover_external_dir.clone(), true));
        match zone {
            DropZone::RootContainer => style,
            DropZone::File => style.bg(colors.accent.opacity(0.08)),
            DropZone::Directory => style.bg(colors.accent.opacity(0.18)),
        }
    })
    .drag_over::<ExternalFileOffer>(move |style, _, _, _| {
        *drop_hover.borrow_mut() = Some((hover_offer_dir.clone(), true));
        match zone {
            DropZone::RootContainer => style,
            DropZone::File => style.bg(colors.accent.opacity(0.08)),
            DropZone::Directory => style.bg(colors.accent.opacity(0.18)),
        }
    })
    .on_drop(move |offer: &ExternalFileOffer, window, cx| {
        _ = offer_workspace.update(cx, |this, cx| {
            this.tree.tree_drop_target = None;
            this.import_file_offer(offer, offer_directory.clone(), window, cx)
        });
    })
    .on_drop(move |drag: &TreeDrag, window, cx| {
        _ = internal.update(cx, |this, cx| {
            this.tree.tree_drop_target = None;
            this.tree_drop(drag, internal_directory.clone(), window, cx)
        });
    })
    .on_drop(move |paths: &ExternalPaths, window, cx| {
        _ = workspace.update(cx, |this, cx| {
            this.tree.tree_drop_target = None;
            this.import_tree_drop(paths, directory.clone(), window, cx)
        });
    })
}

pub(super) fn drop_indicator_overlay(
    drop_hover: DropHover,
    last_target: Option<(PathBuf, bool)>,
    repo_name: String,
    workspace: WeakEntity<Workspace>,
    colors: Palette,
    cx: &App,
) -> impl IntoElement {
    let active_pill = if cx.has_active_drag() {
        last_target.as_ref().map(|(dir, external)| {
            let target = if dir.as_os_str().is_empty() {
                if repo_name.is_empty() {
                    "/".to_owned()
                } else {
                    format!("{repo_name}/")
                }
            } else {
                format!("{}/", paths::display(dir))
            };
            let label = if *external {
                t!("workspace.tree_drop_import", target = target)
            } else {
                t!("workspace.tree_drop_move", target = target)
            };
            h_flex()
                .debug_selector(|| "workspace-tree-drop-indicator".into())
                .max_w_full()
                .gap(px(5.))
                .px_2p5()
                .py_1()
                .rounded_md()
                .bg(colors.elevated)
                .border_1()
                .border_color(colors.accent.opacity(0.65))
                .shadow_sm()
                .text_size(px(11.5))
                .text_color(colors.ink)
                .child(icon(IconName::FolderOpen, colors.accent, 13.))
                .child(div().min_w_0().truncate().child(label.into_owned()))
        })
    } else {
        None
    };

    div()
        .absolute()
        .inset_0()
        .flex()
        .items_end()
        .justify_center()
        .p_2()
        .child(
            canvas(
                |_, _, _| (),
                move |_, _, window, cx| {
                    let next_target = if cx.has_active_drag() {
                        drop_hover.borrow().clone()
                    } else {
                        None
                    };
                    if next_target != last_target {
                        let workspace = workspace.clone();
                        window.on_next_frame(move |_, cx| {
                            _ = workspace.update(cx, |this, cx| {
                                if this.tree.tree_drop_target != next_target {
                                    this.tree.tree_drop_target = next_target;
                                    cx.notify();
                                }
                            });
                        });
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
        .children(active_pill)
}

fn native_clipboard_available(cx: &App) -> bool {
    #[cfg(target_os = "linux")]
    return cx.compositor_name() == "Wayland";
    #[cfg(not(target_os = "linux"))]
    {
        let _ = cx;
        cfg!(any(target_os = "macos", target_os = "windows"))
    }
}

fn read_native_clipboard(cx: &App) -> Option<ClipboardItem> {
    #[cfg(target_os = "macos")]
    if let Some(item) = mac_clipboard::read() {
        return Some(item);
    }
    cx.read_from_clipboard()
}

fn write_native_clipboard(item: Option<ClipboardItem>, cx: &mut App) -> bool {
    #[cfg(target_os = "macos")]
    {
        let _ = cx;
        return mac_clipboard::write(item);
    }
    #[cfg(not(target_os = "macos"))]
    {
        cx.write_to_clipboard(item.unwrap_or(ClipboardItem {
            entries: Vec::new(),
        }));
        true
    }
}

#[cfg(target_os = "macos")]
mod mac_clipboard {
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::{
        NSPasteboard, NSPasteboardItem, NSPasteboardTypeFileURL, NSPasteboardWriting,
    };
    use objc2_foundation::{NSArray, NSString};

    use super::*;

    const CUT_TYPE: &str = "app.stroll.file-cut";

    pub(super) fn read() -> Option<ClipboardItem> {
        let pasteboard = NSPasteboard::generalPasteboard();
        let file_url = unsafe { NSPasteboardTypeFileURL };
        let items = pasteboard.pasteboardItems()?;
        let cut_type = NSString::from_str(CUT_TYPE);
        let mut cut = true;
        let paths = items
            .iter()
            .map(|item| {
                let value = item.stringForType(file_url)?;
                cut &= item.stringForType(&cut_type).is_some();
                url::Url::parse(&value.to_string())
                    .ok()?
                    .to_file_path()
                    .ok()
            })
            .collect::<Option<_>>()?;
        let paths = ExternalPaths(paths);
        (!paths.paths().is_empty()).then(|| ClipboardItem::new_file_list(paths, cut))
    }

    pub(super) fn write(item: Option<ClipboardItem>) -> bool {
        let pasteboard = NSPasteboard::generalPasteboard();
        let Some(item) = item else {
            pasteboard.clearContents();
            return true;
        };
        let Some((paths, cut)) = item.file_list() else {
            return false;
        };
        let file_url = unsafe { NSPasteboardTypeFileURL };
        let cut_type = NSString::from_str(CUT_TYPE);
        let items = paths
            .paths()
            .iter()
            .map(|path| {
                let uri = url::Url::from_file_path(path).ok()?;
                let item = NSPasteboardItem::new();
                if !item.setString_forType(&NSString::from_str(uri.as_str()), file_url)
                    || (cut && !item.setString_forType(&NSString::from_str("1"), &cut_type))
                {
                    return None;
                }
                Some(item)
            })
            .collect::<Option<Vec<_>>>();
        let Some(items) = items else {
            return false;
        };
        let objects = items
            .iter()
            .map(|item| ProtocolObject::<dyn NSPasteboardWriting>::from_ref(&**item))
            .collect::<Vec<_>>();
        pasteboard.clearContents();
        pasteboard.writeObjects(&NSArray::from_slice(&objects))
    }
}

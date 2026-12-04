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
struct TreeKeys;
impl Global for TreeKeys {}

#[derive(Clone)]
pub(super) struct TreeDrag {
    pub(super) repo: Arc<Repository>,
    pub(super) path: PathBuf,
}

impl Render for TreeDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::for_mode(cx.theme().mode);
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(palette.elevated)
            .text_color(palette.ink)
            .child(file_name(&self.path).to_owned())
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct TreeClipboard {
    path: PathBuf,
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
    Existing { dest_is_dir: bool },
}

#[derive(Clone)]
struct TransferPlanItem {
    source: Source,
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
    pub(super) fn bind_tree_keys(cx: &mut App) {
        if cx.has_global::<TreeKeys>() {
            return;
        }
        cx.set_global(TreeKeys);
        let (copy, cut, paste) = if cfg!(target_os = "macos") {
            ("cmd-c", "cmd-x", "cmd-v")
        } else {
            ("ctrl-c", "ctrl-x", "ctrl-v")
        };
        let context = Some("WorkspaceFileTree && !Input");
        let navigation = Some("FileTree && !Input");
        cx.bind_keys([
            KeyBinding::new(
                if cfg!(target_os = "macos") {
                    "alt-cmd-shift-c"
                } else {
                    "ctrl-shift-c"
                },
                file_tree::CopyTreeRelativePath,
                navigation,
            ),
            KeyBinding::new("up", file_tree::NavigateTree::Up, navigation),
            KeyBinding::new("down", file_tree::NavigateTree::Down, navigation),
            KeyBinding::new("left", file_tree::NavigateTree::Left, navigation),
            KeyBinding::new("right", file_tree::NavigateTree::Right, navigation),
            KeyBinding::new(
                "space",
                file_tree::OpenTreeFile { preview: true },
                Some("FileTree && !Input && !VimTree"),
            ),
            KeyBinding::new(
                if cfg!(target_os = "macos") {
                    "cmd-down"
                } else {
                    "enter"
                },
                file_tree::OpenTreeFile { preview: false },
                navigation,
            ),
            #[cfg(target_os = "macos")]
            KeyBinding::new(
                "enter",
                file_tree::OpenTreeFile { preview: false },
                Some("FileTree && !WorkspaceFileTree && !Input"),
            ),
            KeyBinding::new("f2", file_tree::RenameTreeEntry, context),
            #[cfg(target_os = "macos")]
            KeyBinding::new("enter", file_tree::RenameTreeEntry, context),
            KeyBinding::new(
                if cfg!(target_os = "macos") {
                    "cmd-backspace"
                } else {
                    "delete"
                },
                file_tree::DeleteTreeEntry,
                context,
            ),
            KeyBinding::new("f5", file_tree::RefreshTree, context),
            KeyBinding::new(copy, CopyTreeEntry, context),
            KeyBinding::new(cut, CutTreeEntry, context),
            KeyBinding::new(paste, PasteTreeEntry, context),
        ]);
        #[cfg(target_os = "macos")]
        cx.bind_keys([KeyBinding::new("alt-cmd-v", MoveTreeClipboard, context)]);
    }

    pub(super) fn tree_drag_available(&self) -> bool {
        !self.tree_busy
            && self.tree_edit.is_none()
            && self.view == WorkspaceView::Editor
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
            && (self.tree_clipboard.is_some()
                || (native_clipboard_available(cx) && self.can_import_external()))
    }

    fn can_import_external(&self) -> bool {
        self.tree_transfer_available()
            && self.repository.as_ref().is_some_and(|repo| {
                repo.ssh
                    .as_ref()
                    .is_none_or(|ssh| ssh.supports_workspace_import())
            })
    }

    pub(super) fn focus_tree(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_tree_operation_reveal();
        if self.tree_keyboard_path != path {
            self.vim.dismiss_tree_info();
        }
        self.tree_keyboard_path = path;
        self.tree_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn tree_key_copy(&mut self, cut: bool, window: &mut Window, cx: &mut Context<Self>) {
        let entry = self
            .rows
            .iter()
            .find(|row| row.entry.path == self.tree_keyboard_path)
            .map(|row| row.entry.clone());
        if let Some(entry) = entry {
            self.tree_copy(&entry, cut, window, cx);
        }
    }

    pub(super) fn tree_copy(
        &mut self,
        entry: &Entry,
        cut: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.tree_clipboard_available(cx) || (!cut && entry.symlink) {
            return;
        }
        let repo = self.repository.as_ref().unwrap();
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
            self.tree_clipboard = Some(TreeClipboard {
                path: entry.path.clone(),
                cut,
            });
        } else {
            let path = paths::simplified(&repo.root.join(&entry.path));
            let item =
                ClipboardItem::new_file_list(ExternalPaths([path].into_iter().collect()), cut);
            if write_native_clipboard(Some(item), cx) {
                self.tree_clipboard = None;
            } else {
                self.tree_clipboard = Some(TreeClipboard {
                    path: entry.path.clone(),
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
        let path = &self.tree_keyboard_path;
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
        if !self.tree_paste_available(cx) {
            return;
        }
        let remote = self.repository.as_ref().unwrap().ssh.is_some();
        if self.can_import_external() && native_clipboard_available(cx) {
            let clipboard = read_native_clipboard(cx);
            if let Some((paths, cut)) = clipboard.as_ref().and_then(ClipboardItem::file_list) {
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
        }
        if let Some(item) = self.tree_clipboard.clone() {
            self.run_tree_transfer(
                vec![Source::Worktree(item.path.clone())],
                directory,
                item.cut || force_move,
                Some(Paste::Internal(item)),
                window,
                cx,
            );
            return;
        }
        toast::info(window, cx, t!("workspace.tree_clipboard_empty"));
    }

    fn tree_drop(
        &mut self,
        drag: &TreeDrag,
        directory: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.accepts_tree_drag(drag, &directory) {
            self.run_tree_transfer(
                vec![Source::Worktree(drag.path.clone())],
                directory,
                true,
                None,
                window,
                cx,
            );
        }
    }

    fn accepts_tree_drag(&self, drag: &TreeDrag, directory: &Path) -> bool {
        self.tree_transfer_available()
            && self
                .repository
                .as_ref()
                .is_some_and(|repo| Arc::ptr_eq(repo, &drag.repo))
            && !directory.starts_with(&drag.path)
            && drag.path.parent() != Some(directory)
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
        let path = if file.path.is_absolute() {
            paths::relative(&drag.repo.root.join(&drag.path), directory)
        } else {
            paths::relative(&drag.path, directory)
        };
        let Some(path) = path else {
            return;
        };
        let Some(path) = path.to_str() else {
            return;
        };
        let text = if remote && cfg!(windows) {
            path.replace('\\', "/")
        } else {
            path.to_owned()
        };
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
            let mut seen = BTreeSet::new();
            let mut planned_destinations = BTreeSet::new();
            let mut items = Vec::new();
            let mut errors = Vec::new();
            for source in sources {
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
                let same_path = match &source {
                    Source::Worktree(path) => path == &destination,
                    Source::Local(path, _) if working.ssh.is_none() => {
                        let resolved_source = path
                            .parent()
                            .and_then(|parent| parent.canonicalize().ok())
                            .map(|parent| parent.join(&name));
                        resolved_source.as_ref() == Some(&working.root.join(&destination))
                    }
                    Source::Local(..) => false,
                };
                if same_path && move_entry {
                    continue;
                }
                let conflict = if same_path {
                    ConflictKind::SamePath
                } else if planned_destinations.contains(&destination) {
                    ConflictKind::Existing { dest_is_dir: false }
                } else {
                    match working.entry_exists_for_transfer(&destination) {
                        Ok(Some(dest_is_dir)) => ConflictKind::Existing { dest_is_dir },
                        Ok(None) => ConflictKind::None,
                        Err(error) => {
                            errors.push((raw_path, error));
                            continue;
                        }
                    }
                };
                if conflict == ConflictKind::None {
                    planned_destinations.insert(destination.clone());
                }
                items.push(TransferPlanItem {
                    source,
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
                if conflict_indices.is_empty() {
                    this.execute_tree_transfer(
                        repo,
                        directory,
                        move_entry,
                        any_external,
                        paste,
                        items,
                        errors,
                        window,
                        cx,
                    );
                } else {
                    this.open_transfer_conflict_dialog(
                        repo,
                        directory,
                        move_entry,
                        any_external,
                        paste,
                        items,
                        conflict_indices,
                        errors,
                        window,
                        cx,
                    );
                }
            });
        })
        .detach();
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_tree_transfer(
        &mut self,
        repo: Arc<Repository>,
        directory: PathBuf,
        move_entry: bool,
        any_external: bool,
        paste: Option<Paste>,
        items: Vec<TransferPlanItem>,
        preflight_errors: Vec<(PathBuf, anyhow::Error)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
            active_items
                .into_iter()
                .map(|item| {
                    let raw_path = item.source.path().to_owned();
                    let result = (|| -> Result<_> {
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
                                    &repo,
                                    &destination,
                                    info.source_is_dir,
                                    info.dest_is_dir,
                                    old.is_none() || !move_entry,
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
                            if failed.is_empty() && this.tree_clipboard.as_ref() == Some(&item) =>
                        {
                            this.tree_clipboard = None;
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
                    this.tree_operation_reveal =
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

    #[allow(clippy::too_many_arguments)]
    fn invalidate_overwritten_target(
        &mut self,
        repo: &Arc<Repository>,
        destination: &Path,
        source_is_dir: bool,
        dest_is_dir: bool,
        reload_file_in_place: bool,
        sync_files: &mut Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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

    #[allow(clippy::too_many_arguments)]
    fn open_transfer_conflict_dialog(
        &mut self,
        repo: Arc<Repository>,
        directory: PathBuf,
        move_entry: bool,
        any_external: bool,
        paste: Option<Paste>,
        items: Vec<TransferPlanItem>,
        conflict_indices: Vec<usize>,
        preflight_errors: Vec<(PathBuf, anyhow::Error)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = cx.entity().downgrade();
        let dialog_state = cx.new(|cx| {
            TransferConflictDialog::new(
                workspace,
                repo,
                directory,
                move_entry,
                any_external,
                paste,
                items,
                conflict_indices,
                preflight_errors,
                window,
                cx,
            )
        });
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
    #[allow(clippy::too_many_arguments)]
    fn new(
        workspace: WeakEntity<Workspace>,
        repo: Arc<Repository>,
        directory: PathBuf,
        move_entry: bool,
        any_external: bool,
        paste: Option<Paste>,
        items: Vec<TransferPlanItem>,
        conflict_indices: Vec<usize>,
        preflight_errors: Vec<(PathBuf, anyhow::Error)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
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
        self.rename_mode = matches!(item.conflict, ConflictKind::SamePath);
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
        let current = &self.items[current_ix];
        let same_as_source = match &current.source {
            Source::Worktree(path) => path == &candidate,
            Source::Local(path, _) if self.repo.ssh.is_none() => {
                let resolved_source = path
                    .parent()
                    .and_then(|parent| parent.canonicalize().ok())
                    .map(|parent| parent.join(&name));
                resolved_source.as_ref() == Some(&self.repo.root.join(&candidate))
            }
            Source::Local(..) => false,
        };
        if same_as_source {
            self.error = Some(t!("workspace.tree_same_file").into());
            cx.notify();
            return;
        }
        let planned_conflict = self.items.iter().enumerate().any(|(ix, item)| {
            ix != current_ix
                && !item.skip
                && item.conflict == ConflictKind::None
                && item.destination == candidate
        });
        if planned_conflict {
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
        if let Some(next_cursor) =
            ((self.cursor + 1)..self.conflict_indices.len()).find(|&cursor| {
                let ix = self.conflict_indices[cursor];
                self.items[ix].conflict != ConflictKind::None
            })
        {
            self.cursor = next_cursor;
            self.load_current(window, cx);
            return;
        }
        self.resolved = true;
        let items = std::mem::take(&mut self.items);
        let preflight_errors = std::mem::take(&mut self.preflight_errors);
        let paste = self.paste.take();
        let repo = self.repo.clone();
        let directory = self.directory.clone();
        let move_entry = self.move_entry;
        let any_external = self.any_external;
        window.close_dialog(cx);
        _ = self.workspace.update(cx, |this, cx| {
            this.execute_tree_transfer(
                repo,
                directory,
                move_entry,
                any_external,
                paste,
                items,
                preflight_errors,
                window,
                cx,
            );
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

pub(super) fn tree_drag_source(
    row: Stateful<Div>,
    entry: &Entry,
    repo: Option<&Arc<Repository>>,
) -> Stateful<Div> {
    let Some(repo) = repo else {
        return row;
    };
    let directory = entry.directory;
    row.on_drag(
        TreeDrag {
            repo: repo.clone(),
            path: entry.path.clone(),
        },
        |drag, _, _, cx| cx.new(|_| drag.clone()),
    )
    .when(repo.ssh.is_none(), |row| {
        row.external_drag_payload(move |drag: &TreeDrag, _, _| {
            let path = drag.repo.root.join(&drag.path);
            path.symlink_metadata().ok()?;
            let path = paths::simplified(&path);
            Some(ExternalDragPayload::Files(FileDragPaths::new([(
                path, directory,
            )])))
        })
    })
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
        let valid = !hover_internal_dir.starts_with(&drag.path)
            && drag.path.parent() != Some(hover_internal_dir.as_path());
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
            this.tree_drop_target = None;
            this.import_file_offer(offer, offer_directory.clone(), window, cx)
        });
    })
    .on_drop(move |drag: &TreeDrag, window, cx| {
        _ = internal.update(cx, |this, cx| {
            this.tree_drop_target = None;
            this.tree_drop(drag, internal_directory.clone(), window, cx)
        });
    })
    .on_drop(move |paths: &ExternalPaths, window, cx| {
        _ = workspace.update(cx, |this, cx| {
            this.tree_drop_target = None;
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
                                if this.tree_drop_target != next_target {
                                    this.tree_drop_target = next_target;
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

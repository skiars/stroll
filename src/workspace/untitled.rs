use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use gpui::prelude::FluentBuilder as _;
use gpui_component::{
    ActiveTheme as _, WindowExt as _,
    dialog::Confirm,
    input::{Input, InputEvent, InputState},
};

use super::path_completion::{PathCompletion, PathCompletionMode, PathCompletionSource};
use super::*;
use crate::remote::{SshSession, SshTarget};

#[cfg(test)]
mod tests;

const UNTITLED_PREFIX: &str = "stroll-untitled:";

static NEXT_UNTITLED_ID: AtomicU64 = AtomicU64::new(1);

/// Returns whether `path` is a synthetic key for an unsaved untitled buffer.
pub(crate) fn is_untitled(path: &Path) -> bool {
    path.to_str()
        .is_some_and(|text| text.starts_with(UNTITLED_PREFIX))
}

/// Allocates a unique synthetic key for a new untitled buffer.
pub(crate) fn next_untitled_path() -> PathBuf {
    let id = NEXT_UNTITLED_ID.fetch_add(1, Ordering::Relaxed);
    PathBuf::from(format!("{UNTITLED_PREFIX}{id}"))
}

/// Chooses the lowest unused display title (`Untitled`, `Untitled 2`, `Untitled 3`, ...).
pub(crate) fn allocate_title(existing: &HashMap<PathBuf, String>) -> String {
    let used: HashSet<&str> = existing.values().map(String::as_str).collect();
    if !used.contains("Untitled") {
        return "Untitled".to_owned();
    }
    for index in 2.. {
        let candidate = format!("Untitled {index}");
        if !used.contains(candidate.as_str()) {
            return candidate;
        }
    }
    unreachable!()
}

pub(crate) fn title<'a>(path: &Path, existing: &'a HashMap<PathBuf, String>) -> Option<&'a str> {
    is_untitled(path).then(|| existing.get(path).map(String::as_str).unwrap_or("Untitled"))
}

pub(super) fn new_local_destination(path: &Path) -> Result<Option<PathBuf>> {
    use std::{fs, io::ErrorKind};

    match fs::symlink_metadata(path) {
        Ok(_) => return Ok(None),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    // Resolve the existing ancestor so aliases use the same draft identity and
    // the eventual write can validate the parent without following new links.
    for ancestor in path.ancestors().skip(1) {
        match ancestor.canonicalize() {
            Ok(parent) => {
                let target = parent.join(path.strip_prefix(ancestor)?);
                anyhow::ensure!(
                    parent.is_dir() && target.components().all(|part| part.as_os_str() != ".git"),
                    t!("storage.local_regular_file")
                );
                return Ok(Some(target));
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                match fs::symlink_metadata(ancestor) {
                    Err(error) if error.kind() == ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                    Ok(_) => return Err(error.into()),
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::bail!(t!("storage.local_regular_file"))
}

impl Workspace {
    pub(super) fn new_file(&mut self, _: &NewFile, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab_bar.confirming_close
            || self.repository_ui.opening.is_some()
            || window.has_active_dialog(cx)
        {
            return;
        }
        if self.standalone_state.standalone || self.repository.is_some() {
            if !self.repository_overlay_open() {
                self.create_untitled_tab(window, cx);
            }
            return;
        }
        self.replace_start_with_standalone(
            WorkspaceView::Editor,
            window,
            cx,
            |this, window, cx| {
                this.create_untitled_tab(window, cx);
            },
        );
    }

    pub(super) fn dirty_untitled_tabs(&self) -> Vec<PathBuf> {
        self.tabs
            .paths()
            .iter()
            .filter(|path| is_untitled(path) && self.tab_is_dirty(path))
            .cloned()
            .collect()
    }

    pub(super) fn create_untitled_tab(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PathBuf {
        let path = next_untitled_path();
        let title = allocate_title(&self.standalone_state.untitled_titles);
        self.standalone_state
            .untitled_titles
            .insert(path.clone(), title);
        if self.view != WorkspaceView::Editor {
            self.switch_view(WorkspaceView::Editor, window, cx);
        }
        if let Some((path, request)) = &mut self.loading_file {
            if self.tabs.index(path).is_some() {
                *request = FileOpen::Background;
            } else {
                self.cancel_file_open();
            }
        }
        self.install_file(
            &path,
            FileBuffer::new(Document::untitled()),
            None,
            window,
            cx,
        );
        self.capture_active_file_position(cx);
        let previous = self.tabs.active().map(Path::to_owned);
        self.tabs.open(path.clone(), false);
        self.finish_tab_selection(previous.as_deref(), window, cx);
        self.locator_visit(&path);
        self.files[&path]
            .editor
            .update(cx, |editor, cx| editor.focus(window, cx));
        self.sync_standalone_title(window, cx);
        app_menu::sync_app_menus(cx);
        path
    }

    pub(super) fn named_draft(
        &mut self,
        destination: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PathBuf {
        if let Some((key, _)) = self
            .standalone_state
            .untitled_destinations
            .iter()
            .find(|(_, target)| **target == destination)
        {
            return key.clone();
        }
        let path = next_untitled_path();
        self.standalone_state
            .untitled_destinations
            .insert(path.clone(), destination);
        self.install_file(
            &path,
            FileBuffer::new(Document::untitled()),
            None,
            window,
            cx,
        );
        path
    }

    pub(super) fn cli_repository_draft(
        &self,
        repo: &Repository,
        path: &Path,
    ) -> Result<Option<PathBuf>> {
        if repo.ssh.is_some() {
            return Ok(None);
        }
        let absolute = crate::instance::resolve_cli_path(&repo.root, path);
        let Some(destination) = new_local_destination(&absolute)? else {
            return Ok(None);
        };
        let relative = destination
            .strip_prefix(&repo.root)
            .map_err(|_| anyhow::anyhow!(t!("common.path_outside_repo")))?;
        Ok((!self.store.has_draft(repo, relative)).then_some(destination))
    }

    pub(super) fn save_new_file(
        &mut self,
        source: PathBuf,
        close_after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tree_busy || self.saving.contains(&source) {
            return;
        }
        if let Some(destination) = self
            .standalone_state
            .untitled_destinations
            .get(&source)
            .cloned()
        {
            if close_after {
                window.close_dialog(cx);
            }
            self.save_untitled(source, destination, close_after, window, cx);
        } else {
            self.start_save_as(source, close_after, window, cx);
        }
    }

    pub(super) fn prompt_untitled_destination(
        &mut self,
        source: PathBuf,
        close_after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = self.display_file_name(&source);
        let extension = if self.is_effective_markdown(&source) {
            "md"
        } else {
            "txt"
        };
        let suggested = format!("{title}.{extension}");
        if close_after {
            window.close_dialog(cx);
        }
        self.saving.insert(source.clone());
        if let Some(repo) = self.repository.as_ref().filter(|repo| repo.ssh.is_some()) {
            self.prompt_remote_untitled_destination(
                source,
                close_after,
                repo.root.clone(),
                suggested,
                window,
                cx,
            );
            return;
        }
        let (directory, suggested) = self
            .standalone_state
            .untitled_destinations
            .get(&source)
            .and_then(|target| {
                let directory = target.ancestors().skip(1).find(|parent| parent.is_dir())?;
                Some((directory.to_path_buf(), title))
            })
            .unwrap_or_else(|| {
                (
                    self.repository
                        .as_ref()
                        .map(|repo| repo.root.clone())
                        .or_else(dirs::home_dir)
                        .unwrap_or_else(|| PathBuf::from(".")),
                    suggested,
                )
            });
        let prompt = cx.prompt_for_new_path(&directory, Some(&suggested));
        cx.spawn_in(window, async move |this, cx| {
            let selected = prompt.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.saving.remove(&source);
                if let Ok(Ok(Some(dest))) = selected {
                    this.save_untitled(source, dest, close_after, window, cx);
                } else {
                    if let Ok(Err(error)) = selected {
                        this.show_error(error, window, cx);
                    }
                    if close_after {
                        this.cancel_tab_close(window, cx);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn prompt_remote_untitled_destination(
        &self,
        source: PathBuf,
        close_after: bool,
        root: PathBuf,
        suggested: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let remote_root = SshTarget::parse(&root).ok().flatten().map_or_else(
            || paths::display(&root),
            |target| target.path.to_string_lossy().into_owned(),
        );
        let session = self.repository.as_ref().and_then(|repo| repo.ssh.clone());
        let workspace = cx.weak_entity();
        let dialog_entity = cx.new(|cx| {
            RemoteSaveAsDialog::new(
                workspace,
                source,
                close_after,
                root,
                remote_root,
                session,
                suggested,
                window,
                cx,
            )
        });
        let focus = dialog_entity.read(cx).input.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let submit = dialog_entity.clone();
            let submit_button = dialog_entity.clone();
            let cancel = dialog_entity.clone();
            let cancel_button = dialog_entity.clone();
            dialog
                .centered()
                .title(t!("menu.save_as"))
                .close_button(false)
                .overlay_closable(false)
                .child(dialog_entity.clone())
                .footer(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(dialog_action_button(
                            action_button("cancel-remote-untitled")
                                .secondary()
                                .label(t!("common.cancel")),
                            false,
                            move |window, cx| {
                                if cancel_button.update(cx, |dialog, cx| dialog.cancel(window, cx))
                                {
                                    window.close_dialog(cx);
                                }
                            },
                        ))
                        .child(dialog_action_button(
                            action_button("save-remote-untitled")
                                .primary()
                                .label(t!("common.save")),
                            false,
                            move |window, cx| {
                                if submit_button.update(cx, |dialog, cx| dialog.submit(window, cx))
                                {
                                    window.close_dialog(cx);
                                }
                            },
                        )),
                )
                .on_ok(move |_, window, cx| {
                    submit.update(cx, |dialog, cx| {
                        if std::mem::take(&mut dialog.ignore_next_confirm) {
                            false
                        } else {
                            dialog.submit(window, cx)
                        }
                    })
                })
                .on_cancel(move |_, window, cx| {
                    cancel.update(cx, |dialog, cx| dialog.cancel(window, cx))
                })
        });
        window.on_next_frame(move |window, cx| {
            focus.update(cx, |input, cx| {
                input.focus(window, cx);
                input.select_all(window, cx);
            });
        });
    }

    pub(super) fn save_untitled(
        &mut self,
        source: PathBuf,
        dest: PathBuf,
        close_after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.files.get(&source) else {
            return;
        };
        if self.saving.contains(&source) {
            return;
        }
        let repo = self.repository.clone();
        let is_bound = self.standalone_state.untitled_destinations.get(&source) == Some(&dest);
        let destination = untitled_destination(repo.as_deref(), dest, is_bound).and_then(|path| {
            anyhow::ensure!(
                !is_untitled(&path) && self.tabs.index(&path).is_none(),
                t!("workspace.tree_destination_exists")
            );
            Ok(path)
        });
        let path = match destination {
            Ok(path) => path,
            Err(error) => {
                self.show_error(error, window, cx);
                if close_after {
                    self.cancel_tab_close(window, cx);
                }
                return;
            }
        };
        let mut document = file.document.clone();
        let saved = file.editor.read(cx).text().clone();
        let text = saved.clone();
        let target = path.clone();
        let write = cx.background_spawn(async move {
            document.recreate_target(repo.as_deref(), &target, &text.to_string())?;
            Ok::<_, anyhow::Error>(document)
        });
        self.saving.insert(source.clone());
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = write.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.saving.remove(&source);
                match result.and_then(|document| {
                    this.bind_untitled_path(&source, &path, document, saved, window, cx)
                }) {
                    Ok(()) => {
                        if close_after {
                            if this.tab_bar.confirming_close {
                                if this.tab_is_dirty(&path) {
                                    this.confirm_tab_close(path, window, cx);
                                } else {
                                    this.finish_tab_close(&path, window, cx);
                                }
                            } else if !this.tab_is_dirty(&path) {
                                this.close_tabs(vec![path], window, cx);
                            }
                        }
                    }
                    Err(error) => {
                        this.show_error(error, window, cx);
                        if close_after {
                            this.cancel_tab_close(window, cx);
                        }
                    }
                }
                app_menu::sync_app_menus(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn bind_untitled_path(
        &mut self,
        source: &Path,
        path: &Path,
        document: Document,
        saved: Rope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        anyhow::ensure!(
            self.tabs.index(path).is_none(),
            t!("workspace.tree_destination_exists")
        );
        let Some(mut file) = self.files.remove(source) else {
            return Ok(());
        };
        if self
            .loading_file
            .as_ref()
            .is_some_and(|(loading, _)| loading == path)
        {
            self.cancel_file_open();
        }
        let active = self.tabs.active() == Some(source);
        self.standalone_state.untitled_titles.remove(source);
        self.standalone_state.untitled_destinations.remove(source);
        if let Some(format) = Rc::make_mut(&mut self.file_formats).remove(source) {
            Rc::make_mut(&mut self.file_formats).insert(path.to_owned(), format);
        }
        let map = |key: &Path| {
            if key == source {
                path.to_owned()
            } else {
                key.to_owned()
            }
        };
        self.tabs.remap(map);
        self.locator_remap_visit(source, path);
        if let Some(history) = self.source_history_mut() {
            history.remap(map);
        }
        self.remap_editor_previews(map);
        self.session.files.remove(source);
        file.path = path.to_owned();
        file.document = document;
        file.committed = file.editor.read(cx).text().clone();
        file.saved = saved;
        file.dirty = file.committed != file.saved;
        file.pending_draft = true;
        file.revision += 1;
        let history = self.history_handler(path, cx);
        file.editor
            .update(cx, |editor, _| editor.set_grouped_history_handler(history));
        let language = file.language_override.clone();
        self.files.insert(path.to_owned(), file);
        self.set_file_language(path, language, window, cx);
        self.resolve_file_language_service(path, cx);
        if self.standalone_state.standalone {
            let _ = self.store.record_standalone_opened(path);
            self.sync_standalone_watcher(window, cx);
            self.sync_standalone_title(window, cx);
        } else {
            self.invalidate_locator_paths();
            self.refresh_tree_paths(path.ancestors().skip(1).map(Path::to_owned), window, cx);
            self.refresh_git_after_save(path, window, cx);
        }
        if active {
            self.finish_tab_selection(Some(source), window, cx);
        }
        self.queue_drafts(window, cx);
        Ok(())
    }
}

pub(super) fn untitled_destination(
    repo: Option<&Repository>,
    dest: PathBuf,
    is_bound: bool,
) -> Result<PathBuf> {
    if repo.is_some_and(|repo| repo.ssh.is_some()) {
        crate::remote::RepoPath::from_local(&dest)?;
        return Ok(dest);
    }
    let normalized = if is_bound {
        dest
    } else {
        dest.parent()
            .and_then(|parent| parent.canonicalize().ok())
            .zip(dest.file_name())
            .map_or(dest.clone(), |(parent, name)| parent.join(name))
    };
    if let Some(repo) = repo {
        Ok(normalized
            .strip_prefix(&repo.root)
            .map_err(|_| anyhow::anyhow!(t!("common.path_outside_repo")))?
            .to_owned())
    } else {
        Ok(normalized)
    }
}

/// Modal body for saving an untitled draft inside an SSH repository with remote path completion.
struct RemoteSaveAsDialog {
    workspace: WeakEntity<Workspace>,
    source: PathBuf,
    close_after: bool,
    root: PathBuf,
    remote_root: String,
    session: Option<SshSession>,
    input: Entity<InputState>,
    completion: PathCompletion,
    suppress_next_completion_refresh: bool,
    ignore_next_confirm: bool,
    _events: Subscription,
}

impl RemoteSaveAsDialog {
    #[allow(clippy::too_many_arguments)]
    fn new(
        workspace: WeakEntity<Workspace>,
        source: PathBuf,
        close_after: bool,
        root: PathBuf,
        remote_root: String,
        session: Option<SshSession>,
        suggested: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(suggested));
        let events = cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            InputEvent::Change => {
                this.ignore_next_confirm = false;
                if std::mem::take(&mut this.suppress_next_completion_refresh) {
                    return;
                }
                if this.input.read(cx).value().trim().is_empty() {
                    this.completion.clear();
                    cx.notify();
                } else {
                    this.refresh_completions(window, cx);
                }
            }
            InputEvent::Blur => {
                this.completion.clear();
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.handle_enter(window, cx),
            _ => {}
        });
        Self {
            workspace,
            source,
            close_after,
            root,
            remote_root,
            session,
            input,
            completion: PathCompletion::new(),
            suppress_next_completion_refresh: false,
            ignore_next_confirm: false,
            _events: events,
        }
    }

    fn refresh_completions(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(session) = self
            .session
            .clone()
            .filter(|session| session.failure().is_none())
        else {
            self.completion.clear();
            cx.notify();
            return;
        };
        if !self.input.focus_handle(cx).is_focused(window) {
            self.completion.clear();
            cx.notify();
            return;
        }
        let query = self.input.read(cx).value().to_string();
        let base = self.remote_root.clone();
        self.completion.refresh(
            query,
            PathCompletionSource::Remote {
                session,
                base: Some(base),
            },
            |this, window, cx| this.input.focus_handle(cx).is_focused(window),
            |this| &mut this.completion,
            window,
            cx,
        );
    }

    fn format_completion(&self, entry: &Path, cx: &App) -> String {
        let current = self.input.read(cx).value();
        PathCompletion::format_completion(
            current.as_ref(),
            entry,
            true,
            PathCompletionMode::RelativeToBase,
            self.session.as_ref().and_then(SshSession::home),
            Some(Path::new(&self.remote_root)),
        )
    }

    fn accept_completion(&mut self, entry: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.input.read(cx).value().to_string();
        let completed = self.format_completion(entry, cx);
        let changed = completed != current;
        if changed {
            self.suppress_next_completion_refresh = true;
        }
        self.input.update(cx, |input, cx| {
            if changed {
                input.edit_ranges(&[(0..current.len(), completed)], window, cx);
            }
            input.focus(window, cx);
        });
        self.completion.clear();
        cx.notify();
    }

    fn handle_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.suppress_bubbled_confirm(window, cx);
        if self.completion.is_open()
            && let Some(entry) = self.completion.selected_entry()
        {
            let entry_path = entry.path.clone();
            let formatted = self.format_completion(&entry_path, cx);
            if formatted != self.input.read(cx).value().trim() {
                self.accept_completion(&entry_path, window, cx);
                return;
            }
        }
        if self.submit(window, cx) {
            window.close_dialog(cx);
        }
    }

    fn suppress_bubbled_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // InputState propagates Enter so Dialog can bind Enter->Confirm; suppress the follow-up Confirm.
        self.ignore_next_confirm = true;
        let weak = cx.weak_entity();
        window.on_next_frame(move |_, cx| {
            let _ = weak.update(cx, |this, _| {
                this.ignore_next_confirm = false;
            });
        });
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let dest = PathBuf::from(self.input.read(cx).value().as_ref());
        let source = self.source.clone();
        let close_after = self.close_after;
        self.workspace
            .update(cx, |this, cx| {
                if let Err(error) = crate::remote::RepoPath::from_local(&dest) {
                    this.show_error(error, window, cx);
                    return false;
                }
                this.saving.remove(&source);
                this.save_untitled(source, dest, close_after, window, cx);
                true
            })
            .unwrap_or(true)
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.completion.is_open() {
            self.completion.clear();
            cx.notify();
            return false;
        }
        let source = self.source.clone();
        let close_after = self.close_after;
        let _ = self.workspace.update(cx, |this, cx| {
            this.saving.remove(&source);
            if close_after {
                this.cancel_tab_close(window, cx);
            }
            cx.notify();
        });
        true
    }
}

impl Render for RemoteSaveAsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = Palette::for_mode(cx.theme().mode);
        let has_completions = self.completion.is_open();
        let priority = window.anchored_popup_priority(&self.input.read(cx).focus_handle(cx), cx);
        let select = cx.weak_entity();
        let dismiss = cx.weak_entity();

        v_flex()
            .id("remote-save-as-dialog")
            .gap_2()
            .on_action(cx.listener(|this, _: &Confirm, _, cx| {
                if std::mem::take(&mut this.ignore_next_confirm) {
                    return;
                }
                cx.propagate();
            }))
            .child(div().child(paths::display(&self.root)))
            .child(
                v_flex()
                    .id("remote-save-path-field")
                    .relative()
                    .when(has_completions, |field| {
                        field.key_context("SuggestionPopup")
                    })
                    .on_action(cx.listener(|this, _: &CompleteSuggestion, window, cx| {
                        if let Some(entry) = this.completion.selected_entry() {
                            let path = entry.path.clone();
                            this.accept_completion(&path, window, cx);
                        } else if !this.completion.is_open() {
                            cx.propagate();
                        }
                    }))
                    .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        let key = event.keystroke.key.as_str();
                        if !matches!(key, "up" | "down") {
                            return;
                        }
                        let next = key == "down";
                        if this.completion.move_selection(next) {
                            cx.stop_propagation();
                            cx.notify();
                        } else if next && this.session.is_some() {
                            this.refresh_completions(window, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .child(Input::new(&self.input))
                    .when(has_completions, |field| {
                        field.child(self.completion.render_dropdown(
                            "remote-save-path-completions",
                            "remote-save-path-options",
                            "remote-save-path-option",
                            Some("remote-save-path-option"),
                            t!("repository.path_suggestions").into(),
                            priority,
                            colors,
                            &self.input,
                            move |path, window, cx| {
                                _ = select.update(cx, |this, cx| {
                                    this.accept_completion(&path, window, cx);
                                });
                            },
                            move |_, cx| {
                                _ = dismiss.update(cx, |this, cx| {
                                    this.completion.clear();
                                    cx.notify();
                                });
                            },
                            cx,
                        ))
                    }),
            )
    }
}

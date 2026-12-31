use super::*;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum SaveMode {
    Manual,
    AutoDelay,
    AutoFocus,
}

impl Workspace {
    const AUTO_SAVE_DELAY: std::time::Duration = std::time::Duration::from_millis(1000);
    const FORMAT_ON_SAVE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1500);

    pub(super) fn save(&mut self, _: &SaveFile, window: &mut Window, cx: &mut Context<Self>) {
        if self.repository_ui.picker_open
            || self.repository_ui.opening.is_some()
            || self.tab_bar.confirming_close
        {
            return;
        }
        if self.view == WorkspaceView::Git {
            let path = self
                .git
                .as_ref()
                .and_then(|panel| panel.read(cx).editing_path(window, cx));
            if let Some(path) = path {
                self.start_save(path, false, window, cx);
            }
            return;
        }
        if self.view == WorkspaceView::Editor
            && self.active_file_information().is_none()
            && let Some(path) = self.tabs.active().map(Path::to_owned)
        {
            self.keep_tab(&path, cx);
            if untitled::is_untitled(&path) {
                self.save_new_file(path, false, window, cx);
            } else {
                self.start_save(path, false, window, cx);
            }
        }
    }

    pub(super) fn save_as(&mut self, _: &SaveFileAs, window: &mut Window, cx: &mut Context<Self>) {
        if self.repository_ui.picker_open
            || self.repository_ui.opening.is_some()
            || self.tab_bar.confirming_close
            || self.view != WorkspaceView::Editor
            || self.active_file_information().is_some()
        {
            return;
        }
        if let Some(path) = self.tabs.active().map(Path::to_owned)
            && self.files.contains_key(&path)
        {
            self.keep_tab(&path, cx);
            self.start_save_as(path, false, window, cx);
        }
    }

    pub(super) fn start_save_as(
        &mut self,
        source_path: PathBuf,
        close_after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tree_busy
            || self.saving.contains(&source_path)
            || self.git_edit.contains(&source_path)
        {
            return;
        }
        if !self.files.contains_key(&source_path) {
            return;
        }
        if untitled::is_untitled(&source_path) {
            self.prompt_untitled_destination(source_path, close_after, window, cx);
            return;
        }
        let (directory, suggested) = if source_path.is_absolute() {
            let dir = source_path
                .parent()
                .map(Path::to_path_buf)
                .or_else(dirs::home_dir)
                .unwrap_or_else(|| PathBuf::from("."));
            (dir, file_name(&source_path).to_owned())
        } else if let Some(repo) = &self.repository {
            let full = repo.root.join(&source_path);
            let dir = full
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| repo.root.clone());
            (dir, file_name(&source_path).to_owned())
        } else {
            return;
        };

        let prompt = cx.prompt_for_new_path(&directory, Some(&suggested));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(dest))) = prompt.await else {
                _ = this.update_in(cx, |this, window, cx| {
                    if close_after && this.tab_bar.confirming_close {
                        this.cancel_tab_close(window, cx);
                    }
                });
                return;
            };
            _ = this.update_in(cx, |this, window, cx| {
                this.finish_save_as(source_path, dest, close_after, window, cx);
            });
        })
        .detach();
    }

    pub(super) fn finish_save_as(
        &mut self,
        source_path: PathBuf,
        dest: PathBuf,
        close_after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.files.get(&source_path) else {
            return;
        };
        let encoded = file
            .document
            .encode_editor_buffer(&file.committed, &file.committed_invalid_utf8);
        let write_dest = dest.clone();
        let write_task = cx.background_spawn(async move {
            if let Some(parent) = write_dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&write_dest, encoded)?;
            Ok::<PathBuf, anyhow::Error>(
                crate::repository::canonical_local_file(&write_dest).unwrap_or(write_dest),
            )
        });

        self.saving.insert(source_path.clone());
        cx.spawn_in(window, async move |this, cx| {
            let result = write_task.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.saving.remove(&source_path);
                let saved_path = match result {
                    Ok(path) => path,
                    Err(error) => {
                        toast::file_failure(
                            this,
                            toast::FileOperation::Save,
                            &dest,
                            error,
                            window,
                            cx,
                        );
                        if close_after && this.tab_bar.confirming_close {
                            this.cancel_tab_close(window, cx);
                        }
                        return;
                    }
                };

                if this.standalone_state.standalone {
                    let _ = this.store.record_standalone_opened(&saved_path);
                }

                if !close_after {
                    if this.standalone_state.standalone {
                        this.open_files_in_standalone(vec![saved_path], None, None, window, cx);
                    } else if cx.has_global::<app_coordinator::AppCoordinator>() {
                        let handle = window.window_handle();
                        cx.defer(move |cx| {
                            let _ = app_coordinator::AppCoordinator::open_local_files(
                                vec![saved_path],
                                Some(handle),
                                false,
                                None,
                                None,
                                false,
                                cx,
                            );
                        });
                    } else {
                        this.open_chosen_local_file(saved_path, window, cx);
                    }
                } else {
                    let previous = this.tabs.active().map(Path::to_path_buf);
                    this.remove_tab(&source_path, window, cx);
                    if this.tab_bar.confirming_close {
                        this.drain_close_queue(previous.as_deref(), window, cx);
                    }
                }
                app_menu::sync_app_menus(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn auto_detected_language_id(&self, path: &Path, source: &Rope) -> String {
        self.detect_language(path, source).id
    }

    pub(super) fn auto_detected_language_display(
        &self,
        path: &Path,
        source: &Rope,
    ) -> SharedString {
        self.detect_language(path, source).display
    }

    pub(super) fn file_language_id<'a>(&self, file: &'a OpenFile) -> &'a str {
        file.language_override
            .as_deref()
            .unwrap_or(file.detected_language.as_ref())
    }

    pub(super) fn effective_language_display(&self, file: &OpenFile) -> SharedString {
        let path = &file.path;
        let resources = self.source_resources(self.effective_detection_path(path).unwrap_or(path));
        if let Some(override_id) = &file.language_override {
            return resources.display_name_for_id(override_id);
        }
        resources.display_name_for_id(&file.detected_language)
    }

    pub(super) fn is_effective_markdown(&self, path: &Path) -> bool {
        if let Some(override_id) = self
            .files
            .get(path)
            .and_then(|file| file.language_override.as_deref())
        {
            return override_id == "markdown";
        }
        self.effective_detection_path(path)
            .is_some_and(docs::is_markdown)
    }

    pub(super) fn preview_kind_for(&self, path: &Path) -> Option<editor_preview::PreviewKind> {
        if let Some(override_id) = self
            .files
            .get(path)
            .and_then(|file| file.language_override.as_deref())
        {
            return match override_id {
                "markdown" => Some(editor_preview::PreviewKind::Markdown),
                "svg" => Some(editor_preview::PreviewKind::Svg),
                _ => None,
            };
        }
        self.effective_detection_path(path)
            .and_then(editor_preview::PreviewKind::for_path)
    }

    pub(super) fn set_file_language(
        &mut self,
        path: &Path,
        language_override: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.files.get(path) else {
            return;
        };
        let language_changed = file.language_override != language_override;
        let detected = language_override
            .is_none()
            .then(|| self.detect_language(path, file.editor.read(cx).text()));
        let target_id = match &language_override {
            Some(id) => id.clone(),
            None => detected.as_ref().unwrap().id.clone(),
        };
        let editor_language = match &language_override {
            Some(id) => id.clone(),
            None => detected.as_ref().unwrap().editor_language.clone(),
        };
        let eff = self.effective_detection_path(path).unwrap_or(path);
        let resources = self.source_resources(eff);
        resources.configure_editor_for_id(&target_id, cx);
        let syntax = if language_override.is_some() {
            Some(resources.syntax_for_language(&target_id))
        } else {
            let detected = detected.as_ref().unwrap();
            (detected.syntax.as_ref() != detected.editor_language.as_str())
                .then(|| detected.syntax.clone())
        };
        let is_md = language_override.as_deref().map_or_else(
            || {
                target_id == "markdown"
                    || self
                        .effective_detection_path(path)
                        .is_some_and(docs::is_markdown)
            },
            |id| id == "markdown",
        );
        let editor = file.editor.clone();
        let detected_for_auto = language_override
            .is_none()
            .then(|| SharedString::from(target_id));
        editor.update(cx, |editor, cx| {
            if is_md {
                if let Some(handler) = markdown_editing::newline_edit_handler() {
                    editor.set_newline_edit_handler(handler);
                }
            } else {
                editor.set_newline_edit_handler(|_, _| None);
            }
            editor.set_highlighter_factory(source_highlighter_factory(syntax), cx);
            editor.set_highlighter(editor_language, cx);
            editor.apply_highlighter_fold_candidates(Vec::new(), cx);
            editor.prepare_language(window, cx);
        });
        if let Some(file) = self.files.get_mut(path) {
            file.language_override = language_override;
            if let Some(detected) = detected_for_auto {
                file.detected_language = detected;
            }
            file._shebang_lsp_task = Task::ready(());
        }
        if language_changed {
            self.resolve_file_language_service(path, cx);
        }
        self.recompute_file_indentation_and_wrap(path, window, cx);
        self.refresh_active_editor_preview(window, cx);
        cx.notify();
    }

    pub(super) fn refresh_auto_language(
        &mut self,
        path: &Path,
        debounce_lsp: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.files.get(path) else {
            return;
        };
        if file.large_file || file.language_override.is_some() {
            return;
        }
        let detected = self.detect_language(path, &file.committed);
        if detected.id == file.detected_language.as_ref() {
            return;
        }
        let eff = self.effective_detection_path(path).unwrap_or(path);
        let resources = self.source_resources(eff);
        resources.configure_editor_for_id(&detected.id, cx);
        let syntax = (detected.syntax.as_ref() != detected.editor_language.as_str())
            .then(|| detected.syntax.clone());
        let is_md = detected.id == "markdown"
            || self
                .effective_detection_path(path)
                .is_some_and(docs::is_markdown);
        let editor = file.editor.clone();
        let next_id_shared: SharedString = detected.id.into();
        let editor_language: SharedString = detected.editor_language.into();
        if let Some(file) = self.files.get_mut(path) {
            file.detected_language = next_id_shared;
        }
        editor.update(cx, |editor, cx| {
            if is_md {
                if let Some(handler) = markdown_editing::newline_edit_handler() {
                    editor.set_newline_edit_handler(handler);
                }
            } else {
                editor.set_newline_edit_handler(|_, _| None);
            }
            editor.set_highlighter_factory(source_highlighter_factory(syntax), cx);
            editor.set_highlighter(editor_language, cx);
            editor.apply_highlighter_fold_candidates(Vec::new(), cx);
            editor.prepare_language(window, cx);
        });
        self.recompute_file_indentation_and_wrap(path, window, cx);
        self.refresh_active_editor_preview(window, cx);
        if !untitled::is_untitled(path) {
            if debounce_lsp {
                let target = path.to_owned();
                let task = cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(300))
                        .await;
                    _ = this.update(cx, |this, cx| {
                        this.resolve_file_language_service(&target, cx);
                    });
                });
                if let Some(file) = self.files.get_mut(path) {
                    file._shebang_lsp_task = task;
                }
            } else {
                if let Some(file) = self.files.get_mut(path) {
                    file._shebang_lsp_task = Task::ready(());
                }
                self.resolve_file_language_service(path, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn display_file_name(&self, path: &Path) -> String {
        if let Some(destination) = self.standalone_state.untitled_destinations.get(path) {
            return file_name(destination).to_owned();
        }
        if let Some(title) = self.standalone_state.untitled_titles.get(path) {
            return title.clone();
        }
        if untitled::is_untitled(path) {
            return untitled::title(path, &self.standalone_state.untitled_titles)
                .map(str::to_owned)
                .unwrap_or_else(|| "Untitled".to_owned());
        }
        file_name(path).to_owned()
    }

    pub(super) fn display_file_path(&self, path: &Path) -> String {
        if let Some(destination) = self.standalone_state.untitled_destinations.get(path) {
            paths::display(destination)
        } else if untitled::is_untitled(path) {
            self.display_file_name(path)
        } else {
            paths::display(path)
        }
    }

    pub(super) fn tab_labels(&self) -> Vec<String> {
        let paths = self.tabs.paths();
        if self.standalone_state.untitled_titles.is_empty()
            && self.standalone_state.untitled_destinations.is_empty()
        {
            return crate::tabs::labels(paths);
        }
        let real: Vec<PathBuf> = paths
            .iter()
            .filter(|path| !untitled::is_untitled(path))
            .cloned()
            .collect();
        let real_labels = crate::tabs::labels(&real);
        let mut real_iter = real_labels.into_iter();
        paths
            .iter()
            .map(|path| {
                if untitled::is_untitled(path) {
                    self.display_file_name(path)
                } else {
                    real_iter
                        .next()
                        .unwrap_or_else(|| self.display_file_name(path))
                }
            })
            .collect()
    }

    pub(super) fn open_location_in_current_repository(
        &mut self,
        file: Option<PathBuf>,
        directory: Option<PathBuf>,
        view: Option<WorkspaceView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.repository_ui.menu_open = false;
        self.repository_ui.picker_open = false;
        let Some(file) = file else {
            if let Some(directory) = directory {
                let target_view = view.unwrap_or(WorkspaceView::Editor);
                self.switch_view(target_view, window, cx);
                if target_view != WorkspaceView::Git {
                    self.reveal_in_file_tree(directory, true, true, true, window, cx);
                }
                return;
            }
            if let Some(view) = view {
                self.switch_view(view, window, cx);
            }
            return;
        };
        let target_view = view.unwrap_or_else(|| {
            if docs::is_markdown(&file) {
                WorkspaceView::Docs
            } else {
                WorkspaceView::Editor
            }
        });
        if target_view == WorkspaceView::Docs && docs::is_markdown(&file) {
            self.open_markdown_in_docs(file, window, cx);
        } else {
            self.switch_view(WorkspaceView::Editor, window, cx);
            if self.tabs.index(&file).is_some() {
                self.activate_tab(&file, window, cx);
            } else {
                self.open_file(file, false, window, cx);
            }
        }
    }

    pub(super) fn cycle_theme_action(
        &mut self,
        _: &CycleTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cycle_theme_step(window, cx);
    }

    pub(super) fn open_containing_repository(
        &mut self,
        _: &OpenContainingRepository,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self
            .standalone_state
            .standalone
            .then(|| self.standalone_active_path())
            .flatten()
            .filter(|path| !untitled::is_untitled(path) && path.is_absolute())
            .map(Path::to_path_buf)
        else {
            return;
        };
        let ws = cx.weak_entity();
        let handle = window.window_handle();
        cx.defer(move |cx| {
            if let Err(error) =
                app_coordinator::AppCoordinator::open_containing_repository(path, cx)
            {
                _ = handle.update(cx, |_, window, cx| {
                    _ = ws.update(cx, |this, cx| this.show_error(error, window, cx));
                });
            }
        });
    }

    pub(super) fn start_save(
        &mut self,
        path: PathBuf,
        close: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_buffer_with_mode(path, close, None, SaveMode::Manual, window, cx);
    }

    pub(super) fn can_auto_save_file(&self, path: &Path, cx: &App) -> bool {
        let Some(file) = self.files.get(path) else {
            return false;
        };
        !untitled::is_untitled(path)
            && !file.large_file
            && !file.missing
            && !file.document.conflict
            && file.document.disk_issue.is_none()
            && !file.conflict.active
            && !self.file_editor_locked(file)
            && !self.tree_busy
            && !self.saving.contains(path)
            && !self.formatting_for_save.contains(path)
            && !self.git_edit.contains(path)
            && file.has_unsaved_changes()
            && !file.editor.read(cx).is_composing()
    }

    pub(super) fn schedule_auto_save_delay(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.config.current().editor.auto_save != crate::config::AutoSave::AfterDelay {
            return;
        }
        let Some(revision) = self.files.get(&path).map(|file| file.revision) else {
            return;
        };
        let target_path = path.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Self::AUTO_SAVE_DELAY).await;
            _ = this.update_in(cx, |workspace, window, cx| {
                if workspace.config.current().editor.auto_save
                    != crate::config::AutoSave::AfterDelay
                {
                    return;
                }
                if workspace
                    .files
                    .get(&target_path)
                    .is_some_and(|file| file.revision == revision)
                    && workspace.can_auto_save_file(&target_path, cx)
                {
                    workspace.save_buffer_with_mode(
                        target_path,
                        false,
                        None,
                        SaveMode::AutoDelay,
                        window,
                        cx,
                    );
                }
            });
        });
        if let Some(file) = self.files.get_mut(&path) {
            file.auto_save_task = task;
        }
    }

    pub(super) fn auto_save_on_focus_change(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.config.current().editor.auto_save != crate::config::AutoSave::OnFocusChange {
            return;
        }
        for path in paths {
            if self.can_auto_save_file(&path, cx) {
                self.save_buffer_with_mode(path, false, None, SaveMode::AutoFocus, window, cx);
            }
        }
    }

    pub(super) fn save_buffer_with_mode(
        &mut self,
        path: PathBuf,
        close: bool,
        overwrite: Option<[u8; 32]>,
        mode: SaveMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tree_busy
            || self.saving.contains(&path)
            || self.formatting_for_save.contains(&path)
            || self.git_edit.contains(&path)
        {
            return;
        }
        let should_format = self.config.current().editor.format_on_save
            && mode != SaveMode::AutoDelay
            && overwrite.is_none();
        if should_format
            && let Some(file) = self.files.get(&path)
            && self.can_format_file(file, cx)
            && !file.large_file
            && !file.missing
            && file.document.disk_issue.is_none()
            && let Some(server) = &file.language_server
        {
            let editor = file.editor.clone();
            let editor_id = editor.entity_id();
            let revision = editor.read(cx).document_revision();
            let text = editor.read(cx).text().clone();
            let tab = editor.read(cx).tab_settings();
            let format_task = server.document.format_document(
                text,
                lsp_types::FormattingOptions {
                    tab_size: tab.tab_size as u32,
                    insert_spaces: !tab.hard_tabs,
                    ..Default::default()
                },
            );
            let timeout = cx.background_executor().timer(Self::FORMAT_ON_SAVE_TIMEOUT);
            self.formatting_for_save.insert(path.clone());
            cx.spawn_in(window, async move |this, cx| {
                let mut format_fut = std::pin::pin!(format_task);
                let mut timeout_fut = std::pin::pin!(timeout);
                let outcome = std::future::poll_fn(|poll_cx| {
                    if let std::task::Poll::Ready(result) = format_fut.as_mut().poll(poll_cx) {
                        return std::task::Poll::Ready(Some(result));
                    }
                    if timeout_fut.as_mut().poll(poll_cx).is_ready() {
                        return std::task::Poll::Ready(None);
                    }
                    std::task::Poll::Pending
                })
                .await;
                _ = this.update_in(cx, |workspace, window, cx| {
                    workspace.formatting_for_save.remove(&path);
                    if let Some(Ok(Some(edits))) = outcome
                        && !edits.is_empty()
                        && let Some(file) = workspace.files.get(&path)
                        && file.editor.entity_id() == editor_id
                        && file.editor.read(cx).document_revision() == revision
                        && !file.document.conflict
                        && !file.editor.read(cx).is_composing()
                    {
                        editor.update(cx, |editor, cx| {
                            super::language_actions::apply_language_text_edits(
                                editor, &edits, None, window, cx,
                            );
                        });
                        workspace.flush_file_diagnostics(&path, cx);
                    }
                    if workspace
                        .files
                        .get(&path)
                        .is_some_and(|file| file.editor.entity_id() == editor_id)
                    {
                        workspace.save_buffer(path, close, overwrite, window, cx);
                    }
                });
            })
            .detach();
            return;
        }
        self.save_buffer(path, close, overwrite, window, cx);
    }

    pub(super) fn save_buffer(
        &mut self,
        path: PathBuf,
        close: bool,
        overwrite: Option<[u8; 32]>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tree_busy
            || self.saving.contains(&path)
            || self.formatting_for_save.contains(&path)
            || self.git_edit.contains(&path)
        {
            return;
        }
        if let Some(file) = self.files.get_mut(&path) {
            file.auto_save_task = Task::ready(());
        }
        if let Some(issue) = self
            .files
            .get(&path)
            .and_then(|file| file.document.disk_issue)
        {
            toast::info(window, cx, file_details::reason(issue));
            return;
        }
        if self
            .files
            .get(&path)
            .is_some_and(|file| !file.missing && file.document.conflict && overwrite.is_none())
        {
            self.prompt_conflict(path, window, cx);
            return;
        }
        let repo = self.repository.clone();
        if repo.is_none() && !self.standalone_state.standalone {
            return;
        }
        let origin = repo.clone();
        let editor_id = self.files.get(&path).map(|file| file.editor.entity_id());
        let close_from_dialog = close && self.tab_bar.confirming_close;
        // Save the committed text independently of draft and undo-history persistence.
        let buffer = self.files.get(&path).map(|file| {
            (
                file.document.clone(),
                file.committed.clone(),
                file.committed_invalid_utf8.clone(),
                if file.large_file {
                    file.is_dirty()
                } else {
                    file.has_unsaved_changes()
                },
                file.missing,
            )
        });
        let store = self.store.clone();
        let target = path.clone();
        let open_paths = self.tabs.paths().iter().cloned().collect::<HashSet<_>>();
        enum SaveOutcome {
            Renamed(PathBuf),
            Finished {
                document: Document,
                text: Rope,
                invalid_utf8: Arc<Vec<InvalidUtf8>>,
                revision: Option<u64>,
                wrote: bool,
                recreate: bool,
                result: Result<()>,
                external: Option<Document>,
            },
        }
        let revision = self.files.get(&path).map(|file| file.revision);
        let task = cx.background_spawn(async move {
            let (mut document, text, invalid_utf8, dirty, missing) = match buffer {
                Some(buffer) => buffer,
                None => {
                    let repo = repo
                        .as_ref()
                        .ok_or_else(|| anyhow::anyhow!("Missing editor buffer"))?;
                    let mut document = Document::open(repo, &target, &store)?;
                    let dirty = !document.large_file && document.text != document.saved_text;
                    let missing = document.missing;
                    let text = document.into_rope();
                    (document, text, Arc::default(), dirty, missing)
                }
            };
            let read_disk = || Document::read_for_editor_sync(repo.as_deref(), &target);
            let renamed_sibling = || {
                document
                    .renamed_sibling(repo.as_deref(), &target)
                    .filter(|to| !open_paths.contains(to))
            };
            let inspected = (missing || editor_id.is_some() && (overwrite.is_some() || !dirty))
                .then(read_disk)
                .transpose()?;
            let mut wrote = dirty || missing || overwrite.is_some();
            let mut recreate = matches!(inspected, Some(None));
            let mut result = if recreate {
                if let Some(to) = renamed_sibling() {
                    return Ok(SaveOutcome::Renamed(to));
                }
                wrote = true;
                document.recreate_rope_target(repo.as_deref(), &target, &text, &invalid_utf8)
            } else if let Some(Some(mut disk)) = inspected
                && (overwrite.is_some()
                    || missing
                    || disk.mixed_newlines && disk.matches_editor_buffer(&text, &invalid_utf8))
            {
                if disk.draft_baseline() == overwrite.unwrap_or_else(|| document.draft_baseline())
                    || (overwrite.is_none() && disk.matches_editor_buffer(&text, &invalid_utf8))
                {
                    if overwrite.is_some() {
                        disk.retain_buffer_line_ending(&document);
                    }
                    wrote = true;
                    let result =
                        disk.save_rope_target(repo.as_deref(), &target, &text, &invalid_utf8);
                    if result.is_ok() {
                        document = disk;
                    } else if disk.conflict {
                        document.conflict = true;
                    }
                    result
                } else {
                    document.conflict = true;
                    Err(anyhow::anyhow!(t!("storage.changed_on_disk")))
                }
            } else if dirty {
                document.save_rope_target(repo.as_deref(), &target, &text, &invalid_utf8)
            } else {
                Ok(())
            };
            // The watcher can report the deletion after the save command.
            let external = if result.is_err() && editor_id.is_some() {
                match read_disk() {
                    Ok(None) if !recreate => {
                        if let Some(to) = document
                            .renamed_sibling(repo.as_deref(), &target)
                            .filter(|to| !open_paths.contains(to))
                        {
                            return Ok(SaveOutcome::Renamed(to));
                        }
                        recreate = true;
                        result = document.recreate_rope_target(
                            repo.as_deref(),
                            &target,
                            &text,
                            &invalid_utf8,
                        );
                        wrote = true;
                        if result.is_err() && document.conflict {
                            read_disk().ok().flatten()
                        } else {
                            None
                        }
                    }
                    Ok(disk) if document.conflict => disk,
                    _ => None,
                }
            } else {
                None
            };
            Ok::<_, anyhow::Error>(SaveOutcome::Finished {
                document,
                text,
                invalid_utf8,
                revision,
                wrote,
                recreate,
                result,
                external,
            })
        });
        self.saving.insert(path.clone());
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            _ = this.update_in(cx, move |this, window, cx| {
                this.saving.remove(&path);
                match editor_id {
                    Some(id)
                        if this
                            .files
                            .get(&path)
                            .is_none_or(|file| file.editor.entity_id() != id) =>
                    {
                        return;
                    }
                    None if this
                        .repository
                        .as_ref()
                        .zip(origin.as_ref())
                        .is_none_or(|(current, origin)| !Arc::ptr_eq(current, origin)) =>
                    {
                        return;
                    }
                    _ => {}
                }
                if let Ok(SaveOutcome::Renamed(to)) = result {
                    if this.tabs.index(&to).is_some() || this.files.contains_key(&to) {
                        this.show_error(
                            anyhow::anyhow!(t!("workspace.tree_destination_exists")),
                            window,
                            cx,
                        );
                    } else {
                        let affected = this.files_for_external_rename(&path);
                        this.relocate_tree_path(&path, &to, affected, window, cx);
                        if !to.is_absolute()
                            && let Some(parent) = to.parent()
                        {
                            this.refresh_tree_paths([parent.to_owned()], window, cx);
                        }
                        this.save_buffer(to, close, overwrite, window, cx);
                    }
                    cx.notify();
                    return;
                }
                // The write itself detects a file that changed on disk, so the
                // conflict can surface on the very first save. It then belongs
                // to the prompt, not to an error toast next to a dialog.
                let mut conflicted = false;
                let result = result.and_then(|outcome| {
                    let SaveOutcome::Finished {
                        document,
                        text,
                        invalid_utf8,
                        revision,
                        wrote,
                        recreate,
                        result,
                        external,
                    } = outcome
                    else {
                        unreachable!("Rename outcome is handled before updating the save result")
                    };
                    let repo = this.repository.as_ref();
                    if let Some(file) = this.files.get_mut(&path) {
                        file.document = document;
                        conflicted = file.document.conflict
                            && (external.is_some() || !file.missing && !recreate);
                        if result.is_ok() || external.is_some() {
                            file.missing = false;
                        } else if recreate && !file.missing {
                            file.missing = true;
                            file.pending_draft = true;
                            file.revision += 1;
                        }
                        file.external = external.map(|mut disk| {
                            let ext = if disk.large_file {
                                Rope::new()
                            } else {
                                disk.into_rope()
                            };
                            (disk.draft_baseline(), ext, disk.saved_invalid_utf8)
                        });
                        if let Err(error) = result {
                            if !path.is_absolute()
                                && repo.is_some_and(|repo| repo.ssh.is_some())
                                && !file.document.conflict
                            {
                                file.unconfirmed_save = Some((text, invalid_utf8));
                            }
                            return Err(error);
                        }
                        file.unconfirmed_save = None;
                        if file.large_file {
                            file.saved = Rope::new();
                            file.saved_revision = revision.unwrap_or(file.revision);
                            file.dirty = file.revision != file.saved_revision;
                            file.pending_draft = false;
                        } else {
                            file.saved = text.clone();
                            file.dirty = file.has_unsaved_changes();
                            if wrote {
                                file.pending_draft = true;
                                file.revision += 1;
                            }
                        }
                        if let Some(server) = &file.language_server {
                            server.document.saved(text);
                            language_service::DiagnosticSettler::flush(
                                &file.diagnostic_settler,
                                &file.editor,
                                cx,
                            );
                        }
                    } else {
                        result?;
                        if let Some(repo) = repo
                            && let Err(error) = this.store.discard_draft(repo, &path)
                        {
                            this.show_error(error, window, cx);
                        }
                    }
                    Ok((wrote, recreate))
                });
                this.queue_drafts(window, cx);
                if conflicted {
                    if this.tabs.active() == Some(&path) {
                        this.lsp.language_format = Task::ready(());
                    }
                    if close_from_dialog && this.tab_bar.confirming_close {
                        // The close was already being confirmed. A conflict is a
                        // new decision, so drop the pending close rather than
                        // stacking a second dialog on top of it.
                        this.cancel_tab_close(window, cx);
                        window.close_dialog(cx);
                    }
                    this.prompt_conflict(path, window, cx);
                } else {
                    match result {
                        Ok((wrote, recreate)) => {
                            if recreate
                                && this.standalone_state.standalone
                                && this.tabs.index(&path).is_some()
                            {
                                this.sync_standalone_watcher(window, cx);
                            }
                            if wrote && !path.is_absolute() {
                                if docs::is_markdown(&path) {
                                    if let Some(file) = this.files.get(&path) {
                                        let title = markdown_titles::extract_rope_markdown_title(
                                            &file.saved,
                                        );
                                        this.markdown_titles.set_known(path.clone(), title);
                                    } else {
                                        this.markdown_titles
                                            .invalidate(|candidate| candidate == path.as_path());
                                    }
                                    this.invalidate_locator_titles(|candidate| {
                                        candidate == path.as_path()
                                    });
                                }
                                this.refresh_git_after_save(&path, window, cx);
                            }
                            if this.session.document.as_ref() == Some(&path) {
                                this.refresh_selected_document(window, cx);
                            }
                            if close && !this.tab_is_dirty(&path) {
                                if close_from_dialog {
                                    if this.tab_bar.confirming_close {
                                        this.finish_tab_close(&path, window, cx);
                                    }
                                } else {
                                    this.close_tabs(vec![path], window, cx);
                                }
                            }
                        }
                        Err(error) => toast::file_failure(
                            this,
                            toast::FileOperation::Save,
                            &path,
                            error,
                            window,
                            cx,
                        ),
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Ask what to do with a draft that can no longer be saved over the file.
    ///
    /// The conflict is a state, not an event: the tab badge marks it, and this
    /// prompt is the only message it gets. Saving therefore never answers with
    /// an error toast next to a dialog, and the first save already asks, even
    /// when the write itself is what discovered the change on disk.
    pub(super) fn prompt_conflict(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = cx.weak_entity();
        let file = self.files.get(&path);
        let overwrite = file.filter(|file| !file.missing).and_then(|file| {
            file.external
                .as_ref()
                .map(|(digest, _, _)| *digest)
                .or_else(|| {
                    (file.document.edit_baseline() != file.document.draft_baseline())
                        .then(|| file.document.draft_baseline())
                })
        });
        window.open_dialog(cx, move |dialog, _, _| {
            let reload = workspace.clone();
            let reload_path = path.clone();
            let save = workspace.clone();
            let save_path = path.clone();
            dialog
                .centered()
                .width(px(480.))
                .close_button(false)
                .title(t!("workspace.conflict_title"))
                .on_ok(|_, _, _| true)
                .child(div().child(paths::display(&path)))
                .child(div().text_sm().child(t!("workspace.draft_conflict")))
                .footer(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            dialog_action_button(
                                action_button("keep-draft")
                                    .primary()
                                    .label(t!("workspace.keep_draft")),
                                false,
                                |window, cx| window.close_dialog(cx),
                            )
                            .initial_focus(true),
                        )
                        .child(dialog_action_button(
                            action_button("reload-from-disk")
                                .secondary()
                                .label(t!("workspace.reload_from_disk")),
                            false,
                            move |window, cx| {
                                _ = reload.update(cx, |this, cx| {
                                    this.reload_from_disk(&reload_path, window, cx)
                                });
                                window.close_dialog(cx);
                            },
                        ))
                        .when_some(overwrite, |footer, expected| {
                            footer.child(
                                dialog_action_button(
                                    action_button("overwrite-disk")
                                        .secondary()
                                        .label(t!("workspace.overwrite_disk")),
                                    false,
                                    move |window, cx| {
                                        window.close_dialog(cx);
                                        _ = save.update(cx, |this, cx| {
                                            this.save_buffer(
                                                save_path.clone(),
                                                false,
                                                Some(expected),
                                                window,
                                                cx,
                                            );
                                        });
                                    },
                                )
                                .debug_selector(|| "overwrite-disk".into()),
                            )
                        }),
                )
        });
    }

    /// Drop the draft for `path` and load what is on disk now.
    pub(super) fn reload_from_disk(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.saving.contains(path) {
            return;
        }
        let repo = self.repository.clone();
        if repo.is_none() && !self.standalone_state.standalone {
            return;
        }
        let Some(file) = self.files.get(path) else {
            return;
        };
        let editor = file.editor.clone();
        let revision = editor.read(cx).document_revision();
        let before = editor.read(cx).text().clone();
        let invalid_utf8 = editor.read(cx).invalid_utf8().clone();
        let target = path.to_owned();
        self.saving.insert(target.clone());
        cx.spawn_in(window, async move |this, cx| {
            let read_path = target.clone();
            let result = cx
                .background_spawn(async move {
                    let disk = Document::read_for_editor_sync(repo.as_deref(), &read_path)?
                        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))?;
                    let reload = (!disk.large_file
                        && !disk.matches_editor_buffer(&before, &invalid_utf8))
                    .then(|| repo_sync::ReloadEdits::new(before, &disk.saved_text));
                    let reload_large = disk.large_file;
                    Ok::<_, anyhow::Error>((disk, reload, reload_large))
                })
                .await;
            _ = this.update_in(cx, |this, window, cx| {
                this.saving.remove(&target);
                let Some(file) = this
                    .files
                    .get_mut(&target)
                    .filter(|file| file.editor == editor)
                else {
                    return;
                };
                if editor.read(cx).document_revision() != revision || editor.read(cx).is_composing()
                {
                    this.sync_document_paths(vec![target], window, cx);
                    return;
                }
                let (disk, reload, reload_large) = match result {
                    Ok(document) => document,
                    Err(error) => {
                        toast::error(window, cx, format!("{error:#}"));
                        return;
                    }
                };
                file.apply_synced_document(disk, reload, reload_large, window, cx);
                this.refresh_auto_language(&target, false, window, cx);
                this.queue_drafts(window, cx);
                if this.standalone_state.standalone
                    && this
                        .doc
                        .as_ref()
                        .is_some_and(|doc| doc.read(cx).path == target)
                {
                    this.capture_document_position(cx);
                    this.doc = None;
                    if this.view == WorkspaceView::Docs {
                        this.open_doc(target.clone(), None, window, cx);
                    }
                }
                if this.view == WorkspaceView::Editor && this.tabs.active() == Some(&target) {
                    this.watch_editor_git(window, cx);
                } else {
                    this.refresh_editor_commit_markers(&target, window, cx);
                }
                if let Some(panel) = &this.git {
                    panel.update(cx, |panel, cx| panel.repository_source_changed(target, cx));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn toggle_wrap(
        &mut self,
        _: &ToggleWrap,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view == WorkspaceView::Git {
            if let Some(panel) = &self.git {
                panel.update(cx, |panel, cx| panel.toggle_wrap(window, cx));
            }
            return;
        }
        if self.view == WorkspaceView::Editor
            && let Some(file) = self.active_file()
        {
            let path = file.path.clone();
            self.set_file_wrap(&path, Some(!file.wrap), window, cx);
        }
    }

    pub(super) fn set_file_wrap(
        &mut self,
        path: &Path,
        wrap: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view != WorkspaceView::Editor
            || self.tabs.active() != Some(path)
            || !self.files.contains_key(path)
        {
            return;
        }
        let previous = self.session.file_wraps.get(path).copied();
        if previous == wrap {
            return;
        }
        let update_override = |overrides: &mut BTreeMap<PathBuf, bool>, value| {
            if let Some(value) = value {
                overrides.insert(path.to_owned(), value);
            } else {
                overrides.remove(path);
            }
        };
        update_override(&mut self.session.file_wraps, wrap);
        let saved = if self.standalone_state.standalone {
            if untitled::is_untitled(path) {
                Ok(())
            } else {
                self.store.set_standalone_file_wrap(path, wrap)
            }
        } else {
            self.window_session.session_revision += 1;
            self.flush_session(cx)
        };
        if let Err(error) = saved {
            update_override(&mut self.session.file_wraps, previous);
            self.show_error(error, window, cx);
            return;
        }
        let mut warn_slow_wrap = false;
        if let Some(file) = self.files.get_mut(path) {
            let was_wrapped = file.wrap;
            let default_wrap = if file.large_file {
                false
            } else {
                let language = file
                    .language_override
                    .as_deref()
                    .unwrap_or(file.detected_language.as_ref());
                self.config.current().editor.effective_soft_wrap(language)
            };
            let next_wrap = wrap.unwrap_or(default_wrap);
            file.apply_wrap(next_wrap, window, cx);
            warn_slow_wrap = !was_wrapped && next_wrap && file.wrap_may_lag;
        }
        if warn_slow_wrap {
            let hint = shortcuts::hint(
                t!("workspace.wrap_slow_warning").as_ref(),
                "editor.toggle_wrap",
                cx,
            );
            toast::warning(window, cx, hint);
        }
        cx.notify();
    }

    /// Recomputes indentation and soft-wrap defaults for `path` from config and
    /// effective language when no manual/session override is active.
    pub(super) fn recompute_file_indentation_and_wrap(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.files.get(path) else {
            return;
        };
        let language = self.file_language_id(file).to_owned();
        let update_indent = file.indentation_override.is_none();
        let update_wrap = !file.large_file && !self.session.file_wraps.contains_key(path);
        let editor_config = &self.config.current().editor;
        let resolved_indent = update_indent.then(|| {
            let text = file.editor.read(cx).text().clone();
            crate::indentation::resolve_indentation(editor_config, &language, &text)
        });
        let next_wrap = update_wrap.then(|| editor_config.effective_soft_wrap(&language));
        let editor = file.editor.clone();
        if let Some(resolved) = resolved_indent {
            if let Some(file) = self.files.get_mut(path) {
                file.indentation_source = resolved.source;
            }
            editor.update(cx, |editor, cx| {
                let current = editor.tab_settings();
                if current.tab_size != resolved.tab.tab_size
                    || current.hard_tabs != resolved.tab.hard_tabs
                {
                    editor.set_tab_size(resolved.tab, cx);
                }
            });
        }
        if let Some(wrap) = next_wrap
            && let Some(file) = self.files.get_mut(path)
        {
            file.apply_wrap(wrap, window, cx);
        }
        if resolved_indent.is_some()
            && let Some(panel) = self.git.clone()
        {
            panel.update(cx, |panel, cx| {
                panel.sync_source_indentation(self, Some(path), cx)
            });
        }
    }

    /// Sets an explicit manual indentation configuration on `path` and syncs diff views.
    pub(super) fn set_file_indentation(
        &mut self,
        path: &Path,
        tab: gpui_component::input::TabSize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = gpui_component::input::TabSize {
            tab_size: tab.tab_size.max(1),
            hard_tabs: tab.hard_tabs,
        };
        let Some(file) = self.files.get_mut(path) else {
            return;
        };
        file.indentation_override = Some(tab);
        file.indentation_source = crate::indentation::IndentationSource::Manual;
        let editor = file.editor.clone();
        editor.update(cx, |editor, cx| {
            let current = editor.tab_settings();
            if current.tab_size != tab.tab_size || current.hard_tabs != tab.hard_tabs {
                editor.set_tab_size(tab, cx);
            }
        });
        if let Some(panel) = self.git.clone() {
            panel.update(cx, |panel, cx| {
                panel.sync_source_indentation(self, Some(path), cx)
            });
        }
        cx.notify();
    }

    /// Clears any manual indentation override on `path` and re-resolves from language/content.
    pub(super) fn reset_file_indentation(
        &mut self,
        path: &Path,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.files.get(path) else {
            return;
        };
        let language = self.file_language_id(file).to_owned();
        let text = file.editor.read(cx).text().clone();
        let resolved = crate::indentation::resolve_indentation(
            &self.config.current().editor,
            &language,
            &text,
        );
        let editor = file.editor.clone();
        if let Some(file) = self.files.get_mut(path) {
            file.indentation_override = None;
            file.indentation_source = resolved.source;
        }
        editor.update(cx, |editor, cx| {
            let current = editor.tab_settings();
            if current.tab_size != resolved.tab.tab_size
                || current.hard_tabs != resolved.tab.hard_tabs
            {
                editor.set_tab_size(resolved.tab, cx);
            }
        });
        if let Some(panel) = self.git.clone() {
            panel.update(cx, |panel, cx| {
                panel.sync_source_indentation(self, Some(path), cx)
            });
        }
        cx.notify();
    }

    /// Converts indentation across `rows` (or the whole document) to `to`, returning whether any text changed.
    pub(super) fn convert_file_indentation(
        &mut self,
        path: &Path,
        to: gpui_component::input::TabSize,
        rows: Option<std::ops::Range<usize>>,
        include_inline_tabs: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let to = gpui_component::input::TabSize {
            tab_size: to.tab_size.max(1),
            hard_tabs: to.hard_tabs,
        };
        let Some(file) = self.files.get(path) else {
            return false;
        };
        if self.file_editor_locked(file) || !file.editor.read(cx).is_editable() {
            return false;
        }
        let from_tab = file.editor.read(cx).tab_settings();
        let text = file.editor.read(cx).text().clone();
        let edits = crate::indentation::convert_indentation_edits(
            &text,
            rows,
            from_tab.tab_size,
            to,
            include_inline_tabs,
        );
        let changed = !edits.is_empty();
        let editor = file.editor.clone();
        if changed {
            editor.update(cx, |editor, cx| {
                editor.edit_ranges_mapping_selections(
                    &edits,
                    None,
                    |text, old| {
                        let mut delta = 0isize;
                        for (range, replacement) in &edits {
                            if old <= range.start {
                                break;
                            }
                            if old < range.end {
                                let clamped = (old - range.start).min(replacement.len());
                                return (range.start as isize + delta + clamped as isize)
                                    .clamp(0, text.len() as isize)
                                    as usize;
                            }
                            delta +=
                                replacement.len() as isize - (range.end - range.start) as isize;
                        }
                        (old as isize + delta).clamp(0, text.len() as isize) as usize
                    },
                    window,
                    cx,
                );
            });
        }
        if changed || to.tab_size != from_tab.tab_size || to.hard_tabs != from_tab.hard_tabs {
            self.set_file_indentation(path, to, window, cx);
        }
        changed
    }

    pub(super) fn active_file(&self) -> Option<&OpenFile> {
        self.tabs.active().and_then(|path| self.files.get(path))
    }

    pub(super) fn file_editor_locked(&self, file: &OpenFile) -> bool {
        self.git_edit.contains(&file.path)
    }

    pub(super) fn tab_is_dirty(&self, path: &Path) -> bool {
        if self
            .standalone_state
            .untitled_destinations
            .contains_key(path)
        {
            return true;
        }
        if let Some(file) = self.files.get(path) {
            file.is_dirty()
        } else {
            self.repository
                .as_ref()
                .is_some_and(|repo| self.store.has_draft(repo, path))
        }
    }

    /// Whether the tab needs attention because its disk state changed.
    pub(super) fn tab_needs_attention(&self, path: &Path) -> bool {
        self.files.get(path).is_some_and(|file| {
            file.document.conflict || file.missing || file.document.disk_issue.is_some()
        })
    }

    pub(super) fn activate_tab(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tabs.index(path).is_some() {
            self.open_file(path.to_owned(), true, window, cx);
        }
    }

    pub(super) fn finish_tab_selection(
        &mut self,
        previous: Option<&Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.finish_tab_selection_with_options(
            previous,
            self.tabs.active() == Some(self.tree.tree_keyboard_path.as_path()),
            true,
            window,
            cx,
        );
    }

    pub(super) fn finish_tab_selection_with_options(
        &mut self,
        previous: Option<&Path>,
        keep_tree_focus: bool,
        reveal_tree: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(path) = self.tabs.active().map(Path::to_owned) {
            self.remember_editor_preview(&path);
        }
        let changed = self.tabs.active() != previous;
        if changed {
            self.set_go_to_line_open(false, false, window, cx);
            if let Some(prev) = previous {
                self.auto_save_on_focus_change(vec![prev.to_owned()], window, cx);
            }
            self.sync_lsp_registry(cx);
            self.ensure_active_file_language_service(cx);
            self.cancel_vim_keys(cx);
            self.cancel_editor_preview_history();
            if let Some(file) = previous.and_then(|path| self.files.get_mut(path)) {
                file.vim.reset(&file.editor, cx);
                file.editor.update(cx, |editor, cx| {
                    editor.set_modal_editing(self.config.current().keyboard.vim_mode, cx);
                });
            }
            self.reset_markdown_scroll_follow(cx);
            self.lsp.language_rename = Task::ready(());
            self.lsp.language_format = Task::ready(());
            self.lsp.lsp_panel = None;
            if let Some(file) = previous.and_then(|path| self.files.get(path)) {
                file.editor.update(cx, |editor, cx| {
                    editor.cancel_scroll_navigation();
                    editor.dismiss_lsp_overlays(cx);
                });
            }
        }
        let active = self.tabs.active();
        if self.view == WorkspaceView::Editor && !self.tab_bar.confirming_close {
            let explicit_tree_focus = self
                .tree
                .tree_reveal
                .as_ref()
                .is_some_and(|reveal| !reveal.from_active_tab && reveal.focus_tree);
            let keep_focus = self.locator.open
                || self.repository_overlay_open()
                || self.terminal_focused(window, cx)
                || explicit_tree_focus
                || (keep_tree_focus && self.tree.tree_focus.is_focused(window))
                || (!reveal_tree && self.tree.tree_focus.is_focused(window));
            if !keep_focus {
                self.focus_workspace_content(None, window, cx);
            }
            if active.is_some() {
                self.reveal_active_tab();
            }
            if reveal_tree {
                self.reveal_file_in_tree(window, cx);
            } else {
                self.tree.tree_selected = active
                    .filter(|path| !path.is_absolute() && !untitled::is_untitled(path))
                    .map(Path::to_owned);
            }
            self.watch_editor_git(window, cx);
        }
        if let Some(active_path) = self.tabs.active().map(Path::to_owned) {
            if conflict_editor::session_entry(
                self.conflict_session.as_ref(),
                self.repository.as_deref(),
                &active_path,
            )
            .is_some()
            {
                self.ensure_conflict_file_data(&active_path, window, cx);
            }
            if self.is_lean_file(&active_path)
                && let Some(file) = self.files.get(&active_path)
            {
                let editor = file.editor.clone();
                self.refresh_lean_infoview(&editor, changed, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn reveal_in_file_tree(
        &mut self,
        path: PathBuf,
        directory: bool,
        expand_target: bool,
        focus_tree: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.repository.is_none() || self.standalone_state.standalone || path.is_absolute() {
            return;
        }
        if self.view == WorkspaceView::Git {
            self.switch_view(WorkspaceView::Editor, window, cx);
        }
        self.set_file_tree_visible(true);
        self.cancel_tree_operation_reveal();
        let target =
            repo_sync::TreeRevealTarget::explicit(path, directory, expand_target, focus_tree);
        if self.view == WorkspaceView::Docs {
            self.docs_state.docs_tree_reveal = Some(target);
        } else {
            self.tree.tree_reveal = Some(target);
        }
        self.resume_tree_reveal(window, cx);
        cx.notify();
    }

    pub(super) fn focus_workspace_content(
        &self,
        fallback: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view == WorkspaceView::Git {
            if let Some(fallback) = fallback.filter(|focus| self.focus.contains(focus, window)) {
                fallback.focus(window, cx);
            } else if let Some(git) = &self.git {
                git.update(cx, |panel, cx| panel.focus(window, cx));
            } else {
                self.focus.focus(window, cx);
            }
            return;
        }
        if self.view == WorkspaceView::Docs {
            if let Some(fallback) = fallback.filter(|focus| self.focus.contains(focus, window)) {
                fallback.focus(window, cx);
            } else if let Some(doc) = &self.doc {
                doc.update(cx, |doc, cx| doc.focus_content(window, cx));
            } else {
                self.focus.focus(window, cx);
            }
            return;
        }
        let reading = self.active_editor_preview_mode() == EditorPreviewMode::Full;
        if self.active_file_information().is_some() {
            self.file_information_focus.focus(window, cx);
        } else if let Some((_, large)) = self.active_large_file() {
            large.read(cx).focus_handle(cx).focus(window, cx);
        } else if let Some(file) = self.active_file().filter(|_| !reading) {
            file.editor
                .update(cx, |editor, cx| editor.focus(window, cx));
        } else if self.tabs.active().is_some_and(|path| {
            self.images.contains_key(path)
                || (reading && self.preview_kind_for(path) == Some(PreviewKind::Svg))
        }) {
            self.image_ui.image_viewer_focus.focus(window, cx);
        } else if reading && let Some(doc) = self.active_markdown_preview() {
            doc.update(cx, |doc, cx| doc.focus_content(window, cx));
        } else if let Some(fallback) = fallback.filter(|focus| self.focus.contains(focus, window)) {
            fallback.focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
    }

    pub(super) fn reveal_active_tab(&self) {
        if let Some(index) = self.tabs.active().and_then(|path| self.tabs.index(path)) {
            self.tab_bar.tab_scroll.scroll_to_item(index);
        }
    }

    pub(super) fn keep_tab(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.tabs.keep(path) {
            if let Some(file) = self.files.get(path)
                && file.language_server.is_none()
                && file.server_project.is_some()
            {
                self.refresh_file_language_service(path, cx);
            }
            cx.notify();
        }
    }

    pub(super) fn cycle_tabs(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.tabs.active().and_then(|path| self.tabs.index(path)) {
            let count = self.tabs.paths().len();
            let next = if forward {
                (index + 1) % count
            } else {
                (index + count - 1) % count
            };
            let path = self.tabs.paths()[next].clone();
            self.activate_tab(&path, window, cx);
        }
    }

    pub(super) fn close_active_tab(
        &mut self,
        _: &CloseTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(path) = self.tabs.active().map(Path::to_owned) {
            self.close_tabs(vec![path], window, cx);
        }
    }

    pub(super) fn show_error(
        &mut self,
        error: anyhow::Error,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        toast::error(window, cx, format!("{error:#}"));
    }

    pub(super) fn close_tabs(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_tabs_preferring(paths, None, window, cx);
    }

    pub(super) fn close_tabs_preferring(
        &mut self,
        paths: Vec<PathBuf>,
        preferred: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tab_bar.confirming_close || self.repository_ui.opening.is_some() {
            return;
        }
        self.vim.close_preference = preferred.and_then(|preferred| {
            self.tabs
                .active()
                .map(|active| (active.to_owned(), preferred))
        });
        if self
            .loading_file
            .as_ref()
            .is_some_and(|(path, _)| paths.contains(path))
        {
            self.cancel_file_open();
        }
        self.tab_bar.close_queue = paths
            .into_iter()
            .filter(|path| !self.saving.contains(path))
            .collect();
        let previous = self.tabs.active().map(Path::to_owned);
        self.drain_close_queue(previous.as_deref(), window, cx);
    }

    pub(super) fn drain_close_queue(
        &mut self,
        previous: Option<&Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut pending = None;
        while let Some(path) = self.tab_bar.close_queue.pop_front() {
            if self.tab_is_dirty(&path) {
                pending = Some(path);
                break;
            }
            self.remove_tab(&path, window, cx);
        }
        if let Some(path) = pending {
            self.confirm_tab_close(path, window, cx);
        } else if let Some(after) = self.tab_bar.after_tab_close.take() {
            match after {
                AfterTabClose::Window => {
                    if self.request_window_close(window, cx) {
                        window.remove_window();
                        return;
                    }
                }
                AfterTabClose::Repository {
                    location,
                    directory,
                    ssh,
                    open,
                } => {
                    self.restore_active_file(window, cx);
                    self.open_repository_with_directory(location, directory, ssh, open, window, cx);
                }
            }
        } else {
            if self.standalone_state.standalone {
                self.sync_standalone_title(window, cx);
                self.sync_standalone_watcher(window, cx);
                if self.tabs.paths().is_empty() {
                    if self.session.document.is_some() {
                        self.terminal_view_changed();
                        self.view = WorkspaceView::Docs;
                        app_menu::sync_app_menus(cx);
                    } else if self.request_window_close(window, cx) {
                        window.remove_window();
                        return;
                    }
                }
            }
            if previous != self.tabs.active()
                || (self.active_file().is_none()
                    && self.active_image_tab().is_none()
                    && self.active_file_information().is_none())
            {
                self.restore_active_file(window, cx);
            }
        }
        if self.tabs.paths().is_empty() {
            self.tab_bar.open_files_list = false;
        }
        self.reveal_active_tab();
        cx.notify();
    }

    pub(super) fn remove_tab(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.active() == Some(path) {
            self.lsp.language_format = Task::ready(());
            self.capture_active_file_position(cx);
        }
        self.tabs.close(path);
        if self
            .vim
            .close_preference
            .as_ref()
            .is_some_and(|(closing, _)| closing == path)
            && let Some((_, preferred)) = self.vim.close_preference.take()
            && self.tabs.index(&preferred).is_some()
        {
            self.tabs.open(preferred, true);
        }
        if let Some(mut removed) = self.files.remove(path) {
            Self::detach_open_file_lsp(&mut removed, cx);
        }
        self.lsp.external_origins.remove(path);
        self.large_files.remove(path);
        self.standalone_state.untitled_titles.remove(path);
        self.standalone_state.untitled_destinations.remove(path);
        self.file_information.remove(path);
        self.remove_image_tab(path, window);
        self.forget_editor_preview(path);
        self.forget_lean_infoview(path);
        self.sync_lsp_registry(cx);
    }

    pub(super) fn confirm_tab_close(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_file_open();
        self.tab_bar.confirming_close = true;
        if let Some(file) = self.active_file() {
            file.editor
                .update(cx, |editor, cx| editor.dismiss_lsp_overlays(cx));
        }
        self.tab_bar.open_files_list = false;
        let workspace = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, cx| {
            let locked = workspace
                .read_with(cx, |this, _| {
                    this.files.get(&path).is_some_and(|file| {
                        file.document.conflict || file.document.disk_issue.is_some()
                    })
                })
                .unwrap_or_default();
            let cancel = workspace.clone();
            let confirm = workspace.clone();
            let confirm_path = path.clone();
            let discard = workspace.clone();
            let save = workspace.clone();
            let key_workspace = workspace.clone();
            let key_path = path.clone();
            let discard_path = path.clone();
            let save_path = path.clone();
            dialog
                .centered()
                .width(px(500.))
                .close_button(false)
                .title(t!("workspace.unsaved_changes"))
                .on_ok(move |_, window, cx| {
                    if !locked {
                        _ = confirm.update(cx, |this, cx| {
                            this.resolve_tab_close(&confirm_path, true, window, cx)
                        });
                    }
                    false
                })
                .on_cancel(move |_, window, cx| {
                    _ = cancel.update(cx, |this, cx| this.cancel_tab_close(window, cx));
                    true
                })
                .on_key_down(move |event, window, cx| {
                    let modifiers = event.keystroke.modifiers;
                    if event.is_held
                        || modifiers.control
                        || modifiers.alt
                        || modifiers.platform
                        || modifiers.function
                    {
                        return;
                    }
                    match event.keystroke.key.to_ascii_lowercase().as_str() {
                        "y" => {
                            if !locked {
                                _ = key_workspace.update(cx, |this, cx| {
                                    this.resolve_tab_close(&key_path, true, window, cx)
                                });
                            }
                            window.prevent_default();
                            cx.stop_propagation();
                        }
                        "n" => {
                            _ = key_workspace.update(cx, |this, cx| {
                                this.resolve_tab_close(&key_path, false, window, cx)
                            });
                            window.prevent_default();
                            cx.stop_propagation();
                        }
                        "c" => {
                            _ = key_workspace
                                .update(cx, |this, cx| this.cancel_tab_close(window, cx));
                            window.close_dialog(cx);
                            window.prevent_default();
                            cx.stop_propagation();
                        }
                        _ => {}
                    }
                })
                .child(
                    div().child(
                        workspace
                            .read_with(cx, |this, _| this.display_file_path(&path))
                            .unwrap_or_else(|_| paths::display(&path)),
                    ),
                )
                .footer(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(dialog_action_button(
                            action_button("cancel-tab-close")
                                .secondary()
                                .label(format!("{} (Esc)", t!("common.cancel"))),
                            false,
                            {
                                let workspace = workspace.clone();
                                move |window, cx| {
                                    _ = workspace
                                        .update(cx, |this, cx| this.cancel_tab_close(window, cx));
                                    window.close_dialog(cx);
                                }
                            },
                        ))
                        .child(dialog_action_button(
                            action_button("discard-tab")
                                .danger()
                                .label(format!("{} (N)", t!("workspace.discard_changes"))),
                            false,
                            move |window, cx| {
                                _ = discard.update(cx, |this, cx| {
                                    this.resolve_tab_close(&discard_path, false, window, cx)
                                });
                            },
                        ))
                        .child(
                            dialog_action_button(
                                action_button("save-and-close-tab")
                                    .primary()
                                    .label(format!("{} (Y)", t!("workspace.save_and_close"))),
                                locked,
                                move |window, cx| {
                                    _ = save.update(cx, |this, cx| {
                                        this.resolve_tab_close(&save_path, true, window, cx)
                                    });
                                },
                            )
                            .initial_focus(!locked),
                        ),
                )
        });
    }

    pub(super) fn cancel_tab_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tab_bar.confirming_close = false;
        self.vim.close_preference = None;
        self.tab_bar.after_tab_close = None;
        self.tab_bar.close_queue.clear();
        if self.active_file().is_none()
            && self.active_image_tab().is_none()
            && self.active_file_information().is_none()
        {
            self.restore_active_file(window, cx);
        }
        cx.notify();
    }

    pub(super) fn resolve_tab_close(
        &mut self,
        path: &Path,
        save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.saving.contains(path) {
            return;
        }
        if save {
            if untitled::is_untitled(path) {
                self.save_new_file(path.to_owned(), true, window, cx);
            } else {
                self.start_save(path.to_owned(), true, window, cx);
            }
            return;
        }
        let result = {
            let mut draft = self
                .files
                .get(path)
                .map(|file| (file.revision, file.draft_write.lock().unwrap()));
            let result = if untitled::is_untitled(path) {
                Ok(())
            } else {
                self.repository.as_ref().map_or_else(
                    || self.store.discard_local_editor_draft(path),
                    |repo| self.store.discard_draft(repo, path),
                )
            };
            if result.is_ok()
                && let Some((revision, write)) = draft.as_mut()
            {
                write.revision = *revision;
                write.result = None;
            }
            result
        };
        if let Err(error) = result {
            self.show_error(error, window, cx);
            cx.notify();
            return;
        }
        self.finish_tab_close(path, window, cx);
    }

    pub(super) fn finish_tab_close(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tab_bar.confirming_close = false;
        window.close_dialog(cx);
        let previous = self.tabs.active().map(Path::to_owned);
        self.remove_tab(path, window, cx);
        self.drain_close_queue(previous.as_deref(), window, cx);
    }
}

#[cfg(test)]
mod indentation_tests {
    use super::*;
    use crate::{
        config::{ConfigFile, LanguageEditorSettings},
        indentation::IndentationSource,
        repository::{Location, Store},
    };
    use gpui::{TestAppContext, TestDispatcher};
    use gpui_component::{Root, input::TabSize};
    use std::process::Command;

    #[::core::prelude::v1::test]
    fn indentation_defaults_overrides_hot_reload_language_switch_and_convert() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        std::fs::create_dir(&root)?;
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        std::fs::write(root.join("main.rs"), "")?;
        std::fs::write(root.join("app.js"), "")?;
        std::fs::write(root.join("main.go"), "")?;
        std::fs::write(root.join("two_space.py"), "def f():\n  return 1\n")?;
        std::fs::write(root.join("empty.py"), "")?;
        std::fs::write(root.join("custom.rs"), "fn a() {\n  let x = 1;\n}\n")?;
        std::fs::write(root.join("notes.txt"), "hello\n")?;

        let config_path = fixture.path().join("config.toml");
        std::fs::write(&config_path, "[lsp]\nenabled = false\n")?;
        let config = ConfigFile::load(Some(config_path));
        let store = Arc::new(Store::new(fixture.path().join("state"))?);

        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(cfg!(target_os = "linux")),
        );
        app.update(gpui_component::init);
        let mut workspace = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(900.), px(600.)));

        let open_and_pump = |visual: &mut VisualTestContext, rel: &str| {
            let path = PathBuf::from(rel);
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    if this.repository.is_none() {
                        this.open_repository(
                            Location {
                                root: root.clone(),
                                file: Some(path.clone()),
                            },
                            window,
                            cx,
                        );
                    } else {
                        this.open_file(path.clone(), false, window, cx);
                    }
                });
            });
            visual.run_until_parked();
        };

        for file in [
            "main.rs",
            "app.js",
            "main.go",
            "two_space.py",
            "empty.py",
            "custom.rs",
            "notes.txt",
        ] {
            open_and_pump(visual, file);
        }

        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            let check = |rel: &str, size: usize, hard: bool, source: IndentationSource| {
                let file = &ws.files[Path::new(rel)];
                let tab = file.editor.read(cx).tab_settings();
                assert_eq!((tab.tab_size, tab.hard_tabs), (size, hard), "{rel}");
                assert_eq!(file.indentation_source, source, "{rel}");
            };
            check("main.rs", 4, false, IndentationSource::LanguageDefault);
            check("app.js", 2, false, IndentationSource::LanguageDefault);
            check("two_space.py", 2, false, IndentationSource::Detected);
            check("empty.py", 4, false, IndentationSource::LanguageDefault);
            check("custom.rs", 2, false, IndentationSource::Detected);
            check("notes.txt", 4, false, IndentationSource::GlobalDefault);
        });

        // Switch main.go to Go language mode and verify built-in Go tab default, then manually override it.
        visual.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.set_file_language(Path::new("main.go"), Some("go".into()), window, cx);
                let go = &ws.files[Path::new("main.go")];
                assert_eq!(go.editor.read(cx).tab_settings().tab_size, 4);
                assert!(go.editor.read(cx).tab_settings().hard_tabs);
                assert_eq!(go.indentation_source, IndentationSource::LanguageDefault);
            });
        });

        // Lock main.go manually before hot-reloading per-language config overrides.
        visual.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.set_file_indentation(
                    Path::new("main.go"),
                    TabSize {
                        tab_size: 8,
                        hard_tabs: false,
                    },
                    window,
                    cx,
                );
                let mut next = ws.config.current().clone();
                next.editor.languages.insert(
                    "rust".into(),
                    LanguageEditorSettings {
                        tab_size: Some(2),
                        hard_tabs: Some(true),
                        detect_indentation: Some(false),
                        soft_wrap: Some(false),
                    },
                );
                next.editor.languages.insert(
                    "javascript".into(),
                    LanguageEditorSettings {
                        soft_wrap: Some(false),
                        ..Default::default()
                    },
                );
                ws.commit_settings(next, window, cx).unwrap();

                let rs = &ws.files[Path::new("main.rs")];
                assert_eq!(rs.editor.read(cx).tab_settings().tab_size, 2);
                assert!(rs.editor.read(cx).tab_settings().hard_tabs);
                assert!(!rs.wrap);
                assert_eq!(rs.indentation_source, IndentationSource::LanguageConfig);

                // With detect_indentation = false for Rust, 2-space content uses LanguageConfig.
                let custom_rs = &ws.files[Path::new("custom.rs")];
                assert!(custom_rs.editor.read(cx).tab_settings().hard_tabs);
                assert_eq!(
                    custom_rs.indentation_source,
                    IndentationSource::LanguageConfig
                );

                // Manual override stays untouched by config reload.
                let go = &ws.files[Path::new("main.go")];
                assert_eq!(go.editor.read(cx).tab_settings().tab_size, 8);
                assert!(!go.editor.read(cx).tab_settings().hard_tabs);
                assert_eq!(go.indentation_source, IndentationSource::Manual);

                // Language picker override recalculates both indentation and soft_wrap.
                ws.set_file_language(
                    Path::new("notes.txt"),
                    Some("javascript".into()),
                    window,
                    cx,
                );
                let notes = &ws.files[Path::new("notes.txt")];
                assert_eq!(notes.editor.read(cx).tab_settings().tab_size, 2);
                assert!(!notes.wrap);
                assert_eq!(notes.indentation_source, IndentationSource::LanguageDefault);

                ws.set_file_language(Path::new("notes.txt"), None, window, cx);
                let notes = &ws.files[Path::new("notes.txt")];
                assert_eq!(notes.editor.read(cx).tab_settings().tab_size, 4);
                assert!(notes.wrap);
                assert_eq!(notes.indentation_source, IndentationSource::GlobalDefault);

                // Convert two_space.py to hard tabs, then expand at tab_size 4.
                assert!(ws.convert_file_indentation(
                    Path::new("two_space.py"),
                    TabSize {
                        tab_size: 2,
                        hard_tabs: true,
                    },
                    None,
                    false,
                    window,
                    cx,
                ));
                assert_eq!(
                    ws.files[Path::new("two_space.py")]
                        .editor
                        .read(cx)
                        .text()
                        .to_string(),
                    "def f():\n\treturn 1\n"
                );
                ws.set_file_indentation(
                    Path::new("two_space.py"),
                    TabSize {
                        tab_size: 4,
                        hard_tabs: true,
                    },
                    window,
                    cx,
                );
                assert!(ws.convert_file_indentation(
                    Path::new("two_space.py"),
                    TabSize {
                        tab_size: 4,
                        hard_tabs: false,
                    },
                    None,
                    false,
                    window,
                    cx,
                ));
                assert_eq!(
                    ws.files[Path::new("two_space.py")]
                        .editor
                        .read(cx)
                        .text()
                        .to_string(),
                    "def f():\n    return 1\n"
                );

                // Converting multiple indented lines preserves a single cursor without spawning multi-cursors.
                ws.files[Path::new("two_space.py")]
                    .editor
                    .clone()
                    .update(cx, |editor, cx| {
                        editor.replace_all("def f():\n    a = 1\n    b = 2\n", window, cx);
                        editor.set_selected_range(13..13, cx);
                    });
                assert!(ws.convert_file_indentation(
                    Path::new("two_space.py"),
                    TabSize {
                        tab_size: 4,
                        hard_tabs: true,
                    },
                    None,
                    false,
                    window,
                    cx,
                ));
                let py_editor = ws.files[Path::new("two_space.py")].editor.read(cx);
                assert_eq!(py_editor.text().to_string(), "def f():\n\ta = 1\n\tb = 2\n");
                assert_eq!(
                    py_editor.selection_endpoints().collect::<Vec<_>>(),
                    vec![(10, 10)]
                );
            });
        });

        Ok(())
    }

    #[::core::prelude::v1::test]
    fn indentation_sync_with_git_panel_does_not_reenter_workspace() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        std::fs::create_dir(&root)?;
        let git = |args: &[&str]| -> Result<()> {
            assert!(
                Command::new("git")
                    .arg("-C")
                    .arg(&root)
                    .args(args)
                    .status()?
                    .success()
            );
            Ok(())
        };
        git(&["init", "-q"])?;
        git(&["config", "user.name", "Tester"])?;
        git(&["config", "user.email", "tester@example.invalid"])?;
        git(&["config", "commit.gpgsign", "false"])?;

        std::fs::write(root.join("main.rs"), "fn main() {}\n")?;
        git(&["add", "main.rs"])?;
        git(&["commit", "-qm", "Initial"])?;
        std::fs::write(root.join("main.rs"), "fn main() { let x = 2; }\n")?;

        let config_path = fixture.path().join("config.toml");
        std::fs::write(&config_path, "[lsp]\nenabled = false\n")?;
        let config = ConfigFile::load(Some(config_path));
        let store = Arc::new(Store::new(fixture.path().join("state"))?);

        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(cfg!(target_os = "linux")),
        );
        app.update(gpui_component::init);
        let mut workspace = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1024.), px(720.)));

        visual.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.open_repository(
                    Location {
                        root: root.clone(),
                        file: Some(PathBuf::from("main.rs")),
                    },
                    window,
                    cx,
                );
            });
        });
        visual.run_until_parked();

        visual.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.switch_view(WorkspaceView::Git, window, cx);
            });
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            visual.executor().advance_clock(Duration::from_millis(50));
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
            let ready = visual.update(|_, cx| {
                workspace.read(cx).git.as_ref().is_some_and(|panel| {
                    let panel = panel.read(cx);
                    panel.review_ready() && !panel.active_diff_paths(cx).is_empty()
                })
            });
            if ready {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "Timed out waiting for GitPanel review"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        let panel = visual.update(|_, cx| workspace.read(cx).git.clone().unwrap());
        visual.update(|window, cx| {
            panel.update(cx, |panel, cx| panel.toggle_single_file_for_test(cx));
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        assert!(visual.update(|_, cx| {
            let panel = panel.read(cx);
            panel.review_ready() && panel.has_active_file(cx)
        }));

        visual.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.switch_view(WorkspaceView::Editor, window, cx);
                ws.set_file_indentation(
                    Path::new("main.rs"),
                    TabSize {
                        tab_size: 2,
                        hard_tabs: true,
                    },
                    window,
                    cx,
                );
            });
            let tab = panel.read(cx).projected_tab_settings(cx);
            assert_eq!((tab.tab_size, tab.hard_tabs), (2, true));

            workspace.update(cx, |ws, cx| {
                ws.reset_file_indentation(Path::new("main.rs"), window, cx);
            });
            let tab = panel.read(cx).projected_tab_settings(cx);
            assert_eq!((tab.tab_size, tab.hard_tabs), (4, false));

            workspace.update(cx, |ws, cx| {
                ws.set_file_language(Path::new("main.rs"), Some("go".into()), window, cx);
            });
            let tab = panel.read(cx).projected_tab_settings(cx);
            assert_eq!((tab.tab_size, tab.hard_tabs), (4, true));

            workspace.update(cx, |ws, cx| {
                ws.set_file_language(Path::new("main.rs"), None, window, cx);
                let mut next = ws.config.current().clone();
                next.editor.languages.insert(
                    "rust".into(),
                    LanguageEditorSettings {
                        tab_size: Some(6),
                        hard_tabs: Some(false),
                        detect_indentation: Some(false),
                        soft_wrap: Some(false),
                    },
                );
                ws.commit_settings(next, window, cx).unwrap();
            });
            let tab = panel.read(cx).projected_tab_settings(cx);
            assert_eq!((tab.tab_size, tab.hard_tabs), (6, false));
        });

        Ok(())
    }

    #[::core::prelude::v1::test]
    fn auto_save_after_delay_and_on_focus_change_work_safely() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        std::fs::create_dir(&root)?;
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        std::fs::write(root.join("alpha.rs"), "fn alpha() {}\n")?;
        std::fs::write(root.join("beta.rs"), "fn beta() {}\n")?;
        let config_path = fixture.path().join("config.toml");
        std::fs::write(
            &config_path,
            "[lsp]\nenabled = false\n[editor]\nauto_save = \"after_delay\"\n",
        )?;
        let config = ConfigFile::load(Some(config_path));
        let store = Arc::new(Store::new(fixture.path().join("state"))?);

        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(cfg!(target_os = "linux")),
        );
        app.update(gpui_component::init);
        let mut workspace = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(900.), px(600.)));
        visual.update(|window, _| window.activate_window());

        let open = |visual: &mut VisualTestContext, rel: &str| {
            let path = PathBuf::from(rel);
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    if this.repository.is_none() {
                        this.open_repository(
                            Location {
                                root: root.clone(),
                                file: Some(path.clone()),
                            },
                            window,
                            cx,
                        );
                    } else {
                        this.open_file(path.clone(), false, window, cx);
                    }
                });
            });
            visual.run_until_parked();
        };

        open(visual, "alpha.rs");
        visual.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.files[Path::new("alpha.rs")]
                    .editor
                    .clone()
                    .update(cx, |editor, cx| {
                        editor.replace_all("fn alpha_delayed() {}\n", window, cx);
                    });
            });
        });
        // Not saved before the 1s debounce expires.
        assert_eq!(
            std::fs::read_to_string(root.join("alpha.rs"))?,
            "fn alpha() {}\n"
        );

        visual
            .executor()
            .advance_clock(std::time::Duration::from_millis(1100));
        for _ in 0..50 {
            visual.run_until_parked();
            if std::fs::read_to_string(root.join("alpha.rs"))? == "fn alpha_delayed() {}\n" {
                break;
            }
        }
        assert_eq!(
            std::fs::read_to_string(root.join("alpha.rs"))?,
            "fn alpha_delayed() {}\n"
        );

        // Untitled files are skipped by auto-save.
        visual.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.new_file(&crate::workspace::app_menu::NewFile, window, cx);
                let path = ws.tabs.active().unwrap().to_owned();
                ws.files[&path].editor.clone().update(cx, |editor, cx| {
                    editor.replace_all("untitled draft\n", window, cx);
                });
            });
        });
        visual
            .executor()
            .advance_clock(std::time::Duration::from_millis(1100));
        visual.run_until_parked();
        visual.update(|window, cx| {
            assert!(!window.has_active_dialog(cx));
        });

        // Switch to OnFocusChange and verify tab switch, view switch, and editor blur.
        open(visual, "beta.rs");
        visual.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.update_config_setting(
                    |draft| draft.editor.auto_save = crate::config::AutoSave::OnFocusChange,
                    window,
                    cx,
                );
                ws.activate_tab(Path::new("alpha.rs"), window, cx);
            });
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.files[Path::new("alpha.rs")]
                    .editor
                    .clone()
                    .update(cx, |editor, cx| {
                        editor.replace_all("fn alpha_tab_switch() {}\n", window, cx);
                    });
            });
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.activate_tab(Path::new("beta.rs"), window, cx);
            });
        });
        for _ in 0..50 {
            visual.run_until_parked();
            if std::fs::read_to_string(root.join("alpha.rs"))? == "fn alpha_tab_switch() {}\n" {
                break;
            }
        }
        assert_eq!(
            std::fs::read_to_string(root.join("alpha.rs"))?,
            "fn alpha_tab_switch() {}\n"
        );

        // View switch saves active file.
        visual.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.files[Path::new("beta.rs")]
                    .editor
                    .clone()
                    .update(cx, |editor, cx| {
                        editor.replace_all("fn beta_view_switch() {}\n", window, cx);
                    });
            });
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.switch_view(WorkspaceView::Docs, window, cx);
            });
        });
        for _ in 0..50 {
            visual.run_until_parked();
            if std::fs::read_to_string(root.join("beta.rs"))? == "fn beta_view_switch() {}\n" {
                break;
            }
        }
        assert_eq!(
            std::fs::read_to_string(root.join("beta.rs"))?,
            "fn beta_view_switch() {}\n"
        );

        // Editor blur (focusing tree) saves active file.
        visual.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.switch_view(WorkspaceView::Editor, window, cx);
                ws.files[Path::new("beta.rs")]
                    .editor
                    .clone()
                    .update(cx, |editor, cx| {
                        editor.focus(window, cx);
                        editor.replace_all("fn beta_blur() {}\n", window, cx);
                    });
            });
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.focus_tree(PathBuf::new(), window, cx);
            });
        });
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        for _ in 0..50 {
            visual.run_until_parked();
            if std::fs::read_to_string(root.join("beta.rs"))? == "fn beta_blur() {}\n" {
                break;
            }
        }
        assert_eq!(
            std::fs::read_to_string(root.join("beta.rs"))?,
            "fn beta_blur() {}\n"
        );
        Ok(())
    }
}

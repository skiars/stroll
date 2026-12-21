use super::*;
use crate::session::StandaloneSession;
use anyhow::Context as _;
use std::collections::HashSet;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StartFileOpen {
    Local,
    Standalone,
    Drop,
}

struct StandaloneFiles {
    paths: Vec<PathBuf>,
    view: WorkspaceView,
    session: StandaloneSession,
}

impl StandaloneFiles {
    fn resolve(
        store: &Store,
        paths: Vec<PathBuf>,
        allow_partial: bool,
    ) -> Result<(Vec<PathBuf>, Vec<String>)> {
        anyhow::ensure!(!paths.is_empty(), t!("storage.local_regular_file"));
        let mut resolved = Vec::with_capacity(paths.len());
        let mut errors = Vec::new();
        for path in paths {
            match Workspace::resolve_standalone_path(store, &path)
                .with_context(|| paths::display(&path))
            {
                Ok(path) if !resolved.contains(&path) => resolved.push(path),
                Ok(_) => {}
                Err(error) if allow_partial => errors.push(format!("{error:#}")),
                Err(error) => return Err(error),
            }
        }
        Ok((resolved, errors))
    }

    fn new(
        store: &Store,
        paths: Vec<PathBuf>,
        fragment: Option<&str>,
        view: Option<WorkspaceView>,
    ) -> Self {
        let first = &paths[0];
        let session = store.standalone_session(first).unwrap_or_else(|error| {
            eprintln!("Could not load standalone session: {error:#}");
            StandaloneSession::default()
        });
        let view =
            if !first.is_file() || paths.len() > 1 && paths.iter().any(|p| !docs::is_markdown(p)) {
                WorkspaceView::Editor
            } else {
                view.unwrap_or_else(|| {
                    if docs::is_markdown(first)
                        && (fragment.is_some() || session.view != Some(WorkspaceView::Editor))
                    {
                        WorkspaceView::Docs
                    } else {
                        WorkspaceView::Editor
                    }
                })
            };
        Self {
            paths,
            view,
            session,
        }
    }

    fn open(
        self,
        workspace: &mut Workspace,
        fragment: Option<String>,
        prepared: Option<Task<Result<docs::PreparedDocument>>>,
        drafts: &HashSet<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let first = &self.paths[0];
        let session = self.session;
        workspace.set_standalone_session_baseline(first, &session);
        workspace.session.view = session.view;
        workspace.session.panels = session.panels;
        workspace.session.editor_markdown_split = session.editor_markdown_split;
        workspace.session.editor_svg_split = session.editor_svg_split;
        if let Some(position) = session.file_position {
            workspace.session.files.insert(first.clone(), position);
        }
        if let Some(position) = session.document_position {
            workspace.session.documents.insert(first.clone(), position);
        }
        if let Some(mode) = session.editor_preview {
            workspace
                .session
                .editor_previews
                .insert(first.clone(), mode);
        }
        workspace.restore_panel_preferences();
        if self.view == WorkspaceView::Docs && self.paths.len() == 1 {
            let _ = workspace.store.record_standalone_opened(first);
            workspace.open_doc_at(first.clone(), fragment, None, prepared, window, cx);
            workspace.sync_standalone_watcher(window, cx);
            app_coordinator::AppCoordinator::broadcast_recents_changed(cx);
        } else {
            workspace.open_standalone_batch(
                self.paths,
                drafts,
                fragment,
                Some(self.view),
                window,
                cx,
            );
        }
    }
}

/// Options for opening pre-resolved standalone file paths in a workspace window.
pub(super) struct StandaloneOpenOptions<'a> {
    pub(super) drafts: &'a HashSet<PathBuf>,
    pub(super) fragment: Option<String>,
    pub(super) view: Option<WorkspaceView>,
    pub(super) new_window: bool,
}

impl Workspace {
    pub(super) fn start_page_available(&self) -> bool {
        !self.standalone_state.standalone
            && self.repository.is_none()
            && self.repository_ui.opening.is_none()
            && !self.tab_bar.confirming_close
    }

    fn is_current_start_page(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.start_page_available()
            && !window.has_active_dialog(cx)
            && window
                .root::<gpui_component::Root>()
                .flatten()
                .is_some_and(|root| root.read(cx).view().entity_id() == cx.entity_id())
    }

    pub(super) fn replace_start_with_standalone(
        &self,
        view: WorkspaceView,
        window: &Window,
        cx: &mut Context<Self>,
        open: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let handle = window.window_handle();
        let origin = cx.entity_id();
        cx.defer(move |cx| {
            let _ = handle.update(cx, |root, window, cx| {
                let Ok(root) = root.downcast::<gpui_component::Root>() else {
                    return;
                };
                let Ok(current) = root.read(cx).view().clone().downcast::<Self>() else {
                    return;
                };
                if current.entity_id() != origin
                    || !current.read(cx).start_page_available()
                    || window.has_active_dialog(cx)
                {
                    return;
                }
                let (store, config) = {
                    let current = current.read(cx);
                    (current.store.clone(), current.config.clone())
                };
                let workspace =
                    cx.new(|cx| Self::with_window(store, config, Some(view), true, window, cx));
                let weak = workspace.downgrade();
                window.on_window_should_close(cx, move |window, cx| {
                    weak.update(cx, |workspace, cx| {
                        workspace.request_window_close(window, cx)
                    })
                    .unwrap_or(true)
                });
                window.replace_root(cx, |window, cx| {
                    gpui_component::Root::new(workspace.clone(), window, cx)
                });
                app_coordinator::AppCoordinator::replace_workspace(window, &workspace, cx);
                workspace.update(cx, |this, cx| {
                    open(this, window, cx);
                    this.sync_standalone_title(window, cx);
                });
            });
        });
    }

    pub(super) fn open_start_files(
        &mut self,
        paths: Vec<PathBuf>,
        mode: StartFileOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use app_coordinator::AppCoordinator;

        if paths.is_empty() || !self.is_current_start_page(window, cx) {
            return;
        }
        if mode == StartFileOpen::Standalone
            && paths.len() == 1
            && self.reuse_start_standalone(&paths, true, &[], window, cx)
        {
            return;
        }
        let store = self.store.clone();
        let resolve = cx.background_spawn(async move {
            StandaloneFiles::resolve(&store, paths, mode == StartFileOpen::Drop)
        });
        self.file_task = cx.spawn_in(window, async move |this, cx| {
            let result = resolve.await;
            _ = this.update_in(cx, |this, window, cx| {
                if !this.is_current_start_page(window, cx) {
                    return;
                }
                let (paths, errors) = match result {
                    Ok(resolved) => resolved,
                    Err(error) => {
                        this.show_error(error, window, cx);
                        return;
                    }
                };
                let (repositories, standalone) = if mode == StartFileOpen::Local {
                    AppCoordinator::open_files_in_repositories(
                        paths,
                        &HashSet::new(),
                        None,
                        Some(window.window_handle()),
                        None,
                        cx,
                    )
                } else {
                    (Vec::new(), paths)
                };
                if standalone.is_empty() {
                    if let Some(&target) = repositories.last() {
                        AppCoordinator::dismiss_start_window(window, target, cx);
                    } else {
                        file_drop::report_errors(&errors, window, cx);
                    }
                    return;
                }
                if this.reuse_start_standalone(&standalone, false, &errors, window, cx) {
                    return;
                }
                let view = (standalone.len() > 1).then_some(WorkspaceView::Editor);
                let files = StandaloneFiles::new(&this.store, standalone, None, view);
                this.replace_start_with_standalone(
                    files.view,
                    window,
                    cx,
                    move |this, window, cx| {
                        files.open(this, None, None, &HashSet::new(), window, cx);
                        file_drop::report_errors(&errors, window, cx);
                    },
                );
            });
        });
    }

    fn reuse_start_standalone(
        &self,
        paths: &[PathBuf],
        only_if_open: bool,
        drop_errors: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use app_coordinator::AppCoordinator;

        let source = window.window_handle();
        let candidates = AppCoordinator::windows_by_recency(cx)
            .into_iter()
            .filter(|(handle, workspace)| {
                *handle != source && {
                    let workspace = workspace.read(cx);
                    workspace.standalone_state.standalone && !workspace.tab_bar.confirming_close
                }
            })
            .collect::<Vec<_>>();
        let open_file = match paths {
            [path] => candidates
                .iter()
                .find(|(_, workspace)| workspace.read(cx).has_open_standalone_path(path))
                .map(|target| (target, path)),
            _ => None,
        };
        let target = open_file.map(|(target, _)| target).or_else(|| {
            if only_if_open {
                None
            } else {
                candidates.first()
            }
        });
        let Some((target, workspace)) = target else {
            return false;
        };
        if target
            .update(cx, |_, window, cx| {
                window.activate_window();
                workspace.update(cx, |this, cx| {
                    if let Some((_, path)) = open_file {
                        if this.standalone_active_path() != Some(path) {
                            this.focus_standalone_path(path.clone(), window, cx);
                        }
                        let _ = this.store.record_standalone_opened(path);
                        AppCoordinator::broadcast_recents_changed(cx);
                    } else {
                        this.open_files_in_standalone(paths.to_vec(), None, None, window, cx);
                    }
                    file_drop::report_errors(drop_errors, window, cx);
                });
            })
            .is_err()
        {
            return false;
        }
        AppCoordinator::dismiss_start_window(window, *target, cx);
        true
    }

    fn has_open_standalone_path(&self, path: &Path) -> bool {
        self.tabs.index(path).is_some()
            || self
                .docs_state
                .doc_loading
                .as_ref()
                .is_some_and(|doc| doc.path == path)
            || self
                .session
                .open_documents
                .as_deref()
                .is_some_and(|docs| docs.iter().any(|doc| doc.path == path))
    }

    pub fn open_standalone(
        store: Arc<Store>,
        config: ConfigFile,
        path: PathBuf,
        fragment: Option<String>,
        cx: &mut App,
    ) -> Result<()> {
        Self::open_standalone_in_view(store, config, path, fragment, None, cx)
    }

    pub(super) fn open_standalone_in_view(
        store: Arc<Store>,
        config: ConfigFile,
        path: PathBuf,
        fragment: Option<String>,
        view: Option<WorkspaceView>,
        cx: &mut App,
    ) -> Result<()> {
        Self::open_standalone_files(store, config, vec![path], fragment, view, false, cx)
            .map(|_| ())
    }

    pub(super) fn resolve_standalone_path(store: &Store, path: &Path) -> Result<PathBuf> {
        match path.canonicalize() {
            Ok(path) => {
                anyhow::ensure!(path.is_file(), t!("storage.local_regular_file"));
                Ok(path)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let path = std::path::absolute(path)?;
                anyhow::ensure!(
                    path.symlink_metadata()
                        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                        && store.editor_draft(None, &path)?.is_some(),
                    t!("storage.local_regular_file")
                );
                Ok(path)
            }
            Err(error) => Err(error.into()),
        }
    }

    pub fn open_standalone_files(
        store: Arc<Store>,
        config: ConfigFile,
        paths: Vec<PathBuf>,
        fragment: Option<String>,
        view: Option<WorkspaceView>,
        new_window: bool,
        cx: &mut App,
    ) -> Result<AnyWindowHandle> {
        let (resolved, _) = StandaloneFiles::resolve(&store, paths, false)?;
        let drafts = HashSet::new();
        Self::open_resolved_standalone_files(
            store,
            config,
            resolved,
            StandaloneOpenOptions {
                drafts: &drafts,
                fragment,
                view,
                new_window,
            },
            cx,
        )
    }

    pub(super) fn open_resolved_standalone_files(
        store: Arc<Store>,
        config: ConfigFile,
        mut resolved: Vec<PathBuf>,
        options: StandaloneOpenOptions<'_>,
        cx: &mut App,
    ) -> Result<AnyWindowHandle> {
        let StandaloneOpenOptions {
            drafts,
            fragment,
            view,
            new_window,
        } = options;
        let mut seen = HashSet::new();
        resolved.retain(|path| seen.insert(path.clone()));
        let view = if resolved.iter().any(|path| drafts.contains(path)) {
            Some(WorkspaceView::Editor)
        } else {
            view
        };
        if !new_window && let Some(handle) = Self::find_standalone_window(cx) {
            let mut single_fragment = fragment.clone();
            handle.update(cx, |root, window, cx| {
                let Ok(root) = root.downcast::<gpui_component::Root>() else {
                    return;
                };
                let Ok(workspace) = root.read(cx).view().clone().downcast::<Self>() else {
                    return;
                };
                window.activate_window();
                workspace.update(cx, |this, cx| {
                    this.open_standalone_batch(
                        resolved.clone(),
                        drafts,
                        single_fragment.take(),
                        view,
                        window,
                        cx,
                    );
                });
            })?;
            return Ok(handle);
        }

        let files = StandaloneFiles::new(&store, resolved, fragment.as_deref(), view);
        let first = &files.paths[0];
        let initial_view = files.view;
        let prepared = (initial_view == WorkspaceView::Docs && files.paths.len() == 1).then(|| {
            let path = first.clone();
            cx.background_spawn(async move { docs::load_local(&path) })
        });
        let mut options = Self::window_options(&config);
        if let Some(titlebar) = options.titlebar.as_mut() {
            titlebar.title = Some(file_name(first).to_owned().into());
        }
        options.app_id = Some("io.stroll.Stroll".to_owned());
        options.window_decorations = Some(WindowDecorations::Client);
        options.window_background = WindowBackgroundAppearance::Transparent;
        options.window_min_size = Some(size(px(400.), px(360.)));
        options.window_bounds = Some(standalone_window_bounds(
            &store,
            initial_view,
            size(px(400.), px(360.)),
            cx,
        ));
        let created_workspace: std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>> =
            Default::default();
        let created_slot = created_workspace.clone();
        let handle = cx.open_window(options, move |window, cx| {
            let workspace =
                cx.new(|cx| Self::with_window(store, config, Some(initial_view), true, window, cx));
            *created_slot.borrow_mut() = Some(workspace.clone());
            let weak = workspace.downgrade();
            window.on_window_should_close(cx, move |window, cx| {
                weak.update(cx, |workspace, cx| {
                    workspace.request_window_close(window, cx)
                })
                .unwrap_or(true)
            });
            workspace.update(cx, |this, cx| {
                files.open(this, fragment, prepared, drafts, window, cx);
            });
            cx.new(|cx| gpui_component::Root::new(workspace, window, cx))
        })?;
        if let Some(ws) = created_workspace.borrow().as_ref() {
            let title = ws.read(cx).standalone_window_title();
            app_coordinator::AppCoordinator::register_window(
                handle.into(),
                ws.downgrade(),
                true,
                title,
                cx,
            );
            app_coordinator::AppCoordinator::broadcast_recents_changed(cx);
        }
        Ok(handle.into())
    }

    pub fn open_new_untitled(
        store: Arc<Store>,
        config: ConfigFile,
        new_window: bool,
        cx: &mut App,
    ) -> Result<AnyWindowHandle> {
        if !new_window && let Some(handle) = Self::find_standalone_window(cx) {
            handle.update(cx, |root, window, cx| {
                let Ok(root) = root.downcast::<gpui_component::Root>() else {
                    return;
                };
                let Ok(workspace) = root.read(cx).view().clone().downcast::<Self>() else {
                    return;
                };
                window.activate_window();
                workspace.update(cx, |this, cx| {
                    this.create_untitled_tab(window, cx);
                });
            })?;
            return Ok(handle);
        }

        let mut options = Self::window_options(&config);
        if let Some(titlebar) = options.titlebar.as_mut() {
            titlebar.title = Some("Untitled".into());
        }
        options.app_id = Some("io.stroll.Stroll".to_owned());
        options.window_decorations = Some(WindowDecorations::Client);
        options.window_background = WindowBackgroundAppearance::Transparent;
        options.window_min_size = Some(size(px(400.), px(360.)));
        options.window_bounds = Some(standalone_window_bounds(
            &store,
            WorkspaceView::Editor,
            size(px(400.), px(360.)),
            cx,
        ));
        let created_workspace: std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>> =
            Default::default();
        let created_slot = created_workspace.clone();
        let handle = cx.open_window(options, move |window, cx| {
            let workspace = cx.new(|cx| {
                Self::with_window(store, config, Some(WorkspaceView::Editor), true, window, cx)
            });
            *created_slot.borrow_mut() = Some(workspace.clone());
            let weak = workspace.downgrade();
            window.on_window_should_close(cx, move |window, cx| {
                weak.update(cx, |workspace, cx| {
                    workspace.request_window_close(window, cx)
                })
                .unwrap_or(true)
            });
            workspace.update(cx, |this, cx| {
                this.create_untitled_tab(window, cx);
            });
            cx.new(|cx| gpui_component::Root::new(workspace, window, cx))
        })?;
        if let Some(ws) = created_workspace.borrow().as_ref() {
            let title = ws.read(cx).standalone_window_title();
            app_coordinator::AppCoordinator::register_window(
                handle.into(),
                ws.downgrade(),
                true,
                title,
                cx,
            );
        }
        Ok(handle.into())
    }

    fn find_standalone_window(cx: &App) -> Option<AnyWindowHandle> {
        if let Some(handle) = app_coordinator::AppCoordinator::find_standalone_window(cx) {
            return Some(handle);
        }
        for handle in cx.windows() {
            if let Some(root) = handle.downcast::<gpui_component::Root>()
                && let Ok(root_view) = root.read(cx)
                && let Ok(ws) = root_view.view().clone().downcast::<Self>()
                && ws.read(cx).standalone_state.standalone
            {
                return Some(handle);
            }
        }
        None
    }

    pub(super) fn focus_standalone_path(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tabs.index(&path).is_some() {
            self.switch_view(WorkspaceView::Editor, window, cx);
            self.activate_tab(&path, window, cx);
        } else if docs::is_markdown(&path)
            && self
                .session
                .open_documents
                .as_deref()
                .is_some_and(|docs| docs.iter().any(|doc| doc.path == path))
        {
            if self.view == WorkspaceView::Docs {
                self.open_doc(path, None, window, cx);
            } else {
                self.switch_view_to(WorkspaceView::Docs, Some((path, None)), window, cx);
            }
        }
        self.sync_standalone_title(window, cx);
    }

    fn open_standalone_batch(
        &mut self,
        mut paths: Vec<PathBuf>,
        drafts: &HashSet<PathBuf>,
        fragment: Option<String>,
        view: Option<WorkspaceView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for path in &mut paths {
            if drafts.contains(path) {
                *path = self.named_draft(path.clone(), window, cx);
            }
        }
        self.open_files_in_standalone(paths, fragment, view, window, cx);
    }

    pub(super) fn open_files_in_standalone(
        &mut self,
        paths: Vec<PathBuf>,
        mut fragment: Option<String>,
        view: Option<WorkspaceView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let all_markdown = paths.iter().all(|path| docs::is_markdown(path));
        let open_in_docs = match view {
            Some(WorkspaceView::Docs) => all_markdown,
            Some(WorkspaceView::Editor | WorkspaceView::Git) => false,
            None => {
                if paths.len() == 1 {
                    let target = &paths[0];
                    if docs::is_markdown(target) {
                        fragment.is_some()
                            || (self.view == WorkspaceView::Docs
                                && self.tabs.index(target).is_none())
                            || (self.tabs.paths().is_empty()
                                && self
                                    .store
                                    .standalone_session(target)
                                    .ok()
                                    .is_none_or(|s| s.view != Some(WorkspaceView::Editor)))
                    } else {
                        false
                    }
                } else {
                    self.view == WorkspaceView::Docs && self.tabs.paths().is_empty() && all_markdown
                }
            }
        };

        for path in &paths {
            if !untitled::is_untitled(path) {
                let _ = self.store.record_standalone_opened(path);
            }
        }

        if open_in_docs {
            let last = paths.last().cloned().unwrap();
            for path in paths {
                let frag = if path == last { fragment.take() } else { None };
                self.switch_view_to(WorkspaceView::Docs, Some((path.clone(), None)), window, cx);
                if self.view == WorkspaceView::Docs {
                    self.open_doc(path, frag, window, cx);
                }
            }
            self.sync_standalone_watcher(window, cx);
            self.sync_standalone_title(window, cx);
            app_coordinator::AppCoordinator::broadcast_recents_changed(cx);
            return;
        }

        if self.view != WorkspaceView::Editor {
            self.switch_view(WorkspaceView::Editor, window, cx);
        }
        let last = paths.last().cloned().unwrap();
        let previous = self.tabs.active().map(Path::to_owned);
        for path in &paths {
            if self.tabs.index(path).is_none() {
                if !untitled::is_untitled(path)
                    && let Ok(session) = self.store.standalone_session(path)
                {
                    if let Some(pos) = session.file_position {
                        self.session.files.entry(path.clone()).or_insert(pos);
                    }
                    if let Some(mode) = session.editor_preview {
                        self.session
                            .editor_previews
                            .entry(path.clone())
                            .or_insert(mode);
                    }
                    if let Some(wrap) = session.file_wrap {
                        self.session.file_wraps.entry(path.clone()).or_insert(wrap);
                    }
                }
                self.tabs.open_in_background(path.clone());
            }
        }
        let frag = if last == *paths.last().unwrap() {
            fragment
        } else {
            None
        };
        let position = frag.and_then(|fragment| {
            Self::fragment_source_position(docs::is_markdown(&last), fragment)
        });
        if self.tabs.index(&last).is_some() {
            self.tabs.open(last.clone(), false);
            if self.files.contains_key(&last) {
                self.select_loaded_file(
                    last,
                    FileOpen::Select {
                        preview: false,
                        position,
                    },
                    window,
                    cx,
                );
            } else {
                self.finish_tab_selection(previous.as_deref(), window, cx);
                self.request_file(
                    last,
                    FileOpen::Select {
                        preview: false,
                        position,
                    },
                    window,
                    cx,
                );
            }
        }
        self.sync_standalone_watcher(window, cx);
        self.sync_standalone_title(window, cx);
        app_coordinator::AppCoordinator::broadcast_recents_changed(cx);
    }

    pub(super) fn open_local_window(
        &mut self,
        path: PathBuf,
        fragment: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.standalone_state.standalone {
            if let Ok(resolved) = Self::resolve_standalone_path(&self.store, &path) {
                self.open_files_in_standalone(vec![resolved], fragment, None, window, cx);
            }
            return;
        }
        if let Err(error) = Self::open_standalone_files(
            self.store.clone(),
            self.config.clone(),
            vec![path],
            fragment,
            None,
            false,
            cx,
        ) {
            self.show_error(error, window, cx);
        }
    }

    pub fn prompt_and_open_local_files(
        preferred_window: Option<AnyWindowHandle>,
        force_standalone: bool,
        cx: &mut App,
    ) {
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(t!("workspace.open_local_file").into_owned().into()),
        });
        cx.spawn(async move |cx| {
            if let Ok(Ok(Some(paths))) = selection.await
                && !paths.is_empty()
            {
                let _ = cx.update(|cx| {
                    if cx.has_global::<app_coordinator::AppCoordinator>() {
                        if let Err(error) = app_coordinator::AppCoordinator::open_local_files(
                            paths,
                            preferred_window,
                            force_standalone,
                            None,
                            None,
                            false,
                            cx,
                        ) {
                            eprintln!("Could not open file: {error:#}");
                        }
                    } else if let Some(handle) = preferred_window {
                        _ = handle.update(cx, |root, window, cx| {
                            if let Ok(root) = root.downcast::<gpui_component::Root>()
                                && let Ok(ws) = root.read(cx).view().clone().downcast::<Self>()
                            {
                                ws.update(cx, |this, cx| {
                                    for path in paths {
                                        if force_standalone {
                                            this.open_local_window(path, None, window, cx);
                                        } else {
                                            this.open_chosen_local_file(path, window, cx);
                                        }
                                    }
                                });
                            }
                        });
                    }
                });
            }
        })
        .detach();
    }

    pub(super) fn choose_local_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.choose_local_file_mode(false, window, cx);
    }

    pub(super) fn choose_local_file_standalone(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.choose_local_file_mode(true, window, cx);
    }

    fn choose_local_file_mode(
        &mut self,
        force_standalone: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.repository_ui.menu_open = false;
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(t!("workspace.open_local_file").into_owned().into()),
        });
        let preferred = window.window_handle();
        let from_start = self.start_page_available();
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(result) = selection.await {
                _ = this.update_in(cx, |this, window, cx| match result {
                    Ok(Some(paths)) if from_start => {
                        let mode = if force_standalone {
                            StartFileOpen::Standalone
                        } else {
                            StartFileOpen::Local
                        };
                        this.open_start_files(paths, mode, window, cx);
                    }
                    Ok(Some(paths)) if !paths.is_empty() => {
                        if cx.has_global::<app_coordinator::AppCoordinator>() {
                            let ws = cx.weak_entity();
                            cx.defer(move |cx| {
                                if let Err(error) =
                                    app_coordinator::AppCoordinator::open_local_files(
                                        paths,
                                        Some(preferred),
                                        force_standalone,
                                        None,
                                        None,
                                        false,
                                        cx,
                                    )
                                {
                                    _ = preferred.update(cx, |_, window, cx| {
                                        _ = ws.update(cx, |this, cx| {
                                            this.show_error(error, window, cx)
                                        });
                                    });
                                }
                            });
                        } else {
                            for path in paths {
                                if force_standalone {
                                    this.open_local_window(path, None, window, cx);
                                } else {
                                    this.open_chosen_local_file(path, window, cx);
                                }
                            }
                        }
                    }
                    Ok(Some(_)) | Ok(None) => {}
                    Err(error) => this.show_error(error, window, cx),
                });
            }
        })
        .detach();
        cx.notify();
    }

    pub(super) fn open_chosen_local_file(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(repo) = &self.repository
            && let Ok(key) = repo.local_file_key(&path)
            && (!key.is_absolute() || self.tabs.index(&key).is_some())
        {
            self.switch_view(WorkspaceView::Editor, window, cx);
            if self.view == WorkspaceView::Editor {
                if self.tabs.index(&key).is_some() {
                    self.activate_tab(&key, window, cx);
                } else {
                    self.open_file(key, false, window, cx);
                }
            }
            return;
        }
        self.open_local_window(path, None, window, cx);
    }

    pub(super) fn standalone_active_path(&self) -> Option<&Path> {
        if self.view == WorkspaceView::Docs {
            self.session.document.as_deref()
        } else {
            self.tabs
                .active()
                .or_else(|| self.loading_file.as_ref().map(|(path, _)| path.as_path()))
        }
    }

    pub(super) fn standalone_window_title(&self) -> String {
        self.standalone_active_path()
            .map(|path| self.display_file_name(path))
            .unwrap_or_else(|| t!("menu.standalone_window").into_owned())
    }

    pub(super) fn sync_standalone_title(&self, window: &mut Window, cx: &mut App) {
        if !self.standalone_state.standalone {
            return;
        }
        let title = self.standalone_window_title();
        window.set_window_title(&title);
        app_coordinator::AppCoordinator::update_window_metadata(
            window.window_handle(),
            true,
            title,
            None,
            cx,
        );
    }

    pub(super) fn standalone_topbar(
        &self,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
    ) -> impl IntoElement {
        let path = self.standalone_active_path();
        let editing = self.view == WorkspaceView::Editor;
        let dirty = path.is_some_and(|path| self.tab_is_dirty(path));
        let show_tabs = editing && self.tabs.paths().len() > 1;
        let document_list_title = path.filter(|_| !editing && self.shows_document_list());
        let is_markdown_doc = path.is_some_and(|path| self.is_effective_markdown(path));
        let actions = titlebar_actions()
            // Keep Win32 hit testing from reaching the draggable title bar behind the buttons.
            .when(cfg!(target_os = "windows"), |actions| actions.occlude())
            .flex_shrink_0()
            .gap_2()
            .children(editing.then(|| self.editor_preview_button(cx)).flatten())
            .when(!editing, |bar| {
                bar.when_some(self.doc.as_ref(), |bar, doc| {
                    let reader = doc.read(cx);
                    let translation = self.document_translation_button(
                        cx.entity(),
                        TranslationView::Document,
                        &reader.path,
                        colors,
                    );
                    bar.child(reader.toolbar_actions(doc, translation, window, cx))
                })
            })
            .when(
                editing && (is_markdown_doc || self.session.document.is_some()),
                |bar| {
                    bar.child(
                        icon_button(
                            "standalone-read",
                            Icon::default().path("icons/book-open.svg"),
                            t!("docs.read_markdown"),
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            let document = this
                                .tabs
                                .active()
                                .filter(|path| {
                                    !untitled::is_untitled(path) && docs::is_markdown(path)
                                })
                                .map(|path| (path.to_owned(), None));
                            this.switch_view_to(WorkspaceView::Docs, document, window, cx);
                        })),
                    )
                },
            )
            .child(self.theme_button(cx, colors))
            .child(self.messages_button(cx, colors));
        let topbar = h_flex().w_full().min_w_0().gap_2().pl_1().pr_2();
        #[cfg(not(target_os = "macos"))]
        let topbar = topbar.child(self.titlebar_app_menu(cx, colors));
        TitleBar::new()
            .h(px(36.))
            .bg(colors.bg)
            .border_0()
            .on_close_window(cx.listener(|this, _, window, cx| {
                if this.request_window_close(window, cx) {
                    window.remove_window();
                }
            }))
            .child(
                topbar
                    .when(!show_tabs && document_list_title.is_none(), |bar| {
                        bar.when_some(path, |bar, path| {
                            bar.child(file_type_icon(
                                self.repository.as_deref(),
                                &self.config.file_associations,
                                path,
                                self.file_formats.get(path).copied(),
                                colors,
                                15.,
                            ))
                        })
                        .child(
                            div()
                                .id("standalone-file-title")
                                .debug_selector(|| "standalone-file-title".into())
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .child(
                                    path.map(|p| self.display_file_name(p))
                                        .unwrap_or_else(|| "Stroll".to_owned()),
                                ),
                        )
                        .when(dirty, |bar| {
                            bar.child(div().size(px(6.)).rounded_full().bg(colors.warning))
                        })
                    })
                    .when_some(document_list_title, |bar, path| {
                        bar.child(self.titlebar_document_list(path, cx, colors))
                            .child(div().flex_1().min_w_0())
                    })
                    .when(show_tabs, |bar| {
                        bar.h_full().pl_0().child(self.titlebar_tabs(cx, colors))
                    })
                    .child(actions),
            )
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[::core::prelude::v1::test]
fn standalone_markdown_keeps_the_editor_buffer_and_reads_saved_text() -> Result<()> {
    use gpui::{TestAppContext, TestDispatcher, VisualTestContext};
    use gpui_component::Root;

    let fixture = tempfile::tempdir()?;
    let path = fixture.path().canonicalize()?.join("notes.md");
    fs::write(&path, "# Original\n")?;
    let store = Arc::new(Store::new(fixture.path().join("state"))?);
    let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    app.update(gpui_component::init);
    app.update(|cx| {
        Workspace::open_standalone(
            store.clone(),
            config.clone(),
            path.clone(),
            Some("original".into()),
            cx,
        )
    })?;
    let handle = app.windows()[0];
    let workspace = app.update_window(handle, |root, _, cx| {
        root.downcast::<Root>()
            .unwrap()
            .read(cx)
            .view()
            .clone()
            .downcast::<Workspace>()
            .unwrap()
    })?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    visual.simulate_resize(size(px(530.), px(440.)));
    visual.run_until_parked();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            assert!(this.repository.is_none());
            assert!(this.doc.is_some());
            this.open_document_source(path.clone(), window, cx);
        });
    });
    visual.run_until_parked();
    let editor = visual.update(|window, cx| {
        let editor = workspace.read(cx).active_file().unwrap().editor.clone();
        editor.update(cx, |editor, cx| editor.select_all(window, cx));
        window.draw(cx).clear(cx);
        editor
    });
    let preview_menu = |visual: &mut VisualTestContext| {
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.debug_bounds("popup-menu-surface")
    };
    let button = visual.debug_bounds("editor-preview-icon-source").unwrap();
    assert!(preview_menu(&mut visual).is_none());
    visual.simulate_mouse_move(button.center(), None, Modifiers::none());
    let menu = preview_menu(&mut visual).expect("preview menu opens immediately in the title bar");
    assert!(menu.top() > button.bottom());
    let right_limit =
        visual.update(|window, _| gpui_base::Positioner::viewport_bounds(window, px(8.)).right());
    if button.left() + menu.size.width <= right_limit {
        assert_eq!(menu.left(), button.left());
    } else {
        assert_eq!(menu.right(), button.right());
    }
    visual.simulate_keystrokes("escape");
    assert!(preview_menu(&mut visual).is_none());

    visual.simulate_mouse_move(menu.center(), None, Modifiers::none());
    visual.simulate_mouse_move(button.center(), None, Modifiers::none());
    let menu = preview_menu(&mut visual).unwrap();
    visual.simulate_mouse_move(menu.center(), None, Modifiers::none());
    visual.simulate_click(menu.center(), Modifiers::none());
    assert!(preview_menu(&mut visual).is_none());
    assert!(visual.debug_bounds("editor-preview-split").is_some());
    visual.simulate_click(button.center(), Modifiers::none());
    assert!(preview_menu(&mut visual).is_none());
    assert!(visual.debug_bounds("editor-preview-icon-source").is_some());
    visual.update(|window, cx| assert!(editor.read(cx).focus_handle(cx).is_focused(window)));

    visual.simulate_input("# Edited");
    visual.simulate_keystrokes("enter");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            assert!(this.tab_is_dirty(&path));
            assert!(!this.request_window_close(window, cx));
            assert!(this.tab_bar.confirming_close);
            this.cancel_tab_close(window, cx);
            window.close_dialog(cx);

            this.switch_view(WorkspaceView::Docs, window, cx);
            let doc = this.doc.as_ref().unwrap();
            assert!(doc.update(cx, |doc, cx| doc.jump_to_fragment("original", cx)));
            assert!(!doc.update(cx, |doc, cx| doc.jump_to_fragment("edited", cx)));
            this.open_document_source(path.clone(), window, cx);
            assert_eq!(this.active_file().unwrap().editor, editor);
            this.save(&SaveFile, window, cx);
        });
    });
    visual.run_until_parked();
    assert_eq!(fs::read_to_string(&path)?, "# Edited\n");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            assert!(!this.tab_is_dirty(&path));
            this.switch_view(WorkspaceView::Docs, window, cx);
        });
    });
    visual.run_until_parked();
    visual.update(|_, cx| {
        let doc = workspace.read(cx).doc.clone().unwrap();
        assert!(doc.update(cx, |doc, cx| doc.jump_to_fragment("edited", cx)));
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        workspace.update(cx, |this, cx| {
            this.outline_visibility = Some(false);
            this.outline_width = px(235.);
            this.open_document_source(path.clone(), window, cx);
            this.active_file().unwrap().editor.update(cx, |editor, cx| {
                editor.set_selected_range(2..8, cx);
            });
        });
        window.draw(cx).clear(cx);
        assert!(workspace.update(cx, |this, cx| this.request_window_close(window, cx)));
        window.remove_window();
    });
    let saved: StandaloneSession = store.standalone_session(&path)?;
    assert!(saved.document_position.is_some());
    app.update(|cx| Workspace::open_standalone(store, config, path.clone(), None, cx))?;
    app.run_until_parked();
    let reopened = app.windows()[0];
    app.update_window(reopened, |root, _, cx| {
        let root = root.downcast::<Root>().unwrap();
        let workspace = root
            .read(cx)
            .view()
            .clone()
            .downcast::<Workspace>()
            .unwrap();
        let view = workspace.read(cx);
        assert_eq!(view.view, WorkspaceView::Editor);
        assert_eq!(view.outline_visibility, Some(false));
        assert_eq!(view.outline_width, px(235.));
        let editor = &view.active_file().unwrap().editor;
        assert_eq!(editor.read(cx).selected_range(), 2..8);
    })?;
    Ok(())
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[::core::prelude::v1::test]
fn standalone_text_opens_and_saves_without_a_repository() -> Result<()> {
    use gpui::{TestAppContext, TestDispatcher};
    use gpui_component::Root;

    let fixture = tempfile::tempdir()?;
    let path = fixture.path().canonicalize()?.join("notes.txt");
    fs::write(&path, "Original\r\n")?;
    let store = Arc::new(Store::new(fixture.path().join("state"))?);
    let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    app.update(gpui_component::init);
    app.update(|cx| {
        Workspace::open_standalone(store.clone(), config.clone(), path.clone(), None, cx)
    })?;
    let handle = app.windows()[0];
    app.update(|cx| {
        Workspace::open_standalone(store.clone(), config.clone(), path.clone(), None, cx)
    })?;
    assert_eq!(app.windows(), [handle]);
    app.run_until_parked();
    app.update(|cx| assert_eq!(cx.active_window(), Some(handle)));
    let workspace = app.update_window(handle, |root, window, cx| {
        assert_eq!(window.viewport_size(), size(px(1280.), px(850.)));
        let root = root.downcast::<Root>().unwrap();
        let workspace = root
            .read(cx)
            .view()
            .clone()
            .downcast::<Workspace>()
            .unwrap();
        let this = workspace.read(cx);
        assert!(this.repository.is_none());
        assert_eq!(this.view, WorkspaceView::Editor);
        let file = this.active_file().unwrap();
        assert_eq!(file.path, path);
        assert_eq!(file.editor.read(cx).text().to_string(), "Original\n");
        file.editor
            .clone()
            .update(cx, |editor, cx| editor.select_all(window, cx));
        window.draw(cx).clear(cx);
        workspace
    })?;
    app.simulate_input(handle, "Updated");
    app.simulate_keystrokes(handle, "enter");
    app.update_window(handle, |_, window, cx| {
        workspace.update(cx, |this, cx| this.save(&SaveFile, window, cx));
    })?;
    app.run_until_parked();
    assert_eq!(fs::read_to_string(&path)?, "Updated\r\n");
    app.update_window(handle, |_, window, cx| {
        workspace.update(cx, |this, cx| {
            assert!(this.active_file().unwrap().wrap);
            this.toggle_wrap(&ToggleWrap, window, cx);
            assert!(!this.active_file().unwrap().wrap);
        });
    })?;
    assert_eq!(store.standalone_session(&path)?.file_wrap, Some(false));

    let other = fixture
        .path()
        .join("other.txt")
        .canonicalize()
        .unwrap_or_else(|_| {
            let p = fixture.path().join("other.txt");
            fs::write(&p, "Other\n").unwrap();
            p.canonicalize().unwrap()
        });
    fs::write(&other, "Other\n")?;
    app.update_window(handle, |_, window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_local_window(other.clone(), None, window, cx);
            this.open_local_window(other.clone(), None, window, cx);
        });
    })?;
    app.run_until_parked();
    assert_eq!(app.windows().len(), 1);
    app.update_window(handle, |_, _, cx| {
        let this = workspace.read(cx);
        assert_eq!(this.tabs.paths(), &[path.clone(), other.clone()]);
        assert_eq!(this.tabs.active(), Some(other.as_path()));
    })?;
    app.update_window(handle, |_, window, cx| {
        workspace.update(cx, |this, cx| {
            assert!(this.request_window_close(window, cx));
            window.remove_window();
        });
    })?;
    app.update(|cx| Workspace::open_standalone(store.clone(), config, path.clone(), None, cx))?;
    app.run_until_parked();
    let reopened = app.windows()[0];
    assert_ne!(reopened, handle);
    app.update_window(reopened, |root, window, cx| {
        let root = root.downcast::<Root>().unwrap();
        let workspace = root
            .read(cx)
            .view()
            .clone()
            .downcast::<Workspace>()
            .unwrap();
        workspace.update(cx, |this, cx| {
            assert_eq!(this.active_file().unwrap().path, path);
            assert!(!this.active_file().unwrap().wrap);
            this.set_file_wrap(&path, None, window, cx);
            assert!(this.active_file().unwrap().wrap);
        });
    })?;
    assert_eq!(store.standalone_session(&path)?.file_wrap, None);
    Ok(())
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[::core::prelude::v1::test]
fn standalone_embedded_images_open_the_original_in_the_preview() -> Result<()> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use gpui::{TestAppContext, TestDispatcher, VisualTestContext};
    use image::{ImageFormat, Rgb, RgbImage};
    use std::io::Cursor;

    let fixture = tempfile::tempdir()?;
    let path = fixture.path().canonicalize()?.join("embedded.md");
    let mut png = Cursor::new(Vec::new());
    RgbImage::from_pixel(192, 128, Rgb([170, 30, 190])).write_to(&mut png, ImageFormat::Png)?;
    let uri = format!(
        "data:image/png;base64,{}",
        STANDARD.encode(png.into_inner())
    );
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    app.update(gpui_component::init);
    let store = Arc::new(Store::new(fixture.path().join("state"))?);
    let config = ConfigFile::load(Some(fixture.path().join("config.toml")));

    for source in [
        format!("![Example]({uri})\n"),
        format!("<img src=\"{uri}\" width=\"96\" height=\"64\" alt=\"Example\">\n"),
    ] {
        fs::write(&path, source)?;
        app.update(|cx| {
            Workspace::open_standalone(store.clone(), config.clone(), path.clone(), None, cx)
        })?;
        let handle = *app.windows().last().unwrap();
        let workspace = app.update_window(handle, |root, _, cx| {
            root.downcast::<gpui_component::Root>()
                .unwrap()
                .read(cx)
                .view()
                .clone()
                .downcast::<Workspace>()
                .unwrap()
        })?;
        let mut visual = VisualTestContext::from_window(handle, &app);
        visual.simulate_resize(size(px(530.), px(440.)));
        for _ in 0..3 {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        let image_center = visual.update(|window, _| {
            let image = window
                .painted_images()
                .first()
                .expect("the embedded image should be visible");
            image
                .bounds
                .intersect(&image.content_mask.bounds)
                .center()
                .map(|coordinate| px(coordinate.0 / window.scale_factor()))
        });
        visual.simulate_click(image_center, Default::default());
        visual.update(|_, cx| {
            let preview = workspace
                .read(cx)
                .image_ui
                .image_preview
                .as_ref()
                .expect("click should open the image preview");
            let ImageSource::Render(original) = preview.read(cx).image() else {
                panic!("expected the loaded embedded image");
            };
            assert_eq!(original.size(0).width, gpui::DevicePixels(192));
            assert_eq!(original.size(0).height, gpui::DevicePixels(128));
        });
        visual.simulate_keystrokes("escape");
        visual.update(|window, cx| {
            assert!(workspace.read(cx).image_ui.image_preview.is_none());
            window.remove_window();
        });
    }

    Ok(())
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[::core::prelude::v1::test]
fn standalone_editor_syncs_external_replacements_and_retains_draft_conflicts() -> Result<()> {
    use std::time::{Duration, Instant};

    use gpui::{TestAppContext, TestDispatcher, VisualTestContext};
    use gpui_component::Root;

    let fixture = tempfile::tempdir()?;
    let path = fixture.path().canonicalize()?.join("notes.txt");
    fs::write(&path, "Original\n")?;
    let store = Arc::new(Store::new(fixture.path().join("state"))?);
    let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    app.update(gpui_component::init);
    let open = |app: &mut TestAppContext| -> Result<_> {
        app.update(|cx| {
            Workspace::open_standalone(store.clone(), config.clone(), path.clone(), None, cx)
        })?;
        let handle = app.windows()[0];
        let workspace = app.update_window(handle, |root, _, cx| {
            root.downcast::<Root>()
                .unwrap()
                .read(cx)
                .view()
                .clone()
                .downcast::<Workspace>()
                .unwrap()
        })?;
        Ok((workspace, VisualTestContext::from_window(handle, app)))
    };
    let settle = |visual: &mut VisualTestContext,
                  workspace: &Entity<Workspace>,
                  ready: &dyn Fn(&Workspace, &App) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            visual.executor().advance_clock(Duration::from_millis(30));
            visual.run_until_parked();
            if visual.update(|window, cx| {
                window.draw(cx).clear(cx);
                ready(workspace.read(cx), cx)
            }) {
                break;
            }
            assert!(Instant::now() < deadline, "Timed out waiting for file sync");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let replace = |text: &str| -> Result<()> {
        let staged = path.with_extension("tmp");
        fs::write(&staged, text)?;
        fs::rename(staged, &path)?;
        Ok(())
    };
    let (workspace, mut visual) = open(&mut app)?;
    settle(&mut visual, &workspace, &|this, _| {
        this.repository_watch_active && this.active_file().is_some()
    });
    visual.simulate_keystrokes("end");
    replace("\u{feff}External edit\r\nOriginal\r\n")?;
    settle(&mut visual, &workspace, &|this, cx| {
        this.active_file().is_some_and(|file| {
            let editor = file.editor.read(cx);
            editor.text() == "External edit\nOriginal\n"
                && editor.cursor_position() == lsp_types::Position::new(1, 8)
        })
    });
    visual.simulate_input("!");
    let read = |visual: &mut VisualTestContext, workspace: &Entity<Workspace>| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .active_file()
                .unwrap()
                .editor
                .read(cx)
                .text()
                .clone()
        })
    };
    assert_eq!(read(&mut visual, &workspace), "External edit\nOriginal!\n");
    let replay = |visual: &mut VisualTestContext, undo| {
        visual.update(|window, cx| {
            if undo {
                window.dispatch_action(Box::new(gpui_component::input::Undo), cx);
            } else {
                window.dispatch_action(Box::new(gpui_component::input::Redo), cx);
            }
        });
        visual.run_until_parked();
    };
    replay(&mut visual, true);
    replay(&mut visual, true);
    assert_eq!(read(&mut visual, &workspace), "Original\n");
    replay(&mut visual, false);
    assert_eq!(read(&mut visual, &workspace), "External edit\nOriginal\n");
    visual.update(|window, cx| {
        window.dispatch_action(Box::new(gpui_component::input::MoveToStart), cx);
    });
    visual.simulate_input("Draft: ");
    replace("Different disk contents\n")?;
    let conflict = |this: &Workspace, cx: &App, expected: &str| {
        this.active_file()
            .is_some_and(|file| file.document.conflict && file.editor.read(cx).text() == expected)
    };
    settle(&mut visual, &workspace, &|this, cx| {
        conflict(this, cx, "Draft: External edit\nOriginal\n")
    });
    visual.simulate_keystrokes("end");
    visual.simulate_input(" more");
    assert_eq!(
        read(&mut visual, &workspace),
        "Draft: External edit more\nOriginal\n"
    );
    assert_eq!(fs::read_to_string(&path)?, "Different disk contents\n");
    visual.update(|window, cx| {
        workspace
            .update(cx, |this, cx| this.flush_drafts(cx))
            .unwrap();
        window.remove_window()
    });

    let (workspace, mut visual) = open(&mut app)?;
    let recovered =
        |this: &Workspace, cx: &App| conflict(this, cx, "Draft: External edit more\nOriginal\n");
    settle(&mut visual, &workspace, &|this, cx| {
        this.repository_watch_active && recovered(this, cx)
    });
    let revision = visual.update(|_, cx| workspace.read(cx).active_file().unwrap().sync_revision);
    replace("Different disk contents\n")?;
    settle(&mut visual, &workspace, &|this, _| {
        this.active_file()
            .is_some_and(|file| file.sync_revision > revision)
    });
    visual.run_until_parked();
    assert!(visual.update(|_, cx| recovered(workspace.read(cx), cx)));
    replay(&mut visual, true);
    assert_eq!(
        read(&mut visual, &workspace),
        "Draft: External edit\nOriginal\n"
    );
    replay(&mut visual, true);
    settle(&mut visual, &workspace, &|this, cx| {
        this.active_file().is_some_and(|file| {
            !file.document.conflict && file.editor.read(cx).text() == "Different disk contents\n"
        })
    });
    Ok(())
}

#[::core::prelude::v1::test]
fn untitled_tabs_number_sequentially_default_to_plain_text_and_save_as_file() -> Result<()> {
    use gpui::{TestAppContext, TestDispatcher};
    use gpui_component::Root;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let store = Arc::new(Store::new(root.join("state"))?);
    let config = ConfigFile::load(Some(root.join("config.toml")));
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    app.update(|cx| {
        gpui_component::init(cx);
        app_coordinator::AppCoordinator::init(store.clone(), config.clone(), cx);
        app_menu::init(cx);
    });

    let first_handle =
        app.update(|cx| app_coordinator::AppCoordinator::open_new_file(false, cx))?;
    let second_handle =
        app.update(|cx| app_coordinator::AppCoordinator::open_new_file(false, cx))?;
    assert_eq!(first_handle, second_handle);
    app.run_until_parked();

    let workspace = app.update_window(first_handle, |root_view, window, cx| {
        let root_view = root_view.downcast::<Root>().unwrap();
        let workspace = root_view
            .read(cx)
            .view()
            .clone()
            .downcast::<Workspace>()
            .unwrap();
        window.draw(cx).clear(cx);
        workspace
    })?;

    let (first_path, second_path) = app.update(|cx| {
        let ws = workspace.read(cx);
        assert!(ws.standalone_state.standalone);
        let paths = ws.tabs.paths().to_vec();
        assert_eq!(paths.len(), 2);
        assert!(untitled::is_untitled(&paths[0]));
        assert!(untitled::is_untitled(&paths[1]));
        assert_eq!(ws.tab_labels(), vec!["Untitled", "Untitled 2"]);
        let first_file = &ws.files[&paths[0]];
        let second_file = &ws.files[&paths[1]];
        assert!(!ws.tab_is_dirty(&paths[0]) && !ws.tab_needs_attention(&paths[0]));
        assert!(!ws.tab_is_dirty(&paths[1]) && !ws.tab_needs_attention(&paths[1]));
        assert_eq!(ws.effective_language_display(first_file), "Plain Text");
        assert_eq!(ws.effective_language_display(second_file), "Plain Text");
        (paths[0].clone(), paths[1].clone())
    });

    let saved_dest = root.join("saved-note.md");
    app.update_window(first_handle, |_, window, cx| {
        workspace.update(cx, |this, cx| {
            this.activate_tab(&first_path, window, cx);
            this.files[&first_path]
                .editor
                .clone()
                .update(cx, |editor, cx| {
                    editor.insert("# Saved Heading\n", window, cx);
                });
            this.save_untitled(first_path.clone(), saved_dest.clone(), false, window, cx);
        });
    })?;
    app.run_until_parked();

    assert_eq!(fs::read_to_string(&saved_dest)?, "# Saved Heading\n");
    app.update(|cx| {
        let ws = workspace.read(cx);
        assert_eq!(ws.tabs.paths(), &[saved_dest.clone(), second_path.clone()]);
        assert_eq!(ws.tab_labels(), vec!["saved-note.md", "Untitled 2"]);
        assert_eq!(ws.display_file_name(&second_path), "Untitled 2");
        assert_eq!(
            ws.effective_language_display(&ws.files[&saved_dest]),
            "markdown"
        );
    });
    Ok(())
}

#[::core::prelude::v1::test]
fn app_coordinator_routes_files_by_active_repository_and_shared_standalone_window() -> Result<()> {
    use gpui::{TestAppContext, TestDispatcher};
    use gpui_component::Root;
    use std::process::Command;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let repo_root = root.join("repo");
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&repo_root)
            .status()?
            .success()
    );
    let repo_file = repo_root.join("lib.rs");
    fs::write(&repo_file, "fn main() {}\n")?;
    let ext_a = root.join("alpha.txt");
    let ext_b = root.join("beta.txt");
    fs::write(&ext_a, "alpha\n")?;
    fs::write(&ext_b, "beta\n")?;

    let store = Arc::new(Store::new(root.join("state"))?);
    let config = ConfigFile::load(Some(root.join("config.toml")));
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    app.update(|cx| {
        gpui_component::init(cx);
        app_coordinator::AppCoordinator::init(store.clone(), config.clone(), cx);
        app_menu::init(cx);
    });

    let repo_handle = app.update(|cx| {
        app_coordinator::AppCoordinator::open_repository_window(
            Some(crate::repository::Location {
                root: repo_root.clone(),
                file: None,
            }),
            Some(WorkspaceView::Editor),
            false,
            false,
            cx,
        )
    })?;
    app.run_until_parked();

    let handles_a = app.update(|cx| {
        app_coordinator::AppCoordinator::open_local_files(
            vec![repo_file.clone(), ext_a.clone()],
            Some(repo_handle),
            false,
            None,
            None,
            false,
            cx,
        )
    })?;
    app.run_until_parked();
    assert_eq!(handles_a.len(), 2);
    assert_eq!(handles_a[0], repo_handle);
    let standalone_handle = handles_a[1];
    assert_ne!(standalone_handle, repo_handle);

    let handles_b = app.update(|cx| {
        app_coordinator::AppCoordinator::open_local_files(
            vec![ext_b.clone()],
            Some(repo_handle),
            false,
            None,
            None,
            false,
            cx,
        )
    })?;
    app.run_until_parked();
    assert_eq!(handles_b, vec![standalone_handle]);

    app.update_window(repo_handle, |root_view, _, cx| {
        let root_view = root_view.downcast::<Root>().unwrap();
        let ws = root_view
            .read(cx)
            .view()
            .clone()
            .downcast::<Workspace>()
            .unwrap();
        let ws = ws.read(cx);
        assert!(!ws.standalone_state.standalone);
        assert_eq!(ws.tabs.paths(), &[PathBuf::from("lib.rs")]);
    })?;

    app.update_window(standalone_handle, |root_view, _, cx| {
        let root_view = root_view.downcast::<Root>().unwrap();
        let ws = root_view
            .read(cx)
            .view()
            .clone()
            .downcast::<Workspace>()
            .unwrap();
        let ws = ws.read(cx);
        assert!(ws.standalone_state.standalone);
        assert_eq!(ws.tabs.paths(), &[ext_a.clone(), ext_b.clone()]);
    })?;
    Ok(())
}

#[::core::prelude::v1::test]
fn standalone_topbar_shows_platform_menu_controls() -> Result<()> {
    use gpui::{TestAppContext, TestDispatcher, VisualTestContext};

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let note = root.join("note.txt");
    fs::write(&note, "hello standalone\n")?;
    let store = Arc::new(Store::new(root.join("state"))?);
    let config = ConfigFile::load(Some(root.join("config.toml")));
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    app.update(|cx| {
        gpui_component::init(cx);
        app_coordinator::AppCoordinator::init(store.clone(), config.clone(), cx);
        app_menu::init(cx);
    });
    let handle = app.update(|cx| {
        app_coordinator::AppCoordinator::open_local_files(
            vec![note],
            None,
            true,
            Some(WorkspaceView::Editor),
            None,
            false,
            cx,
        )
    })?[0];
    app.run_until_parked();
    let _ = app.update_window(handle, |_, window, cx| {
        window.simulate_next_frame(cx);
        window.draw(cx).clear(cx);
    });

    let mut visual = VisualTestContext::from_window(handle, &app);
    assert!(visual.debug_bounds("standalone-find").is_none());
    assert!(visual.debug_bounds("standalone-save").is_none());
    assert!(visual.debug_bounds("standalone-file-title").is_some());
    let bell = visual
        .debug_bounds("open-messages")
        .expect("open-messages must appear in standalone topbar");
    visual.update(|window, cx| {
        toast::info(window, cx, "Standalone notice");
        window.simulate_next_frame(cx);
        window.draw(cx).clear(cx);
    });
    assert!(visual.debug_bounds("messages-unread-dot").is_some());
    visual.simulate_click(bell.center(), Modifiers::none());
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.simulate_next_frame(cx);
        window.draw(cx).clear(cx);
    });
    assert!(visual.debug_bounds("messages-unread-dot").is_none());
    visual.simulate_click(bell.center(), Modifiers::none());
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.simulate_next_frame(cx);
        window.draw(cx).clear(cx);
    });

    #[cfg(target_os = "macos")]
    assert!(visual.debug_bounds("app-menu-trigger").is_none());

    #[cfg(not(target_os = "macos"))]
    {
        let trigger = visual
            .debug_bounds("app-menu-trigger")
            .expect("app-menu-trigger must appear in standalone topbar");
        visual.simulate_click(trigger.center(), Modifiers::none());
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        assert!(visual.debug_bounds("app-menu-trigger").is_none());
        let file_item = visual.debug_bounds("app-menu-item:0").unwrap();
        assert!(file_item.contains(&trigger.center()));
        assert!(visual.debug_bounds("standalone-file-title").is_some());
        assert!(visual.debug_bounds("popup-menu-surface").is_some());
        visual.simulate_click(file_item.center(), Modifiers::none());
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        assert_eq!(visual.debug_bounds("app-menu-trigger"), Some(trigger));
        assert!(visual.debug_bounds("popup-menu-surface").is_none());
    }
    Ok(())
}

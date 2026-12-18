use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Result;
use gpui::*;
use gpui_component::Root;
use rust_i18n::t;

use crate::{
    config::ConfigFile,
    instance::{LaunchRequest, WaitToken},
    locale::text,
    paths,
    repository::{AppSession, Location, SavedWindow, Store, canonical_local_file, repository_root},
};

use super::{
    RepositoryOpen, Workspace, WorkspaceView, app_menu, repository_window_bounds,
    settings::SettingsPage, settings::SettingsWindow, untitled,
};

pub(super) struct ManagedWindow {
    pub id: u64,
    pub handle: AnyWindowHandle,
    pub workspace: WeakEntity<Workspace>,
    pub standalone: bool,
    pub title: String,
    pub repo_root: Option<PathBuf>,
    pub last_active_seq: u64,
    waiters: Vec<WaitToken>,
}

pub struct AppCoordinator {
    store: Arc<Store>,
    config: ConfigFile,
    windows: Vec<ManagedWindow>,
    active_window: Option<AnyWindowHandle>,
    next_window_id: u64,
    next_active_seq: u64,
    pub(super) settings: Option<SettingsWindow>,
    quitting: bool,
    suppress_auto_quit: bool,
}

impl Global for AppCoordinator {}

impl AppCoordinator {
    pub fn init(store: Arc<Store>, config: ConfigFile, cx: &mut App) {
        if cx.has_global::<Self>() {
            return;
        }
        let config = super::config_watch::ensure_watched(config, cx);
        super::shortcuts::initialize(&config, cx);
        super::clipboard_images::init(cx);
        super::agent_panel::AgentRuntime::ensure(cx);
        cx.set_global(Self {
            store,
            config,
            windows: Vec::new(),
            active_window: None,
            next_window_id: 1,
            next_active_seq: 1,
            settings: None,
            quitting: false,
            suppress_auto_quit: false,
        });
    }

    pub fn store(cx: &App) -> Option<Arc<Store>> {
        cx.try_global::<Self>().map(|state| state.store.clone())
    }

    pub fn config(cx: &App) -> Option<ConfigFile> {
        cx.try_global::<Self>().map(|state| {
            cx.try_global::<super::config_watch::ConfigSources>()
                .and_then(|sources| sources.latest(&state.config))
                .unwrap_or(&state.config)
                .clone()
        })
    }

    pub fn should_quit_on_windows_closed(cx: &App) -> bool {
        if cfg!(target_os = "macos") {
            return false;
        }
        let suppressed = cx
            .try_global::<Self>()
            .is_some_and(|state| state.suppress_auto_quit);
        !suppressed && cx.windows().is_empty()
    }

    pub(super) fn register_window(
        handle: AnyWindowHandle,
        workspace: WeakEntity<Workspace>,
        standalone: bool,
        title: String,
        cx: &mut App,
    ) {
        let Some(mut state) = cx.try_global::<Self>().map(|_| ()) else {
            return;
        };
        let _ = &mut state;
        cx.update_global::<Self, _>(|this, _| {
            this.active_window = Some(handle);
            if this.windows.iter().any(|item| item.handle == handle) {
                return;
            }
            let id = this.next_window_id;
            this.next_window_id += 1;
            let seq = this.next_active_seq;
            this.next_active_seq += 1;
            this.windows.push(ManagedWindow {
                id,
                handle,
                workspace,
                standalone,
                title,
                repo_root: None,
                last_active_seq: seq,
                waiters: Vec::new(),
            });
        });
        app_menu::sync_app_menus(cx);
    }

    pub fn unregister_window_by_id(id: WindowId, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let mut changed = false;
        let mut detached_workspaces = Vec::new();
        cx.update_global::<Self, _>(|this, _| {
            let before = this.windows.len();
            detached_workspaces = this
                .windows
                .iter()
                .filter(|item| item.handle.window_id() == id)
                .map(|item| item.workspace.entity_id())
                .collect();
            this.windows.retain(|item| item.handle.window_id() != id);
            changed = this.windows.len() != before;
            if this
                .active_window
                .is_some_and(|active| active.window_id() == id)
            {
                this.active_window = None;
            }
            if this
                .settings
                .as_ref()
                .is_some_and(|settings| settings.handle.window_id() == id)
            {
                this.settings = None;
            }
        });
        for ws_id in detached_workspaces {
            super::language_service::LspRegistry::detach_workspace_in_app(ws_id, cx);
        }
        if changed {
            app_menu::sync_app_menus(cx);
        }
    }

    pub fn unregister_window(handle: AnyWindowHandle, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let mut changed = false;
        let mut detached_workspaces = Vec::new();
        cx.update_global::<Self, _>(|this, _| {
            let before = this.windows.len();
            detached_workspaces = this
                .windows
                .iter()
                .filter(|item| item.handle == handle)
                .map(|item| item.workspace.entity_id())
                .collect();
            this.windows.retain(|item| item.handle != handle);
            changed = this.windows.len() != before;
            if this.active_window == Some(handle) {
                this.active_window = None;
            }
            if this
                .settings
                .as_ref()
                .is_some_and(|settings| settings.handle == handle)
            {
                this.settings = None;
            }
        });
        for ws_id in detached_workspaces {
            super::language_service::LspRegistry::detach_workspace_in_app(ws_id, cx);
        }
        if changed {
            app_menu::sync_app_menus(cx);
        }
    }

    pub(super) fn mark_active(handle: AnyWindowHandle, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        cx.update_global::<Self, _>(|this, _| {
            this.active_window = Some(handle);
            let seq = this.next_active_seq;
            this.next_active_seq += 1;
            if let Some(window) = this.windows.iter_mut().find(|item| item.handle == handle) {
                window.last_active_seq = seq;
            }
        });
        app_menu::sync_app_menus(cx);
    }

    pub(super) fn mark_inactive(handle: AnyWindowHandle, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let mut changed = false;
        cx.update_global::<Self, _>(|this, _| {
            if this.active_window == Some(handle) {
                this.active_window = None;
                changed = true;
            }
        });
        if changed {
            app_menu::sync_app_menus(cx);
        }
    }

    pub(super) fn update_window_metadata(
        handle: AnyWindowHandle,
        standalone: bool,
        title: String,
        repo_root: Option<PathBuf>,
        cx: &mut App,
    ) {
        if !cx.has_global::<Self>() {
            return;
        }
        let mut changed = false;
        cx.update_global::<Self, _>(|this, _| {
            if let Some(window) = this.windows.iter_mut().find(|item| item.handle == handle)
                && (window.standalone != standalone
                    || window.title != title
                    || window.repo_root != repo_root)
            {
                window.standalone = standalone;
                window.title = title;
                window.repo_root = repo_root;
                changed = true;
            }
        });
        if changed {
            app_menu::sync_app_menus(cx);
        }
    }

    pub(super) fn attach_wait_token(handle: AnyWindowHandle, token: WaitToken, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        cx.update_global::<Self, _>(|this, _| {
            if let Some(window) = this.windows.iter_mut().find(|item| item.handle == handle) {
                window.waiters.push(token);
            }
        });
    }

    pub(super) fn replace_workspace(window: &Window, workspace: &Entity<Workspace>, cx: &mut App) {
        if cx.has_global::<Self>() {
            let handle = window.window_handle();
            let next_id = workspace.entity_id();
            let replaced = cx.update_global::<Self, _>(|this, _| {
                if let Some(item) = this.windows.iter_mut().find(|item| item.handle == handle) {
                    let prev_id = item.workspace.entity_id();
                    item.workspace = workspace.downgrade();
                    (prev_id != next_id).then_some(prev_id)
                } else {
                    None
                }
            });
            if let Some(old_id) = replaced {
                super::language_service::LspRegistry::detach_workspace_in_app(old_id, cx);
            }
        }
    }

    pub(super) fn dismiss_start_window(window: &mut Window, target: AnyWindowHandle, cx: &mut App) {
        let source = window.window_handle();
        if cx.has_global::<Self>() {
            cx.update_global::<Self, _>(|this, _| {
                let Some(destination) = this.windows.iter().position(|item| item.handle == target)
                else {
                    return;
                };
                if let Some(origin) = this.windows.iter().position(|item| item.handle == source) {
                    let waiters = std::mem::take(&mut this.windows[origin].waiters);
                    this.windows[destination].waiters.extend(waiters);
                }
            });
        }
        window.remove_window();
        Self::unregister_window(source, cx);
        cx.activate(true);
    }

    pub(super) fn managed_windows(cx: &App) -> Vec<(u64, AnyWindowHandle, bool, String, bool)> {
        let Some(this) = cx.try_global::<Self>() else {
            return Vec::new();
        };
        let active = this.active_window;
        this.windows
            .iter()
            .filter(|item| item.workspace.upgrade().is_some())
            .map(|item| {
                (
                    item.id,
                    item.handle,
                    item.standalone,
                    item.title.clone(),
                    active == Some(item.handle),
                )
            })
            .collect()
    }

    pub(super) fn active_workspace_and_window(
        cx: &App,
    ) -> Option<(AnyWindowHandle, Entity<Workspace>)> {
        let this = cx.try_global::<Self>()?;
        let active = this.active_window;
        if let Some(active) = active
            && let Some(item) = this.windows.iter().find(|item| item.handle == active)
            && let Some(workspace) = item.workspace.upgrade()
        {
            return Some((item.handle, workspace));
        }
        this.windows
            .iter()
            .filter_map(|item| {
                item.workspace
                    .upgrade()
                    .map(|ws| (item.last_active_seq, item.handle, ws))
            })
            .max_by_key(|(seq, _, _)| *seq)
            .map(|(_, handle, ws)| (handle, ws))
    }

    pub(super) fn windows_by_recency(cx: &App) -> Vec<(AnyWindowHandle, Entity<Workspace>)> {
        let Some(this) = cx.try_global::<Self>() else {
            return Vec::new();
        };
        let active = this.active_window;
        let mut list: Vec<_> = this
            .windows
            .iter()
            .filter_map(|item| {
                item.workspace.upgrade().map(|ws| {
                    (
                        active == Some(item.handle),
                        item.last_active_seq,
                        item.handle,
                        ws,
                    )
                })
            })
            .collect();
        list.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| right.1.cmp(&left.1)));
        list.into_iter()
            .map(|(_, _, handle, ws)| (handle, ws))
            .collect()
    }

    pub(super) fn focus_window(id: u64, cx: &mut App) {
        let Some(handle) = cx.try_global::<Self>().and_then(|this| {
            this.windows
                .iter()
                .find(|item| item.id == id)
                .map(|w| w.handle)
        }) else {
            return;
        };
        _ = handle.update(cx, |_, window, _| window.activate_window());
        cx.activate(true);
    }

    pub(super) fn find_repository_window(
        target_root: &Path,
        cx: &App,
    ) -> Option<(AnyWindowHandle, Entity<Workspace>)> {
        let state = cx.try_global::<Self>()?;
        let normalized = normalize_repo_path(target_root);
        let active = state.active_window;
        let mut matches: Vec<_> = state
            .windows
            .iter()
            .filter(|item| !item.standalone)
            .filter_map(|item| {
                let root = item.repo_root.as_deref()?;
                if root == target_root || normalize_repo_path(root) == normalized {
                    let ws = item.workspace.upgrade()?;
                    Some((
                        active == Some(item.handle),
                        item.last_active_seq,
                        item.handle,
                        ws,
                    ))
                } else {
                    None
                }
            })
            .collect();
        matches.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| right.1.cmp(&left.1)));
        matches.into_iter().next().map(|(_, _, h, ws)| (h, ws))
    }

    pub(super) fn is_repository_open_elsewhere(
        target_root: &Path,
        exclude_entity: EntityId,
        cx: &App,
    ) -> bool {
        let Some(state) = cx.try_global::<Self>() else {
            return false;
        };
        let normalized = normalize_repo_path(target_root);
        state.windows.iter().any(|item| {
            !item.standalone
                && item.workspace.entity_id() != exclude_entity
                && item.workspace.upgrade().is_some()
                && item.repo_root.as_deref().is_some_and(|root| {
                    root == target_root || normalize_repo_path(root) == normalized
                })
        })
    }

    pub(super) fn find_standalone_window(cx: &App) -> Option<AnyWindowHandle> {
        let state = cx.try_global::<Self>()?;
        let active = state.active_window;
        state
            .windows
            .iter()
            .filter(|item| item.standalone && item.workspace.upgrade().is_some())
            .max_by_key(|item| (active == Some(item.handle), item.last_active_seq))
            .map(|item| item.handle)
    }

    pub fn open_repository_window(
        location: Option<Location>,
        view: Option<WorkspaceView>,
        new_window: bool,
        reuse_window: bool,
        cx: &mut App,
    ) -> Result<AnyWindowHandle> {
        Self::open_repository_window_with_directory(
            location,
            None,
            RepositoryOpen::Direct,
            view,
            new_window,
            reuse_window,
            cx,
        )
    }

    fn open_repository_window_with_directory(
        location: Option<Location>,
        directory: Option<PathBuf>,
        open: RepositoryOpen,
        view: Option<WorkspaceView>,
        new_window: bool,
        reuse_window: bool,
        cx: &mut App,
    ) -> Result<AnyWindowHandle> {
        let (store, config) = {
            let state = cx
                .try_global::<Self>()
                .ok_or_else(|| anyhow::anyhow!("AppCoordinator not initialized"))?;
            (state.store.clone(), state.config.clone())
        };

        if let Some(loc) = location {
            if !new_window
                && let Some((handle, workspace)) = Self::find_repository_window(&loc.root, cx)
            {
                let file = loc.file.clone();
                handle.update(cx, |_, window, cx| {
                    window.activate_window();
                    workspace.update(cx, |this, cx| {
                        if open == RepositoryOpen::Cli
                            && let (Some(repo), Some(path)) = (&this.repository, &file)
                            && let Some(destination) = this.cli_repository_draft(repo, path)?
                        {
                            this.switch_view(WorkspaceView::Editor, window, cx);
                            let key = this.named_draft(destination, window, cx);
                            this.open_file(key, false, window, cx);
                            return Ok(());
                        }
                        this.open_location_in_current_repository(file, directory, view, window, cx);
                        Ok::<_, anyhow::Error>(())
                    })
                })??;
                cx.activate(true);
                return Ok(handle);
            }

            let target_reusable = if reuse_window {
                Self::windows_by_recency(cx).into_iter().find(|(_, ws)| {
                    let ws = ws.read(cx);
                    !ws.standalone_state.standalone
                        && !ws.tab_bar.confirming_close
                        && ws.repository_ui.opening.is_none()
                })
            } else if !new_window {
                Self::windows_by_recency(cx).into_iter().find(|(_, ws)| {
                    let ws = ws.read(cx);
                    !ws.standalone_state.standalone
                        && ws.repository.is_none()
                        && ws.repository_ui.opening.is_none()
                        && !ws.tab_bar.confirming_close
                })
            } else {
                None
            };

            if let Some((handle, workspace)) = target_reusable {
                _ = handle.update(cx, |_, window, cx| {
                    window.activate_window();
                    workspace.update(cx, |this, cx| {
                        if let Some(view) = view {
                            this.window_session.startup_view = Some(view);
                        }
                        this.open_repository_at_directory(loc, directory, open, window, cx);
                    });
                });
                cx.activate(true);
                return Ok(handle);
            }

            return Self::spawn_repository_window(
                store,
                config,
                Some((loc, open)),
                directory,
                view,
                false,
                cx,
            );
        }

        if !new_window && let Some((handle, _)) = Self::active_workspace_and_window(cx) {
            _ = handle.update(cx, |_, window, _| window.activate_window());
            cx.activate(true);
            return Ok(handle);
        }

        Self::spawn_repository_window(store, config, None, None, view, !new_window, cx)
    }

    fn spawn_repository_window(
        store: Arc<Store>,
        config: ConfigFile,
        requested: Option<(Location, RepositoryOpen)>,
        directory: Option<PathBuf>,
        view: Option<WorkspaceView>,
        restore_if_empty: bool,
        cx: &mut App,
    ) -> Result<AnyWindowHandle> {
        let mut options = Workspace::window_options(&config);
        if let Some(titlebar) = options.titlebar.as_mut() {
            titlebar.title = Some("Stroll".into());
        }
        options.app_id = Some("io.stroll.Stroll".to_owned());
        options.window_decorations = Some(WindowDecorations::Client);
        options.window_background = WindowBackgroundAppearance::Transparent;
        options.window_min_size = Some(size(px(740.), px(480.)));
        options.window_bounds = Some(repository_window_bounds(
            &store,
            size(px(740.), px(480.)),
            cx,
        ));
        let mut workspace_entity = None;
        let handle = cx.open_window(options, |window, cx| {
            let ws = cx.new(|cx| Workspace::with_startup_view(store, config, view, window, cx));
            workspace_entity = Some(ws.clone());
            let weak = ws.downgrade();
            window.on_window_should_close(cx, move |window, cx| {
                weak.update(cx, |workspace, cx| {
                    workspace.request_window_close(window, cx)
                })
                .unwrap_or(true)
            });
            ws.update(cx, |workspace, cx| {
                if let Some((location, open)) = requested {
                    workspace.open_repository_at_directory(location, directory, open, window, cx);
                } else if restore_if_empty {
                    workspace.restore_repository(window, cx);
                } else {
                    workspace.show_repository_start(window, cx);
                }
            });
            cx.new(|cx| Root::new(ws, window, cx))
        })?;
        if let Some(ws) = workspace_entity {
            Self::register_window(
                handle.into(),
                ws.downgrade(),
                false,
                "Stroll".to_owned(),
                cx,
            );
        }
        handle.update(cx, |_, window, _| window.activate_window())?;
        cx.activate(true);
        Ok(handle.into())
    }
}

/// Options for opening local file paths across repository and standalone windows.
struct LocalFileOpenOptions {
    preferred_window: Option<AnyWindowHandle>,
    force_standalone: bool,
    view: Option<WorkspaceView>,
    fragment: Option<String>,
    new_window: bool,
    cli: bool,
}

impl AppCoordinator {
    pub fn open_local_files(
        paths: Vec<PathBuf>,
        preferred_window: Option<AnyWindowHandle>,
        force_standalone: bool,
        view: Option<WorkspaceView>,
        fragment: Option<String>,
        new_window: bool,
        cx: &mut App,
    ) -> Result<Vec<AnyWindowHandle>> {
        Self::open_local_files_inner(
            paths,
            LocalFileOpenOptions {
                preferred_window,
                force_standalone,
                view,
                fragment,
                new_window,
                cli: false,
            },
            cx,
        )
    }

    fn open_local_files_inner(
        paths: Vec<PathBuf>,
        options: LocalFileOpenOptions,
        cx: &mut App,
    ) -> Result<Vec<AnyWindowHandle>> {
        let LocalFileOpenOptions {
            preferred_window,
            force_standalone,
            view,
            fragment,
            new_window,
            cli,
        } = options;
        let (store, config) = {
            let state = cx
                .try_global::<Self>()
                .ok_or_else(|| anyhow::anyhow!("AppCoordinator not initialized"))?;
            (state.store.clone(), state.config.clone())
        };

        let mut drafts = HashSet::new();
        let paths = paths
            .iter()
            .map(|path| {
                if cli && let Some(target) = untitled::new_local_destination(path)? {
                    if store.editor_draft(None, path)?.is_some() {
                        return Ok(path.clone());
                    }
                    if store.editor_draft(None, &target)?.is_none() {
                        drafts.insert(target.clone());
                    }
                    return Ok(target);
                }
                Workspace::resolve_standalone_path(&store, path)
            })
            .collect::<Result<_>>()?;
        let (mut handles, standalone_paths) = if force_standalone || new_window {
            (Vec::new(), paths)
        } else {
            Self::open_files_in_repositories(paths, &drafts, preferred_window, None, view, cx)
        };

        if !standalone_paths.is_empty() {
            let handle = Workspace::open_resolved_standalone_files(
                store,
                config,
                standalone_paths,
                super::standalone::StandaloneOpenOptions {
                    drafts: &drafts,
                    fragment,
                    view,
                    new_window,
                },
                cx,
            )?;
            handles.push(handle);
        }

        cx.activate(true);
        Ok(handles)
    }

    pub(super) fn open_files_in_repositories(
        paths: Vec<PathBuf>,
        drafts: &HashSet<PathBuf>,
        preferred_window: Option<AnyWindowHandle>,
        excluded_window: Option<AnyWindowHandle>,
        view: Option<WorkspaceView>,
        cx: &mut App,
    ) -> (Vec<AnyWindowHandle>, Vec<PathBuf>) {
        let mut repo_candidates = Self::windows_by_recency(cx)
            .into_iter()
            .filter(|(handle, _)| Some(*handle) != excluded_window)
            .filter(|(_, ws)| {
                let ws = ws.read(cx);
                !ws.standalone_state.standalone
                    && ws.repository.is_some()
                    && !ws.tab_bar.confirming_close
                    && ws.repository_ui.opening.is_none()
            })
            .collect::<Vec<_>>();
        if let Some(preferred) = preferred_window
            && let Some(pos) = repo_candidates.iter().position(|(h, _)| *h == preferred)
        {
            let item = repo_candidates.remove(pos);
            repo_candidates.insert(0, item);
        }

        let mut handles = Vec::new();
        let mut standalone_paths = Vec::new();
        for path in paths {
            let draft = drafts.contains(&path);
            let route = repo_candidates.iter().find_map(|(handle, workspace)| {
                let workspace_state = workspace.read(cx);
                let repo = workspace_state.repository.as_ref()?;
                if draft {
                    if repo.ssh.is_some() {
                        return None;
                    }
                    let relative = path.strip_prefix(&repo.root).ok()?;
                    return Some(if workspace_state.store.has_draft(repo, relative) {
                        (*handle, workspace, relative.to_owned(), false)
                    } else {
                        (*handle, workspace, path.clone(), true)
                    });
                }
                let key = repo.local_file_key(&path).ok()?;
                (!key.is_absolute()).then_some((*handle, workspace, key, false))
            });
            if let Some((handle, workspace, key, draft)) = route
                && handle
                    .update(cx, |_, window, cx| {
                        window.activate_window();
                        workspace.update(cx, |this, cx| {
                            if draft {
                                this.switch_view(WorkspaceView::Editor, window, cx);
                                let path = this.named_draft(key, window, cx);
                                this.open_file(path, false, window, cx);
                            } else {
                                if !drafts.is_empty()
                                    && !(view.is_none_or(|view| view == WorkspaceView::Docs)
                                        && super::docs::is_markdown(&key))
                                {
                                    // A later target can take focus before this load completes.
                                    this.tabs.open_in_background(key.clone());
                                }
                                this.open_location_in_current_repository(
                                    Some(key),
                                    None,
                                    view,
                                    window,
                                    cx,
                                );
                            }
                        });
                    })
                    .is_ok()
            {
                if !handles.contains(&handle) {
                    handles.push(handle);
                }
            } else {
                standalone_paths.push(path);
            }
        }
        (handles, standalone_paths)
    }

    pub fn open_new_file(new_window: bool, cx: &mut App) -> Result<AnyWindowHandle> {
        let (store, config) = {
            let state = cx
                .try_global::<Self>()
                .ok_or_else(|| anyhow::anyhow!("AppCoordinator not initialized"))?;
            (state.store.clone(), state.config.clone())
        };
        let handle = Workspace::open_new_untitled(store, config, new_window, cx)?;
        cx.activate(true);
        Ok(handle)
    }

    pub fn open_containing_repository(path: PathBuf, cx: &mut App) -> Result<AnyWindowHandle> {
        let canonical = canonical_local_file(&path)?;
        let root = repository_root(&canonical)?;
        let file = canonical.strip_prefix(&root).ok().map(Path::to_owned);
        Self::open_repository_window(Some(Location { root, file }), None, false, false, cx)
    }

    pub fn handle_launch_request(
        request: LaunchRequest,
        wait: Option<WaitToken>,
        cx: &mut App,
    ) -> Result<()> {
        Self::route_launch(request, wait, false, cx)
    }

    pub fn handle_forwarded_launch_request(
        request: LaunchRequest,
        wait: Option<WaitToken>,
        cx: &mut App,
    ) -> Result<()> {
        Self::route_launch(request, wait, true, cx)
    }

    fn route_launch(
        request: LaunchRequest,
        wait: Option<WaitToken>,
        forwarded: bool,
        cx: &mut App,
    ) -> Result<()> {
        if let Some((host, path)) = request.ssh {
            let root = PathBuf::from(format!("ssh://{host}{path}"));
            let (loc, directory) = resolve_repository_location(root, request.repo_file, cx);
            let handle = Self::open_repository_window_with_directory(
                Some(loc),
                directory,
                RepositoryOpen::Direct,
                request.view,
                request.new_window,
                request.reuse_window,
                cx,
            )?;
            if let Some(token) = wait {
                Self::attach_wait_token(handle, token, cx);
            }
            return Ok(());
        }

        if request.paths.is_empty() {
            let handle = if request.new_window {
                Self::open_repository_window(None, request.view, true, false, cx)?
            } else if forwarded && !request.reuse_window {
                if let Some((handle, workspace)) = Self::windows_by_recency(cx)
                    .into_iter()
                    .find(|(_, workspace)| workspace.read(cx).start_page_available())
                {
                    handle.update(cx, |_, window, cx| {
                        if let Some(view) = request.view {
                            workspace.update(cx, |this, _| {
                                this.window_session.startup_view = Some(view)
                            });
                        }
                        window.activate_window();
                    })?;
                    cx.activate(true);
                    handle
                } else {
                    Self::open_repository_window(None, request.view, true, false, cx)?
                }
            } else {
                Self::open_startup_repository_window(request.view, cx)?
            };
            if let Some(token) = wait {
                Self::attach_wait_token(handle, token, cx);
            }
            return Ok(());
        }

        if request.paths.len() == 1
            && !request.standalone
            && (request.repo_file.is_some()
                || request.paths[0].is_dir()
                || request.paths[0].to_string_lossy().starts_with("ssh://"))
        {
            let open = if request.paths[0].to_string_lossy().starts_with("ssh://") {
                RepositoryOpen::Direct
            } else {
                RepositoryOpen::Cli
            };
            let (loc, directory) =
                resolve_repository_location(request.paths[0].clone(), request.repo_file, cx);
            let handle = Self::open_repository_window_with_directory(
                Some(loc),
                directory,
                open,
                request.view,
                request.new_window,
                request.reuse_window,
                cx,
            )?;
            if let Some(token) = wait {
                Self::attach_wait_token(handle, token, cx);
            }
            return Ok(());
        }

        let preferred = if request.reuse_window {
            Self::active_workspace_and_window(cx).map(|(h, _)| h)
        } else {
            None
        };
        let handles = Self::open_local_files_inner(
            request.paths,
            LocalFileOpenOptions {
                preferred_window: preferred,
                force_standalone: request.standalone,
                view: request.view,
                fragment: None,
                new_window: request.new_window,
                cli: true,
            },
            cx,
        )?;
        if let Some(token) = wait {
            for handle in handles {
                Self::attach_wait_token(handle, token.clone(), cx);
            }
        }
        Ok(())
    }

    fn open_startup_repository_window(
        view: Option<WorkspaceView>,
        cx: &mut App,
    ) -> Result<AnyWindowHandle> {
        let windows = Self::windows_by_recency(cx);
        let handle = if let Some((handle, _)) = windows
            .iter()
            .find(|(_, ws)| !ws.read(cx).standalone_state.standalone)
        {
            *handle
        } else {
            let state = cx
                .try_global::<Self>()
                .ok_or_else(|| anyhow::anyhow!("AppCoordinator not initialized"))?;
            let (store, config) = (state.store.clone(), state.config.clone());
            if windows.is_empty() {
                Self::restore_app_session(store, config, view, cx)?
            } else {
                Self::spawn_repository_window(store, config, None, None, view, true, cx)?
            }
        };
        _ = handle.update(cx, |_, window, _| window.activate_window());
        cx.activate(true);
        Ok(handle)
    }

    fn restore_app_session(
        store: Arc<Store>,
        config: ConfigFile,
        view_override: Option<WorkspaceView>,
        cx: &mut App,
    ) -> Result<AnyWindowHandle> {
        if let Ok(Some(session)) = store.app_session()
            && !session.windows.is_empty()
        {
            let _ = store.clear_app_session();
            let mut active_repository = None;
            let mut last_repository = None;
            for (index, saved) in session.windows.into_iter().enumerate() {
                match saved {
                    SavedWindow::Repository { root, view } => {
                        if let Ok(handle) = Self::spawn_repository_window(
                            store.clone(),
                            config.clone(),
                            Some((Location { root, file: None }, RepositoryOpen::Direct)),
                            None,
                            view_override.or(view),
                            false,
                            cx,
                        ) {
                            if session.active_index == Some(index) {
                                active_repository = Some(handle);
                            }
                            last_repository = Some(handle);
                        }
                    }
                    SavedWindow::Standalone {
                        paths,
                        active,
                        view,
                    } => {
                        let existing: Vec<_> = paths
                            .into_iter()
                            .filter(|path| {
                                path.is_file()
                                    || store.editor_draft(None, path).ok().flatten().is_some()
                            })
                            .collect();
                        if !existing.is_empty()
                            && let Ok(handle) = Workspace::open_standalone_files(
                                store.clone(),
                                config.clone(),
                                existing,
                                None,
                                view_override.or(view),
                                false,
                                cx,
                            )
                            && let Some(active) = active
                        {
                            _ = handle.update(cx, |root, window, cx| {
                                if let Ok(root) = root.downcast::<Root>()
                                    && let Ok(ws) =
                                        root.read(cx).view().clone().downcast::<Workspace>()
                                {
                                    ws.update(cx, |this, cx| {
                                        this.focus_standalone_path(active, window, cx);
                                    });
                                }
                            });
                        }
                    }
                }
            }
            if let Some(handle) = active_repository.or(last_repository) {
                return Ok(handle);
            }
        }
        Self::spawn_repository_window(store, config, None, None, view_override, true, cx)
    }

    pub fn handle_reopen(cx: &mut App) {
        let _ = Self::open_startup_repository_window(None, cx);
    }

    pub fn handle_open_urls(urls: Vec<String>, cx: &mut App) {
        let mut local_paths = Vec::new();
        let mut ssh_roots = Vec::new();
        let mut agent_deeplinks: Vec<(Option<String>, Option<String>, Option<String>)> = Vec::new();
        for raw in urls {
            if raw.starts_with("ssh://") {
                ssh_roots.push(PathBuf::from(raw));
                continue;
            }
            if let Ok(url) = url::Url::parse(&raw) {
                if url.scheme() == "stroll" && url.host_str() == Some("agent") {
                    let mut repo = None;
                    let mut profile = None;
                    let mut session = None;
                    for (k, v) in url.query_pairs() {
                        match k.as_ref() {
                            "repo" if !v.trim().is_empty() => repo = Some(v.into_owned()),
                            "profile" if !v.trim().is_empty() => profile = Some(v.into_owned()),
                            "session" if !v.trim().is_empty() => session = Some(v.into_owned()),
                            _ => {}
                        }
                    }
                    agent_deeplinks.push((repo, profile, session));
                } else if url.scheme() == "file"
                    && let Ok(path) = url.to_file_path()
                {
                    local_paths.push(path);
                }
                continue;
            }
            let path = PathBuf::from(&raw);
            if path.exists() {
                local_paths.push(path);
            }
        }
        for (repo, profile, session) in agent_deeplinks {
            if let Some(repo_str) = repo {
                let (loc, directory) =
                    resolve_repository_location(PathBuf::from(repo_str), None, cx);
                let root = loc.root.clone();
                if let Ok(win_handle) = Self::open_repository_window_with_directory(
                    Some(loc),
                    directory,
                    RepositoryOpen::Direct,
                    None,
                    false,
                    false,
                    cx,
                ) {
                    let target = Self::find_repository_window(&root, cx).or_else(|| {
                        Self::windows_by_recency(cx)
                            .into_iter()
                            .find(|(h, _)| *h == win_handle)
                    });
                    if let Some((handle, workspace)) = target {
                        _ = handle.update(cx, |_, window, cx| {
                            workspace.update(cx, |this, cx| {
                                this.open_agent_deeplink(profile, session, window, cx);
                            });
                        });
                    }
                }
            } else if let Some((handle, workspace)) =
                Self::windows_by_recency(cx).into_iter().find(|(_, ws)| {
                    let ws = ws.read(cx);
                    !ws.standalone_state.standalone && ws.repository.is_some()
                })
            {
                _ = handle.update(cx, |_, window, cx| {
                    window.activate_window();
                    workspace.update(cx, |this, cx| {
                        this.open_agent_deeplink(profile, session, window, cx);
                    });
                });
            }
        }
        for root in ssh_roots {
            let (loc, directory) = resolve_repository_location(root, None, cx);
            let _ = Self::open_repository_window_with_directory(
                Some(loc),
                directory,
                RepositoryOpen::Direct,
                None,
                false,
                false,
                cx,
            );
        }
        let mut file_paths = Vec::new();
        for path in local_paths {
            if path.is_dir() {
                let (loc, directory) = resolve_repository_location(path, None, cx);
                let _ = Self::open_repository_window_with_directory(
                    Some(loc),
                    directory,
                    RepositoryOpen::Direct,
                    None,
                    false,
                    false,
                    cx,
                );
            } else {
                file_paths.push(path);
            }
        }
        if !file_paths.is_empty() {
            let _ = Self::open_local_files(file_paths, None, false, None, None, false, cx);
        }
    }

    pub fn toggle_settings(preferred: Option<(AnyWindowHandle, Entity<Workspace>)>, cx: &mut App) {
        let (existing_handle, store, config) = {
            let Some(state) = cx.try_global::<Self>() else {
                return;
            };
            (
                state.settings.as_ref().map(|settings| settings.handle),
                state.store.clone(),
                Self::config(cx).unwrap_or_else(|| state.config.clone()),
            )
        };
        if let Some(handle) = existing_handle
            && handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            cx.activate(true);
            return;
        }
        let resolved_owner = preferred.or_else(|| Self::active_workspace_and_window(cx));
        let display_id = resolved_owner.as_ref().and_then(|(handle, _)| {
            handle
                .update(cx, |_, window, cx| window.display(cx).map(|d| d.id()))
                .ok()
                .flatten()
        });
        let (owner, owner_window, initial_config) = match resolved_owner {
            Some((handle, ws)) => (ws.downgrade(), Some(handle), ws.read(cx).config.clone()),
            None => (WeakEntity::new_invalid(), None, config),
        };
        let draft = cx.new(|_| initial_config.current().clone());
        let mut options = gpui_component::TitleBar::window_options();
        if let Some(titlebar) = &mut options.titlebar {
            titlebar.title = Some(t!("common.settings").into());
        }
        options.app_id = Some("io.stroll.Stroll".into());
        options.window_decorations = Some(WindowDecorations::Client);
        options.window_min_size = Some(size(px(560.), px(400.)));
        options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
            display_id,
            size(px(720.), px(520.)),
            cx,
        )));
        let mut settings_page = None;
        let result = cx.open_window(options, |window, cx| {
            let page = cx.new(|cx| {
                SettingsPage::new_global(
                    store,
                    initial_config,
                    owner,
                    owner_window,
                    draft,
                    window,
                    cx,
                )
            });
            let weak = page.downgrade();
            settings_page = Some(weak.clone());
            window.on_window_should_close(cx, move |_, cx| {
                weak.update(cx, |page, cx| page.save_now(cx))
                    .unwrap_or(true)
            });
            cx.new(|cx| Root::new(page, window, cx))
        });
        match result {
            Ok(handle) => {
                cx.update_global::<Self, _>(|state, _| {
                    state.settings = Some(SettingsWindow {
                        handle: handle.into(),
                        page: settings_page.unwrap(),
                    });
                });
                cx.activate(true);
            }
            Err(error) => {
                eprintln!("{}: {error:#}", text("settings.open_failed"));
            }
        }
    }

    pub fn request_quit(cx: &mut App) {
        let Some(already_quitting) = cx.try_global::<Self>().map(|state| state.quitting) else {
            cx.quit();
            return;
        };
        if already_quitting {
            return;
        }
        let session = Self::capture_app_session(cx);
        let store = cx.try_global::<Self>().map(|state| state.store.clone());
        if let Some(store) = store
            && !session.windows.is_empty()
        {
            let _ = store.save_app_session(&session);
        }

        cx.update_global::<Self, _>(|state, _| {
            state.quitting = true;
            state.suppress_auto_quit = true;
        });

        let handles: Vec<AnyWindowHandle> = cx
            .try_global::<Self>()
            .map(|state| state.windows.iter().map(|item| item.handle).collect())
            .unwrap_or_default();

        let mut aborted = false;
        for handle in handles {
            let can_close = handle
                .update(cx, |root, window, cx| {
                    if let Ok(root) = root.downcast::<Root>()
                        && let Ok(ws) = root.read(cx).view().clone().downcast::<Workspace>()
                    {
                        let close = ws.update(cx, |this, cx| this.request_window_close(window, cx));
                        if close {
                            window.remove_window();
                        } else {
                            window.activate_window();
                        }
                        close
                    } else {
                        window.remove_window();
                        true
                    }
                })
                .unwrap_or(true);
            if !can_close {
                aborted = true;
                break;
            }
        }

        if !aborted
            && let Some(settings) = cx
                .try_global::<Self>()
                .and_then(|state| state.settings.as_ref().map(|s| s.handle))
        {
            let closed = settings
                .update(cx, |root, window, cx| {
                    if let Ok(root) = root.downcast::<Root>()
                        && let Ok(page) = root.read(cx).view().clone().downcast::<SettingsPage>()
                    {
                        let close = page.update(cx, |page, cx| page.save_now(cx));
                        if close {
                            window.remove_window();
                        }
                        close
                    } else {
                        window.remove_window();
                        true
                    }
                })
                .unwrap_or(true);
            if !closed {
                aborted = true;
            }
        }

        cx.update_global::<Self, _>(|state, _| {
            state.quitting = false;
            state.suppress_auto_quit = false;
        });

        if !aborted {
            cx.quit();
        }
    }

    fn capture_app_session(cx: &App) -> AppSession {
        let Some(state) = cx.try_global::<Self>() else {
            return AppSession::default();
        };
        let active = state.active_window;
        let mut windows = Vec::new();
        let mut active_index = None;
        for item in &state.windows {
            let Some(ws) = item.workspace.upgrade() else {
                continue;
            };
            let ws = ws.read(cx);
            let saved = if ws.standalone_state.standalone {
                let paths: Vec<PathBuf> = ws
                    .tabs
                    .paths()
                    .iter()
                    .chain(
                        ws.session
                            .open_documents
                            .iter()
                            .flatten()
                            .map(|doc| &doc.path),
                    )
                    .filter(|path| !untitled::is_untitled(path))
                    .cloned()
                    .fold(Vec::new(), |mut acc, path| {
                        if !acc.contains(&path) {
                            acc.push(path);
                        }
                        acc
                    });
                if paths.is_empty() {
                    continue;
                }
                SavedWindow::Standalone {
                    paths,
                    active: ws
                        .standalone_active_path()
                        .filter(|p| !untitled::is_untitled(p))
                        .map(Path::to_owned),
                    view: Some(ws.view),
                }
            } else if let Some(repo) = &ws.repository {
                SavedWindow::Repository {
                    root: repo.root.clone(),
                    view: Some(ws.view),
                }
            } else {
                continue;
            };
            if active == Some(item.handle) {
                active_index = Some(windows.len());
            }
            windows.push(saved);
        }
        AppSession {
            windows,
            active_index,
        }
    }

    pub(super) fn broadcast_recents_changed(cx: &mut App) {
        cx.defer(|cx| {
            let handles: Vec<(AnyWindowHandle, Entity<Workspace>)> = Self::windows_by_recency(cx);
            for (handle, workspace) in handles {
                _ = handle.update(cx, |_, _, cx| {
                    workspace.update(cx, |this, cx| {
                        this.refresh_recents(cx);
                        cx.notify();
                    });
                });
            }
            app_menu::sync_app_menus(cx);
        });
    }
}

fn combine_subdir_and_file(
    subdir: PathBuf,
    file: Option<PathBuf>,
) -> (Option<PathBuf>, Option<PathBuf>) {
    match file {
        Some(file) if file.is_relative() => (Some(subdir.join(file)), None),
        Some(file) => (Some(file), None),
        None => (None, Some(subdir)),
    }
}

fn resolve_repository_location(
    path: PathBuf,
    file: Option<PathBuf>,
    cx: &App,
) -> (Location, Option<PathBuf>) {
    if let Ok(Some(target)) = crate::remote::SshTarget::parse(&path) {
        if let Some(state) = cx.try_global::<AppCoordinator>() {
            let mut best: Option<(usize, PathBuf, PathBuf)> = None;
            for item in &state.windows {
                if item.standalone || item.workspace.upgrade().is_none() {
                    continue;
                }
                let Some(open_root) = item.repo_root.as_ref() else {
                    continue;
                };
                let Ok(Some(open_target)) = crate::remote::SshTarget::parse(open_root) else {
                    continue;
                };
                if open_target.host != target.host || open_target.port != target.port {
                    continue;
                }
                if let Ok(subdir) = target.path.strip_prefix(&open_target.path)
                    && !subdir.as_os_str().is_empty()
                {
                    let len = open_target.path.as_os_str().len();
                    if best.as_ref().is_none_or(|(best_len, _, _)| len > *best_len) {
                        best = Some((len, open_root.clone(), subdir.to_owned()));
                    }
                }
            }
            if let Some((_, open_root, subdir)) = best {
                let (file, directory) = combine_subdir_and_file(subdir, file);
                return (
                    Location {
                        root: open_root,
                        file,
                    },
                    directory,
                );
            }
        }
        return (Location { root: path, file }, None);
    }

    let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
    let norm_target = paths::simplified(&canonical);
    if let Ok(repo_root) = repository_root(&canonical) {
        let norm_root = paths::simplified(&repo_root);
        if let Ok(subdir) = norm_target.strip_prefix(&norm_root)
            && !subdir.as_os_str().is_empty()
        {
            let (file, directory) = combine_subdir_and_file(subdir.to_owned(), file);
            return (
                Location {
                    root: repo_root,
                    file,
                },
                directory,
            );
        }
        return (Location { root: path, file }, None);
    }

    if let Some(state) = cx.try_global::<AppCoordinator>() {
        let mut best: Option<(usize, PathBuf, PathBuf)> = None;
        for item in &state.windows {
            if item.standalone || item.workspace.upgrade().is_none() {
                continue;
            }
            let Some(open_root) = item.repo_root.as_ref() else {
                continue;
            };
            if open_root.to_string_lossy().starts_with("ssh://") {
                continue;
            }
            let norm_open = normalize_repo_path(open_root);
            if let Ok(subdir) = norm_target.strip_prefix(&norm_open)
                && !subdir.as_os_str().is_empty()
            {
                let len = norm_open.as_os_str().len();
                if best.as_ref().is_none_or(|(best_len, _, _)| len > *best_len) {
                    best = Some((len, open_root.clone(), subdir.to_owned()));
                }
            }
        }
        if let Some((_, open_root, subdir)) = best {
            let (file, directory) = combine_subdir_and_file(subdir, file);
            return (
                Location {
                    root: open_root,
                    file,
                },
                directory,
            );
        }
    }

    (Location { root: path, file }, None)
}

fn normalize_repo_path(path: &Path) -> PathBuf {
    if path.to_string_lossy().starts_with("ssh://") {
        path.to_path_buf()
    } else {
        path.canonicalize()
            .map(|p| paths::simplified(&p))
            .unwrap_or_else(|_| paths::simplified(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, TestDispatcher};

    #[::core::prelude::v1::test]
    fn tracks_active_window_and_recency_without_platform_query() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(|cx| {
            gpui_component::init(cx);
            AppCoordinator::init(store.clone(), config.clone(), cx);
            app_menu::init(cx);
        });

        let first =
            app.update(|cx| AppCoordinator::open_repository_window(None, None, true, false, cx))?;
        let second =
            app.update(|cx| AppCoordinator::open_repository_window(None, None, true, false, cx))?;
        app.run_until_parked();

        app.update(|cx| {
            assert_eq!(
                AppCoordinator::active_workspace_and_window(cx).map(|(h, _)| h),
                Some(second)
            );
            let managed = AppCoordinator::managed_windows(cx);
            assert!(
                managed
                    .iter()
                    .any(|(_, h, _, _, active)| *h == second && *active)
            );
            assert!(
                managed
                    .iter()
                    .any(|(_, h, _, _, active)| *h == first && !*active)
            );

            AppCoordinator::mark_active(first, cx);
            assert_eq!(
                AppCoordinator::active_workspace_and_window(cx).map(|(h, _)| h),
                Some(first)
            );
            let ordered = AppCoordinator::windows_by_recency(cx);
            assert_eq!(ordered[0].0, first);
            assert_eq!(ordered[1].0, second);

            AppCoordinator::mark_inactive(first, cx);
            // Falls back to most-recently-active sequence when no window is active.
            assert_eq!(
                AppCoordinator::active_workspace_and_window(cx).map(|(h, _)| h),
                Some(first)
            );
            let managed = AppCoordinator::managed_windows(cx);
            assert!(managed.iter().all(|(_, _, _, _, active)| !*active));
        });
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn reopen_and_recent_repository_selection_reuse_the_repository_window() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().canonicalize()?;
        let repo = root.join("repo");
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(&repo)
                .status()?
                .success()
        );
        let notes = root.join("notes.txt");
        std::fs::write(&notes, "Standalone notes\n")?;
        let store = Arc::new(Store::new(root.join("state"))?);
        store.remember_repository(&crate::repository::Repository::open(&repo)?)?;
        let config = ConfigFile::load(Some(root.join("config.toml")));
        let app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );

        let standalone = app.update(|cx| {
            gpui_component::init(cx);
            AppCoordinator::init(store, config, cx);
            app_menu::init(cx);
            AppCoordinator::handle_launch_request(
                LaunchRequest {
                    paths: vec![notes],
                    standalone: true,
                    ..Default::default()
                },
                None,
                cx,
            )?;
            assert_eq!(cx.windows().len(), 1);
            Ok::<_, anyhow::Error>(AppCoordinator::find_standalone_window(cx).unwrap())
        })?;
        let repository = app.update(|cx| {
            AppCoordinator::handle_reopen(cx);
            assert_eq!(cx.windows().len(), 2);
            assert_eq!(AppCoordinator::find_standalone_window(cx), Some(standalone));
            let handle = cx.active_window().unwrap();
            assert_ne!(handle, standalone);
            Ok::<_, anyhow::Error>(handle)
        })?;

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            app.run_until_parked();
            if app.read(|cx| {
                AppCoordinator::find_repository_window(&repo, cx)
                    .is_some_and(|(handle, _)| handle == repository)
            }) {
                break;
            }
            anyhow::ensure!(
                std::time::Instant::now() < deadline,
                "recent repo did not open"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        app.update(|cx| standalone.update(cx, |_, window, _| window.activate_window()))?;
        app.run_until_parked();
        app.update(|cx| {
            assert_eq!(cx.active_window(), Some(standalone));
            AppCoordinator::handle_reopen(cx);
            assert_eq!(cx.active_window(), Some(repository));
            assert_eq!(cx.windows().len(), 2);
            AppCoordinator::handle_forwarded_launch_request(LaunchRequest::default(), None, cx)?;
            let (start, workspace) = AppCoordinator::active_workspace_and_window(cx).unwrap();
            assert_ne!(start, repository);
            assert!(workspace.read(cx).start_page_available());
            assert_eq!(cx.windows().len(), 3);
            start.update(cx, |_, window, cx| {
                workspace.update(cx, |this, cx| {
                    this.select_recent_repository(repo.clone(), false, false, window, cx);
                });
            })?;
            assert_eq!(cx.active_window(), Some(repository));
            assert!(!cx.windows().contains(&start));
            assert_eq!(cx.windows().len(), 2);
            Ok(())
        })
    }

    #[::core::prelude::v1::test]
    fn forwarded_launch_reuses_a_start_page_and_respects_explicit_window_flags() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(|cx| {
            gpui_component::init(cx);
            AppCoordinator::init(store, config, cx);
            let standalone = AppCoordinator::open_new_file(true, cx)?;
            AppCoordinator::handle_forwarded_launch_request(LaunchRequest::default(), None, cx)?;
            let start = cx.active_window().unwrap();
            assert_ne!(start, standalone);
            assert_eq!(cx.windows().len(), 2);
            assert!(
                AppCoordinator::active_workspace_and_window(cx)
                    .unwrap()
                    .1
                    .read(cx)
                    .start_page_available()
            );

            standalone.update(cx, |_, window, _| window.activate_window())?;
            AppCoordinator::handle_forwarded_launch_request(LaunchRequest::default(), None, cx)?;
            assert_eq!(cx.active_window(), Some(start));
            assert_eq!(cx.windows().len(), 2);

            AppCoordinator::handle_forwarded_launch_request(
                LaunchRequest {
                    new_window: true,
                    ..Default::default()
                },
                None,
                cx,
            )?;
            let explicit = cx.active_window().unwrap();
            assert_ne!(explicit, start);
            assert_eq!(cx.windows().len(), 3);
            AppCoordinator::handle_forwarded_launch_request(
                LaunchRequest {
                    reuse_window: true,
                    ..Default::default()
                },
                None,
                cx,
            )?;
            assert_eq!(cx.active_window(), Some(explicit));
            assert_eq!(cx.windows().len(), 3);
            Ok(())
        })
    }

    #[::core::prelude::v1::test]
    fn launch_without_paths_opens_repository_start_after_restoring_standalone_session() -> Result<()>
    {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().canonicalize()?;
        let notes = root.join("notes.txt");
        std::fs::write(&notes, "Standalone notes\n")?;
        let store = Arc::new(Store::new(root.join("state"))?);
        store.save_app_session(&AppSession {
            windows: vec![SavedWindow::Standalone {
                paths: vec![notes.clone()],
                active: Some(notes.clone()),
                view: Some(WorkspaceView::Editor),
            }],
            active_index: Some(0),
        })?;
        let config = ConfigFile::load(Some(root.join("config.toml")));
        let app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(|cx| {
            gpui_component::init(cx);
            AppCoordinator::init(store, config, cx);
            app_menu::init(cx);
            AppCoordinator::handle_launch_request(LaunchRequest::default(), None, cx)?;

            let coord = cx.global::<AppCoordinator>();
            assert_eq!(coord.windows.len(), 2);
            let standalone = coord.windows.iter().find(|item| item.standalone).unwrap();
            let workspace = standalone.workspace.upgrade().unwrap();
            assert_eq!(
                workspace.read(cx).standalone_active_path(),
                Some(notes.as_path())
            );
            let repository = coord.windows.iter().find(|item| !item.standalone).unwrap();
            assert!(repository.repo_root.is_none());
            assert_eq!(cx.active_window(), Some(repository.handle));
            Ok(())
        })
    }

    #[::core::prelude::v1::test]
    fn repository_start_and_toggle_settings_avoid_reentrant_workspace_read() -> Result<()> {
        use std::process::Command;

        let fixture = tempfile::tempdir()?;
        let root = fixture.path().canonicalize()?;
        let repo = root.join("repo");
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&repo)
                .status()?
                .success()
        );
        let store = Arc::new(Store::new(root.join("state"))?);
        let opened_repo = crate::repository::Repository::open(&repo)?;
        store.remember_repository(&opened_repo)?;
        let config = ConfigFile::load(Some(root.join("config.toml")));
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(|cx| {
            gpui_component::init(cx);
            AppCoordinator::init(store.clone(), config.clone(), cx);
            app_menu::init(cx);
        });

        let start_window =
            app.update(|cx| AppCoordinator::open_repository_window(None, None, true, false, cx))?;
        let repo_window = app.update(|cx| {
            AppCoordinator::open_repository_window(
                Some(Location {
                    root: repo.clone(),
                    file: None,
                }),
                Some(WorkspaceView::Editor),
                true,
                false,
                cx,
            )
        })?;
        app.run_until_parked();

        // Rendering the empty start window with an already-open recent repository must not panic
        // in `recent_repository_row` due to re-entrant `Workspace::read(cx)`.
        app.update_window(start_window, |_, window, cx| {
            window.draw(cx).clear(cx);
        })?;

        // Opening the repository switcher menu must also render safely without re-entrant reads.
        app.update_window(repo_window, |root_view, window, cx| {
            let ws = root_view
                .downcast::<Root>()
                .unwrap()
                .read(cx)
                .view()
                .clone()
                .downcast::<Workspace>()
                .unwrap();
            ws.update(cx, |this, cx| {
                this.repository_ui.menu_open = true;
                cx.notify();
            });
            window.draw(cx).clear(cx);
            ws.update(cx, |this, cx| {
                this.toggle_settings(&crate::workspace::ToggleSettings, window, cx);
            });
        })?;
        app.run_until_parked();
        app.update(|cx| {
            assert!(
                cx.global::<AppCoordinator>().settings.is_some(),
                "deferred toggle_settings should open the global settings window"
            );
        });
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn launch_request_routes_subdirectories_to_open_window_and_isolates_nested_repos() -> Result<()>
    {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().canonicalize()?;
        let repo_a = root.join("repo-a");
        let subdir = repo_a.join("src/nested_dir");
        let nested_repo = repo_a.join("vendor_repo");
        std::fs::create_dir_all(&subdir)?;
        std::fs::create_dir_all(&nested_repo)?;
        std::fs::write(subdir.join("mod.rs"), "pub fn ok() {}\n")?;
        std::fs::write(nested_repo.join("lib.rs"), "pub fn nested() {}\n")?;
        for repo_dir in [&repo_a, &nested_repo] {
            assert!(
                std::process::Command::new("git")
                    .args(["init", "-q"])
                    .arg(repo_dir)
                    .status()?
                    .success()
            );
        }

        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(|cx| {
            gpui_component::init(cx);
            AppCoordinator::init(store.clone(), config.clone(), cx);
            app_menu::init(cx);
            AppCoordinator::handle_launch_request(
                LaunchRequest {
                    paths: vec![repo_a.clone()],
                    ..Default::default()
                },
                None,
                cx,
            )
            .unwrap();
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            app.executor()
                .advance_clock(std::time::Duration::from_millis(20));
            app.run_until_parked();
            let ready = app.read(|cx| {
                AppCoordinator::find_repository_window(&repo_a, cx)
                    .and_then(|(_, ws)| ws.read(cx).repository.as_ref().map(|r| r.root == repo_a))
                    .unwrap_or(false)
            });
            if ready {
                break;
            }
            anyhow::ensure!(std::time::Instant::now() < deadline, "repo_a did not open");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // Launching a subdirectory of repo_a must reuse its window and reveal & expand it.
        app.update(|cx| {
            AppCoordinator::handle_launch_request(
                LaunchRequest {
                    paths: vec![subdir.clone()],
                    ..Default::default()
                },
                None,
                cx,
            )
            .unwrap();
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            app.executor()
                .advance_clock(std::time::Duration::from_millis(20));
            app.run_until_parked();
            let revealed = app.read(|cx| {
                let coord = cx.global::<AppCoordinator>();
                if coord.windows.len() != 1 {
                    return false;
                }
                AppCoordinator::find_repository_window(&repo_a, cx).is_some_and(|(_, ws)| {
                    let ws = ws.read(cx);
                    ws.expanded.contains(Path::new("src"))
                        && ws.expanded.contains(Path::new("src/nested_dir"))
                        && ws.tree.tree_keyboard_path == Path::new("src/nested_dir")
                })
            });
            if revealed {
                break;
            }
            anyhow::ensure!(
                std::time::Instant::now() < deadline,
                "subdir was not revealed in open window"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // Launching a nested git repo inside repo_a must open its own separate window.
        app.update(|cx| {
            AppCoordinator::handle_launch_request(
                LaunchRequest {
                    paths: vec![nested_repo.clone()],
                    ..Default::default()
                },
                None,
                cx,
            )
            .unwrap();
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            app.executor()
                .advance_clock(std::time::Duration::from_millis(20));
            app.run_until_parked();
            let separated = app.read(|cx| {
                cx.global::<AppCoordinator>().windows.len() == 2
                    && AppCoordinator::find_repository_window(&nested_repo, cx)
                        .and_then(|(_, ws)| {
                            ws.read(cx)
                                .repository
                                .as_ref()
                                .map(|r| r.root == nested_repo)
                        })
                        .unwrap_or(false)
            });
            if separated {
                break;
            }
            anyhow::ensure!(
                std::time::Instant::now() < deadline,
                "nested git repo did not open independent window"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Ok(())
    }
}

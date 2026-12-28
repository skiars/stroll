use super::*;

pub(super) const RECENT_REPOSITORY_LIMIT: usize = 3;

/// Optional target context when installing an opened repository in the workspace.
pub(super) struct ApplyRepositoryTarget {
    pub(super) file: Option<PathBuf>,
    pub(super) directory: Option<PathBuf>,
    pub(super) prepared_docs: Option<DocumentTree>,
    pub(super) draft: Option<PathBuf>,
}

impl Workspace {
    pub fn restore_repository(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.store.location() {
            Ok(Some(location)) => self.open_recent_repository(location.root, window, cx),
            Ok(None) => self.show_repository_start(window, cx),
            Err(error) => {
                eprintln!("{error:#}");
                self.show_repository_start(window, cx);
            }
        }
    }

    pub(super) fn open_recent_repository(
        &mut self,
        root: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.repository_ui.close_path_completions();
        self.open_repository_inner(
            Location { root, file: None },
            None,
            RepositoryOpen::Remembered,
            window,
            cx,
        );
    }

    pub fn open_repository(
        &mut self,
        location: Location,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_repository_at_directory(location, None, RepositoryOpen::Direct, window, cx);
    }

    pub(super) fn open_repository_at_directory(
        &mut self,
        location: Location,
        directory: Option<PathBuf>,
        open: RepositoryOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_repository_with_directory(location, directory, None, open, window, cx);
    }

    pub(super) fn open_repository_with_ssh(
        &mut self,
        location: Location,
        ssh: Option<crate::remote::SshSession>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = if self.start_page_available() {
            RepositoryOpen::Start { remembered: false }
        } else {
            RepositoryOpen::Direct
        };
        self.open_repository_inner(location, ssh, open, window, cx);
    }

    pub(super) fn open_repository_inner(
        &mut self,
        location: Location,
        ssh: Option<crate::remote::SshSession>,
        open: RepositoryOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_repository_with_directory(location, None, ssh, open, window, cx);
    }

    pub(super) fn open_repository_with_directory(
        &mut self,
        mut location: Location,
        directory: Option<PathBuf>,
        ssh: Option<crate::remote::SshSession>,
        open: RepositoryOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tab_bar.confirming_close
            || self.repository_ui.opening.is_some()
            || !self.saving.is_empty()
        {
            return;
        }
        let from_start = matches!(open, RepositoryOpen::Start { .. });
        if from_start && self.focus_open_start_repository(&location.root, window, cx) {
            return;
        }
        if self.repository.as_ref().is_some_and(|repo| {
            repo.root != location.root || (repo.ssh.is_none() && location.file.is_some())
        }) {
            let dirty = self.dirty_untitled_tabs();
            if !dirty.is_empty() {
                self.tab_bar.after_tab_close = Some(AfterTabClose::Repository {
                    location,
                    directory,
                    ssh,
                    open,
                });
                self.close_tabs(dirty, window, cx);
                return;
            }
        }
        self.cancel_tree_operation_reveal();
        self.repository_ui.error = None;
        self.repository_ui.menu_error = None;
        let from_menu = self.repository_ui.menu_open;
        let from_locator = matches!(open, RepositoryOpen::Locator { .. });
        let remembered = matches!(
            open,
            RepositoryOpen::Remembered
                | RepositoryOpen::Start { remembered: true }
                | RepositoryOpen::Locator { remembered: true }
        );
        self.audio_preview.stop();
        self.repository_ui.opening = Some(location.root.clone());
        let store = self.store.clone();
        let current = self.repository.clone();
        let cached = self
            .recent_ssh_repositories
            .iter()
            .find(|repo| repo.root == location.root)
            .cloned();
        let cached_docs: BTreeSet<_> = self
            .docs_state
            .recent_docs
            .iter()
            .map(|cached| (cached.root.clone(), cached.key.clone()))
            .collect();
        let startup_view = self.window_session.startup_view;
        let view = self.view;
        let lsp = self.lsp.startup_lsp.clone();
        let opening_store = store.clone();
        let opening_current = current.clone();
        let file = location.file.take();
        let has_file = file.is_some();
        let task = cx.background_spawn(async move {
            let mut resolved = false;
            if remembered
                && crate::remote::SshTarget::parse(&location.root)?.is_none()
                && let Some(root) = opening_store.resolve_saved_worktree(&location.root)?
            {
                resolved = root != location.root;
                location.root = root;
            }
            let mut restore_view = resolved || open == RepositoryOpen::Recovery;
            if let Some(repo) =
                cached.filter(|repo| repo.ssh.as_ref().is_some_and(|ssh| ssh.failure().is_none()))
            {
                let available = repo.worktree_state.clone().is_none_or(|mut state| {
                    opening_store
                        .check_worktree_location(&mut state, repo.ssh.as_ref())
                        .is_ok_and(|replacement| replacement.is_none())
                });
                if available {
                    let session = opening_store.session_for_open(&repo)?;
                    if repo.ssh.as_ref().is_some_and(|ssh| ssh.failure().is_none()) {
                        return Ok(Some(((*repo).clone(), Some(session), None, restore_view)));
                    }
                }
            }

            let mut repo = if let Some(target) = crate::remote::SshTarget::parse(&location.root)? {
                let mut path = target.path.clone();
                let ssh = match ssh {
                    Some(ssh)
                        if ssh.target().authority() == target.authority()
                            && ssh.failure().is_none() =>
                    {
                        ssh
                    }
                    _ => crate::remote::SshSession::connect(target)?,
                };
                if remembered
                    && let Some(replacement) =
                        opening_store.resolve_saved_ssh_worktree(&location.root, &ssh)?
                {
                    restore_view |= replacement != path;
                    path = replacement;
                }
                Repository::open_ssh(ssh, path)?
            } else {
                Repository::open(&location.root)?
            };
            let archived = match opening_store.bind_worktree(&mut repo) {
                Ok(archived) => archived,
                Err(error) => {
                    eprintln!("Could not identify worktree: {error:#}");
                    None
                }
            };
            if open == RepositoryOpen::Recovery
                && opening_current.as_ref().is_none_or(|current| {
                    current.common_dir != repo.common_dir
                        || (repo.worktree_state.is_some() && !current.same_worktree(&repo))
                })
            {
                anyhow::bail!(t!(
                    "repository.directory_not_found",
                    path = crate::paths::display(&repo.root)
                ));
            }
            if open != RepositoryOpen::Recovery
                && !has_file
                && repo.ssh.is_none()
                && opening_current.as_ref().is_some_and(|current| {
                    current.root == repo.root && current.same_worktree(&repo)
                })
            {
                return Ok::<_, anyhow::Error>(None);
            }
            Ok(Some((repo, None, archived, restore_view)))
        });
        self.repository_ui.open_task = cx.spawn_in(window, async move |this, cx| {
            let result = async {
                let Some((mut repo, cached_session, archived, mut restore_view)) = task.await?
                else {
                    return Ok::<_, anyhow::Error>(None);
                };
                let mut inherited = false;
                if let Some(archived) = archived {
                    let prompt = this.update_in(cx, |_, window, cx| {
                        window.prompt(
                            PromptLevel::Info,
                            &t!("repository.restore_worktree_title"),
                            Some(&t!(
                                "repository.restore_worktree_detail",
                                path = crate::paths::display(&archived.root)
                            )),
                            &[
                                PromptButton::new(t!("repository.open_fresh_worktree")),
                                PromptButton::new(t!("repository.restore_worktree")),
                            ],
                            cx,
                        )
                    })?;
                    if prompt.await.ok() == Some(1) {
                        repo.worktree_state.as_mut().unwrap().inherit(archived);
                        inherited = true;
                        restore_view = true;
                    }
                }
                let reused = cached_session.is_some();
                cx.background_spawn(async move {
                    repo.language_resources();
                    let (baseline, mut session) = match cached_session {
                        Some(session) => session,
                        None => store.session_for_open(&repo)?,
                    };
                    if inherited {
                        // A recreated checkout may contain different language server commands.
                        session.worktree_lsp_trusted = false;
                    }
                    if lsp.enabled
                        && session.worktree_lsp_trusted
                        && let Ok(config) = language_service::read_worktree_lsp(&repo, &lsp)
                    {
                        *repo.worktree_lsp.write().unwrap() = Arc::new(config);
                    }
                    let target_view = startup_view.unwrap_or_else(|| {
                        if file.is_some() {
                            WorkspaceView::Editor
                        } else if !restore_view
                            && current
                                .as_ref()
                                .is_some_and(|current| current.common_dir == repo.common_dir)
                        {
                            view
                        } else {
                            session.view.unwrap_or_default()
                        }
                    });
                    let docs = (target_view == WorkspaceView::Docs
                        && (inherited
                            || !cached_docs
                                .contains(&(repo.root.clone(), repo.checkout_key().to_vec())))
                        && repo.supports_document_batches())
                    .then(|| {
                        repo.fast_document_paths()
                            .ok()
                            .map(DocumentTree::from_fast_paths)
                    })
                    .flatten();
                    Ok(Some((
                        repo,
                        baseline,
                        session,
                        file,
                        docs,
                        reused,
                        restore_view,
                    )))
                })
                .await
            }
            .await;
            _ = this.update_in(cx, move |this, window, cx| {
                this.repository_ui.opening = None;
                let result = result.and_then(|target| {
                    if let Some((repo, baseline, mut session, file, docs, reused, restore_view)) =
                        target
                    {
                        if from_start && this.focus_open_start_repository(&repo.root, window, cx) {
                            return Ok(());
                        }
                        this.flush_drafts(cx)?;
                        this.flush_session(cx)?;
                        this.set_worktree_session_baseline(&repo, baseline);
                        if this.repository.as_ref().is_some_and(|current| {
                            current.root != repo.root && current.same_worktree(&repo)
                        }) {
                            session = this.session.clone();
                            this.store.restore_session_tabs(&repo, &mut session)?;
                        }
                        if this.repository.as_ref().is_some_and(|current| {
                            current.ssh.is_some()
                                && current.root == repo.root
                                && current.storage_key() == repo.storage_key()
                        }) {
                            this.reconnect_repository(repo, window, cx);
                            if let Some(path) = file {
                                if this.view == WorkspaceView::Docs {
                                    this.open_doc(path, None, window, cx);
                                } else if this.view == WorkspaceView::Editor {
                                    this.open_file(path, false, window, cx);
                                }
                            }
                        } else {
                            if restore_view
                                && this.window_session.startup_view.is_none()
                                && file.is_none()
                                && directory.is_none()
                            {
                                this.window_session.startup_view =
                                    Some(session.view.unwrap_or_default());
                            }
                            let draft = if open == RepositoryOpen::Cli
                                && let Some(path) = &file
                            {
                                this.cli_repository_draft(&repo, path)?
                            } else {
                                None
                            };
                            this.apply_repository_at_directory(
                                repo,
                                session,
                                ApplyRepositoryTarget {
                                    file,
                                    directory,
                                    prepared_docs: docs,
                                    draft,
                                },
                                window,
                                cx,
                            );
                            if reused && this.view != WorkspaceView::Docs {
                                this.rescan_workspace(window, cx);
                            }
                        }
                        this.flush_session(cx)?;
                        if let Some(repo) = &this.repository {
                            this.store.remember_repository(repo)?;
                            this.repository_ui.record_open(repo);
                            app_coordinator::AppCoordinator::update_window_metadata(
                                window.window_handle(),
                                false,
                                crate::repository::project_name(&repo.root, &repo.common_dir),
                                Some(repo.root.clone()),
                                cx,
                            );
                            app_coordinator::AppCoordinator::broadcast_recents_changed(cx);
                        }
                    } else {
                        if let Some(repo) = &this.repository
                            && !this.repository_ui.has_recent(repo)
                        {
                            this.store.remember_repository(repo)?;
                            this.repository_ui.record_open(repo);
                            app_coordinator::AppCoordinator::broadcast_recents_changed(cx);
                        }
                        this.dismiss_repository_picker(window, cx);
                        this.repository_ui.menu_open = false;
                        if from_locator && this.project_locator_active() {
                            this.close_locator(true, window, cx);
                        }
                    }
                    Ok(())
                });
                if let Err(error) = result {
                    if from_locator {
                        this.locator_project_open_failed(error, window, cx);
                    } else if from_menu {
                        this.repository_ui.menu_error = Some(format!("{error:#}"));
                    } else {
                        this.repository_ui.error = Some(format!("{error:#}"));
                    }
                    if this.repository.is_none() {
                        this.show_repository_start(window, cx);
                    }
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    pub(super) fn watch_worktree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.worktree_watch = Task::ready(());
        if let Some(repo) = self.repository.clone()
            && let Some(mut state) = repo.worktree_state.clone()
        {
            let store = self.store.clone();
            self.worktree_watch = cx.spawn_in(window, async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    let store = store.clone();
                    let ssh = repo.ssh.clone();
                    let (updated, replacement) = cx
                        .background_spawn(async move {
                            let replacement = store
                                .check_worktree_location(&mut state, ssh.as_ref())
                                .ok()
                                .flatten();
                            (state, replacement)
                        })
                        .await;
                    state = updated;
                    let Some(root) = replacement else { continue };
                    if this
                        .update_in(cx, |this, window, cx| {
                            if this
                                .repository
                                .as_ref()
                                .is_some_and(|current| Arc::ptr_eq(current, &repo))
                            {
                                this.open_repository_inner(
                                    Location { root, file: None },
                                    None,
                                    RepositoryOpen::Recovery,
                                    window,
                                    cx,
                                );
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            });
        }
    }

    pub(super) fn watch_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.lsp.worktree_language = WorktreeLanguageState::default();
        self.refresh_worktree_language(window, cx);
        self.connection_watch = Task::ready(());
        if self.view == WorkspaceView::Docs {
            self.repository_watch = Task::ready(());
            self.repository_watch_active = false;
            self.repository_watch_pending = true;
        } else {
            self.repository_watch_pending = false;
            self.watch_repository(window, cx);
        }
        self.watch_worktree(window, cx);
        let ssh = self.repository.as_ref().and_then(|repo| repo.ssh.clone());
        if ssh.is_none() && self.recent_ssh_repositories.is_empty() {
            return;
        }
        self.connection_watch = cx.spawn_in(window, async move |this, cx| {
            let mut ssh = ssh;
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(1))
                    .await;
                let error = ssh.as_ref().and_then(|ssh| ssh.failure());
                if error.is_some() {
                    ssh = None;
                }
                let keep_watching = this.update_in(cx, |this, window, cx| {
                    let count = this.recent_ssh_repositories.len();
                    this.recent_ssh_repositories.retain(|repo| {
                        repo.ssh.as_ref().is_some_and(|ssh| ssh.failure().is_none())
                    });
                    if count != this.recent_ssh_repositories.len() {
                        cx.notify();
                    }
                    if let Some(error) = error {
                        this.agent_panel.remote_disconnected = true;
                        this.detach_remote_language_services(cx);
                        let paths = this
                            .files
                            .keys()
                            .filter(|path| !path.is_absolute())
                            .cloned()
                            .collect::<Vec<_>>();
                        for path in paths {
                            this.connect_file_to_language_service(&path, cx);
                        }
                        let message = t!("workspace.ssh_disconnected_detail", error = error);
                        if this.view == WorkspaceView::Docs {
                            toast::warning(window, cx, message);
                        } else {
                            toast::error(window, cx, message);
                        }
                        cx.notify();
                    }
                    ssh.is_some() || !this.recent_ssh_repositories.is_empty()
                });
                if !keep_watching.unwrap_or(false) {
                    break;
                }
            }
        });
    }

    pub(super) fn reconnect_repository(
        &mut self,
        repo: Repository,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_locator(window, cx);
        self.cancel_locator_warm();
        self.tree_scroll = UniformListScrollHandle::new();
        self.tree_horizontal = Default::default();
        self.cancel_file_open();
        self.audio_preview.stop();
        self.dismiss_repository_picker(window, cx);
        self.repository_ui.menu_open = false;
        self.repository_ui.reset_worktrees();
        self.cancel_document_open(window, cx);
        self.pause_document_images(false, cx);
        self.docs_state.doc_open_failed = false;
        self.docs_state.doc_reload_warning = None;
        self.docs_state.open_documents_list = false;
        self.docs_state.cleaning_open_documents = false;
        self.docs_state.clean_open_documents_task = Task::ready(());
        self.reset_workspace_tree(cx);
        self.seed_markdown_titles_from_session();
        if !self.session.worktree_lsp_trusted {
            *repo.worktree_lsp.write().unwrap() = Arc::default();
        }
        let previous_common_dir = self.repository.as_ref().map(|r| r.common_dir.clone());
        self.subrepos = Arc::default();
        self.subrepos_task = Task::ready(());
        self.repository = Some(Arc::new(repo));
        self.on_agent_repository_changed(previous_common_dir.as_deref(), window, cx);
        self.refresh_worktrees(cx);
        self.refresh_subrepositories(window, cx);
        self.git = None;
        self.git_edit.clear();
        self.git_history.busy = false;
        self.git_watch = Task::ready(());
        self.detach_remote_language_services(cx);
        self.rebuild_tree();
        self.watch_connection(window, cx);
        self.load_docs_tree(window, cx);
        if self.view == WorkspaceView::Editor {
            self.load_expanded_tree_directories(window, cx);
        }
        self.reveal_file_in_tree(window, cx);
        let paths = self
            .files
            .keys()
            .filter(|path| !path.is_absolute())
            .cloned()
            .collect::<Vec<_>>();
        let images: Vec<_> = self
            .images
            .keys()
            .filter(|path| !path.is_absolute())
            .cloned()
            .collect();
        for path in images {
            self.load_image_tab(path, window, cx);
        }
        self.sync_document_paths(paths.clone(), window, cx);
        for path in paths {
            self.resolve_file_language_service(&path, cx);
        }
        if self.view == WorkspaceView::Git {
            self.open_git_panel(window, cx);
        } else if self.view == WorkspaceView::Docs {
            if let Some(path) = self
                .doc
                .as_ref()
                .map(|doc| doc.read(cx).path.clone())
                .or_else(|| self.session.document.clone())
                .or_else(|| self.initial_document())
            {
                self.open_doc(path, None, window, cx);
            }
        } else {
            self.restore_active_file(window, cx);
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn apply_repository(
        &mut self,
        repo: Repository,
        session: WorktreeSession,
        file: Option<PathBuf>,
        prepared_docs: Option<DocumentTree>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_repository_at_directory(
            repo,
            session,
            ApplyRepositoryTarget {
                file,
                directory: None,
                prepared_docs,
                draft: None,
            },
            window,
            cx,
        );
    }

    pub(super) fn apply_repository_at_directory(
        &mut self,
        repo: Repository,
        mut session: WorktreeSession,
        target: ApplyRepositoryTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ApplyRepositoryTarget {
            file,
            directory,
            prepared_docs,
            draft,
        } = target;
        self.cache_docs(cx);
        let cached_docs = self
            .docs_state
            .recent_docs
            .iter()
            .position(|cached| cached.root == repo.root && cached.key == repo.checkout_key())
            .and_then(|index| self.docs_state.recent_docs.remove(index));
        self.tree.tree_status_task = Task::ready(());
        self.recent_ssh_repositories
            .retain(|cached| cached.root != repo.root);
        let previous = self
            .repository_snapshot
            .take()
            .or_else(|| self.repository.clone());
        if let Some(previous) = previous.filter(|previous| {
            previous.root != repo.root
                && !previous.same_worktree(&repo)
                && previous
                    .ssh
                    .as_ref()
                    .is_some_and(|ssh| ssh.failure().is_none())
        }) {
            self.recent_ssh_repositories.push_front(previous);
            self.recent_ssh_repositories
                .truncate(RECENT_REPOSITORY_LIMIT);
        }
        self.dismiss_locator(window, cx);
        self.cancel_locator_warm();
        self.tree_scroll = UniformListScrollHandle::new();
        self.tree_horizontal = Default::default();
        self.cancel_file_open();
        self.dismiss_repository_picker(window, cx);
        self.repository_ui.menu_open = false;
        self.repository_ui.reset_worktrees();
        let startup_view = self.window_session.startup_view.take();
        if draft.is_some() {
            self.view = WorkspaceView::Editor;
        } else if let Some(view) = startup_view {
            self.view = view;
        } else if file.is_some() || directory.is_some() {
            self.view = WorkspaceView::Editor;
        } else if self
            .repository
            .as_ref()
            .is_none_or(|current| current.common_dir != repo.common_dir)
        {
            self.view = session.view.unwrap_or_default();
        }
        if self
            .repository
            .as_ref()
            .is_some_and(|current| current.same_worktree(&repo))
        {
            // The target session was read before flushing the current UI state.
            session.commit_draft = self.session.commit_draft.take();
            session.panels = self.session.panels;
            session.editor_tree_expanded.clone_from(&self.expanded);
            session
                .docs_tree_expanded
                .clone_from(&self.docs_state.docs_expanded);
            session.worktree_lsp_trusted = self.session.worktree_lsp_trusted;
            session.source_history = std::mem::take(&mut self.session.source_history);
            session.file_wraps = std::mem::take(&mut self.session.file_wraps);
            session.editor_previews = std::mem::take(&mut self.session.editor_previews);
            session.editor_markdown_split = self.session.editor_markdown_split;
            session.editor_svg_split = self.session.editor_svg_split;
            session.lean_infoview_open = self.session.lean_infoview_open;
            session.lean_infoview_split = self.session.lean_infoview_split;
            session.agent_open = self.session.agent_open;
            session.agent_width = self.session.agent_width;
            session.agent_expanded = self.session.agent_expanded;
            session.agent_lean_layout = self.session.agent_lean_layout;
            session.agent_lean_split = self.session.agent_lean_split;
            session.agent_lean_active_tab = self.session.agent_lean_active_tab;
            session.agent_session_path = self.session.agent_session_path.clone();
            session.agent_profile = self.session.agent_profile.clone();
            session.agent_session_titles = self.session.agent_session_titles.clone();
            session.agent_starred_sessions = self.session.agent_starred_sessions.clone();
            session.agent_last_sessions = self.session.agent_last_sessions.clone();
            session.agent_new_session_draft = self.session.agent_new_session_draft.clone();
            session.agent_session_drafts = self.session.agent_session_drafts.clone();
        }
        session.source_history.normalize();
        self.source_caret = None;
        self.source_click = None;
        self.tabs = session.tabs.clone();
        self.session = session;
        self.restore_panel_preferences();
        self.window_session.session_revision += 1;
        self.detach_all_language_services(cx);
        self.files.clear();
        self.lsp.external_origins.clear();
        self.large_files.clear();
        self.standalone_state.untitled_titles.clear();
        self.standalone_state.untitled_destinations.clear();
        self.file_information.clear();
        self.file_formats = Rc::default();
        self.file_probes = Default::default();
        self.lsp.language_action_groups.clear();
        self.git_history = Default::default();
        self.lsp.language_rename = Task::ready(());
        self.lsp.language_format = Task::ready(());
        self.image_ui.image_preview = None;
        self.image_ui.image_preview_return_focus = None;
        for (_, mut image) in self.images.drain() {
            image.release(window);
        }
        self.editor_previews = EditorPreviews::default();
        self.forget_all_lean_infoview();
        self.document_translation = Default::default();
        self.audio_preview.stop();
        self.review_loads.clear();
        self.lsp.lsp_panel = None;
        self.tab_bar.tab_scroll = ScrollHandle::new();
        self.tab_bar.tab_viewport_width = px(0.);
        self.tab_bar.tabs_overflow = false;
        self.tab_bar.open_files_list = false;
        self.tab_bar.open_files_scroll = UniformListScrollHandle::new();
        self.tab_bar.close_queue.clear();
        self.expanded.clone_from(&self.session.editor_tree_expanded);
        self.git = None;
        self.git_edit.clear();
        self.git_watch = Task::ready(());
        self.conflict_session = None;
        self.conflict_data.clear();
        self.conflict_ui.conflict_data_loading.clear();
        self.conflict_ui.conflict_session_gen =
            self.conflict_ui.conflict_session_gen.wrapping_add(1);
        self.conflict_ui.conflict_session_task = Task::ready(());
        self.conflict_busy = false;
        self.conflict_ui.special_conflict_previews.clear();
        self.conflict_ui.conflict_status.clear();
        self.conflict_ui.conflict_status_open = false;
        self.doc = None;
        self.cancel_document_open(window, cx);
        self.docs_state.doc_open_failed = false;
        self.docs_state.doc_reload_warning = None;
        self.docs_state.open_documents_list = false;
        self.docs_state.cleaning_open_documents = false;
        self.docs_state.clean_open_documents_task = Task::ready(());
        self.docs_state.open_documents_scroll = UniformListScrollHandle::new();
        self.docs_state
            .docs_expanded
            .clone_from(&self.session.docs_tree_expanded);
        self.focus.focus(window, cx);
        let title = if let Some(ssh) = &repo.ssh {
            format!("{} · {} · Stroll", repo.name, ssh.target().authority())
        } else {
            format!("{} · Stroll", repo.name)
        };
        window.set_window_title(&title);
        self.reset_workspace_tree(cx);
        self.seed_markdown_titles_from_session();
        if let Some(cached) = cached_docs {
            self.docs_state.docs_tree = cached.tree;
            self.docs_state.docs_tree_seeded = true;
            self.docs_state.docs_tree_complete = cached.complete;
            if self.view == WorkspaceView::Docs {
                self.doc = cached.reader.filter(|reader| {
                    self.session.document.as_deref() == Some(&reader.read(cx).path)
                });
                if let Some(reader) = &self.doc {
                    reader.update(cx, |reader, cx| {
                        reader.set_typography(self.config.current().docs, cx);
                        reader.set_outline_layout(
                            self.outline_width,
                            self.outline_visibility,
                            false,
                        );
                    });
                }
                self.tree_scroll = cached.scroll;
            }
        } else if let Some(tree) = prepared_docs {
            self.docs_state.docs_tree = Rc::new(tree);
            self.docs_state.docs_tree_seeded = true;
        }
        if !self.session.worktree_lsp_trusted {
            *repo.worktree_lsp.write().unwrap() = Arc::default();
        }
        self.terminal_view_changed();
        let previous_common_dir = self.repository.as_ref().map(|r| r.common_dir.clone());
        self.subrepos = Arc::default();
        self.subrepos_task = Task::ready(());
        self.repository = Some(Arc::new(repo));
        self.on_agent_repository_changed(previous_common_dir.as_deref(), window, cx);
        self.refresh_conflict_session(window, cx);
        self.refresh_worktrees(cx);
        self.refresh_subrepositories(window, cx);
        self.restore_terminals(window, cx);
        self.watch_connection(window, cx);
        self.rebuild_tree();
        match self.view {
            WorkspaceView::Docs => {
                if let Some(path) = file
                    .or_else(|| self.session.document.clone())
                    .or_else(|| self.initial_document())
                {
                    self.open_doc(path, None, window, cx);
                }
                self.load_docs_tree(window, cx);
                self.focus_document_content(window, cx);
            }
            WorkspaceView::Git => self.open_git_panel(window, cx),
            WorkspaceView::Editor => {
                self.load_expanded_tree_directories(window, cx);
                if let Some(destination) = draft {
                    let key = self.named_draft(destination, window, cx);
                    self.request_file(key, FileOpen::Startup, window, cx);
                } else if let Some(file) = file {
                    self.request_file(file, FileOpen::Startup, window, cx);
                } else if let Some(directory) = directory {
                    self.restore_active_file_preserving_tree(window, cx);
                    self.reveal_in_file_tree(directory, true, true, true, window, cx);
                } else {
                    self.restore_active_file(window, cx);
                }
            }
        }
        self.schedule_locator_prewarm(window, cx);
    }

    pub(super) fn rebuild_tree(&mut self) {
        fn visit<'a>(
            children_of: &impl Fn(&Path) -> Option<&'a [Entry]>,
            path: &Path,
            depth: usize,
            ignored_ancestor: bool,
            continuing_guides: u16,
            parent: Option<usize>,
            expanded: &BTreeSet<PathBuf>,
            rows: &mut Vec<TreeRow>,
        ) {
            if let Some(children) = children_of(path) {
                for (index, entry) in children.iter().enumerate() {
                    let guides = file_tree::TreeGuides::new(
                        continuing_guides,
                        depth,
                        index + 1 == children.len(),
                    );
                    let open = entry.directory && expanded.contains(&entry.path);
                    let row = rows.len();
                    rows.push(TreeRow {
                        entry: entry.clone(),
                        depth,
                        parent,
                        subtree_end: row + 1,
                        expanded: open,
                        dimmed: entry.ignored && !ignored_ancestor,
                        guides,
                    });
                    if open {
                        visit(
                            children_of,
                            &entry.path,
                            depth + 1,
                            ignored_ancestor || entry.ignored,
                            guides.continuing(),
                            Some(row),
                            expanded,
                            rows,
                        );
                        rows[row].subtree_end = rows.len();
                    }
                }
            }
        }
        let mut rows = Vec::new();
        if self.view == WorkspaceView::Docs {
            visit(
                &|path| {
                    self.docs_state
                        .docs_tree
                        .children
                        .get(path)
                        .map(Vec::as_slice)
                },
                Path::new(""),
                0,
                false,
                0,
                None,
                &self.docs_state.docs_expanded,
                &mut rows,
            );
        } else if let Some(repo) = self
            .repository_snapshot
            .as_ref()
            .or(self.repository.as_ref())
        {
            visit(
                &|path| repo.children.get(path).map(Vec::as_slice),
                Path::new(""),
                0,
                false,
                0,
                None,
                &self.expanded,
                &mut rows,
            );
        }
        self.rows = Rc::new(rows);
    }

    pub(super) fn tree_click(
        &mut self,
        entry: Entry,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view == WorkspaceView::Editor {
            let secondary = if cfg!(target_os = "macos") {
                event.modifiers().platform
            } else {
                event.modifiers().control
            };
            let shift = event.modifiers().shift;
            if shift {
                let anchor = self
                    .tree
                    .tree_selection_anchor
                    .clone()
                    .filter(|path| self.rows.iter().any(|row| &row.entry.path == path))
                    .or_else(|| self.current_single_tree_selection(window))
                    .unwrap_or_else(|| entry.path.clone());
                let anchor_index = self.rows.iter().position(|row| row.entry.path == anchor);
                let target_index = self
                    .rows
                    .iter()
                    .position(|row| row.entry.path == entry.path);
                if let (Some(start), Some(end)) = (anchor_index, target_index) {
                    let (lo, hi) = if start <= end {
                        (start, end)
                    } else {
                        (end, start)
                    };
                    if !secondary {
                        self.tree.tree_selection.clear();
                    }
                    for row in &self.rows[lo..=hi] {
                        if !row.entry.path.as_os_str().is_empty() {
                            self.tree.tree_selection.insert(row.entry.path.clone());
                        }
                    }
                } else {
                    if !secondary {
                        self.tree.tree_selection.clear();
                    }
                    if !entry.path.as_os_str().is_empty() {
                        self.tree.tree_selection.insert(entry.path.clone());
                    }
                }
                self.tree.tree_selection_anchor = Some(anchor);
                self.focus_tree_preserving_selection(entry.path, window, cx);
                return;
            }
            if secondary {
                if self.tree.tree_selection.is_empty()
                    && let Some(current) = self.current_single_tree_selection(window)
                {
                    self.tree.tree_selection.insert(current);
                }
                if !self.tree.tree_selection.remove(&entry.path) {
                    if !entry.path.as_os_str().is_empty() {
                        self.tree.tree_selection.insert(entry.path.clone());
                    }
                    self.tree.tree_selection_anchor = Some(entry.path.clone());
                } else if self.tree.tree_selection.is_empty() {
                    self.tree.tree_selection_anchor = None;
                }
                self.focus_tree_preserving_selection(entry.path, window, cx);
                return;
            }
            self.tree.tree_selection.clear();
            self.tree.tree_selection_anchor =
                (!entry.path.as_os_str().is_empty()).then(|| entry.path.clone());
        }
        let openable_file = entry.is_openable_file() && !self.is_legacy_ssh_symlink(&entry);
        if self.view == WorkspaceView::Docs
            || (self.view == WorkspaceView::Editor
                && (!openable_file || !audio_preview::is_audio(&entry.path)))
        {
            if event.click_count() < 2 {
                self.focus_tree(entry.path.clone(), window, cx);
            } else if self.tree.tree_focus.is_focused(window) {
                self.focus.focus(window, cx);
            }
        }
        if entry.directory {
            self.toggle_tree_directory(entry.path, window, cx);
        } else if !openable_file {
        } else if self.view == WorkspaceView::Editor && audio_preview::is_audio(&entry.path) {
            if event.click_count() < 2 {
                self.preview_audio(entry.path, window, cx);
            }
        } else if self.view == WorkspaceView::Docs {
            self.navigate_document(entry.path, None, window, cx);
        } else {
            self.open_file(entry.path, preview_click(event), window, cx);
        }
    }

    pub(super) fn toggle_tree_directory(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tree_motion.get_mut().start();
        let expanded = if self.view == WorkspaceView::Docs {
            &mut self.docs_state.docs_expanded
        } else {
            &mut self.expanded
        };
        let collapsed = expanded.remove(&path);
        if !collapsed {
            expanded.insert(path.clone());
            if self.view == WorkspaceView::Editor {
                self.load_expanded_tree_directories(window, cx);
            }
        } else {
            let reveal = if self.view == WorkspaceView::Docs {
                &mut self.docs_state.docs_tree_reveal
            } else {
                &mut self.tree.tree_reveal
            };
            if reveal
                .as_ref()
                .is_some_and(|reveal| reveal.starts_with(&path))
            {
                *reveal = None;
            }
        }
        self.rebuild_tree();
        if collapsed && self.view == WorkspaceView::Editor {
            self.prune_tree_selection_to_rows();
        }
        if self
            .tree
            .tree_edit
            .as_ref()
            .is_some_and(|edit| edit.row(&self.rows).is_none())
            && !self.tree_busy
        {
            self.finish_tree_edit(window, cx);
        }
        cx.notify();
    }
}

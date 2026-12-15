use super::*;
use crate::{
    language::worktree::CONFIG_PATH,
    remote::Request,
    repository::Repository,
    workspace::{toast, untitled},
};

pub(in crate::workspace) struct WorktreeLanguageState {
    reload: Task<()>,
    prompted: bool,
    configured: bool,
    pub(super) error: Option<String>,
}

impl Default for WorktreeLanguageState {
    fn default() -> Self {
        Self {
            reload: Task::ready(()),
            prompted: false,
            configured: false,
            error: None,
        }
    }
}

impl Workspace {
    pub(in crate::workspace) fn refresh_worktree_language(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self
            .repository
            .clone()
            .filter(|_| self.lsp.startup_lsp.enabled)
        else {
            return;
        };
        let trusted = self.session.worktree_lsp_trusted;
        let previous = repo.worktree_lsp.read().unwrap().clone();
        let defaults = self.lsp.startup_lsp.clone();
        let paths: Vec<_> = self
            .files
            .values()
            .filter(|file| {
                !file.large_file && !file.path.is_absolute() && !untitled::is_untitled(&file.path)
            })
            .map(|file| {
                (
                    file.path.clone(),
                    file.editor.entity_id(),
                    self.effective_lsp_language(&file.path, file),
                )
            })
            .collect();
        let reading = {
            let repo = repo.clone();
            cx.background_spawn(async move {
                let config = read_config(&repo, &defaults);
                let next = match &config {
                    Ok(config) if trusted => Some(config.clone()),
                    Ok(_) => Some(WorktreeLsp::default()),
                    Err(_) if trusted => None,
                    Err(_) => Some(WorktreeLsp::default()),
                };
                let update = next.filter(|next| next != previous.as_ref()).map(|next| {
                    let projects = paths
                        .into_iter()
                        .map(|(path, editor, language)| {
                            let project = ServerProject::with_config(
                                &repo,
                                &path,
                                &next,
                                language.as_deref(),
                            );
                            (path, editor, language, project)
                        })
                        .collect::<Vec<_>>();
                    (Arc::new(next), projects)
                });
                (config, update)
            })
        };
        self.lsp.worktree_language.reload = cx.spawn_in(window, async move |this, cx| {
            let (config, update) = reading.await;
            _ = this.update_in(cx, |this, window, cx| {
                if !this
                    .repository
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &repo))
                    || this.session.worktree_lsp_trusted != trusted
                {
                    return;
                }
                match config {
                    Ok(config) => {
                        this.lsp.worktree_language.error = None;
                        this.lsp.worktree_language.configured = !config.is_empty();
                        if !trusted && !config.is_empty() && !this.lsp.worktree_language.prompted {
                            this.prompt_worktree_language_trust(window, cx);
                        }
                    }
                    Err(error) => {
                        let error = format!("{error:#}");
                        if this.lsp.worktree_language.error.as_ref() != Some(&error) {
                            toast::error(window, cx, error.clone());
                            this.lsp.worktree_language.error = Some(error);
                        }
                    }
                }
                if let Some((next, projects)) = update {
                    let projects: Vec<_> = projects
                        .into_iter()
                        .filter_map(|(path, editor, language, project)| {
                            this.files
                                .get(&path)
                                .is_some_and(|file| {
                                    file.editor.entity_id() == editor
                                        && this.effective_lsp_language(&path, file) == language
                                })
                                .then_some((path, project))
                        })
                        .collect();
                    let resolved: HashSet<_> =
                        projects.iter().map(|(path, _)| path.clone()).collect();
                    *repo.worktree_lsp.write().unwrap() = next.clone();
                    this.apply_worktree_projects(&next, projects, cx);
                    let unresolved: Vec<_> = this
                        .files
                        .keys()
                        .filter(|path| {
                            !path.is_absolute()
                                && !untitled::is_untitled(path)
                                && !resolved.contains(*path)
                        })
                        .cloned()
                        .collect();
                    for path in unresolved {
                        this.resolve_file_language_service(&path, cx);
                    }
                }
                if this.lsp.worktree_language.configured && this.repository_watch_pending {
                    this.repository_watch_pending = false;
                    this.watch_repository(window, cx);
                }
                cx.notify();
            });
        });
    }

    fn prompt_worktree_language_trust(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = self.repository.clone() else {
            return;
        };
        self.lsp.worktree_language.prompted = true;
        let prompt = window.prompt(
            PromptLevel::Warning,
            &t!("lsp.worktree_trust_title"),
            Some(&t!(
                "lsp.worktree_trust_detail",
                root = paths::display(&repo.root)
            )),
            &[
                PromptButton::new(t!("common.cancel")),
                PromptButton::new(t!("lsp.trust_worktree")),
            ],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if prompt.await.ok() == Some(1) {
                _ = this.update_in(cx, |this, window, cx| {
                    if this
                        .repository
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &repo))
                    {
                        this.set_worktree_language_trust(true, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn set_worktree_language_trust(
        &mut self,
        trusted: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session.worktree_lsp_trusted = trusted;
        self.window_session.session_revision += 1;
        self.refresh_worktree_language(window, cx);
    }

    pub(super) fn worktree_language_controls(
        &self,
        workspace: WeakEntity<Self>,
        colors: Palette,
    ) -> Option<impl IntoElement> {
        let trusted = self.session.worktree_lsp_trusted;
        if !self.lsp.worktree_language.configured
            && !trusted
            && self.lsp.worktree_language.error.is_none()
        {
            return None;
        }
        Some(
            v_flex()
                .gap_2()
                .when_some(self.lsp.worktree_language.error.clone(), |panel, error| {
                    panel.child(last_error(error, colors))
                })
                .when(self.lsp.worktree_language.configured || trusted, |panel| {
                    panel.child(
                        action_button("worktree-language-trust")
                            .small()
                            .secondary()
                            .label(if trusted {
                                t!("lsp.revoke_worktree_trust")
                            } else {
                                t!("lsp.trust_worktree")
                            })
                            .on_click(move |_, window, cx| {
                                _ = workspace.update(cx, |this, cx| {
                                    if trusted {
                                        this.set_worktree_language_trust(false, window, cx);
                                    } else {
                                        this.prompt_worktree_language_trust(window, cx);
                                    }
                                });
                            }),
                    )
                }),
        )
    }

    fn apply_worktree_projects(
        &mut self,
        config: &WorktreeLsp,
        projects: Vec<(PathBuf, Option<ServerProject>)>,
        cx: &mut Context<Self>,
    ) {
        let mut previous = HashSet::new();
        let mut changed = Vec::new();
        for (path, project) in projects {
            let old_key = self
                .files
                .get(&path)
                .filter(|file| file.server_project != project)
                .and_then(|file| {
                    file.server_project
                        .as_ref()
                        .map(|old| self.registry_key(&old.key))
                });
            if let Some(file) = self.files.get_mut(&path)
                && file.server_project != project
            {
                if let Some(old_rkey) = old_key {
                    previous.insert(old_rkey);
                }
                file.server_project = project;
                changed.push(path);
            }
        }
        let in_use: HashSet<_> = self
            .files
            .values()
            .filter_map(|file| {
                file.server_project
                    .as_ref()
                    .map(|project| self.registry_key(&project.key))
            })
            .collect();
        self.sync_lsp_registry(cx);
        let ws_id = cx.entity_id();
        cx.update_global::<LspRegistry, _>(|registry, _| {
            let obsolete_keys: Vec<_> = registry
                .entries
                .iter()
                .filter_map(|(rkey, entry)| {
                    let obsolete = match &rkey.key.server {
                        ServiceServer::Worktree(server) => {
                            config.entry(&server.0.entry.id).is_none_or(|entry| {
                                !entry.enabled() || entry.fingerprint != server.0.fingerprint
                            })
                        }
                        _ => false,
                    };
                    let other_attached = entry
                        .attachments
                        .iter()
                        .any(|(&id, att)| id != ws_id && att.workspace.upgrade().is_some());
                    (!other_attached
                        && !in_use.contains(rkey)
                        && (obsolete || previous.contains(rkey)))
                    .then(|| rkey.clone())
                })
                .collect();
            for rkey in obsolete_keys {
                if let Some(entry) = registry.entries.remove(&rkey)
                    && let LanguageService::Session { client, .. } = entry.service
                {
                    client.stop();
                    registry.retiring.push((
                        rkey.key.server_id().to_owned(),
                        rkey.domain.clone(),
                        client.stopped(),
                    ));
                }
            }
        });
        for path in changed {
            let key = self.files[&path]
                .server_project
                .as_ref()
                .map(|project| project.key.clone());
            if let Some(key) = key.filter(|key| self.language_service(key, cx).is_none()) {
                self.start_language_service(&key, cx);
            } else {
                self.connect_file_to_language_service(&path, cx);
            }
        }
    }
}

pub(in crate::workspace) fn read_config(
    repo: &Repository,
    defaults: &crate::config::Lsp,
) -> anyhow::Result<WorktreeLsp> {
    if let Some(ssh) = &repo.ssh {
        if ssh.supports_worktree_lsp() {
            return ssh.call(Request::WorktreeLspConfig);
        }
        if let Some(bytes) = repo.bytes_if_present(Path::new(CONFIG_PATH))?
            && crate::language::worktree::has_entries(&bytes)
        {
            anyhow::bail!("{}", t!("lsp.worktree_helper_upgrade"));
        }
        return Ok(WorktreeLsp::default());
    }
    WorktreeLsp::load(&repo.root, |server| {
        let (command, source) = server
            .local_command(&defaults.server(server).command)
            .expect("startup LSP configuration was validated");
        (command, matches!(source, CommandSource::Path))
    })
}

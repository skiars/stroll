use super::*;
use crate::repository::{Location, Worktree, local_worktrees, project_name};
use crate::workspace::worktree_marker;

const WORKTREE_CACHE_AGE: Duration = Duration::from_secs(15);
const WORKTREE_LOOKUP_DELAY: Duration = Duration::from_millis(100);

#[derive(Default)]
pub(super) struct ProjectResults {
    repositories: Vec<ProjectRepository>,
    worktrees: Vec<ProjectWorktree>,
    repository: Option<usize>,
    worktree: Option<usize>,
    manual_worktree: Option<PathBuf>,
    repo_scroll: UniformListScrollHandle,
    worktree_scroll: UniformListScrollHandle,
    cache: HashMap<PathBuf, WorktreeSnapshot>,
    lookup: Option<(PathBuf, Task<()>)>,
}

struct ProjectRepository {
    key: PathBuf,
    root: PathBuf,
    title: String,
    current: bool,
}

struct ProjectWorktree {
    root: PathBuf,
    title: String,
    main: bool,
    current: bool,
    available: bool,
    remembered: bool,
}

#[derive(Clone, Copy)]
enum ProjectRowBadge {
    Current,
    Unavailable,
}

impl ProjectRowBadge {
    fn label(self) -> String {
        match self {
            Self::Current => t!("locator.current_worktree"),
            Self::Unavailable => t!("repository.missing_directory"),
        }
        .into_owned()
    }
}

struct WorktreeSnapshot {
    loaded: Instant,
    trees: Option<Vec<Worktree>>,
    remembered_root: PathBuf,
    preferred: PathBuf,
    error: Option<String>,
}

impl ProjectResults {
    pub(super) fn clear(&mut self) {
        *self = Self {
            cache: std::mem::take(&mut self.cache),
            ..Self::default()
        };
    }

    fn repository(&self) -> Option<&ProjectRepository> {
        self.repository
            .and_then(|index| self.repositories.get(index))
    }

    pub(super) fn selected_worktree(&self) -> Option<usize> {
        self.worktree
    }

    #[cfg(test)]
    pub(super) fn selected_worktree_root(&self) -> Option<&Path> {
        self.worktree
            .map(|index| self.worktrees[index].root.as_path())
    }
}

impl ProjectRepository {
    fn matches(&self, query: &str) -> bool {
        project_matches(query, &[&self.title, &paths::display(&self.root)])
    }
}

fn project_matches(query: &str, fields: &[&str]) -> bool {
    let text = fields.join("\n").to_lowercase().replace('\\', "/");
    query.split_whitespace().all(|term| text.contains(term))
}

impl Workspace {
    pub(in crate::workspace) fn project_locator_active(&self) -> bool {
        self.locator.open && self.locator.mode == Mode::Projects
    }

    pub(in crate::workspace) fn cache_current_project_worktrees(&mut self, trees: &[Worktree]) {
        if let Some(repo) = &self.repository {
            self.locator.projects.cache.insert(
                repo.common_dir.clone(),
                WorktreeSnapshot {
                    loaded: Instant::now(),
                    trees: Some(trees.to_vec()),
                    remembered_root: repo.root.clone(),
                    preferred: repo.root.clone(),
                    error: None,
                },
            );
        }
    }

    pub(in crate::workspace) fn refresh_project_locator(&mut self, cx: &mut Context<Self>) {
        if !self.project_locator_active() {
            return;
        }
        let Some(repo) = &self.repository else { return };
        let mut repositories = vec![ProjectRepository {
            key: repo.common_dir.clone(),
            root: repo.root.clone(),
            title: project_name(&repo.root, &repo.common_dir),
            current: true,
        }];
        repositories.extend(self.quick_recents().map(|recent| ProjectRepository {
            key: recent.common_dir.clone(),
            root: recent.root.clone(),
            title: recent.name(),
            current: false,
        }));
        let query = self.project_query();
        let current_branch = repo.branch.as_str();
        let projects = &mut self.locator.projects;
        projects
            .cache
            .retain(|key, _| repositories.iter().any(|repo| repo.key == *key));
        repositories.retain(|repo| {
            repo.matches(&query)
                || projects
                    .cache
                    .get(&repo.key)
                    .and_then(|snapshot| snapshot.trees.as_ref())
                    .is_some_and(|trees| {
                        trees.iter().any(|tree| {
                            project_matches(
                                &query,
                                &[&repo.title, &tree.reference, &paths::display(&tree.root)],
                            )
                        })
                    })
                || repo.current && project_matches(&query, &[&repo.title, current_branch])
        });
        let previous = projects.repository();
        let repository = previous
            .and_then(|previous| {
                repositories
                    .iter()
                    .position(|repo| repo.key == previous.key)
            })
            .or_else(|| (!repositories.is_empty()).then_some(0));
        let same_repository = previous
            .zip(repository)
            .is_some_and(|(previous, index)| previous.key == repositories[index].key);
        let reveal = projects.repository != repository || !same_repository;
        projects.repositories = repositories;
        projects.repository = repository;
        if !same_repository {
            projects.manual_worktree = None;
        }
        if reveal {
            if let Some(index) = repository {
                self.locator
                    .projects
                    .repo_scroll
                    .scroll_to_item(index, ScrollStrategy::Nearest);
            } else {
                self.locator
                    .projects
                    .repo_scroll
                    .0
                    .borrow_mut()
                    .base_handle
                    .set_offset(point(px(0.), px(0.)));
            }
        }
        self.update_project_worktrees(cx);
        self.schedule_project_worktrees(false, cx);
    }

    fn project_query(&self) -> String {
        self.locator_tab()
            .query
            .query
            .to_lowercase()
            .replace('\\', "/")
    }

    fn update_project_worktrees(&mut self, cx: &mut Context<Self>) {
        let query = self.project_query();
        let projects = &mut self.locator.projects;
        let mut worktrees = Vec::new();
        let mut selected = None;
        if let Some(repository) = projects.repository() {
            let snapshot = projects.cache.get(&repository.key);
            let trees = snapshot.and_then(|snapshot| snapshot.trees.as_deref());
            let remembered_snapshot =
                snapshot.filter(|snapshot| snapshot.remembered_root == repository.root);
            let unfiltered = repository.matches(&query);
            if let Some(trees) = trees {
                worktrees.extend(
                    trees
                        .iter()
                        .filter(|tree| {
                            unfiltered
                                || project_matches(
                                    &query,
                                    &[
                                        &repository.title,
                                        &tree.reference,
                                        &paths::display(&tree.root),
                                    ],
                                )
                        })
                        .map(|tree| ProjectWorktree {
                            root: tree.root.clone(),
                            title: tree.reference.clone(),
                            main: tree.main,
                            current: repository.current && tree.root == repository.root,
                            available: tree.available,
                            remembered: false,
                        }),
                );
            }
            if repository.current
                && !trees.is_some_and(|trees| trees.iter().any(|tree| tree.root == repository.root))
            {
                let branch = self
                    .repository
                    .as_ref()
                    .map(|repo| repo.branch.as_str())
                    .unwrap_or_default();
                if unfiltered
                    || project_matches(
                        &query,
                        &[&repository.title, branch, &paths::display(&repository.root)],
                    )
                {
                    worktrees.insert(
                        0,
                        ProjectWorktree {
                            root: repository.root.clone(),
                            title: if branch.is_empty() {
                                repository.title.clone()
                            } else {
                                branch.to_owned()
                            },
                            main: false,
                            current: true,
                            available: true,
                            remembered: false,
                        },
                    );
                }
            } else if !repository.current
                && unfiltered
                && (trees.is_none()
                    || remembered_snapshot.is_none()
                        && !worktrees.iter().any(|tree| tree.root == repository.root))
            {
                worktrees.insert(
                    0,
                    ProjectWorktree {
                        root: repository.root.clone(),
                        title: t!("locator.last_worktree").into_owned(),
                        main: false,
                        current: false,
                        available: true,
                        remembered: true,
                    },
                );
            }
            let find = |path: &Path| {
                worktrees
                    .iter()
                    .position(|tree| tree.available && tree.root == path)
            };
            selected = projects
                .manual_worktree
                .as_deref()
                .and_then(find)
                .or_else(|| find(&repository.root))
                .or_else(|| remembered_snapshot.and_then(|snapshot| find(&snapshot.preferred)))
                .or_else(|| {
                    let main = trees?.iter().find(|tree| tree.main && tree.available)?;
                    find(&main.root)
                })
                .or_else(|| worktrees.iter().position(|tree| tree.available));
        }
        let previous = projects
            .worktree
            .and_then(|index| projects.worktrees.get(index));
        let target = selected.and_then(|index| worktrees.get(index));
        if projects.worktree != selected
            || previous.map(|tree| &tree.root) != target.map(|tree| &tree.root)
        {
            if let Some(index) = selected {
                projects
                    .worktree_scroll
                    .scroll_to_item(index, ScrollStrategy::Nearest);
            } else {
                projects
                    .worktree_scroll
                    .0
                    .borrow_mut()
                    .base_handle
                    .set_offset(point(px(0.), px(0.)));
            }
        }
        projects.worktree = selected;
        projects.worktrees = worktrees;
        self.notify_locator(cx);
    }

    pub(super) fn schedule_project_worktrees(&mut self, force: bool, cx: &mut Context<Self>) {
        let projects = &mut self.locator.projects;
        let Some(repository) = projects.repository().filter(|repo| !repo.current) else {
            projects.lookup = None;
            return;
        };
        let key = repository.key.clone();
        let root = repository.root.clone();
        if projects
            .lookup
            .as_ref()
            .is_some_and(|(pending, _)| pending == &key)
        {
            return;
        }
        projects.lookup = None;
        if !force
            && projects.cache.get(&key).is_some_and(|cache| {
                cache.remembered_root == root && cache.loaded.elapsed() < WORKTREE_CACHE_AGE
            })
        {
            return;
        }
        let remote = crate::remote::SshTarget::parse(&root)
            .ok()
            .flatten()
            .is_some();
        let connected = self
            .recent_ssh_repositories
            .iter()
            .find(|repo| {
                repo.common_dir == key
                    && repo.ssh.as_ref().is_some_and(|ssh| ssh.failure().is_none())
            })
            .cloned();
        if remote && connected.is_none() {
            return;
        }
        let store = self.store.clone();
        let recent = self
            .quick_recents()
            .find(|recent| recent.common_dir == key)
            .cloned();
        let lookup = cx.spawn({
            let key = key.clone();
            async move |this, cx| {
                cx.background_executor().timer(WORKTREE_LOOKUP_DELAY).await;
                let common_dir = key.clone();
                let remembered_root = root.clone();
                let (preferred, result) = cx
                    .background_spawn(async move {
                        let preferred = if remote {
                            root
                        } else {
                            store
                                .resolve_saved_worktree(&root)
                                .ok()
                                .flatten()
                                .unwrap_or(root)
                        };
                        let mut result = if let Some(repo) = connected {
                            repo.worktrees()
                        } else {
                            local_worktrees(&preferred).or_else(|error| {
                                common_dir
                                    .parent()
                                    .filter(|_| {
                                        common_dir.file_name().is_some_and(|name| name == ".git")
                                    })
                                    .ok_or(error)
                                    .and_then(local_worktrees)
                            })
                        };
                        if let (Ok(trees), Some(recent)) = (&mut result, recent) {
                            recent.sort_worktrees(trees, remote);
                        }
                        (preferred, result)
                    })
                    .await;
                _ = this.update(cx, |this, cx| {
                    let projects = &mut this.locator.projects;
                    projects.lookup = None;
                    let snapshot = projects
                        .cache
                        .entry(key)
                        .or_insert_with(|| WorktreeSnapshot {
                            loaded: Instant::now(),
                            trees: None,
                            remembered_root: remembered_root.clone(),
                            preferred: preferred.clone(),
                            error: None,
                        });
                    snapshot.loaded = Instant::now();
                    if snapshot.remembered_root != remembered_root {
                        snapshot.trees = None;
                    }
                    snapshot.remembered_root = remembered_root;
                    match result {
                        Ok(trees) => {
                            snapshot.preferred = preferred;
                            snapshot.trees = Some(trees);
                            snapshot.error = None;
                        }
                        Err(error) => {
                            snapshot.error = Some(
                                t!("repository.worktrees_failed", error = format!("{error:#}"))
                                    .into_owned(),
                            )
                        }
                    }
                    this.refresh_project_locator(cx);
                });
            }
        });
        self.locator.projects.lookup = Some((key, lookup));
        self.notify_locator(cx);
    }

    pub(super) fn move_project_selection(&mut self, previous: bool, cx: &mut Context<Self>) {
        let projects = &self.locator.projects;
        let Some(index) = projects.repository else {
            return;
        };
        let next = if previous {
            index.saturating_sub(1)
        } else {
            (index + 1).min(projects.repositories.len() - 1)
        };
        self.select_project_repository(next, cx);
    }

    fn select_project_repository(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.locator.projects.repository == Some(index) {
            return;
        }
        self.locator.projects.repository = Some(index);
        self.locator.projects.manual_worktree = None;
        self.locator.error = None;
        self.locator
            .projects
            .repo_scroll
            .scroll_to_item(index, ScrollStrategy::Nearest);
        self.update_project_worktrees(cx);
        self.schedule_project_worktrees(false, cx);
    }

    pub(super) fn move_project_worktree(&mut self, previous: bool, cx: &mut Context<Self>) {
        let projects = &mut self.locator.projects;
        let Some(index) = projects.worktree else {
            return;
        };
        let next = if previous {
            projects.worktrees[..index]
                .iter()
                .rposition(|tree| tree.available)
        } else {
            projects.worktrees[index + 1..]
                .iter()
                .position(|tree| tree.available)
                .map(|next| index + 1 + next)
        };
        if let Some(next) = next {
            projects.worktree = Some(next);
            projects.manual_worktree = Some(projects.worktrees[next].root.clone());
            projects
                .worktree_scroll
                .scroll_to_item(next, ScrollStrategy::Nearest);
            self.notify_locator_project_worktrees(cx);
        }
    }

    pub(super) fn open_locator_project(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.project_locator_active()
            || self.repository_ui.opening.is_some()
            || self.tab_bar.confirming_close
            || !self.saving.is_empty()
        {
            return;
        }
        let projects = &self.locator.projects;
        let Some(repository) = projects.repository() else {
            return;
        };
        let Some(tree) = projects.worktrees.get(index).filter(|tree| tree.available) else {
            return;
        };
        if tree.current {
            self.close_locator(true, window, cx);
            return;
        }
        let root = tree.root.clone();
        let remembered = tree.remembered || (!repository.current && root == repository.root);
        self.locator.error = None;
        if remembered {
            self.select_recent_repository(root, false, true, window, cx);
        } else {
            self.open_repository_inner(
                Location { root, file: None },
                None,
                crate::workspace::RepositoryOpen::Locator { remembered: false },
                window,
                cx,
            );
        }
        self.notify_locator(cx);
    }

    pub(in crate::workspace) fn locator_project_open_failed(
        &mut self,
        error: anyhow::Error,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.project_locator_active() {
            self.locator.error = Some(format!("{error:#}"));
            self.notify_locator(cx);
        } else {
            self.show_error(error, window, cx);
        }
    }

    pub(super) fn locator_project_status(&self) -> String {
        if self.repository_ui.opening.is_some() {
            return t!("repository.opening").into_owned();
        }
        let projects = &self.locator.projects;
        let Some(repo) = projects.repository() else {
            return t!("locator.projects_empty").into_owned();
        };
        if repo.current {
            if self.repository_ui.worktrees_loading {
                return t!("repository.loading_worktrees").into_owned();
            }
            if let Some(error) = &self.repository_ui.worktree_error {
                return error.clone();
            }
        } else {
            if projects.lookup.is_some() {
                return t!("repository.loading_worktrees").into_owned();
            }
            if let Some(error) = projects
                .cache
                .get(&repo.key)
                .and_then(|cache| cache.error.as_ref())
            {
                return error.clone();
            }
        }
        if projects.worktrees.is_empty() {
            t!("locator.worktrees_empty").into_owned()
        } else {
            String::new()
        }
    }

    pub(super) fn locator_project_repositories(
        &self,
        workspace: WeakEntity<Self>,
        colors: Palette,
    ) -> impl IntoElement {
        let projects = &self.locator.projects;
        let inputs = self.locator.inputs();
        let count = projects.repositories.len();
        let list = uniform_list("locator-project-repositories-list", count, {
            let workspace = workspace.clone();
            move |range, _, cx| {
                workspace
                    .read_with(cx, |this, _| {
                        let projects = &this.locator.projects;
                        range
                            .filter_map(|index| {
                                let repo = projects.repositories.get(index)?;
                                let ws = workspace.clone();
                                Some(
                                    project_row(
                                        ("locator-project-repository", index),
                                        colors,
                                        IconName::FolderGit2,
                                        repo.title.clone(),
                                        paths::display(&repo.root),
                                        projects.repository == Some(index),
                                        true,
                                        repo.current.then_some(ProjectRowBadge::Current),
                                        None,
                                    )
                                    .on_click(
                                        move |event: &ClickEvent, window, cx| {
                                            _ = ws.update(cx, |this, cx| {
                                                this.select_project_repository(index, cx);
                                                if event.click_count() >= 2 {
                                                    this.locator_accept(window, cx);
                                                }
                                            });
                                        },
                                    ),
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            }
        });
        project_column(
            "locator-project-repositories",
            t!("locator.repositories").into_owned(),
            t!("locator.repository_keys").into_owned(),
            false,
            inputs
                .project_results_focus
                .clone()
                .tab_stop(projects.repository.is_some()),
            &projects.repo_scroll,
            colors,
            list,
        )
    }

    pub(super) fn locator_project_worktrees(
        &self,
        workspace: WeakEntity<Self>,
        colors: Palette,
    ) -> impl IntoElement {
        let projects = &self.locator.projects;
        let inputs = self.locator.inputs();
        let count = projects.worktrees.len();
        let list = uniform_list("locator-project-worktrees-list", count, {
            let workspace = workspace.clone();
            move |range, _, cx| {
                workspace
                    .read_with(cx, |this, _| {
                        let projects = &this.locator.projects;
                        let opening = this.repository_ui.opening.is_some();
                        range
                            .filter_map(|index| {
                                let tree = projects.worktrees.get(index)?;
                                let available = tree.available && !opening;
                                let badge = if tree.current {
                                    Some(ProjectRowBadge::Current)
                                } else if !tree.available {
                                    Some(ProjectRowBadge::Unavailable)
                                } else {
                                    None
                                };
                                let ws = workspace.clone();
                                Some(
                                    project_row(
                                        ("locator-project-worktree", index),
                                        colors,
                                        IconName::GitBranch,
                                        tree.title.clone(),
                                        paths::display(&tree.root),
                                        projects.worktree == Some(index),
                                        available,
                                        badge,
                                        Some(tree.main),
                                    )
                                    .when(available, |row| {
                                        row.on_click(move |_, window, cx| {
                                            _ = ws.update(cx, |this, cx| {
                                                this.open_locator_project(index, window, cx);
                                            });
                                        })
                                    }),
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            }
        });
        project_column(
            "locator-project-worktrees",
            t!("repository.worktrees").into_owned(),
            t!("locator.worktree_keys").into_owned(),
            true,
            inputs
                .project_worktrees_focus
                .clone()
                .tab_stop(!projects.worktrees.is_empty()),
            &projects.worktree_scroll,
            colors,
            list,
        )
    }
}

fn project_column(
    id: &'static str,
    title: String,
    keys: String,
    alt: bool,
    focus: FocusHandle,
    scroll: &UniformListScrollHandle,
    colors: Palette,
    list: UniformList,
) -> Stateful<Div> {
    v_flex()
        .id(id)
        .debug_selector(move || id.into())
        .partial_repaint()
        .role(Role::ListBox)
        .aria_label(format!("{title}. {keys}"))
        .track_focus(&focus)
        .size_full()
        .min_w_0()
        .min_h_0()
        .child(
            h_flex()
                .flex_none()
                .justify_between()
                .h(px(26.))
                .px_3()
                .gap_1()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(colors.muted)
                        .child(title),
                )
                .child(
                    h_flex()
                        .flex_none()
                        .gap_1()
                        .text_color(colors.muted)
                        .when(alt, |hint| {
                            hint.child(
                                div()
                                    .px_1()
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(locator_border(colors))
                                    .text_size(px(11.))
                                    .child("Alt"),
                            )
                        })
                        .child(icon(IconName::ArrowUp, colors.muted, 12.))
                        .child(icon(IconName::ArrowDown, colors.muted, 12.)),
                ),
        )
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(
                    div()
                        .size_full()
                        .px_2()
                        .pb_2()
                        .child(list.size_full().track_scroll(scroll)),
                )
                .child(
                    div().absolute().inset_0().child(
                        popup_scrollbar(scroll)
                            .id(SharedString::from(format!("{id}-scrollbar")))
                            .viewport_from_layout(),
                    ),
                ),
        )
}

fn project_row(
    id: (&'static str, usize),
    colors: Palette,
    glyph: IconName,
    title: String,
    path: String,
    selected: bool,
    available: bool,
    badge: Option<ProjectRowBadge>,
    worktree_main: Option<bool>,
) -> Stateful<Div> {
    let badge_text = badge.map(ProjectRowBadge::label);
    let kind_text = worktree_main.map(|main| {
        if main {
            t!("repository.main_worktree")
        } else {
            t!("git.worktree_badge")
        }
        .into_owned()
    });
    let mut parts = vec![title.as_str()];
    if let Some(kind) = kind_text.as_deref() {
        parts.push(kind);
    }
    parts.push(path.as_str());
    if let Some(badge) = badge_text.as_deref() {
        parts.push(badge);
    }
    let label = parts.join(" · ");
    h_flex()
        .id(id)
        .debug_selector(move || format!("{}:{}", id.0, id.1))
        .role(Role::ListBoxOption)
        .aria_label(label)
        .aria_selected(selected)
        .w_full()
        .h(px(48.))
        .flex_none()
        .relative()
        .gap_2()
        .px(px(10.))
        .py(px(5.))
        .when(available, |row| {
            row.cursor_pointer()
                .hover(|style| style.bg(locator_hover(colors)))
        })
        .when(!selected, |row| row.rounded(px(6.)))
        .when(selected, |row| {
            row.bg(colors.accent.alpha(0.15))
                .child(locator_selection_bar(colors))
        })
        .child(icon(glyph, colors.muted, 14.))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    h_flex()
                        .min_w_0()
                        .gap_1()
                        .child(
                            div()
                                .truncate()
                                .line_height(px(20.))
                                .when(matches!(badge, Some(ProjectRowBadge::Current)), |title| {
                                    title.flex_1().min_w_0()
                                })
                                .when(selected, |title| title.font_semibold())
                                .child(title),
                        )
                        .when_some(badge.zip(badge_text), |row, (badge, text)| {
                            row.child(
                                div()
                                    .flex_none()
                                    .text_size(px(11.))
                                    .text_color(colors.muted)
                                    .when(matches!(badge, ProjectRowBadge::Current), |badge| {
                                        badge
                                            .debug_selector(move || {
                                                format!("{}-current-badge", id.0)
                                            })
                                            .rounded_full()
                                            .px(px(6.))
                                            .line_height(px(16.))
                                            .bg(colors.accent.alpha(0.20))
                                            .text_color(colors.accent)
                                    })
                                    .child(text),
                            )
                        }),
                )
                .child(
                    div()
                        .truncate()
                        .line_height(px(16.))
                        .text_size(px(11.))
                        .text_color(colors.muted)
                        .child(path),
                ),
        )
        .when_some(worktree_main, |row, starred| {
            row.child(
                worktree_marker(starred, colors)
                    .debug_selector(move || format!("{}-marker:{}", id.0, id.1)),
            )
        })
}

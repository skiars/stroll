use std::path::Path;

use gpui_component::{ThemeStyled as _, checkbox::Checkbox};

use super::*;

const SUGGESTIONS_PER_GROUP: usize = 40;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Existing,
    New,
}

#[derive(Clone)]
pub(super) struct TreeForm {
    seed: Option<StartPoint>,
    seeded_commit: Option<(String, String)>,
    ready: bool,
    mode: Mode,
    existing: String,
    selected_existing: Option<String>,
    start: String,
    selected_start: Option<git::Branch>,
    track: bool,
    pub(super) open_after_create: bool,
    name_edited: bool,
    path_edited: bool,
    show_suggestions: bool,
    cursor: Option<usize>,
    scroll: ScrollHandle,
}

struct Suggestion<'a> {
    branch: &'a git::Branch,
    occupied: Option<&'a Path>,
}

impl TreeForm {
    pub(super) fn new(seed: Option<StartPoint>) -> Self {
        Self {
            seed,
            seeded_commit: None,
            ready: false,
            mode: Mode::Existing,
            existing: String::new(),
            selected_existing: None,
            start: "HEAD".into(),
            selected_start: None,
            track: false,
            open_after_create: true,
            name_edited: false,
            path_edited: false,
            show_suggestions: false,
            cursor: None,
            scroll: ScrollHandle::new(),
        }
    }

    fn initialize(&mut self, data: &Management) -> (String, usize) {
        self.ready = true;
        let mut focus = 0;
        let mut name = String::new();
        if let Some(seed) = self.seed.take() {
            match seed {
                StartPoint::Branch(branch) => {
                    self.start = branch.label.clone();
                    if !branch.remote
                        && data.branches.iter().any(|item| {
                            item.branch.reference == branch.reference && item.worktree.is_none()
                        })
                    {
                        self.existing = branch.label.clone();
                        self.selected_existing = Some(branch.reference.clone());
                        focus = 2;
                    } else {
                        self.mode = Mode::New;
                        focus = 1;
                        if branch.remote {
                            self.track = true;
                            name = remote_branch_name(&branch, data).into();
                            if !name_conflicts(data, &name) {
                                focus = 2;
                            }
                        }
                    }
                    self.selected_start = Some(branch);
                }
                StartPoint::Tag { reference, .. } => {
                    self.mode = Mode::New;
                    self.start = reference;
                    focus = 1;
                }
                commit @ StartPoint::Commit { .. } => {
                    let display = commit.display_label();
                    let oid = commit.oid().to_owned();
                    self.mode = Mode::New;
                    self.start = oid.clone();
                    self.seeded_commit = Some((oid, display));
                    focus = 1;
                }
            }
        } else if data.branches.iter().all(|item| item.worktree.is_some()) {
            self.mode = Mode::New;
            focus = 1;
        }
        self.show_suggestions = focus == 0;
        (name, focus)
    }

    fn existing_branch<'a>(&self, data: &'a Management) -> Option<&'a ManagedBranch> {
        if let Some(reference) = &self.selected_existing {
            return data
                .branches
                .iter()
                .find(|item| &item.branch.reference == reference);
        }
        let value = self.existing.trim();
        data.branches
            .iter()
            .find(|item| item.branch.label == value)
            .or_else(|| {
                data.branches
                    .iter()
                    .find(|item| item.branch.reference == value)
            })
    }

    fn exact_starts<'a>(&self, data: &'a Management) -> impl Iterator<Item = &'a git::Branch> {
        let query = self.start.trim();
        data.branches
            .iter()
            .map(|item| &item.branch)
            .chain(data.remote_branches())
            .filter(move |branch| branch.label == query || branch.reference == query)
    }

    fn start_branch<'a>(&'a self, data: &'a Management) -> Option<&'a git::Branch> {
        if let Some(branch) = &self.selected_start {
            return Some(branch);
        }
        let mut exact = self.exact_starts(data);
        let first = exact.next()?;
        exact.next().is_none().then_some(first)
    }

    fn suggestions<'a>(&self, data: &'a Management) -> Vec<Suggestion<'a>> {
        let query = match self.mode {
            Mode::Existing if self.selected_existing.is_some() => "",
            Mode::Existing => self.existing.trim(),
            Mode::New if self.selected_start.is_some() || self.start.trim() == "HEAD" => "",
            Mode::New => self.start.trim(),
        }
        .to_lowercase();
        let matches = |branch: &git::Branch| {
            branch.label.to_lowercase().contains(&query)
                || branch.reference.to_lowercase().contains(&query)
        };
        let rank = |branch: &git::Branch| !branch.label.to_lowercase().starts_with(&query);
        let mut local = data
            .branches
            .iter()
            .filter(|item| matches(&item.branch))
            .map(|item| Suggestion {
                branch: &item.branch,
                occupied: item.worktree.as_deref(),
            })
            .collect::<Vec<_>>();
        local.sort_by_key(|item| {
            (
                self.mode == Mode::Existing && item.occupied.is_some(),
                rank(item.branch),
                &item.branch.label,
            )
        });
        local.truncate(SUGGESTIONS_PER_GROUP);
        if self.mode == Mode::New {
            let mut remotes = data
                .remote_branches()
                .iter()
                .filter(|branch| matches(branch))
                .collect::<Vec<_>>();
            remotes.sort_by_key(|branch| (rank(branch), &branch.label));
            local.extend(
                remotes
                    .into_iter()
                    .take(SUGGESTIONS_PER_GROUP)
                    .map(|branch| Suggestion {
                        branch,
                        occupied: None,
                    }),
            );
        }
        local
    }

    fn path_error(&self, data: &Management, path: &str, ssh: bool) -> Option<&'static str> {
        if path.is_empty() {
            return None;
        }
        let absolute = if ssh {
            path.starts_with('/') || path.starts_with("~/")
        } else {
            Path::new(path).is_absolute() || Path::new(path).strip_prefix("~").is_ok()
        };
        if !absolute {
            Some("git.worktree_absolute_path")
        } else if data
            .trees
            .iter()
            .any(|item| crate::paths::display(&item.tree.root) == path)
        {
            Some("git.worktree_path_in_use")
        } else {
            None
        }
    }

    fn start_error(&self, data: &Management) -> Option<&'static str> {
        if self.mode == Mode::Existing {
            match self.existing_branch(data) {
                Some(item) if item.worktree.is_some() => Some("git.branch_checked_out"),
                None if !self.existing.trim().is_empty() && !self.show_suggestions => {
                    Some("git.worktree_branch_unavailable")
                }
                _ => None,
            }
        } else if self.selected_start.is_none() && self.exact_starts(data).nth(1).is_some() {
            Some("git.worktree_ambiguous_start")
        } else {
            None
        }
    }

    pub(super) fn operation(
        &self,
        data: &Management,
        name: &str,
        path: &str,
        ssh: bool,
    ) -> Option<ManageGit> {
        if !self.ready
            || path.is_empty()
            || self.path_error(data, path, ssh).is_some()
            || self.start_error(data).is_some()
        {
            return None;
        }
        if self.mode == Mode::Existing {
            let item = self.existing_branch(data)?;
            return Some(ManageGit::AddTree {
                path: path.into(),
                branch: item.branch.label.clone(),
                start: None,
            });
        }
        if name.is_empty() || self.start.trim().is_empty() || name_conflicts(data, name) {
            return None;
        }
        let branch = self.start_branch(data);
        let start = branch.map_or(self.start.trim(), |branch| branch.reference.as_str());
        if self.track && branch.is_some_and(|branch| branch.remote) {
            Some(ManageGit::AddTrackedTree {
                path: path.into(),
                branch: name.into(),
                upstream: start.into(),
            })
        } else {
            Some(ManageGit::AddTree {
                path: path.into(),
                branch: name.into(),
                start: Some(start.into()),
            })
        }
    }
}

pub(super) fn branch_name_conflicts<'a>(
    existing: impl IntoIterator<Item = &'a str>,
    name: &str,
) -> bool {
    let nested = |a: &str, b: &str| {
        a.strip_prefix(b)
            .is_some_and(|suffix| suffix.starts_with('/'))
    };
    !name.is_empty()
        && existing
            .into_iter()
            .any(|branch| branch == name || nested(branch, name) || nested(name, branch))
}

fn name_conflicts(data: &Management, name: &str) -> bool {
    branch_name_conflicts(
        data.branches.iter().map(|item| item.branch.label.as_str()),
        name,
    )
}

pub(super) fn remote_name_from_remotes<'a>(
    branch: &'a git::Branch,
    remotes: &'a [git::GitRemote],
) -> &'a str {
    remotes
        .iter()
        .filter(|remote| {
            branch
                .label
                .strip_prefix(&remote.name)
                .is_some_and(|suffix| suffix.starts_with('/'))
        })
        .max_by_key(|remote| remote.name.len())
        .map(|remote| remote.name.as_str())
        .or_else(|| branch.label.split_once('/').map(|(remote, _)| remote))
        .unwrap_or(&branch.label)
}

pub(super) fn remote_name<'a>(branch: &'a git::Branch, data: &'a Management) -> &'a str {
    remote_name_from_remotes(branch, &data.remotes)
}

pub(super) fn remote_branch_name_from_remotes<'a>(
    branch: &'a git::Branch,
    remotes: &[git::GitRemote],
) -> &'a str {
    branch
        .label
        .get(remote_name_from_remotes(branch, remotes).len() + 1..)
        .unwrap_or(&branch.label)
}

fn remote_branch_name<'a>(branch: &'a git::Branch, data: &Management) -> &'a str {
    remote_branch_name_from_remotes(branch, &data.remotes)
}

fn suggested_path(data: &Management, branch: &str, ssh: bool) -> Option<String> {
    if branch.is_empty() {
        return None;
    }
    let root = &data.trees.iter().find(|item| item.tree.main)?.tree.root;
    let suffix = branch.replace(['/', '\\'], "-");
    if ssh {
        let (parent, name) = root.to_str()?.rsplit_once('/')?;
        return (!name.is_empty()).then(|| format!("{parent}/{name}-{suffix}"));
    }
    Some(crate::paths::display(
        &root
            .parent()?
            .join(format!("{}-{suffix}", root.file_name()?.to_str()?)),
    ))
}

impl ManagementDialog {
    pub(super) fn initialize_tree_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(Form::Tree(tree)), Some(data)) = (&mut self.form, &self.data) else {
            return;
        };
        if tree.ready {
            return;
        }
        let (name, focus) = tree.initialize(data);
        self.fields[1].update(cx, |input, cx| input.set_value(name, window, cx));
        self.fields[2].update(cx, |input, cx| {
            input.set_placeholder(t!("git.worktree_path_hint"), window, cx);
        });
        self.update_tree_reference_input(window, cx);
        self.suggest_tree_path(window, cx);
        self.fields[focus]
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
    }

    fn update_tree_reference_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Form::Tree(tree)) = &self.form else {
            return;
        };
        let value = match tree.mode {
            Mode::Existing => &tree.existing,
            Mode::New => &tree.start,
        };
        self.fields[0].update(cx, |input, cx| {
            input.set_value(value.as_str(), window, cx);
            input.set_placeholder(t!("git.worktree_search_branch"), window, cx);
        });
    }

    fn suggest_tree_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(Form::Tree(tree)), Some(data)) = (&self.form, &self.data) else {
            return;
        };
        if tree.path_edited {
            return;
        }
        let name = self.fields[1].read(cx).value();
        let branch = match tree.mode {
            Mode::Existing => tree
                .existing_branch(data)
                .map(|item| item.branch.label.as_str()),
            Mode::New => Some(name.trim()),
        };
        let path = branch
            .and_then(|name| suggested_path(data, name, self.ssh))
            .unwrap_or_default();
        self.fields[2].update(cx, |input, cx| {
            if input.value() != path {
                input.set_value(path, window, cx);
            }
        });
    }

    pub(super) fn tree_field_event(
        &mut self,
        index: usize,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Form::Tree(tree)) = &mut self.form else {
            return;
        };
        if self.pending || self.loading || !tree.ready {
            return;
        }
        match event {
            InputEvent::Change => {
                self.error = None;
                match index {
                    0 => {
                        let value = self.fields[0].read(cx).value().to_string();
                        if tree.mode == Mode::Existing {
                            tree.existing = value;
                            tree.selected_existing = None;
                        } else {
                            tree.start = value;
                            tree.selected_start = None;
                            if let Some(data) = self.data.as_ref() {
                                let remote = tree.start_branch(data).filter(|branch| branch.remote);
                                let name = remote
                                    .map(|branch| remote_branch_name(branch, data).to_owned());
                                tree.track = remote.is_some();
                                if !tree.name_edited {
                                    self.fields[1].update(cx, |input, cx| {
                                        input.set_value(name.unwrap_or_default(), window, cx);
                                    });
                                }
                            }
                        }
                        tree.show_suggestions = true;
                        tree.cursor = None;
                        tree.scroll.set_offset(point(px(0.), px(0.)));
                    }
                    1 => tree.name_edited = true,
                    2 => tree.path_edited = true,
                    _ => return,
                }
                self.suggest_tree_path(window, cx);
            }
            InputEvent::Focus if index == 0 => tree.show_suggestions = true,
            InputEvent::Blur if index == 0 => {
                tree.show_suggestions = false;
                tree.cursor = None;
            }
            InputEvent::PressEnter { .. } if index == 0 && tree.show_suggestions => {
                let branch = self.data.as_ref().and_then(|data| {
                    let suggestions = tree.suggestions(data);
                    let choice = tree.cursor.and_then(|index| suggestions.get(index));
                    choice.map(|item| item.branch.clone()).or_else(|| {
                        let value = self.fields[0].read(cx).value();
                        let mut exact = suggestions.iter().filter(|item| {
                            item.branch.label == value.trim()
                                || item.branch.reference == value.trim()
                        });
                        let first = exact.next()?;
                        exact.next().is_none().then(|| first.branch.clone())
                    })
                });
                if let Some(branch) = branch {
                    self.choose_tree_branch(branch, window, cx);
                } else {
                    tree.show_suggestions = false;
                    tree.cursor = None;
                }
            }
            InputEvent::PressEnter { .. } => self.confirm_active_form(window, cx),
            _ => return,
        }
        cx.notify();
    }

    fn choose_tree_branch(
        &mut self,
        branch: git::Branch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(Form::Tree(tree)), Some(data)) = (&mut self.form, &self.data) else {
            return;
        };
        let focus =
            if tree.mode == Mode::Existing {
                if data.branches.iter().any(|item| {
                    item.branch.reference == branch.reference && item.worktree.is_some()
                }) {
                    return;
                }
                tree.existing = branch.label.clone();
                tree.selected_existing = Some(branch.reference.clone());
                if tree.start == "HEAD" {
                    tree.start = branch.label.clone();
                    tree.selected_start = Some(branch);
                }
                2
            } else {
                if !tree.name_edited {
                    let name = if branch.remote {
                        remote_branch_name(&branch, data)
                    } else {
                        ""
                    };
                    self.fields[1].update(cx, |input, cx| input.set_value(name, window, cx));
                }
                tree.track = branch.remote;
                tree.start = branch.label.clone();
                tree.selected_start = Some(branch);
                1
            };
        tree.show_suggestions = false;
        tree.cursor = None;
        self.error = None;
        self.update_tree_reference_input(window, cx);
        self.suggest_tree_path(window, cx);
        self.fields[focus]
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
        cx.notify();
    }

    fn tree_ref_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(Form::Tree(tree)), Some(data)) = (&mut self.form, &self.data) else {
            return;
        };
        if self.loading || self.pending || self.fields[0].read(cx).is_composing() {
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" if tree.show_suggestions => {
                self.tree_field_event(
                    0,
                    &InputEvent::PressEnter {
                        secondary: false,
                        shift: false,
                    },
                    window,
                    cx,
                );
            }
            "escape" if tree.show_suggestions => {
                tree.show_suggestions = false;
                tree.cursor = None;
            }
            "down" | "up" => {
                let suggestions = tree.suggestions(data);
                let enabled = |item: &Suggestion| tree.mode == Mode::New || item.occupied.is_none();
                let indices = suggestions
                    .iter()
                    .enumerate()
                    .filter_map(|(index, item)| enabled(item).then_some(index));
                let previous = tree.cursor;
                tree.cursor = if event.keystroke.key == "down" {
                    indices
                        .clone()
                        .find(|index| previous.is_none_or(|old| *index > old))
                        .or_else(|| indices.clone().next())
                } else {
                    indices
                        .clone()
                        .rfind(|index| previous.is_none_or(|old| *index < old))
                        .or_else(|| indices.clone().next_back())
                };
                tree.show_suggestions = true;
                if let Some(index) = tree.cursor {
                    tree.scroll.scroll_to_item(index);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn tree_fields(
        &self,
        tree: &TreeForm,
        colors: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let disabled = self.loading || self.pending || !tree.ready;
        let mode = tree.mode;
        let reference_label = if mode == Mode::Existing {
            t!("git.worktree_local_branch")
        } else {
            t!("git.worktree_start")
        };
        let data = self.data.as_ref();
        let name = self.fields[1].read(cx).value();
        let path = self.fields[2].read(cx).value();
        let start = data.and_then(|data| tree.start_branch(data));
        let remote = start.filter(|branch| branch.remote);
        let occupied_source = start.and_then(|start| {
            data?
                .branches
                .iter()
                .find(|item| item.branch.reference == start.reference)?
                .worktree
                .as_deref()
        });
        let field = |index: usize, id: &'static str, label: Cow<'static, str>| {
            v_flex()
                .id(id)
                .debug_selector(move || id.to_owned())
                .gap_1()
                .child(label.clone())
                .child(
                    Input::new(&self.fields[index])
                        .aria_label(label)
                        .disabled(disabled),
                )
        };
        v_flex()
            .gap_2()
            .child(
                topbar_segments(colors)
                    .id("git-worktree-branch-mode")
                    .children(
                        [
                            (
                                Mode::Existing,
                                "git-worktree-existing",
                                t!("git.existing_worktree_branch"),
                            ),
                            (
                                Mode::New,
                                "git-worktree-new-branch",
                                t!("git.new_worktree_branch"),
                            ),
                        ]
                        .into_iter()
                        .map(|(next, id, label)| {
                            topbar_segment(id, next == mode, colors)
                                .label(label)
                                .disabled(disabled)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let Some(Form::Tree(tree)) = &mut this.form else {
                                        return;
                                    };
                                    if tree.mode == next {
                                        return;
                                    }
                                    tree.mode = next;
                                    tree.show_suggestions = next == Mode::Existing;
                                    tree.cursor = None;
                                    this.error = None;
                                    this.update_tree_reference_input(window, cx);
                                    this.suggest_tree_path(window, cx);
                                    let focus = if next == Mode::New { 1 } else { 0 };
                                    this.fields[focus]
                                        .read(cx)
                                        .focus_handle(cx)
                                        .focus(window, cx);
                                    cx.notify();
                                }))
                        }),
                    ),
            )
            .child(
                v_flex()
                    .id("git-worktree-reference")
                    .debug_selector(|| "git-worktree-reference".into())
                    .gap_1()
                    .capture_key_down(cx.listener(Self::tree_ref_key))
                    .child(reference_label.clone())
                    .child(
                        div()
                            .debug_selector(|| "git-worktree-reference-input".into())
                            .child(
                                Input::new(&self.fields[0])
                                    .aria_label(reference_label)
                                    .disabled(disabled)
                                    .pr(input_icon_inset(window, px(20.)))
                                    .suffix(
                                        compact_icon_button(
                                            "git-worktree-suggestions-toggle",
                                            IconName::ChevronDown,
                                            t!("git.worktree_search_branch"),
                                        )
                                        .debug_selector(|| "git-worktree-suggestions-toggle".into())
                                        .size(px(20.))
                                        .icon_size(px(14.))
                                        .rounded(px(6.))
                                        .disabled(disabled)
                                        .tab_stop(false)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, window, cx| {
                                                if let Some(Form::Tree(tree)) = &mut this.form {
                                                    tree.show_suggestions = !tree.show_suggestions;
                                                    tree.cursor = None;
                                                    this.fields[0]
                                                        .read(cx)
                                                        .focus_handle(cx)
                                                        .focus(window, cx);
                                                    cx.stop_propagation();
                                                    cx.notify();
                                                }
                                            }),
                                        ),
                                    ),
                            ),
                    )
                    .when_some(
                        data.filter(|_| !disabled && tree.show_suggestions),
                        |field, data| field.child(self.tree_suggestions(tree, data, colors, cx)),
                    )
                    .when_some(
                        data.and_then(|data| tree.start_error(data)),
                        |field, error| field.child(message(t!(error), colors.danger)),
                    )
                    .when(mode == Mode::New, |field| {
                        if let Some(path) = occupied_source {
                            field.child(message(
                                t!(
                                    "git.worktree_occupied_start",
                                    path = crate::paths::display(path)
                                ),
                                colors.muted,
                            ))
                        } else if let Some((_, label)) = tree
                            .seeded_commit
                            .as_ref()
                            .filter(|(oid, _)| oid == tree.start.trim())
                        {
                            field.child(message(
                                t!("git.branch_starting_from", branch = label),
                                colors.muted,
                            ))
                        } else {
                            field.child(message(t!("git.worktree_start_help"), colors.muted))
                        }
                    }),
            )
            .when(mode == Mode::New, |body| {
                body.child(field(1, "git-worktree-name", t!("git.branch_name")).when(
                    data.is_some_and(|data| name_conflicts(data, name.trim())),
                    |field| {
                        field.child(
                            message(t!("git.worktree_branch_exists"), colors.danger)
                                .debug_selector(|| "git-worktree-duplicate-name".into()),
                        )
                    },
                ))
                .when_some(remote, |body, remote| {
                    body.child(
                        div().debug_selector(|| "git-worktree-track".into()).child(
                            Checkbox::new("git-worktree-track")
                                .small()
                                .label(
                                    t!("git.worktree_tracks", branch = &remote.label).into_owned(),
                                )
                                .checked(tree.track)
                                .disabled(disabled)
                                .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                    if let Some(Form::Tree(tree)) = &mut this.form {
                                        tree.track = *checked;
                                        this.error = None;
                                        cx.notify();
                                    }
                                })),
                        ),
                    )
                })
            })
            .child(
                field(2, "git-worktree-path", t!("git.worktree_path"))
                    .when(!tree.path_edited && !path.is_empty(), |field| {
                        field.child(message(t!("git.worktree_path_suggested"), colors.muted))
                    })
                    .when_some(
                        data.and_then(|data| tree.path_error(data, path.trim(), self.ssh)),
                        |field, error| field.child(message(t!(error), colors.danger)),
                    ),
            )
            .child(
                div()
                    .debug_selector(|| "git-worktree-open-after".into())
                    .child(
                        Checkbox::new("git-worktree-open-after")
                            .small()
                            .label(t!("git.worktree_open_after_create").into_owned())
                            .checked(tree.open_after_create)
                            .disabled(disabled)
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                if let Some(Form::Tree(tree)) = &mut this.form {
                                    tree.open_after_create = *checked;
                                    cx.notify();
                                }
                            })),
                    ),
            )
    }

    fn tree_suggestions(
        &self,
        tree: &TreeForm,
        data: &Management,
        colors: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let suggestions = tree.suggestions(data);
        v_flex()
            .id("git-worktree-suggestions")
            .debug_selector(|| "git-worktree-suggestions".into())
            .role(Role::ListBox)
            .aria_label(t!("git.worktree_search_branch"))
            .popover_style(cx)
            .p_1()
            .max_h(px(152.))
            .overflow_y_scroll()
            .track_scroll(&tree.scroll)
            .when(suggestions.is_empty(), |list| {
                list.child(message(
                    t!("git.worktree_no_matching_branches"),
                    colors.muted,
                ))
            })
            .children(suggestions.into_iter().enumerate().map(|(index, item)| {
                let branch = item.branch.clone();
                let selector = format!("git-worktree-option:{}", branch.reference);
                let occupied = item.occupied.map(|path| {
                    t!("git.branch_in_worktree", path = crate::paths::display(path)).into_owned()
                });
                let disabled = tree.mode == Mode::Existing && occupied.is_some();
                let group = if branch.remote {
                    t!("git.remote_branches")
                } else {
                    t!("git.local_branches")
                };
                quiet_button(("git-worktree-option", index))
                    .debug_selector(move || selector.clone())
                    .h(px(27.))
                    .w_full()
                    .px_2()
                    .selected(tree.cursor == Some(index))
                    .disabled(disabled)
                    .tab_stop(false)
                    .role(Role::ListBoxOption)
                    .accessibility_label(branch.label.clone())
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .child(icon(
                                if branch.remote {
                                    IconName::Cloud
                                } else {
                                    IconName::GitBranch
                                },
                                colors.muted,
                                13.,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_left()
                                    .truncate()
                                    .child(branch.label.clone()),
                            )
                            .child(
                                div()
                                    .text_color(colors.muted)
                                    .text_size(GIT_BADGE_SIZE)
                                    .truncate()
                                    .max_w(px(220.))
                                    .child(occupied.unwrap_or_else(|| {
                                        if tree.mode == Mode::New {
                                            group.into_owned()
                                        } else {
                                            String::new()
                                        }
                                    })),
                            ),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            if !disabled {
                                this.choose_tree_branch(branch.clone(), window, cx);
                                cx.stop_propagation();
                            }
                        }),
                    )
            }))
    }
}

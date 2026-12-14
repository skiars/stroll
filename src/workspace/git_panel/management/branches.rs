use std::collections::BTreeMap;

use gpui_component::{
    Icon, ThemeMode,
    menu::{ContextMenuExt as _, DropdownMenu as _},
};

use super::*;
use crate::workspace::git_panel::ref_picker::branch_status;

pub(in crate::workspace::git_panel) fn create_action_color(mode: ThemeMode) -> Hsla {
    match mode {
        ThemeMode::Light => rgb(0x1a7f5a).into(),
        ThemeMode::Dark => rgb(0x6dd5a8).into(),
    }
}

pub(in crate::workspace::git_panel) fn menu_icon(
    name: IconName,
    color: Option<Hsla>,
    enabled: bool,
) -> Icon {
    Icon::new(name).when_some(color.filter(|_| enabled), |icon, color| {
        icon.text_color(color)
    })
}

#[derive(Clone, Copy)]
enum BranchAction {
    Checkout,
    Create,
    CreateWorktree,
    Track,
    Push,
    FastForward,
    Rename,
    Delete,
    DeleteRemote,
    OpenWorktree,
    Integrate { rebase: bool },
}

#[derive(Clone)]
pub(in crate::workspace::git_panel) struct BranchMenu {
    owner: WeakEntity<GitPanel>,
    branch: git::Branch,
    current: bool,
    worktree: Option<Worktree>,
    dialog: Option<WeakEntity<ManagementDialog>>,
}

impl BranchMenu {
    pub(in crate::workspace::git_panel) fn new(
        owner: WeakEntity<GitPanel>,
        branch: git::Branch,
        current: bool,
        worktree: Option<Worktree>,
    ) -> Self {
        Self {
            owner,
            branch,
            current,
            worktree,
            dialog: None,
        }
    }

    pub(in crate::workspace::git_panel) fn menu(&self, mut menu: PopupMenu, cx: &App) -> PopupMenu {
        let Ok((busy, checkout)) = self.owner.read_with(cx, |panel, cx| {
            (
                panel.writes_busy(cx),
                panel
                    .history
                    .as_ref()
                    .and_then(|history| history.checkout.clone()),
            )
        }) else {
            return menu;
        };
        let mode = cx.theme().mode;
        let colors = Palette::for_mode(mode);
        let create = create_action_color(mode);
        let occupied = self.current || self.worktree.is_some();
        let item = |label: Cow<'static, str>,
                    icon_name: IconName,
                    color: Option<Hsla>,
                    action,
                    disabled: bool| {
            let branch = self.branch.clone();
            let tree = self.worktree.clone();
            let owner = self.owner.clone();
            let dialog = self.dialog.clone();
            PopupMenuItem::new(label)
                .icon(menu_icon(icon_name, color, !disabled))
                .disabled(disabled)
                .on_click(move |_, window, cx| {
                    Self::apply(
                        &owner,
                        dialog.as_ref(),
                        &branch,
                        tree.as_ref(),
                        action,
                        window,
                        cx,
                    );
                })
        };
        if self.branch.remote {
            menu = menu.item(item(
                t!("git.branch_checkout_tracking"),
                IconName::GitBranch,
                None,
                BranchAction::Track,
                busy,
            ));
        } else {
            menu = menu.item(item(
                t!("git.branch_checkout"),
                IconName::GitBranch,
                None,
                BranchAction::Checkout,
                occupied || busy,
            ));
            if let Some(tree) = self.worktree.as_ref().filter(|_| !self.current) {
                menu = menu.item(item(
                    t!("git.branch_open_worktree"),
                    IconName::LogIn,
                    Some(colors.accent),
                    BranchAction::OpenWorktree,
                    busy || !tree.available,
                ));
            }
        }
        menu = menu.item(item(
            t!("git.branch_create_from"),
            IconName::Plus,
            Some(create),
            BranchAction::Create,
            busy,
        ));
        menu = menu.item(item(
            t!("git.new_worktree_menu"),
            IconName::FolderGit2,
            Some(create),
            BranchAction::CreateWorktree,
            busy,
        ));
        if let Some(checkout) = checkout
            .as_deref()
            .filter(|checkout| *checkout != self.branch.reference)
        {
            let current = branch_name(checkout);
            let chosen = &self.branch.label;
            menu = menu
                .separator()
                .item(item(
                    t!("git.branch_merge_into", source = chosen, target = current),
                    IconName::GitMerge,
                    None,
                    BranchAction::Integrate { rebase: false },
                    busy,
                ))
                .item(item(
                    t!("git.branch_rebase_onto", source = current, target = chosen),
                    IconName::GitBranch,
                    None,
                    BranchAction::Integrate { rebase: true },
                    busy,
                ));
        }
        if self.branch.remote {
            menu = menu.separator().item(item(
                t!("git.delete_remote_branch_menu"),
                IconName::Trash,
                Some(colors.danger),
                BranchAction::DeleteRemote,
                busy,
            ));
        } else {
            let can_fast_forward = !occupied
                && self.branch.tracking.as_ref().is_some_and(|tracking| {
                    !tracking.gone && tracking.behind > 0 && tracking.ahead == 0
                });
            menu = menu.separator().item(item(
                t!("git.push_menu"),
                IconName::Upload,
                Some(colors.accent),
                BranchAction::Push,
                busy,
            ));
            if can_fast_forward {
                menu = menu.item(item(
                    t!("git.branch_fast_forward"),
                    IconName::ArrowDown,
                    Some(colors.accent),
                    BranchAction::FastForward,
                    busy,
                ));
            }
            menu = menu
                .item(item(
                    t!("git.rename_branch"),
                    IconName::Pencil,
                    None,
                    BranchAction::Rename,
                    busy,
                ))
                .item(item(
                    t!("git.delete_branch"),
                    IconName::Trash,
                    Some(colors.danger),
                    BranchAction::Delete,
                    occupied || busy,
                ));
            if self.dialog.is_none() && occupied {
                let reason = self.worktree.as_ref().map_or_else(
                    || t!("git.current_worktree"),
                    |tree| {
                        t!(
                            "git.branch_in_worktree",
                            path = crate::paths::display(&tree.root)
                        )
                    },
                );
                menu = menu.item(PopupMenuItem::new(reason).disabled(true));
            }
        }
        menu
    }

    fn apply(
        owner: &WeakEntity<GitPanel>,
        dialog: Option<&WeakEntity<ManagementDialog>>,
        branch: &git::Branch,
        tree: Option<&Worktree>,
        action: BranchAction,
        window: &mut Window,
        cx: &mut App,
    ) {
        let remotes = dialog
            .and_then(WeakEntity::upgrade)
            .and_then(|dialog| {
                dialog
                    .read(cx)
                    .data
                    .as_ref()
                    .map(|data| data.remotes.as_slice())
            })
            .unwrap_or(&[]);
        let form = match action {
            BranchAction::Create => Some((
                Form::Branch {
                    start: StartPoint::Branch(branch.clone()),
                    checkout: true,
                    track: false,
                },
                Default::default(),
            )),
            BranchAction::CreateWorktree => Some((
                Form::Tree(TreeForm::new(Some(StartPoint::Branch(branch.clone())))),
                Default::default(),
            )),
            BranchAction::Track => Some((
                Form::Branch {
                    start: StartPoint::Branch(branch.clone()),
                    checkout: true,
                    track: true,
                },
                [
                    tree_form::remote_branch_name_from_remotes(branch, remotes).to_owned(),
                    String::new(),
                    String::new(),
                ],
            )),
            BranchAction::Rename => Some((
                Form::Rename(branch.clone()),
                [branch.label.clone(), String::new(), String::new()],
            )),
            BranchAction::DeleteRemote => {
                let remote = tree_form::remote_name_from_remotes(branch, remotes).to_owned();
                let remote_branch =
                    tree_form::remote_branch_name_from_remotes(branch, remotes).to_owned();
                Some((
                    Form::Confirm(
                        t!("git.delete_remote_branch").into(),
                        t!(
                            "git.delete_remote_branch_detail",
                            branch = &remote_branch,
                            remote = &remote,
                            commit = git::short(&branch.oid)
                        )
                        .into(),
                        ManageGit::DeleteRemoteBranch {
                            remote,
                            branch: remote_branch,
                            oid: branch.oid.clone(),
                        },
                    ),
                    Default::default(),
                ))
            }
            _ => None,
        };
        let operation = match action {
            BranchAction::Checkout => Some(ManageGit::CheckoutBranch {
                name: branch.label.clone(),
                oid: branch.oid.clone(),
            }),
            BranchAction::FastForward => {
                branch
                    .tracking
                    .as_ref()
                    .map(|tracking| ManageGit::FastForwardBranch {
                        name: branch.label.clone(),
                        oid: branch.oid.clone(),
                        upstream: tracking.reference.clone(),
                    })
            }
            BranchAction::Delete => Some(ManageGit::DeleteBranch {
                name: branch.label.clone(),
                oid: branch.oid.clone(),
            }),
            _ => None,
        };
        if let Some(dialog) = dialog.and_then(WeakEntity::upgrade) {
            if let Some((form, fields)) = form {
                dialog.update(cx, |this, cx| this.open_form(form, fields, window, cx));
                return;
            }
            if let Some(operation) = operation {
                dialog.update(cx, |this, cx| this.run(operation, window, cx));
                return;
            }
            window.close_dialog(cx);
        }
        _ = owner.update(cx, |panel, cx| {
            panel.set_ref_picker_open(false, window, cx);
            if let Some((form, fields)) = form {
                ManagementDialog::open(
                    panel,
                    ManagementContent::Form(form, fields, None),
                    window,
                    cx,
                );
            } else if let Some(operation) = operation {
                let run =
                    move |panel: &mut GitPanel, window: &mut Window, cx: &mut Context<GitPanel>| {
                        if let Err(error) = panel.run_management(operation, None, window, cx) {
                            panel.report_operation_error(error, window, cx);
                        }
                    };
                if matches!(action, BranchAction::Checkout)
                    && panel.has_unsaved_worktree_changes(cx)
                {
                    panel.save_worktree_drafts(window, cx, run);
                } else {
                    run(panel, window, cx);
                }
            } else if let BranchAction::Integrate { rebase } = action {
                if let Some(tip) = panel.integration_tip() {
                    panel.start_history_edit(
                        HistoryEdit::Integrate(
                            tip,
                            Integration::Branch {
                                reference: branch.reference.clone(),
                                oid: branch.oid.clone(),
                                rebase,
                            },
                        ),
                        window,
                        cx,
                    );
                }
            } else if matches!(action, BranchAction::Push) {
                panel.open_push(branch.reference.clone(), branch.oid.clone(), window, cx);
            } else if let Some(tree) = tree {
                panel.open_managed_worktree(tree.root.clone(), window, cx);
            }
        });
    }
}

impl ManagementDialog {
    fn branch_menu_button(&self, menu: BranchMenu, index: usize, remote: bool) -> impl IntoElement {
        let kind = if remote {
            "git-remote-branch-menu"
        } else {
            "git-local-branch-menu"
        };
        icon_button((kind, index), IconName::Ellipsis, t!("git.branch_actions"))
            .debug_selector(move || format!("{kind}:{index}"))
            .disabled(self.pending || self.loading)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |popup, _, cx| menu.menu(popup, cx))
    }

    fn branch_row(
        &self,
        index: usize,
        item: &ManagedBranch,
        trees: &[ManagedTree],
        colors: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let branch = &item.branch;
        let occupying = item
            .worktree
            .as_ref()
            .and_then(|path| trees.iter().find(|tree| &tree.tree.root == path));
        let current = occupying.is_some_and(|tree| {
            tree.current && tree.tree.branch.as_deref() == Some(&branch.reference)
        });
        let reason = item
            .worktree
            .as_ref()
            .map(|path| t!("git.branch_in_worktree", path = crate::paths::display(path)));
        let status = reason.clone().unwrap_or_else(|| {
            if item.merged {
                t!("git.branch_merged")
            } else {
                t!("git.branch_not_merged")
            }
        });
        let worktree = occupying.map(|tree| {
            let mut tree = tree.tree.clone();
            if let Ok(root) = self
                .panel
                .read_with(cx, |panel, _| panel.worktree_location(&tree.root))
            {
                tree.root = root;
            }
            tree
        });
        let worktree_open = worktree
            .as_ref()
            .filter(|_| !current)
            .map(|tree| (tree.root.clone(), tree.available));
        let mut menu = BranchMenu::new(self.panel.clone(), branch.clone(), current, worktree);
        menu.dialog = Some(cx.weak_entity());
        let checkout = ManageGit::CheckoutBranch {
            name: branch.label.clone(),
            oid: branch.oid.clone(),
        };
        let delete = ManageGit::DeleteBranch {
            name: branch.label.clone(),
            oid: branch.oid.clone(),
        };
        let fast_forward = (!current && item.worktree.is_none())
            .then(|| {
                branch
                    .tracking
                    .as_ref()
                    .filter(|tracking| !tracking.gone && tracking.behind > 0 && tracking.ahead == 0)
                    .map(|tracking| ManageGit::FastForwardBranch {
                        name: branch.label.clone(),
                        oid: branch.oid.clone(),
                        upstream: tracking.reference.clone(),
                    })
            })
            .flatten();
        row(index, &branch.label, status, None, colors)
            .debug_selector(move || format!("git-management-branch:{index}"))
            .when_some(worktree_open, |row, (root, available)| {
                let enabled = !self.pending && available;
                row.child(
                    icon_button(
                        ("git-branch-open-worktree", index),
                        action_icon(IconName::LogIn, colors.accent, enabled),
                        t!("git.branch_open_worktree"),
                    )
                    .debug_selector(move || format!("git-branch-open-worktree:{index}"))
                    .disabled(!enabled)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        _ = this.panel.update(cx, |panel, cx| {
                            window.close_all_dialogs(cx);
                            panel.open_managed_worktree(root.clone(), window, cx);
                        });
                    })),
                )
            })
            .when_some(fast_forward, |row, operation| {
                let enabled = !self.pending && !self.loading;
                row.child(
                    icon_button(
                        ("git-branch-fast-forward", index),
                        action_icon(IconName::ArrowDown, colors.accent, enabled),
                        t!("git.branch_fast_forward"),
                    )
                    .debug_selector(move || format!("git-branch-fast-forward:{index}"))
                    .disabled(!enabled)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.run(operation.clone(), window, cx);
                    })),
                )
            })
            .when(!current && item.worktree.is_none(), |row| {
                let enabled = !self.pending && !self.loading;
                row.child(
                    icon_button(
                        ("git-branch-checkout", index),
                        action_icon(IconName::GitBranch, colors.accent, enabled),
                        t!("git.branch_checkout"),
                    )
                    .debug_selector(move || format!("git-branch-checkout:{index}"))
                    .disabled(!enabled)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.run(checkout.clone(), window, cx);
                    })),
                )
            })
            .children(branch_status(
                &branch.reference,
                current,
                item.worktree.is_some(),
                branch.tracking.as_ref(),
                cx,
            ))
            .child(
                remove_button(
                    ("git-branch-delete", index),
                    t!("git.delete_branch"),
                    self.pending || self.loading || reason.is_some(),
                    colors,
                    cx,
                )
                .debug_selector(move || format!("git-branch-delete:{index}"))
                .when_some(reason, |button, reason| button.tooltip(reason))
                .on_click(
                    cx.listener(move |this, _, window, cx| this.run(delete.clone(), window, cx)),
                ),
            )
            .child(self.branch_menu_button(menu.clone(), index, false))
            .context_menu(move |popup, _, cx| menu.menu(popup, cx))
            .shared_layer()
    }

    pub(super) fn local_branch_rows(
        &self,
        list: Stateful<Div>,
        data: &Management,
        colors: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let query = self.branch_filter.query(cx);
        let mut rows = data
            .branches
            .iter()
            .enumerate()
            .filter(|(_, item)| item.branch.label.to_lowercase().contains(&query))
            .peekable();
        let no_matches = !query.is_empty() && rows.peek().is_none();
        list.children(
            rows.map(|(index, item)| self.branch_row(index, item, &data.trees, colors, cx)),
        )
        .when(no_matches, |list| {
            list.child(
                message(t!("git.no_matching_local_branches"), colors.muted)
                    .debug_selector(|| "git-management-no-matching-branches".into()),
            )
        })
    }

    pub(super) fn remote_branch_rows(
        &self,
        list: Stateful<Div>,
        data: &Management,
        colors: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let query = self.remote_filter.query(cx);
        let mut groups = BTreeMap::<&str, Vec<&git::Branch>>::new();
        for branch in data.remote_branches() {
            if branch.label.to_lowercase().contains(&query) {
                groups
                    .entry(tree_form::remote_name(branch, data))
                    .or_default()
                    .push(branch);
            }
        }
        if groups.is_empty() {
            let note = if data.remotes.is_empty() && data.remote_branches().is_empty() {
                t!("git.no_remotes")
            } else if query.is_empty() {
                t!("git.no_remote_branches")
            } else {
                t!("git.no_matching_remote_branches")
            };
            return list.child(message(note, colors.muted));
        }
        let mut tracked_by = HashMap::<&str, Vec<&str>>::new();
        for item in &data.branches {
            if let Some(tracking) = &item.branch.tracking {
                tracked_by
                    .entry(&tracking.reference)
                    .or_default()
                    .push(&item.branch.label);
            }
        }
        let mut index = 0;
        list.children(groups.into_iter().map(|(remote, branches)| {
            v_flex()
                .child(
                    h_flex()
                        .gap_1()
                        .py_1()
                        .text_size(GIT_BADGE_SIZE)
                        .text_color(colors.muted)
                        .child(icon(IconName::Cloud, colors.muted, 13.))
                        .child(remote.to_owned()),
                )
                .children(branches.into_iter().map(|branch| {
                    let description = tracked_by.get(branch.reference.as_str()).map_or_else(
                        || t!("git.remote_not_tracked"),
                        |locals| t!("git.remote_tracked_by", branches = locals.join(", ")),
                    );
                    let selector = format!("git-management-remote-branch:{}", branch.reference);
                    let mut menu = BranchMenu::new(self.panel.clone(), branch.clone(), false, None);
                    menu.dialog = Some(cx.weak_entity());
                    let ix = index;
                    index += 1;
                    row(ix, &branch.label, description, None, colors)
                        .debug_selector(move || selector.clone())
                        .child(self.branch_menu_button(menu.clone(), ix, true))
                        .context_menu(move |popup, _, cx| menu.menu(popup, cx))
                        .shared_layer()
                }))
        }))
    }

    pub(super) fn load_delete_preview(
        &mut self,
        backend: git::Backend,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Form::DeleteBranch { oid, base, .. }) = self.form.as_ref() else {
            return;
        };
        let (oid, base) = (oid.clone(), base.clone());
        self.loading = true;
        let task = cx.background_spawn({
            let (oid, base) = (oid.clone(), base.clone());
            async move {
                backend
                    .compare_upstream(oid, base)
                    .ok()
                    .map(|comparison| comparison.outgoing)
            }
        });
        cx.spawn_in(window, async move |dialog, cx| {
            let result = task.await;
            _ = dialog.update_in(cx, |this, _, cx| {
                this.loading = false;
                if let Some(Form::DeleteBranch {
                    oid: current,
                    base: current_base,
                    commits,
                    ..
                }) = &mut this.form
                    && *current == oid
                    && *current_base == base
                {
                    *commits = result;
                }
                cx.notify();
            });
        })
        .detach();
    }
}

pub(super) fn deletion_details(
    name: &str,
    oid: &str,
    base: &str,
    commits: Option<&[git::UpstreamCommit]>,
    loading: bool,
    colors: Palette,
) -> impl IntoElement {
    v_flex()
        .gap_2()
        .child(message(
            t!(
                "git.branch_delete_warning",
                branch = name,
                commit = git::short(oid),
                base = branch_name(base)
            ),
            colors.warning,
        ))
        .when_some(commits, |body, commits| {
            body.child(
                v_flex()
                    .id("git-branch-delete-commits")
                    .debug_selector(|| "git-branch-delete-commits".into())
                    .max_h(px(192.))
                    .overflow_y_scroll()
                    .children(commits.iter().map(|commit| {
                        message(format!("{}  {}", commit.oid, commit.subject), colors.ink)
                    })),
            )
        })
        .when(!loading && commits.is_none(), |body| {
            body.child(message(
                t!("git.branch_delete_preview_unavailable"),
                colors.muted,
            ))
        })
}

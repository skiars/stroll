use gpui_component::{
    Icon, ThemeMode, WindowExt as _,
    button::{ButtonCustomVariant, DropdownButton},
    dialog::Dialog,
    notification::NotificationType,
    window_paddings,
};

use super::{inline_arrow::ArrowLabel, *};
use crate::git::{
    HistoryEdit, HistoryTip, Integration, ManageGit, ManagedBranch, ManagedTree, Management,
    WorktreeRemovalAction, WorktreeRemovalPreview,
};
use crate::repository::{Location, Worktree};
use crate::workspace::{topbar_segment, topbar_segments};

mod branches;
mod push;
mod tree_form;
pub(super) use branches::BranchMenu;
use push::PushDialog;
use tree_form::TreeForm;

const GIT_OPERATION_DIALOG_TOP: Pixels = px(80.);
const GIT_OPERATION_DIALOG_PADDING: Pixels = px(16.);

fn git_operation_dialog(surface: Dialog) -> Dialog {
    surface
        .margin_top(GIT_OPERATION_DIALOG_TOP)
        .py(GIT_OPERATION_DIALOG_PADDING)
        .width(px(620.))
        .close_button(false)
}

struct ActionColors {
    manage: Hsla,
    fetch: Hsla,
    pull: Hsla,
    upstream: Hsla,
    remotes: Hsla,
}

impl ActionColors {
    fn for_mode(mode: ThemeMode) -> Self {
        let [manage, fetch, pull, upstream, remotes] = match mode {
            ThemeMode::Light => [0x7544ad, 0x087587, 0x28734a, 0xa33d79, 0x2d619e],
            ThemeMode::Dark => [0xc4a4fa, 0x61c8de, 0x86d7a5, 0xef9ccc, 0x8cbdec],
        }
        .map(|color| rgb(color).into());
        Self {
            manage,
            fetch,
            pull,
            upstream,
            remotes,
        }
    }
}

fn action_icon(name: IconName, color: Hsla, enabled: bool) -> Icon {
    Icon::new(name)
        .with_size(px(14.))
        .when(enabled, |icon| icon.text_color(color))
}

fn remove_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    disabled: bool,
    colors: Palette,
    cx: &App,
) -> Button {
    icon_button(id, IconName::Trash, label)
        .custom(
            ButtonCustomVariant::new(cx)
                .foreground(colors.danger)
                .hover(colors.danger.alpha(0.12))
                .active(colors.danger.alpha(0.20)),
        )
        .when(!disabled, |button| button.cursor_pointer())
        .disabled(disabled)
}

fn management_error(error: &anyhow::Error, fallback: &'static str) -> String {
    let message = error.to_string();
    let upstream_failed = "git.push_upstream_failed";
    // Older helpers append command output after reporting that the push succeeded.
    if message.starts_with(t!(upstream_failed).as_ref())
        || message.starts_with(t!(upstream_failed, locale = "en").as_ref())
    {
        return t!(upstream_failed).into_owned();
    }

    // The SSH helper may return the same messages in its default language.
    [
        "git.git_busy",
        "git.management_busy",
        "git.management_changed",
        "git.invalid_branch_name",
        "git.branch_checked_out",
        "git.history_edit_blocked",
        "git.history_backup_pending",
        "git.history_edit_save_first",
        "git.remote_required",
        "git.worktree_absolute_path",
        "git.worktree_branch_exists",
        "git.worktree_branch_unavailable",
        "git.worktree_invalid_start",
        "git.worktree_path_in_use",
        "git.worktree_contains_files",
        "git.worktree_open",
        "git.worktree_unreferenced_head",
        "git.pull_save_edits",
        "git.push_multiple_urls",
        "git.push_non_fast_forward",
        "git.push_preview_changed",
        "git.upgrade_management",
        "git.upgrade_push_review",
        "git.upgrade_branch_operations",
        "git.upgrade_worktree_tracking",
    ]
    .into_iter()
    .find(|key| message == t!(*key) || message == t!(*key, locale = "en"))
    .map_or_else(|| t!(fallback).into_owned(), |key| t!(key).into_owned())
}

enum OperationDialog {
    Management(WeakEntity<ManagementDialog>),
    Push(WeakEntity<PushDialog>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Trees,
    Branches,
    RemoteBranches,
    Remotes,
    Standalone,
}

struct ListFilter {
    input: Entity<InputState>,
    scroll: ScrollHandle,
    label: &'static str,
    selector: &'static str,
    _changes: Subscription,
}

impl ListFilter {
    fn query(&self, cx: &App) -> String {
        self.input.read(cx).value().trim().to_lowercase()
    }
}

pub(super) struct BranchRefsChanged;

impl gpui::EventEmitter<BranchRefsChanged> for GitPanel {}

#[derive(Clone)]
enum Form {
    Tree(TreeForm),
    Branch(git::Branch),
    Rename(git::Branch),
    DeleteBranch {
        name: String,
        oid: String,
        base: String,
        commits: Option<Vec<git::UpstreamCommit>>,
    },
    Remote(Option<String>),
    Upstream(String),
    Confirm(SharedString, SharedString, ManageGit),
    RemoveTree {
        path: PathBuf,
        reference: String,
        preview: Option<Box<WorktreeRemovalPreview>>,
    },
}

enum ManagementContent {
    List(Page, Option<String>),
    Form(Form, [String; 3], Option<WeakEntity<ManagementDialog>>),
}

impl Form {
    fn title(&self) -> Cow<'static, str> {
        match self {
            Self::Tree(_) => t!("git.new_worktree"),
            Self::Branch(_) => t!("git.branch_create_and_checkout"),
            Self::Rename(_) => t!("git.rename_branch"),
            Self::DeleteBranch { .. } => t!("git.branch_force_delete"),
            Self::Remote(None) => t!("git.add_remote"),
            Self::Remote(Some(_)) => t!("git.edit_remote"),
            Self::Upstream(_) => t!("git.set_upstream"),
            Self::Confirm(title, ..) => Cow::Owned(title.to_string()),
            Self::RemoveTree { preview, .. } => {
                match preview.as_ref().map(|preview| &preview.action) {
                    Some(WorktreeRemovalAction::RemoveRecord) => t!("git.remove_worktree_record"),
                    Some(_) => t!("git.delete_worktree_directory"),
                    None => t!("git.remove_worktree"),
                }
            }
        }
    }
}

struct ManagementDialog {
    panel: WeakEntity<GitPanel>,
    parent: Option<WeakEntity<Self>>,
    page: Page,
    data: Option<Management>,
    form: Option<Form>,
    fields: [Entity<InputState>; 3],
    tree_filter: ListFilter,
    branch_filter: ListFilter,
    remote_filter: ListFilter,
    created_branch: Option<String>,
    ssh: bool,
    loading: bool,
    load_task: Task<()>,
    pending: bool,
    cancelled: bool,
    error: Option<String>,
    _field_events: [Subscription; 3],
    _ref_changes: Option<Subscription>,
}

impl ManagementDialog {
    fn open(
        panel: &GitPanel,
        content: ManagementContent,
        window: &mut Window,
        cx: &mut Context<GitPanel>,
    ) {
        Self::open_content(
            cx.entity(),
            panel.backend.clone(),
            panel.repository.ssh.is_some(),
            content,
            panel.management_filters.clone(),
            window,
            cx,
        );
    }

    fn open_content(
        panel: Entity<GitPanel>,
        backend: git::Backend,
        ssh: bool,
        content: ManagementContent,
        saved_filters: [SharedString; 3],
        window: &mut Window,
        cx: &mut App,
    ) {
        let (page, created_branch, form, values, parent) = match content {
            ManagementContent::List(page, created_branch) => {
                (page, created_branch, None, Default::default(), None)
            }
            ManagementContent::Form(form, values, parent) => {
                (Page::Standalone, None, Some(form), values, parent)
            }
        };
        let focus_first_field = matches!(
            form,
            Some(Form::Branch(_) | Form::Rename(_) | Form::Remote(_))
        );
        let needs_data = form
            .as_ref()
            .is_none_or(|form| matches!(form, Form::Tree(_)));
        let fields = std::array::from_fn(|ix| {
            cx.new(|cx| InputState::new(window, cx).default_value(values[ix].as_str()))
        });
        let dialog = cx.new(|cx: &mut Context<Self>| {
            let field_events = std::array::from_fn(|ix| {
                cx.subscribe_in(&fields[ix], window, move |this, _, event, window, cx| {
                    if matches!(this.form, Some(Form::Tree(_))) {
                        this.tree_field_event(ix, event, window, cx);
                    } else if matches!(event, InputEvent::PressEnter { .. }) {
                        this.confirm_active_form(window, cx);
                    }
                })
            });
            let mut filter = |index: usize, label, selector| {
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(t!(label))
                        .default_value(saved_filters[index].as_str())
                });
                let scroll = ScrollHandle::new();
                let changes = cx.subscribe(&input, {
                    let scroll = scroll.clone();
                    let panel = panel.downgrade();
                    move |_, input, event: &InputEvent, cx| {
                        if matches!(event, InputEvent::Change) {
                            let value = input.read(cx).value();
                            _ = panel.update(cx, |panel, _| {
                                panel.management_filters[index] = value;
                            });
                            scroll.set_offset(point(px(0.), px(0.)));
                            cx.notify();
                        }
                    }
                });
                ListFilter {
                    input,
                    scroll,
                    label,
                    selector,
                    _changes: changes,
                }
            };
            Self {
                panel: panel.downgrade(),
                parent,
                page,
                form,
                fields,
                tree_filter: filter(0, "git.search_worktrees", "git-management-tree-filter"),
                branch_filter: filter(
                    1,
                    "git.search_local_branches",
                    "git-management-branch-filter",
                ),
                remote_filter: filter(
                    2,
                    "git.search_remote_branches",
                    "git-management-remote-filter",
                ),
                created_branch,
                ssh,
                data: None,
                loading: false,
                load_task: Task::ready(()),
                pending: false,
                cancelled: false,
                error: None,
                _field_events: field_events,
                _ref_changes: needs_data.then(|| {
                    cx.subscribe_in(
                        &panel,
                        window,
                        |dialog, panel, _: &BranchRefsChanged, window, cx| {
                            if !dialog.cancelled && !dialog.pending && !dialog.loading {
                                dialog.load(panel.read(cx).backend.clone(), window, cx);
                            }
                        },
                    )
                }),
            }
        });
        let focus = focus_first_field.then(|| dialog.read(cx).fields[0].read(cx).focus_handle(cx));
        dialog.update(cx, |dialog, cx| {
            if needs_data {
                dialog.load(backend, window, cx);
            } else if matches!(dialog.form, Some(Form::RemoveTree { .. })) {
                dialog.load_tree_removal_preview(backend, window, cx);
            } else {
                dialog.load_delete_preview(backend, window, cx);
            }
        });
        window.open_dialog(cx, move |surface, _, _| {
            let confirm = dialog.clone();
            let cancel = dialog.clone();
            git_operation_dialog(surface)
                .child(dialog.clone())
                .on_ok(move |_, window, cx| {
                    confirm.update(cx, |this, cx| this.confirm_active_form(window, cx));
                    false
                })
                .on_cancel(move |_, window, cx| {
                    cancel.update(cx, |this, cx| this.cancel(window, cx))
                })
        });
        if let Some(focus) = focus {
            window.defer(cx, move |window, cx| focus.focus(window, cx));
        }
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.pending || self.cancelled {
            return false;
        }
        self.cancelled = true;
        if matches!(self.form, Some(Form::RemoveTree { .. }))
            && self.error.is_some()
            && let Some(parent) = &self.parent
            && let Ok(backend) = self.panel.read_with(cx, |panel, _| panel.backend.clone())
        {
            _ = parent.update(cx, |parent, cx| parent.load(backend, window, cx));
        }
        true
    }

    fn confirm_active_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending || self.loading {
            return;
        }
        let Some(form) = self.form.as_ref() else {
            return;
        };
        if matches!(form, Form::RemoveTree { preview: None, .. }) {
            return;
        }
        if let Some(operation) = self.make_operation(cx) {
            self.run(operation, window, cx);
        }
    }

    fn load(&mut self, backend: git::Backend, window: &mut Window, cx: &mut Context<Self>) {
        self.loading = true;
        let query = cx.background_spawn(async move { backend.management() });
        self.load_task = cx.spawn_in(window, async move |this, cx| {
            let result = query.await;
            _ = this.update_in(cx, |this, window, cx| {
                if this.cancelled {
                    return;
                }
                this.loading = false;
                match result {
                    Ok(data) => {
                        if this.page == Page::Trees
                            && let Some(branch) = &this.created_branch
                            && let Some(index) = data
                                .trees
                                .iter()
                                .position(|item| item.tree.branch.as_deref() == Some(branch))
                        {
                            this.tree_filter.scroll.scroll_to_item(index);
                        }
                        this.data = Some(data);
                        this.initialize_tree_form(window, cx);
                    }
                    Err(error) => {
                        this.error = Some(management_error(&error, "git.management_unavailable"))
                    }
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn reload_after_operation(
        &mut self,
        created_branch: Option<String>,
        backend: git::Backend,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.error = None;
        if let Some(branch) = created_branch {
            self.page = Page::Trees;
            self.created_branch = Some(branch);
            self.tree_filter
                .input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.load(backend, window, cx);
    }

    fn open_form(
        &self,
        form: Form,
        values: [String; 3],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.panel.upgrade() else {
            return;
        };
        let backend = panel.read(cx).backend.clone();
        Self::open_content(
            panel,
            backend,
            self.ssh,
            ManagementContent::Form(form, values, Some(cx.weak_entity())),
            Default::default(),
            window,
            cx,
        );
    }

    fn make_operation(&self, cx: &App) -> Option<ManageGit> {
        let field = |index: usize| self.fields[index].read(cx).value().trim().to_owned();
        Some(match self.form.as_ref()? {
            Form::Confirm(_, _, operation) => operation.clone(),
            Form::RemoveTree { preview, .. } => ManageGit::RemoveReviewedTree(preview.clone()?),
            Form::Tree(tree) => {
                tree.operation(self.data.as_ref()?, &field(1), &field(2), self.ssh)?
            }
            Form::Branch(branch) => ManageGit::CreateAndCheckoutBranch {
                name: field(0),
                reference: branch.reference.clone(),
                oid: branch.oid.clone(),
            },
            Form::DeleteBranch { name, oid, .. } => ManageGit::ForceDeleteBranch {
                name: name.clone(),
                oid: oid.clone(),
            },
            Form::Rename(branch) => ManageGit::RenameBranch {
                name: branch.label.clone(),
                new_name: field(0),
                oid: branch.oid.clone(),
            },
            Form::Remote(None) => ManageGit::AddRemote {
                name: field(0),
                url: field(1),
            },
            Form::Remote(Some(name)) => ManageGit::SetRemoteUrl {
                name: name.clone(),
                url: field(0),
            },
            Form::Upstream(source) => {
                let upstream = field(0);
                let upstream = if upstream.starts_with("refs/remotes/") {
                    upstream
                } else {
                    format!("refs/remotes/{upstream}")
                };
                ManageGit::SetUpstream {
                    source: source.clone(),
                    upstream,
                }
            }
        })
    }

    fn run(&mut self, operation: ManageGit, window: &mut Window, cx: &mut Context<Self>) {
        if self.cancelled {
            return;
        }
        let dialog = cx.weak_entity();
        let result = self.panel.update(cx, |panel, cx| {
            if operation.switches_branch() && panel.has_unsaved_worktree_changes(cx) {
                panel.save_worktree_drafts(window, cx, move |_, window, cx| {
                    window.defer(cx, move |window, cx| {
                        _ = dialog.update(cx, |dialog, cx| dialog.run(operation, window, cx));
                    });
                });
                None
            } else {
                Some(panel.run_management(
                    operation,
                    Some(OperationDialog::Management(dialog)),
                    window,
                    cx,
                ))
            }
        });
        match result {
            Ok(Some(Ok(()))) => {
                self.pending = true;
                self.error = None;
            }
            Ok(Some(Err(error))) => {
                self.error = Some(management_error(&error, "git.management_failed"))
            }
            Ok(None) => {}
            Err(_) => self.error = Some(t!("git.management_changed").into_owned()),
        }
        cx.notify();
    }

    fn start_confirmation(
        &mut self,
        title: impl Into<SharedString>,
        detail: impl Into<SharedString>,
        operation: ManageGit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_form(
            Form::Confirm(title.into(), detail.into(), operation),
            Default::default(),
            window,
            cx,
        );
    }

    fn load_tree_removal_preview(
        &mut self,
        backend: git::Backend,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Form::RemoveTree {
            path,
            reference,
            preview,
        }) = self.form.as_mut()
        else {
            return;
        };
        *preview = None;
        let (path, reference) = (path.clone(), reference.clone());
        self.loading = true;
        let query =
            cx.background_spawn(async move { backend.preview_worktree_removal(&path, &reference) });
        cx.spawn_in(window, async move |this, cx| {
            let result = query.await;
            _ = this.update_in(cx, |this, _, cx| {
                this.loading = false;
                if let Some(Form::RemoveTree { preview, .. }) = &mut this.form {
                    match result {
                        Ok(result) => *preview = Some(Box::new(result)),
                        Err(error) => this.error = Some(error.to_string()),
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn tree_rows(
        &self,
        list: Stateful<Div>,
        trees: &[ManagedTree],
        colors: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let query = self.tree_filter.query(cx);
        let mut rows = trees
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                item.tree.reference.to_lowercase().contains(&query)
                    || crate::paths::display(&item.tree.root)
                        .to_lowercase()
                        .contains(&query)
            })
            .peekable();
        let no_matches = !query.is_empty() && rows.peek().is_none();
        list.children(rows.map(|(index, item)| self.tree_row(index, item, colors, cx)))
            .when(no_matches, |list| {
                list.child(
                    message(t!("git.no_matching_worktrees"), colors.muted)
                        .debug_selector(|| "git-management-no-matching-worktrees".into()),
                )
            })
    }

    fn tree_row(
        &self,
        index: usize,
        item: &ManagedTree,
        colors: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let tree = &item.tree;
        let blocked = if item.current {
            Some(t!("git.current_checkout"))
        } else if tree.main {
            Some(t!("git.main_worktree"))
        } else if tree.locked {
            Some(t!("git.locked_worktree"))
        } else {
            None
        };
        let status = blocked.clone().unwrap_or_else(|| {
            if tree.missing {
                t!("git.worktree_directory_missing")
            } else if tree.prunable.is_some() {
                t!("git.worktree_registration_unavailable")
            } else if item.clean == Some(false) {
                t!("git.worktree_has_local_files")
            } else if item.clean == Some(true) {
                t!("git.clean_worktree")
            } else {
                t!("git.worktree_status_unknown")
            }
        });
        let path = crate::paths::display(&tree.root);
        let created = self
            .created_branch
            .as_deref()
            .is_some_and(|branch| tree.branch.as_deref() == Some(branch));
        let lock = ManageGit::LockTree {
            path: tree.root.clone(),
            locked: !tree.locked,
        };
        let target = tree.root.clone();
        let reference = tree.reference.clone();
        row(index, &tree.reference, path, Some(status.into()), colors)
            .when(created, |row| {
                row.bg(colors.accent.alpha(0.10))
                    .debug_selector(|| "git-worktree-created-row".into())
                    .child(message(t!("git.worktree_new"), colors.accent))
            })
            .when(!item.current && tree.available, |row| {
                let path = target.clone();
                row.child(
                    action_button(("git-worktree-open", index))
                        .small()
                        .secondary()
                        .label(t!("repository.open_item"))
                        .debug_selector(move || format!("git-worktree-open:{index}"))
                        .disabled(self.pending)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            _ = this.panel.update(cx, |panel, cx| {
                                let root = panel.worktree_location(&path);
                                window.close_dialog(cx);
                                panel.open_managed_worktree(root, window, cx);
                            });
                        })),
                )
            })
            .when(!tree.main && !item.current && tree.available, |row| {
                row.child(
                    icon_button(
                        ("git-worktree-lock", index),
                        action_icon(
                            if tree.locked {
                                IconName::LockOpen
                            } else {
                                IconName::Lock
                            },
                            colors.warning,
                            !self.pending,
                        ),
                        if tree.locked {
                            t!("git.unlock_worktree")
                        } else {
                            t!("git.lock_worktree")
                        },
                    )
                    .disabled(self.pending)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.run(lock.clone(), window, cx);
                    })),
                )
            })
            .child(
                remove_button(
                    ("git-worktree-remove", index),
                    t!("git.remove_worktree"),
                    self.loading || self.pending || blocked.is_some(),
                    colors,
                    cx,
                )
                .debug_selector(move || format!("git-worktree-remove:{index}"))
                .when_some(blocked, |button, reason| button.tooltip(reason))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_form(
                        Form::RemoveTree {
                            path: target.clone(),
                            reference: reference.clone(),
                            preview: None,
                        },
                        Default::default(),
                        window,
                        cx,
                    );
                })),
            )
    }

    fn remote_row(
        &self,
        index: usize,
        remote: &git::GitRemote,
        colors: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let name = remote.name.clone();
        let url = remote.url.clone();
        let remove = ManageGit::RemoveRemote { name: name.clone() };
        let detail = t!("git.remove_remote_detail", remote = name).into_owned();
        row(index, &remote.name, remote.url.as_str(), None, colors)
            .child(
                icon_button(
                    ("git-remote-edit", index),
                    action_icon(IconName::Pencil, colors.accent, !self.pending),
                    t!("git.edit_remote"),
                )
                .disabled(self.pending)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_form(
                        Form::Remote(Some(name.clone())),
                        [url.clone(), String::new(), String::new()],
                        window,
                        cx,
                    );
                })),
            )
            .child(
                remove_button(
                    ("git-remote-remove", index),
                    t!("git.remove_remote"),
                    self.pending,
                    colors,
                    cx,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.start_confirmation(
                        t!("git.remove_remote"),
                        detail.clone(),
                        remove.clone(),
                        window,
                        cx,
                    );
                })),
            )
    }

    fn form_body(
        &self,
        form: &Form,
        colors: Palette,
        viewport_height: Pixels,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let field = |index: usize, label: Cow<'static, str>| {
            v_flex()
                .gap_1()
                .child(label.clone())
                .child(Input::new(&self.fields[index]).aria_label(label))
        };
        let mut body = v_flex().min_h_0().gap_2();
        body = match form {
            Form::Tree(tree) => body.child(self.tree_fields(tree, colors, window, cx)),
            Form::Branch(branch) => body.child(field(0, t!("git.branch_name"))).child(message(
                t!("git.branch_starting_from", branch = &branch.label),
                colors.muted,
            )),
            Form::Rename(_) => body.child(field(0, t!("git.branch_name"))),
            Form::DeleteBranch {
                name,
                oid,
                base,
                commits,
            } => body.child(branches::deletion_details(
                name,
                oid,
                base,
                commits.as_deref(),
                self.loading,
                colors,
            )),
            Form::Remote(name) => {
                if name.is_some() {
                    body.child(field(0, t!("git.remote_url")))
                } else {
                    body.child(field(0, t!("git.remote_name")))
                        .child(field(1, t!("git.remote_url")))
                }
            }
            Form::Upstream(_) => body
                .child(field(0, t!("git.upstream_branch")))
                .child(message(t!("git.upstream_help"), colors.muted)),
            Form::Confirm(_, detail, _) => body.child(message(detail.clone(), colors.ink)),
            Form::RemoveTree { preview, .. } => {
                body.when_some(preview.as_deref(), |body, preview| {
                    body.child(worktree_removal_details(preview, colors, viewport_height))
                })
            }
        };
        let destructive = matches!(
            form,
            Form::DeleteBranch { .. }
                | Form::RemoveTree { .. }
                | Form::Confirm(_, _, ManageGit::RemoveRemote { .. })
        );
        let label = if self.pending {
            t!("git.management_running")
        } else if matches!(form, Form::Tree(_)) {
            t!("git.worktree_create")
        } else {
            form.title()
        };
        body.child(
            h_flex()
                .flex_shrink_0()
                .justify_end()
                .gap_2()
                .child(crate::workspace::dialog_action_button(
                    action_button("git-management-cancel")
                        .debug_selector(|| "git-management-cancel".into())
                        .secondary()
                        .label(t!("common.cancel")),
                    self.pending || self.loading && matches!(form, Form::RemoveTree { .. }),
                    {
                        let dialog = cx.entity();
                        move |window, cx| {
                            if dialog.update(cx, |this, cx| this.cancel(window, cx)) {
                                window.close_dialog(cx);
                            }
                        }
                    },
                ))
                .child(crate::workspace::dialog_action_button(
                    action_button("git-management-apply")
                        .debug_selector(|| "git-management-apply".into())
                        .when(destructive, |button| button.danger())
                        .when(!destructive, |button| button.primary())
                        .label(label),
                    self.pending
                        || self.loading
                        || matches!(form, Form::Tree(_)) && self.make_operation(cx).is_none()
                        || matches!(form, Form::RemoveTree { preview: None, .. }),
                    {
                        let dialog = cx.entity();
                        move |window, cx| {
                            dialog.update(cx, |this, cx| {
                                this.confirm_active_form(window, cx);
                            });
                        }
                    },
                )),
        )
    }
}

fn worktree_removal_details(
    preview: &WorktreeRemovalPreview,
    colors: Palette,
    viewport_height: Pixels,
) -> impl IntoElement {
    let text = |value, color| message(value, color).px_1().py_1();
    let path = crate::paths::display(&preview.path);
    let detail = match &preview.action {
        WorktreeRemovalAction::DeleteDirectory
        | WorktreeRemovalAction::DeleteStaleDirectory { .. } => {
            t!("git.worktree_delete_directory_detail", path = path)
        }
        WorktreeRemovalAction::RemoveRecord => t!("git.worktree_remove_record_detail", path = path),
    };
    let mut body = v_flex()
        .debug_selector(|| "git-worktree-removal-details".into())
        .id("git-worktree-removal-details")
        .max_h(viewport_height * 0.6)
        .overflow_y_scroll()
        .gap_1()
        .child(text(detail, colors.ink))
        .child(text(Cow::Owned(preview.reference.clone()), colors.muted));
    if let WorktreeRemovalAction::DeleteStaleDirectory { reason } = &preview.action
        && !reason.is_empty()
    {
        body = body.child(text(
            t!("git.worktree_registration_reason", reason = reason),
            colors.ink,
        ));
    }
    if preview.detached_unreferenced {
        body = body.child(text(
            t!(
                "git.worktree_detached_removal_warning",
                head = preview.head.as_deref().unwrap_or("HEAD")
            ),
            colors.danger,
        ));
    }
    if preview.entries.is_empty() {
        let status = match preview.action {
            WorktreeRemovalAction::DeleteDirectory => Some(t!("git.clean_worktree")),
            WorktreeRemovalAction::DeleteStaleDirectory { .. } => {
                Some(t!("git.worktree_empty_directory"))
            }
            WorktreeRemovalAction::RemoveRecord => None,
        };
        if let Some(status) = status {
            body = body.child(text(status, colors.muted));
        }
    } else {
        let details = v_flex()
            .debug_selector(|| "git-worktree-removal-entries".into())
            .children(preview.entries.iter().map(|(status, path)| {
                let label = match status.as_str() {
                    "??" => t!("git.worktree_entry_untracked"),
                    "!!" => t!("git.worktree_entry_ignored"),
                    "" => Cow::Borrowed(""),
                    code => t!("git.worktree_entry_tracked", status = code.trim()),
                };
                let path = path.escape_debug().to_string();
                let arrow = if status.contains(['R', 'C']) {
                    let mut separators = path.match_indices(" → ");
                    separators.next().and_then(|(start, _)| {
                        separators
                            .next()
                            .is_none()
                            .then_some(label.len() + 2 + start + 1)
                    })
                } else {
                    None
                };
                let text = if label.is_empty() {
                    path
                } else {
                    format!("{label}  {path}")
                };
                if arrow.is_some() {
                    let row = message(SharedString::default(), colors.ink).px_1().py_1();
                    ArrowLabel {
                        text: text.into(),
                        arrow,
                    }
                    .render(row)
                } else {
                    message(text, colors.ink).px_1().py_1()
                }
            }));
        body = body
            .child(details)
            .when(preview.entry_count > preview.entries.len(), |body| {
                body.child(text(
                    t!(
                        "git.worktree_more_entries",
                        count = preview.entry_count - preview.entries.len()
                    ),
                    colors.muted,
                ))
            });
    }
    body
}

fn row(
    index: usize,
    title: &str,
    description: impl Into<SharedString>,
    status: Option<SharedString>,
    colors: Palette,
) -> Stateful<Div> {
    h_flex()
        .id(("git-management-row", index))
        .gap_1()
        .py_1()
        .border_t_1()
        .border_color(colors.border)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(div().font_semibold().truncate().child(title.to_owned()))
                .child(
                    div()
                        .text_size(GIT_BADGE_SIZE)
                        .text_color(colors.muted)
                        .truncate()
                        .child(description.into()),
                )
                .when_some(status, |label, status| {
                    label.child(
                        div()
                            .text_size(GIT_BADGE_SIZE)
                            .text_color(colors.muted)
                            .child(status),
                    )
                }),
        )
}

impl Render for ManagementDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = Palette::for_mode(cx.theme().mode);
        let viewport_height = window.viewport_size().height;
        let paddings = window_paddings(window);
        // Leave room below the anchor so tall content scrolls in place.
        let content_height = viewport_height
            - paddings.top
            - paddings.bottom
            - GIT_OPERATION_DIALOG_TOP
            - (GIT_OPERATION_DIALOG_PADDING + px(1.)) * 2.
            - cx.theme().spacing_tokens().lg;
        let can_create = !self.pending && !self.loading && self.data.is_some();
        let form = self.form.as_ref();
        let filter = if form.is_none() {
            match self.page {
                Page::Trees => Some(&self.tree_filter),
                Page::Branches => Some(&self.branch_filter),
                Page::RemoteBranches => Some(&self.remote_filter),
                Page::Remotes | Page::Standalone => None,
            }
        } else {
            None
        };
        let label = match self.page {
            Page::Trees => t!("git.new_worktree"),
            Page::Branches => t!("git.local_branches"),
            Page::RemoteBranches => t!("git.remote_branches"),
            Page::Remotes => t!("git.add_remote"),
            Page::Standalone => t!("git.set_upstream"),
        };
        let heading = if let Some(form) = form {
            h_flex()
                .flex_1()
                .min_w_0()
                .font_semibold()
                .child(form.title())
                .into_any_element()
        } else if matches!(
            self.page,
            Page::Trees | Page::Branches | Page::RemoteBranches
        ) {
            topbar_segments(colors)
                .id("git-management-tabs")
                .role(Role::Group)
                .children(
                    [
                        (
                            Page::Trees,
                            "git-management-trees",
                            t!("repository.worktrees"),
                            IconName::FolderGit2,
                        ),
                        (
                            Page::Branches,
                            "git-management-branches",
                            t!("git.local_branches"),
                            IconName::GitBranch,
                        ),
                        (
                            Page::RemoteBranches,
                            "git-management-remote-branches",
                            t!("git.remote_branches"),
                            IconName::Cloud,
                        ),
                    ]
                    .into_iter()
                    .map(|(page, id, label, glyph)| {
                        topbar_segment(id, self.page == page, colors)
                            .label(label)
                            .icon(glyph)
                            .icon_size(px(14.))
                            .disabled(self.pending)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.page = page;
                                this.error = None;
                                cx.notify();
                            }))
                    }),
                )
                .into_any_element()
        } else {
            h_flex()
                .font_semibold()
                .child(t!("git.manage_remotes"))
                .into_any_element()
        };
        let surface_id = if form.is_some() {
            "git-management-form"
        } else {
            "git-management-dialog"
        };
        let close_id = if form.is_some() {
            "git-management-form-close"
        } else {
            "git-management-close"
        };
        v_flex()
            .id(surface_id)
            .gap_2()
            .w_full()
            .max_h(content_height.max(px(64.)))
            .overflow_y_scroll()
            .child(
                h_flex()
                    .gap_2()
                    .child(heading)
                    .child(div().flex_1().min_w_0())
                    .when(
                        form.is_none() && matches!(self.page, Page::Trees | Page::Remotes),
                        |header| {
                            header.child(
                                action_button("git-management-new")
                                    .small()
                                    .secondary()
                                    .debug_selector(|| "git-management-new".into())
                                    .icon(action_icon(IconName::Plus, colors.accent, can_create))
                                    .label(label)
                                    .disabled(!can_create)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let (form, values) = match this.page {
                                            Page::Trees => (
                                                Form::Tree(TreeForm::new(None)),
                                                Default::default(),
                                            ),
                                            _ => (Form::Remote(None), Default::default()),
                                        };
                                        this.open_form(form, values, window, cx);
                                    })),
                            )
                        },
                    )
                    .when(
                        form.is_none() && self.page == Page::RemoteBranches,
                        |header| {
                            let can_fetch = can_create
                                && self
                                    .data
                                    .as_ref()
                                    .is_some_and(|data| !data.remotes.is_empty());
                            header.child(
                                action_button("git-management-fetch")
                                    .small()
                                    .secondary()
                                    .icon(action_icon(
                                        IconName::CloudDownload,
                                        colors.accent,
                                        can_fetch,
                                    ))
                                    .label(t!("git.fetch"))
                                    .debug_selector(|| "git-management-fetch".into())
                                    .disabled(!can_fetch)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.run(ManageGit::Fetch { remote: None }, window, cx);
                                    })),
                            )
                        },
                    )
                    .child(
                        icon_button(close_id, IconName::X, t!("common.close"))
                            .debug_selector(move || close_id.into())
                            .disabled(self.pending)
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.cancel(window, cx) {
                                    window.close_dialog(cx);
                                }
                            })),
                    ),
            )
            .when_some(self.error.as_ref(), |body, error| {
                body.child(message(error.clone(), colors.danger))
            })
            .when(self.loading, |body| {
                body.child(message(t!("git.management_loading"), colors.muted))
            })
            .when_some(form, |body, form| {
                body.child(self.form_body(form, colors, viewport_height, window, cx))
            })
            .when_some(filter, |body, filter| {
                body.child(
                    div().debug_selector(move || filter.selector.into()).child(
                        search_input(&filter.input, filter.selector, window, cx)
                            .aria_label(t!(filter.label)),
                    ),
                )
            })
            .when_some(
                self.data.as_ref().filter(|_| form.is_none()),
                |body, data| {
                    let list = v_flex()
                        .id("git-management-rows")
                        .max_h((viewport_height * 0.58).min(px(430.)))
                        .overflow_y_scroll()
                        .when_some(filter, |list, filter| list.track_scroll(&filter.scroll));
                    let list = match self.page {
                        Page::Trees => self.tree_rows(list, &data.trees, colors, cx),
                        Page::Branches => self.local_branch_rows(list, data, colors, cx),
                        Page::RemoteBranches => self.remote_branch_rows(list, data, colors, cx),
                        Page::Remotes => list
                            .children(
                                data.remotes
                                    .iter()
                                    .enumerate()
                                    .map(|(index, item)| self.remote_row(index, item, colors, cx)),
                            )
                            .when(data.remotes.is_empty(), |list| {
                                list.child(message(t!("git.no_remotes"), colors.muted))
                            }),
                        Page::Standalone => list,
                    };
                    body.child(list)
                },
            )
    }
}

struct UpstreamDialog {
    detail: SharedString,
    result: Option<Result<git::UpstreamComparison, String>>,
}

impl Render for UpstreamDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = Palette::for_mode(cx.theme().mode);
        let mut content = v_flex()
            .id("git-upstream-comparison")
            .gap_2()
            .child(self.detail.clone());
        match self.result.as_ref() {
            Some(Ok(comparison)) => {
                for (title, commits) in [
                    (t!("git.outgoing_commits"), &comparison.outgoing),
                    (t!("git.incoming_commits"), &comparison.incoming),
                ] {
                    content = content.child(div().font_semibold().child(title)).children(
                        commits.iter().map(|commit| {
                            h_flex()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_color(colors.muted)
                                        .child(commit.oid.clone()),
                                )
                                .child(div().min_w_0().truncate().child(commit.subject.clone()))
                        }),
                    );
                    if commits.is_empty() {
                        content = content.child(
                            div()
                                .text_color(colors.muted)
                                .child(t!("git.no_commits_in_direction")),
                        );
                    }
                }
            }
            Some(Err(error)) => content = content.child(message(error.clone(), colors.danger)),
            None => content = content.child(message(t!("git.management_loading"), colors.muted)),
        }
        content.max_h(px(350.)).overflow_y_scroll()
    }
}

impl GitPanel {
    fn worktree_location(&self, path: &std::path::Path) -> PathBuf {
        self.repository
            .ssh
            .as_ref()
            .map_or_else(|| path.to_owned(), |ssh| ssh.target().locator(path))
    }

    fn open_managed_worktree(
        &mut self,
        root: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        _ = self.workspace.update(cx, |workspace, cx| {
            workspace.open_repository(Location { root, file: None }, window, cx);
        });
    }

    pub(super) fn integration_tip(&self) -> Option<HistoryTip> {
        let history = self.history.as_ref()?;
        Some(HistoryTip {
            branch: history.checkout.clone()?,
            oid: history.head.clone()?,
        })
    }

    pub(super) fn management_control(&self, cx: &Context<Self>) -> Button {
        let theme = cx.theme();
        let actions = ActionColors::for_mode(theme.mode);
        action_button("git-management")
            .secondary()
            .label_size(theme.control_font_size)
            .icon(action_icon(IconName::Settings2, actions.manage, true))
            .icon_size(px(14.))
            .label(t!("git.manage"))
            .tooltip(t!("git.manage_trees_branches"))
            .accessibility_label(t!("git.manage_trees_branches"))
            .debug_selector(|| "git-management".into())
            .on_click(cx.listener(|this, _, window, cx| {
                ManagementDialog::open(
                    this,
                    ManagementContent::List(Page::Trees, None),
                    window,
                    cx,
                );
            }))
    }

    pub(super) fn remote_control(
        &self,
        id: &'static str,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let owner = cx.weak_entity();
        let mode = cx.theme().mode;
        let colors = Palette::for_mode(mode);
        let actions = ActionColors::for_mode(mode);
        let history = self.history.as_ref();
        let checkout = history
            .and_then(|history| history.checkout.as_ref())
            .cloned();
        let source =
            history.and_then(|history| Some((history.checkout.clone()?, history.head.clone()?)));
        let tracking = history
            .and_then(|history| {
                history
                    .branches
                    .iter()
                    .find(|branch| Some(&branch.reference) == checkout.as_ref())
            })
            .and_then(|branch| branch.tracking.clone())
            .filter(|tracking| !tracking.remote.is_empty() && tracking.remote != ".");
        let busy = self.writes_busy(cx);
        let can_push = !busy && source.is_some();
        let can_pull = can_push && tracking.is_some();
        let can_compare = tracking.as_ref().is_some_and(|tracking| !tracking.gone);
        let can_set_upstream = !busy && checkout.is_some();
        let push = quiet_button(format!("{id}-push"))
            .debug_selector(move || format!("{id}-push"))
            .with_size(px(24.))
            .px_1()
            .icon(action_icon(IconName::Upload, colors.accent, can_push))
            .icon_size(px(14.))
            .label(t!("git.push"))
            .disabled(!can_push)
            .on_click({
                let (owner, source) = (owner.clone(), source.clone());
                move |_, window, cx| {
                    if let Some((source, oid)) = source.clone() {
                        _ = owner.update(cx, |panel, cx| panel.open_push(source, oid, window, cx));
                    }
                }
            });
        div().debug_selector(move || id.into()).child(
            DropdownButton::new(id)
                .button(push)
                .menu_accessibility_label(t!("git.remote_operations"))
                .dropdown_menu(move |menu, _, _| {
                    let mut menu = menu;
                    if let Some(checkout) = checkout.as_ref() {
                        menu = menu
                            .item(
                                PopupMenuItem::new(t!(
                                    "git.operation_checkout",
                                    branch = branch_name(checkout)
                                ))
                                .icon(action_icon(IconName::GitBranch, colors.muted, true))
                                .disabled(true),
                            )
                            .separator();
                    }
                    let fetch = PopupMenuItem::new(t!("git.fetch"))
                        .icon(action_icon(IconName::CloudDownload, actions.fetch, !busy))
                        .disabled(busy)
                        .on_click({
                            let owner = owner.clone();
                            let remote = tracking.as_ref().map(|tracking| tracking.remote.clone());
                            move |_, window, cx| {
                                _ = owner.update(cx, |panel, cx| {
                                    if let Err(error) = panel.run_management(
                                        ManageGit::Fetch {
                                            remote: remote.clone(),
                                        },
                                        None,
                                        window,
                                        cx,
                                    ) {
                                        panel.report_operation_error(error, window, cx);
                                    }
                                });
                            }
                        });
                    let pull = |rebase| {
                        PopupMenuItem::new(if rebase {
                            t!("git.pull_rebase")
                        } else {
                            t!("git.pull_ff")
                        })
                        .icon(action_icon(IconName::Download, actions.pull, can_pull))
                        .disabled(!can_pull)
                        .on_click({
                            let (owner, source, tracking) =
                                (owner.clone(), source.clone(), tracking.clone());
                            move |_, window, cx| {
                                if let (Some((source, oid)), Some(tracking)) =
                                    (source.clone(), tracking.clone())
                                {
                                    _ = owner.update(cx, |panel, cx| {
                                        panel.start_history_edit(
                                            HistoryEdit::Integrate(
                                                HistoryTip {
                                                    branch: source,
                                                    oid,
                                                },
                                                Integration::Pull {
                                                    remote: tracking.remote,
                                                    upstream: tracking.reference,
                                                    rebase,
                                                },
                                            ),
                                            window,
                                            cx,
                                        );
                                    });
                                }
                            }
                        })
                    };
                    let compare = PopupMenuItem::new(t!("git.compare_upstream"))
                        .icon(action_icon(
                            IconName::GitCompareArrows,
                            colors.warning,
                            can_compare,
                        ))
                        .disabled(!can_compare)
                        .on_click({
                            let (owner, tracking, checkout) =
                                (owner.clone(), tracking.clone(), checkout.clone());
                            move |_, window, cx| {
                                if let (Some(tracking), Some(source)) =
                                    (tracking.clone(), checkout.clone())
                                {
                                    _ = owner.update(cx, |panel, cx| {
                                        panel.compare_tracking(source, tracking, window, cx)
                                    });
                                }
                            }
                        });
                    let upstream = PopupMenuItem::new(t!("git.set_upstream"))
                        .icon(action_icon(
                            IconName::Link2,
                            actions.upstream,
                            can_set_upstream,
                        ))
                        .disabled(!can_set_upstream)
                        .on_click({
                            let (owner, checkout, tracking) =
                                (owner.clone(), checkout.clone(), tracking.clone());
                            move |_, window, cx| {
                                if let Some(source) = checkout.clone() {
                                    let name = tracking
                                        .as_ref()
                                        .map(|item| branch_name(&item.reference).to_owned())
                                        .unwrap_or_default();
                                    _ = owner.update(cx, |panel, cx| {
                                        ManagementDialog::open(
                                            panel,
                                            ManagementContent::Form(
                                                Form::Upstream(source),
                                                [name, String::new(), String::new()],
                                                None,
                                            ),
                                            window,
                                            cx,
                                        );
                                    });
                                }
                            }
                        });
                    menu.item(fetch)
                        .item(pull(false))
                        .item(pull(true))
                        .item(compare)
                        .separator()
                        .item(upstream)
                        .item(
                            PopupMenuItem::new(t!("git.manage_remotes"))
                                .icon(action_icon(IconName::Server, actions.remotes, true))
                                .on_click({
                                    let owner = owner.clone();
                                    move |_, window, cx| {
                                        _ = owner.update(cx, |panel, cx| {
                                            ManagementDialog::open(
                                                panel,
                                                ManagementContent::List(Page::Remotes, None),
                                                window,
                                                cx,
                                            )
                                        });
                                    }
                                }),
                        )
                }),
        )
    }

    pub(super) fn open_push(
        &self,
        source: String,
        oid: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        PushDialog::open(self, source, oid, window, cx);
    }

    fn compare_tracking(
        &self,
        source: String,
        tracking: git::Tracking,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let detail = t!(
            "git.compare_upstream_detail",
            branch = branch_name(&source),
            upstream = branch_name(&tracking.reference),
            ahead = tracking.ahead,
            behind = tracking.behind
        )
        .into_owned();
        let owner = cx.weak_entity();
        let comparison = cx.new(|_| UpstreamDialog {
            detail: detail.into(),
            result: None,
        });
        let backend = self.backend.clone();
        let reference = tracking.reference.clone();
        let task = cx.background_spawn(async move { backend.compare_upstream(source, reference) });
        let view = comparison.downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let outcome = task
                .await
                .map_err(|error| management_error(&error, "git.compare_upstream_failed"));
            if let Some(view) = view.upgrade() {
                _ = view.update(cx, |view, cx| {
                    view.result = Some(outcome);
                    cx.notify();
                });
            }
        })
        .detach();
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .centered()
                .title(t!("git.compare_upstream"))
                .width(px(420.))
                .child(comparison.clone())
                .footer(
                    h_flex().justify_end().child(
                        action_button("git-browse-upstream")
                            .secondary()
                            .label(t!("git.browse_upstream"))
                            .on_click({
                                let (owner, reference) =
                                    (owner.clone(), tracking.reference.clone());
                                move |_, window, cx| {
                                    window.close_dialog(cx);
                                    _ = owner.update(cx, |panel, cx| {
                                        panel.select_branch(reference.clone(), window, cx)
                                    });
                                }
                            }),
                    ),
                )
                .on_ok(|_, _, _| false)
        });
    }

    fn run_management(
        &mut self,
        operation: ManageGit,
        dialog: Option<OperationDialog>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        anyhow::ensure!(!self.writes_busy(cx), t!("git.management_busy"));
        let worktree_path = match &operation {
            ManageGit::RemoveTree { path, .. } => Some(path),
            ManageGit::RemoveReviewedTree(preview) => Some(&preview.path),
            _ => None,
        };
        if let Some(path) = worktree_path {
            let path = self
                .repository
                .ssh
                .as_ref()
                .map_or_else(|| path.clone(), |ssh| ssh.target().locator(path));
            let current = window.window_handle();
            let open = cx
                .windows()
                .into_iter()
                .filter(|handle| *handle != current)
                .any(|handle| {
                    handle
                        .update(cx, |root, _, cx| {
                            root.downcast::<gpui_component::Root>()
                                .ok()
                                .and_then(|root| {
                                    root.read(cx).view().clone().downcast::<Workspace>().ok()
                                })
                                .is_some_and(|workspace| {
                                    workspace
                                        .read(cx)
                                        .repository
                                        .as_ref()
                                        .is_some_and(|repo| repo.root == path)
                                })
                        })
                        .unwrap_or(false)
                });
            anyhow::ensure!(!open, t!("git.worktree_open"));
        }
        if matches!(operation, ManageGit::Pull { .. }) {
            let dirty = self.editor.has_pending_projection(self)
                || self
                    .workspace
                    .read_with(cx, |workspace, _| {
                        workspace
                            .files
                            .values()
                            .any(|file| file.is_dirty() || file.unconfirmed_save.is_some())
                    })
                    .unwrap_or(true);
            anyhow::ensure!(!dirty, t!("git.pull_save_edits"));
        }
        let backend = self.backend.clone();
        let reviewed_removal = matches!(operation, ManageGit::RemoveReviewedTree(_));
        let created_branch = match &operation {
            ManageGit::AddTree { branch, .. } | ManageGit::AddTrackedTree { branch, .. } => {
                Some(format!("refs/heads/{branch}"))
            }
            _ => None,
        };
        let checkout = operation.switches_branch();
        if checkout {
            anyhow::ensure!(
                !self.has_unsaved_worktree_changes(cx),
                t!("git.history_edit_save_first")
            );
        }
        self.management_busy = true;
        let delete_form = match &operation {
            ManageGit::DeleteBranch { name, oid } => Some(Form::DeleteBranch {
                name: name.clone(),
                oid: oid.clone(),
                base: self
                    .history
                    .as_ref()
                    .and_then(|history| {
                        history
                            .branches
                            .iter()
                            .find(|branch| !branch.remote && branch.label == *name)
                    })
                    .and_then(|branch| branch.tracking.as_ref().filter(|tracking| !tracking.gone))
                    .map_or_else(|| "HEAD".to_owned(), |tracking| tracking.reference.clone()),
                commits: None,
            }),
            _ => None,
        };
        let (success, failure) = match operation {
            ManageGit::Fetch { .. } => (t!("git.fetch_finished"), "git.fetch_failed"),
            ManageGit::Pull { .. } => (t!("git.pull_finished"), "git.pull_failed"),
            ManageGit::Push { .. } | ManageGit::PushReviewed { .. } => {
                (t!("git.push_finished"), "git.push_failed")
            }
            ManageGit::RemoveTree { .. } | ManageGit::RemoveReviewedTree(_) => {
                (t!("git.worktree_removed"), "git.management_failed")
            }
            ManageGit::AddTree { .. } | ManageGit::AddTrackedTree { .. } => {
                (t!("git.worktree_created"), "git.management_failed")
            }
            _ => (t!("git.management_finished"), "git.management_failed"),
        };
        let success = success.into_owned();
        let task = cx.background_spawn(async move { backend.manage(operation) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.management_busy = false;
                let delete_form = delete_form.filter(|_| {
                    result.as_ref().is_err_and(|error| {
                        let text = error.to_string();
                        text == t!("git.branch_delete_requires_force")
                            || text == t!("git.branch_delete_requires_force", locale = "en")
                    })
                });
                let error_message = |error: &anyhow::Error| {
                    if checkout
                        && (error.to_string().contains("checkout")
                            || error.to_string().starts_with("fatal:"))
                    {
                        error.to_string()
                    } else {
                        management_error(error, failure)
                    }
                };
                let panel = cx.entity();
                let handled = match dialog {
                    Some(OperationDialog::Management(dialog)) => {
                        dialog.upgrade().is_some_and(|dialog| {
                            dialog.update(cx, |dialog, cx| {
                                dialog.pending = false;
                                match &result {
                                    Ok(()) if dialog.form.is_some() => {
                                        if created_branch.is_some() {
                                            // The worktree list clears this filter to reveal the new row.
                                            this.management_filters[0] = SharedString::default();
                                        }
                                        dialog.cancelled = true;
                                        window.close_dialog(cx);
                                        if let Some(parent) = &dialog.parent {
                                            _ = parent.update(cx, |parent, cx| {
                                                parent.reload_after_operation(
                                                    created_branch.clone(),
                                                    this.backend.clone(),
                                                    window,
                                                    cx,
                                                );
                                            });
                                        } else if created_branch.is_some() {
                                            ManagementDialog::open_content(
                                                panel.clone(),
                                                this.backend.clone(),
                                                dialog.ssh,
                                                ManagementContent::List(
                                                    Page::Trees,
                                                    created_branch.clone(),
                                                ),
                                                this.management_filters.clone(),
                                                window,
                                                cx,
                                            );
                                        }
                                    }
                                    Ok(()) => {
                                        dialog.reload_after_operation(
                                            None,
                                            this.backend.clone(),
                                            window,
                                            cx,
                                        );
                                    }
                                    Err(_) if let Some(form) = &delete_form => {
                                        ManagementDialog::open_content(
                                            panel.clone(),
                                            this.backend.clone(),
                                            dialog.ssh,
                                            ManagementContent::Form(
                                                form.clone(),
                                                Default::default(),
                                                Some(cx.weak_entity()),
                                            ),
                                            Default::default(),
                                            window,
                                            cx,
                                        );
                                    }
                                    Err(error) if reviewed_removal => {
                                        let changed = error.to_string();
                                        if (changed == t!("git.worktree_removal_changed")
                                            || changed
                                                == t!(
                                                    "git.worktree_removal_changed",
                                                    locale = "en"
                                                ))
                                            && matches!(dialog.form, Some(Form::RemoveTree { .. }))
                                        {
                                            dialog.load_tree_removal_preview(
                                                this.backend.clone(),
                                                window,
                                                cx,
                                            );
                                            dialog.error = Some(
                                                t!("git.worktree_removal_changed").into_owned(),
                                            );
                                        } else {
                                            dialog.error = Some(changed);
                                        }
                                    }
                                    Err(error) if created_branch.is_some() => {
                                        dialog.error = Some(error_message(error));
                                        dialog.load(this.backend.clone(), window, cx);
                                    }
                                    Err(error) => dialog.error = Some(error_message(error)),
                                }
                                cx.notify();
                            });
                            true
                        })
                    }
                    Some(OperationDialog::Push(dialog)) => dialog.upgrade().is_some_and(|dialog| {
                        dialog.update(cx, |dialog, cx| dialog.finished(&result, window, cx));
                        true
                    }),
                    None => false,
                };
                if !handled {
                    if let Some(form) = delete_form {
                        ManagementDialog::open(
                            this,
                            ManagementContent::Form(form, Default::default(), None),
                            window,
                            cx,
                        );
                    } else if let Err(error) = &result {
                        super::super::toast::error(window, cx, error_message(error));
                    }
                }
                if result.is_ok() {
                    if checkout {
                        this.follow_next_checkout = true;
                        this.selection = None;
                    }
                    use super::super::toast::{self, Message};
                    toast::post(Message::new(NotificationType::Success, success), window, cx);
                }
                this.refresh(window, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn management_messages_keep_user_guidance_and_hide_command_output() {
        let raw = anyhow::anyhow!(
            "Git read failed (exit status: 128)\nfatal: could not read credentials"
        );
        assert_eq!(
            management_error(&raw, "git.push_preview_unavailable"),
            t!("git.push_preview_unavailable")
        );
        let upstream = anyhow::anyhow!(
            "{} Git read failed (exit status: 128)",
            t!("git.push_upstream_failed", locale = "en")
        );
        assert_eq!(
            management_error(&upstream, "git.push_failed"),
            t!("git.push_upstream_failed")
        );
    }
}

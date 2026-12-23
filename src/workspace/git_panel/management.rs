use gpui_component::{
    Icon, ThemeMode, WindowExt as _,
    button::{ButtonCustomVariant, DropdownButton},
    checkbox::Checkbox,
    dialog::Dialog,
    notification::NotificationType,
    window_paddings,
};

use super::{inline_arrow::ArrowLabel, *};
use crate::git::{
    HistoryEdit, HistoryTip, Integration, ManageGit, ManagedBranch, ManagedTree, Management,
    WorktreeRemovalAction, WorktreeRemovalPreview,
};
use crate::remote::SshSession;
use crate::repository::{Location, Worktree};
use crate::workspace::{
    CompleteSuggestion,
    path_completion::{
        PathCompletion, PathCompletionMode, PathCompletionSource, normalize_worktree_path,
    },
    topbar_segment, topbar_segments,
};

mod branch_completion;
mod branches;
mod push;
mod tags;
mod tree_form;
use branch_completion::{BranchNameCandidate, BranchNameCompletion, is_valid_branch_name};
pub(super) use branches::{BranchMenu, create_action_color, menu_icon};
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
        "git.branch_fast_forward_diverged",
        "git.invalid_commit_id",
        "git.invalid_tag_name",
        "git.tag_exists",
        "git.upgrade_management",
        "git.upgrade_push_review",
        "git.upgrade_branch_operations",
        "git.upgrade_worktree_tracking",
    ]
    .into_iter()
    .find(|key| message == t!(*key) || message == t!(*key, locale = "en"))
    .map_or_else(
        || {
            if message.contains("was not found on ") || message.contains("上未找到标签 ") {
                message
            } else {
                t!(fallback).into_owned()
            }
        },
        |key| t!(key).into_owned(),
    )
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
    Tags,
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
pub(in crate::workspace::git_panel) enum StartPoint {
    Branch(git::Branch),
    Tag {
        reference: String,
        label: String,
        oid: String,
    },
    Commit {
        oid: String,
        short: String,
        subject: String,
    },
}

impl StartPoint {
    pub(super) fn oid(&self) -> &str {
        match self {
            Self::Branch(branch) => &branch.oid,
            Self::Tag { oid, .. } | Self::Commit { oid, .. } => oid,
        }
    }

    fn reference(&self) -> Option<&str> {
        match self {
            Self::Branch(branch) => Some(&branch.reference),
            Self::Tag { reference, .. } => Some(reference),
            Self::Commit { .. } => None,
        }
    }

    fn remote_branch(&self) -> Option<&git::Branch> {
        match self {
            Self::Branch(branch) if branch.remote => Some(branch),
            _ => None,
        }
    }

    fn display_label(&self) -> String {
        match self {
            Self::Branch(branch) => branch.label.clone(),
            Self::Tag { label, .. } => label.clone(),
            Self::Commit { short, subject, .. } => {
                if subject.is_empty() {
                    short.clone()
                } else {
                    format!("{short} · {subject}")
                }
            }
        }
    }

    fn branch_label(&self, remotes: &[git::GitRemote]) -> Option<String> {
        match self {
            Self::Branch(branch) => Some(if branch.remote {
                tree_form::remote_branch_name_from_remotes(branch, remotes).to_owned()
            } else {
                branch.label.clone()
            }),
            Self::Tag { .. } | Self::Commit { .. } => None,
        }
    }
}

#[derive(Clone)]
struct UpstreamForm {
    source: String,
    current_upstream: Option<String>,
    remotes: Vec<String>,
    show_suggestions: bool,
    cursor: Option<usize>,
    scroll: ScrollHandle,
    input_bounds: Rc<std::cell::Cell<Bounds<Pixels>>>,
}

impl UpstreamForm {
    fn new(source: String, current_upstream: Option<String>, remotes: Vec<String>) -> Self {
        Self {
            source,
            current_upstream,
            remotes,
            show_suggestions: false,
            cursor: None,
            scroll: ScrollHandle::new(),
            input_bounds: Rc::new(std::cell::Cell::new(Bounds::default())),
        }
    }

    fn suggestions(&self, query: &str) -> Vec<&str> {
        let trimmed = query.trim();
        let needle = trimmed.to_lowercase();
        if needle.is_empty()
            || self
                .current_upstream
                .as_deref()
                .is_some_and(|current| current.eq_ignore_ascii_case(trimmed))
        {
            return self.remotes.iter().take(40).map(String::as_str).collect();
        }
        let mut prefix = Vec::new();
        let mut contains = Vec::new();
        for remote in &self.remotes {
            let lower = remote.to_lowercase();
            if lower.starts_with(&needle) {
                prefix.push(remote.as_str());
            } else if lower.contains(&needle) {
                contains.push(remote.as_str());
            }
        }
        prefix.extend(contains);
        prefix.truncate(40);
        prefix
    }
}

#[derive(Clone)]
struct CleanBranchCandidate {
    name: String,
    oid: String,
    merged: bool,
    gone: bool,
    selected: bool,
}

#[derive(Clone)]
struct CleanBranchesForm {
    candidates: Vec<CleanBranchCandidate>,
    scroll: ScrollHandle,
}

impl CleanBranchesForm {
    fn from_management(data: &Management) -> Self {
        let candidates = data
            .branches
            .iter()
            .filter(|item| {
                item.worktree.is_none()
                    && (item.merged || item.branch.tracking.as_ref().is_some_and(|t| t.gone))
            })
            .map(|item| CleanBranchCandidate {
                name: item.branch.label.clone(),
                oid: item.branch.oid.clone(),
                merged: item.merged,
                gone: item.branch.tracking.as_ref().is_some_and(|t| t.gone),
                selected: item.merged,
            })
            .collect();
        Self {
            candidates,
            scroll: ScrollHandle::new(),
        }
    }

    fn selected_count(&self) -> usize {
        self.candidates.iter().filter(|item| item.selected).count()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MoveBranchKind {
    AtTarget,
    FastForward,
    NonFastForward,
}

#[derive(Clone)]
struct MoveBranchForm {
    oid: String,
    short: String,
    subject: String,
    selected: Option<String>,
    statuses: HashMap<String, MoveBranchKind>,
    scroll: ScrollHandle,
}

impl MoveBranchForm {
    fn new(oid: String, short: String, subject: String) -> Self {
        Self {
            oid,
            short,
            subject,
            selected: None,
            statuses: HashMap::new(),
            scroll: ScrollHandle::new(),
        }
    }
}

#[derive(Clone)]
enum Form {
    Tree(TreeForm),
    Branch {
        start: StartPoint,
        checkout: bool,
        track: bool,
    },
    Rename(git::Branch),
    DeleteBranch {
        name: String,
        oid: String,
        base: String,
        commits: Option<Vec<git::UpstreamCommit>>,
    },
    CleanBranches(CleanBranchesForm),
    MoveBranch(MoveBranchForm),
    Remote {
        editing: Option<(String, String)>,
        existing: Vec<String>,
    },
    Upstream(UpstreamForm),
    CreateTag(tags::CreateTagForm),
    PushTag(tags::PushTagForm),
    DeleteRemoteTag(tags::DeleteRemoteTagForm),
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
            Self::Branch { checkout: true, .. } => t!("git.branch_create_and_checkout"),
            Self::Branch {
                checkout: false, ..
            } => t!("git.branch_create"),
            Self::Rename(_) => t!("git.rename_branch"),
            Self::DeleteBranch { .. } => t!("git.branch_force_delete"),
            Self::CleanBranches(_) => t!("git.clean_branches_title"),
            Self::MoveBranch(_) => t!("git.move_branch_title"),
            Self::Remote { editing: None, .. } => t!("git.add_remote"),
            Self::Remote {
                editing: Some(_), ..
            } => t!("git.edit_remote"),
            Self::Upstream(_) => t!("git.set_upstream"),
            Self::CreateTag(_) => t!("git.create_tag_title"),
            Self::PushTag(_) => t!("git.push_tag_title"),
            Self::DeleteRemoteTag(_) => t!("git.delete_remote_tag_title"),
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
    path_completion: PathCompletion,
    suppress_next_path_completion_refresh: bool,
    branch_completion: BranchNameCompletion,
    home: Option<PathBuf>,
    ssh_session: Option<SshSession>,
    tree_filter: ListFilter,
    branch_filter: ListFilter,
    remote_filter: ListFilter,
    tag_filter: ListFilter,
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
            panel.repository.ssh.clone(),
            content,
            panel.management_filters.clone(),
            window,
            cx,
        );
    }

    fn open_content(
        panel: Entity<GitPanel>,
        backend: git::Backend,
        ssh_session: Option<SshSession>,
        content: ManagementContent,
        saved_filters: [SharedString; 4],
        window: &mut Window,
        cx: &mut App,
    ) {
        let ssh = ssh_session.is_some();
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
            Some(
                Form::Branch { .. }
                    | Form::Rename(_)
                    | Form::Remote { .. }
                    | Form::Upstream(_)
                    | Form::MoveBranch(_)
                    | Form::CreateTag(_)
            )
        );
        let needs_data = form.as_ref().is_none_or(|form| {
            matches!(
                form,
                Form::Tree(_)
                    | Form::MoveBranch(_)
                    | Form::CreateTag(_)
                    | Form::PushTag(_)
                    | Form::DeleteRemoteTag(_)
            )
        });
        let move_branch_form = matches!(form, Some(Form::MoveBranch(_)));
        let home =
            std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
        let fields = std::array::from_fn(|ix| {
            cx.new(|cx| {
                let state = InputState::new(window, cx).default_value(values[ix].as_str());
                if ix == 0 && move_branch_form {
                    state.placeholder(t!("git.search_local_branches"))
                } else {
                    state
                }
            })
        });
        let dialog = cx.new(|cx: &mut Context<Self>| {
            let field_events = std::array::from_fn(|ix| {
                cx.subscribe_in(&fields[ix], window, move |this, _, event, window, cx| {
                    if matches!(this.form, Some(Form::Tree(_))) {
                        this.tree_field_event(ix, event, window, cx);
                    } else {
                        this.other_field_event(ix, event, window, cx);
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
                path_completion: PathCompletion::new(),
                suppress_next_path_completion_refresh: false,
                branch_completion: BranchNameCompletion::new(),
                home,
                ssh_session,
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
                tag_filter: filter(3, "git.search_tags", "git-management-tag-filter"),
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
                    confirm.update(cx, |this, cx| {
                        if !this.has_open_popup() {
                            this.confirm_active_form(window, cx);
                        }
                    });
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

    fn has_open_popup(&self) -> bool {
        self.path_completion.is_open()
            || self.branch_completion.is_open()
            || matches!(
                self.form,
                Some(Form::Upstream(ref upstream)) if upstream.show_suggestions
            )
            || matches!(
                self.form,
                Some(Form::Tree(ref tree)) if tree.show_suggestions
            )
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.pending || self.cancelled {
            return false;
        }
        if self.path_completion.is_open() {
            self.path_completion.clear();
            cx.notify();
            return false;
        }
        if self.branch_completion.is_open() {
            self.branch_completion.close();
            cx.notify();
            return false;
        }
        if let Some(Form::Upstream(upstream)) = &mut self.form
            && upstream.show_suggestions
        {
            upstream.show_suggestions = false;
            upstream.cursor = None;
            cx.notify();
            return false;
        }
        if let Some(Form::Tree(tree)) = &mut self.form
            && tree.show_suggestions
            && !tree.suggestions_auto_opened
        {
            tree.show_suggestions = false;
            tree.cursor = None;
            cx.notify();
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

    fn other_field_event(
        &mut self,
        index: usize,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pending || self.loading {
            return;
        }
        match event {
            InputEvent::Change => {
                self.error = None;
                if index == 0 {
                    if let Some(Form::Upstream(upstream)) = &mut self.form {
                        upstream.show_suggestions = true;
                        upstream.cursor = None;
                        upstream.scroll.set_offset(point(px(0.), px(0.)));
                    } else if matches!(self.form, Some(Form::Branch { .. } | Form::Rename(_))) {
                        if self.fields[0].read(cx).focus_handle(cx).is_focused(window) {
                            self.on_branch_name_input_change(0, cx);
                        } else {
                            self.branch_completion.close();
                        }
                    }
                }
                cx.notify();
            }
            InputEvent::Blur if index == 0 => {
                if let Some(Form::Upstream(upstream)) = &mut self.form {
                    upstream.show_suggestions = false;
                    upstream.cursor = None;
                    cx.notify();
                } else if matches!(self.form, Some(Form::Branch { .. } | Form::Rename(_))) {
                    self.branch_completion.close();
                    cx.notify();
                }
            }
            InputEvent::PressEnter { .. } if index == 0 => {
                if matches!(self.form, Some(Form::Branch { .. } | Form::Rename(_)))
                    && self.branch_completion.is_open()
                {
                    if let Some(choice) = self.highlighted_branch_name_candidate(cx) {
                        self.choose_branch_name_completion(choice, window, cx);
                    } else {
                        self.branch_completion.close();
                        cx.notify();
                        self.confirm_active_form(window, cx);
                    }
                    return;
                }
                if let Some(Form::Upstream(upstream)) = &mut self.form
                    && upstream.show_suggestions
                {
                    let query = self.fields[0].read(cx).value();
                    let suggestions = upstream.suggestions(&query);
                    let chosen = upstream
                        .cursor
                        .and_then(|ix| suggestions.get(ix))
                        .copied()
                        .map(str::to_owned);
                    upstream.show_suggestions = false;
                    upstream.cursor = None;
                    if let Some(choice) = chosen {
                        self.fields[0].update(cx, |input, cx| input.set_value(choice, window, cx));
                        cx.notify();
                    } else {
                        cx.notify();
                        self.confirm_active_form(window, cx);
                    }
                    return;
                }
                self.confirm_active_form(window, cx);
            }
            InputEvent::PressEnter { .. } => self.confirm_active_form(window, cx),
            _ => {}
        }
    }

    fn upstream_ref_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Form::Upstream(upstream)) = &mut self.form else {
            return;
        };
        if self.loading || self.pending || self.fields[0].read(cx).is_composing() {
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" if upstream.show_suggestions => {
                self.other_field_event(
                    0,
                    &InputEvent::PressEnter {
                        secondary: false,
                        shift: false,
                    },
                    window,
                    cx,
                );
            }
            "down" | "up" => {
                let query = self.fields[0].read(cx).value();
                let count = upstream.suggestions(&query).len();
                if count == 0 {
                    return;
                }
                let previous = upstream.cursor;
                upstream.cursor = if event.keystroke.key == "down" {
                    Some(previous.map_or(0, |ix| (ix + 1) % count))
                } else {
                    Some(previous.map_or(count - 1, |ix| (ix + count - 1) % count))
                };
                upstream.show_suggestions = true;
                if let Some(index) = upstream.cursor {
                    upstream.scroll.scroll_to_item(index);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn remote_short_branch_names(&self, cx: &App) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut names = Vec::new();
        if let Some(data) = &self.data {
            for branch in data.remote_branches() {
                let name = tree_form::remote_branch_name_from_remotes(branch, &data.remotes);
                if seen.insert(name.to_owned()) {
                    names.push(name.to_owned());
                }
            }
            return names;
        }
        let _ = self.panel.read_with(cx, |panel, _| {
            if let Some(history) = &panel.history {
                for branch in history.branches.iter().filter(|branch| branch.remote) {
                    let name = tree_form::remote_branch_name_from_remotes(branch, &[]);
                    if seen.insert(name.to_owned()) {
                        names.push(name.to_owned());
                    }
                }
            }
        });
        names
    }

    fn branch_completion_context(
        &self,
        cx: &App,
    ) -> Option<(usize, Option<String>, Vec<String>, Vec<String>)> {
        let (field_index, preferred) = match self.form.as_ref()? {
            Form::Branch { start, .. } => {
                let remotes = self
                    .data
                    .as_ref()
                    .map(|data| data.remotes.as_slice())
                    .unwrap_or(&[]);
                (0, start.branch_label(remotes))
            }
            Form::Rename(branch) => (0, Some(branch.label.clone())),
            Form::Tree(tree) if tree.is_new_mode() => (
                1,
                self.data
                    .as_ref()
                    .and_then(|data| tree.preferred_branch_name(data)),
            ),
            _ => return None,
        };
        Some((
            field_index,
            preferred,
            self.local_branch_names(cx),
            self.remote_short_branch_names(cx),
        ))
    }

    fn branch_name_candidates(&self, cx: &App) -> Vec<BranchNameCandidate> {
        let Some((field_index, preferred, locals, remotes)) = self.branch_completion_context(cx)
        else {
            return Vec::new();
        };
        let query = self.fields[field_index].read(cx).value();
        self.branch_completion
            .candidates(&query, preferred.as_deref(), &locals, &remotes)
    }

    fn highlighted_branch_name_candidate(&self, cx: &App) -> Option<String> {
        let (field_index, preferred, locals, remotes) = self.branch_completion_context(cx)?;
        let query = self.fields[field_index].read(cx).value();
        self.branch_completion.highlighted_candidate(
            &query,
            preferred.as_deref(),
            &locals,
            &remotes,
        )
    }

    fn tab_branch_name_candidate(&self, cx: &App) -> Option<String> {
        let (field_index, preferred, locals, remotes) = self.branch_completion_context(cx)?;
        let query = self.fields[field_index].read(cx).value();
        self.branch_completion
            .tab_candidate(&query, preferred.as_deref(), &locals, &remotes)
    }

    fn on_branch_name_input_change(&mut self, index: usize, cx: &mut Context<Self>) {
        let value = self.fields[index].read(cx).value().to_string();
        self.branch_completion.on_change(&value);
        if self.branch_completion.is_open() && self.branch_name_candidates(cx).is_empty() {
            self.branch_completion.close();
        }
    }

    fn choose_branch_name_completion(
        &mut self,
        choice: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((field_index, _, _, _)) = self.branch_completion_context(cx) else {
            return;
        };
        self.fields[field_index].update(cx, |input, cx| {
            input.set_value(choice, window, cx);
            input.focus(window, cx);
        });
        self.branch_completion.close();
        self.error = None;
        if let Some(Form::Tree(tree)) = &mut self.form {
            tree.set_name_edited();
            self.suggest_tree_path(window, cx);
        }
        cx.notify();
    }

    fn branch_name_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((field_index, _, _, _)) = self.branch_completion_context(cx) else {
            return;
        };
        if self.loading || self.pending || self.fields[field_index].read(cx).is_composing() {
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" if self.branch_completion.is_open() => {
                if let Some(choice) = self.highlighted_branch_name_candidate(cx) {
                    self.choose_branch_name_completion(choice, window, cx);
                } else {
                    self.branch_completion.close();
                    cx.notify();
                    self.confirm_active_form(window, cx);
                }
                cx.stop_propagation();
            }
            "down" | "up" => {
                let count = self.branch_name_candidates(cx).len();
                if self
                    .branch_completion
                    .move_cursor(event.keystroke.key == "down", count)
                {
                    cx.stop_propagation();
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn branch_name_field(
        &self,
        field_id: &'static str,
        toggle_id: &'static str,
        dropdown_id: &'static str,
        option_prefix: &'static str,
        field_index: usize,
        disabled: bool,
        conflict: bool,
        conflict_selector: &'static str,
        invalid: bool,
        invalid_selector: &'static str,
        colors: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let show_completions = !disabled && self.branch_completion.is_open();
        let candidates = if show_completions {
            self.branch_name_candidates(cx)
        } else {
            Vec::new()
        };
        let priority =
            window.anchored_popup_priority(&self.fields[field_index].read(cx).focus_handle(cx), cx);
        let anchor_bounds = self.branch_completion.anchor_bounds();
        let select = cx.weak_entity();
        let dismiss = cx.weak_entity();
        v_flex()
            .id(field_id)
            .debug_selector(move || field_id.to_owned())
            .gap_1()
            .child(t!("git.branch_name"))
            .child(
                div()
                    .relative()
                    .when(show_completions, |el| el.key_context("SuggestionPopup"))
                    .on_action(cx.listener(|this, _: &CompleteSuggestion, window, cx| {
                        if let Some(choice) = this.tab_branch_name_candidate(cx) {
                            this.choose_branch_name_completion(choice, window, cx);
                        } else {
                            cx.propagate();
                        }
                    }))
                    .capture_key_down(cx.listener(Self::branch_name_key))
                    .child(
                        div()
                            .on_children_prepainted(move |bounds, _, _| {
                                if let Some(bounds) = bounds.first() {
                                    anchor_bounds.set(*bounds);
                                }
                            })
                            .child(
                                Input::new(&self.fields[field_index])
                                    .aria_label(t!("git.branch_name"))
                                    .disabled(disabled)
                                    .pr(input_icon_inset(window, px(20.)))
                                    .suffix(
                                        compact_icon_button(
                                            toggle_id,
                                            IconName::ChevronDown,
                                            t!("git.branch_name_suggestions"),
                                        )
                                        .debug_selector(move || toggle_id.to_owned())
                                        .size(px(20.))
                                        .icon_size(px(14.))
                                        .rounded(px(6.))
                                        .disabled(disabled)
                                        .tab_stop(false)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, window, cx| {
                                                if this.branch_completion.is_open() {
                                                    this.branch_completion.close();
                                                } else {
                                                    this.path_completion.clear();
                                                    if let Some(Form::Tree(tree)) = &mut this.form {
                                                        tree.show_suggestions = false;
                                                        tree.suggestions_auto_opened = false;
                                                        tree.cursor = None;
                                                    }
                                                    this.branch_completion.open();
                                                }
                                                this.fields[field_index]
                                                    .read(cx)
                                                    .focus_handle(cx)
                                                    .focus(window, cx);
                                                cx.stop_propagation();
                                                cx.notify();
                                            }),
                                        ),
                                    ),
                            ),
                    )
                    .when(show_completions, |field| {
                        field.child(self.branch_completion.render_dropdown(
                            dropdown_id,
                            option_prefix,
                            &candidates,
                            priority,
                            colors,
                            &self.fields[field_index],
                            move |choice, window, cx| {
                                _ = select.update(cx, |this, cx| {
                                    this.choose_branch_name_completion(choice, window, cx);
                                });
                            },
                            move |_, cx| {
                                _ = dismiss.update(cx, |this, cx| {
                                    this.branch_completion.close();
                                    cx.notify();
                                });
                            },
                            cx,
                        ))
                    }),
            )
            .when(conflict, |field| {
                field.child(
                    message(t!("git.worktree_branch_exists"), colors.danger)
                        .debug_selector(move || conflict_selector.to_owned()),
                )
            })
            .when(invalid, |field| {
                field.child(
                    message(t!("git.invalid_branch_name"), colors.danger)
                        .debug_selector(move || invalid_selector.to_owned()),
                )
            })
    }

    fn local_branch_names(&self, cx: &App) -> Vec<String> {
        if let Some(data) = &self.data {
            return data
                .branches
                .iter()
                .map(|item| item.branch.label.clone())
                .collect();
        }
        self.panel
            .read_with(cx, |panel, _| {
                panel
                    .history
                    .as_ref()
                    .map(|history| {
                        history
                            .branches
                            .iter()
                            .filter(|branch| !branch.remote)
                            .map(|branch| branch.label.clone())
                            .collect()
                    })
                    .unwrap_or_default()
            })
            .unwrap_or_default()
    }

    fn branch_conflict(&self, name: &str, exclude: Option<&str>, cx: &App) -> bool {
        let names = self.local_branch_names(cx);
        tree_form::branch_name_conflicts(
            names
                .iter()
                .map(String::as_str)
                .filter(|candidate| Some(*candidate) != exclude),
            name,
        )
    }

    fn form_ready(&self, cx: &App) -> bool {
        let field = |index: usize| self.fields[index].read(cx).value();
        match self.form.as_ref() {
            None => false,
            Some(Form::Tree(tree)) => self.data.as_ref().is_some_and(|data| {
                tree.operation(
                    data,
                    field(1).trim(),
                    field(2).trim(),
                    self.home.as_deref(),
                    self.ssh,
                )
                .is_some()
            }),
            Some(Form::Branch { .. }) => {
                let name = field(0);
                let name = name.trim();
                !name.is_empty()
                    && is_valid_branch_name(name)
                    && !self.branch_conflict(name, None, cx)
            }
            Some(Form::Rename(branch)) => {
                let name = field(0);
                let name = name.trim();
                !name.is_empty()
                    && is_valid_branch_name(name)
                    && name != branch.label
                    && !self.branch_conflict(name, Some(&branch.label), cx)
            }
            Some(Form::Remote {
                editing: None,
                existing,
            }) => {
                let name = field(0);
                let url = field(1);
                let name = name.trim();
                !name.is_empty()
                    && !name.starts_with('-')
                    && !url.trim().is_empty()
                    && !existing.iter().any(|candidate| candidate == name)
            }
            Some(Form::Remote {
                editing: Some((_, original_url)),
                ..
            }) => {
                let url = field(0);
                let url = url.trim();
                !url.is_empty() && url != original_url
            }
            Some(Form::Upstream(upstream)) => {
                let value = field(0);
                let value = value.trim();
                !value.is_empty()
                    && upstream
                        .current_upstream
                        .as_deref()
                        .is_none_or(|current| value != current)
            }
            Some(Form::CleanBranches(clean)) => clean.selected_count() > 0,
            Some(Form::MoveBranch(move_form)) => {
                let Some(selected) = move_form.selected.as_deref() else {
                    return false;
                };
                self.data.as_ref().is_some_and(|data| {
                    data.branches.iter().any(|item| {
                        item.worktree.is_none()
                            && item.branch.label == selected
                            && item.branch.oid != move_form.oid
                    })
                })
            }
            Some(Form::RemoveTree { preview, .. }) => preview.is_some(),
            Some(Form::DeleteBranch { .. } | Form::Confirm(..)) => true,
            Some(Form::CreateTag(tag)) => {
                let name = field(0);
                let name = name.trim();
                tags::is_valid_tag_name(name)
                    && !self.tag_conflict(name)
                    && (!tag.push_after || tag.remote.is_some())
            }
            Some(Form::PushTag(form)) => form.remote.is_some(),
            Some(Form::DeleteRemoteTag(form)) => form.remote.is_some(),
        }
    }

    fn confirm_active_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending || self.loading || !self.form_ready(cx) {
            return;
        }
        let open_created_worktree =
            matches!(self.form, Some(Form::Tree(ref tree)) if tree.open_after_create);
        let follow_push_tag = match &self.form {
            Some(Form::CreateTag(tag)) if tag.push_after => tag.remote.clone().map(|remote| {
                (
                    self.fields[0].read(cx).value().trim().to_owned(),
                    tag.oid.clone(),
                    remote,
                )
            }),
            _ => None,
        };
        if let Some(operation) = self.make_operation(cx) {
            self.run_with_options(
                operation,
                open_created_worktree,
                follow_push_tag,
                window,
                cx,
            );
        }
    }

    fn load(&mut self, backend: git::Backend, window: &mut Window, cx: &mut Context<Self>) {
        self.loading = true;
        let status_backend = backend.clone();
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
                        let remotes: Vec<String> =
                            data.remotes.iter().map(|r| r.name.clone()).collect();
                        match &mut this.form {
                            Some(Form::CreateTag(form)) => {
                                form.remotes = remotes;
                                if form
                                    .remote
                                    .as_deref()
                                    .is_none_or(|r| !form.remotes.iter().any(|c| c == r))
                                {
                                    form.remote = tags::default_remote_name(&form.remotes);
                                }
                            }
                            Some(Form::PushTag(form)) => {
                                form.remotes = remotes;
                                if form
                                    .remote
                                    .as_deref()
                                    .is_none_or(|r| !form.remotes.iter().any(|c| c == r))
                                {
                                    form.remote = tags::default_remote_name(&form.remotes);
                                }
                            }
                            Some(Form::DeleteRemoteTag(form)) => {
                                form.remotes = remotes;
                                if form
                                    .remote
                                    .as_deref()
                                    .is_none_or(|r| !form.remotes.iter().any(|c| c == r))
                                {
                                    form.remote = tags::default_remote_name(&form.remotes);
                                }
                            }
                            _ => {}
                        }
                        this.data = Some(data);
                        this.initialize_tree_form(window, cx);
                        this.load_move_branch_statuses(status_backend, window, cx);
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

    fn load_move_branch_statuses(
        &mut self,
        backend: git::Backend,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Form::MoveBranch(move_form)) = &mut self.form else {
            return;
        };
        let Some(data) = &self.data else {
            return;
        };
        let target = move_form.oid.clone();
        let mut targets = Vec::new();
        for item in &data.branches {
            if item.worktree.is_some() {
                continue;
            }
            if item.branch.oid == target {
                move_form
                    .statuses
                    .insert(item.branch.label.clone(), MoveBranchKind::AtTarget);
            } else if !move_form.statuses.contains_key(&item.branch.label) {
                targets.push((item.branch.label.clone(), item.branch.oid.clone()));
            }
        }
        if targets.is_empty() {
            return;
        }
        targets.truncate(30);
        let task = cx.background_spawn(async move {
            targets
                .into_iter()
                .filter_map(|(name, oid)| {
                    backend
                        .compare_upstream(oid, target.clone())
                        .ok()
                        .map(|comparison| {
                            let kind = if comparison.outgoing.is_empty() {
                                MoveBranchKind::FastForward
                            } else {
                                MoveBranchKind::NonFastForward
                            };
                            (name, kind)
                        })
                })
                .collect::<Vec<_>>()
        });
        cx.spawn_in(window, async move |dialog, cx| {
            let results = task.await;
            _ = dialog.update_in(cx, |this, _, cx| {
                if let Some(Form::MoveBranch(move_form)) = &mut this.form {
                    for (name, kind) in results {
                        move_form.statuses.insert(name, kind);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn check_move_branch_status(
        &self,
        name: String,
        oid: String,
        target: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(backend) = self.panel.read_with(cx, |panel, _| panel.backend.clone()) else {
            return;
        };
        let task = cx.background_spawn(async move {
            backend
                .compare_upstream(oid, target)
                .ok()
                .map(|comparison| {
                    if comparison.outgoing.is_empty() {
                        MoveBranchKind::FastForward
                    } else {
                        MoveBranchKind::NonFastForward
                    }
                })
        });
        cx.spawn_in(window, async move |dialog, cx| {
            if let Some(kind) = task.await {
                _ = dialog.update_in(cx, |this, _, cx| {
                    if let Some(Form::MoveBranch(move_form)) = &mut this.form {
                        move_form.statuses.insert(name, kind);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn reload_after_operation(
        &mut self,
        created_branch: Option<String>,
        backend: git::Backend,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.error = None;
        self.path_completion.clear();
        self.branch_completion.close();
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
        &mut self,
        form: Form,
        values: [String; 3],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.path_completion.clear();
        self.branch_completion.close();
        let Some(panel) = self.panel.upgrade() else {
            return;
        };
        let backend = panel.read(cx).backend.clone();
        Self::open_content(
            panel,
            backend,
            self.ssh_session.clone(),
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
            Form::Tree(tree) => tree.operation(
                self.data.as_ref()?,
                &field(1),
                &field(2),
                self.home.as_deref(),
                self.ssh,
            )?,
            Form::Branch {
                start,
                checkout,
                track,
            } => ManageGit::CreateBranch {
                name: field(0),
                reference: start.reference().map(str::to_owned),
                oid: start.oid().to_owned(),
                checkout: *checkout,
                track: *track && start.remote_branch().is_some(),
            },
            Form::DeleteBranch { name, oid, .. } => ManageGit::ForceDeleteBranch {
                name: name.clone(),
                oid: oid.clone(),
            },
            Form::CleanBranches(clean) => {
                let branches: Vec<_> = clean
                    .candidates
                    .iter()
                    .filter(|item| item.selected)
                    .map(|item| (item.name.clone(), item.oid.clone(), !item.merged))
                    .collect();
                (!branches.is_empty()).then_some(ManageGit::DeleteBranches { branches })?
            }
            Form::MoveBranch(move_form) => {
                let selected = move_form.selected.as_deref()?;
                let item = self.data.as_ref()?.branches.iter().find(|item| {
                    item.worktree.is_none()
                        && item.branch.label == selected
                        && item.branch.oid != move_form.oid
                })?;
                ManageGit::MoveBranch {
                    name: item.branch.label.clone(),
                    from_oid: item.branch.oid.clone(),
                    to_oid: move_form.oid.clone(),
                }
            }
            Form::Rename(branch) => ManageGit::RenameBranch {
                name: branch.label.clone(),
                new_name: field(0),
                oid: branch.oid.clone(),
            },
            Form::Remote { editing: None, .. } => ManageGit::AddRemote {
                name: field(0),
                url: field(1),
            },
            Form::Remote {
                editing: Some((name, _)),
                ..
            } => ManageGit::SetRemoteUrl {
                name: name.clone(),
                url: field(0),
            },
            Form::Upstream(upstream) => {
                let target = field(0);
                let target = if target.starts_with("refs/remotes/") {
                    target
                } else {
                    format!("refs/remotes/{target}")
                };
                ManageGit::SetUpstream {
                    source: upstream.source.clone(),
                    upstream: target,
                }
            }
            Form::CreateTag(tag) => {
                let message = tag.message.read(cx).value().trim().to_owned();
                ManageGit::CreateTag {
                    name: field(0),
                    oid: tag.oid.clone(),
                    message: (!message.is_empty()).then_some(message),
                }
            }
            Form::PushTag(form) => ManageGit::PushTag {
                name: form.name.clone(),
                oid: form.oid.clone(),
                remote: form.remote.clone()?,
            },
            Form::DeleteRemoteTag(form) => ManageGit::DeleteRemoteTag {
                name: form.name.clone(),
                remote: form.remote.clone()?,
            },
        })
    }

    fn run(&mut self, operation: ManageGit, window: &mut Window, cx: &mut Context<Self>) {
        self.run_with_options(operation, false, None, window, cx);
    }

    fn run_with_options(
        &mut self,
        operation: ManageGit,
        open_created_worktree: bool,
        follow_push_tag: Option<(String, String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.cancelled {
            return;
        }
        let dialog = cx.weak_entity();
        let result = self.panel.update(cx, |panel, cx| {
            if operation.switches_branch() && panel.has_unsaved_worktree_changes(cx) {
                panel.save_worktree_drafts(window, cx, move |_, window, cx| {
                    window.defer(cx, move |window, cx| {
                        _ = dialog.update(cx, |dialog, cx| {
                            dialog.run_with_options(
                                operation,
                                open_created_worktree,
                                follow_push_tag,
                                window,
                                cx,
                            )
                        });
                    });
                });
                None
            } else {
                Some(panel.run_management_with_options(
                    operation,
                    Some(OperationDialog::Management(dialog)),
                    open_created_worktree,
                    follow_push_tag,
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
        let copy_path = path.clone();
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
        let open_path = target.clone();
        let open_panel = self.panel.clone();
        let menu_lock = lock.clone();
        let menu_target = target.clone();
        let menu_reference = reference.clone();
        let menu_blocked = blocked.clone();
        let menu_dialog = cx.weak_entity();
        let ssh = self.ssh;
        let can_open = !item.current && tree.available;
        let can_lock = !tree.main && !item.current && tree.available;
        let can_remove = !item.current && !tree.main;
        let pending = self.pending;
        let loading = self.loading;
        let locked = tree.locked;
        let reveal_path = (!ssh && tree.available).then(|| tree.root.clone());
        row(index, &tree.reference, path, Some(status.into()), colors)
            .debug_selector(move || format!("git-management-tree:{index}"))
            .when(created, |row| {
                row.bg(colors.accent.alpha(0.10))
                    .debug_selector(|| "git-worktree-created-row".into())
                    .child(message(t!("git.worktree_new"), colors.accent))
            })
            .when(can_open, |row| {
                let path = target.clone();
                row.child(
                    icon_button(
                        ("git-worktree-open", index),
                        action_icon(IconName::LogIn, colors.accent, !self.pending),
                        t!("git.open_worktree"),
                    )
                    .debug_selector(move || format!("git-worktree-open:{index}"))
                    .disabled(self.pending)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        _ = this.panel.update(cx, |panel, cx| {
                            let root = panel.worktree_location(&path);
                            window.close_all_dialogs(cx);
                            panel.open_managed_worktree(root, window, cx);
                        });
                    })),
                )
            })
            .when(can_lock, |row| {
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
            .context_menu(move |mut menu, _, cx| {
                if can_open {
                    let open_panel = open_panel.clone();
                    let open_path = open_path.clone();
                    menu = menu.item(
                        PopupMenuItem::new(t!("git.open_worktree"))
                            .icon(menu_icon(IconName::LogIn, Some(colors.accent), !pending))
                            .disabled(pending)
                            .on_click(move |_, window, cx| {
                                _ = open_panel.update(cx, |panel, cx| {
                                    let root = panel.worktree_location(&open_path);
                                    window.close_all_dialogs(cx);
                                    panel.open_managed_worktree(root, window, cx);
                                });
                            }),
                    );
                }
                let copy_path = copy_path.clone();
                menu = menu.item(
                    PopupMenuItem::new(t!("git.copy_path"))
                        .icon(IconName::Copy)
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_path.clone()));
                        }),
                );
                if let Some(path) = &reveal_path
                    && let Ok(Ok(reveal)) = open_panel.read_with(cx, |panel, cx| {
                        panel.workspace.read_with(cx, |workspace, _| {
                            workspace
                                .system_files
                                .reveal_menu_item(Some(path.clone()), false)
                        })
                    })
                {
                    menu = menu.item(reveal);
                }
                if can_lock || can_remove {
                    menu = menu.separator();
                }
                if can_lock {
                    let dialog = menu_dialog.clone();
                    let lock = menu_lock.clone();
                    menu = menu.item(
                        PopupMenuItem::new(if locked {
                            t!("git.unlock_worktree")
                        } else {
                            t!("git.lock_worktree")
                        })
                        .icon(if locked {
                            IconName::LockOpen
                        } else {
                            IconName::Lock
                        })
                        .disabled(pending)
                        .on_click(move |_, window, cx| {
                            _ = dialog.update(cx, |dialog, cx| {
                                dialog.run(lock.clone(), window, cx);
                            });
                        }),
                    );
                }
                if can_remove {
                    let dialog = menu_dialog.clone();
                    let path = menu_target.clone();
                    let reference = menu_reference.clone();
                    menu = menu.item(
                        PopupMenuItem::new(t!("git.remove_worktree"))
                            .icon(menu_icon(
                                IconName::Trash,
                                Some(colors.danger),
                                !(loading || pending || menu_blocked.is_some()),
                            ))
                            .disabled(loading || pending || menu_blocked.is_some())
                            .on_click(move |_, window, cx| {
                                _ = dialog.update(cx, |dialog, cx| {
                                    dialog.open_form(
                                        Form::RemoveTree {
                                            path: path.clone(),
                                            reference: reference.clone(),
                                            preview: None,
                                        },
                                        Default::default(),
                                        window,
                                        cx,
                                    );
                                });
                            }),
                    );
                }
                menu
            })
            .shared_layer()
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
                        Form::Remote {
                            editing: Some((name.clone(), url.clone())),
                            existing: Vec::new(),
                        },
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

    fn choose_upstream(&mut self, choice: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Form::Upstream(upstream)) = &mut self.form {
            upstream.show_suggestions = false;
            upstream.cursor = None;
        }
        self.error = None;
        self.fields[0].update(cx, |input, cx| {
            input.set_value(choice, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn upstream_fields(
        &self,
        upstream: &UpstreamForm,
        colors: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        use gpui_component::ThemeStyled as _;

        let disabled = self.loading || self.pending;
        let query = self.fields[0].read(cx).value();
        let suggestions = if !disabled && upstream.show_suggestions {
            upstream.suggestions(&query)
        } else {
            Vec::new()
        };
        let show_suggestions = !disabled && upstream.show_suggestions;
        let input = self.fields[0].clone();
        let input_bounds = upstream.input_bounds.clone();
        let priority = window.anchored_popup_priority(&input.read(cx).focus_handle(cx), cx);
        v_flex()
            .id("git-upstream-field")
            .gap_1()
            .capture_key_down(cx.listener(Self::upstream_ref_key))
            .child(t!("git.upstream_branch"))
            .child(
                div()
                    .relative()
                    .when(show_suggestions, |el| el.key_context("SuggestionPopup"))
                    .on_action(cx.listener(|this, _: &CompleteSuggestion, window, cx| {
                        let Some(Form::Upstream(upstream)) = &this.form else {
                            cx.propagate();
                            return;
                        };
                        if this.loading || this.pending || !upstream.show_suggestions {
                            cx.propagate();
                            return;
                        }
                        let query = this.fields[0].read(cx).value();
                        let suggestions = upstream.suggestions(&query);
                        let index = upstream.cursor.unwrap_or(0);
                        if let Some(choice) = suggestions.get(index).copied().map(str::to_owned) {
                            this.choose_upstream(choice, window, cx);
                        } else {
                            cx.propagate();
                        }
                    }))
                    .child(
                        div()
                            .debug_selector(|| "git-upstream-input".into())
                            .on_children_prepainted({
                                let input_bounds = input_bounds.clone();
                                move |bounds, _, _| {
                                    if let Some(bounds) = bounds.first() {
                                        input_bounds.set(*bounds);
                                    }
                                }
                            })
                            .child(
                                Input::new(&self.fields[0])
                                    .aria_label(t!("git.upstream_branch"))
                                    .disabled(disabled)
                                    .pr(input_icon_inset(window, px(20.)))
                                    .suffix(
                                        compact_icon_button(
                                            "git-upstream-suggestions-toggle",
                                            IconName::ChevronDown,
                                            t!("git.upstream_search"),
                                        )
                                        .debug_selector(|| "git-upstream-suggestions-toggle".into())
                                        .size(px(20.))
                                        .icon_size(px(14.))
                                        .rounded(px(6.))
                                        .disabled(disabled || upstream.remotes.is_empty())
                                        .tab_stop(false)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, window, cx| {
                                                if let Some(Form::Upstream(upstream)) =
                                                    &mut this.form
                                                {
                                                    upstream.show_suggestions =
                                                        !upstream.show_suggestions;
                                                    upstream.cursor = None;
                                                    if upstream.show_suggestions {
                                                        this.fields[0]
                                                            .read(cx)
                                                            .focus_handle(cx)
                                                            .focus(window, cx);
                                                    }
                                                    cx.stop_propagation();
                                                    cx.notify();
                                                }
                                            }),
                                        ),
                                    ),
                            ),
                    )
                    .when(show_suggestions, |field| {
                        let input_bounds = input_bounds.clone();
                        field.child(
                            deferred(
                                v_flex()
                                    .id("git-upstream-suggestions")
                                    .debug_selector(|| "git-upstream-suggestions".into())
                                    .absolute()
                                    .top_full()
                                    .left_0()
                                    .w_full()
                                    .mt_1()
                                    .role(Role::ListBox)
                                    .aria_label(t!("git.upstream_search"))
                                    .occlude()
                                    .popover_style(cx)
                                    .p_1()
                                    .on_mouse_down_out(cx.listener(
                                        move |this, event: &MouseDownEvent, _, cx| {
                                            if !input_bounds.get().contains(&event.position)
                                                && !input
                                                    .read(cx)
                                                    .input_bounds()
                                                    .contains(&event.position)
                                                && let Some(Form::Upstream(upstream)) =
                                                    &mut this.form
                                            {
                                                upstream.show_suggestions = false;
                                                upstream.cursor = None;
                                                cx.notify();
                                            }
                                        },
                                    ))
                                    .child(
                                        v_flex()
                                            .id("git-upstream-suggestions-list")
                                            .max_h(px(152.))
                                            .overflow_y_scroll()
                                            .track_scroll(&upstream.scroll)
                                            .when(suggestions.is_empty(), |list| {
                                                list.child(message(
                                                    t!("git.no_matching_remote_branches"),
                                                    colors.muted,
                                                ))
                                            })
                                            .children(suggestions.into_iter().enumerate().map(
                                                |(index, label)| {
                                                    let choice = label.to_owned();
                                                    let selector =
                                                        format!("git-upstream-option:{label}");
                                                    quiet_button(("git-upstream-option", index))
                                                        .debug_selector(move || selector.clone())
                                                        .h(px(27.))
                                                        .w_full()
                                                        .px_2()
                                                        .selected(upstream.cursor == Some(index))
                                                        .tab_stop(false)
                                                        .role(Role::ListBoxOption)
                                                        .accessibility_label(choice.clone())
                                                        .child(
                                                            h_flex()
                                                                .w_full()
                                                                .gap_2()
                                                                .child(icon(
                                                                    IconName::Cloud,
                                                                    colors.muted,
                                                                    13.,
                                                                ))
                                                                .child(
                                                                    div()
                                                                        .flex_1()
                                                                        .min_w_0()
                                                                        .text_left()
                                                                        .truncate()
                                                                        .child(choice.clone()),
                                                                ),
                                                        )
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            cx.listener(
                                                                move |this, _, window, cx| {
                                                                    this.choose_upstream(
                                                                        choice.clone(),
                                                                        window,
                                                                        cx,
                                                                    );
                                                                    cx.stop_propagation();
                                                                },
                                                            ),
                                                        )
                                                },
                                            )),
                                    ),
                            )
                            .with_priority(priority),
                        )
                    }),
            )
            .child(message(t!("git.upstream_help"), colors.muted))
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
            Form::Branch {
                start,
                checkout,
                track,
            } => {
                let name = self.fields[0].read(cx).value();
                let name = name.trim();
                let conflict = self.branch_conflict(name, None, cx);
                let invalid = !name.is_empty() && !is_valid_branch_name(name);
                body.child(self.branch_name_field(
                    "git-branch-name",
                    "git-branch-suggestions-toggle",
                    "git-branch-name-completions",
                    "git-branch-name-option",
                    0,
                    self.pending || self.loading,
                    conflict,
                    "git-branch-duplicate-name",
                    invalid,
                    "git-branch-invalid-name",
                    colors,
                    window,
                    cx,
                ))
                .child(message(
                    t!("git.branch_starting_from", branch = start.display_label()),
                    colors.muted,
                ))
                .child(
                    div().debug_selector(|| "git-branch-checkout".into()).child(
                        Checkbox::new("git-branch-checkout")
                            .small()
                            .label(t!("git.branch_switch_after_create").into_owned())
                            .checked(*checkout)
                            .disabled(self.pending || self.loading)
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                if let Some(Form::Branch { checkout, .. }) = &mut this.form {
                                    *checkout = *checked;
                                    this.error = None;
                                    cx.notify();
                                }
                            })),
                    ),
                )
                .when_some(start.remote_branch(), |body, remote| {
                    body.child(
                        div().debug_selector(|| "git-branch-track".into()).child(
                            Checkbox::new("git-branch-track")
                                .small()
                                .label(
                                    t!("git.worktree_tracks", branch = &remote.label).into_owned(),
                                )
                                .checked(*track)
                                .disabled(self.pending || self.loading)
                                .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                    if let Some(Form::Branch { track, .. }) = &mut this.form {
                                        *track = *checked;
                                        this.error = None;
                                        cx.notify();
                                    }
                                })),
                        ),
                    )
                })
            }
            Form::Rename(branch) => {
                let name = self.fields[0].read(cx).value();
                let name = name.trim();
                let conflict =
                    name != branch.label && self.branch_conflict(name, Some(&branch.label), cx);
                let invalid = !name.is_empty() && !is_valid_branch_name(name);
                body.child(self.branch_name_field(
                    "git-branch-name",
                    "git-branch-suggestions-toggle",
                    "git-branch-name-completions",
                    "git-branch-name-option",
                    0,
                    self.pending || self.loading,
                    conflict,
                    "git-branch-duplicate-name",
                    invalid,
                    "git-branch-invalid-name",
                    colors,
                    window,
                    cx,
                ))
            }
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
            Form::CleanBranches(clean) => {
                let selected_count = clean.selected_count();
                let total_count = clean.candidates.len();
                let badge = |label: Cow<'static, str>, color: Hsla| {
                    div()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(color.alpha(0.12))
                        .text_size(GIT_BADGE_SIZE)
                        .text_color(color)
                        .child(label)
                };
                body.child(
                    h_flex().justify_between().gap_2().child(
                        h_flex()
                            .gap_2()
                            .child(
                                action_button("git-clean-select-all")
                                    .debug_selector(|| "git-clean-select-all".into())
                                    .small()
                                    .secondary()
                                    .label(t!("git.clean_branches_select_all"))
                                    .disabled(self.pending || selected_count == total_count)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(Form::CleanBranches(clean)) = &mut this.form {
                                            for item in &mut clean.candidates {
                                                item.selected = true;
                                            }
                                            this.error = None;
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                action_button("git-clean-deselect-all")
                                    .debug_selector(|| "git-clean-deselect-all".into())
                                    .small()
                                    .secondary()
                                    .label(t!("git.clean_branches_deselect_all"))
                                    .disabled(self.pending || selected_count == 0)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(Form::CleanBranches(clean)) = &mut this.form {
                                            for item in &mut clean.candidates {
                                                item.selected = false;
                                            }
                                            this.error = None;
                                            cx.notify();
                                        }
                                    })),
                            ),
                    ),
                )
                .child(
                    v_flex()
                        .id("git-clean-branches-list")
                        .debug_selector(|| "git-clean-branches-list".into())
                        .max_h((viewport_height * 0.45).min(px(320.)))
                        .overflow_y_scroll()
                        .track_scroll(&clean.scroll)
                        .when(clean.candidates.is_empty(), |list| {
                            list.child(message(t!("git.clean_branches_empty"), colors.muted))
                        })
                        .children(clean.candidates.iter().enumerate().map(|(ix, item)| {
                            h_flex()
                                .id(("git-clean-branch", ix))
                                .debug_selector(move || format!("git-clean-branch:{ix}"))
                                .gap_2()
                                .py_1()
                                .border_t_1()
                                .border_color(colors.border)
                                .child(
                                    Checkbox::new(("git-clean-branch-check", ix))
                                        .small()
                                        .checked(item.selected)
                                        .disabled(self.pending)
                                        .on_change(cx.listener(
                                            move |this, checked: &bool, _, cx| {
                                                if let Some(Form::CleanBranches(clean)) =
                                                    &mut this.form
                                                    && let Some(candidate) =
                                                        clean.candidates.get_mut(ix)
                                                {
                                                    candidate.selected = *checked;
                                                    this.error = None;
                                                    cx.notify();
                                                }
                                            },
                                        )),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_semibold()
                                        .child(item.name.clone()),
                                )
                                .when(item.merged, |row| {
                                    row.child(badge(t!("git.branch_merged"), colors.accent))
                                })
                                .when(item.gone, |row| {
                                    row.child(badge(t!("git.upstream_gone"), colors.warning))
                                })
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(GIT_BADGE_SIZE)
                                        .text_color(colors.muted)
                                        .child(git::short(&item.oid).to_owned()),
                                )
                        })),
                )
            }
            Form::MoveBranch(move_form) => {
                let target_label = if move_form.subject.is_empty() {
                    move_form.short.clone()
                } else {
                    format!("{} · {}", move_form.short, move_form.subject)
                };
                let query = self.fields[0].read(cx).value().trim().to_lowercase();
                let unoccupied: Vec<_> = self
                    .data
                    .as_ref()
                    .map(|data| {
                        data.branches
                            .iter()
                            .filter(|item| item.worktree.is_none())
                            .collect()
                    })
                    .unwrap_or_default();
                let filtered: Vec<_> = unoccupied
                    .iter()
                    .copied()
                    .filter(|item| item.branch.label.to_lowercase().contains(&query))
                    .collect();
                let selected_kind = move_form
                    .selected
                    .as_deref()
                    .and_then(|name| move_form.statuses.get(name).copied());
                let badge = |label: Cow<'static, str>, color: Hsla| {
                    div()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(color.alpha(0.12))
                        .text_size(GIT_BADGE_SIZE)
                        .text_color(color)
                        .child(label)
                };
                body.child(
                    div()
                        .text_size(GIT_TEXT_SIZE)
                        .text_color(colors.muted)
                        .truncate()
                        .child(t!("git.move_branch_target", commit = target_label)),
                )
                .child(
                    div()
                        .debug_selector(|| "git-move-branch-filter".into())
                        .child(
                            search_input(&self.fields[0], "git-move-branch-filter", window, cx)
                                .aria_label(t!("git.search_local_branches")),
                        ),
                )
                .when_some(self.data.as_ref(), |body, _| {
                    body.child(
                        v_flex()
                            .id("git-move-branch-list")
                            .debug_selector(|| "git-move-branch-list".into())
                            .max_h((viewport_height * 0.42).min(px(300.)))
                            .overflow_y_scroll()
                            .track_scroll(&move_form.scroll)
                            .when(unoccupied.is_empty(), |list| {
                                list.child(message(
                                    t!("git.move_branch_none_available"),
                                    colors.muted,
                                ))
                            })
                            .when(!unoccupied.is_empty() && filtered.is_empty(), |list| {
                                list.child(message(
                                    t!("git.no_matching_local_branches"),
                                    colors.muted,
                                ))
                            })
                            .children(filtered.into_iter().enumerate().map(|(ix, item)| {
                                let label = item.branch.label.clone();
                                let oid = item.branch.oid.clone();
                                let target = move_form.oid.clone();
                                let selected =
                                    move_form.selected.as_deref() == Some(label.as_str());
                                let kind = if oid == target {
                                    Some(MoveBranchKind::AtTarget)
                                } else {
                                    move_form.statuses.get(&label).copied()
                                };
                                let selector = format!("git-move-branch-option:{label}");
                                quiet_button(("git-move-branch-row", ix))
                                    .debug_selector(move || selector.clone())
                                    .w_full()
                                    .px_2()
                                    .py_1()
                                    .selected(selected)
                                    .disabled(self.pending)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let needs_check = if let Some(Form::MoveBranch(move_form)) =
                                            &mut this.form
                                        {
                                            move_form.selected = Some(label.clone());
                                            this.error = None;
                                            oid != target
                                                && !move_form.statuses.contains_key(&label)
                                        } else {
                                            false
                                        };
                                        if needs_check {
                                            this.check_move_branch_status(
                                                label.clone(),
                                                oid.clone(),
                                                target.clone(),
                                                window,
                                                cx,
                                            );
                                        }
                                        cx.notify();
                                    }))
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_left()
                                                    .truncate()
                                                    .font_semibold()
                                                    .child(item.branch.label.clone()),
                                            )
                                            .when_some(kind, |row, kind| match kind {
                                                MoveBranchKind::AtTarget => row.child(badge(
                                                    t!("git.move_branch_at_target"),
                                                    colors.muted,
                                                )),
                                                MoveBranchKind::FastForward => row.child(badge(
                                                    t!("git.move_branch_fast_forward"),
                                                    colors.accent,
                                                )),
                                                MoveBranchKind::NonFastForward => row.child(badge(
                                                    t!("git.move_branch_non_fast_forward"),
                                                    colors.warning,
                                                )),
                                            })
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_size(GIT_BADGE_SIZE)
                                                    .text_color(colors.muted)
                                                    .child(git::short(&item.branch.oid).to_owned()),
                                            ),
                                    )
                            })),
                    )
                })
                .when(
                    selected_kind == Some(MoveBranchKind::NonFastForward),
                    |body| {
                        body.child(message(
                            t!("git.move_branch_non_ff_warning"),
                            colors.warning,
                        ))
                    },
                )
            }
            Form::Remote { editing, existing } => {
                if editing.is_some() {
                    body.child(field(0, t!("git.remote_url")))
                } else {
                    let name = self.fields[0].read(cx).value();
                    let name = name.trim();
                    let duplicate = !name.is_empty() && existing.iter().any(|item| item == name);
                    let invalid = !name.is_empty() && name.starts_with('-');
                    body.child(
                        field(0, t!("git.remote_name"))
                            .when(duplicate, |field| {
                                field.child(message(t!("git.remote_exists"), colors.danger))
                            })
                            .when(invalid, |field| {
                                field.child(message(t!("git.remote_required"), colors.danger))
                            }),
                    )
                    .child(field(1, t!("git.remote_url")))
                }
            }
            Form::Upstream(upstream) => {
                body.child(self.upstream_fields(upstream, colors, window, cx))
            }
            Form::Confirm(_, detail, _) => body.child(message(detail.clone(), colors.ink)),
            Form::RemoveTree { preview, .. } => {
                body.when_some(preview.as_deref(), |body, preview| {
                    body.child(worktree_removal_details(preview, colors, viewport_height))
                })
            }
            Form::CreateTag(tag) => body.child(self.create_tag_fields(tag, colors, cx)),
            Form::PushTag(tag) => body.child(self.push_tag_fields(tag, colors, cx)),
            Form::DeleteRemoteTag(tag) => {
                body.child(self.delete_remote_tag_fields(tag, colors, cx))
            }
        };
        let destructive = matches!(
            form,
            Form::DeleteBranch { .. }
                | Form::CleanBranches(_)
                | Form::RemoveTree { .. }
                | Form::DeleteRemoteTag(_)
                | Form::Confirm(
                    _,
                    _,
                    ManageGit::RemoveRemote { .. }
                        | ManageGit::DeleteRemoteBranch { .. }
                        | ManageGit::DeleteTag { .. }
                        | ManageGit::DeleteRemoteTag { .. }
                )
        );
        let unset_source = match form {
            Form::Upstream(upstream) if upstream.current_upstream.is_some() => {
                Some(upstream.source.clone())
            }
            _ => None,
        };
        let label = if self.pending {
            t!("git.management_running")
        } else if matches!(form, Form::Tree(_)) {
            t!("git.worktree_create")
        } else if let Form::CleanBranches(clean) = form {
            let count = clean.selected_count();
            if count == 1 {
                t!("git.clean_branches_apply_one")
            } else {
                t!("git.clean_branches_apply_other", count = count)
            }
        } else if matches!(form, Form::MoveBranch(_)) {
            t!("git.move_branch_apply")
        } else {
            form.title()
        };
        let actions = h_flex()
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
                self.pending || self.loading || !self.form_ready(cx),
                {
                    let dialog = cx.entity();
                    move |window, cx| {
                        dialog.update(cx, |this, cx| {
                            this.confirm_active_form(window, cx);
                        });
                    }
                },
            ));
        body.child(
            h_flex()
                .flex_shrink_0()
                .when(unset_source.is_some(), |row| row.justify_between())
                .when(unset_source.is_none(), |row| row.justify_end())
                .gap_2()
                .when_some(unset_source, |row, source| {
                    row.child(
                        action_button("git-upstream-unset")
                            .debug_selector(|| "git-upstream-unset".into())
                            .secondary()
                            .label(t!("git.unset_upstream"))
                            .disabled(self.pending || self.loading)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.run(
                                    ManageGit::UnsetUpstream {
                                        source: source.clone(),
                                    },
                                    window,
                                    cx,
                                );
                            })),
                    )
                })
                .child(actions),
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
                Page::Tags => Some(&self.tag_filter),
                Page::Remotes | Page::Standalone => None,
            }
        } else {
            None
        };
        let label = match self.page {
            Page::Trees => t!("git.new_worktree"),
            Page::Branches => t!("git.local_branches"),
            Page::RemoteBranches => t!("git.remote_branches"),
            Page::Tags => t!("git.tags"),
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
            Page::Trees | Page::Branches | Page::RemoteBranches | Page::Tags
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
                        (
                            Page::Tags,
                            "git-management-tags",
                            t!("git.tags"),
                            IconName::Tag,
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
                    .when(form.is_none() && self.page == Page::Remotes, |header| {
                        header.child(
                            action_button("git-management-new")
                                .small()
                                .secondary()
                                .debug_selector(|| "git-management-new".into())
                                .icon(action_icon(IconName::Plus, colors.accent, can_create))
                                .label(label.clone())
                                .disabled(!can_create)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let form = Form::Remote {
                                        editing: None,
                                        existing: this
                                            .data
                                            .as_ref()
                                            .map(|data| {
                                                data.remotes
                                                    .iter()
                                                    .map(|remote| remote.name.clone())
                                                    .collect()
                                            })
                                            .unwrap_or_default(),
                                    };
                                    this.open_form(form, Default::default(), window, cx);
                                })),
                        )
                    })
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
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .debug_selector(move || filter.selector.into())
                                .child(
                                    search_input(&filter.input, filter.selector, window, cx)
                                        .aria_label(t!(filter.label)),
                                ),
                        )
                        .when(self.page == Page::Trees, |row| {
                            row.child(
                                action_button("git-management-new")
                                    .small()
                                    .secondary()
                                    .debug_selector(|| "git-management-new".into())
                                    .icon(action_icon(IconName::Plus, colors.accent, can_create))
                                    .label(label.clone())
                                    .disabled(!can_create)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_form(
                                            Form::Tree(TreeForm::new(None)),
                                            Default::default(),
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                        })
                        .when(self.page == Page::Branches, |row| {
                            let can_clean = can_create
                                && self.data.as_ref().is_some_and(|data| {
                                    data.branches.iter().any(|item| {
                                        item.worktree.is_none()
                                            && (item.merged
                                                || item
                                                    .branch
                                                    .tracking
                                                    .as_ref()
                                                    .is_some_and(|t| t.gone))
                                    })
                                });
                            row.child(
                                action_button("git-management-cleanup")
                                    .small()
                                    .secondary()
                                    .icon(action_icon(IconName::Trash, colors.danger, can_clean))
                                    .label(t!("git.clean_branches"))
                                    .debug_selector(|| "git-management-cleanup".into())
                                    .disabled(!can_clean)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if let Some(data) = &this.data {
                                            this.open_form(
                                                Form::CleanBranches(
                                                    CleanBranchesForm::from_management(data),
                                                ),
                                                Default::default(),
                                                window,
                                                cx,
                                            );
                                        }
                                    })),
                            )
                        })
                        .when(self.page == Page::RemoteBranches, |row| {
                            let can_fetch = can_create
                                && self
                                    .data
                                    .as_ref()
                                    .is_some_and(|data| !data.remotes.is_empty());
                            row.child(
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
                                        this.run(
                                            ManageGit::Fetch {
                                                remote: None,
                                                prune: false,
                                            },
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                action_button("git-management-fetch-prune")
                                    .small()
                                    .secondary()
                                    .icon(action_icon(
                                        IconName::CloudDownload,
                                        colors.accent,
                                        can_fetch,
                                    ))
                                    .label(t!("git.fetch_prune"))
                                    .debug_selector(|| "git-management-fetch-prune".into())
                                    .disabled(!can_fetch)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.run(
                                            ManageGit::Fetch {
                                                remote: None,
                                                prune: true,
                                            },
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                        }),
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
                        Page::Tags => self.tag_rows(list, data, colors, cx),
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
                    let fetch = |label: Cow<'static, str>, prune: bool| {
                        PopupMenuItem::new(label)
                            .icon(action_icon(IconName::CloudDownload, actions.fetch, !busy))
                            .disabled(busy)
                            .on_click({
                                let owner = owner.clone();
                                let remote =
                                    tracking.as_ref().map(|tracking| tracking.remote.clone());
                                move |_, window, cx| {
                                    _ = owner.update(cx, |panel, cx| {
                                        if let Err(error) = panel.run_management(
                                            ManageGit::Fetch {
                                                remote: remote.clone(),
                                                prune,
                                            },
                                            None,
                                            window,
                                            cx,
                                        ) {
                                            panel.report_operation_error(error, window, cx);
                                        }
                                    });
                                }
                            })
                    };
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
                                        let remotes = panel.remote_branch_labels();
                                        ManagementDialog::open(
                                            panel,
                                            ManagementContent::Form(
                                                Form::Upstream(UpstreamForm::new(
                                                    source,
                                                    tracking.as_ref().map(|item| {
                                                        branch_name(&item.reference).to_owned()
                                                    }),
                                                    remotes,
                                                )),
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
                    menu.item(fetch(t!("git.fetch"), false))
                        .item(fetch(t!("git.fetch_prune"), true))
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

    pub(super) fn open_branch_form(
        &self,
        start: StartPoint,
        track: bool,
        default_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        ManagementDialog::open(
            self,
            ManagementContent::Form(
                Form::Branch {
                    start,
                    checkout: true,
                    track,
                },
                [default_name, String::new(), String::new()],
                None,
            ),
            window,
            cx,
        );
    }

    pub(super) fn open_worktree_form(
        &self,
        start: StartPoint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        ManagementDialog::open(
            self,
            ManagementContent::Form(
                Form::Tree(TreeForm::new(Some(start))),
                Default::default(),
                None,
            ),
            window,
            cx,
        );
    }

    fn remote_branch_labels(&self) -> Vec<String> {
        let mut labels = self
            .history
            .as_ref()
            .map(|history| {
                history
                    .branches
                    .iter()
                    .filter(|branch| branch.remote)
                    .map(|branch| branch.label.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        labels.sort_unstable();
        labels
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

    pub(super) fn open_commit_push(
        &self,
        oid: String,
        subject: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        PushDialog::open_commit(self, oid, subject, window, cx);
    }

    pub(super) fn open_move_branch_form(
        &self,
        oid: String,
        short: String,
        subject: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        ManagementDialog::open(
            self,
            ManagementContent::Form(
                Form::MoveBranch(MoveBranchForm::new(oid, short, subject)),
                Default::default(),
                None,
            ),
            window,
            cx,
        );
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
        self.run_management_with_options(operation, dialog, false, None, window, cx)
    }

    fn run_management_with_options(
        &mut self,
        operation: ManageGit,
        dialog: Option<OperationDialog>,
        open_created_worktree: bool,
        follow_push_tag: Option<(String, String, String)>,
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
        let (success, failure) = match &operation {
            ManageGit::Fetch { remote, .. } => {
                let label = remote.as_deref().unwrap_or_default();
                let msg = if label.is_empty() {
                    t!("git.fetch_finished").into_owned()
                } else {
                    format!("{} · {label}", t!("git.fetch_finished"))
                };
                (msg, "git.fetch_failed")
            }
            ManageGit::Pull {
                source,
                remote,
                upstream,
                ..
            } => {
                let target = if !upstream.is_empty() {
                    format!("{upstream} → {source}")
                } else if !remote.is_empty() {
                    format!("{remote} → {source}")
                } else {
                    source.clone()
                };
                let msg = if target.is_empty() {
                    t!("git.pull_finished").into_owned()
                } else {
                    format!("{} · {target}", t!("git.pull_finished"))
                };
                (msg, "git.pull_failed")
            }
            ManageGit::Push {
                source,
                remote,
                branch,
                ..
            } => (
                format!("{} · {source} → {remote}/{branch}", t!("git.push_finished")),
                "git.push_failed",
            ),
            ManageGit::PushReviewed { target, .. } => (
                format!(
                    "{} · {} → {}/{}",
                    t!("git.push_finished"),
                    target.source,
                    target.remote,
                    target.branch
                ),
                "git.push_failed",
            ),
            ManageGit::RemoveTree { reference, .. } => (
                format!(
                    "{} · {}",
                    t!("git.worktree_removed"),
                    branch_name(reference)
                ),
                "git.management_failed",
            ),
            ManageGit::RemoveReviewedTree(preview) => (
                format!(
                    "{} · {}",
                    t!("git.worktree_removed"),
                    branch_name(&preview.reference)
                ),
                "git.management_failed",
            ),
            ManageGit::AddTree { branch, .. } | ManageGit::AddTrackedTree { branch, .. } => (
                format!("{} · {branch}", t!("git.worktree_created")),
                "git.management_failed",
            ),
            ManageGit::UnsetUpstream { source } => (
                format!("{} · {}", t!("git.upstream_unset"), branch_name(source)),
                "git.management_failed",
            ),
            ManageGit::FastForwardBranch { name, upstream, .. } => (
                format!(
                    "{} · {name} ← {}",
                    t!("git.branch_fast_forwarded"),
                    branch_name(upstream)
                ),
                "git.management_failed",
            ),
            ManageGit::DeleteRemoteBranch { remote, branch, .. } => (
                format!("{} · {remote}/{branch}", t!("git.remote_branch_deleted")),
                "git.management_failed",
            ),
            ManageGit::DeleteBranches { branches } => (
                format!("{} · {}", t!("git.branches_cleaned"), branches.len()),
                "git.management_failed",
            ),
            ManageGit::MoveBranch { name, to_oid, .. } => (
                format!(
                    "{} · {name} → {}",
                    t!("git.branch_moved"),
                    git::short(to_oid)
                ),
                "git.management_failed",
            ),
            ManageGit::CreateTag { name, .. } => (
                format!("{} · {name}", t!("git.tag_created")),
                "git.management_failed",
            ),
            ManageGit::DeleteTag { name, .. } => (
                format!("{} · {name}", t!("git.tag_deleted")),
                "git.management_failed",
            ),
            ManageGit::PushTag { name, remote, .. } => (
                format!("{} · {name} → {remote}", t!("git.tag_pushed")),
                "git.management_failed",
            ),
            ManageGit::DeleteRemoteTag { name, remote } => (
                format!("{} · {remote}/{name}", t!("git.remote_tag_deleted")),
                "git.management_failed",
            ),
            _ => (
                t!("git.management_finished").into_owned(),
                "git.management_failed",
            ),
        };
        let lookup_backend = open_created_worktree
            .then(|| created_branch.as_ref().map(|_| self.backend.clone()))
            .flatten();
        let created_ref = created_branch.clone();
        let task = cx.background_spawn(async move {
            let result = backend.manage(operation);
            let created_root = if result.is_ok()
                && let (Some(lookup_backend), Some(branch)) =
                    (lookup_backend, created_ref.as_deref())
            {
                lookup_backend.worktrees().ok().and_then(|trees| {
                    trees
                        .into_iter()
                        .find(|tree| tree.available && tree.branch.as_deref() == Some(branch))
                        .map(|tree| tree.root)
                })
            } else {
                None
            };
            (result, created_root)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (result, created_root) = task.await;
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
                let opened_worktree = created_root.is_some();
                let handled = match dialog {
                    Some(OperationDialog::Management(dialog)) => {
                        dialog.upgrade().is_some_and(|dialog| {
                            dialog.update(cx, |dialog, cx| {
                                dialog.pending = false;
                                match &result {
                                    Ok(()) if opened_worktree => {
                                        if created_branch.is_some() {
                                            this.management_filters[0] = SharedString::default();
                                        }
                                        dialog.cancelled = true;
                                    }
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
                                                this.repository.ssh.clone(),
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
                                            this.repository.ssh.clone(),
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
                    if let Some((name, oid, remote)) = follow_push_tag {
                        if let Err(error) = this.run_management(
                            ManageGit::PushTag { name, oid, remote },
                            None,
                            window,
                            cx,
                        ) {
                            this.report_operation_error(error, window, cx);
                        }
                    }
                    if let Some(root) = created_root {
                        window.close_all_dialogs(cx);
                        this.open_managed_worktree(root, window, cx);
                        return;
                    }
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

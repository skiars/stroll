use super::{PaneDrag, pane_edge, panel_resize};
use rust_i18n::t;

mod editor;
mod graph;
mod history_edit;
mod history_preview;
mod history_rows;
mod inline_arrow;
mod management;
pub(super) mod messages;
mod operations;
mod patch;
mod ref_picker;
mod reflog;
mod review;
mod revisions;
pub(super) mod source_history;
mod stash;
mod tree;
mod vim;

use std::{
    borrow::Cow,
    cell::Cell,
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use anyhow::Result;
use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme, Disableable as _, Icon, Selectable as _, Sizable as _, StyledExt,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    diff::{
        DiffEvent, DiffFile, DiffLinePosition, DiffMode, DiffSide, DiffState, DiffViewportAnchor,
    },
    h_flex,
    input::{EditorState, Input, InputEvent, InputState, TextareaState},
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    resizable::HandleEdge,
    scroll::{Scrollbar, ScrollbarMode},
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit_assets::IconName;

use crate::{
    config::{DiffLayout, Git as GitSettings},
    git::{self, Changes, Commit, Comparison, History, Mode, Side},
    repository::Repository,
    session::{
        DiffPosition, GitSelection as Selection, GitSession, HistoryPosition, WorktreeSession,
    },
};

use super::{
    Palette, Workspace, action_button, compact_icon_button, git_time, icon, icon_button,
    input_icon_inset,
    project_gradient::{self, PaneGradient, ProjectGradient},
    quiet_button, search_field_background, search_input, text_base_size,
};

const GIT_TEXT_SIZE: Pixels = px(12.);
const GIT_BADGE_SIZE: Pixels = px(11.);
const HISTORY_PAGE_THRESHOLD: usize = 8;

/// Line height for commit message text, as a multiple of its font size.
const MESSAGE_LINE_HEIGHT: f32 = 1.4;

fn pane_title_size(cx: &App) -> Pixels {
    px(text_base_size(cx) + 0.5)
}

fn diff_position(anchor: &DiffViewportAnchor) -> DiffPosition {
    DiffPosition {
        path: anchor.path().to_owned(),
        line: anchor
            .line()
            .map(|line| (line.side() == DiffSide::Original, line.line())),
        inset: anchor.offset().into(),
        horizontal: anchor.horizontal().x.into(),
    }
}

fn diff_anchor(position: &DiffPosition) -> DiffViewportAnchor {
    let path: SharedString = position.path.clone().into();
    let line = position.line.map(|(original, line)| {
        let side = if original {
            DiffSide::Original
        } else {
            DiffSide::Modified
        };
        DiffLinePosition::new(path.clone(), side, line)
    });
    DiffViewportAnchor::new(
        path,
        line,
        px(position.inset),
        point(px(position.horizontal), px(0.)),
    )
}

fn worktree_counts(status: &git::WorktreeStatus) -> (usize, usize, usize) {
    status.values().fold((0, 0, 0), |(s, u, n), file| {
        (
            s + usize::from(file.staged),
            u + usize::from(file.unstaged),
            n + usize::from(file.untracked),
        )
    })
}

#[derive(Clone)]
struct CommitRow {
    oid: SharedString,
    short: SharedString,
    subject: SharedString,
    author: SharedString,
    date: SharedString,
    committed_at: SharedString,
    committed_timestamp: Option<i64>,
    body_preview: SharedString,
    merge: bool,
    first_parent: Option<SharedString>,
    source_path: Option<String>,
}

impl From<Commit> for CommitRow {
    fn from(commit: Commit) -> Self {
        Self {
            subject: commit.subject.into(),
            oid: commit.oid.into(),
            short: commit.short.into(),
            author: commit.author.into(),
            date: commit.committed_at.get(..10).unwrap_or("").into(),
            committed_timestamp: chrono::DateTime::parse_from_rfc3339(&commit.committed_at)
                .ok()
                .map(|time| time.timestamp()),
            committed_at: commit.committed_at.into(),
            body_preview: history_preview::preview_body(commit.body),
            merge: commit.parents.len() > 1,
            first_parent: commit.parents.into_iter().next().map(Into::into),
            source_path: None,
        }
    }
}

impl CommitRow {
    fn time_labels(&self, now: i64, locale: &str) -> (SharedString, Option<SharedString>) {
        let Some(age) = self
            .committed_timestamp
            .and_then(|timestamp| now.checked_sub(timestamp))
            .filter(|age| (0..7 * git_time::SECONDS_PER_DAY).contains(age))
        else {
            return (self.date.clone(), None);
        };
        let minutes = age / 60;
        let hours = minutes / 60;
        let (single, combined) = match hours {
            0 if minutes == 0 => (t!("git.blame_now", locale = locale), None),
            0 => (
                t!("git.commit_age_minutes", locale = locale, count = minutes),
                None,
            ),
            1..24 => {
                let minutes = minutes % 60;
                (
                    t!("git.commit_age_hours", locale = locale, count = hours),
                    (minutes > 0).then(|| {
                        t!(
                            "git.commit_age_hours_minutes",
                            locale = locale,
                            hours = hours,
                            minutes = minutes
                        )
                    }),
                )
            }
            _ => {
                let days = hours / 24;
                let hours = hours % 24;
                (
                    t!("git.commit_age_days", locale = locale, count = days),
                    (hours > 0).then(|| {
                        t!(
                            "git.commit_age_days_hours",
                            locale = locale,
                            days = days,
                            hours = hours
                        )
                    }),
                )
            }
        };
        match combined {
            Some(label) => (label.into(), Some(single.into())),
            None => (single.into(), None),
        }
    }

    fn copy_menu(
        &self,
        panel: WeakEntity<GitPanel>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<PopupMenu> {
        PopupMenu::build(window, cx, |mut menu, _, _| {
            for (label, icon, value) in [
                (t!("git.commit_id"), IconName::Hash, self.oid.clone()),
                (
                    t!("git.short_commit_id", id = self.short.as_str()),
                    IconName::Hash,
                    self.short.clone(),
                ),
                (
                    t!("git.commit_subject"),
                    IconName::Type,
                    self.subject.clone(),
                ),
            ] {
                let panel = panel.clone();
                menu = menu.item(
                    PopupMenuItem::new(label)
                        .icon(icon)
                        .on_click(move |_, _, cx| {
                            _ = panel.update(cx, |panel, _| {
                                panel.commit.copy_message_task = Task::ready(());
                            });
                            cx.write_to_clipboard(ClipboardItem::new_string(value.to_string()));
                        }),
                );
            }
            let oid = self.oid.clone();
            menu.item(
                PopupMenuItem::new(t!("git.full_commit_message"))
                    .icon(IconName::FileText)
                    .on_click(move |_, window, cx| {
                        _ = panel.update(cx, |panel, cx| {
                            let backend = panel.backend.clone();
                            let oid = oid.clone();
                            let task = cx.background_spawn(async move { backend.commit(&oid) });
                            panel.commit.copy_message_task = window.spawn(cx, async move |cx| {
                                let result = task.await;
                                _ = cx.update(|window, cx| match result {
                                    Ok(commit) => {
                                        let message = if commit.body.is_empty() {
                                            commit.subject
                                        } else {
                                            format!("{}\n\n{}", commit.subject, commit.body)
                                        };
                                        cx.write_to_clipboard(ClipboardItem::new_string(message));
                                    }
                                    Err(error) => {
                                        super::toast::error(window, cx, error.to_string())
                                    }
                                });
                            });
                        });
                    }),
            )
        })
    }
}

#[derive(Clone)]
enum PatchState {
    Pending,
    Loading,
    Ready,
    Failed,
}

#[derive(Clone, Default)]
struct PatchDisplay {
    // Keep the published result while a replacement patch is being read.
    truncated: Option<bool>,
    content: Option<[u8; 32]>,
    error: Option<String>,
}

struct Review {
    detail: Arc<Changes>,
    patches: Vec<PatchState>,
    patch_display: Vec<PatchDisplay>,
    image_files: Vec<bool>,
    images: HashMap<usize, [review::DiffImage; 2]>,
    image_order: VecDeque<usize>,
    image_redraw_pending: bool,
    documents: Vec<DiffFile>,
    operations: HashMap<usize, review::FileOperations>,
    pending_assets: HashMap<usize, review::PatchAssets>,
    versions: HashMap<usize, git::FileVersion>,
    sources: HashMap<usize, editor::SnapshotEditors>,
    contexts: HashMap<usize, usize>,
    live: HashMap<usize, review::LivePatch>,
    by_path: Rc<HashMap<String, usize>>,
    collapsed: Arc<BTreeSet<String>>,
    directories: Arc<BTreeSet<String>>,
    tree_rows: std::cell::RefCell<Option<tree::TreeRows>>,
    tree_motion: std::cell::RefCell<super::tree_motion::TreeMotion<tree::Row>>,
    summary_layout: Option<(review::CommitSummaryLayout, Pixels)>,
    openable: Vec<bool>,
    totals: (usize, usize),
    untracked_totals: (usize, usize),
    counts: Rc<HashMap<usize, (usize, usize)>>,
    stats: Rc<git::ChangeStats>,
    active: Option<usize>,
}

struct Snapshot {
    detail: Arc<Changes>,
    file: usize,
    layer: Option<git::Layer>,
    side: Side,
    editor: Option<Entity<EditorState>>,
    notice: Option<gpui::SharedString>,
    loading: bool,
    vim_subscriptions: Option<[Subscription; 4]>,
}

#[derive(Clone, Copy)]
enum PaneKind {
    History,
    Review,
    Tree,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum CompactPane {
    #[default]
    History,
    Tree,
    HistoryDismissed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum HistoryViewMode {
    #[default]
    Commits,
    Stashes,
    Reflog,
}

#[derive(Clone, PartialEq, Eq)]
struct FileReveal {
    path: String,
    scroll: FileRevealScroll,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FileRevealScroll {
    Immediate,
    Animate,
    Animating,
}

struct GitPane {
    panel: WeakEntity<GitPanel>,
    kind: PaneKind,
    time_refresh: Option<Task<()>>,
}

impl Render for GitPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if matches!(self.kind, PaneKind::History) && self.time_refresh.is_none() {
            // Rearm on render so an unmounted history pane does not keep ticking.
            self.time_refresh = Some(cx.spawn(async move |pane, cx| {
                cx.background_executor()
                    .timer(Duration::from_secs(60))
                    .await;
                _ = pane.update(cx, |pane, cx| {
                    pane.time_refresh = None;
                    cx.notify();
                });
            }));
        }
        self.panel
            .update(cx, |panel, cx| {
                let colors = Palette::for_mode(cx.theme().mode);
                let layout = panel.layout(panel.available_width(window, cx));
                match self.kind {
                    PaneKind::History => panel
                        .history_panel(
                            window,
                            cx,
                            if layout.history_corner > px(0.) {
                                ProjectGradient::controls(colors, cx.theme().mode)
                            } else {
                                colors
                            },
                            layout.history,
                            layout.history_corner,
                        )
                        .into_any_element(),
                    PaneKind::Review => panel.review_panel(layout, colors, cx).into_any_element(),
                    PaneKind::Tree => panel
                        .tree_panel(layout.tree, colors, window, cx)
                        .into_any_element(),
                }
            })
            .unwrap_or_else(|_| div().into_any_element())
    }
}

struct PaneLayout {
    history: Pixels,
    history_corner: Pixels,
    tree: Pixels,
    center: Pixels,
    show_history: bool,
    show_tree: bool,
}

struct HistoryViewport {
    position: HistoryPosition,
    visible_rows: usize,
}

enum HistoryRestore {
    Session {
        position: HistoryPosition,
        pages: usize,
    },
    Search {
        viewport: HistoryViewport,
        fallback: Option<HistoryViewport>,
    },
}

impl HistoryRestore {
    fn position(&self) -> &HistoryPosition {
        match self {
            Self::Session { position, .. } => position,
            Self::Search { viewport, .. } => &viewport.position,
        }
    }
}

struct CommitComposeState {
    input: Entity<InputState>,
    message: Entity<TextareaState>,
    caret: Rc<Cell<Option<(u64, usize)>>>,
    amend: Option<operations::CommitAmend>,
    state: Option<Result<git::CommitState, String>>,
    state_task: Task<()>,
    copy_message_task: Task<()>,
    ai_pending: bool,
    ai_task: Task<()>,
}

#[derive(Default)]
struct ConflictPanelState {
    file: Option<String>,
    editor: Option<Entity<EditorState>>,
    vim_subscriptions: Option<[Subscription; 4]>,
    loading: bool,
    locked: bool,
    error: Option<String>,
    last_session: Option<git::ConflictSession>,
    pending_auto_advance: bool,
}

struct TreeVimState {
    focus: FocusHandle,
    blur: Option<Subscription>,
    path: Option<String>,
    return_focus: Option<FocusHandle>,
    g_prefix: bool,
    diff_vim: vim::DiffVim,
}

struct ReviewLoaderState {
    patch_requests: VecDeque<usize>,
    viewport_queue: VecDeque<usize>,
    image_queue: VecDeque<usize>,
    prefetch_first: Option<usize>,
    prefetch_forward: bool,
    patch_tasks: [Task<()>; 2],
    image_task: Option<(usize, Task<()>)>,
    assets_task: Task<()>,
    assets_loading: bool,
    metadata_tasks: [Task<()>; 2],
    untracked_stats_task: Task<()>,
    live_tasks: HashMap<PathBuf, Task<()>>,
    patch_loading: [bool; 2],
    viewport_reads: Vec<usize>,
    stats_loading: bool,
    #[cfg(test)]
    review_read_delay: Duration,
}

impl Default for ReviewLoaderState {
    fn default() -> Self {
        Self {
            patch_requests: VecDeque::new(),
            viewport_queue: VecDeque::new(),
            image_queue: VecDeque::new(),
            prefetch_first: None,
            prefetch_forward: true,
            patch_tasks: std::array::from_fn(|_| Task::ready(())),
            image_task: None,
            assets_task: Task::ready(()),
            assets_loading: false,
            metadata_tasks: std::array::from_fn(|_| Task::ready(())),
            untracked_stats_task: Task::ready(()),
            live_tasks: HashMap::new(),
            patch_loading: [false; 2],
            viewport_reads: Vec::new(),
            stats_loading: false,
            #[cfg(test)]
            review_read_delay: Duration::ZERO,
        }
    }
}

struct PanelLayoutState {
    whitespace: bool,
    split: bool,
    wrap: bool,
    show_history: bool,
    show_tree: bool,
    compact_pane: CompactPane,
    history_width: Pixels,
    tree_width: Pixels,
    show_details: bool,
    show_hunks: bool,
}

pub(super) struct GitPanel {
    root: PathBuf,
    repository: Arc<Repository>,
    subrepos: Arc<Vec<crate::repository::SubRepository>>,
    active_subrepo: Option<PathBuf>,
    subrepo_watcher: Task<()>,
    saved_commit_drafts: HashMap<Option<PathBuf>, String>,
    backend: git::Backend,
    workspace: WeakEntity<Workspace>,
    project_gradient: bool,
    focus: FocusHandle,
    ref_picker: ref_picker::RefPicker,
    management_filters: [SharedString; 4],
    history_mode: HistoryViewMode,
    stash: stash::StashPanelState,
    reflog: reflog::ReflogPanelState,
    commit: CommitComposeState,
    empty_review_scroll: ScrollHandle,
    filter_input: Entity<InputState>,
    diff: Entity<DiffState>,
    history: Option<History>,
    branch: String,
    commits: Rc<Vec<CommitRow>>,
    worktree_counts: (usize, usize, usize),
    graph: Rc<Vec<graph::GraphRow>>,
    graph_layout: graph::Graph,
    history_scroll: ListState,
    history_geometry: Option<(Pixels, Font, Pixels)>,
    history_focus: FocusHandle,
    history_pick: history_edit::HistoryPick,
    history_preparing: bool,
    history_progress: Option<git::HistoryProgress>,
    history_rewrite: Option<git::RewriteRecord>,
    startup_session: Option<GitSession>,
    restore_history: Option<HistoryRestore>,
    history_before_search: Option<HistoryViewport>,
    source_history: Option<source_history::SourceHistory>,
    history_pane: Entity<GitPane>,
    review_pane: Entity<GitPane>,
    tree_pane: Entity<GitPane>,
    vim: TreeVimState,
    tree_scroll: UniformListScrollHandle,
    tree_before_filter: Option<tree::TreeScrollAnchor>,
    tree_followed_row: Option<(bool, String)>,
    worktree_directories: Arc<BTreeSet<String>>,
    worktree_collapsed_files: Arc<BTreeSet<String>>,
    query: String,
    filter: String,
    only_matching: bool,
    single_file: bool,
    selection: Option<Selection>,
    review: Option<Review>,
    snapshot: Option<Snapshot>,
    conflict: ConflictPanelState,
    editor: editor::ReviewEditor,
    pending_file_reveal: Option<FileReveal>,
    pending_hunk_navigation: Option<review::HunkNavigation>,
    pending_editor_open: Option<review::PendingEditorOpen>,
    pending_position: Option<DiffLinePosition>,
    pending_review_anchor: Option<DiffViewportAnchor>,
    loading_session_diff: Option<DiffPosition>,
    loader: ReviewLoaderState,
    history_error: Option<String>,
    history_page_error: Option<String>,
    detail_error: Option<String>,
    stage_error: Option<String>,
    more: bool,
    history_loading: bool,
    commits_loading: bool,
    #[cfg(test)]
    commits_requests: usize,
    detail_loading: bool,
    staging: bool,
    management_busy: bool,
    follow_next_checkout: bool,
    worktree_save: Option<Subscription>,
    confirm_restore: Option<(String, usize)>,
    layout: PanelLayoutState,
    history_task: Task<()>,
    repo_changes: git::watch::RepoChanges,
    commits_task: Task<()>,
    detail_task: Task<()>,
    snapshot_task: Task<()>,
    stage_task: Task<()>,
    query_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl GitPanel {
    pub(super) fn new(
        repository: Arc<Repository>,
        workspace: WeakEntity<Workspace>,
        config: GitSettings,
        session: &WorktreeSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let ref_picker = ref_picker::RefPicker::new(
            session
                .git
                .as_ref()
                .map(|git| git.recent_branches.clone())
                .unwrap_or_default(),
            window,
            cx,
        );
        let query = session
            .git
            .as_ref()
            .map(|state| state.query.clone())
            .unwrap_or_default();
        let commit_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("git.commit_search"))
                .default_value(query.clone())
        });
        let filter_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("git.path_filter")));
        let commit_message = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, usize::MAX)
                .placeholder(t!("git.commit_message"))
                .default_value(session.commit_draft.as_deref().unwrap_or_default())
        });
        let diff = cx.new(|cx| {
            DiffState::new([], cx)
                .with_expansion_lines(10)
                .with_syntax_max_line_length(0)
        });
        let editor = editor::ReviewEditor::new(window, cx);
        let panel = cx.weak_entity();
        let history_pane = cx.new(|_| GitPane {
            panel: panel.clone(),
            kind: PaneKind::History,
            time_refresh: None,
        });
        let review_pane = cx.new(|_| GitPane {
            panel: panel.clone(),
            kind: PaneKind::Review,
            time_refresh: None,
        });
        let tree_pane = cx.new(|_| GitPane {
            panel,
            kind: PaneKind::Tree,
            time_refresh: None,
        });
        let mut subscriptions = vec![
            cx.subscribe(&commit_message, |this: &mut Self, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    if this.commit.ai_pending {
                        this.cancel_ai_commit();
                    }
                    App::notify(cx, this.review_pane.entity_id());
                }
            }),
            editor.bind(&diff, cx, window, workspace.clone()),
            // Commands and data changes can affect more than one pane. Scroll
            // input dirties the pane that owns the viewport directly.
            cx.observe_self(|this, cx| {
                App::notify(cx, this.history_pane.entity_id());
                App::notify(cx, this.review_pane.entity_id());
                App::notify(cx, this.tree_pane.entity_id());
            }),
            cx.subscribe_in(&commit_input, window, |this, input, event, window, cx| {
                if matches!(event, InputEvent::Change) {
                    let query = input.read(cx).value().trim().to_owned();
                    this.query_task = cx.spawn_in(window, async move |this, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(220))
                            .await;
                        _ = this.update_in(cx, move |this, window, cx| {
                            this.set_query(query, window, cx)
                        });
                    });
                } else if matches!(event, InputEvent::PressEnter { .. }) {
                    this.query_task = Task::ready(());
                    this.set_query(input.read(cx).value().trim().to_owned(), window, cx);
                }
            }),
            cx.subscribe(&filter_input, |this, input, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.set_tree_filter(input.read(cx).value().trim().to_lowercase(), cx);
                }
            }),
            cx.subscribe_in(&diff, window, |this, _, event, window, cx| {
                if matches!(event, DiffEvent::Scrolled | DiffEvent::VisibleFilesChanged) {
                    this.follow_review_viewport(cx);
                }
                if matches!(event, DiffEvent::VisibleFilesChanged) {
                    this.prefetch_patches(window, cx);
                }
                if let DiffEvent::FileExpanded(path) | DiffEvent::FileCollapsed(path) = event
                    && let Some(review) = &mut this.review
                    && let Some(&ix) = review.by_path.get(path.as_str())
                {
                    this.pending_hunk_navigation = None;
                    if review.active != Some(ix) {
                        review.active = Some(ix);
                        App::notify(cx, this.tree_pane.entity_id());
                    }
                    let primary = review.detail.files[ix].path.clone();
                    let expanded = matches!(event, DiffEvent::FileExpanded(_));
                    let collapsed = Arc::make_mut(&mut review.collapsed);
                    if expanded {
                        collapsed.remove(&primary);
                    } else {
                        collapsed.insert(primary);
                    }
                    if expanded {
                        this.request_visible_patch(ix, window, cx);
                        this.prefetch_patches(window, cx);
                    }
                    cx.notify();
                }
            }),
            cx.observe(&diff, |this, _, cx| {
                App::notify(cx, this.review_pane.entity_id())
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active()
                    && this
                        .workspace
                        .read_with(cx, |workspace, _| {
                            workspace.view == super::WorkspaceView::Git
                                && !workspace.repository_watch_active
                        })
                        .unwrap_or(false)
                {
                    this.refresh_worktree(window, cx);
                }
            }),
        ];
        if let Some(owner) = workspace.upgrade() {
            subscriptions.push(cx.observe_in(&owner, window, |this, _, window, cx| {
                this.sync_conflict_session(window, cx);
                App::notify(cx, this.review_pane.entity_id());
                App::notify(cx, this.tree_pane.entity_id());
            }));
        }
        subscriptions.extend(Self::observe_vim_diff(
            editor.original_state(),
            vim::Column::Original,
            window,
            cx,
        ));
        subscriptions.extend(Self::observe_vim_diff(
            editor.modified_state(),
            vim::Column::Modified,
            window,
            cx,
        ));
        let history_scroll =
            ListState::new(0, ListAlignment::Top, px(0.)).with_width_independent_heights();
        history_scroll.set_pixel_aligned_scroll(true);
        let mut panel = Self {
            root: repository.root.clone(),
            subrepos: Arc::default(),
            active_subrepo: None,
            subrepo_watcher: Task::ready(()),
            saved_commit_drafts: HashMap::new(),
            backend: repository.git_backend(),
            repository,
            workspace: workspace.clone(),
            project_gradient: false,
            focus: cx.focus_handle(),
            ref_picker,
            management_filters: Default::default(),
            history_mode: HistoryViewMode::Commits,
            stash: stash::StashPanelState::new(window, cx),
            reflog: reflog::ReflogPanelState::new(window, cx),
            commit: CommitComposeState {
                input: commit_input,
                message: commit_message,
                caret: Rc::new(Cell::new(None)),
                amend: None,
                state: None,
                state_task: Task::ready(()),
                copy_message_task: Task::ready(()),
                ai_pending: false,
                ai_task: Task::ready(()),
            },
            empty_review_scroll: ScrollHandle::new(),
            filter_input,
            diff,
            history: None,
            branch: String::new(),
            commits: Rc::default(),
            worktree_counts: (0, 0, 0),
            graph: Rc::default(),
            graph_layout: graph::Graph::default(),
            history_scroll,
            history_geometry: None,
            history_focus: cx.focus_handle(),
            history_pick: history_edit::HistoryPick::default(),
            history_preparing: false,
            history_progress: None,
            history_rewrite: None,
            startup_session: session.git.clone(),
            restore_history: None,
            history_before_search: None,
            source_history: None,
            history_pane,
            review_pane,
            tree_pane,
            vim: TreeVimState {
                focus: cx.focus_handle(),
                blur: None,
                path: None,
                return_focus: None,
                g_prefix: false,
                diff_vim: vim::DiffVim::new(editor.vim_edit_guard(workspace.clone())),
            },
            tree_scroll: UniformListScrollHandle::new(),
            tree_before_filter: None,
            tree_followed_row: None,
            worktree_directories: session
                .git
                .as_ref()
                .map(|git| git.worktree_directories.clone())
                .unwrap_or_default(),
            worktree_collapsed_files: session
                .git
                .as_ref()
                .map(|git| git.worktree_collapsed_files.clone())
                .unwrap_or_default(),
            query,
            filter: String::new(),
            only_matching: false,
            single_file: false,
            selection: None,
            review: None,
            snapshot: None,
            conflict: ConflictPanelState::default(),
            editor,
            pending_file_reveal: None,
            pending_hunk_navigation: None,
            pending_editor_open: None,
            pending_position: None,
            pending_review_anchor: None,
            loading_session_diff: None,
            loader: ReviewLoaderState::default(),
            history_error: None,
            history_page_error: None,
            detail_error: None,
            stage_error: None,
            more: false,
            history_loading: false,
            commits_loading: false,
            #[cfg(test)]
            commits_requests: 0,
            detail_loading: false,
            staging: false,
            management_busy: false,
            follow_next_checkout: false,
            worktree_save: None,
            confirm_restore: None,
            layout: PanelLayoutState {
                whitespace: config.ignore_whitespace,
                split: config.diff_layout == DiffLayout::Split,
                wrap: config.soft_wrap,
                show_history: session.panels.git_history,
                show_tree: session.panels.git_tree,
                compact_pane: CompactPane::default(),
                history_width: px(session.panels.git_history_width),
                tree_width: px(session.panels.git_tree_width),
                show_details: false,
                show_hunks: false,
            },
            history_task: Task::ready(()),
            repo_changes: Default::default(),
            commits_task: Task::ready(()),
            detail_task: Task::ready(()),
            snapshot_task: Task::ready(()),
            stage_task: Task::ready(()),
            query_task: Task::ready(()),
            _subscriptions: subscriptions,
        };
        panel.refresh(window, cx);
        panel
    }

    pub(super) fn apply_settings(
        &mut self,
        previous: GitSettings,
        config: GitSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if previous.diff_layout != config.diff_layout {
            self.layout.split = config.diff_layout == DiffLayout::Split;
        }
        if previous.soft_wrap != config.soft_wrap && self.layout.wrap != config.soft_wrap {
            self.toggle_wrap(window, cx);
        }
        if previous.ignore_whitespace != config.ignore_whitespace
            && self.layout.whitespace != config.ignore_whitespace
        {
            self.toggle_whitespace(window, cx);
        }
        cx.notify();
    }

    pub(super) fn refresh_after_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh(window, cx);
    }

    pub(super) fn clear_conflict_file(&mut self) {
        self.conflict.file = None;
        self.conflict.editor = None;
        self.conflict.vim_subscriptions = None;
        self.conflict.loading = false;
        self.conflict.locked = false;
        self.conflict.error = None;
    }

    pub(super) fn attach_conflict_editor(
        &mut self,
        path: &str,
        editor: Entity<EditorState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.conflict.file.as_deref() != Some(path) {
            return;
        }
        if self.conflict.editor.as_ref() == Some(&editor)
            && self.conflict.vim_subscriptions.is_some()
        {
            return;
        }
        let subscriptions = self.install_conflict_vim(&editor, window, cx);
        self.conflict.editor = Some(editor);
        self.conflict.vim_subscriptions = Some(subscriptions);
    }

    fn sync_conflict_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_subrepo.is_some() {
            if self.conflict.file.is_some() || self.conflict.last_session.is_some() {
                self.conflict.last_session = None;
                self.clear_conflict_file();
                cx.notify();
            }
            return;
        }
        let Ok((session, busy, locked)) = self.workspace.read_with(cx, |ws, _| {
            let locked = self
                .conflict
                .file
                .as_deref()
                .and_then(|path| ws.files.get(std::path::Path::new(path)))
                .is_some_and(|file| ws.file_editor_locked(file));
            (ws.conflict_session.clone(), ws.conflict_busy, locked)
        }) else {
            return;
        };
        self.conflict.locked = locked;
        if session == self.conflict.last_session {
            if !busy && !self.staging {
                self.conflict.pending_auto_advance = false;
            }
            return;
        }
        let prev = std::mem::replace(&mut self.conflict.last_session, session.clone());
        match session {
            None => {
                if self.conflict.file.is_some() {
                    self.clear_conflict_file();
                    cx.notify();
                }
            }
            Some(ref sess) => {
                if let Some(current) = self.conflict.file.clone() {
                    if !sess.unresolved.iter().any(|entry| entry.path == current) {
                        if !sess.unresolved.is_empty()
                            && (self.conflict.pending_auto_advance
                                || prev.as_ref().is_some_and(|old| {
                                    old.operation != sess.operation || !old.unresolved.is_empty()
                                }))
                        {
                            let next = sess.unresolved[0].path.clone();
                            self.open_conflict_file(&next, window, cx);
                        } else {
                            self.clear_conflict_file();
                            cx.notify();
                        }
                    }
                } else if self.conflict.pending_auto_advance && !sess.unresolved.is_empty() {
                    let next = sess.unresolved[0].path.clone();
                    self.open_conflict_file(&next, window, cx);
                }
            }
        }
        if !busy && !self.staging {
            self.conflict.pending_auto_advance = false;
        }
    }

    pub(super) fn focus(&mut self, window: &mut Window, cx: &mut App) {
        self.pending_editor_open = None;
        if let Some(editor) = self
            .conflict
            .editor
            .as_ref()
            .filter(|_| self.snapshot.is_none() && self.conflict.file.is_some())
        {
            editor.read(cx).focus_handle(cx).focus(window, cx);
        } else if self
            .review
            .as_ref()
            .is_some_and(|review| !review.detail.files.is_empty())
            && self.snapshot.is_none()
            && self.conflict.file.is_none()
        {
            self.editor.focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
    }

    pub(super) fn refresh_language(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for (input, key) in [
            (&self.commit.input, "git.commit_search"),
            (&self.filter_input, "git.path_filter"),
        ] {
            input.update(cx, |input, cx| {
                input.set_placeholder(crate::locale::text(key), window, cx);
            });
        }
        self.commit.message.update(cx, |input, cx| {
            input.set_placeholder(t!("git.commit_message"), window, cx);
        });
        self.refresh_placeholders(cx);
        cx.notify();
    }

    pub(in crate::workspace) fn workspace_path(&self, git_path: &str) -> PathBuf {
        match &self.active_subrepo {
            Some(prefix) => prefix.join(git_path),
            None => PathBuf::from(git_path),
        }
    }

    pub(super) fn active_root(&self) -> PathBuf {
        match &self.active_subrepo {
            Some(prefix) => self.root.join(prefix),
            None => self.root.clone(),
        }
    }

    pub(super) fn active_repo_label(&self) -> String {
        match &self.active_subrepo {
            Some(prefix) => prefix
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/"),
            None => {
                crate::repository::project_name(&self.repository.root, &self.repository.common_dir)
            }
        }
    }

    pub(super) fn has_subrepo(&self, ws_path: &std::path::Path) -> bool {
        self.subrepos.iter().any(|sub| sub.rel_path == ws_path)
    }

    pub(in crate::workspace) fn set_subrepositories(
        &mut self,
        subrepos: Arc<Vec<crate::repository::SubRepository>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.subrepos = subrepos.clone();
        if let Some(active) = self.active_subrepo.clone()
            && !subrepos.iter().any(|sub| sub.rel_path == active)
        {
            self.select_subrepo(None, window, cx);
        }
        self.sync_repo_picker(cx);
        App::notify(cx, self.history_pane.entity_id());
        App::notify(cx, self.review_pane.entity_id());
        App::notify(cx, self.tree_pane.entity_id());
        cx.notify();
    }

    pub(in crate::workspace) fn select_subrepo(
        &mut self,
        subrepo: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let subrepo = subrepo.filter(|rel| {
            !rel.as_os_str().is_empty() && self.subrepos.iter().any(|sub| sub.rel_path == *rel)
        });
        if self.active_subrepo == subrepo {
            return;
        }
        let Ok(backend) = self.repository.git_backend_for(subrepo.as_deref()) else {
            return;
        };
        let current_draft = self.commit.message.read(cx).value().to_string();
        self.saved_commit_drafts
            .insert(self.active_subrepo.clone(), current_draft);
        let restored_draft = self
            .saved_commit_drafts
            .get(&subrepo)
            .cloned()
            .unwrap_or_default();

        self.active_subrepo = subrepo;
        self.backend = backend;

        self.history_task = Task::ready(());
        self.commits_task = Task::ready(());
        self.detail_task = Task::ready(());
        self.snapshot_task = Task::ready(());
        self.stage_task = Task::ready(());
        self.query_task = Task::ready(());
        self.commit.state_task = Task::ready(());
        self.commit.ai_task = Task::ready(());
        self.commit.ai_pending = false;
        self.commit.amend = None;
        self.commit.state = None;
        self.subrepo_watcher = Task::ready(());
        self.loader = ReviewLoaderState::default();

        self.source_history = None;
        self.review = None;
        self.snapshot = None;
        self.conflict.last_session = None;
        self.clear_conflict_file();
        self.history = None;
        self.commits = Rc::default();
        self.graph = Rc::default();
        self.graph_layout = graph::Graph::default();
        self.history_scroll.reset(0);
        self.worktree_counts = (0, 0, 0);
        self.selection = None;
        self.history_pick.clear();
        self.history_progress = None;
        self.history_rewrite = None;
        self.confirm_restore = None;
        self.repo_changes = Default::default();
        self.history_error = None;
        self.history_page_error = None;
        self.detail_error = None;
        self.stage_error = None;
        self.more = false;
        self.history_loading = false;
        self.commits_loading = false;
        self.detail_loading = false;
        self.staging = false;
        self.branch.clear();
        self.startup_session = None;
        self.restore_history = None;
        self.history_before_search = None;
        self.pending_file_reveal = None;
        self.pending_hunk_navigation = None;
        self.pending_editor_open = None;
        self.pending_position = None;
        self.pending_review_anchor = None;
        self.loading_session_diff = None;
        self.stash.entries.clear();
        self.stash.error = None;
        self.stash.loading = false;
        self.reflog.reference.clear();
        self.reflog.entries.clear();
        self.reflog.error = None;
        self.reflog.page_error = None;
        self.reflog.loading = false;
        self.reflog.more = false;
        self.follow_next_checkout = false;
        self.worktree_directories = Arc::default();
        self.worktree_collapsed_files = Arc::default();

        self.commit.message.update(cx, |input, cx| {
            input.set_value(restored_draft, window, cx);
        });
        self.ref_picker.reset_for_repo(window, cx);
        self.sync_repo_picker(cx);
        self.watch_active_subrepo(window, cx);
        self.refresh(window, cx);
        match self.history_mode {
            HistoryViewMode::Commits => {}
            HistoryViewMode::Stashes => self.refresh_stashes(window, cx),
            HistoryViewMode::Reflog => self.refresh_reflog(false, window, cx),
        }
        App::notify(cx, self.history_pane.entity_id());
        App::notify(cx, self.review_pane.entity_id());
        App::notify(cx, self.tree_pane.entity_id());
        cx.notify();
    }

    fn watch_active_subrepo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.subrepo_watcher = Task::ready(());
        let Some(rel) = self.active_subrepo.clone() else {
            return;
        };
        if self.repository.ssh.is_some() {
            return;
        }
        let sub_root = self.root.join(&rel);
        let common_root = sub_root.clone();
        let task = cx.background_spawn(async move {
            let common = crate::repository::common_dir(&common_root)?;
            let watch = git::watch::RepoWatcher::open(&common_root, &common)?;
            let events = watch.events.clone();
            Ok::<_, anyhow::Error>((watch, events))
        });
        self.subrepo_watcher = cx.spawn_in(window, async move |this, cx| {
            let Ok((_watch, events)) = task.await else {
                return;
            };
            while events.wake.recv().await.is_ok() {
                cx.background_executor().timer(git::watch::DEBOUNCE).await;
                let mut changes = events.take();
                if !changes.paths.is_empty() {
                    let root = sub_root.clone();
                    changes = cx
                        .background_spawn(async move {
                            changes.classify_ignored_paths(&root);
                            changes.paths.retain(|p| !changes.ignored_paths.contains(p));
                            changes.ignored_paths.clear();
                            changes
                        })
                        .await;
                }
                changes.directories.clear();
                changes.renames.clear();
                changes.structure = false;
                if events.wake.is_closed() {
                    changes.rescan = true;
                }
                if !changes.is_empty() {
                    let ok = this
                        .update_in(cx, |this, window, cx| {
                            if this.active_subrepo.as_ref() == Some(&rel) {
                                this.repository_changed(changes, window, cx);
                            }
                        })
                        .is_ok();
                    if !ok {
                        break;
                    }
                }
            }
        });
    }

    pub(super) fn workspace_repository_changed(
        &mut self,
        mut changes: git::watch::RepoChanges,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(rel) = self.active_subrepo.clone() {
            // Local subrepos mount their own watcher; only forward SSH or rescan fallbacks here.
            if self.repository.ssh.is_some() {
                let prefix = format!(
                    "{}/",
                    rel.to_string_lossy()
                        .replace(std::path::MAIN_SEPARATOR, "/")
                );
                let sub_paths: BTreeSet<String> = changes
                    .paths
                    .iter()
                    .filter_map(|p| p.strip_prefix(&prefix).map(ToOwned::to_owned))
                    .collect();
                let mut forwarded = git::watch::RepoChanges {
                    paths: sub_paths,
                    refs: changes.subrepo_git || changes.rescan,
                    index: changes.subrepo_git || changes.rescan,
                    rescan: changes.rescan,
                    ..Default::default()
                };
                if !forwarded.is_empty() {
                    forwarded.subrepo_git = false;
                    forwarded.subrepo_structure = false;
                    self.repository_changed(forwarded, window, cx);
                }
            }
            return;
        }
        changes.subrepo_git = false;
        changes.subrepo_structure = false;
        if !changes.is_empty() {
            self.repository_changed(changes, window, cx);
        }
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_history(false, None, window, cx);
    }

    fn refresh_history(
        &mut self,
        only_changed: bool,
        check: Option<git::watch::RepoChanges>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.history_loading = true;
        self.refresh_commit_state(window, cx);
        let retry_history = self.history_error.is_some();
        let backend = self.backend.clone();
        let verify_visible = only_changed && check.is_none();
        let check = check.unwrap_or_default();
        let verify_loaded = check.index || check.rescan;
        let mut paths = check.paths.into_iter().collect::<HashSet<_>>();
        if (verify_visible || check.rescan)
            && let Some(review) = &self.review
            && review::is_custom_worktree(&review.detail.comparison)
        {
            // Recheck loaded custom diffs that lack a verified file version.
            paths.extend(
                review
                    .detail
                    .files
                    .iter()
                    .zip(&review.patches)
                    .enumerate()
                    .filter(|(ix, (_, patch))| {
                        !matches!(patch, PatchState::Pending) && !review.versions.contains_key(ix)
                    })
                    .map(|(_, (file, _))| file.path.clone()),
            );
        }
        let versions = self
            .review
            .as_ref()
            .into_iter()
            .filter(|review| (verify_visible || verify_loaded) && review.detail.status.is_some())
            .flat_map(|review| {
                let visible = self
                    .diff
                    .read(cx)
                    .visible_paths()
                    .filter_map(|path| review.by_path.get(path.as_str()).copied())
                    .collect::<HashSet<_>>();
                review
                    .versions
                    .iter()
                    .filter(move |(ix, _)| verify_loaded || visible.contains(ix))
                    .map(|(&ix, version)| (review.detail.files[ix].path.clone(), version.clone()))
            })
            .collect::<Vec<_>>();
        let previous_tip = self
            .history
            .as_ref()
            .map(|history| (history.checkout.clone(), history.head.clone()));
        let previous_rewrite = self.history_rewrite.clone();
        self.history_task = cx.spawn_in(window, async move |this, cx| {
            let recover = this
                .read_with(cx, |this, cx| {
                    !this.writes_busy(cx)
                        && this
                            .workspace
                            .read_with(cx, |workspace, _| {
                                workspace
                                    .files
                                    .values()
                                    .all(|file| !file.is_dirty() && file.unconfirmed_save.is_none())
                            })
                            .unwrap_or(false)
                })
                .unwrap_or(false);
            let task = cx.background_spawn(async move {
                let recovery = recover.then(|| backend.recover_history_backup());
                let restored = matches!(&recovery, Some(Ok(true)));
                let check_commit = recovery.is_some_and(|result| !matches!(result, Ok(false)));
                let history = backend.history()?;
                if !versions.is_empty() {
                    let files = versions
                        .iter()
                        .map(|(path, _)| path.clone())
                        .collect::<Vec<_>>();
                    let current = backend.file_versions(&files);
                    for ((path, previous), version) in versions.into_iter().zip(current) {
                        if version.as_ref() != Some(&previous) {
                            paths.insert(path);
                        }
                    }
                }
                let counts = worktree_counts(&history.changes);
                let progress = backend.history_progress()?;
                let stashes = backend
                    .supports_tags_and_stash()
                    .then(|| backend.stash_list());
                let rewrite = if previous_tip.as_ref().is_some_and(|(branch, oid)| {
                    branch == &history.checkout && oid == &history.head
                }) {
                    previous_rewrite
                } else {
                    backend.rewrite_record(history.checkout.as_deref(), history.head.as_deref())
                };
                Ok::<_, anyhow::Error>((
                    history,
                    counts,
                    paths,
                    progress,
                    stashes,
                    rewrite,
                    check_commit,
                    restored,
                ))
            });
            let result = task.await;
            _ = this.update_in(cx, move |this, window, cx| {
                this.history_loading = false;
                match result {
                    Ok((
                        history,
                        counts,
                        paths,
                        progress,
                        stashes,
                        rewrite,
                        check_commit,
                        restored,
                    )) => {
                        if let Some(stashes) = stashes {
                            match stashes {
                                Ok(entries) => {
                                    this.stash.entries = entries;
                                    this.stash.error = None;
                                }
                                Err(error) => {
                                    if this.history_mode == HistoryViewMode::Stashes {
                                        this.stash.error = Some(error.to_string());
                                    }
                                }
                            }
                            App::notify(cx, this.history_pane.entity_id());
                        }
                        if this.history_mode == HistoryViewMode::Reflog {
                            this.refresh_reflog(false, window, cx);
                        }
                        if restored && let Some(branch) = &history.checkout {
                            super::toast::post(
                                messages::backup_restored(branch, history.head.as_deref()),
                                window,
                                cx,
                            );
                        }
                        if check_commit {
                            this.refresh_commit_state(window, cx);
                        }
                        let progress_changed = this.history_progress != progress;
                        this.history_progress = progress;
                        this.history_rewrite = rewrite;
                        let checkout_changed = this.history.as_ref().is_some_and(|old| {
                            old.head != history.head || old.checkout != history.checkout
                        });
                        if checkout_changed {
                            this.clear_commit_amend(window, cx);
                        }
                        if this.source_history.is_none() {
                            this.history_error = None;
                        }
                        if only_changed && !retry_history && this.history.as_ref() == Some(&history)
                        {
                            if progress_changed || verify_loaded {
                                _ = this.workspace.update(cx, |ws, cx| {
                                    ws.refresh_conflict_session(window, cx);
                                });
                            }
                            if !paths.is_empty() {
                                this.refresh_review_paths(paths, window, cx);
                            }
                            this.apply_repo_changes(window, cx);
                            cx.notify();
                            return;
                        }
                        let worktree_changed = this.history.as_ref().is_none_or(|old| {
                            old.changes != history.changes
                                || old.head != history.head
                                || old.checkout != history.checkout
                        });
                        let first_load = this.history.is_none();
                        if progress_changed || (!first_load && worktree_changed) || verify_loaded {
                            _ = this.workspace.update(cx, |ws, cx| {
                                ws.refresh_conflict_session(window, cx);
                            });
                        }
                        this.worktree_counts = counts;
                        let previous_oid = this.branch_oid().map(str::to_owned);
                        let followed_checkout = this.history.as_ref().is_some_and(|history| {
                            this.branch == history.checkout.as_deref().unwrap_or("HEAD")
                        });
                        let checkout = history.checkout.as_deref().unwrap_or("HEAD");
                        if std::mem::take(&mut this.follow_next_checkout)
                            || first_load
                            || followed_checkout
                            || !history.has_browsable_ref(&this.branch)
                        {
                            if this.branch != checkout {
                                this.history_before_search = None;
                                this.restore_history = None;
                            }
                            this.branch = checkout.to_owned();
                        }
                        let restore = this
                            .startup_session
                            .take()
                            .filter(|_| this.history_progress.is_none());
                        if let Some(state) = &restore
                            && history.has_browsable_ref(&state.reference)
                        {
                            this.branch.clone_from(&state.reference);
                            if this.source_history.is_none() {
                                this.restore_history = state
                                    .history
                                    .clone()
                                    .map(|position| HistoryRestore::Session { position, pages: 0 });
                            }
                        }
                        this.update_history_ref_heights(&history);
                        this.ref_picker.update(&history, &this.branch, window, cx);
                        this.history = Some(history);
                        if checkout_changed
                            || !first_load && previous_oid.as_deref() != this.branch_oid()
                        {
                            this.clear_history_selection(window, cx);
                        }
                        if let Some(state) = restore
                            && let Some(selection) = state.selection
                        {
                            this.load_review_at(selection, false, state.diff, true, window, cx);
                        }
                        if this.selection.is_none()
                            || this.branch_oid().is_none()
                                && matches!(this.selection, Some(Selection::Commit(..)))
                        {
                            this.load_review(Selection::Worktree(Mode::All), false, window, cx);
                        }
                        if retry_history && this.commits.is_empty()
                            || this.source_history.is_none()
                                && (first_load || previous_oid.as_deref() != this.branch_oid())
                        {
                            this.load_commits(false, window, cx);
                        }
                        if this
                            .selection
                            .as_ref()
                            .is_some_and(Selection::includes_worktree)
                            && !this.detail_loading
                            && (!only_changed
                                || worktree_changed
                                || !paths.is_empty()
                                || previous_oid.as_deref() != this.branch_oid())
                        {
                            let mut paths = paths;
                            if !only_changed || previous_oid.as_deref() != this.branch_oid() {
                                paths.extend(this.review.as_ref().into_iter().flat_map(|review| {
                                    review.detail.files.iter().map(|file| file.path.clone())
                                }));
                            }
                            this.refresh_review_paths(paths, window, cx);
                        }
                    }
                    Err(error) => this.history_error = Some(error.to_string()),
                }
                this.apply_repo_changes(window, cx);
                cx.notify();
            });
        });
        if !only_changed {
            cx.notify();
        }
    }

    fn update_history_ref_heights(&self, history: &History) {
        let Some(previous) = &self.history else {
            return;
        };
        if previous.refs.len() == history.refs.len()
            && previous
                .refs
                .keys()
                .all(|oid| history.refs.contains_key(oid))
        {
            return;
        }

        let top = self.history_scroll.logical_scroll_top();
        let count = self.history_scroll.item_count();
        // Item zero is the worktree. Change only loaded rows whose decoration affects height.
        for (ix, (commit, graph)) in self.commits.iter().zip(self.graph.iter()).enumerate() {
            let item = ix + 1;
            let oid = commit.oid.as_str();
            let before = graph.height(previous.refs.contains_key(oid));
            let after = graph.height(history.refs.contains_key(oid));
            if item < count && before != after {
                self.history_scroll
                    .splice_with_height_hints(item..item + 1, [after]);
                if top.item_ix == item {
                    self.history_scroll.scroll_to(ListOffset {
                        offset_in_item: top.offset_in_item.min(after),
                        ..top
                    });
                }
            }
        }
    }

    pub(super) fn refresh_worktree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.staging && !self.history_loading {
            self.refresh_history(true, None, window, cx);
        }
    }

    pub(super) fn repository_source_changed(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.invalidate_source_inlay_hints(&path, cx);
        self.schedule_snapshot_alignment(cx);
        self.editor.invalidate_source(path);
        App::notify(cx, self.review_pane.entity_id());
    }

    pub(super) fn repository_changed(
        &mut self,
        changes: git::watch::RepoChanges,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if changes.refs || changes.rescan {
            cx.emit(management::BranchRefsChanged);
            self.refresh_open_ref_worktrees(window, cx);
        }
        self.repo_changes.merge(changes);
        self.apply_repo_changes(window, cx);
    }

    fn apply_repo_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.staging
            || self.history_loading
            || self.detail_loading
            || self.repo_changes.is_empty()
            || self.loader.stats_loading
            || self.loader.patch_loading[1]
            || self.has_visible_patch_read(cx)
        {
            return;
        }
        let changes = std::mem::take(&mut self.repo_changes);
        if !changes.refs
            && !changes.index
            && !changes.rescan
            && self
                .selection
                .as_ref()
                .is_some_and(Selection::includes_worktree)
            && self
                .review
                .as_ref()
                .is_some_and(|review| review.detail.status.is_some())
        {
            self.refresh_review_paths(changes.paths.into_iter().collect(), window, cx);
        } else {
            self.refresh_history(true, Some(changes), window, cx);
        }
    }

    fn has_visible_patch_read(&self, cx: &App) -> bool {
        if self.snapshot.is_some()
            || self.conflict.file.is_some()
            || self.loader.viewport_reads.is_empty()
        {
            return false;
        }
        self.review.as_ref().is_some_and(|review| {
            review
                .active
                .is_some_and(|ix| self.loader.viewport_reads.contains(&ix))
                || self.diff.read(cx).visible_paths().any(|path| {
                    review
                        .by_path
                        .get(path.as_str())
                        .is_some_and(|ix| self.loader.viewport_reads.contains(ix))
                })
        })
    }

    fn branch_oid(&self) -> Option<&str> {
        self.history.as_ref()?.browsable_ref_oid(&self.branch)
    }

    fn foreign_branch(&self) -> bool {
        self.history.as_ref().is_some_and(|history| {
            self.branch != history.checkout.as_deref().unwrap_or("HEAD")
                && self.branch_oid().is_some()
        })
    }

    fn select_branch(&mut self, branch: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.branch == branch {
            return;
        }
        let worktree = self
            .selection
            .as_ref()
            .is_some_and(Selection::includes_worktree);
        self.selection = None;
        self.history_pick.clear();
        self.branch = branch;
        if let Some(history) = &self.history {
            self.ref_picker.remember(&self.branch);
            self.ref_picker.update(history, &self.branch, window, cx);
        }
        self.restore_history = None;
        self.history_before_search = None;
        self.reset_history_rows();
        self.load_commits(false, window, cx);
        if worktree || self.branch_oid().is_none() {
            self.load_review(Selection::Worktree(Mode::All), false, window, cx);
        } else if let Some(oid) = self.branch_oid().map(str::to_owned) {
            self.load_review(Selection::Commit(oid, None), false, window, cx);
        }
    }

    fn set_query(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.query == query || self.source_history.is_some() {
            return;
        }
        if query.is_empty() {
            let fallback = self.history_before_search.take();
            self.restore_history = match self.history_pick.finish_search() {
                Some(oid) => Some(HistoryRestore::Search {
                    viewport: HistoryViewport {
                        position: HistoryPosition {
                            oid: Some(oid.to_string()),
                            inset: 0.,
                        },
                        visible_rows: 1,
                    },
                    fallback,
                }),
                None => fallback.map(|viewport| HistoryRestore::Search {
                    viewport,
                    fallback: None,
                }),
            };
        } else {
            if self.query.is_empty() {
                self.history_before_search =
                    self.history_view_position()
                        .map(|position| HistoryViewport {
                            position,
                            visible_rows: self.history_scroll.visible_range().len(),
                        });
            }
            self.restore_history = None;
            self.clear_history_selection(window, cx);
        }
        self.query = query;
        self.reset_history_rows();
        self.load_commits(false, window, cx);
    }

    fn clear_history_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.history_pick.clear();
        match self.selection.clone() {
            Some(selection @ Selection::CommitRange { .. }) => {
                self.load_review(selection.without_commit_range(), false, window, cx);
            }
            Some(selection @ Selection::Compare { .. }) => {
                self.selection = Some(selection.without_commit_range());
            }
            _ => {}
        }
    }

    fn load_commits(&mut self, more: bool, window: &mut Window, cx: &mut Context<Self>) {
        if more && (self.commits_loading || !self.more) {
            return;
        }
        self.commits_task = Task::ready(());
        self.commits_loading = false;
        self.history_error = None;
        if !more {
            self.history_page_error = None;
            self.more = false;
        }
        let oid = self.branch_oid().map(str::to_owned);
        let source = self
            .source_history
            .as_ref()
            .map(|scope| (scope.request.clone(), scope.prepared.clone()));
        if oid.is_none() && source.is_none() {
            self.commits = Rc::default();
            self.graph = Rc::default();
            self.restore_history = None;
            App::notify(cx, self.history_pane.entity_id());
            return;
        };
        self.commits_loading = true;
        #[cfg(test)]
        {
            self.commits_requests += 1;
        }
        let query = self.query.clone();
        let backend = self.backend.clone();
        let offset = if more { self.commits.len() } else { 0 };
        let mut layout = if more {
            self.graph_layout.clone()
        } else {
            graph::Graph::default()
        };
        let task = cx.background_spawn(async move {
            let (page, paths, prepared) = if let Some((request, prepared)) = source {
                let prepared = match prepared {
                    Some(prepared) => prepared,
                    None => request.prepare(&backend)?,
                };
                let (commits, paths, more) = match &prepared.target {
                    Some(target) => {
                        let result = backend.source_history(target, offset)?;
                        let (commits, paths) = result
                            .commits
                            .into_iter()
                            .map(|row| (row.commit, row.path))
                            .unzip();
                        (commits, paths, result.more)
                    }
                    None => (Vec::new(), Vec::new(), false),
                };
                (git::CommitPage { commits, more }, paths, Some(prepared))
            } else {
                let oid = oid.as_deref().expect("unscoped history has a branch tip");
                (backend.commits(oid, &query, offset)?, Vec::new(), None)
            };
            let graph = layout.append(&page.commits, prepared.is_some() || !query.is_empty());
            let mut paths = paths.into_iter();
            let commits = page
                .commits
                .into_iter()
                .map(|commit| {
                    let mut row = CommitRow::from(commit);
                    row.source_path = paths.next();
                    row
                })
                .collect::<Vec<_>>();
            Ok::<_, anyhow::Error>((commits, page.more, graph, layout, prepared))
        });
        self.commits_task = cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            _ = this.update_in(cx, move |this, window, cx| {
                this.commits_loading = false;
                match result {
                    Ok((commits, has_more, graph, layout, prepared)) => {
                        if let Some(scope) = &mut this.source_history {
                            scope.prepared = prepared;
                            this.history_error = None;
                        }
                        this.history_page_error = None;
                        this.graph_layout = layout;
                        if !more {
                            this.commits = Rc::default();
                            this.graph = Rc::default();
                        }
                        Rc::make_mut(&mut this.commits).extend(commits);
                        Rc::make_mut(&mut this.graph).extend(graph);
                        this.more = has_more;
                        this.continue_history_restore(window, cx);
                    }
                    Err(error) if more => this.history_page_error = Some(error.to_string()),
                    Err(error) => this.history_error = Some(error.to_string()),
                }
                App::notify(cx, this.history_pane.entity_id());
            });
        });
        App::notify(cx, self.history_pane.entity_id());
    }

    fn load_visible_history_page(
        &mut self,
        count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.layout(self.available_width(window, cx)).show_history
            && self.history_page_error.is_none()
            && self.history_error.is_none()
            && self.commits.len() + usize::from(self.show_worktree_history_row()) == count
            && self.history_scroll.item_count() == count
        {
            self.load_commits(true, window, cx);
        }
    }

    pub(super) fn commit_draft(&self, cx: &App) -> SharedString {
        self.commit.amend.as_ref().map_or_else(
            || self.commit.message.read(cx).value(),
            |amend| amend.draft.clone(),
        )
    }

    pub(super) fn capture_panel_preferences(&self, panels: &mut crate::session::PanelPreferences) {
        panels.git_history = self.layout.show_history;
        panels.git_tree = self.layout.show_tree;
        panels.git_history_width = self.layout.history_width.into();
        panels.git_tree_width = self.layout.tree_width.into();
    }

    pub(super) fn set_project_gradient(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.project_gradient != enabled {
            self.project_gradient = enabled;
            App::notify(cx, self.history_pane.entity_id());
            App::notify(cx, self.review_pane.entity_id());
            cx.notify();
        }
    }

    fn set_history_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        self.layout.show_history = visible;
        if visible {
            self.layout.compact_pane = CompactPane::History;
        }
        cx.notify();
    }

    pub(super) fn vim_focused(&self, window: &Window, cx: &App) -> bool {
        self.focus.is_focused(window)
            || self.history_focus.is_focused(window)
            || self.vim.focus.is_focused(window)
            || self.vim_diff_accepts_leader(window, cx)
    }

    pub(super) fn vim_toggle_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.vim.focus.is_focused(window) {
            if let Some(focus) = self.vim.return_focus.take() {
                focus.focus(window, cx);
            } else {
                self.focus(window, cx);
            }
        } else if self.review.is_some() {
            self.focus_vim_file_tree(window, cx);
        }
    }

    pub(super) fn vim_focus_adjacent_pane(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let history = self.history_focus.is_focused(window);
        let tree = self.vim.focus.is_focused(window);
        let right = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.editor.as_ref())
            .or_else(|| {
                self.conflict
                    .file
                    .as_ref()
                    .and_then(|_| self.conflict.editor.as_ref())
            })
            .unwrap_or_else(|| self.editor.modified_state())
            .read(cx)
            .focus_handle(cx);
        let diff = self.diff.read(cx);
        let left = (self.snapshot.is_none()
            && self.conflict.file.is_none()
            && diff.mode() == DiffMode::Split
            && !diff.files().is_empty())
        .then(|| self.editor.original_state().read(cx).focus_handle(cx));
        let in_left = left.as_ref().is_some_and(|focus| focus.is_focused(window));
        let in_right = right.is_focused(window);
        let in_panel = self.focus.is_focused(window);
        match key {
            "h" if tree => right.focus(window, cx),
            "h" if in_right && let Some(left) = &left => left.focus(window, cx),
            "h" if in_left || in_right || in_panel => self.vim_history(window, cx),
            "l" if history => left.as_ref().unwrap_or(&right).focus(window, cx),
            "l" if in_left => right.focus(window, cx),
            "l" if (in_right || in_panel) && self.vim_has_tree() => {
                self.focus_vim_file_tree(window, cx)
            }
            _ => return false,
        }
        true
    }

    pub(super) fn vim_focus_from_right(
        &mut self,
        available_width: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.layout(available_width).show_tree {
            self.focus_vim_file_tree(window, cx);
        } else {
            self.focus(window, cx);
        }
    }

    pub(super) fn vim_resize_pane(
        &mut self,
        delta: Pixels,
        available_width: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.vim_focused(window, cx) {
            return false;
        }
        let width = available_width;
        let layout = self.layout(width);
        let edge = if self.history_focus.is_focused(window) {
            HandleEdge::Trailing
        } else if self.vim.focus.is_focused(window) {
            HandleEdge::Leading
        } else if !layout.show_tree || (layout.show_history && delta < px(0.)) {
            HandleEdge::Trailing
        } else {
            HandleEdge::Leading
        };
        let pane_width = match edge {
            HandleEdge::Trailing if layout.show_history => layout.history + delta,
            HandleEdge::Leading if layout.show_tree => layout.tree - delta,
            _ => return false,
        };
        self.set_side_pane_width(edge, pane_width, width, cx);
        true
    }

    pub(super) fn vim_has_tree(&self) -> bool {
        self.review.is_some()
    }

    pub(super) fn vim_has_worktree_changes(&self) -> bool {
        self.history
            .as_ref()
            .is_none_or(|history| !history.changes.is_empty())
    }

    pub(super) fn vim_worktree(
        &mut self,
        diff: bool,
        path: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selection = Selection::Worktree(Mode::All);
        if self.selection.as_ref() == Some(&selection)
            && let Some(review) = &self.review
            && review.is_uncommitted()
        {
            if diff
                && let Some(index) = path
                    .as_ref()
                    .and_then(|path| review.by_path.get(path))
                    .copied()
                    .or(review.active)
                    .or_else(|| (!review.detail.files.is_empty()).then_some(0))
            {
                self.reveal_file(index, true, window, cx);
            }
        } else {
            let position = path.filter(|_| diff).map(|path| DiffPosition {
                path,
                line: None,
                inset: 0.,
                horizontal: 0.,
            });
            self.load_review_at(selection, false, position, false, window, cx);
        }
        if diff {
            self.editor.focus(window, cx);
        } else {
            self.set_tree_visible(true, cx);
            self.vim.focus.focus(window, cx);
        }
    }

    pub(super) fn vim_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_history_visible(true, cx);
        self.history_focus.focus(window, cx);
    }

    #[cfg(test)]
    pub(in crate::workspace) fn projected_tab_settings(
        &self,
        cx: &App,
    ) -> gpui_component::input::TabSize {
        self.editor.modified_state().read(cx).tab_settings()
    }

    #[cfg(test)]
    pub(in crate::workspace) fn review_ready(&self) -> bool {
        self.review.is_some() && !self.detail_loading
    }

    #[cfg(test)]
    pub(in crate::workspace) fn has_active_file(&self, cx: &App) -> bool {
        self.active_file(cx).is_some()
    }

    #[cfg(test)]
    pub(in crate::workspace) fn active_diff_paths(&self, cx: &App) -> Vec<String> {
        self.diff
            .read(cx)
            .files()
            .iter()
            .map(|file| file.path().to_string())
            .collect()
    }

    #[cfg(test)]
    pub(in crate::workspace) fn toggle_single_file_for_test(&mut self, cx: &mut Context<Self>) {
        self.toggle_single_file(cx);
    }

    #[cfg(test)]
    pub(in crate::workspace) fn focus_vim_tree_for_test(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_vim_file_tree(window, cx);
    }

    pub(super) fn vim_key(
        &mut self,
        event: &KeyDownEvent,
        key: Option<char>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let control = event.keystroke.modifiers
            == (Modifiers {
                control: true,
                ..Default::default()
            });
        if self.vim.focus.is_focused(window) {
            if control && matches!(event.keystroke.key.as_str(), "d" | "u") {
                self.vim.g_prefix = false;
                let step = self.vim_tree_half_page();
                return self.vim_move_tree_rows(
                    if event.keystroke.key == "d" {
                        step as isize
                    } else {
                        -(step as isize)
                    },
                    window,
                    cx,
                );
            }
            if key == Some('g') {
                if std::mem::take(&mut self.vim.g_prefix) {
                    return self.vim_move_tree_edge(false, window, cx);
                }
                self.vim.g_prefix = true;
                return true;
            }
            self.vim.g_prefix = false;
            if key == Some('G') {
                return self.vim_move_tree_edge(true, window, cx);
            }
            return key.is_some_and(|key| self.vim_move_tree(key, window, cx));
        }
        if self.history_focus.is_focused(window) {
            if control && matches!(event.keystroke.key.as_str(), "d" | "u") {
                self.vim.g_prefix = false;
                let down = event.keystroke.key == "d";
                let target = if down {
                    self.commits.last().map(|row| row.oid.clone())
                } else {
                    self.commits.first().map(|row| row.oid.clone())
                };
                let cur_ix = self
                    .selection
                    .as_ref()
                    .and_then(Selection::target_commit)
                    .and_then(|oid| self.commits.iter().position(|row| row.oid.as_str() == oid));
                let step = 8usize;
                let next_ix = match (cur_ix, down) {
                    (Some(i), true) => (i + step).min(self.commits.len().saturating_sub(1)),
                    (Some(i), false) => i.saturating_sub(step),
                    (None, true) => step.min(self.commits.len().saturating_sub(1)),
                    (None, false) => 0,
                };
                if let Some(oid) = self
                    .commits
                    .get(next_ix)
                    .map(|row| row.oid.clone())
                    .or(target)
                {
                    self.pick_commit(&oid, Modifiers::none(), false, window, cx);
                    self.vim_history(window, cx);
                }
                return true;
            }
            if key == Some('g') {
                if std::mem::take(&mut self.vim.g_prefix) {
                    if self.show_worktree_history_row() {
                        self.select_worktree(window, cx);
                    } else if let Some(oid) = self.commits.first().map(|row| row.oid.clone()) {
                        self.pick_commit(&oid, Modifiers::none(), false, window, cx);
                    }
                    self.vim_history(window, cx);
                } else {
                    self.vim.g_prefix = true;
                }
                return true;
            }
            self.vim.g_prefix = false;
            match key {
                Some('G') => {
                    if let Some(oid) = self.commits.last().map(|row| row.oid.clone()) {
                        self.pick_commit(&oid, Modifiers::none(), false, window, cx);
                        self.vim_history(window, cx);
                    }
                }
                Some('k')
                    if self.show_worktree_history_row()
                        && self.selection.as_ref().and_then(Selection::target_commit)
                            == self.commits.first().map(|row| row.oid.as_str()) =>
                {
                    self.select_worktree(window, cx);
                    self.vim_history(window, cx);
                }
                Some('j' | 'k') => {
                    let mut event = event.clone();
                    event.keystroke.key = if key == Some('j') { "down" } else { "up" }.into();
                    self.history_key_down(&event, window, cx);
                    self.vim_history(window, cx);
                }
                _ => return false,
            }
            return true;
        }
        false
    }

    fn set_tree_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        self.layout.show_tree = visible;
        if visible {
            self.layout.compact_pane = CompactPane::Tree;
        }
        cx.notify();
    }

    fn show_worktree_history_row(&self) -> bool {
        self.history.is_some() && self.source_history.is_none()
    }

    fn history_view_position(&self) -> Option<HistoryPosition> {
        if self.source_history.is_some() {
            return None;
        }
        if let Some(restore) = &self.restore_history {
            return Some(restore.position().clone());
        }
        self.history.as_ref()?;
        let top = self.history_scroll.logical_scroll_top();
        let oid = if top.item_ix == 0 {
            None
        } else {
            Some(self.commits.get(top.item_ix - 1)?.oid.to_string())
        };
        Some(HistoryPosition {
            oid,
            inset: top.offset_in_item.into(),
        })
    }

    pub(super) fn session(&self, cx: &App) -> Option<GitSession> {
        self.history.as_ref()?;
        let selection = self.selection.clone();
        let diff = self
            .loading_session_diff
            .clone()
            .or_else(|| self.pending_review_anchor.as_ref().map(diff_position))
            .or_else(|| {
                self.diff
                    .read(cx)
                    .viewport_anchor()
                    .as_ref()
                    .map(diff_position)
            });
        Some(GitSession {
            reference: self.branch.clone(),
            recent_branches: self.ref_picker.recent.clone(),
            query: self.query.clone(),
            diff: diff.filter(|_| !matches!(selection, Some(Selection::CommitRange { .. }))),
            selection: selection.map(Selection::without_commit_range),
            history: self.history_view_position(),
            worktree_directories: self.worktree_directories.clone(),
            worktree_collapsed_files: self
                .review
                .as_ref()
                .filter(|review| review.is_uncommitted())
                .map_or(&self.worktree_collapsed_files, |review| &review.collapsed)
                .clone(),
        })
    }

    fn history_position(&self, saved: &HistoryPosition) -> Option<ListOffset> {
        let item_ix = match &saved.oid {
            Some(oid) => {
                self.commits
                    .iter()
                    .position(|row| row.oid.as_str() == oid)?
                    + usize::from(self.show_worktree_history_row())
            }
            None => 0,
        };
        Some(ListOffset {
            item_ix,
            offset_in_item: px(saved.inset),
        })
    }

    fn ready_history_restore(&self) -> Option<ListOffset> {
        let restore = self.restore_history.as_ref()?;
        let position = self.history_position(restore.position())?;
        if let HistoryRestore::Search { viewport, .. } = restore
            && self.more
        {
            // Keep the list from clamping the saved viewport to the end of a page.
            let item_count = self.commits.len() + usize::from(self.show_worktree_history_row());
            if item_count - position.item_ix < viewport.visible_rows {
                return None;
            }
            // Batch actions need every selected commit, even those beyond the viewport.
            if self.history_pick.rows.as_ref().is_some_and(|rows| {
                self.commits
                    .iter()
                    .filter(|row| rows.contains(&row.oid))
                    .count()
                    < rows.len()
            }) {
                return None;
            }
        }
        Some(position)
    }

    fn continue_history_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        const RESTORE_PAGE_LIMIT: usize = 30;
        if self.ready_history_restore().is_some() {
            return;
        }
        match &mut self.restore_history {
            Some(HistoryRestore::Session { pages, .. })
                if self.more && *pages < RESTORE_PAGE_LIMIT =>
            {
                *pages += 1;
                self.load_commits(true, window, cx);
            }
            Some(HistoryRestore::Search { .. }) if self.more => {
                self.load_commits(true, window, cx);
            }
            Some(HistoryRestore::Search { fallback, .. }) => {
                self.restore_history = fallback
                    .take()
                    .filter(|viewport| self.history_position(&viewport.position).is_some())
                    .map(|viewport| HistoryRestore::Search {
                        viewport,
                        fallback: None,
                    });
            }
            _ => self.restore_history = None,
        }
    }

    fn history_panel(
        &mut self,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
        width: Pixels,
        corner: Pixels,
    ) -> impl IntoElement {
        let geometry = (width, window.text_style().font(), window.rem_size());
        if self.history_geometry.as_ref() != Some(&geometry) {
            // Keep estimated heights and the current item anchor while wrapped rows are remeasured.
            self.history_scroll.remeasure();
            self.history_geometry = Some(geometry);
        }
        let position = self.ready_history_restore();
        let history = self.history.as_ref();
        let commits = self.commits.clone();
        let graph = self.graph.clone();
        let refs = history
            .map(|history| history.refs.clone())
            .unwrap_or_default();
        let target = self
            .selection
            .as_ref()
            .map(|selection| selection.target_commit().map(str::to_owned));
        let picked = self.history_pick.rows.clone();
        let selected_count = picked.as_ref().map_or(0, |rows| rows.len());
        let comparison_target = target.as_ref().map(|target| {
            target.as_deref().map_or_else(
                || t!("git.current_worktree").into_owned(),
                |oid| git::short(oid).to_owned(),
            )
        });
        let weak = cx.weak_entity();
        let show_worktree = self.show_worktree_history_row();
        let scoped = self.source_history.is_some();
        let count = commits.len() + usize::from(show_worktree);
        let page_available = self.more
            && !self.commits_loading
            && self.history_page_error.is_none()
            && self.history_error.is_none();
        let old_count = self.history_scroll.item_count();
        let old_count = if count < old_count {
            self.history_scroll.reset(0);
            0
        } else {
            old_count
        };
        if count > old_count {
            self.history_scroll.splice_with_height_hints(
                old_count..old_count,
                (old_count..count).map(|ix| {
                    if show_worktree && ix == 0 {
                        px(54.)
                    } else {
                        let ix = ix - usize::from(show_worktree);
                        graph[ix].height(refs.contains_key(commits[ix].oid.as_str()))
                    }
                }),
            );
        }
        if let Some(position) = position {
            self.history_scroll.scroll_to(position);
            self.restore_history = None;
        }
        let foreign = self.foreign_branch();
        let worktree_title: SharedString = if foreign {
            t!(
                "git.compare_to_worktree",
                branch = branch_name(&self.branch)
            )
            .into()
        } else {
            t!("git.uncommitted").into()
        };
        let worktree_count = history
            .filter(|_| !foreign)
            .map(|history| (history.changes.len(), self.worktree_counts));
        let base = if foreign {
            self.branch_oid()
        } else {
            history.and_then(|history| history.head.as_deref())
        };
        let connected = self.query.is_empty()
            && commits
                .first()
                .is_some_and(|commit| Some(commit.oid.as_str()) == base);
        let mode = cx.theme().mode;
        let main = graph::main_color(mode);
        let selected_color = colors.elevated.blend(main.opacity(0.09));
        let now = git_time::unix_now();
        let locale = rust_i18n::locale();
        let list = list(self.history_scroll.clone(), move |index, window, cx| {
            let title_y = Rc::new(std::cell::Cell::new(px(0.)));
            if show_worktree && index == 0 {
                let view = weak.clone();
                let selected = matches!(target, Some(None));
                return v_flex()
                    .id("git-worktree-row")
                    .relative()
                    .min_h(px(54.))
                    .w_full()
                    .justify_center()
                    .pl(history_rows::LEFT_INSET + graph::WORKTREE_WIDTH + history_rows::GRAPH_GAP)
                    .pr(history_rows::right_inset())
                    .py(px(5.))
                    .cursor_pointer()
                    .aria_selected(selected)
                    .when(selected, |row| row.bg(selected_color))
                    .when(!selected, |row| row.hover(|style| style.bg(colors.hover)))
                    .map(|row| {
                        let title = worktree_title.clone();
                        history_preview::attach(row, title_y.clone(), colors, move || {
                            history_preview::PreviewContent::worktree(title.clone(), worktree_count)
                        })
                    })
                    .on_click(move |_, window, cx| {
                        _ = view.update(cx, |this, cx| {
                            this.history_focus.focus(window, cx);
                            this.select_worktree(window, cx);
                        });
                    })
                    .child(
                        graph::worktree(connected, mode)
                            .absolute()
                            .left(history_rows::LEFT_INSET)
                            .top_0()
                            .bottom_0(),
                    )
                    .child(history_rows::worktree_content(
                        worktree_title.clone(),
                        worktree_count,
                        colors,
                        main,
                        cx,
                        title_y,
                    ))
                    .into_any_element();
            }
            let ix = index - usize::from(show_worktree);
            let commit = &commits[ix];
            let selected = picked.as_ref().map_or_else(
                || {
                    target.as_ref().and_then(|target| target.as_deref())
                        == Some(commit.oid.as_str())
                },
                |rows| rows.contains(&commit.oid),
            );
            let oid = commit.oid.clone();
            let view = weak.clone();
            let menu_view = weak.clone();
            let left = history_rows::LEFT_INSET + graph[ix].width() + history_rows::GRAPH_GAP;
            let content_width = (width - px(1.) - left - history_rows::right_inset()).max(px(0.));
            let lane_color = graph[ix].color(mode);
            v_flex()
                .id(commit.oid.clone())
                .relative()
                .min_h(graph[ix].height(refs.contains_key(commit.oid.as_str())))
                .w_full()
                .justify_center()
                .pl(left)
                .pr(history_rows::right_inset())
                .py(px(5.))
                .cursor_pointer()
                .aria_selected(selected)
                .when(selected, |row| row.bg(selected_color))
                .when(!selected, |row| row.hover(|style| style.bg(colors.hover)))
                .map(|row| {
                    let commit = commit.clone();
                    let refs = refs.clone();
                    history_preview::attach(row, title_y.clone(), colors, move || {
                        history_preview::PreviewContent::commit(&commit, &refs, lane_color)
                    })
                })
                .on_click(move |event: &ClickEvent, window, cx| {
                    _ = view.update(cx, |this, cx| {
                        this.history_focus.focus(window, cx);
                        this.pick_commit(&oid, event.modifiers(), true, window, cx);
                    });
                })
                .child(
                    graph::graph(graph.clone(), ix, mode)
                        .absolute()
                        .left(history_rows::LEFT_INSET)
                        .top_0()
                        .bottom_0(),
                )
                .child(history_rows::commit_content(
                    commit,
                    commit.time_labels(now, &locale),
                    &refs,
                    content_width,
                    lane_color,
                    colors,
                    window,
                    cx,
                    title_y,
                ))
                .map(|row| {
                    let commit = commit.clone();
                    let comparison_target = comparison_target.clone();
                    row.context_menu(move |menu, window, cx| {
                        let copy_menu = commit.copy_menu(menu_view.clone(), window, cx);
                        let copy_item = move || {
                            PopupMenuItem::submenu(t!("git.copy_commit"), copy_menu.clone())
                                .icon(IconName::Copy)
                        };
                        if scoped {
                            let mut menu = menu.item(copy_item());
                            if let Ok((primary_branch, more_branch, patch_menu)) = menu_view
                                .read_with(cx, |panel, cx| {
                                    (
                                        panel.commit_branch_items(&commit, &menu_view, cx),
                                        panel.commit_more_branch_items(&commit, &menu_view, cx),
                                        panel.commit_patch_items(&commit, &menu_view),
                                    )
                                })
                            {
                                menu = append_commit_branch_menus(
                                    menu,
                                    primary_branch,
                                    more_branch,
                                    window,
                                    cx,
                                );
                                menu = append_commit_patch_submenu(menu, patch_menu, window, cx);
                            }
                            return menu;
                        }
                        let base = commit.oid.clone();
                        let subject = commit.subject.clone();
                        let merge = commit.merge;
                        let menu_view = menu_view.clone();
                        let comparison_target = comparison_target.clone();
                        let cherry_pick_base = base.clone();
                        let cherry_pick_view = menu_view.clone();
                        let menu_commit = commit.clone();
                        let build =
                            move |mut menu: PopupMenu,
                                  cherry_pick: Option<PopupMenuItem>,
                                  window: &mut Window,
                                  cx: &mut Context<PopupMenu>| {
                                if let Some(target) = comparison_target.clone() {
                                    let view = menu_view.clone();
                                    let base = base.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(t!("git.compare_with", target = target))
                                            .icon(IconName::GitCompareArrows)
                                            .on_click(move |_, window, cx| {
                                                _ = view.update(cx, |this, cx| {
                                                    this.compare_with_base(&base, window, cx)
                                                });
                                            }),
                                    );
                                }
                                if let Ok((mark, primary_branch, more_branch, patch_menu, items)) =
                                    menu_view.read_with(cx, |panel, cx| {
                                        (
                                            panel.mark_commits_item(&base),
                                            panel.commit_branch_items(&menu_commit, &menu_view, cx),
                                            panel.commit_more_branch_items(
                                                &menu_commit,
                                                &menu_view,
                                                cx,
                                            ),
                                            panel.commit_patch_items(&menu_commit, &menu_view),
                                            panel.history_commands(
                                                &base, &subject, merge, &menu_view, cx,
                                            ),
                                        )
                                    })
                                {
                                    menu = menu.item(copy_item()).item(mark);
                                    menu = append_commit_branch_menus(
                                        menu,
                                        primary_branch,
                                        more_branch,
                                        window,
                                        cx,
                                    );
                                    menu =
                                        append_commit_patch_submenu(menu, patch_menu, window, cx);
                                    if !items.is_empty() {
                                        menu = items
                                            .into_iter()
                                            .fold(menu.separator(), PopupMenu::item);
                                    }
                                } else {
                                    menu = menu.item(copy_item());
                                }
                                if let Some(item) = cherry_pick {
                                    menu = menu.separator().item(item);
                                }
                                menu
                            };
                        let menu = build(menu, None, window, cx);
                        if let Ok(Some((backend, expected))) =
                            cherry_pick_view.read_with(cx, |panel, _| {
                                let selection = panel.cherry_pick_selection(&commit.oid)?;
                                Some((panel.backend.clone(), selection))
                            })
                        {
                            let (tip, targets) = expected.clone();
                            let task = cx.background_spawn(async move {
                                backend.can_cherry_pick(&tip, &targets).unwrap_or(false)
                            });
                            cx.spawn_in(window, async move |menu, cx| {
                                if task.await {
                                    _ = menu.update_in(cx, |menu, window, cx| {
                                        if let Ok(Some(item)) =
                                            cherry_pick_view.read_with(cx, |panel, cx| {
                                                panel.cherry_pick_item(
                                                    &cherry_pick_base,
                                                    &expected,
                                                    &cherry_pick_view,
                                                    cx,
                                                )
                                            })
                                        {
                                            menu.rebuild(window, cx, |menu, window, cx| {
                                                build(menu, Some(item), window, cx)
                                            });
                                        }
                                    });
                                }
                            })
                            .detach();
                        }
                        menu
                    })
                    .into_any_element()
                })
        })
        .size_full();
        let show_stashes = !scoped && self.history_mode == HistoryViewMode::Stashes;
        let show_reflog = !scoped && self.history_mode == HistoryViewMode::Reflog;
        let show_commits = !show_stashes && !show_reflog;
        let title_control = if selected_count > 1 {
            div()
                .flex_1()
                .font_semibold()
                .text_size(pane_title_size(cx))
                .debug_selector(|| "git-history-selected-count".into())
                .child(t!("git.history_edit_selected", count = selected_count))
                .into_any_element()
        } else if scoped {
            div()
                .flex_1()
                .font_semibold()
                .text_size(pane_title_size(cx))
                .child(t!("git.history"))
                .into_any_element()
        } else {
            let mode = self.history_mode;
            let stash_count = self.stash.entries.len();
            let weak = cx.weak_entity();
            let mode_label = match mode {
                HistoryViewMode::Commits => t!("git.history"),
                HistoryViewMode::Stashes => t!("git.stashes"),
                HistoryViewMode::Reflog => t!("git.reflog"),
            };
            let trigger = quiet_button("git-history-mode-trigger")
                .debug_selector(|| "git-history-mode-trigger".into())
                .h(px(24.))
                .px_1()
                .ml(px(-4.))
                .rounded(px(4.))
                .group("history-mode-caret")
                .custom(
                    ButtonCustomVariant::new(cx)
                        .foreground(colors.ink)
                        .hover(colors.hover)
                        .active(colors.soft),
                )
                .tooltip(t!("git.history_mode_tooltip"))
                .accessibility_label(t!("git.history_mode_tooltip"))
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .font_semibold()
                                .text_size(pane_title_size(cx))
                                .text_color(colors.ink)
                                .child(mode_label),
                        )
                        .when(mode == HistoryViewMode::Stashes && stash_count > 0, |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .px_1()
                                    .rounded(px(4.))
                                    .bg(colors.soft)
                                    .text_size(GIT_BADGE_SIZE)
                                    .text_color(colors.muted)
                                    .child(stash_count.to_string()),
                            )
                        })
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_color(colors.muted.opacity(0.42))
                                .group_hover("history-mode-caret", |style| {
                                    style.text_color(colors.ink)
                                })
                                .child(Icon::new(IconName::ChevronDown).with_size(px(12.))),
                        ),
                )
                .dropdown_menu(move |menu, _, _| {
                    let commits_view = weak.clone();
                    let stashes_view = weak.clone();
                    let reflog_view = weak.clone();
                    let stash_label = if stash_count > 0 {
                        format!("{} ({stash_count})", t!("git.stashes"))
                    } else {
                        t!("git.stashes").into_owned()
                    };
                    menu.min_w(px(164.))
                        .check_side(gpui_component::Side::Right)
                        .item_with_check(
                            PopupMenuItem::new(t!("git.history"))
                                .icon(IconName::GitCommitHorizontal)
                                .on_click(move |_, _, cx| {
                                    _ = commits_view.update(cx, |this, cx| {
                                        this.set_history_mode(HistoryViewMode::Commits, None, cx);
                                    });
                                }),
                            mode == HistoryViewMode::Commits,
                        )
                        .item_with_check(
                            PopupMenuItem::new(stash_label)
                                .icon(IconName::Archive)
                                .on_click(move |_, window, cx| {
                                    _ = stashes_view.update(cx, |this, cx| {
                                        this.set_history_mode(
                                            HistoryViewMode::Stashes,
                                            Some(window),
                                            cx,
                                        );
                                    });
                                }),
                            mode == HistoryViewMode::Stashes,
                        )
                        .item_with_check(
                            PopupMenuItem::new(t!("git.reflog"))
                                .icon(IconName::RotateCcwClock)
                                .on_click(move |_, window, cx| {
                                    _ = reflog_view.update(cx, |this, cx| {
                                        this.set_history_mode(
                                            HistoryViewMode::Reflog,
                                            Some(window),
                                            cx,
                                        );
                                    });
                                }),
                            mode == HistoryViewMode::Reflog,
                        )
                });
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .child(trigger)
                .into_any_element()
        };
        v_flex()
            .id("git-history")
            .relative()
            .w(width)
            .h_full()
            .flex_shrink_0()
            .child(
                v_flex()
                    .flex_shrink_0()
                    .px_3()
                    .pb_2()
                    .gap_2()
                    .child(
                        h_flex()
                            .debug_selector(|| "git-history-toolbar".into())
                            .h(GIT_TOOLBAR_HEIGHT)
                            .flex_shrink_0()
                            .gap_1()
                            .child(title_control)
                            .child(
                                icon_control(
                                    "git-refresh",
                                    IconName::RefreshCw,
                                    t!("git.refresh"),
                                    false,
                                )
                                .disabled(self.staging)
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.refresh(window, cx)),
                                ),
                            )
                            .child(self.remote_control("git-remote-menu", cx)),
                    )
                    .when(
                        !self.subrepos.is_empty() && (scoped || !show_commits),
                        |pane| pane.child(self.render_repo_picker_only(window, cx, colors)),
                    )
                    .when_some(self.source_history.as_ref(), |pane, scope| {
                        pane.child(self.source_history_header(scope, colors, cx))
                    })
                    .when(!scoped && show_commits, |pane| {
                        pane.child(self.render_ref_picker(window, cx, colors))
                            .child(div().debug_selector(|| "git-commit-search".into()).child(
                                search_input(&self.commit.input, "git-commit-search", window, cx),
                            ))
                    }),
            )
            .when(show_stashes, |panel| {
                panel.child(self.render_stash_pane_body(colors, window, cx))
            })
            .when(show_reflog, |panel| {
                panel.child(self.render_reflog_pane_body(colors, window, cx))
            })
            .when_some(
                show_commits.then_some(self.history_error.clone()).flatten(),
                |panel, error| panel.child(message(error, colors.warning)),
            )
            .when(show_commits && count > 0, |panel| {
                let history_scroll = self.history_scroll.clone();
                panel.child(
                    div()
                        .relative()
                        .track_focus(&self.history_focus)
                        .tab_stop(true)
                        .key_context("GitHistory")
                        .on_key_down(cx.listener(Self::history_key_down))
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .when(self.commits.is_empty(), |panel| {
                            panel.flex_none().h(px(54.))
                        })
                        .child(
                            div()
                                .relative()
                                .size_full()
                                .when(corner == px(0.) && colors.bg.is_opaque(), |viewport| {
                                    let scroll = history_scroll.clone();
                                    viewport
                                        .partial_scroll(move |_| scroll.painted_scroll_offset())
                                        .child(super::scroll_viewport_background(colors.bg))
                                })
                                .child(list),
                        )
                        .when(page_available, |viewport| {
                            let scroll = self.history_scroll.clone();
                            let panel = cx.weak_entity();
                            viewport
                                .child(
                                    canvas(
                                        move |_, window, cx| {
                                            let offset = scroll.logical_scroll_top();
                                            if (offset.item_ix != 0
                                                || offset.offset_in_item > px(0.))
                                                && count.saturating_sub(scroll.visible_range().end)
                                                    <= HISTORY_PAGE_THRESHOLD
                                            {
                                                let panel = panel.clone();
                                                window.defer(cx, move |window, cx| {
                                                    _ = panel.update(cx, |this, cx| {
                                                        this.load_visible_history_page(
                                                            count, window, cx,
                                                        );
                                                    });
                                                });
                                            }
                                        },
                                        |_, (), _, _| {},
                                    )
                                    .absolute()
                                    .size_0(),
                                )
                                .on_scroll(cx.listener(
                                    move |this, event: &ScrollEvent, window, cx| {
                                        // A tall viewport can fit the entire page before it can scroll.
                                        if event.delta.content_delta().y < px(0.)
                                            && this.history_scroll.max_offset_for_scrollbar().y
                                                == px(0.)
                                        {
                                            this.load_visible_history_page(count, window, cx);
                                        }
                                    },
                                ))
                        })
                        .child(
                            div().absolute().inset_0().child(
                                super::pane_scrollbar(&self.history_scroll)
                                    .id("git-history-scroll")
                                    .viewport_from_layout(),
                            ),
                        ),
                )
            })
            .when(
                show_commits && self.commits.is_empty() && self.history_error.is_none(),
                |panel| {
                    panel.child(message(
                        if self.history.is_none() && self.history_loading || self.commits_loading {
                            t!("git.loading_commits")
                        } else if scoped {
                            self.source_history_empty()
                        } else if !self.query.is_empty() {
                            t!("git.no_matching_commits")
                        } else {
                            t!("git.empty_branch")
                        },
                        colors.muted,
                    ))
                },
            )
            .when(
                show_commits
                    && self.commits_loading
                    && self.more
                    && self.history_page_error.is_none(),
                |panel| {
                    panel.child(
                        div()
                            .absolute()
                            .bottom_0()
                            .left_2()
                            .right_4()
                            .bg(colors.elevated)
                            .child(message(t!("git.loading_commits"), colors.muted)),
                    )
                },
            )
            .when_some(
                show_commits
                    .then_some(self.history_page_error.clone())
                    .flatten(),
                |panel, error| {
                    panel.child(
                        h_flex()
                            .gap_1()
                            .p_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(message(error, colors.warning)),
                            )
                            .child(
                                quiet_button("git-retry-history-page")
                                    .small()
                                    .label(t!("common.retry"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.load_commits(true, window, cx);
                                    })),
                            ),
                    )
                },
            )
            .child(panel_resize(
                "git-resize-history",
                HandleEdge::Trailing,
                GIT_TOOLBAR_HEIGHT,
            ))
            .when(corner > px(0.), |pane| {
                pane.child(project_gradient::pane_divider(
                    corner,
                    colors.border,
                    cx.theme().mode,
                ))
            })
            .when(corner == px(0.), |pane| {
                pane.child(pane_edge(
                    HandleEdge::Trailing,
                    GIT_TOOLBAR_HEIGHT,
                    cx.theme().mode,
                ))
            })
    }

    fn set_history_mode(
        &mut self,
        mode: HistoryViewMode,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if self.history_mode == mode {
            return;
        }
        self.history_mode = mode;
        if let Some(window) = window {
            match mode {
                HistoryViewMode::Commits => {}
                HistoryViewMode::Stashes => self.refresh_stashes(window, cx),
                HistoryViewMode::Reflog => self.refresh_reflog(false, window, cx),
            }
        }
        App::notify(cx, self.history_pane.entity_id());
        cx.notify();
    }

    fn commit_patch_items(
        &self,
        commit: &CommitRow,
        owner: &WeakEntity<Self>,
    ) -> Option<Vec<PopupMenuItem>> {
        if !self.backend.supports_reflog_and_history_tools() {
            return None;
        }
        let picked = self
            .history_pick
            .rows
            .as_deref()
            .filter(|rows| rows.contains(&commit.oid));
        let patch_target = if let Some(rows) = picked.filter(|rows| rows.len() > 1) {
            self.consecutive_commit_range(rows).map(|range| {
                (
                    git::PatchSource::CommitRange {
                        base: range.base,
                        newest: range.target.clone(),
                    },
                    format!(
                        "{}-{}.patch",
                        git::short(&range.oldest),
                        git::short(&range.target)
                    ),
                )
            })
        } else {
            Some((
                git::PatchSource::Commit(commit.oid.to_string()),
                format!("{}.patch", commit.short),
            ))
        };
        let Some((source, suggested_name)) = patch_target else {
            return Some(Vec::new());
        };
        let copy_owner = owner.clone();
        let copy_source = source.clone();
        let export_owner = owner.clone();
        Some(vec![
            PopupMenuItem::new(t!("git.copy_patch"))
                .icon(IconName::Copy)
                .on_click(move |_, window, cx| {
                    _ = copy_owner.update(cx, |panel, cx| {
                        panel.copy_patch(copy_source.clone(), window, cx);
                    });
                }),
            PopupMenuItem::new(t!("git.export_patch_file"))
                .icon(IconName::Download)
                .on_click(move |_, window, cx| {
                    _ = export_owner.update(cx, |panel, cx| {
                        panel.export_patch_file(source.clone(), suggested_name.clone(), window, cx);
                    });
                }),
        ])
    }

    fn commit_branch_items(
        &self,
        commit: &CommitRow,
        owner: &WeakEntity<Self>,
        cx: &App,
    ) -> Vec<PopupMenuItem> {
        if self
            .history_pick
            .rows
            .as_ref()
            .is_some_and(|rows| rows.len() > 1 && rows.contains(&commit.oid))
        {
            return Vec::new();
        }
        let busy = self.writes_busy(cx);
        let create = management::create_action_color(cx.theme().mode);
        let start = management::StartPoint::Commit {
            oid: commit.oid.to_string(),
            short: commit.short.to_string(),
            subject: commit.subject.to_string(),
        };
        let branch_owner = owner.clone();
        vec![
            PopupMenuItem::new(t!("git.branch_create_from"))
                .icon(management::menu_icon(IconName::Plus, Some(create), !busy))
                .disabled(busy)
                .on_click(move |_, window, cx| {
                    _ = branch_owner.update(cx, |panel, cx| {
                        panel.open_branch_form(start.clone(), false, String::new(), window, cx);
                    });
                }),
        ]
    }

    fn commit_more_branch_items(
        &self,
        commit: &CommitRow,
        owner: &WeakEntity<Self>,
        cx: &App,
    ) -> Vec<PopupMenuItem> {
        if self
            .history_pick
            .rows
            .as_ref()
            .is_some_and(|rows| rows.len() > 1 && rows.contains(&commit.oid))
        {
            return Vec::new();
        }
        let busy = self.writes_busy(cx);
        let create = management::create_action_color(cx.theme().mode);
        let start = management::StartPoint::Commit {
            oid: commit.oid.to_string(),
            short: commit.short.to_string(),
            subject: commit.subject.to_string(),
        };
        let tree_owner = owner.clone();
        let move_owner = owner.clone();
        let move_oid = commit.oid.to_string();
        let move_short = commit.short.to_string();
        let move_subject = commit.subject.to_string();
        let push_owner = owner.clone();
        let push_oid = commit.oid.to_string();
        let push_subject = commit.subject.to_string();
        let tag_owner = owner.clone();
        let tag_oid = commit.oid.to_string();
        let tag_short = commit.short.to_string();
        let tag_subject = commit.subject.to_string();
        let can_tag = !busy && self.backend.supports_tags_and_stash();
        vec![
            PopupMenuItem::new(t!("git.new_worktree_menu"))
                .icon(management::menu_icon(
                    IconName::FolderGit2,
                    Some(create),
                    !busy,
                ))
                .disabled(busy)
                .on_click(move |_, window, cx| {
                    _ = tree_owner.update(cx, |panel, cx| {
                        panel.open_worktree_form(start.clone(), window, cx);
                    });
                }),
            PopupMenuItem::new(t!("git.create_tag_menu"))
                .icon(management::menu_icon(IconName::Tag, Some(create), can_tag))
                .disabled(!can_tag)
                .on_click(move |_, window, cx| {
                    _ = tag_owner.update(cx, |panel, cx| {
                        panel.open_create_tag_form(
                            tag_oid.clone(),
                            tag_short.clone(),
                            tag_subject.clone(),
                            window,
                            cx,
                        );
                    });
                }),
            PopupMenuItem::new(t!("git.move_branch_here"))
                .icon(management::menu_icon(IconName::GitBranch, None, !busy))
                .disabled(busy)
                .on_click(move |_, window, cx| {
                    _ = move_owner.update(cx, |panel, cx| {
                        panel.open_move_branch_form(
                            move_oid.clone(),
                            move_short.clone(),
                            move_subject.clone(),
                            window,
                            cx,
                        );
                    });
                }),
            PopupMenuItem::new(t!("git.push_commit_to_remote"))
                .icon(management::menu_icon(IconName::Upload, None, !busy))
                .disabled(busy)
                .on_click(move |_, window, cx| {
                    _ = push_owner.update(cx, |panel, cx| {
                        panel.open_commit_push(push_oid.clone(), push_subject.clone(), window, cx);
                    });
                }),
        ]
    }

    fn select_worktree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.conflict.file.is_some() {
            self.clear_conflict_file();
            self.prefetch_patches(window, cx);
            cx.notify();
        }
        self.select_history_target(None, window, cx);
    }

    fn select_history_target(
        &mut self,
        target: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.history_pick.clear();
        if self.source_history.is_none()
            && !self.query.is_empty()
            && let Some(oid) = target
        {
            self.history_pick.record_search_pick(oid.into());
        }
        let current = self.selection.as_ref().filter(|selection| {
            self.source_history.is_none()
                && !matches!(selection, Selection::CommitRange { .. })
                && selection.target_commit() == target
        });
        let selection = match current {
            Some(selection) => selection.clone().without_commit_range(),
            None => target.map_or(Selection::Worktree(Mode::All), |oid| {
                Selection::Commit(oid.to_owned(), None)
            }),
        };
        let position = target
            .filter(|_| self.source_history.is_some())
            .and_then(|oid| self.source_history_position(oid));
        self.load_review_at(selection, position.is_some(), position, false, window, cx);
        if self.available_width(window, cx) < px(850.) {
            self.layout.compact_pane = CompactPane::HistoryDismissed;
            cx.notify();
        }
    }
}

pub(super) fn append_submenu(
    menu: PopupMenu,
    icon: IconName,
    label: Cow<'static, str>,
    items: Vec<PopupMenuItem>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let items = std::cell::RefCell::new(items);
    menu.submenu_with_icon(Some(icon.into()), label, window, cx, move |sub, _, _| {
        items.take().into_iter().fold(sub, PopupMenu::item)
    })
}

fn append_commit_branch_menus(
    mut menu: PopupMenu,
    primary: Vec<PopupMenuItem>,
    more: Vec<PopupMenuItem>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    if primary.is_empty() && more.is_empty() {
        return menu;
    }
    menu = primary.into_iter().fold(menu.separator(), PopupMenu::item);
    if !more.is_empty() {
        menu = append_submenu(
            menu,
            IconName::GitBranch,
            t!("git.more_refs_and_push"),
            more,
            window,
            cx,
        );
    }
    menu
}

fn append_commit_patch_submenu(
    menu: PopupMenu,
    patch: Option<Vec<PopupMenuItem>>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Some(items) = patch else {
        return menu;
    };
    let menu = menu.separator();
    if items.is_empty() {
        let empty = PopupMenu::build(window, cx, |sub, _, _| sub);
        return menu.item(
            PopupMenuItem::submenu(t!("git.patch_menu"), empty)
                .icon(IconName::FileDiff)
                .disabled(true),
        );
    }
    append_submenu(
        menu,
        IconName::FileDiff,
        t!("git.patch_menu"),
        items,
        window,
        cx,
    )
}

impl GitPanel {
    fn clamp_history_width(width: Pixels, available: Pixels) -> Pixels {
        width.clamp(px(230.), (available * 0.36).max(px(230.)))
    }

    fn clamp_tree_width(width: Pixels, available: Pixels) -> Pixels {
        width.clamp(px(215.), (available * 0.32).max(px(215.)))
    }

    fn set_side_pane_width(
        &mut self,
        edge: HandleEdge,
        pane_width: Pixels,
        available: Pixels,
        cx: &mut Context<Self>,
    ) {
        match edge {
            HandleEdge::Trailing => {
                self.layout.history_width = Self::clamp_history_width(pane_width, available)
            }
            HandleEdge::Leading => {
                self.layout.tree_width = Self::clamp_tree_width(pane_width, available)
            }
        }
        cx.notify();
    }

    fn available_width(&self, window: &Window, cx: &App) -> Pixels {
        let viewport = window.viewport_size().width;
        let agent_width = self
            .workspace
            .read_with(cx, |ws, _| {
                ws.agent_panel_open()
                    .then(|| ws.agent_rail_width(window))
                    .unwrap_or(px(0.))
            })
            .unwrap_or(px(0.));
        (viewport - agent_width).max(px(0.))
    }

    fn layout(&self, width: Pixels) -> PaneLayout {
        let history = Self::clamp_history_width(self.layout.history_width, width);
        let tree = Self::clamp_tree_width(self.layout.tree_width, width);
        let has_tree = self.layout.show_tree && self.review.is_some();
        let show_history = self.layout.show_history
            && !(width < px(1000.) && self.layout.compact_pane == CompactPane::Tree && has_tree)
            && !(width < px(850.) && self.layout.compact_pane == CompactPane::HistoryDismissed);
        let show_tree = has_tree && (width >= px(1000.) || !show_history);
        let center = width
            - if show_history { history } else { px(0.) }
            - if show_tree { tree } else { px(0.) };
        PaneLayout {
            history,
            history_corner: if self.project_gradient && show_history {
                project_gradient::EDITOR_CORNER
            } else {
                px(0.)
            },
            tree,
            center,
            show_history,
            show_tree,
        }
    }
}

impl Render for GitPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = self.available_width(window, cx);
        let layout = self.layout(width);
        if !layout.show_tree && self.tree_followed_row.take().is_some() {
            App::notify(cx, self.tree_pane.entity_id());
        }
        let mode = if self.layout.split && layout.center >= px(580.) {
            DiffMode::Split
        } else {
            DiffMode::Unified
        };
        // A layout change must use the patch that includes pending local edits.
        if self.diff.read(cx).mode() != mode && !self.editor.has_pending_projection(self) {
            self.diff.update(cx, |diff, cx| diff.set_mode(mode, cx));
        }
        h_flex()
            .id("git-panel")
            .relative()
            .track_focus(&self.focus)
            .key_context("GitReview")
            .on_action(
                cx.listener(|this, _: &gpui_component::input::Undo, window, cx| {
                    this.replay_worktree_history(true, window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &gpui_component::input::Redo, window, cx| {
                    this.replay_worktree_history(false, window, cx);
                }),
            )
            .size_full()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .on_drag_move(
                cx.listener(move |this, event: &DragMoveEvent<PaneDrag>, _, cx| {
                    let edge = event.drag(cx).edge;
                    let pointer =
                        event.event.position.x - event.bounds.left() - event.drag(cx).offset();
                    let pane_width = match edge {
                        HandleEdge::Trailing => pointer,
                        HandleEdge::Leading => event.bounds.size.width - pointer,
                    };
                    this.set_side_pane_width(edge, pane_width, width, cx);
                }),
            )
            .when(layout.history_corner > px(0.), |panel| {
                let mode = cx.theme().mode;
                let colors = Palette::for_mode(mode);
                let gradient = ProjectGradient::for_repository(&self.repository, mode, colors);
                panel.child(
                    PaneGradient::new(gradient, colors.bg)
                        .background(layout.history, layout.history_corner),
                )
            })
            .when(layout.show_history, |panel| {
                panel.child(
                    self.history_pane.clone().cached(
                        div()
                            .w(layout.history)
                            .h_full()
                            .flex_shrink_0()
                            .style()
                            .clone(),
                    ),
                )
            })
            .child(
                self.review_pane
                    .clone()
                    .cached(div().flex_1().h_full().min_w_0().min_h_0().style().clone()),
            )
            .when(layout.show_tree, |panel| {
                panel.child(
                    self.tree_pane.clone().cached(
                        div()
                            .w(layout.tree)
                            .h_full()
                            .flex_shrink_0()
                            .style()
                            .clone(),
                    ),
                )
            })
    }
}

fn subject(commit: &Commit) -> SharedString {
    if commit.subject.is_empty() {
        t!("git.empty_subject").into()
    } else {
        commit.subject.clone().into()
    }
}

fn branch_name(reference: &str) -> &str {
    reference
        .strip_prefix("refs/heads/")
        .or_else(|| reference.strip_prefix("refs/remotes/"))
        .or_else(|| reference.strip_prefix("refs/tags/"))
        .unwrap_or(reference)
}

fn icon_control(
    id: &'static str,
    glyph: impl Into<Icon>,
    label: impl Into<SharedString>,
    selected: bool,
) -> Button {
    icon_button(id, glyph, label)
        .selected(selected)
        .toggled(selected)
}

fn file_count(count: usize) -> Cow<'static, str> {
    if count == 1 {
        t!("git.file_count_one", count = count)
    } else {
        t!("git.file_count_other", count = count)
    }
}

fn message(text: impl Into<SharedString>, color: Hsla) -> Div {
    div()
        .w_full()
        .px_3()
        .py_3()
        .text_size(GIT_TEXT_SIZE)
        .text_color(color)
        .child(text.into())
}

const GIT_TOOLBAR_HEIGHT: Pixels = super::FILE_TOOLBAR_HEIGHT;
// The resize handle occupies the inside edge of the pane.
const GIT_RESIZE_GUTTER: Pixels = super::PANE_RESIZE_GUTTER;

#[cfg(test)]
mod commit_time_tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn commit_time_uses_elapsed_time_and_keeps_the_original_date() {
        let row = CommitRow::from(Commit {
            oid: String::new(),
            short: String::new(),
            parents: Vec::new(),
            author: String::new(),
            author_email: String::new(),
            authored_at: "2024-01-01T00:00:00Z".into(),
            committer: String::new(),
            committer_email: String::new(),
            committed_at: "2026-12-03T23:55:00+08:00".into(),
            subject: String::new(),
            body: String::new(),
        });
        let midnight = chrono::DateTime::parse_from_rfc3339("2026-12-03T16:00:00Z")
            .unwrap()
            .timestamp();
        let committed = midnight - 300;
        for locale in ["en", "zh-CN"] {
            let date = "2026-12-03";
            let day = git_time::SECONDS_PER_DAY;
            let just_now = t!("git.blame_now", locale = locale);
            for (elapsed, expected, narrow) in [
                (-1, date.into(), None),
                (0, just_now.clone(), None),
                (59, just_now, None),
                (
                    60,
                    t!("git.commit_age_minutes", locale = locale, count = 1),
                    None,
                ),
                (
                    midnight - committed,
                    t!("git.commit_age_minutes", locale = locale, count = 5),
                    None,
                ),
                (
                    3599,
                    t!("git.commit_age_minutes", locale = locale, count = 59),
                    None,
                ),
                (
                    3600,
                    t!("git.commit_age_hours", locale = locale, count = 1),
                    None,
                ),
                (
                    day - 1,
                    t!(
                        "git.commit_age_hours_minutes",
                        locale = locale,
                        hours = 23,
                        minutes = 59
                    ),
                    Some(t!("git.commit_age_hours", locale = locale, count = 23)),
                ),
                (
                    day,
                    t!("git.commit_age_days", locale = locale, count = 1),
                    None,
                ),
                (
                    day + 3599,
                    t!("git.commit_age_days", locale = locale, count = 1),
                    None,
                ),
                (
                    day + 3600,
                    t!(
                        "git.commit_age_days_hours",
                        locale = locale,
                        days = 1,
                        hours = 1
                    ),
                    Some(t!("git.commit_age_days", locale = locale, count = 1)),
                ),
                (
                    7 * day - 1,
                    t!(
                        "git.commit_age_days_hours",
                        locale = locale,
                        days = 6,
                        hours = 23
                    ),
                    Some(t!("git.commit_age_days", locale = locale, count = 6)),
                ),
                (7 * day, date.into(), None),
            ] {
                let (label, fallback) = row.time_labels(committed + elapsed, locale);
                assert_eq!(label.as_str(), expected, "{locale}, {elapsed}s");
                assert_eq!(
                    fallback.as_ref().map(SharedString::as_str),
                    narrow.as_deref(),
                    "{locale}, {elapsed}s"
                );
            }
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests;

pub(super) fn status_color(code: char, colors: Palette, cx: &App) -> Hsla {
    match code {
        'A' | '?' => cx.theme().success,
        'D' | 'U' => cx.theme().danger,
        'R' | 'C' => colors.accent,
        _ => colors.warning,
    }
}

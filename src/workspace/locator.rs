use std::{
    collections::{BTreeSet, HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::{Duration, Instant},
};

use anyhow::Result;
use gpui::{prelude::FluentBuilder as _, *};
use gpui_base::InteractiveElementExt as _;
use gpui_component::{
    ActiveTheme, Disableable as _, MODAL_POPUP_PRIORITY, PopupFrame, PopupMotion, PopupMotionKind,
    Sizable as _, StyledExt as _, ThemeStyled as _, WindowExt as _,
    button::Button,
    checkbox::Checkbox,
    h_flex,
    input::{
        Editor, EditorState, FindMatchOption, FindMatchOptionsLayout, Input, InputEvent,
        InputState, RangeDecoration, RangeDecorationCollection, RangeDecorationStyle, Rope,
        RopeExt, SearchHistory, SearchHistoryCursor, find_match_options,
    },
    scroll::{ScrollbarViewport as _, popup_scrollbar},
    tooltip::label_with_overflow_tooltip,
    v_flex,
};
use gpui_kit_assets::IconName;
use lsp_types::{DocumentSymbol, Location as SymbolLocation, Position, SymbolInformation};
use rust_i18n::t;
use serde_json::Value;

use crate::{
    docs,
    locator::{
        self, FileHit, FileQuery, FileSearch, FileSearchPage, FileType, GLOBAL_PATH_BUDGET_BYTES,
        GLOBAL_TITLE_BUDGET_BYTES, OpenFileCandidate, PathCache, ProbeCache, Results, TextHit,
        TextQuery, TextSearch, TitleCache,
    },
    lsp, paths,
    remote::{Request, SshSession},
    repository::{Document, Repository},
    session::{LocatorLayout, LocatorLayoutChange},
};

use super::{
    FileOpen, Palette, Workspace, WorkspaceView, compact_icon_button, file_name, file_type_icon,
    icon, icon_button, input_icon_inset, pane_resize_handle, search_field_background,
};

#[cfg(test)]
#[path = "locator_layout_tests.rs"]
mod layout_tests;
mod projects;

use projects::ProjectResults;

#[derive(Action, Clone, Copy, PartialEq)]
#[action(namespace = workspace, no_json, no_register)]
pub(super) enum NavigateLocator {
    NextTab,
    PreviousTab,
    NextControl,
    PreviousControl,
}

const LOCATOR_MARGIN: Pixels = px(12.);
const DEFAULT_SPLIT: f32 = 0.43;
const MIN_RESULTS_WIDTH: Pixels = px(220.);
const MIN_PREVIEW_WIDTH: Pixels = px(300.);
const LOCATOR_SEARCH_ICON_SIZE: Pixels = px(14.);
const LOCATOR_QUERY_TRAILING_INSET: Pixels = px(2.);
const LOCATOR_ACTION_BUTTON_SIZE: Pixels = px(20.);
const LOCATOR_ACTION_ICON_SIZE: Pixels = px(13.);
const LOCATOR_ACTIONS_ROW_HOVER_OPACITY: f32 = 0.45;

struct LocatorGeometry {
    bounds: Bounds<Pixels>,
    split: Option<Pixels>,
}

impl LocatorGeometry {
    fn new(viewport: Size<Pixels>, layout: LocatorLayout, position: Option<Point<Pixels>>) -> Self {
        let top = px(92.) + (viewport.height * 0.07).min(px(56.));
        let default_height = if viewport.width < px(700.) {
            (viewport.height * 0.70).min(px(600.))
        } else {
            (viewport.height * 0.62).min(px(480.))
        };
        let preferred = layout
            .size
            .filter(|(width, height)| {
                width.is_finite() && *width > 0. && height.is_finite() && *height > 0.
            })
            .map(|(width, height)| size(px(width), px(height)))
            .unwrap_or_else(|| {
                size(
                    (viewport.width * 0.8).min(px(800.)),
                    default_height.min((viewport.height - top - LOCATOR_MARGIN).max(px(120.))),
                )
            });
        let size = size(
            preferred
                .width
                .clamp(px(0.), Self::available(viewport.width)),
            preferred
                .height
                .clamp(px(0.), Self::available(viewport.height)),
        );
        let origin = Self::clamp_position(
            position.unwrap_or_else(|| point((viewport.width - size.width) / 2., top)),
            viewport,
            size,
        );
        let split = (viewport.width >= px(700.) && size.width >= px(560.)).then(|| {
            let fraction = layout
                .split
                .filter(|value| value.is_finite())
                .unwrap_or(DEFAULT_SPLIT);
            Self::clamp_split(size.width, size.width * fraction)
        });
        Self {
            bounds: Bounds::new(origin, size),
            split,
        }
    }

    fn available(extent: Pixels) -> Pixels {
        (extent - LOCATOR_MARGIN * 2.).max(px(0.))
    }

    fn clamp_position(
        position: Point<Pixels>,
        viewport: Size<Pixels>,
        size: Size<Pixels>,
    ) -> Point<Pixels> {
        let clamp = |offset: Pixels, extent: Pixels, length: Pixels| {
            let inset = LOCATOR_MARGIN.min(extent / 2.);
            offset.clamp(inset, (extent - length - inset).max(inset))
        };
        point(
            clamp(position.x, viewport.width, size.width),
            clamp(position.y, viewport.height, size.height),
        )
    }

    fn clamp_split(width: Pixels, left: Pixels) -> Pixels {
        left.clamp(MIN_RESULTS_WIDTH, width - MIN_PREVIEW_WIDTH - px(2.))
    }
}

fn snap_position_to_device_pixels(position: Point<Pixels>, scale_factor: f32) -> Point<Pixels> {
    let snap = |coord: Pixels| px((f32::from(coord) * scale_factor).round() / scale_factor);
    point(snap(position.x), snap(position.y))
}

#[derive(Clone, Copy)]
enum ResizeTarget {
    Panel(Bounds<Pixels>),
    Divider(Pixels),
}

struct LocatorResize {
    target: ResizeTarget,
    pointer: Point<Pixels>,
    change: Option<LocatorLayoutChange>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Files,
    Text,
    Symbols,
    Projects,
    References,
}

impl Mode {
    const ALL: [Self; 4] = [Self::Files, Self::Text, Self::Symbols, Self::Projects];
    const DOCS: [Self; 3] = [Self::Files, Self::Text, Self::Projects];

    fn tab_key(self) -> Option<&'static str> {
        match self {
            Self::Files => Some("files"),
            Self::Text => Some("text"),
            Self::Symbols => Some("symbols"),
            Self::Projects => Some("projects"),
            Self::References => None,
        }
    }

    fn label(self) -> SharedString {
        match self {
            Self::Files => t!("locator.files"),
            Self::Text => t!("locator.text"),
            Self::Symbols => t!("locator.symbols"),
            Self::Projects => t!("locator.projects"),
            Self::References => t!("lsp.find_references"),
        }
        .into_owned()
        .into()
    }

    fn placeholder(self) -> SharedString {
        match self {
            Self::Files => t!("locator.files_prompt"),
            Self::Text => t!("locator.text_prompt"),
            Self::Symbols => t!("locator.symbols_prompt"),
            Self::Projects => t!("locator.projects_prompt"),
            Self::References => return SharedString::default(),
        }
        .into_owned()
        .into()
    }

    fn has_scope(self) -> bool {
        matches!(self, Self::Files | Self::Text)
    }
}

struct Tab {
    query: TextQuery,
    selected: usize,
    list_state: ListState,
}

impl Default for Tab {
    fn default() -> Self {
        Self {
            query: TextQuery::default(),
            selected: 0,
            list_state: ListState::new(0, ListAlignment::Top, px(64.)),
        }
    }
}

#[derive(Clone, Copy)]
enum ResultRow {
    Heading(usize),
    Entry(usize),
}

struct Session {
    tabs: [Tab; Mode::References as usize + 3],
    recent: Vec<PathBuf>,
    paths: Arc<PathCache>,
    titles: Arc<TitleCache>,
    probe: Arc<ProbeCache>,
    path_revision: u64,
    title_revision: u64,
    scope_open: [bool; 2],
    last_used: Instant,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            tabs: std::array::from_fn(|_| Tab::default()),
            recent: Vec::new(),
            paths: Arc::default(),
            titles: Arc::default(),
            probe: Arc::default(),
            path_revision: 0,
            title_revision: 0,
            scope_open: [false; 2],
            last_used: Instant::now(),
        }
    }
}

fn next_search_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, PartialEq)]
struct Symbol {
    name: String,
    container: String,
    kind: u64,
    depth: usize,
    position: Option<lsp_types::Range>,
    resolve: Option<Value>,
}

impl Symbol {
    fn location_key(&self) -> Option<(&str, u64, Position)> {
        Some((&self.name, self.kind, self.position?.start))
    }
}

#[derive(Clone)]
struct Entry {
    path: PathBuf,
    title: Option<String>,
    directory: bool,
    hit: Option<Arc<TextHit>>,
    symbol: Option<Symbol>,
    reference: Option<Reference>,
}

#[derive(Clone)]
struct Reference {
    range: lsp_types::Range,
    text: Option<Rope>,
}

#[derive(Clone)]
struct ReferenceSearch {
    document: Arc<lsp::Document>,
    text: Rope,
    offset: usize,
    include_declaration: bool,
}

impl Entry {
    fn file(path: PathBuf) -> Self {
        Self {
            path,
            title: None,
            directory: false,
            hit: None,
            symbol: None,
            reference: None,
        }
    }

    fn file_hit(hit: FileHit) -> Self {
        Self {
            path: hit.path,
            title: hit.title,
            directory: hit.directory,
            hit: None,
            symbol: None,
            reference: None,
        }
    }

    fn line(&self) -> Option<u32> {
        self.hit
            .as_ref()
            .map(|hit| hit.line)
            .or_else(|| {
                self.reference
                    .as_ref()
                    .map(|reference| reference.range.start.line)
            })
            .or_else(|| self.symbol.as_ref()?.position.map(|range| range.start.line))
    }

    fn same_result(&self, other: &Self) -> bool {
        self.path == other.path
            && self.directory == other.directory
            && self.hit.as_ref().map(|hit| hit.range.start)
                == other.hit.as_ref().map(|hit| hit.range.start)
            && self.symbol == other.symbol
            && self.reference.as_ref().map(|reference| reference.range)
                == other.reference.as_ref().map(|reference| reference.range)
    }

    fn same_preview(&self, other: &Self) -> bool {
        self.same_result(other)
            && self.hit.as_ref().map(|hit| (&hit.range, hit.fingerprint))
                == other.hit.as_ref().map(|hit| (&hit.range, hit.fingerprint))
            && self
                .reference
                .as_ref()
                .and_then(|reference| reference.text.as_ref())
                == other
                    .reference
                    .as_ref()
                    .and_then(|reference| reference.text.as_ref())
    }

    fn range(&self, text: &Rope) -> Option<Range<usize>> {
        if let Some(hit) = &self.hit {
            return (hit.range.end <= text.len()).then(|| hit.range.clone());
        }
        let range = if let Some(reference) = &self.reference {
            reference.range
        } else {
            self.symbol.as_ref()?.position?
        };
        let start = lsp::editor_position(text, range.start)?;
        let end = lsp::editor_position(text, range.end)?;
        Some(text.position_to_offset(&start)..text.position_to_offset(&end))
    }
}

enum Preview {
    File(FilePreview),
    Directory(DirectoryPreview),
}

enum LoadedPreview {
    File(FilePreviewContent),
    Directory(DirectoryPreviewContent),
}

struct FilePreviewContent {
    entry: Entry,
    text: Rope,
    range: Option<Range<usize>>,
    stale: bool,
    snippet_only: bool,
}

struct FilePreview {
    entry: Entry,
    text: Rope,
    range: Option<Range<usize>>,
    stale: bool,
    snippet_only: bool,
    editor: Entity<EditorState>,
    decoration: RangeDecorationCollection,
}

struct DirectoryPreviewContent {
    path: PathBuf,
    entries: Vec<crate::repository::Entry>,
    total: usize,
    truncated: bool,
}

impl DirectoryPreviewContent {
    fn from_entries(path: PathBuf, mut entries: Vec<crate::repository::Entry>) -> Self {
        const LIMIT: usize = 200;
        let total = entries.len();
        let truncated = total > LIMIT;
        if truncated {
            entries.truncate(LIMIT);
        }
        Self {
            path,
            entries,
            total,
            truncated,
        }
    }
}

struct DirectoryPreview {
    path: PathBuf,
    entries: Vec<crate::repository::Entry>,
    total: usize,
    truncated: bool,
    scroll: UniformListScrollHandle,
}

impl DirectoryPreview {
    #[cfg(test)]
    fn from_entries(path: PathBuf, entries: Vec<crate::repository::Entry>) -> Self {
        Self::from_content(DirectoryPreviewContent::from_entries(path, entries))
    }

    fn from_content(content: DirectoryPreviewContent) -> Self {
        Self {
            path: content.path,
            entries: content.entries,
            total: content.total,
            truncated: content.truncated,
            scroll: UniformListScrollHandle::new(),
        }
    }
}

struct CancelSearch {
    local: Arc<AtomicBool>,
    started: Arc<AtomicBool>,
    remote: Option<(SshSession, u64)>,
}

impl Drop for CancelSearch {
    fn drop(&mut self) {
        self.local.store(true, Ordering::SeqCst);
        if let Some((ssh, id)) = self.remote.take()
            && self.started.load(Ordering::SeqCst)
        {
            ssh.cancel_workspace_search(id);
        }
    }
}

enum TextContinuation {
    Local(Arc<Repository>, Box<TextSearch>),
    Remote(SshSession, u64),
}

impl TextContinuation {
    fn next_page(mut self, cancelled: impl Fn() -> bool) -> Result<(Results<Entry>, Option<Self>)> {
        let result = match &mut self {
            Self::Local(repo, search) => search.next_page(repo, cancelled)?,
            Self::Remote(ssh, id) => ssh.call(Request::ContinueWorkspaceSearch(*id))?,
        };
        let continuation = result.truncated.then_some(self);
        Ok((text_entries(result), continuation))
    }
}

enum FileContinuationKind {
    Local(Arc<Repository>, Box<FileSearch>),
    Remote(SshSession, u64),
}

struct FileContinuation {
    kind: FileContinuationKind,
    query: FileQuery,
    open_files: Arc<Vec<OpenFileCandidate>>,
}

impl FileContinuation {
    fn next_page(mut self, cancelled: impl Fn() -> bool) -> Result<(Results<Entry>, Option<Self>)> {
        let page: FileSearchPage = match &mut self.kind {
            FileContinuationKind::Local(repo, search) => search.next_page(repo, cancelled)?,
            FileContinuationKind::Remote(ssh, id) => {
                ssh.call(Request::ContinueWorkspaceFileSearch(*id))?
            }
        };
        let merged = locator::merge_open_file_hits(page.results, &self.open_files, &self.query)?;
        let continuation = page.indexing.then_some(self);
        Ok((map_results(merged, Entry::file_hit), continuation))
    }
}

enum SearchContinuation {
    Text(TextContinuation),
    Files(FileContinuation),
}

impl SearchContinuation {
    fn next_page(
        self,
        cancelled: impl Fn() -> bool,
    ) -> Result<(bool, Results<Entry>, Option<Self>)> {
        match self {
            Self::Text(search) => {
                let (results, more) = search.next_page(cancelled)?;
                Ok((false, results, more.map(Self::Text)))
            }
            Self::Files(search) => {
                let (results, more) = search.next_page(cancelled)?;
                Ok((true, results, more.map(Self::Files)))
            }
        }
    }
}

struct LocatorPopup(WeakEntity<Workspace>);

struct LocatorHeaderView(WeakEntity<Workspace>);

struct LocatorResultsView {
    workspace: WeakEntity<Workspace>,
    hovered_row: Option<usize>,
}

struct LocatorPreviewView(WeakEntity<Workspace>);

struct LocatorProjectsRepoView(WeakEntity<Workspace>);

struct LocatorProjectsWorktreeView(WeakEntity<Workspace>);

struct LocatorFooterView(WeakEntity<Workspace>);

#[derive(Clone, Copy)]
struct LocatorResizeDrag;

impl Render for LocatorResizeDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

impl Render for LocatorPopup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let workspace = self.0.clone();
        self.0
            .read_with(cx, |this, cx| {
                let colors = Palette::for_mode(cx.theme().mode);
                this.locator_popup(workspace, window, cx, colors)
                    .into_any_element()
            })
            .unwrap_or_else(|_| Empty.into_any_element())
    }
}

impl Render for LocatorHeaderView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let workspace = self.0.clone();
        self.0
            .read_with(cx, |this, cx| {
                let colors = Palette::for_mode(cx.theme().mode);
                let geometry = LocatorGeometry::new(
                    window.viewport_size(),
                    this.locator.layout,
                    this.locator.position,
                );
                this.locator_header(workspace, &geometry, colors, window, cx)
                    .into_any_element()
            })
            .unwrap_or_else(|_| Empty.into_any_element())
    }
}

impl Render for LocatorResultsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hovered_row = self.hovered_row;
        let results_view = cx.weak_entity();
        let workspace = self.workspace.clone();
        self.workspace
            .read_with(cx, |this, cx| {
                let colors = Palette::for_mode(cx.theme().mode);
                let geometry = LocatorGeometry::new(
                    window.viewport_size(),
                    this.locator.layout,
                    this.locator.position,
                );
                this.locator_results(workspace, results_view, hovered_row, colors, geometry.split)
                    .into_any_element()
            })
            .unwrap_or_else(|_| Empty.into_any_element())
    }
}

impl Render for LocatorPreviewView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let workspace = self.0.clone();
        self.0
            .read_with(cx, |this, cx| {
                let colors = Palette::for_mode(cx.theme().mode);
                let geometry = LocatorGeometry::new(
                    window.viewport_size(),
                    this.locator.layout,
                    this.locator.position,
                );
                this.locator_preview_view(workspace, colors, geometry.split.is_none(), cx)
                    .into_any_element()
            })
            .unwrap_or_else(|_| Empty.into_any_element())
    }
}

impl Render for LocatorProjectsRepoView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let workspace = self.0.clone();
        self.0
            .read_with(cx, |this, cx| {
                let colors = Palette::for_mode(cx.theme().mode);
                this.locator_project_repositories(workspace, colors)
                    .into_any_element()
            })
            .unwrap_or_else(|_| Empty.into_any_element())
    }
}

impl Render for LocatorProjectsWorktreeView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let workspace = self.0.clone();
        self.0
            .read_with(cx, |this, cx| {
                let colors = Palette::for_mode(cx.theme().mode);
                this.locator_project_worktrees(workspace, colors)
                    .into_any_element()
            })
            .unwrap_or_else(|_| Empty.into_any_element())
    }
}

impl Render for LocatorFooterView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let workspace = self.0.clone();
        self.0
            .read_with(cx, |this, cx| {
                let colors = Palette::for_mode(cx.theme().mode);
                let geometry = LocatorGeometry::new(
                    window.viewport_size(),
                    this.locator.layout,
                    this.locator.position,
                );
                let line_only = this.locator.line_command(this.locator_tab());
                this.locator_footer(
                    workspace,
                    geometry.bounds.size.width,
                    line_only,
                    colors,
                    window,
                    cx,
                )
                .into_any_element()
            })
            .unwrap_or_else(|_| Empty.into_any_element())
    }
}

struct LocatorInputs {
    popup: Entity<LocatorPopup>,
    header: Entity<LocatorHeaderView>,
    results: Entity<LocatorResultsView>,
    preview: Entity<LocatorPreviewView>,
    projects_repo: Entity<LocatorProjectsRepoView>,
    projects_worktree: Entity<LocatorProjectsWorktreeView>,
    footer: Entity<LocatorFooterView>,
    query: Entity<InputState>,
    include: Entity<InputState>,
    exclude: Entity<InputState>,
    panel_focus: FocusHandle,
    results_focus: FocusHandle,
    project_results_focus: FocusHandle,
    project_worktrees_focus: FocusHandle,
    help_focus: FocusHandle,
    _help_focus_events: [Subscription; 2],
    _events: [Subscription; 3],
}

#[derive(Default)]
struct SearchSummary {
    matches: usize,
    truncated: bool,
    skipped: usize,
    needs_query: bool,
}

// A replacement list and its selected preview become visible together.
struct Presentation {
    items: Option<Vec<Entry>>,
    selected: usize,
    reveal: bool,
    reset_scroll: bool,
    error: Option<String>,
}

struct PendingPresentation {
    target: Entry,
    next: Presentation,
    open: bool,
}

pub(super) struct Locator {
    inputs: Option<LocatorInputs>,
    pub(super) open: bool,
    motion: Option<PopupMotion>,
    position: Option<Point<Pixels>>,
    drag_anchor: Option<Point<Pixels>>,
    layout: LocatorLayout,
    resizing: Option<LocatorResize>,
    return_focus: Option<FocusHandle>,
    history_origin: Option<crate::session::SourceLocation>,
    mode: Mode,
    track_tab_preference: bool,
    query_history: SearchHistoryCursor<TextQuery>,
    query_changed: bool,
    sessions: HashMap<Vec<u8>, Session>,
    source: Option<PathBuf>,
    symbol_selected: bool,
    references: Option<ReferenceSearch>,
    items: Vec<Entry>,
    rows: Vec<ResultRow>,
    entry_rows: Vec<usize>,
    projects: ProjectResults,
    busy: bool,
    error: Option<String>,
    truncated: bool,
    skipped: usize,
    summary: Option<SearchSummary>,
    results_current: bool,
    pending: Option<PendingPresentation>,
    preview_target: Option<Entry>,
    preview: Option<Preview>,
    line_jump_pending: bool,
    preview_error: Option<String>,
    search_task: Task<()>,
    search_cancel: Option<CancelSearch>,
    streaming: bool,
    warm_task: Task<()>,
    warm_cancel: Option<Arc<AtomicBool>>,
    warm_revision: Option<(Vec<u8>, u64)>,
    preview_task: Task<()>,
}

impl LocatorInputs {
    fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let owner = cx.weak_entity();
        let popup = cx.new(|_| LocatorPopup(owner.clone()));
        let header = cx.new(|_| LocatorHeaderView(owner.clone()));
        let results = cx.new(|_| LocatorResultsView {
            workspace: owner.clone(),
            hovered_row: None,
        });
        let preview = cx.new(|_| LocatorPreviewView(owner.clone()));
        let projects_repo = cx.new(|_| LocatorProjectsRepoView(owner.clone()));
        let projects_worktree = cx.new(|_| LocatorProjectsWorktreeView(owner.clone()));
        let footer = cx.new(|_| LocatorFooterView(owner));
        let query = cx.new(|cx| InputState::new(window, cx).placeholder(Mode::Files.placeholder()));
        let include = cx
            .new(|cx| InputState::new(window, cx).placeholder(t!("locator.include").into_owned()));
        let exclude = cx
            .new(|cx| InputState::new(window, cx).placeholder(t!("locator.exclude").into_owned()));
        let inputs = [&query, &include, &exclude].map(|input| {
            cx.subscribe_in(input, window, |this, _, event, window, cx| {
                if !this.locator.open {
                    return;
                }
                match event {
                    InputEvent::Change => this.locator_changed(window, cx),
                    InputEvent::PressEnter { .. }
                        if !this.locator_composing(window, cx)
                            && this
                                .locator
                                .inputs()
                                .query
                                .read(cx)
                                .focus_handle(cx)
                                .is_focused(window) =>
                    {
                        this.locator_accept(window, cx)
                    }
                    _ => {}
                }
            })
        });
        let help_focus = cx.focus_handle();
        let help_focus_events = [
            cx.on_focus(&help_focus, window, |this, _, cx| {
                this.notify_locator_footer(cx)
            }),
            cx.on_blur(&help_focus, window, |this, _, cx| {
                this.notify_locator_footer(cx)
            }),
        ];
        Self {
            popup,
            header,
            results,
            preview,
            projects_repo,
            projects_worktree,
            footer,
            query,
            include,
            exclude,
            panel_focus: cx.focus_handle(),
            results_focus: cx.focus_handle(),
            project_results_focus: cx.focus_handle(),
            project_worktrees_focus: cx.focus_handle(),
            help_focus,
            _help_focus_events: help_focus_events,
            _events: inputs,
        }
    }
}

impl Locator {
    fn inputs(&self) -> &LocatorInputs {
        self.inputs.as_ref().expect("open locator inputs")
    }

    fn popup(&self) -> &Entity<LocatorPopup> {
        &self.inputs().popup
    }

    pub(super) fn new() -> Self {
        Self {
            inputs: None,
            open: false,
            motion: None,
            position: None,
            drag_anchor: None,
            layout: LocatorLayout::default(),
            resizing: None,
            return_focus: None,
            history_origin: None,
            mode: Mode::Files,
            track_tab_preference: false,
            query_history: SearchHistoryCursor::default(),
            query_changed: false,
            sessions: HashMap::new(),
            source: None,
            symbol_selected: false,
            references: None,
            items: Vec::new(),
            rows: Vec::new(),
            entry_rows: Vec::new(),
            projects: ProjectResults::default(),
            busy: false,
            error: None,
            truncated: false,
            skipped: 0,
            summary: None,
            results_current: false,
            pending: None,
            preview_target: None,
            preview: None,
            line_jump_pending: false,
            preview_error: None,
            search_task: Task::ready(()),
            search_cancel: None,
            streaming: false,
            warm_task: Task::ready(()),
            warm_cancel: None,
            warm_revision: None,
            preview_task: Task::ready(()),
        }
    }

    fn trim_caches(&self, active_key: Option<&[u8]>) {
        self.trim_caches_with_budgets(
            active_key,
            GLOBAL_PATH_BUDGET_BYTES,
            GLOBAL_TITLE_BUDGET_BYTES,
        );
    }

    fn trim_caches_with_budgets(
        &self,
        active_key: Option<&[u8]>,
        path_budget: usize,
        title_budget: usize,
    ) {
        let mut inactive: Vec<(Instant, &Vec<u8>)> = self
            .sessions
            .iter()
            .filter(|(key, _)| Some(key.as_slice()) != active_key)
            .map(|(key, session)| (session.last_used, key))
            .collect();
        inactive.sort_unstable_by_key(|(last_used, _)| *last_used);

        let mut total_path_bytes: usize = self
            .sessions
            .values()
            .map(|session| session.paths.estimated_bytes() + session.probe.estimated_bytes())
            .sum();
        if total_path_bytes > path_budget {
            for (_, key) in &inactive {
                if total_path_bytes <= path_budget {
                    break;
                }
                if let Some(session) = self.sessions.get(*key) {
                    total_path_bytes = total_path_bytes.saturating_sub(session.paths.evict_tier2());
                }
            }
            for (_, key) in &inactive {
                if total_path_bytes <= path_budget {
                    break;
                }
                if let Some(session) = self.sessions.get(*key) {
                    total_path_bytes = total_path_bytes.saturating_sub(session.probe.clear());
                }
            }
            for (_, key) in &inactive {
                if total_path_bytes <= path_budget {
                    break;
                }
                if let Some(session) = self.sessions.get(*key) {
                    total_path_bytes = total_path_bytes.saturating_sub(session.paths.clear_all());
                }
            }
        }

        let mut total_title_bytes: usize = self
            .sessions
            .values()
            .map(|session| session.titles.estimated_bytes())
            .sum();
        if total_title_bytes > title_budget {
            for (_, key) in &inactive {
                if total_title_bytes <= title_budget {
                    break;
                }
                if let Some(session) = self.sessions.get(*key) {
                    let excess = total_title_bytes - title_budget;
                    total_title_bytes =
                        total_title_bytes.saturating_sub(session.titles.evict_coldest(excess));
                }
            }
        }
    }

    fn reset_preview(&mut self) {
        self.cancel_preview();
        self.preview = None;
        self.preview_target = None;
        self.preview_error = None;
    }

    fn cancel_preview(&mut self) {
        self.preview_task = Task::ready(());
        self.line_jump_pending = false;
        self.pending = None;
    }

    fn line_command(&self, tab: &Tab) -> bool {
        self.mode == Mode::Files && tab.query.query.starts_with(':')
    }
}

impl Workspace {
    fn notify_locator(&self, cx: &mut Context<Self>) {
        if let Some(inputs) = &self.locator.inputs {
            App::notify(cx, inputs.popup.entity_id());
            App::notify(cx, inputs.header.entity_id());
            App::notify(cx, inputs.results.entity_id());
            App::notify(cx, inputs.preview.entity_id());
            App::notify(cx, inputs.projects_repo.entity_id());
            App::notify(cx, inputs.projects_worktree.entity_id());
            App::notify(cx, inputs.footer.entity_id());
        }
        cx.notify();
    }

    fn notify_locator_position(&self, cx: &mut App) {
        if let Some(inputs) = &self.locator.inputs {
            App::notify(cx, inputs.popup.entity_id());
        }
    }

    fn notify_locator_footer(&self, cx: &mut App) {
        if let Some(inputs) = &self.locator.inputs {
            App::notify(cx, inputs.footer.entity_id());
        }
    }

    fn notify_locator_results_and_footer(&self, cx: &mut App) {
        if let Some(inputs) = &self.locator.inputs {
            App::notify(cx, inputs.results.entity_id());
            App::notify(cx, inputs.footer.entity_id());
        }
    }

    fn notify_locator_project_worktrees(&self, cx: &mut App) {
        if let Some(inputs) = &self.locator.inputs {
            App::notify(cx, inputs.projects_worktree.entity_id());
        }
    }

    fn clear_locator_hovered_row(&self, cx: &mut App) {
        if let Some(inputs) = &self.locator.inputs {
            inputs.results.update(cx, |view, _| {
                view.hovered_row = None;
            });
        }
    }

    fn locator_update_summary(&mut self) {
        let needs_query =
            self.locator.mode.has_scope() && self.locator_tab().query.query.is_empty();
        let locator = &mut self.locator;
        if locator.results_current
            && !locator.streaming
            && !locator
                .pending
                .as_ref()
                .is_some_and(|pending| pending.next.items.is_some())
        {
            locator.summary = Some(SearchSummary {
                matches: locator.items.len(),
                truncated: locator.truncated,
                skipped: locator.skipped,
                needs_query,
            });
        }
    }

    pub(super) fn locator_visit(&mut self, path: &Path) {
        if let Some(repo) = &self.repository {
            let recent = &mut self
                .locator
                .sessions
                .entry(repo.storage_key().to_vec())
                .or_default()
                .recent;
            recent.retain(|item| item != path);
            recent.insert(0, path.to_owned());
            recent.truncate(60);
        }
    }

    pub(super) fn locator_remap_visit(&mut self, from: &Path, to: &Path) {
        if let Some(repo) = &self.repository
            && let Some(session) = self.locator.sessions.get_mut(repo.storage_key())
        {
            let recent = &mut session.recent;
            let mut seen = HashSet::new();
            for item in recent.iter_mut() {
                if item == from {
                    *item = to.to_owned();
                }
            }
            recent.retain(|item| seen.insert(item.clone()));
            recent.truncate(60);
        }
    }

    fn locator_open_files(&self, recent: &[PathBuf]) -> Vec<OpenFileCandidate> {
        let recent_pos: HashMap<&Path, usize> = recent
            .iter()
            .enumerate()
            .map(|(index, path)| (path.as_path(), index))
            .collect();
        let mut seen = HashSet::new();
        let mut candidates = Vec::new();
        let active: Option<&Path>;
        if self.view == WorkspaceView::Docs {
            active = self.session.document.as_deref();
            for doc in self.session.open_documents.as_deref().unwrap_or(&[]) {
                if !seen.insert(doc.path.clone()) {
                    continue;
                }
                let title = doc.title.clone().or_else(|| {
                    self.markdown_titles
                        .cache
                        .get(&doc.path)
                        .and_then(|t| t.as_ref().map(|s| s.to_string()))
                });
                let tab_index = candidates.len();
                candidates.push((doc.path.clone(), doc.path.clone(), title, tab_index));
            }
            if let Some(active_path) = active
                && seen.insert(active_path.to_owned())
            {
                let title = self
                    .markdown_titles
                    .cache
                    .get(active_path)
                    .and_then(|t| t.as_ref().map(|s| s.to_string()));
                let tab_index = candidates.len();
                candidates.push((
                    active_path.to_owned(),
                    active_path.to_owned(),
                    title,
                    tab_index,
                ));
            }
        } else {
            active = self.tabs.active();
            let doc_titles: HashMap<&Path, &str> = self
                .session
                .open_documents
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .filter_map(|doc| Some((doc.path.as_path(), doc.title.as_deref()?)))
                .collect();
            for path in self.tabs.paths() {
                if !seen.insert(path.clone()) {
                    continue;
                }
                let untitled = super::untitled::is_untitled(path);
                let match_path =
                    if let Some(dest) = self.standalone_state.untitled_destinations.get(path) {
                        dest.clone()
                    } else if untitled {
                        PathBuf::from(self.display_file_name(path))
                    } else {
                        path.clone()
                    };
                let title = (!untitled && docs::is_markdown(path))
                    .then(|| {
                        self.markdown_titles
                            .cache
                            .get(path)
                            .and_then(|t| t.as_ref().map(|s| s.to_string()))
                            .or_else(|| doc_titles.get(path.as_path()).map(|t| (*t).to_owned()))
                    })
                    .flatten();
                let tab_index = candidates.len();
                candidates.push((path.clone(), match_path, title, tab_index));
            }
        }
        candidates.sort_by_key(|(path, _, _, tab_index)| {
            (
                active != Some(path.as_path()),
                recent_pos
                    .get(path.as_path())
                    .copied()
                    .unwrap_or(usize::MAX),
                *tab_index,
            )
        });
        candidates
            .into_iter()
            .enumerate()
            .map(
                |(open_rank, (path, match_path, title, _))| OpenFileCandidate {
                    path,
                    match_path,
                    title,
                    open_rank,
                },
            )
            .collect()
    }

    fn locator_session(&self) -> &Session {
        let key = self
            .repository
            .as_ref()
            .map_or(&[][..], |repo| repo.storage_key());
        &self.locator.sessions[key]
    }

    fn locator_session_mut(&mut self) -> &mut Session {
        let key = self
            .repository
            .as_ref()
            .map_or(&[][..], |repo| repo.storage_key());
        let session = self.locator.sessions.get_mut(key).unwrap();
        session.last_used = Instant::now();
        session
    }

    fn locator_tab_index(&self) -> usize {
        let mode = self.locator.mode;
        mode as usize
            + if self.view == WorkspaceView::Docs && mode.has_scope() {
                Mode::References as usize + 1
            } else {
                0
            }
    }

    fn locator_tab(&self) -> &Tab {
        &self.locator_session().tabs[self.locator_tab_index()]
    }

    fn locator_tab_mut(&mut self) -> &mut Tab {
        let index = self.locator_tab_index();
        &mut self.locator_session_mut().tabs[index]
    }

    pub(super) fn invalidate_locator_paths(&mut self) {
        if let Some(repo) = &self.repository
            && let Some(session) = self.locator.sessions.get_mut(repo.storage_key())
        {
            session.paths.mark_stale();
            session.probe.clear();
            session.path_revision = next_search_id();
            session.title_revision = next_search_id();
        }
    }

    pub(super) fn invalidate_locator_paths_for_changes(
        &mut self,
        full_rescan: bool,
        directories: &BTreeSet<PathBuf>,
        paths: &BTreeSet<String>,
    ) {
        if let Some(repo) = &self.repository
            && let Some(session) = self.locator.sessions.get_mut(repo.storage_key())
        {
            session.paths.mark_stale();
            session.path_revision = next_search_id();
            if full_rescan {
                session.probe.clear();
                session.title_revision = next_search_id();
            } else {
                session.probe.invalidate_paths(directories, paths);
            }
        }
    }

    pub(super) fn cancel_locator_warm(&mut self) {
        if let Some(cancel) = self.locator.warm_cancel.take() {
            cancel.store(true, Ordering::SeqCst);
        }
        self.locator.warm_revision = None;
        self.locator.warm_task = Task::ready(());
    }

    pub(super) fn schedule_locator_prewarm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = self.repository.as_ref().filter(|repo| repo.ssh.is_none()) else {
            self.cancel_locator_warm();
            return;
        };
        let key = repo.storage_key().to_vec();
        if let Some(session) = self.locator.sessions.get_mut(&key) {
            session.last_used = Instant::now();
            if session.paths.has_warm_catalog() {
                session.paths.mark_stale();
                session.probe.clear();
                session.path_revision = next_search_id();
            }
        }
        self.start_locator_warm(Some(Duration::from_millis(350)), true, window, cx);
    }

    pub(in crate::workspace) fn locator_catalog_snapshot(&self) -> Option<crate::locator::Catalog> {
        let repo = self.repository.as_ref()?;
        let session = self.locator.sessions.get(repo.storage_key())?;
        session
            .paths
            .snapshot_fast(session.path_revision, self.repository_watch_active)
            .catalog
    }

    pub(in crate::workspace) fn ensure_locator_catalog_warm(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.repository.as_ref() else {
            return;
        };
        let is_remote = repo.ssh.is_some();
        let needs_warm = match self.locator.sessions.get(repo.storage_key()) {
            None => true,
            Some(session) => {
                let snapshot = session
                    .paths
                    .snapshot_fast(session.path_revision, self.repository_watch_active);
                snapshot.needs_tier1 || (!is_remote && snapshot.needs_tier2)
            }
        };
        if needs_warm {
            self.start_locator_warm(None, !is_remote, window, cx);
        }
    }

    fn start_locator_warm(
        &mut self,
        delay: Option<Duration>,
        build_tier2: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self
            .repository
            .clone()
            .filter(|repo| repo.ssh.is_none() || (delay.is_none() && !build_tier2))
        else {
            return;
        };
        let key = repo.storage_key().to_vec();
        let revision_now = self
            .locator
            .sessions
            .entry(key.clone())
            .or_default()
            .path_revision;
        if delay.is_none()
            && self
                .locator
                .warm_revision
                .as_ref()
                .is_some_and(|(active_key, active_rev)| {
                    active_key == &key && *active_rev == revision_now
                })
        {
            return;
        }
        self.cancel_locator_warm();
        let cancel = Arc::new(AtomicBool::new(false));
        self.locator.warm_cancel = Some(cancel.clone());
        if delay.is_none() {
            self.locator.warm_revision = Some((key.clone(), revision_now));
        }
        let watch_active = self.repository_watch_active;
        self.locator.warm_task = cx.spawn_in(window, async move |this, cx| {
            if let Some(delay) = delay {
                cx.background_executor().timer(delay).await;
            }
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let Ok(Some((paths, revision, snapshot))) = this.update(cx, |this, _| {
                if !this
                    .repository
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &repo))
                {
                    return None;
                }
                let session = this.locator.sessions.entry(key.clone()).or_default();
                session.last_used = Instant::now();
                let revision = session.path_revision;
                this.locator.warm_revision = Some((key.clone(), revision));
                let snapshot = session.paths.snapshot_fast(revision, watch_active);
                Some((session.paths.clone(), revision, snapshot))
            }) else {
                return;
            };
            if snapshot.needs_tier1 {
                let tier1_cancel = cancel.clone();
                let tier1_repo = repo.clone();
                let tier1_paths = paths.clone();
                let _ = cx
                    .background_spawn(async move {
                        tier1_paths.ensure_tier1(&tier1_repo, revision, &|| {
                            tier1_cancel.load(Ordering::Relaxed)
                        })
                    })
                    .await;
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let _ = this.update(cx, |this, cx| {
                    if this
                        .repository
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &repo))
                    {
                        this.locator.trim_caches(Some(&key));
                        if this.agent_panel.completion.is_some()
                            || this.agent_panel.file_picker_open
                            || this.agent_panel_open()
                        {
                            cx.notify();
                        }
                    }
                });
            }
            if build_tier2 && snapshot.needs_tier2 {
                let tier2_cancel = cancel.clone();
                let tier2_repo = repo.clone();
                let tier2_paths = paths.clone();
                let built = cx
                    .background_spawn(async move {
                        tier2_paths.build_tier2(&tier2_repo, revision, &|| {
                            tier2_cancel.load(Ordering::Relaxed)
                        })
                    })
                    .await;
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let _ = this.update_in(cx, |this, window, cx| {
                    if !this
                        .repository
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &repo))
                    {
                        return;
                    }
                    if this
                        .locator
                        .warm_revision
                        .as_ref()
                        .is_some_and(|(k, r)| k == &key && *r == revision)
                    {
                        this.locator.warm_revision = None;
                    }
                    this.locator.trim_caches(Some(&key));
                    if this.agent_panel.completion.is_some()
                        || this.agent_panel.file_picker_open
                        || this.agent_panel_open()
                    {
                        cx.notify();
                    }
                    if this.locator.open
                        && this.locator.mode == Mode::Files
                        && this.view != WorkspaceView::Docs
                    {
                        match built {
                            Ok(_) => this.locator_search_with_selection(true, window, cx),
                            Err(error) if !this.locator.busy && this.locator.streaming => {
                                this.locator.streaming = false;
                                if this.locator.results_current || this.locator.pending.is_some() {
                                    this.locator_update_summary();
                                    this.notify_locator(cx);
                                } else {
                                    this.locator_apply_search_page(
                                        Err(error),
                                        true,
                                        true,
                                        window,
                                        cx,
                                    );
                                }
                            }
                            Err(_) => {}
                        }
                    }
                });
            } else {
                let _ = this.update(cx, |this, _| {
                    if this
                        .locator
                        .warm_revision
                        .as_ref()
                        .is_some_and(|(k, r)| k == &key && *r == revision)
                    {
                        this.locator.warm_revision = None;
                    }
                });
            }
        });
    }

    pub(super) fn refresh_open_docs_locator(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.locator.open && self.locator.mode == Mode::Files && self.view == WorkspaceView::Docs
        {
            self.locator_search_with_selection(true, window, cx);
        }
    }

    pub(super) fn invalidate_locator_titles(&self, changed: impl Fn(&Path) -> bool) {
        if let Some(repo) = &self.repository
            && let Some(session) = self.locator.sessions.get(repo.storage_key())
        {
            session.titles.invalidate(changed);
        }
    }

    pub(super) fn open_locator(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.store.last_locator_tab().unwrap_or_else(|error| {
            eprintln!("Could not load last Locator tab: {error:#}");
            None
        });
        let mode = tab
            .as_deref()
            .and_then(|tab| {
                self.locator_modes()
                    .iter()
                    .copied()
                    .find(|mode| mode.tab_key() == Some(tab))
            })
            .unwrap_or_default();
        if self.show_locator(mode, window, cx) {
            self.locator.track_tab_preference = true;
            self.locator_mode(mode, window, cx);
        }
    }

    fn open_locator_tab(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        if self.locator_modes().contains(&mode) && self.show_locator(mode, window, cx) {
            self.locator_mode(mode, window, cx);
        }
    }

    pub(super) fn open_file_locator(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_locator_tab(Mode::Files, window, cx);
    }

    pub(super) fn open_text_locator(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_locator_tab(Mode::Text, window, cx);
    }

    pub(super) fn open_project_locator(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_locator_tab(Mode::Projects, window, cx);
    }

    fn locator_modes(&self) -> &'static [Mode] {
        let modes = if self.view == WorkspaceView::Docs {
            Mode::DOCS.as_slice()
        } else {
            Mode::ALL.as_slice()
        };
        if self.standalone_state.standalone {
            &modes[..modes.len() - 1]
        } else {
            modes
        }
    }

    pub(super) fn locator_symbols_available(&self, cx: &App) -> bool {
        self.view != WorkspaceView::Docs
            && self.repository.is_some()
            && self.locator_source(cx).is_some_and(|path| {
                self.files.get(path).is_some_and(|file| {
                    !file.missing
                        && file.language_server.as_ref().is_some_and(|server| {
                            server.document.supports_locator_symbols(false)
                                || server.document.supports_locator_symbols(true)
                        })
                })
            })
    }

    pub(super) fn open_symbol_locator(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_locator_tab(Mode::Symbols, window, cx);
    }

    fn locator_source<'a>(&'a self, cx: &'a App) -> Option<&'a Path> {
        match self.view {
            WorkspaceView::Editor => self.tabs.active(),
            WorkspaceView::Docs => self.doc.as_ref().map(|doc| doc.read(cx).path.as_path()),
            WorkspaceView::Git => None,
        }
    }

    pub(super) fn find_references(
        &mut self,
        _: &super::FindReferences,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.active_file() else {
            return;
        };
        let editor = file.editor.read(cx);
        if !editor.focus_handle(cx).is_focused(window) || file.missing {
            return;
        }
        let Some(document) = file.language_server.as_ref().map(|server| &server.document) else {
            return;
        };
        if !document.supports_references() {
            return;
        }
        let search = ReferenceSearch {
            document: document.clone(),
            text: editor.text().clone(),
            offset: editor.cursor(),
            include_declaration: false,
        };
        if self.show_locator(Mode::References, window, cx) {
            self.locator_session_mut().tabs[Mode::References as usize] = Tab::default();
            self.locator.references = Some(search);
            self.locator.inputs().panel_focus.focus(window, cx);
            self.locator_search(window, cx);
        }
    }

    fn show_locator(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if (self.repository.is_none() && mode != Mode::References)
            || self.locator.open
            || self.repository_overlay_open()
            || self.tab_bar.confirming_close
            || window.has_active_dialog(cx)
            || self
                .active_file()
                .is_some_and(|file| file.editor.read(cx).is_composing())
            || self.locator_composing(window, cx)
        {
            return false;
        }
        let key = self
            .repository
            .as_ref()
            .map_or_else(Vec::new, |repo| repo.storage_key().to_vec());
        self.locator.sessions.entry(key).or_default().last_used = Instant::now();
        if self.locator.motion.is_some() || mode == Mode::References {
            self.locator_set_items(Vec::new());
        }
        self.locator.mode = mode;
        if self.locator.rows.is_empty() && self.locator_tab().list_state.item_count() > 0 {
            self.locator_tab().list_state.reset(0);
        }
        self.locator.track_tab_preference = false;
        self.locator.references = None;
        self.locator.summary = None;
        self.locator.error = None;
        self.locator.position = None;
        self.locator.layout = self.store.locator_layout().unwrap_or_else(|error| {
            eprintln!("Could not load Locator layout: {error:#}");
            LocatorLayout::default()
        });
        self.locator.return_focus = window.focused(cx);
        self.locator.history_origin = Some(self.locator_history_origin(window, cx));
        self.locator
            .inputs
            .get_or_insert_with(|| LocatorInputs::new(window, cx));
        self.clear_locator_hovered_row(cx);
        let now = cx.background_executor().now();
        self.locator
            .motion
            .get_or_insert_with(|| PopupMotion::new(PopupMotionKind::Popover, now))
            .retarget(true, now);
        self.locator.open = true;
        self.repository_ui.menu_open = false;
        self.tab_bar.open_files_list = false;
        self.lsp.lsp_panel = None;
        self.locator.source = self.locator_source(cx).map(Path::to_owned);
        if let Some(file) = self.active_file() {
            file.editor
                .update(cx, |editor, cx| editor.dismiss_lsp_overlays(cx));
        }
        true
    }

    pub(super) fn close_locator(
        &mut self,
        restore: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.locator.open {
            return;
        }
        self.record_locator_history(false, window, cx);
        self.reset_locator_history();
        self.locator.open = false;
        self.locator.history_origin = None;
        self.locator.drag_anchor = None;
        self.locator.resizing = None;
        self.locator.search_cancel = None;
        self.locator.streaming = false;
        self.locator.search_task = Task::ready(());
        self.locator.cancel_preview();
        if let Some(motion) = &mut self.locator.motion {
            motion.retarget(false, cx.background_executor().now());
        }
        let previous = self.locator.return_focus.take();
        if restore {
            previous
                .unwrap_or_else(|| self.focus.clone())
                .focus(window, cx);
        }
        self.notify_locator(cx);
    }

    pub(super) fn dismiss_locator(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_locator(false, window, cx);
        if self.locator.motion.is_some() {
            self.finish_locator_close();
            cx.notify();
        }
    }

    fn finish_locator_close(&mut self) {
        self.locator.motion = None;
        self.locator.position = None;
        self.locator.references = None;
        self.locator.reset_preview();
        self.clear_locator_results();
        self.locator.projects.clear();
    }

    pub(super) fn locator_overlay(
        &mut self,
        window: &Window,
        cx: &App,
    ) -> Option<impl IntoElement + use<>> {
        let motion = self.locator.motion.as_ref()?;
        let (opacity, running) = motion.sample(cx.background_executor().now(), cx.reduce_motion());
        let open = self.locator.open;
        if !open && opacity <= 0. {
            self.finish_locator_close();
            return None;
        }
        if running {
            window.request_animation_frame();
        }
        Some(
            deferred(PopupFrame::new(
                div().absolute().inset_0().opacity(opacity).child(
                    self.locator
                        .popup()
                        .clone()
                        .cached(div().size_full().style().clone()),
                ),
                !open,
            ))
            .with_priority(MODAL_POPUP_PRIORITY),
        )
    }

    fn locator_mode(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        if self.locator.mode != mode {
            self.record_locator_history(false, window, cx);
            self.reset_locator_history();
        }
        self.clear_locator_results();
        self.locator.reset_preview();
        self.locator.summary = None;
        self.locator.error = None;
        self.locator.mode = mode;
        if self.locator.rows.is_empty() && self.locator_tab().list_state.item_count() > 0 {
            self.locator_tab().list_state.reset(0);
        }
        self.clear_locator_hovered_row(cx);
        let query = self.locator_tab().query.clone();
        self.locator.inputs().query.update(cx, |input, cx| {
            input.set_placeholder(mode.placeholder(), window, cx);
            input.set_value(query.query, window, cx);
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        self.locator.inputs().include.update(cx, |input, cx| {
            input.set_value(query.scope.include, window, cx)
        });
        self.locator.inputs().exclude.update(cx, |input, cx| {
            input.set_value(query.scope.exclude, window, cx)
        });
        if mode == Mode::Projects {
            if !self.repository_ui.worktrees_loading {
                self.refresh_worktrees(cx);
            }
            self.refresh_recents(cx);
        }
        self.locator_search(window, cx);
    }

    fn locator_activate_tab(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        if self.locator.track_tab_preference {
            self.remember_locator_tab(mode);
        }
        if self.locator.mode == mode {
            self.locator.inputs().query.update(cx, |input, cx| {
                input.focus(window, cx);
                input.select_all(window, cx);
            });
        } else {
            self.locator_mode(mode, window, cx);
        }
    }

    fn remember_locator_tab(&self, mode: Mode) {
        if let Some(tab) = mode.tab_key()
            && let Err(error) = self.store.save_last_locator_tab(tab)
        {
            eprintln!("Could not save last Locator tab: {error:#}");
        }
    }

    fn locator_navigate(
        &mut self,
        action: &NavigateLocator,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.locator.mode == Mode::References {
            return;
        }
        if self.locator_composing(window, cx) {
            cx.stop_propagation();
            return;
        }
        match action {
            NavigateLocator::NextTab | NavigateLocator::PreviousTab => {
                let modes = self.locator_modes();
                let Some(index) = modes.iter().position(|mode| *mode == self.locator.mode) else {
                    return;
                };
                let delta = if *action == NavigateLocator::NextTab {
                    1
                } else {
                    modes.len() - 1
                };
                self.locator_activate_tab(modes[(index + delta) % modes.len()], window, cx);
            }
            NavigateLocator::NextControl | NavigateLocator::PreviousControl => {
                let advance = if *action == NavigateLocator::NextControl {
                    Window::focus_next
                } else {
                    Window::focus_prev
                };
                // The popup's tab group keeps its stops together in the window's focus order.
                let mut visited = Vec::new();
                loop {
                    advance(window, cx);
                    if self
                        .locator
                        .inputs()
                        .panel_focus
                        .contains_focused(window, cx)
                    {
                        break;
                    }
                    let focus = window.focused(cx);
                    if visited.contains(&focus) {
                        self.locator
                            .inputs()
                            .query
                            .focus_handle(cx)
                            .focus(window, cx);
                        break;
                    }
                    visited.push(focus);
                }
            }
        }
        cx.stop_propagation();
    }

    fn locator_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mode = self.locator.mode;
        if mode == Mode::References {
            return;
        }
        let query = self.locator.inputs().query.read(cx).value().to_string();
        let include = self.locator.inputs().include.read(cx).value().to_string();
        let exclude = self.locator.inputs().exclude.read(cx).value().to_string();
        let tab = self.locator_tab_mut();
        if tab.query.query == query
            && tab.query.scope.include == include
            && tab.query.scope.exclude == exclude
        {
            return;
        }
        tab.query.query = query;
        tab.query.scope.include = include;
        tab.query.scope.exclude = exclude;
        if mode == Mode::Text {
            self.locator.query_changed = true;
            self.locator.query_history.reset();
        }
        if mode == Mode::Projects {
            self.locator.error = None;
        }
        self.locator_search_with_selection(false, window, cx);
    }

    fn locator_text_history(&self) -> Rc<dyn SearchHistory<TextQuery>> {
        self.store.search_history(
            self.repository.as_ref().map(|repo| repo.storage_key()),
            if self.view == WorkspaceView::Docs {
                "document_text"
            } else {
                "workspace_text"
            },
        )
    }

    fn reset_locator_history(&mut self) {
        self.locator.query_history.reset();
        self.locator.query_changed = false;
    }

    fn record_locator_history(&mut self, explicit: bool, window: &Window, cx: &App) {
        if self.locator.mode != Mode::Text
            || !self.locator.results_current
            || self.locator.error.is_some()
            || self.locator_composing(window, cx)
            || (!explicit
                && (!self.locator.query_changed || self.locator.busy || self.locator.streaming))
        {
            return;
        }
        let entry = self.locator_tab().query.clone();
        if !entry.query.is_empty() {
            self.locator_text_history().record(entry);
            self.locator.query_changed = false;
        }
    }

    fn recall_locator_history(
        &mut self,
        entry: TextQuery,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let inputs = self.locator.inputs();
        inputs
            .query
            .update(cx, |input, cx| input.set_value(&entry.query, window, cx));
        inputs.include.update(cx, |input, cx| {
            input.set_value(&entry.scope.include, window, cx)
        });
        inputs.exclude.update(cx, |input, cx| {
            input.set_value(&entry.scope.exclude, window, cx)
        });
        self.locator_tab_mut().query = entry;
        self.locator.query_changed = false;
        self.locator_search_with_selection(false, window, cx);
    }

    fn locator_text_query_focused(&self, window: &Window, cx: &App) -> bool {
        self.locator.mode == Mode::Text
            && self
                .locator
                .inputs()
                .query
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
    }

    fn navigate_locator_history(
        &mut self,
        previous: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.locator_tab().query.clone();
        let history = self.locator_text_history();
        let changed = self.locator.query_changed;
        if let Some((entry, changed)) =
            self.locator
                .query_history
                .recall(previous, current, changed, || history.entries())
        {
            self.recall_locator_history(entry, window, cx);
            self.locator.query_changed = changed;
        }
    }

    fn navigate_locator_results(
        &mut self,
        previous: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.locator_composing(window, cx) || self.locator_preview_focused(window, cx) {
            return false;
        }
        if self.locator.mode == Mode::Projects {
            self.move_project_selection(previous, cx);
            return true;
        }
        let index = self.locator_navigation_index();
        let next = if previous {
            index.saturating_sub(1)
        } else {
            index.saturating_add(1)
        };
        self.locator_choose(next, true, window, cx);
        true
    }

    fn locator_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.locator_search_with_selection(true, window, cx);
    }

    fn locator_search_with_selection(
        &mut self,
        preserve_selection: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.locator.search_task = Task::ready(());
        self.locator.search_cancel = None;
        self.locator.results_current = false;
        self.locator.streaming = false;
        self.locator.truncated = false;
        self.locator.skipped = 0;
        self.locator.busy = false;
        let mode = self.locator.mode;
        if mode == Mode::Projects {
            self.refresh_project_locator(cx);
            return;
        }
        let tab = self.locator_tab();
        let query = tab.query.clone();
        let skip_search =
            self.locator.line_command(tab) || (mode == Mode::Text && query.query.is_empty());
        self.locator.cancel_preview();
        if skip_search {
            self.locator.reset_preview();
            self.locator_set_items(Vec::new());
            self.clear_locator_hovered_row(cx);
            self.locator_tab_mut().selected = 0;
            self.locator.summary = (mode == Mode::Text).then_some(SearchSummary {
                needs_query: true,
                ..SearchSummary::default()
            });
            self.locator.error = None;
            self.notify_locator(cx);
            return;
        }
        if mode == Mode::Symbols {
            self.locator_search_symbols(query.query, preserve_selection, window, cx);
            return;
        }
        let repo = self.repository.clone();
        let references = self.locator.references.clone().map(|search| {
            let targets = self.reference_targets(cx);
            (search, targets)
        });
        let all_recent = self.locator_session().recent.clone();
        let open_files = if mode == Mode::Files {
            Arc::new(self.locator_open_files(&all_recent))
        } else {
            Arc::new(Vec::new())
        };
        let recent: Vec<PathBuf> = all_recent
            .into_iter()
            .filter(|path| !path.is_absolute() && !super::untitled::is_untitled(path))
            .collect();
        let paths = self.locator_session().paths.clone();
        let titles = self.locator_session().titles.clone();
        let probe = self.locator_session().probe.clone();
        let revision = self.locator_session().path_revision;
        let title_revision = self.locator_session().title_revision;
        let docs_view = self.view == WorkspaceView::Docs;
        let file_type = if docs_view {
            FileType::Markdown
        } else {
            FileType::All
        };
        let docs_seeded_catalog =
            (mode == Mode::Files && docs_view && self.docs_state.docs_tree_seeded).then(|| {
                for (path, title) in self.markdown_titles.cache.iter() {
                    if !path.is_absolute() {
                        titles.seed_known(
                            path.clone(),
                            title.as_ref().map(|s| s.to_string()),
                            title_revision,
                        );
                    }
                }
                (
                    self.docs_state.docs_tree.to_locator_catalog(),
                    self.docs_state.docs_tree_complete,
                )
            });
        let local_snapshot = (mode == Mode::Files
            && !docs_view
            && repo.as_ref().is_some_and(|repo| repo.ssh.is_none()))
        .then(|| paths.snapshot_fast(revision, self.repository_watch_active));
        if local_snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.needs_tier2)
        {
            self.start_locator_warm(None, true, window, cx);
        }
        let debounce = match mode {
            Mode::References => None,
            Mode::Files => {
                let warm = docs_seeded_catalog.is_some()
                    || local_snapshot
                        .as_ref()
                        .is_some_and(|snapshot| snapshot.catalog.is_some());
                (!warm).then_some(Duration::from_millis(40))
            }
            Mode::Text => Some(Duration::from_millis(180)),
            Mode::Symbols | Mode::Projects => unreachable!(),
        };
        let remote = repo
            .as_ref()
            .and_then(|repo| repo.ssh.as_ref())
            .filter(|ssh| {
                mode.has_scope()
                    && docs_seeded_catalog.is_none()
                    && ssh.supports_workspace_locator()
            })
            .map(|ssh| (ssh.clone(), next_search_id()));
        let mut continuation = None;
        let mut wait_for_background = false;
        let source = self.locator.source.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let started = Arc::new(AtomicBool::new(false));
        self.locator.search_cancel = Some(CancelSearch {
            local: cancelled.clone(),
            started: started.clone(),
            remote: remote.clone(),
        });
        self.locator.busy = true;
        self.locator.search_task = cx.spawn_in(window, async move |this, cx| {
            if let Some(delay) = debounce {
                cx.background_executor().timer(delay).await;
            }
            started.store(true, Ordering::SeqCst);
            if cancelled.load(Ordering::SeqCst) {
                return;
            }
            let result = if let Some((search, targets)) = references {
                async {
                    let targets = targets?;
                    let locations = search
                        .document
                        .references(search.text, search.offset, search.include_declaration)
                        .await?;
                    let local_source = source.as_ref().is_some_and(|path| path.is_absolute());
                    Ok(reference_entries(
                        repo.as_deref(),
                        local_source,
                        locations,
                        targets,
                    ))
                }
                .await
            } else if let Some(repo) = repo {
                if mode == Mode::Files {
                    let cancelled = cancelled.clone();
                    let include_directories = repo
                        .ssh
                        .as_ref()
                        .is_none_or(|ssh| ssh.supports_locator_directories());
                    let query = FileQuery {
                        query: query.query,
                        scope: query.scope,
                        recent,
                        file_type,
                        include_directories,
                    };
                    let merge_query = FileQuery {
                        query: query.query.clone(),
                        scope: query.scope.clone(),
                        recent: Vec::new(),
                        file_type: query.file_type,
                        include_directories: query.include_directories,
                    };
                    let page: Result<_> = cx
                        .background_spawn(async move {
                            let cancelled = || cancelled.load(Ordering::Relaxed);
                            if let Some((catalog, docs_complete)) = docs_seeded_catalog {
                                let probe = repo.ssh.is_none().then_some(probe);
                                let mut search = Box::new(
                                    FileSearch::new(
                                        catalog,
                                        query,
                                        titles,
                                        title_revision,
                                        &cancelled,
                                    )?
                                    .with_probe(probe, !docs_complete),
                                );
                                let page = search.next_page(&repo, &cancelled)?;
                                let merged = locator::merge_open_file_hits(
                                    page.results,
                                    &open_files,
                                    &merge_query,
                                )?;
                                let more = page.indexing.then(|| {
                                    SearchContinuation::Files(FileContinuation {
                                        kind: FileContinuationKind::Local(repo, search),
                                        query: merge_query,
                                        open_files,
                                    })
                                });
                                Ok((map_results(merged, Entry::file_hit), more, !docs_complete))
                            } else if let Some((ssh, id)) = remote {
                                if ssh.supports_markdown_titles() {
                                    let page: FileSearchPage =
                                        ssh.call(Request::SearchWorkspaceFilesWithTitles {
                                            id,
                                            revision,
                                            query,
                                        })?;
                                    let merged = locator::merge_open_file_hits(
                                        page.results,
                                        &open_files,
                                        &merge_query,
                                    )?;
                                    let more = page.indexing.then(|| {
                                        SearchContinuation::Files(FileContinuation {
                                            kind: FileContinuationKind::Remote(ssh, id),
                                            query: merge_query,
                                            open_files,
                                        })
                                    });
                                    Ok((map_results(merged, Entry::file_hit), more, false))
                                } else {
                                    let result: Results<PathBuf> =
                                        ssh.call(Request::SearchWorkspaceFiles {
                                            id,
                                            revision,
                                            query,
                                        })?;
                                    let hits = map_results(result, |path| FileHit {
                                        path,
                                        title: None,
                                        directory: false,
                                    });
                                    let merged = locator::merge_open_file_hits(
                                        hits,
                                        &open_files,
                                        &merge_query,
                                    )?;
                                    Ok((map_results(merged, Entry::file_hit), None, false))
                                }
                            } else if repo.ssh.is_some() {
                                let paths = paths.load(&repo, revision, &cancelled)?;
                                let result = locator::search_files(&paths, &query, cancelled)?;
                                let hits = map_results(result, |path| FileHit {
                                    path,
                                    title: None,
                                    directory: false,
                                });
                                let merged =
                                    locator::merge_open_file_hits(hits, &open_files, &merge_query)?;
                                Ok((map_results(merged, Entry::file_hit), None, false))
                            } else {
                                let snapshot = local_snapshot.expect("local files snapshot");
                                let (catalog, incomplete_or_capped) = match snapshot.catalog {
                                    Some(catalog) => {
                                        (catalog, !snapshot.complete || snapshot.capped)
                                    }
                                    None => {
                                        (paths.ensure_tier1(&repo, revision, &cancelled)?, true)
                                    }
                                };
                                let mut search = Box::new(
                                    FileSearch::new(
                                        catalog,
                                        query,
                                        titles,
                                        title_revision,
                                        &cancelled,
                                    )?
                                    .with_probe(Some(probe), incomplete_or_capped),
                                );
                                let page = search.next_page(&repo, &cancelled)?;
                                let merged = locator::merge_open_file_hits(
                                    page.results,
                                    &open_files,
                                    &merge_query,
                                )?;
                                let more = page.indexing.then(|| {
                                    SearchContinuation::Files(FileContinuation {
                                        kind: FileContinuationKind::Local(repo, search),
                                        query: merge_query,
                                        open_files,
                                    })
                                });
                                Ok((
                                    map_results(merged, Entry::file_hit),
                                    more,
                                    snapshot.needs_tier2,
                                ))
                            }
                        })
                        .await;
                    page.map(|(result, more, background)| {
                        continuation = more;
                        wait_for_background = background;
                        result
                    })
                } else if mode == Mode::Text {
                    let cancelled = cancelled.clone();
                    let page: Result<_> = cx
                        .background_spawn(async move {
                            let cancelled = || cancelled.load(Ordering::Relaxed);
                            let (hits, more) = if let Some((ssh, id)) = remote {
                                let hits: Results<TextHit> =
                                    ssh.call(Request::SearchWorkspaceText {
                                        id,
                                        revision,
                                        query,
                                        file_type,
                                    })?;
                                let more = hits.truncated.then_some(SearchContinuation::Text(
                                    TextContinuation::Remote(ssh, id),
                                ));
                                (hits, more)
                            } else if let Some(ssh) = &repo.ssh {
                                anyhow::ensure!(
                                    matches!(file_type, FileType::All) && ssh.supports_locator(),
                                    t!("locator.upgrade_helper")
                                );
                                (ssh.call(Request::Locator(query))?, None)
                            } else {
                                let paths = paths.load(&repo, revision, &cancelled)?;
                                let mut search =
                                    Box::new(TextSearch::new(paths, &query, file_type, cancelled)?);
                                let hits = search.next_page(&repo, cancelled)?;
                                let more = hits.truncated.then_some(SearchContinuation::Text(
                                    TextContinuation::Local(repo, search),
                                ));
                                (hits, more)
                            };
                            Ok((text_entries(hits), more))
                        })
                        .await;
                    page.map(|(result, more)| {
                        continuation = more;
                        result
                    })
                } else {
                    unreachable!()
                }
            } else {
                Err(anyhow::anyhow!(t!("locator.unavailable")))
            };
            let updated = this.update_in(cx, |this, window, cx| {
                let result = if mode == Mode::References && !this.reference_source_is_current(cx) {
                    Err(anyhow::anyhow!(t!("lsp.references_source_changed")))
                } else {
                    result
                };
                this.locator.busy = false;
                let waiting = wait_for_background
                    && if docs_view {
                        !this.docs_state.docs_tree_complete
                    } else {
                        this.locator.warm_revision.is_some()
                    };
                this.locator.streaming = continuation.is_some() || waiting;
                if continuation.is_none() {
                    this.locator_disarm_remote_cancel();
                }
                this.locator_apply_search_page(result, true, preserve_selection, window, cx);
            });
            if updated.is_err() {
                return;
            }
            while let Some(search) = continuation {
                if cancelled.load(Ordering::Relaxed) {
                    break;
                }
                let cancelled = cancelled.clone();
                let page = cx
                    .background_spawn(async move {
                        search.next_page(|| cancelled.load(Ordering::Relaxed))
                    })
                    .await;
                let (replace, result, more) = match page {
                    Ok((replace, result, more)) => (replace, Ok(result), more),
                    Err(error) => (false, Err(error), None),
                };
                continuation = more;
                if this
                    .update_in(cx, |this, window, cx| {
                        let still_waiting_docs =
                            mode == Mode::Files && docs_view && !this.docs_state.docs_tree_complete;
                        let still_waiting_tier2 = mode == Mode::Files
                            && !docs_view
                            && this.locator.warm_revision.is_some();
                        this.locator.streaming =
                            continuation.is_some() || still_waiting_docs || still_waiting_tier2;
                        if continuation.is_none() {
                            this.locator_disarm_remote_cancel();
                        }
                        this.locator_apply_search_page(result, replace, true, window, cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        self.notify_locator(cx);
    }

    fn locator_apply_search_page(
        &mut self,
        result: Result<Results<Entry>>,
        replace: bool,
        preserve_selection: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                let message = error.to_string();
                if let Some(pending) = &mut self.locator.pending
                    && pending.next.items.is_some()
                {
                    pending.next.error = Some(message);
                } else {
                    self.locator.error = Some(message);
                }
                self.locator_update_summary();
                self.notify_locator(cx);
                return;
            }
        };
        self.warm_markdown_titles_from_locator(&result.items);
        self.locator.skipped += result.skipped;
        self.locator.truncated =
            result.truncated && (self.locator.mode == Mode::Files || !self.locator.streaming);
        if !replace {
            if let Some(items) = self
                .locator
                .pending
                .as_mut()
                .and_then(|pending| pending.next.items.as_mut())
            {
                items.extend(result.items);
                return;
            }
            if self.locator.results_current {
                self.locator_push_rows(result.items);
                self.locator_update_summary();
                self.notify_locator_results_and_footer(cx);
                return;
            }
        }
        if result.items.is_empty() && self.locator.streaming {
            return;
        }
        let preserve_selection = preserve_selection
            || (result.items.len() == self.locator.items.len()
                && result
                    .items
                    .iter()
                    .zip(&self.locator.items)
                    .all(|(new, old)| new.same_result(old)));
        let old_index = self.locator_requested_index();
        let selected = if preserve_selection {
            self.locator_requested_entry()
                .and_then(|old| result.items.iter().position(|entry| entry.same_result(old)))
                .unwrap_or(old_index)
        } else {
            0
        };
        self.locator_present(
            Presentation {
                items: Some(result.items),
                selected,
                reveal: preserve_selection && selected != old_index,
                reset_scroll: !preserve_selection,
                error: None,
            },
            window,
            cx,
        );
    }

    fn warm_markdown_titles_from_locator(&mut self, items: &[Entry]) {
        for item in items {
            if !item.path.is_absolute()
                && !super::untitled::is_untitled(&item.path)
                && item.title.is_some()
                && docs::is_markdown(&item.path)
                && !self.files.contains_key(&item.path)
            {
                self.markdown_titles
                    .set_known(item.path.clone(), item.title.clone());
            }
        }
    }

    fn locator_disarm_remote_cancel(&mut self) {
        if let Some(cancel) = &mut self.locator.search_cancel {
            cancel.remote = None;
        }
    }

    fn reference_source_is_current(&self, cx: &App) -> bool {
        self.locator.references.as_ref().is_some_and(|search| {
            self.locator
                .source
                .as_ref()
                .and_then(|path| self.files.get(path))
                .is_some_and(|file| {
                    !file.missing
                        && file
                            .language_server
                            .as_ref()
                            .is_some_and(|server| Arc::ptr_eq(&server.document, &search.document))
                        && file.editor.read(cx).text() == &search.text
                })
        })
    }

    fn reference_targets(&self, cx: &App) -> Result<HashMap<PathBuf, Rope>> {
        anyhow::ensure!(
            self.reference_source_is_current(cx),
            t!("lsp.references_source_changed")
        );
        let source = self.locator.source.as_ref().unwrap();
        let project = &self.files[source].server_project.as_ref().unwrap().key;
        Ok(self
            .files
            .values()
            .filter(|file| !file.path.is_absolute() || source.is_absolute())
            .map(|file| {
                let document = file.language_server.as_ref().filter(|_| {
                    file.server_project
                        .as_ref()
                        .is_some_and(|file| &file.key == project)
                });
                let text = if let Some(server) = document {
                    let text = file.editor.read(cx).text().clone();
                    if &file.path != source {
                        server.document.changed(text.clone());
                    }
                    text
                } else {
                    file.saved.clone()
                };
                (file.path.clone(), text)
            })
            .collect())
    }

    fn append_locator_rows(&mut self, items: Vec<Entry>) {
        let locator = &mut self.locator;
        for entry in items {
            let index = locator.items.len();
            if locator.mode == Mode::Text
                && locator
                    .items
                    .last()
                    .is_none_or(|last| last.path != entry.path)
            {
                locator.rows.push(ResultRow::Heading(index));
            }
            locator.entry_rows.push(locator.rows.len());
            locator.rows.push(ResultRow::Entry(index));
            locator.items.push(entry);
        }
    }

    fn locator_push_rows(&mut self, items: Vec<Entry>) {
        let start = self.locator.rows.len();
        self.append_locator_rows(items);
        let end = self.locator.rows.len();
        if end > start {
            let hints: Vec<Pixels> = self.locator.rows[start..end]
                .iter()
                .map(|row| row_height_hint(*row, &self.locator.items))
                .collect();
            self.locator_tab()
                .list_state
                .splice_with_height_hints(start..start, hints);
        }
    }

    fn locator_search_symbols(
        &mut self,
        query: String,
        preserve_selection: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.locator.symbol_selected = false;
        let source = self.locator.source.clone();
        let lsp = source
            .as_ref()
            .and_then(|path| self.files.get(path))
            .filter(|file| !file.missing)
            .and_then(|file| {
                Some((
                    file.language_server.as_ref()?.document.clone(),
                    file.editor.read(cx).text().clone(),
                ))
            });
        let Some(((repo, source), (document, text))) =
            self.repository.clone().zip(source.clone()).zip(lsp)
        else {
            self.locator.error = Some(if source.is_some() {
                t!("locator.unavailable").into_owned()
            } else {
                t!("locator.needs_file").into_owned()
            });
            self.notify_locator(cx);
            return;
        };
        let has_document = document.supports_locator_symbols(false);
        let has_workspace = document.supports_locator_symbols(true);
        let query = query.trim().to_owned();
        let search_workspace = has_workspace && !query.is_empty();
        let mut pending = usize::from(has_document) + usize::from(search_workspace);
        if pending == 0 {
            self.locator.error = Some(if has_workspace {
                t!("locator.query_required").into_owned()
            } else {
                t!("locator.unavailable").into_owned()
            });
            self.notify_locator(cx);
            return;
        }

        self.locator.busy = true;
        let previous = preserve_selection
            .then(|| self.locator.items.get(self.locator_tab().selected).cloned())
            .flatten();
        self.locator.search_task = cx.spawn_in(window, async move |this, cx| {
            if !query.is_empty() {
                cx.background_executor()
                    .timer(Duration::from_millis(180))
                    .await;
            }
            let (send, receive) = async_channel::unbounded();
            let tasks =
                [(false, has_document), (true, search_workspace)].map(|(workspace, enabled)| {
                    enabled.then(|| {
                        let repo = repo.clone();
                        let source = source.clone();
                        let document = document.clone();
                        let text = text.clone();
                        let query = query.clone();
                        let send = send.clone();
                        cx.spawn(async move |_| {
                            let result = document
                                .locator_symbols(text, workspace.then_some(query))
                                .await
                                .and_then(|value| symbols(&repo, &source, workspace, value));
                            _ = send.try_send((workspace, result));
                        })
                    })
                });
            drop(send);
            let query = query.to_lowercase();
            let mut document_items = Vec::new();
            let mut workspace_items = Vec::new();
            let mut succeeded = false;
            let mut error = None;
            while let Ok((workspace, result)) = receive.recv().await {
                match result {
                    Ok(items) => {
                        succeeded = true;
                        if workspace {
                            workspace_items = items;
                        } else {
                            document_items = items;
                        }
                    }
                    Err(failure) => {
                        error.get_or_insert_with(|| failure.to_string());
                    }
                }
                pending -= 1;
                let items = merge_symbols(&source, &query, &document_items, &workspace_items);
                if this
                    .update_in(cx, |this, window, cx| {
                        this.locator.busy = pending > 0 && items.is_empty();
                        this.locator.streaming = pending > 0;
                        if pending == 0 && !succeeded {
                            this.locator.error = error.take();
                            this.notify_locator(cx);
                        } else if pending == 0 || !items.is_empty() {
                            this.locator_apply_symbols(items, previous.as_ref(), window, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
            drop(tasks);
        });
        self.notify_locator(cx);
    }

    fn locator_apply_symbols(
        &mut self,
        mut items: Vec<Entry>,
        previous: Option<&Entry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        const LIMIT: usize = 500;
        let old_index = self.locator_requested_index();
        let wanted = if self.locator.symbol_selected {
            self.locator_requested_entry()
        } else {
            previous
        };
        let mut selected = wanted
            .and_then(|wanted| items.iter().position(|item| same_symbol(item, wanted)))
            .unwrap_or(0);
        let reset_scroll = !self.locator.results_current && wanted.is_none();
        self.locator.truncated = items.len() > LIMIT;
        if selected >= LIMIT {
            items.swap(LIMIT - 1, selected);
            selected = LIMIT - 1;
        }
        items.truncate(LIMIT);
        self.locator_present(
            Presentation {
                items: Some(items),
                selected,
                reveal: old_index != selected,
                reset_scroll,
                error: None,
            },
            window,
            cx,
        );
    }

    fn locator_set_items(&mut self, items: Vec<Entry>) {
        let old_count = self.locator_tab().list_state.item_count();
        self.locator.rows.clear();
        self.locator.entry_rows.clear();
        self.locator.items.clear();
        self.append_locator_rows(items);
        if self.locator.rows.is_empty() {
            if old_count > 0 {
                self.locator_tab().list_state.reset(0);
            }
        } else {
            let hints: Vec<Pixels> = self
                .locator
                .rows
                .iter()
                .map(|row| row_height_hint(*row, &self.locator.items))
                .collect();
            self.locator_tab()
                .list_state
                .splice_with_height_hints(0..old_count, hints);
        }
    }

    fn clear_locator_results(&mut self) {
        self.locator_set_items(Vec::new());
    }

    fn locator_requested_index(&self) -> usize {
        let selected = self.locator_tab().selected;
        self.locator
            .pending
            .as_ref()
            .map_or(selected, |pending| pending.next.selected)
    }

    fn locator_requested_entry(&self) -> Option<&Entry> {
        self.locator
            .pending
            .as_ref()
            .map(|pending| &pending.target)
            .or_else(|| self.locator.items.get(self.locator_tab().selected))
    }

    fn locator_select(
        &mut self,
        index: usize,
        reveal: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = index.min(self.locator.items.len().saturating_sub(1));
        let mut next = Presentation {
            items: None,
            selected: index,
            reveal,
            reset_scroll: false,
            error: None,
        };
        if let Some(pending) = &mut self.locator.pending
            && let Some(items) = &pending.next.items
        {
            let Some(selected) = self.locator.items.get(index).and_then(|entry| {
                items
                    .iter()
                    .position(|candidate| candidate.same_result(entry))
            }) else {
                return;
            };
            next.selected = selected;
            next.items = pending.next.items.take();
            next.error = pending.next.error.take();
        }
        self.locator_present(next, window, cx);
    }

    fn locator_choose(
        &mut self,
        index: usize,
        reveal: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.locator.results_current {
            return;
        }
        if self.locator.mode == Mode::Symbols && !self.locator.items.is_empty() {
            self.locator.symbol_selected = true;
        }
        self.locator_select(index, reveal, window, cx);
    }

    fn locator_navigation_index(&self) -> usize {
        self.locator
            .pending
            .as_ref()
            .filter(|pending| pending.next.items.is_none())
            .map_or(self.locator_tab().selected, |pending| pending.next.selected)
    }

    fn locator_present(
        &mut self,
        mut next: Presentation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let items = next.items.as_ref().unwrap_or(&self.locator.items);
        next.selected = next.selected.min(items.len().saturating_sub(1));
        let Some(mut entry) = items.get(next.selected).cloned() else {
            if self.locator_preview_focused(window, cx) {
                self.locator
                    .inputs()
                    .query
                    .read(cx)
                    .focus_handle(cx)
                    .focus(window, cx);
            }
            self.locator.reset_preview();
            self.locator_commit(next, cx);
            return;
        };
        if let Some(pending) = &mut self.locator.pending {
            next.reset_scroll |= pending.next.reset_scroll;
            if pending.target.same_preview(&entry) {
                pending.next = next;
                return;
            }
        }
        self.locator.cancel_preview();
        if self.locator.results_current
            && self.locator.preview.is_some()
            && self
                .locator
                .preview_target
                .as_ref()
                .is_some_and(|old| old.same_preview(&entry))
        {
            self.locator_commit(next, cx);
            return;
        }
        self.locator.pending = Some(PendingPresentation {
            target: entry.clone(),
            next,
            open: false,
        });
        let repo = self.repository.clone();
        if entry.directory {
            let Some(repo) = repo else {
                self.locator_finish_preview(
                    Err(anyhow::anyhow!(t!("locator.unavailable"))),
                    window,
                    cx,
                );
                return;
            };
            if let Some(entries) = repo.children.get(&entry.path).cloned() {
                let preview = DirectoryPreviewContent::from_entries(entry.path, entries);
                self.locator_finish_preview(Ok(LoadedPreview::Directory(preview)), window, cx);
                return;
            }
            let dir_path = entry.path;
            self.locator.preview_task = cx.spawn_in(window, async move |this, cx| {
                let result = cx
                    .background_spawn(async move {
                        let mut listing = if let Some(ssh) = &repo.ssh {
                            ssh.call::<std::collections::BTreeMap<
                                    PathBuf,
                                    Vec<crate::repository::Entry>,
                                >>(Request::TreeDirectories(vec![dir_path.clone()]))?
                        } else {
                            crate::repository::files::scan_directories(
                                &repo.root,
                                vec![dir_path.clone()],
                            )?
                        };
                        let entries = listing.remove(&dir_path).unwrap_or_default();
                        Ok(LoadedPreview::Directory(
                            DirectoryPreviewContent::from_entries(dir_path, entries),
                        ))
                    })
                    .await;
                _ = this.update_in(cx, |this, window, cx| {
                    this.locator_finish_preview(result, window, cx)
                });
            });
            return;
        }
        let store = self.store.clone();
        let live_text = |workspace: &Workspace, path: &Path, cx: &App| {
            workspace
                .files
                .get(path)
                .map(|file| (file.editor.read(cx).text().clone(), file.is_dirty()))
        };
        let mut live = live_text(self, &entry.path, cx);
        let source_lsp = self
            .locator
            .source
            .as_ref()
            .and_then(|path| self.files.get(path))
            .and_then(|file| {
                Some((
                    file.language_server.as_ref()?.document.clone(),
                    file.editor.read(cx).text().clone(),
                ))
            });
        self.locator.preview_task = cx.spawn_in(window, async move |this, cx| {
            let result = async {
                if let Some(symbol) = &mut entry.symbol
                    && let Some(resolve) = symbol.resolve.take()
                {
                    let (document, text) =
                        source_lsp.ok_or_else(|| anyhow::anyhow!(t!("locator.unavailable")))?;
                    let value = document.resolve_locator_symbol(text, resolve).await?;
                    let location: SymbolLocation =
                        serde_json::from_value(value["location"].clone())?;
                    let path = repo
                        .as_ref()
                        .and_then(|repo| repo.source_path(location.uri.as_str()))
                        .ok_or_else(|| anyhow::anyhow!(t!("workspace.external_definition")))?;
                    live = this
                        .update_in(cx, |this, _, cx| live_text(this, &path, cx))
                        .ok()
                        .flatten();
                    entry.path = path;
                    symbol.position = Some(location.range);
                }
                anyhow::ensure!(
                    !entry.path.as_os_str().is_empty(),
                    t!("workspace.external_definition")
                );
                cx.background_spawn(async move {
                    let (text, draft, saved) = match live {
                        Some((text, draft)) => (text, draft, None),
                        None => {
                            let document = if let Some(repo) = &repo {
                                Document::open(repo, &entry.path, &store)
                            } else {
                                Document::open_local(&entry.path, &store)
                            };
                            let mut document = match document {
                                Ok(document) => document,
                                Err(error)
                                    if matches!(
                                        error.downcast_ref(),
                                        Some(crate::repository::FileReadIssue::TooLarge(_))
                                    ) && let Some(hit) = &entry.hit =>
                                {
                                    let text = Rope::from(hit.snippet.as_str());
                                    let range = Some(hit.mark.clone());
                                    return Ok(LoadedPreview::File(FilePreviewContent {
                                        entry,
                                        text,
                                        range,
                                        stale: false,
                                        snippet_only: true,
                                    }));
                                }
                                Err(error) => return Err(error),
                            };
                            let saved = (document.restored && entry.reference.is_some())
                                .then(|| Rope::from(document.saved_text.as_str()));
                            (document.into_rope(), document.restored, saved)
                        }
                    };
                    let stale = entry.hit.as_ref().is_some_and(|hit| {
                        locator::fingerprint(&text.to_string()) != hit.fingerprint
                    }) || entry.reference.as_ref().is_some_and(|reference| {
                        reference
                            .text
                            .as_ref()
                            .or(saved.as_ref())
                            .is_some_and(|expected| expected != &text)
                    });
                    anyhow::ensure!(!stale || draft, t!("locator.stale"));
                    let range = if stale { None } else { entry.range(&text) };
                    if entry.line().is_some() && !stale {
                        anyhow::ensure!(range.is_some(), t!("locator.stale"));
                    }
                    Ok(LoadedPreview::File(FilePreviewContent {
                        entry,
                        text,
                        range,
                        stale,
                        snippet_only: false,
                    }))
                })
                .await
            }
            .await;
            _ = this.update_in(cx, |this, window, cx| {
                this.locator_finish_preview(result, window, cx)
            });
        });
    }

    fn locator_finish_preview(
        &mut self,
        result: Result<LoadedPreview>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.locator.pending.take() else {
            return;
        };
        let preview_focused = self.locator_preview_focused(window, cx);
        self.locator.preview_target = Some(pending.target);
        self.locator.preview_error = None;
        match result {
            Ok(LoadedPreview::File(preview)) => {
                self.locator_show_file_preview(preview, window, cx);
            }
            Ok(LoadedPreview::Directory(preview)) => {
                self.locator.preview =
                    Some(Preview::Directory(DirectoryPreview::from_content(preview)));
            }
            Err(error) => {
                self.locator.preview = None;
                self.locator.preview_error = Some(error.to_string());
            }
        }
        if preview_focused && !self.locator_preview_focused(window, cx) {
            let focus = match &self.locator.preview {
                Some(Preview::File(preview)) => preview.editor.read(cx).focus_handle(cx),
                _ => self.locator.inputs().query.read(cx).focus_handle(cx),
            };
            focus.focus(window, cx);
        }
        self.locator_commit(pending.next, cx);
        if pending.open {
            self.locator_accept(window, cx);
        }
    }

    fn locator_show_file_preview(
        &mut self,
        preview: FilePreviewContent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let FilePreviewContent {
            entry,
            text,
            range,
            stale,
            snippet_only,
        } = preview;
        let line = if range.is_some() && !snippet_only {
            entry.line()
        } else {
            None
        };
        let color = cx.theme().accent.alpha(0.22);
        let decorations = || {
            range
                .clone()
                .map(|range| {
                    RangeDecoration::new(range)
                        .with_style(RangeDecorationStyle::Fill)
                        .with_color(color)
                })
                .into_iter()
                .collect::<Vec<_>>()
        };
        if let Some(Preview::File(preview)) = &mut self.locator.preview
            && preview.entry.path == entry.path
            && preview.text == text
            && preview.snippet_only == snippet_only
        {
            if preview.range != range {
                preview.decoration.set(decorations(), cx);
                if let Some(line) = line {
                    preview.editor.update(cx, |editor, cx| {
                        if editor
                            .visible_row_range()
                            .is_none_or(|rows| !rows.contains(&(line as usize)))
                        {
                            editor.scroll_to_projected_line(
                                line.saturating_sub(5) as usize,
                                px(0.),
                                cx,
                            );
                        }
                    });
                }
            }
            preview.entry = entry;
            preview.range = range;
            preview.stale = stale;
            return;
        }
        let language = if text.len() <= 300_000 {
            self.source_language(&entry.path, &text)
        } else {
            "text".into()
        };
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(language)
                .line_number(!snippet_only)
                .folding(false)
                .searchable(false)
                .soft_wrap(false)
                .default_file_text(text.clone())
        });
        let decoration = editor.update(cx, |editor, cx| {
            if let Some(line) = line {
                editor.scroll_to_projected_line(line.saturating_sub(5) as usize, px(0.), cx);
            }
            editor.create_range_decorations_collection(decorations(), cx)
        });
        self.locator.preview = Some(Preview::File(FilePreview {
            entry,
            text,
            range,
            stale,
            snippet_only,
            editor,
            decoration,
        }));
    }

    fn locator_commit(&mut self, next: Presentation, cx: &mut Context<Self>) {
        let items_replaced = next.items.is_some();
        let prev_top = if items_replaced && !next.reset_scroll && !next.reveal {
            Some(self.locator_tab().list_state.logical_scroll_top())
        } else {
            None
        };
        if let Some(items) = next.items {
            self.locator_set_items(items);
            self.locator.results_current = true;
            self.locator.error = next.error;
            self.clear_locator_hovered_row(cx);
        }
        let row = self.locator.entry_rows.get(next.selected).copied();
        let tab = self.locator_tab_mut();
        tab.selected = next.selected;
        if next.reset_scroll {
            tab.list_state.scroll_to(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
        } else if next.reveal
            && let Some(row) = row
        {
            tab.list_state.scroll_to_reveal_item(row);
        } else if let Some(prev_top) = prev_top {
            tab.list_state.scroll_to(prev_top);
        }
        self.locator_update_summary();
        self.notify_locator(cx);
    }

    fn locator_accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.locator.mode == Mode::Projects {
            if let Some(index) = self.locator.projects.selected_worktree() {
                self.open_locator_project(index, window, cx);
            }
            return;
        }
        if self.locator.mode == Mode::References && !self.reference_source_is_current(cx) {
            self.locator.error = Some(t!("lsp.references_source_changed").into_owned());
            self.notify_locator(cx);
            return;
        }
        let query = self.locator_tab().query.query.clone();
        if self.locator.line_command(self.locator_tab()) {
            self.locator_goto_line(&query, window, cx);
            return;
        }
        if !self.locator.results_current {
            return;
        }
        self.record_locator_history(true, window, cx);
        if self.locator.mode == Mode::Symbols && !self.locator.items.is_empty() {
            self.locator.symbol_selected = true;
        }
        if let Some(pending) = &mut self.locator.pending {
            if pending.next.items.is_none() {
                pending.open = true;
            }
            return;
        }
        if self.locator.mode == Mode::Files {
            let selected = self.locator_tab().selected;
            if let Some(entry) = self.locator.items.get(selected).cloned() {
                if entry.directory {
                    self.locator_reveal_row(selected, window, cx);
                } else {
                    self.locator_open_target(entry.path, None, None, window, cx);
                }
            }
            return;
        }
        let Some(Preview::File(preview)) = &self.locator.preview else {
            return;
        };
        if preview.stale {
            self.locator.error = Some(t!("locator.stale").into_owned());
            self.notify_locator(cx);
            return;
        }
        let path = preview.entry.path.clone();
        let position = if let Some(hit) = &preview.entry.hit {
            Some((hit.range.clone(), hit.fingerprint))
        } else {
            preview
                .range
                .clone()
                .map(|range| (range, locator::fingerprint(&preview.text.to_string())))
        };
        let paged_line = preview.entry.hit.as_ref().map(|hit| hit.line);
        self.locator_open_target(path, position, paged_line, window, cx);
    }

    fn locator_goto_line(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, position)) = self.locator.source.clone().zip(parse_position(query)) else {
            self.locator_line_error(cx);
            return;
        };
        if let Some(file) = self
            .files
            .get(&path)
            .filter(|_| self.view == WorkspaceView::Editor)
        {
            let text = file.editor.read(cx).text();
            if let Some(target) = position_range(text, position) {
                self.locator_open_target(path, Some(target), None, window, cx);
            } else {
                self.locator_line_error(cx);
            }
        } else if self.view == WorkspaceView::Docs && !self.locator.line_jump_pending {
            let repo = self.repository.as_ref().unwrap().clone();
            self.locator.line_jump_pending = true;
            self.locator.preview_task = cx.spawn_in(window, async move |this, cx| {
                let (path, target) = cx
                    .background_spawn(async move {
                        let target = Document::read(&repo, &path).ok().and_then(|doc| {
                            position_range(&Rope::from(doc.text.as_str()), position)
                        });
                        (path, target)
                    })
                    .await;
                _ = this.update_in(cx, |this, window, cx| {
                    this.locator.line_jump_pending = false;
                    if let Some(target) = target {
                        this.locator_open_target(path, Some(target), None, window, cx);
                    } else {
                        this.locator_line_error(cx);
                    }
                });
            });
        }
    }

    fn locator_line_error(&mut self, cx: &mut Context<Self>) {
        self.locator.error = Some(t!("locator.line_invalid").into_owned());
        self.notify_locator(cx);
    }

    fn locator_open_target(
        &mut self,
        path: PathBuf,
        position: Option<(Range<usize>, [u8; 32])>,
        paged_line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view == WorkspaceView::Docs && !docs::is_markdown(&path) {
            return;
        }
        if self.view != WorkspaceView::Docs
            && let Some((_, fingerprint)) = &position
            && self.files.get(&path).is_some_and(|file| {
                locator::fingerprint(&file.editor.read(cx).text().to_string()) != *fingerprint
            })
        {
            self.locator.error = Some(t!("locator.stale").into_owned());
            self.notify_locator(cx);
            return;
        }
        let from = self.locator.history_origin.take();
        self.close_locator(false, window, cx);
        self.focus.focus(window, cx);
        if self.view == WorkspaceView::Docs {
            self.open_doc_request(
                path,
                None,
                position,
                None,
                Some(super::DocumentNavigation::Record(from)),
                window,
                cx,
            );
            self.focus_document_content(window, cx);
        } else {
            self.switch_view(WorkspaceView::Editor, window, cx);
            self.request_file(
                path,
                FileOpen::Locate {
                    position,
                    paged_line,
                    from,
                },
                window,
                cx,
            );
        }
    }
}

fn text_entries(result: Results<TextHit>) -> Results<Entry> {
    map_results(result, |hit| {
        let mut entry = Entry::file(hit.path.clone());
        entry.hit = Some(Arc::new(hit));
        entry
    })
}

fn map_results<A, B>(result: Results<A>, map: impl FnMut(A) -> B) -> Results<B> {
    Results {
        items: result.items.into_iter().map(map).collect(),
        truncated: result.truncated,
        skipped: result.skipped,
    }
}

fn reference_entries(
    repo: Option<&Repository>,
    local_source: bool,
    locations: Vec<SymbolLocation>,
    targets: HashMap<PathBuf, Rope>,
) -> Results<Entry> {
    let mut seen = HashSet::new();
    let mut skipped = 0;
    let mut items = Vec::new();
    for location in locations {
        let Some(path) = Workspace::language_source_path(repo, location.uri.as_str(), local_source)
        else {
            skipped += 1;
            continue;
        };
        let range = location.range;
        if range.start > range.end || !seen.insert((path.clone(), range)) {
            continue;
        }
        let reference = Reference {
            range,
            text: targets.get(&path).cloned(),
        };
        items.push(Entry {
            reference: Some(reference),
            ..Entry::file(path)
        });
    }
    items.sort_by(|a, b| {
        let a = (
            &a.path,
            a.reference.as_ref().map(|reference| reference.range.start),
        );
        let b = (
            &b.path,
            b.reference.as_ref().map(|reference| reference.range.start),
        );
        a.cmp(&b)
    });
    let truncated = items.len() > 500;
    items.truncate(500);
    Results {
        items,
        truncated,
        skipped,
    }
}

fn position_range(text: &Rope, position: Position) -> Option<(Range<usize>, [u8; 32])> {
    let position = lsp::editor_position(text, position)?;
    let line = text.slice_line(position.line as usize);
    let max_column = line.chars().count()
        - usize::from(line.get_char(line.len_chars().saturating_sub(1)) == Ok('\n'));
    if position.character as usize > max_column {
        return None;
    }
    let start = text.position_to_offset(&position);
    Some((start..start, locator::fingerprint(&text.to_string())))
}

fn parse_position(query: &str) -> Option<Position> {
    let (line, column) = query
        .strip_prefix(':')?
        .split_once(':')
        .unwrap_or((&query[1..], "1"));
    if ![line, column]
        .into_iter()
        .all(|part| part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return None;
    }
    Some(Position::new(
        line.parse::<u32>().ok()?.checked_sub(1)?,
        column.parse::<u32>().ok()?.checked_sub(1)?,
    ))
}

fn symbols(repo: &Repository, path: &Path, workspace: bool, value: Value) -> Result<Vec<Entry>> {
    fn nested(
        items: &mut Vec<Entry>,
        path: &Path,
        symbol: DocumentSymbol,
        container: &str,
        depth: usize,
    ) {
        let name = symbol.name;
        items.push(Entry {
            symbol: Some(Symbol {
                name: name.clone(),
                container: container.to_owned(),
                kind: serde_json::to_value(symbol.kind)
                    .unwrap()
                    .as_u64()
                    .unwrap_or_default(),
                depth,
                position: Some(symbol.selection_range),
                resolve: None,
            }),
            ..Entry::file(path.to_owned())
        });
        let children = symbol.children.unwrap_or_default();
        for child in children {
            nested(items, path, child, &name, depth + 1);
        }
    }
    let mut items = Vec::new();
    for value in value.as_array().into_iter().flatten() {
        if !workspace && value.get("selectionRange").is_some() {
            nested(
                &mut items,
                path,
                serde_json::from_value(value.clone())?,
                "",
                0,
            );
            continue;
        }
        let location = &value["location"];
        let uri = location["uri"].as_str().unwrap_or_default();
        let Some(path) = repo.source_path(uri) else {
            continue;
        };
        let position = serde_json::from_value(location["range"].clone()).ok();
        let resolve = (workspace && position.is_none()).then(|| value.clone());
        let symbol = if let Ok(flat) = serde_json::from_value::<SymbolInformation>(value.clone()) {
            Symbol {
                name: flat.name,
                container: flat.container_name.unwrap_or_default(),
                kind: value["kind"].as_u64().unwrap_or_default(),
                depth: 0,
                position,
                resolve,
            }
        } else {
            let Some(name) = value["name"].as_str() else {
                continue;
            };
            Symbol {
                name: name.to_owned(),
                container: value["containerName"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                kind: value["kind"].as_u64().unwrap_or_default(),
                depth: 0,
                position,
                resolve,
            }
        };
        items.push(Entry {
            symbol: Some(symbol),
            ..Entry::file(path)
        });
    }
    Ok(items)
}

fn symbol_match(symbol: &Symbol, query: &str) -> u8 {
    let name = symbol.name.to_lowercase();
    if name == query {
        return 0;
    }
    let qualified = format!("{}.{}", symbol.container.to_lowercase(), name);
    if !symbol.container.is_empty() && qualified == query {
        0
    } else if name.starts_with(query) {
        1
    } else if name.contains(query) {
        2
    } else if qualified.contains(query) {
        3
    } else {
        4
    }
}

fn same_symbol(left: &Entry, right: &Entry) -> bool {
    left.path == right.path
        && left
            .symbol
            .as_ref()
            .zip(right.symbol.as_ref())
            .is_some_and(
                |(left, right)| match (left.location_key(), right.location_key()) {
                    (Some(left), Some(right)) => left == right,
                    _ => left == right,
                },
            )
}

fn merge_symbols(
    source: &Path,
    query: &str,
    document: &[Entry],
    workspace: &[Entry],
) -> Vec<Entry> {
    if query.is_empty() {
        let mut items = document.to_vec();
        items.sort_by_key(|item| {
            item.symbol
                .as_ref()
                .and_then(|symbol| symbol.position)
                .map(|range| range.start)
        });
        return items;
    }
    let mut seen = HashSet::new();
    let mut matches = Vec::new();
    for (workspace, entries) in [(false, document), (true, workspace)] {
        for item in entries {
            let symbol = item.symbol.as_ref().expect("symbol result");
            let quality = symbol_match(symbol, query);
            if (workspace || quality < 4)
                && symbol
                    .location_key()
                    .is_none_or(|key| seen.insert((&item.path, key)))
            {
                matches.push((quality, item.path != source, item));
            }
        }
    }
    matches.sort_by_key(|(quality, outside, _)| (*quality, *outside));
    matches
        .into_iter()
        .map(|(_, _, item)| item.clone())
        .collect()
}

impl Workspace {
    fn resize_locator(
        &mut self,
        pointer: Point<Pixels>,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(resize) = &mut self.locator.resizing else {
            return;
        };
        let geometry = LocatorGeometry::new(viewport, self.locator.layout, self.locator.position);
        let delta = pointer - resize.pointer;
        let change = match resize.target {
            ResizeTarget::Panel(start) => {
                let size = super::resize_from_corner(
                    start,
                    delta,
                    point(
                        viewport.width - LOCATOR_MARGIN,
                        viewport.height - LOCATOR_MARGIN,
                    ),
                    size(px(440.), px(320.)),
                );
                if size == geometry.bounds.size {
                    return;
                }
                self.locator.position = Some(start.origin);
                LocatorLayoutChange::Size(Some((size.width.as_f32(), size.height.as_f32())))
            }
            ResizeTarget::Divider(start) => {
                let Some(left) = geometry.split else {
                    return;
                };
                let width = geometry.bounds.size.width;
                let target = LocatorGeometry::clamp_split(width, start + delta.x);
                if target == left {
                    return;
                }
                LocatorLayoutChange::Split(Some(target / width))
            }
        };
        resize.change = Some(change);
        self.apply_locator_layout(change, cx);
    }

    fn apply_locator_layout(&mut self, change: LocatorLayoutChange, cx: &mut Context<Self>) {
        match change {
            LocatorLayoutChange::Size(size) => self.locator.layout.size = size,
            LocatorLayoutChange::Split(split) => self.locator.layout.split = split,
        }
        self.notify_locator(cx);
    }

    fn save_locator_layout(&self, change: LocatorLayoutChange) {
        if let Err(error) = self.store.save_locator_layout(change) {
            eprintln!("Could not save Locator layout: {error:#}");
        }
    }

    fn finish_locator_resize(&mut self) {
        if let Some(change) = self
            .locator
            .resizing
            .take()
            .and_then(|resize| resize.change)
        {
            self.save_locator_layout(change);
        }
    }

    fn locator_popup(
        &self,
        workspace: WeakEntity<Self>,
        window: &Window,
        cx: &App,
        colors: Palette,
    ) -> impl IntoElement {
        let locator = &self.locator;
        let mode = locator.mode;
        let references = mode == Mode::References;
        let projects = mode == Mode::Projects;
        let tab = self.locator_tab();
        let line_only = locator.line_command(tab);
        let viewport = window.viewport_size();
        let geometry = LocatorGeometry::new(viewport, locator.layout, locator.position);
        let bounds = geometry.bounds;
        let origin = bounds.origin;
        let Size { width, height } = bounds.size;
        let narrow = geometry.split.is_none();
        let inputs = locator.inputs();
        let press_resize = |target| {
            let workspace = workspace.clone();
            move |event: &MouseDownEvent, _: &mut Window, cx: &mut App| {
                _ = workspace.update(cx, |this, _| {
                    this.locator.resizing = Some(LocatorResize {
                        target,
                        pointer: event.position,
                        change: None,
                    });
                });
            }
        };
        let start_resize = {
            let workspace = workspace.clone();
            move |window: &mut Window, cx: &mut App| {
                let _ = workspace.update(cx, |this, cx| {
                    this.resize_locator(window.mouse_position(), window.viewport_size(), cx);
                });
                cx.new(|_| LocatorResizeDrag)
            }
        };
        let reset_layout = |change| {
            let workspace = workspace.clone();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                _ = workspace.update(cx, |this, cx| {
                    this.apply_locator_layout(change, cx);
                    this.save_locator_layout(change);
                });
            }
        };
        let popup = v_flex()
            .id("locator")
            .relative()
            .debug_selector(|| "locator-panel".into())
            .key_context(if references {
                "Locator"
            } else {
                "Locator LocatorTabs"
            })
            .role(Role::Dialog)
            .aria_label(if references {
                mode.label()
            } else {
                t!("locator.title").into_owned().into()
            })
            .track_focus(&inputs.panel_focus)
            .tab_group()
            .occlude()
            .capture_action({
                let workspace = workspace.clone();
                move |action: &NavigateLocator, window, cx| {
                    _ = workspace.update(cx, |this, cx| {
                        this.locator_navigate(action, window, cx);
                    });
                }
            })
            .on_mouse_down_out({
                let workspace = workspace.clone();
                move |_, window, cx| {
                    _ = workspace.update(cx, |this, cx| {
                        this.close_locator(true, window, cx);
                        cx.stop_propagation();
                    });
                }
            })
            .capture_action({
                let workspace = workspace.clone();
                move |_: &gpui_component::input::Escape, window, cx| {
                    _ = workspace.update(cx, |this, cx| {
                        if !this.locator_composing(window, cx) {
                            this.close_locator(true, window, cx);
                            cx.stop_propagation();
                        }
                    });
                }
            })
            .capture_action({
                let workspace = workspace.clone();
                move |_: &gpui_component::input::MoveDown, window, cx| {
                    _ = workspace.update(cx, |this, cx| {
                        if this.navigate_locator_results(false, window, cx) {
                            cx.stop_propagation();
                        }
                    });
                }
            })
            .capture_action({
                let workspace = workspace.clone();
                move |_: &gpui_component::input::MoveUp, window, cx| {
                    _ = workspace.update(cx, |this, cx| {
                        if this.navigate_locator_results(true, window, cx) {
                            cx.stop_propagation();
                        }
                    });
                }
            })
            .capture_key_down({
                let workspace = workspace.clone();
                move |event: &KeyDownEvent, window, cx| {
                    _ = workspace.update(cx, |this, cx| {
                        if this.locator_composing(window, cx) {
                            return;
                        }
                        let key = event.keystroke.key.as_str();
                        if projects
                            && event.keystroke.modifiers == Modifiers::alt()
                            && matches!(key, "up" | "down")
                        {
                            this.move_project_worktree(key == "up", cx);
                            window.prevent_default();
                            cx.stop_propagation();
                            return;
                        }
                        if event.keystroke.modifiers == Modifiers::alt()
                            && matches!(key, "up" | "down")
                            && this.locator_text_query_focused(window, cx)
                        {
                            this.navigate_locator_history(key == "up", window, cx);
                            window.prevent_default();
                            cx.stop_propagation();
                            return;
                        }
                        if !this.locator.results_current {
                            return;
                        }
                        if !this.standalone_state.standalone
                            && super::shortcuts::matches("locator.reveal", &event.keystroke, cx)
                        {
                            let selected = this.locator_tab().selected;
                            if this.locator.items.get(selected).is_some_and(|entry| {
                                !entry.path.is_absolute()
                                    && !super::untitled::is_untitled(&entry.path)
                            }) {
                                window.prevent_default();
                                cx.stop_propagation();
                                this.locator_reveal_row(selected, window, cx);
                            }
                        }
                    });
                }
            })
            .on_key_down({
                let workspace = workspace.clone();
                move |event: &KeyDownEvent, window, cx| {
                    _ = workspace.update(cx, |this, cx| {
                        if this.locator_composing(window, cx)
                            || (this.locator.mode == Mode::Text
                                && event.keystroke.modifiers.modified())
                        {
                            return;
                        }
                        match event.keystroke.key.as_str() {
                            "escape" => this.close_locator(true, window, cx),
                            "enter"
                                if references
                                    && this.locator.inputs().panel_focus.is_focused(window)
                                    || this.locator.inputs().results_focus.is_focused(window)
                                    || this
                                        .locator
                                        .inputs()
                                        .project_results_focus
                                        .is_focused(window)
                                    || this
                                        .locator
                                        .inputs()
                                        .project_worktrees_focus
                                        .is_focused(window) =>
                            {
                                this.locator_accept(window, cx)
                            }
                            "j" | "k"
                                if projects
                                    && this.config.current().keyboard.vim_mode
                                    && event.keystroke.modifiers == Modifiers::none()
                                    && this
                                        .locator
                                        .inputs()
                                        .project_results_focus
                                        .is_focused(window) =>
                            {
                                this.move_project_selection(event.keystroke.key == "k", cx);
                            }
                            "up" if this.navigate_locator_results(true, window, cx) => {}
                            "down" if this.navigate_locator_results(false, window, cx) => {}
                            _ => return,
                        }
                        window.prevent_default();
                        cx.stop_propagation();
                    });
                }
            })
            .w(width)
            .when(!line_only, |popup| popup.h(height))
            .max_h(height)
            .rounded(px(12.))
            .overflow_hidden()
            .border_1()
            .border_color(colors.surface.alpha(0.55))
            .shadow_lg()
            .text_size(px(13.))
            .child(inputs.header.clone())
            .when(projects, |popup| {
                popup.child(
                    div()
                        .flex()
                        .flex_1()
                        .min_h_0()
                        .relative()
                        .overflow_hidden()
                        .child(
                            div()
                                .partial_repaint()
                                .flex_1()
                                .h_full()
                                .min_w_0()
                                .min_h_0()
                                .child(
                                    inputs
                                        .projects_repo
                                        .clone()
                                        .cached_movable(div().size_full().style().clone()),
                                ),
                        )
                        .child(
                            div()
                                .partial_repaint()
                                .flex_1()
                                .h_full()
                                .min_w_0()
                                .min_h_0()
                                .child(
                                    inputs
                                        .projects_worktree
                                        .clone()
                                        .cached_movable(div().size_full().style().clone()),
                                ),
                        )
                        .child(
                            div()
                                .debug_selector(|| "locator-project-divider".into())
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left(relative(0.5))
                                .w(px(1.))
                                .bg(locator_border(colors)),
                        ),
                )
            })
            .when(!line_only && !projects, |popup| {
                popup.child(
                    div()
                        .flex()
                        .flex_1()
                        .min_h_0()
                        .relative()
                        .overflow_hidden()
                        .when(narrow, |body| body.flex_col())
                        .child(
                            div()
                                .partial_repaint()
                                .min_h_0()
                                .min_w_0()
                                .when(narrow, |list| list.w_full().flex_1())
                                .when_some(geometry.split, |list, split| {
                                    list.w(split).h_full().flex_shrink_0()
                                })
                                .child(
                                    inputs
                                        .results
                                        .clone()
                                        .cached_movable(div().size_full().style().clone()),
                                ),
                        )
                        .child(
                            div()
                                .partial_repaint()
                                .flex_1()
                                .min_h_0()
                                .min_w_0()
                                .when(narrow, |panel| panel.w_full())
                                .when(!narrow, |panel| panel.h_full())
                                .child(
                                    inputs
                                        .preview
                                        .clone()
                                        .cached_movable(div().size_full().style().clone()),
                                ),
                        )
                        .when_some(geometry.split, |body, split| {
                            let start_resize = start_resize.clone();
                            body.child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left(split)
                                    .w(px(1.))
                                    .child(
                                        pane_resize_handle(
                                            "locator-divider",
                                            Axis::Horizontal,
                                            false,
                                        )
                                        .debug_selector(|| "locator-divider".into())
                                        .aria_label(t!("locator.resize_split"))
                                        .with_hit_padding(px(4.), px(4.))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            press_resize(ResizeTarget::Divider(split)),
                                        )
                                        .on_drag(LocatorResizeDrag, move |_, _, window, cx| {
                                            start_resize(window, cx)
                                        })
                                        .on_double_click(
                                            reset_layout(LocatorLayoutChange::Split(None)),
                                        ),
                                    ),
                            )
                        }),
                )
            })
            .child(
                inputs
                    .footer
                    .clone()
                    .cached_movable(div().w_full().h(px(34.)).flex_shrink_0().style().clone()),
            )
            .when(!line_only, |popup| {
                popup.child(
                    super::corner_resize_handle(
                        "locator-resize-corner",
                        t!("locator.resize_panel"),
                        colors.muted,
                    )
                    .on_mouse_down(MouseButton::Left, press_resize(ResizeTarget::Panel(bounds)))
                    .on_drag(LocatorResizeDrag, move |_, _, window, cx| {
                        start_resize(window, cx)
                    })
                    .on_double_click(reset_layout(LocatorLayoutChange::Size(None))),
                )
            });
        div()
            .id("locator-backdrop")
            .size_full()
            .block_mouse_except_scroll()
            .on_drag_move({
                let workspace = workspace.clone();
                move |event: &DragMoveEvent<LocatorResizeDrag>, window, cx| {
                    _ = workspace.update(cx, |this, cx| {
                        this.resize_locator(event.event.position, window.viewport_size(), cx);
                    });
                }
            })
            .child(
                canvas(|_, _, _| (), {
                    let workspace = workspace.clone();
                    move |_, (), window, _| {
                        let moved = workspace.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                            if !phase.capture() {
                                return;
                            }
                            if !event.dragging() {
                                let _ = moved.update(cx, |this, _| {
                                    this.finish_locator_resize();
                                    this.locator.drag_anchor = None;
                                });
                                return;
                            }
                            let _ = moved.update(cx, |this, cx| {
                                if let Some(anchor) = this.locator.drag_anchor {
                                    let viewport = window.viewport_size();
                                    let bounds_size = LocatorGeometry::new(
                                        viewport,
                                        this.locator.layout,
                                        this.locator.position,
                                    )
                                    .bounds
                                    .size;
                                    let position = snap_position_to_device_pixels(
                                        LocatorGeometry::clamp_position(
                                            event.position - anchor,
                                            viewport,
                                            bounds_size,
                                        ),
                                        window.scale_factor(),
                                    );
                                    if this.locator.position != Some(position) {
                                        this.locator.position = Some(position);
                                        this.notify_locator_position(cx);
                                    }
                                    cx.stop_propagation();
                                }
                            });
                        });
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                            if phase.capture() && event.button == MouseButton::Left {
                                let _ = workspace.update(cx, |this, _| {
                                    this.finish_locator_resize();
                                    this.locator.drag_anchor = None;
                                });
                            }
                        });
                    }
                })
                .absolute()
                .size_0(),
            )
            .child(
                gpui_component::popup_material(popup, cx)
                    .absolute()
                    .left(origin.x)
                    .top(origin.y),
            )
    }

    fn locator_header(
        &self,
        workspace: WeakEntity<Self>,
        geometry: &LocatorGeometry,
        colors: Palette,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement {
        let locator = &self.locator;
        let mode = locator.mode;
        let references = mode == Mode::References;
        let projects = mode == Mode::Projects;
        let modes = self.locator_modes();
        let bounds = geometry.bounds;
        let Size { width, height } = bounds.size;
        let stacked_tabs = width < px(480.);
        let tab_button = |value: Mode| {
            let click_workspace = workspace.clone();
            let key_workspace = workspace.clone();
            div()
                .id(("locator-tab", value as usize))
                .role(Role::Tab)
                .aria_label(value.label())
                .aria_selected(value == mode)
                .tab_index(0)
                .tab_stop(value == mode)
                .h(px(36.))
                .px(px(9.))
                .flex()
                .items_center()
                .cursor_pointer()
                .border_b(px(2.))
                .border_color(if value == mode {
                    colors.accent
                } else {
                    transparent_black()
                })
                .text_color(if value == mode {
                    colors.accent
                } else {
                    colors.muted
                })
                .hover(|style| style.bg(locator_hover(colors)))
                .child(value.label())
                .on_click(move |_, window, cx| {
                    _ = click_workspace.update(cx, |this, cx| {
                        this.locator_activate_tab(value, window, cx);
                    });
                })
                .on_key_down(move |event: &KeyDownEvent, window, cx| {
                    let delta = match event.keystroke.key.as_str() {
                        "left" => modes.len() - 1,
                        "right" => 1,
                        "enter" | "space" => 0,
                        _ => return,
                    };
                    window.prevent_default();
                    cx.stop_propagation();
                    let index = modes.iter().position(|mode| *mode == value).unwrap();
                    _ = key_workspace.update(cx, |this, cx| {
                        this.locator_activate_tab(modes[(index + delta) % modes.len()], window, cx);
                    });
                })
        };
        let tabs = if stacked_tabs {
            v_flex()
                .flex_1()
                .children(modes.chunks(2).map(|row| {
                    h_flex().children(row.iter().map(|mode| tab_button(*mode).flex_1()))
                }))
                .into_any_element()
        } else {
            h_flex()
                .id("locator-tabs")
                .overflow_x_scroll()
                .min_w_0()
                .children(modes.iter().copied().map(tab_button))
                .into_any_element()
        };
        let header = h_flex()
            .id("locator-header")
            .px_2()
            .gap_1()
            .border_b_1()
            .border_color(locator_border(colors))
            .when(references, |header| {
                header.child(div().px_2().font_semibold().child(mode.label()))
            })
            .when(!references, |header| header.role(Role::TabList).child(tabs))
            .child(
                div()
                    .id("locator-drag-handle")
                    .flex_1()
                    .min_w(px(24.))
                    .h(px(36.))
                    .cursor(CursorStyle::OpenHand)
                    .on_mouse_down(MouseButton::Left, {
                        let workspace = workspace.clone();
                        move |event: &MouseDownEvent, window, cx| {
                            _ = workspace.update(cx, |this, _| {
                                let origin = LocatorGeometry::new(
                                    window.viewport_size(),
                                    this.locator.layout,
                                    this.locator.position,
                                )
                                .bounds
                                .origin;
                                this.locator.drag_anchor = Some(event.position - origin);
                            });
                            cx.stop_propagation();
                        }
                    }),
            )
            .child(
                icon_button(
                    "locator-refresh",
                    IconName::RefreshCw,
                    t!("locator.refresh").into_owned(),
                )
                .with_size(px(16.))
                .on_click({
                    let workspace = workspace.clone();
                    move |_, window, cx| {
                        _ = workspace.update(cx, |this, cx| {
                            if this.locator.busy {
                                return;
                            }
                            if this.locator.mode == Mode::Projects {
                                this.locator.error = None;
                                this.refresh_worktrees(cx);
                                this.refresh_recents(cx);
                                this.schedule_project_worktrees(true, cx);
                            }
                            if this.locator.mode.has_scope() {
                                this.invalidate_locator_paths();
                            }
                            this.locator_search(window, cx);
                        });
                    }
                }),
            )
            .child(
                icon_button(
                    "locator-close",
                    IconName::X,
                    t!("common.close").into_owned(),
                )
                .with_size(px(16.))
                .on_click({
                    let workspace = workspace.clone();
                    move |_, window, cx| {
                        _ = workspace.update(cx, |this, cx| {
                            this.close_locator(true, window, cx);
                        });
                    }
                }),
            );
        v_flex()
            .w_full()
            .child(header)
            .when(!references, |area| {
                area.child(
                    div()
                        .debug_selector(|| "locator-query".into())
                        .mx_3()
                        .mt(px(6.))
                        .mb_1()
                        .child(self.locator_query(workspace.clone(), width, colors, window, cx)),
                )
            })
            .when(!projects, |area| {
                area.child(self.locator_options(workspace, colors, height, cx))
            })
    }

    fn locator_query(
        &self,
        workspace: WeakEntity<Self>,
        width: Pixels,
        colors: Palette,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement {
        let mode = self.locator.mode;
        let invalid_pattern = mode == Mode::Text
            && self.locator.error.as_deref() == Some(t!("locator.invalid_regex").as_ref());
        let leading_inset = input_icon_inset(window, LOCATOR_SEARCH_ICON_SIZE);
        Input::new(&self.locator.inputs().query)
            .w_full()
            .min_w_0()
            .bg(search_field_background(cx))
            .pl(leading_inset)
            .pr(if mode == Mode::Text {
                LOCATOR_QUERY_TRAILING_INSET
            } else {
                leading_inset
            })
            .focus_bordered(false)
            .prefix(
                div()
                    .flex()
                    .items_center()
                    .debug_selector(|| "locator-query-icon".into())
                    .child(icon(
                        IconName::Search,
                        colors.muted,
                        LOCATOR_SEARCH_ICON_SIZE.as_f32(),
                    )),
            )
            .when(invalid_pattern, |input| input.border_color(colors.danger))
            .when(mode == Mode::Text, |input| {
                let query = &self.locator_tab().query;
                let layout = if width < (window.rem_size() * 25.).max(px(400.)) {
                    FindMatchOptionsLayout::ModalPopover
                } else {
                    FindMatchOptionsLayout::Inline
                };
                let workspace = workspace;
                input.suffix(find_match_options(
                    layout,
                    [query.case_sensitive, query.whole_word, query.regex],
                    move |option, window, cx| {
                        _ = workspace.update(cx, |this, cx| {
                            if !this.locator.open || this.locator.mode != Mode::Text {
                                return;
                            }
                            let query = &mut this.locator_tab_mut().query;
                            let enabled = match option {
                                FindMatchOption::Case => &mut query.case_sensitive,
                                FindMatchOption::WholeWord => &mut query.whole_word,
                                FindMatchOption::Regex => &mut query.regex,
                            };
                            *enabled = !*enabled;
                            this.locator.query_changed = true;
                            this.locator.query_history.reset();
                            this.locator_search(window, cx);
                        });
                    },
                    window,
                    cx,
                ))
            })
    }

    fn locator_status_text(&self) -> String {
        let locator = &self.locator;
        let tab = self.locator_tab();
        if let Some(error) = &locator.error {
            return error.clone();
        }
        if locator.mode == Mode::Projects {
            return self.locator_project_status();
        }
        if locator.line_command(tab) {
            return locator
                .source
                .as_deref()
                .map(paths::display)
                .unwrap_or_else(|| t!("locator.needs_file").into_owned());
        }
        let needs_query =
            !matches!(locator.mode, Mode::Symbols | Mode::References) && tab.query.query.is_empty();
        let Some(summary) = &locator.summary else {
            return if needs_query {
                t!("locator.query_required").into_owned()
            } else {
                String::new()
            };
        };
        let mut text = match summary.matches {
            0 if summary.needs_query => t!("locator.query_required").into_owned(),
            0 => t!("locator.empty").into_owned(),
            1 => t!("locator.matches_one").into_owned(),
            count => t!("locator.matches_other", count = count).into_owned(),
        };
        if summary.truncated {
            text.push_str(&format!(" · {}", t!("locator.limit")));
        }
        if summary.skipped > 0 {
            let skipped = if locator.mode == Mode::References {
                t!("lsp.references_outside")
            } else {
                t!("locator.skipped")
            };
            text.push_str(&format!(" · {skipped} ({})", summary.skipped));
        }
        text
    }

    fn locator_footer(
        &self,
        workspace: WeakEntity<Self>,
        width: Pixels,
        line_only: bool,
        colors: Palette,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement {
        let help_focus = &self.locator.inputs().help_focus;
        let show_help = self.locator.open && help_focus.is_focused(window);
        h_flex()
            .id("locator-footer")
            .debug_selector(|| "locator-footer".into())
            .relative()
            .size_full()
            .gap_2()
            .px_3()
            .when(!line_only, |footer| footer.pr(px(22.)))
            .border_t_1()
            .border_color(locator_border(colors))
            .text_size(px(12.))
            .text_color(colors.muted)
            .child(
                label_with_overflow_tooltip(self.locator_status_text())
                    .debug_selector(|| "locator-status".into())
                    .role(Role::Status)
                    .flex_1()
                    .when(self.locator.error.is_some(), |label| {
                        label.text_color(colors.danger)
                    }),
            )
            .when(line_only, |footer| {
                footer.child(self.locator_jump_button("locator-line-open", false, workspace))
            })
            .when(!line_only, |footer| {
                footer
                    .child(
                        icon_button(
                            "locator-help",
                            IconName::CircleQuestionMark,
                            t!("locator.help").into_owned(),
                        )
                        .debug_selector(|| "locator-help".into())
                        .with_size(px(16.))
                        .track_focus(help_focus)
                        .tab_stop(true)
                        .when(!show_help, |button| {
                            button
                                .tooltip(locator_shortcut_help(
                                    self.locator.mode,
                                    !self.standalone_state.standalone,
                                    cx,
                                ))
                                .tooltip_placement(gpui_component::Placement::Top)
                        }),
                    )
                    .when(show_help, |footer| {
                        footer.child(
                            div()
                                .absolute()
                                .bottom_full()
                                .right(px(22.))
                                .mb_1()
                                .max_w((width - px(34.)).clamp(px(0.), px(500.)))
                                .id("locator-keyboard-help")
                                .debug_selector(|| "locator-keyboard-help".into())
                                .role(Role::Tooltip)
                                .popover_style(cx)
                                .px_2()
                                .py_1()
                                .child(locator_shortcut_help(
                                    self.locator.mode,
                                    !self.standalone_state.standalone,
                                    cx,
                                )),
                        )
                    })
            })
    }

    fn locator_options(
        &self,
        workspace: WeakEntity<Self>,
        colors: Palette,
        height: Pixels,
        cx: &App,
    ) -> impl IntoElement {
        let mode = self.locator.mode;
        let markdown = self.view == WorkspaceView::Docs;
        let scope = usize::from(markdown);
        let scope_open = self.locator_session().scope_open[scope];
        let legacy = self
            .repository
            .as_ref()
            .and_then(|repo| repo.ssh.as_ref())
            .is_some_and(|ssh| !ssh.supports_locator_globs());
        let text_size = px(12.);
        v_flex()
            .id("locator-options")
            .max_h((height * 0.35).min(px(180.)))
            .min_h_0()
            .overflow_y_scroll()
            .text_size(text_size)
            .when_some(self.locator.references.as_ref(), |area, search| {
                let workspace = workspace.clone();
                area.child(
                    h_flex().px_3().pt_2().child(
                        Checkbox::new("locator-include-declaration")
                            .text_size(text_size)
                            .label(t!("lsp.include_declaration").into_owned())
                            .checked(search.include_declaration)
                            .on_change(move |checked: &bool, window, cx| {
                                _ = workspace.update(cx, |this, cx| {
                                    if let Some(search) = &mut this.locator.references {
                                        search.include_declaration = *checked;
                                        this.locator_search(window, cx);
                                    }
                                });
                            }),
                    ),
                )
            })
            .when(mode.has_scope() && legacy, |area| {
                area.child(div().px_3().child(t!("locator.legacy_scope").into_owned()))
            })
            .when(mode.has_scope(), |area| {
                area.child(
                    gpui_component::collapsible::Collapsible::new()
                        .motion_id("locator-scope-reveal")
                        .open(scope_open)
                        .px_3()
                        .py_1()
                        .child(
                            div()
                                .id("locator-scope")
                                .tab_index(0)
                                .role(Role::Button)
                                .aria_expanded(scope_open)
                                .cursor_pointer()
                                .rounded(px(5.))
                                .px_1()
                                .py(px(3.))
                                .text_color(colors.muted)
                                .hover(|style| style.bg(locator_hover(colors)))
                                .child(
                                    h_flex()
                                        .gap(px(6.))
                                        .child(icon(
                                            if scope_open {
                                                IconName::ChevronDown
                                            } else {
                                                IconName::ChevronRight
                                            },
                                            colors.muted,
                                            14.,
                                        ))
                                        .child(if markdown {
                                            t!("locator.markdown_scope").into_owned()
                                        } else {
                                            t!("locator.scope").into_owned()
                                        }),
                                )
                                .on_click(move |_, window, cx| {
                                    _ = workspace.update(cx, |this, cx| {
                                        let scope =
                                            &mut this.locator_session_mut().scope_open[scope];
                                        *scope = !*scope;
                                        if !*scope
                                            && [
                                                &this.locator.inputs().include,
                                                &this.locator.inputs().exclude,
                                            ]
                                            .into_iter()
                                            .any(|input| input.focus_handle(cx).is_focused(window))
                                        {
                                            this.locator
                                                .inputs()
                                                .query
                                                .update(cx, |input, cx| input.focus(window, cx));
                                        }
                                        this.notify_locator(cx);
                                    });
                                }),
                        )
                        .content(
                            v_flex()
                                .w_full()
                                .pl_6()
                                .gap(px(3.))
                                .py(px(3.))
                                .child(
                                    Input::new(&self.locator.inputs().include)
                                        .disabled(!scope_open)
                                        .when(scope_open, |input| {
                                            input.bg(search_field_background(cx))
                                        })
                                        .tab_index(if scope_open { 0 } else { -1 })
                                        .w_full(),
                                )
                                .child(
                                    Input::new(&self.locator.inputs().exclude)
                                        .disabled(!scope_open)
                                        .when(scope_open, |input| {
                                            input.bg(search_field_background(cx))
                                        })
                                        .tab_index(if scope_open { 0 } else { -1 })
                                        .w_full(),
                                )
                                .child(
                                    div()
                                        .text_color(colors.muted)
                                        .text_size(px(11.))
                                        .child(t!("locator.rules").into_owned()),
                                ),
                        ),
                )
            })
            .when(!mode.has_scope(), |area| {
                let path = self
                    .locator
                    .source
                    .as_ref()
                    .map(|path| paths::display(path))
                    .unwrap_or_else(|| t!("locator.needs_file").into_owned());
                let project = self
                    .locator
                    .source
                    .as_ref()
                    .and_then(|path| self.files.get(path))
                    .and_then(|file| file.server_project.as_ref())
                    .map(|project| project.key.project_path());
                let scope = project.map_or_else(
                    || t!("locator.symbol_scope").into_owned(),
                    |root| t!("locator.project", root = paths::display(root)).into_owned(),
                );
                area.child(
                    div()
                        .px_3()
                        .py_1()
                        .text_color(colors.muted)
                        .truncate()
                        .child(format!("{path} · {scope}")),
                )
            })
    }

    fn locator_results(
        &self,
        workspace: WeakEntity<Self>,
        results_view: WeakEntity<LocatorResultsView>,
        hovered_row: Option<usize>,
        colors: Palette,
        split: Option<Pixels>,
    ) -> impl IntoElement {
        let list_state = self.locator_tab().list_state.clone();
        let results = list(list_state.clone(), {
            let workspace = workspace.clone();
            move |row, _window, cx| {
                let row_workspace = workspace.clone();
                let row_results_view = results_view.clone();
                workspace
                    .read_with(cx, move |this, cx| {
                        this.locator_result_row(
                            row,
                            row_workspace,
                            row_results_view,
                            hovered_row,
                            colors,
                            cx,
                        )
                    })
                    .unwrap_or_else(|_| div().into_any_element())
            }
        })
        .size_full()
        .min_h_0();
        let focus = self
            .locator
            .inputs()
            .results_focus
            .clone()
            .tab_stop(!self.locator.items.is_empty());

        v_flex()
            .id("locator-results")
            .role(Role::ListBox)
            .track_focus(&focus)
            .size_full()
            .min_h_0()
            .min_w_0()
            .when(split.is_none(), |list| list.flex_1())
            .when_some(split, |list, split| list.w(split).flex_shrink_0())
            .child(
                div()
                    .relative()
                    .size_full()
                    .min_h_0()
                    .child(div().size_full().min_h_0().px_2().pb_2().child(results))
                    .child(
                        div().absolute().inset_0().child(
                            popup_scrollbar(&list_state)
                                .id("locator-results-scroll")
                                .viewport_from_layout(),
                        ),
                    ),
            )
    }

    fn locator_result_row(
        &self,
        row: usize,
        workspace: WeakEntity<Self>,
        results_view: WeakEntity<LocatorResultsView>,
        hovered_row: Option<usize>,
        colors: Palette,
        cx: &App,
    ) -> AnyElement {
        let Some(row) = self.locator.rows.get(row).copied() else {
            return div().into_any_element();
        };
        let index = match row {
            ResultRow::Heading(index) => {
                return div()
                    .w_full()
                    .flex_none()
                    .pb(px(3.))
                    .child(
                        div()
                            .bg(locator_soft(colors))
                            .py_2()
                            .px(px(14.))
                            .text_size(px(12.))
                            .child(display_path(&self.locator.items[index].path)),
                    )
                    .into_any_element();
            }
            ResultRow::Entry(index) => index,
        };
        let entry = &self.locator.items[index];
        let selected = index == self.locator_tab().selected;
        let show_actions = selected || hovered_row == Some(index);
        let subtitle = if let Some(symbol) = &entry.symbol {
            let key = format!("locator.kind_{}", symbol.kind);
            format!(
                "{} · {} · {}",
                symbol.container,
                t!(&key),
                self.locator_path_with_line(entry)
            )
        } else if entry.directory {
            format!("{}/", display_path(&entry.path))
        } else {
            self.locator_path_with_line(entry)
        };
        let can_reveal = !self.standalone_state.standalone
            && !entry.path.is_absolute()
            && !super::untitled::is_untitled(&entry.path);
        let is_directory = entry.directory;
        let title = if let Some(hit) = &entry.hit {
            let accent = colors.accent;
            let mut snippet = StyledText::new(format!(
                "{}{}",
                hit.snippet,
                if hit.clipped { "…" } else { "" }
            ));
            if !hit.mark.is_empty() {
                snippet = snippet.with_highlights([(
                    hit.mark.clone(),
                    HighlightStyle {
                        background_color: Some(accent.alpha(0.22)),
                        underline: Some(UnderlineStyle {
                            color: Some(accent),
                            thickness: px(1.),
                            wavy: false,
                            pattern: Default::default(),
                        }),
                        ..Default::default()
                    },
                )]);
            }
            h_flex()
                .items_start()
                .font_family(cx.theme().mono_font_family.clone())
                .child(
                    div()
                        .flex_shrink_0()
                        .pr_1()
                        .text_color(colors.muted)
                        .child(format!("{}:", hit.line + 1)),
                )
                .child(div().flex_1().min_w_0().child(snippet))
                .into_any_element()
        } else if is_directory {
            h_flex()
                .gap(px(5.))
                .items_center()
                .child(icon(IconName::Folder, colors.muted, 13.))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .child(format!("{}/", file_name(&entry.path))),
                )
                .into_any_element()
        } else {
            div()
                .truncate()
                .child(
                    entry
                        .symbol
                        .as_ref()
                        .map(|symbol| symbol.name.clone())
                        .or_else(|| entry.title.clone())
                        .unwrap_or_else(|| self.display_file_name(&entry.path)),
                )
                .into_any_element()
        };
        div()
            .w_full()
            .flex_none()
            .pb(px(3.))
            .child(
                h_flex()
                    .id(("locator-result", index))
                    .debug_selector(move || format!("locator-result:{index}"))
                    .role(Role::ListBoxOption)
                    .aria_label(subtitle.clone())
                    .aria_selected(selected)
                    .group("locator-result")
                    .flex_shrink_0()
                    .relative()
                    .px(px(10.))
                    .py(px(5.))
                    .when(!selected, |row| row.rounded(px(6.)))
                    .hover(|style| style.bg(locator_hover(colors)))
                    .on_hover(move |hovered, _, cx| {
                        _ = results_view.update(cx, |view, cx| {
                            let next = if *hovered {
                                Some(index)
                            } else if view.hovered_row == Some(index) {
                                None
                            } else {
                                return;
                            };
                            if view.hovered_row != next {
                                view.hovered_row = next;
                                cx.notify();
                            }
                        });
                    })
                    .when(selected, |row| {
                        row.bg(colors.accent.alpha(0.15))
                            .child(locator_selection_bar(colors))
                    })
                    .child(
                        v_flex()
                            .debug_selector(move || format!("locator-result-content:{index}"))
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .pl(px(entry
                                .symbol
                                .as_ref()
                                .map_or(0, |symbol| symbol.depth.min(8) * 12)
                                as f32))
                            .child(
                                div()
                                    .line_height(px(20.))
                                    .when(selected, |title| title.font_semibold())
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .line_height(px(16.))
                                    .text_color(colors.muted)
                                    .truncate()
                                    .child(subtitle),
                            ),
                    )
                    .when((can_reveal || !is_directory) && show_actions, |row| {
                        row.child(
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .right(px(6.))
                                .flex()
                                .items_center()
                                .child(
                                    h_flex()
                                        .id(("locator-result-actions", index))
                                        .debug_selector(move || {
                                            format!("locator-result-actions:{index}")
                                        })
                                        .gap(px(2.))
                                        .p(px(2.))
                                        .rounded(px(6.))
                                        .bg(colors.elevated.alpha(0.92))
                                        .border_1()
                                        .border_color(locator_border(colors).alpha(0.75))
                                        .opacity(0.)
                                        .group_hover("locator-result", |style| {
                                            style.opacity(LOCATOR_ACTIONS_ROW_HOVER_OPACITY)
                                        })
                                        .hover(|style| style.opacity(1.))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation()
                                        })
                                        .when(can_reveal, |actions| {
                                            let workspace = workspace.clone();
                                            actions.child(
                                                compact_icon_button(
                                                    ("locator-result-reveal", index),
                                                    IconName::CircleDot,
                                                    super::shortcuts::hint(
                                                        t!("locator.reveal_in_tree").as_ref(),
                                                        "locator.reveal",
                                                        cx,
                                                    ),
                                                )
                                                .debug_selector(move || {
                                                    format!("locator-result-reveal:{index}")
                                                })
                                                .size(LOCATOR_ACTION_BUTTON_SIZE)
                                                .icon_size(LOCATOR_ACTION_ICON_SIZE)
                                                .rounded(px(4.))
                                                .tab_stop(selected)
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation()
                                                })
                                                .on_click(move |_, window, cx| {
                                                    _ = workspace.update(cx, |this, cx| {
                                                        this.locator_reveal_row(index, window, cx);
                                                    });
                                                }),
                                            )
                                        })
                                        .when(!is_directory, |actions| {
                                            let workspace = workspace.clone();
                                            actions.child(
                                                compact_icon_button(
                                                    ("locator-result-open", index),
                                                    IconName::LogIn,
                                                    t!("locator.open").into_owned(),
                                                )
                                                .debug_selector(move || {
                                                    format!("locator-result-open:{index}")
                                                })
                                                .size(LOCATOR_ACTION_BUTTON_SIZE)
                                                .icon_size(LOCATOR_ACTION_ICON_SIZE)
                                                .rounded(px(4.))
                                                .tab_stop(selected)
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation()
                                                })
                                                .on_click(move |_, window, cx| {
                                                    _ = workspace.update(cx, |this, cx| {
                                                        this.locator_open_row(index, window, cx);
                                                    });
                                                }),
                                            )
                                        }),
                                ),
                        )
                    })
                    .on_click({
                        let workspace = workspace;
                        move |event: &ClickEvent, window, cx| {
                            _ = workspace.update(cx, |this, cx| {
                                if event.click_count() >= 2 {
                                    this.locator_open_row(index, window, cx);
                                } else if index != this.locator_navigation_index() {
                                    this.locator_choose(index, false, window, cx);
                                } else if this.locator.results_current
                                    && this.locator.mode == Mode::Symbols
                                {
                                    this.locator.symbol_selected = true;
                                }
                            });
                        }
                    }),
            )
            .into_any_element()
    }

    fn locator_preview_view(
        &self,
        workspace: WeakEntity<Self>,
        colors: Palette,
        narrow: bool,
        cx: &App,
    ) -> impl IntoElement {
        let locator = &self.locator;
        let preview_header = match locator.preview.as_ref() {
            Some(Preview::File(preview)) => format!(
                "{}:{}",
                self.locator_display_path(&preview.entry.path),
                preview.entry.line().unwrap_or(0) + 1
            ),
            Some(Preview::Directory(dir)) => format!("{}/", display_path(&dir.path)),
            None => t!("locator.preview").into_owned(),
        };
        let preview_is_dir = matches!(locator.preview.as_ref(), Some(Preview::Directory(_)));
        v_flex()
            .id("locator-preview")
            .size_full()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .when(narrow, |panel| panel.border_t_1())
            .when(!narrow, |panel| panel.border_l_1())
            .border_color(locator_border(colors))
            .child(
                h_flex()
                    .flex_shrink_0()
                    .px_2()
                    .py_1()
                    .text_size(px(12.))
                    .text_color(colors.muted)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_ellipsis_middle()
                            .child(preview_header),
                    )
                    .child(
                        icon_button(
                            "locator-preview-open",
                            if preview_is_dir {
                                IconName::CircleDot
                            } else {
                                IconName::LogIn
                            },
                            if preview_is_dir {
                                super::shortcuts::hint(
                                    t!("locator.reveal_in_tree").as_ref(),
                                    "locator.reveal",
                                    cx,
                                )
                            } else {
                                t!("locator.open").into_owned()
                            },
                        )
                        .with_size(px(16.))
                        .disabled(locator.preview.is_none())
                        .on_click({
                            let workspace = workspace.clone();
                            move |_, window, cx| {
                                _ = workspace.update(cx, |this, cx| {
                                    if this.locator.pending.is_none() {
                                        this.locator_accept(window, cx);
                                    }
                                });
                            }
                        }),
                    ),
            )
            .when_some(locator.preview.as_ref(), |panel, preview| match preview {
                Preview::File(preview) => panel.child(
                    div()
                        .key_context("LocatorPreview")
                        .flex_1()
                        .min_h_0()
                        .child(
                            Editor::new(&preview.editor)
                                .h(relative(1.))
                                .preview()
                                .text_size(px(13.))
                                .line_height(relative(1.7))
                                .aria_label(t!("locator.preview").into_owned()),
                        ),
                ),
                Preview::Directory(dir) => {
                    let summary = if dir.entries.is_empty() {
                        t!("locator.directory_empty").into_owned()
                    } else if dir.total == 1 {
                        t!("locator.directory_items_one").into_owned()
                    } else {
                        t!("locator.directory_items_other", count = dir.total).into_owned()
                    };
                    let count = dir.entries.len();
                    let list_scroll = dir.scroll.clone();
                    let entries_list = uniform_list("locator-directory-entries", count, {
                        let workspace = workspace.clone();
                        move |range, _, cx| {
                            workspace
                                .read_with(cx, |this, _| {
                                    let Some(Preview::Directory(dir)) =
                                        this.locator.preview.as_ref()
                                    else {
                                        return Vec::new();
                                    };
                                    range
                                        .filter_map(|ix| {
                                            let entry = dir.entries.get(ix)?;
                                            let name = file_name(&entry.path);
                                            let label = if entry.directory {
                                                format!("{name}/")
                                            } else {
                                                name.to_owned()
                                            };
                                            Some(
                                                h_flex()
                                                    .w_full()
                                                    .h(px(24.))
                                                    .gap(px(6.))
                                                    .py(px(2.))
                                                    .items_center()
                                                    .text_size(px(12.5))
                                                    .text_color(if entry.ignored {
                                                        colors.muted
                                                    } else {
                                                        colors.ink
                                                    })
                                                    .child(if entry.directory && entry.symlink {
                                                        super::file_icons::symlink_badge(
                                                            icon(
                                                                IconName::Folder,
                                                                colors.muted,
                                                                13.,
                                                            )
                                                            .into_any_element(),
                                                            colors.muted,
                                                            colors.elevated,
                                                            13.,
                                                        )
                                                    } else if entry.directory {
                                                        icon(IconName::Folder, colors.muted, 13.)
                                                            .into_any_element()
                                                    } else if entry.broken_symlink {
                                                        icon(
                                                            IconName::Unlink2,
                                                            colors.danger.opacity(0.8),
                                                            13.,
                                                        )
                                                        .into_any_element()
                                                    } else if entry.symlink {
                                                        super::file_icons::symlink_badge(
                                                            file_type_icon(
                                                                this.repository.as_deref(),
                                                                &this.config.file_associations,
                                                                &entry.path,
                                                                this.file_formats
                                                                    .get(&entry.path)
                                                                    .copied(),
                                                                colors,
                                                                13.,
                                                            )
                                                            .into_any_element(),
                                                            colors.muted,
                                                            colors.elevated,
                                                            13.,
                                                        )
                                                    } else {
                                                        file_type_icon(
                                                            this.repository.as_deref(),
                                                            &this.config.file_associations,
                                                            &entry.path,
                                                            this.file_formats
                                                                .get(&entry.path)
                                                                .copied(),
                                                            colors,
                                                            13.,
                                                        )
                                                        .into_any_element()
                                                    })
                                                    .child(div().min_w_0().truncate().child(label)),
                                            )
                                        })
                                        .collect::<Vec<_>>()
                                })
                                .unwrap_or_default()
                        }
                    })
                    .size_full()
                    .track_scroll(&list_scroll);

                    panel.child(
                        v_flex()
                            .id("locator-directory-preview")
                            .debug_selector(|| "locator-directory-preview".into())
                            .flex_1()
                            .min_h_0()
                            .px_3()
                            .py_2()
                            .gap_1()
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(colors.muted)
                                    .child(summary),
                            )
                            .when(count > 0, |body| {
                                body.child(
                                    div()
                                        .relative()
                                        .flex_1()
                                        .min_h_0()
                                        .w_full()
                                        .child(entries_list)
                                        .vertical_popup_scrollbar(&list_scroll),
                                )
                            })
                            .when(dir.truncated, |body| {
                                body.child(
                                    div()
                                        .flex_none()
                                        .pt_1()
                                        .text_xs()
                                        .text_color(colors.muted)
                                        .child(t!(
                                            "workspace.tree_more_drafts",
                                            count = dir.total - dir.entries.len()
                                        )),
                                )
                            }),
                    )
                }
            })
            .when(locator.preview.is_none(), |panel| {
                panel.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_size(px(12.))
                        .text_color(colors.muted)
                        .child(
                            locator
                                .preview_error
                                .clone()
                                .unwrap_or_else(|| t!("locator.preview_hint").into_owned()),
                        ),
                )
            })
    }

    fn locator_composing(&self, window: &Window, cx: &App) -> bool {
        let Some(inputs) = &self.locator.inputs else {
            return false;
        };
        [&inputs.query, &inputs.include, &inputs.exclude]
            .iter()
            .any(|input| {
                let input = input.read(cx);
                input.focus_handle(cx).is_focused(window) && input.is_composing()
            })
    }

    fn locator_preview_focused(&self, window: &Window, cx: &App) -> bool {
        matches!(
            &self.locator.preview,
            Some(Preview::File(preview)) if preview.editor.read(cx).focus_handle(cx).is_focused(window)
        )
    }

    fn locator_jump_button(
        &self,
        id: &'static str,
        disabled: bool,
        workspace: WeakEntity<Self>,
    ) -> Button {
        icon_button(id, IconName::LogIn, t!("locator.open").into_owned())
            .with_size(px(16.))
            .disabled(disabled)
            .on_click(move |_, window, cx| {
                _ = workspace.update(cx, |this, cx| this.locator_accept(window, cx));
            })
    }

    fn locator_reveal_row(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.locator.results_current {
            return;
        }
        let Some(entry) = self.locator.items.get(index).cloned() else {
            return;
        };
        if self.standalone_state.standalone
            || entry.path.is_absolute()
            || super::untitled::is_untitled(&entry.path)
        {
            return;
        }
        self.close_locator(false, window, cx);
        self.reveal_in_file_tree(
            entry.path,
            entry.directory,
            entry.directory,
            true,
            window,
            cx,
        );
    }

    fn locator_open_row(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.locator.results_current || index >= self.locator.items.len() {
            return;
        }
        if index != self.locator_tab().selected || self.locator.pending.is_some() {
            self.locator_select(index, false, window, cx);
            if let Some(pending) = &mut self.locator.pending {
                if pending.target.same_result(&self.locator.items[index]) {
                    pending.open = true;
                }
                return;
            }
        }
        self.locator_accept(window, cx);
    }
    fn locator_display_path(&self, path: &Path) -> String {
        self.display_file_path(path)
            .replace(std::path::MAIN_SEPARATOR, "/")
    }

    fn locator_path_with_line(&self, entry: &Entry) -> String {
        let path = self.locator_display_path(&entry.path);
        if let Some(reference) = &entry.reference {
            let Position { line, character } = reference.range.start;
            return format!(
                "{path}:{}:{}",
                line.saturating_add(1),
                character.saturating_add(1)
            );
        }
        entry
            .line()
            .map_or(path.clone(), |line| format!("{path}:{}", line + 1))
    }
}

fn display_path(path: &Path) -> String {
    paths::display(path).replace(std::path::MAIN_SEPARATOR, "/")
}

#[cfg(all(test, unix))]
mod tests;

#[cfg(test)]
impl Entry {
    pub(super) fn text_hit_for_bench(path: PathBuf, line: u32, snippet: String) -> Self {
        Self {
            path: path.clone(),
            title: None,
            directory: false,
            hit: Some(Arc::new(TextHit {
                path,
                fingerprint: [0; 32],
                range: 0..snippet.len(),
                line,
                snippet,
                mark: 0..4,
                clipped: false,
            })),
            symbol: None,
            reference: None,
        }
    }
}

#[cfg(test)]
impl Workspace {
    pub(super) fn locator_geometry_for_bench(
        &self,
        viewport: Size<Pixels>,
    ) -> (Bounds<Pixels>, Option<Pixels>) {
        let geom = LocatorGeometry::new(viewport, self.locator.layout, self.locator.position);
        (geom.bounds, geom.split)
    }

    pub(super) fn locator_show_file_preview_for_bench(
        &mut self,
        path: PathBuf,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.locator_show_file_preview(
            FilePreviewContent {
                entry: Entry::file(path),
                text: Rope::from_str(&text),
                range: Some(0..10),
                stale: false,
                snippet_only: false,
            },
            window,
            cx,
        );
        self.notify_locator(cx);
    }

    pub(super) fn locator_show_dir_preview_for_bench(&mut self, path: PathBuf, count: usize) {
        let entries = (0..count)
            .map(|i| crate::repository::Entry {
                path: path.join(format!("mod_{i:03}.rs")),
                directory: i % 10 == 0,
                symlink: false,
                broken_symlink: false,
                symlink_target: None,
                ignored: false,
            })
            .collect();
        self.locator.preview = Some(Preview::Directory(DirectoryPreview::from_entries(
            path, entries,
        )));
    }

    pub(super) fn locator_seed_text_results_for_bench(
        &mut self,
        count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.locator_tab_mut().query.query = "saturating_add".into();
        let items: Vec<Entry> = (0..count)
            .map(|i| {
                let file_idx = i / 10;
                Entry::text_hit_for_bench(
                    PathBuf::from(format!("src/deep/nested/dir/mod_{file_idx:03}.rs")),
                    (i % 10) as u32 * 4,
                    format!("    let value = input.len().saturating_add(count + {i});"),
                )
            })
            .collect();
        self.locator_apply_search_page(
            Ok(Results {
                items,
                ..Results::default()
            }),
            true,
            false,
            window,
            cx,
        );
    }
}

fn locator_shortcut_help(mode: Mode, can_reveal: bool, cx: &App) -> String {
    let mut parts = vec![match mode {
        Mode::Text => t!("locator.text_navigation_hint").into_owned(),
        Mode::Projects => t!("locator.projects_navigation_hint").into_owned(),
        _ => t!("locator.navigation_hint").into_owned(),
    }];
    if mode != Mode::References {
        parts.push(t!("locator.tab_navigation_hint").into_owned());
    }
    if can_reveal
        && mode != Mode::Projects
        && let Some(key) = super::shortcuts::display("locator.reveal", cx)
    {
        parts.push(t!("locator.reveal_hint", key = key).into_owned());
    }
    parts.push(t!("locator.close_hint").into_owned());
    parts.join(" · ")
}

fn row_height_hint(row: ResultRow, items: &[Entry]) -> Pixels {
    match row {
        ResultRow::Heading(_) => px(36.),
        ResultRow::Entry(index) => {
            let Some(entry) = items.get(index) else {
                return px(51.);
            };
            if let Some(hit) = &entry.hit {
                let lines = hit.snippet.len().div_ceil(56).clamp(1, 4) as f32;
                px(31. + lines * 20.)
            } else {
                px(51.)
            }
        }
    }
}

fn locator_border(colors: Palette) -> Hsla {
    colors.ink.alpha(if colors.is_dark() { 0.10 } else { 0.13 })
}

fn locator_hover(colors: Palette) -> Hsla {
    colors.ink.alpha(if colors.is_dark() { 0.08 } else { 0.07 })
}

fn locator_soft(colors: Palette) -> Hsla {
    colors.ink.alpha(0.04)
}

fn locator_selection_bar(colors: Palette) -> Div {
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .left_0()
        .w(px(3.))
        .bg(colors.accent)
}

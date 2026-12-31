use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    ops::Range,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Placement, Sizable as _, Size, StyledExt, Theme, ThemeMode,
    h_flex,
    spinner::Spinner,
    text::{CodeLanguages, LinkPreviewHost, MarkdownExtensions, TextView, TextViewState},
    v_flex,
};
use gpui_kit_assets::IconName;
use rust_i18n::t;
use serde_json::Value;

use crate::{
    agent::protocol::{AssistantBlock, ForkMessage, SubagentState, ToolCallStatus, TranscriptItem},
    doc_graphics::{
        DiagramContextMenuFn, DiagramPreviewFn, populate_diagram_menu, svg_copy_menu_items,
    },
    docs::{
        Destination, DocumentMarkdownStyle, build_panel_text_view, destination,
        document_markdown_style,
        link_preview::{LinkPreviewSource, resolve_agent_destination},
        needs_rich_markdown_extensions,
        online_images::{DisplayedImages, DocumentImages, is_data_url},
    },
    image_viewer::PreviewCopy,
    language::resources::LanguageResources,
    lsp::fenced_markdown,
    repository::Repository,
    workspace::{
        Palette, Workspace, compact_icon_button, file_name, git_time, icon, pane_scrollbar,
        scroll_viewport_background, toast, ui_code_font,
    },
};

use super::{
    append_selection_copy_item, attach_agent_path_hover, mark_agent_context_menu_target,
    search::{AgentSearchState, PlainField, RowSearchHighlights, render_highlighted_text},
    show_agent_link_context_menu, show_agent_selection_context_menu,
};

pub(super) const TRANSCRIPT_OVERDRAW: Pixels = px(240.);
pub(super) const MAX_TEXT_VIEW_CACHE: usize = 512;
pub(super) const MAX_ROW_VIEW_POOL: usize = 96;
pub(super) const LARGE_MARKDOWN_SPLIT_THRESHOLD: usize = 4_096;
pub(super) const LARGE_MARKDOWN_CHUNK_TARGET: usize = 3_072;
pub(super) const MAX_INLINE_OUTPUT_BYTES: usize = 16 * 1024;
pub(super) const MAX_INLINE_OUTPUT_LINES: usize = 240;
pub(super) const MAX_INLINE_ARGS_BYTES: usize = 8 * 1024;
pub(super) const MAX_INLINE_ARGS_LINES: usize = 160;
pub(super) const MAX_INLINE_THINKING_BYTES: usize = 16 * 1024;
pub(super) const MAX_INLINE_THINKING_LINES: usize = 240;
const RUNNING_ACTIVITY_THROTTLE: Duration = Duration::from_millis(500);
const STEP_BOX_RADIUS: f32 = 8.;
const STEP_BOX_INNER_RADIUS: f32 = STEP_BOX_RADIUS - 1.;
const STEP_BOX_COLLAPSE_HITBOX_LEFT: f32 = -4.;
const STEP_BOX_COLLAPSE_HITBOX_WIDTH: f32 = 8.;
const STEP_BOX_LEFT_ACCENT_OFFSET: f32 = 4.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StepGroupFrameRole {
    Header,
    Child,
    LastChild,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StepGroupFrame {
    turn_key: SharedString,
    group_key: SharedString,
    selector_id: SharedString,
    role: StepGroupFrameRole,
    child_index: Option<usize>,
    running: bool,
    has_error: bool,
}

fn is_step_transcript_row(row: &TranscriptRow) -> bool {
    matches!(
        row,
        TranscriptRow::AssistantThinking { .. }
            | TranscriptRow::AssistantToolCall { .. }
            | TranscriptRow::BashExecution { .. }
            | TranscriptRow::SubagentCard { .. }
            | TranscriptRow::SessionMessage { .. }
    )
}

fn step_group_frame_for_row(rows: &[TranscriptRow], index: usize) -> Option<StepGroupFrame> {
    let row = rows.get(index)?;
    if let TranscriptRow::TurnStepsSummary {
        turn_key,
        group_key,
        selector_id,
        expanded: true,
        step_count,
        running,
        error_count,
        ..
    } = row
        && *step_count > 0
    {
        return Some(StepGroupFrame {
            turn_key: turn_key.clone(),
            group_key: group_key.clone(),
            selector_id: selector_id.clone(),
            role: StepGroupFrameRole::Header,
            child_index: None,
            running: *running,
            has_error: *error_count > 0,
        });
    }
    if !is_step_transcript_row(row) {
        return None;
    }
    for i in (0..index).rev() {
        let prev = &rows[i];
        if let TranscriptRow::TurnStepsSummary {
            turn_key,
            group_key,
            selector_id,
            expanded: true,
            step_count,
            running,
            error_count,
            ..
        } = prev
        {
            let offset = index - i;
            if offset <= *step_count {
                let role = if offset == *step_count {
                    StepGroupFrameRole::LastChild
                } else {
                    StepGroupFrameRole::Child
                };
                return Some(StepGroupFrame {
                    turn_key: turn_key.clone(),
                    group_key: group_key.clone(),
                    selector_id: selector_id.clone(),
                    role,
                    child_index: Some(offset - 1),
                    running: *running,
                    has_error: *error_count > 0,
                });
            }
            return None;
        }
        if !is_step_transcript_row(prev) {
            return None;
        }
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ParsedUserChip {
    pub(super) kind: UserChipKind,
    pub(super) path: String,
    pub(super) line: Option<u32>,
    pub(super) label: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UserChipKind {
    File,
    Selection,
    LeanGoal,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ParsedUserMessage {
    pub(super) chips: Vec<ParsedUserChip>,
    pub(super) body: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TranscriptRow {
    User {
        item_idx: usize,
        id: SharedString,
        chips: Arc<[ParsedUserChip]>,
        body: SharedString,
        raw_text: SharedString,
        fork_entry_id: Option<SharedString>,
        timestamp_ms: Option<u64>,
    },
    TurnStepsSummary {
        turn_key: SharedString,
        group_key: SharedString,
        selector_id: SharedString,
        first_item_idx: usize,
        step_count: usize,
        thinking_count: usize,
        tool_count: usize,
        subagent_count: usize,
        edit_count: usize,
        edited_files: Arc<[SharedString]>,
        error_count: usize,
        running: bool,
        running_activity: Option<SharedString>,
        expanded: bool,
    },
    AssistantTextChunk {
        item_idx: usize,
        block_idx: usize,
        chunk_idx: usize,
        cache_key: SharedString,
        text: SharedString,
        streaming: bool,
        is_last_chunk_of_block: bool,
        is_last_in_turn: bool,
    },
    AssistantThinking {
        item_idx: usize,
        block_idx: usize,
        key: SharedString,
        thinking: SharedString,
        redacted: bool,
        streaming: bool,
        is_last_in_turn: bool,
    },
    AssistantToolCall {
        item_idx: usize,
        call_id: SharedString,
        display_name: SharedString,
        summary: Option<SharedString>,
        primary_path: Option<SharedString>,
        target_line: Option<u32>,
        status: ToolCallStatus,
        is_error: bool,
        duration_ms: Option<u64>,
        is_last_in_turn: bool,
    },
    AssistantError {
        item_idx: usize,
        id: SharedString,
        message: SharedString,
    },
    Compaction {
        item_idx: usize,
        id: SharedString,
        tokens_before: u64,
        summary: SharedString,
    },
    BranchSummary {
        item_idx: usize,
        id: SharedString,
        summary: SharedString,
    },
    BashExecution {
        item_idx: usize,
        id: SharedString,
        command: SharedString,
        output: SharedString,
        exit_code: Option<i32>,
        cancelled: bool,
    },
    Custom {
        item_idx: usize,
        id: SharedString,
        custom_type: SharedString,
        content: SharedString,
    },
    SystemNotice {
        item_idx: usize,
        id: SharedString,
        message: SharedString,
    },
    SubagentCard {
        item_idx: usize,
        id: SharedString,
        session_id: SharedString,
        title: SharedString,
        description: Option<SharedString>,
        state: SubagentState,
        can_cancel: bool,
        latest_activity: Option<SharedString>,
    },
    SessionMessage {
        item_idx: usize,
        id: SharedString,
        key: SharedString,
        message_id: SharedString,
        sender_session_id: Option<SharedString>,
        recipient_session_id: Option<SharedString>,
        incoming: bool,
        from_parent: bool,
        peer_title: Option<SharedString>,
        text: SharedString,
    },
    TurnFooter {
        turn_key: SharedString,
        selector_id: SharedString,
        item_idx: usize,
        duration_ms: Option<u64>,
        copy_item_idx: Option<usize>,
        copy_fallback_text: Option<SharedString>,
    },
    WaitingIndicator,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::workspace) struct ToolExpandedContent {
    pub(super) edit_diff: Option<(SharedString, SharedString)>,
    pub(super) args_pretty: Option<SharedString>,
    pub(super) output: Option<SharedString>,
    pub(super) is_error: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum CachedRawText {
    Single(SharedString),
    Pair(SharedString, SharedString),
}

impl CachedRawText {
    fn matches(&self, raw: &RawTextRef<'_>) -> bool {
        match (self, raw) {
            (Self::Single(a), RawTextRef::Single(b)) => a.as_ref() == b.as_ref(),
            (Self::Pair(a1, a2), RawTextRef::Pair(b1, b2)) => {
                a1.as_ref() == b1.as_ref() && a2.as_ref() == b2.as_ref()
            }
            _ => false,
        }
    }
}

enum RawTextRef<'a> {
    Single(&'a SharedString),
    Pair(&'a SharedString, &'a SharedString),
}

impl RawTextRef<'_> {
    fn into_cached(&self) -> CachedRawText {
        match self {
            Self::Single(text) => CachedRawText::Single((*text).clone()),
            Self::Pair(first, second) => CachedRawText::Pair((*first).clone(), (*second).clone()),
        }
    }
}

pub(super) struct CachedTextView {
    pub(super) state: Entity<TextViewState>,
    focus_id: ElementId,
    extensions: MarkdownExtensions,
    has_rich_extensions: bool,
    pub(super) text: SharedString,
    pub(super) raw_text: CachedRawText,
    last_used: u64,
}

fn derived_code_size(body_size: Pixels) -> Pixels {
    (body_size - px(1.)).clamp(px(9.), body_size)
}

fn derived_meta_size(body_size: Pixels) -> Pixels {
    (body_size - px(1.)).clamp(px(9.), body_size)
}

fn derived_micro_size(body_size: Pixels) -> Pixels {
    (body_size - px(1.5)).clamp(px(8.5), body_size)
}

#[derive(Clone, PartialEq, Eq)]
struct StyleCacheKey {
    is_dark: bool,
    body_size_bits: u32,
    rem_size_bits: u32,
    code_font: SharedString,
    bg: Hsla,
    soft_bg: Hsla,
    fg: Hsla,
    highlight_ptr: usize,
}

type CodeBlockActionsArc =
    Arc<dyn Fn(&gpui_base::text::CodeBlock, &mut Window, &mut App) -> AnyElement + Send + Sync>;
type LinkClickArc = Arc<dyn Fn(&SharedString, &ClickEvent, &mut Window, &mut App) + Send + Sync>;
type LinkTooltipArc =
    Arc<dyn Fn(&SharedString, &mut Window, &mut App) -> Task<Option<AnyView>> + Send + Sync>;
type InteractiveLinkArc = Arc<dyn Fn(&SharedString) -> bool + Send + Sync>;
type ImageSourceArc = Arc<dyn Fn(&SharedUri, Option<usize>) -> ImageSource + Send + Sync>;
type ImageClickArc = Arc<dyn Fn(&SharedString, &ClickEvent, &mut Window, &mut App) + Send + Sync>;
type ImageContextMenuArc = Arc<
    dyn Fn(&SharedString, Option<&SharedString>, &ClickEvent, &mut Window, &mut App) + Send + Sync,
>;

#[derive(Clone, Copy, PartialEq, Eq)]
struct HandlerCacheKey {
    repository_ptr: usize,
    code_languages_ptr: usize,
    theme_mode: ThemeMode,
}

#[derive(Clone)]
struct CachedTextViewHandlers {
    key: HandlerCacheKey,
    code_block_actions: CodeBlockActionsArc,
    link_click: LinkClickArc,
    link_tooltip: LinkTooltipArc,
    interactive_link: InteractiveLinkArc,
    image_source: Option<ImageSourceArc>,
    image_click: Option<ImageClickArc>,
    image_context_menu: Option<ImageContextMenuArc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TurnEntry {
    turn_key: SharedString,
    selector_id: SharedString,
    item_range: Range<usize>,
    row_range: Range<usize>,
}

struct PooledRowView {
    entity: Entity<TranscriptRowView>,
    snapshot: CachedRowSnapshot,
    last_used: u64,
    notified_generation: u64,
}

#[derive(Clone, Debug)]
struct ThrottledActivityState {
    displayed: SharedString,
    last_changed_at: Instant,
    pending: Option<SharedString>,
}

impl ThrottledActivityState {
    fn new(initial: SharedString, now: Instant) -> Self {
        Self {
            displayed: initial,
            last_changed_at: now,
            pending: None,
        }
    }

    fn update(&mut self, candidate: Option<SharedString>, now: Instant) -> Option<Duration> {
        let next = candidate?;
        if next == self.displayed {
            self.pending = None;
            return None;
        }
        let elapsed = now.saturating_duration_since(self.last_changed_at);
        if elapsed >= RUNNING_ACTIVITY_THROTTLE {
            self.displayed = next;
            self.last_changed_at = now;
            self.pending = None;
            None
        } else {
            self.pending = Some(next);
            Some(RUNNING_ACTIVITY_THROTTLE.saturating_sub(elapsed))
        }
    }

    fn flush_if_ready(&mut self, now: Instant) -> (bool, Option<Duration>) {
        if self.pending.is_none() {
            return (false, None);
        }
        let elapsed = now.saturating_duration_since(self.last_changed_at);
        if elapsed < RUNNING_ACTIVITY_THROTTLE {
            return (
                false,
                Some(RUNNING_ACTIVITY_THROTTLE.saturating_sub(elapsed)),
            );
        }
        let next = self.pending.take().unwrap();
        let changed = next != self.displayed;
        self.displayed = next;
        self.last_changed_at = now;
        (changed, None)
    }
}

#[derive(Clone)]
struct CachedRowSnapshot {
    row: TranscriptRow,
    is_first: bool,
    bottom_pad: Pixels,
    dim_for_edit: bool,
    colors: Palette,
    success_color: Hsla,
    body_size: Pixels,
    meta_size: Pixels,
    micro_size: Pixels,
    code_font: SharedString,
    style_epoch: u64,
    handlers_epoch: u64,
    md_style: DocumentMarkdownStyle,
    handlers: CachedTextViewHandlers,
    code_languages: Option<CodeLanguages>,
    repository: Option<Arc<Repository>>,
    workspace: WeakEntity<Workspace>,
    transcript: WeakEntity<AgentTranscriptView>,
    link_preview_host: Entity<LinkPreviewHost>,
    expanded_thinking: bool,
    expanded_tool: bool,
    expanded_session_message: bool,
    expanded_tool_content: Option<ToolExpandedContent>,
    step_frame: Option<StepGroupFrame>,
    step_frame_hovered: bool,
    active_streaming: bool,
    can_fork: bool,
    is_edit_target: bool,
    user_time_label: Option<SharedString>,
    assistant_text_view: Option<(Entity<TextViewState>, MarkdownExtensions)>,
    user_body_view: Option<Entity<TextViewState>>,
    thinking_view: Option<Entity<TextViewState>>,
    tool_views: Option<(
        Option<Entity<TextViewState>>,
        Option<Entity<TextViewState>>,
        Option<(SharedString, Entity<TextViewState>)>,
    )>,
    bash_output_view: Option<Entity<TextViewState>>,
    row_highlights: Option<Arc<RowSearchHighlights>>,
}

impl CachedRowSnapshot {
    fn same_visual(&self, other: &Self) -> bool {
        self.row == other.row
            && self.is_first == other.is_first
            && self.bottom_pad == other.bottom_pad
            && self.dim_for_edit == other.dim_for_edit
            && (
                self.colors.bg,
                self.colors.soft,
                self.colors.hover,
                self.colors.border,
                self.colors.ink,
                self.colors.muted,
                self.colors.accent,
                self.colors.danger,
                self.colors.warning,
            ) == (
                other.colors.bg,
                other.colors.soft,
                other.colors.hover,
                other.colors.border,
                other.colors.ink,
                other.colors.muted,
                other.colors.accent,
                other.colors.danger,
                other.colors.warning,
            )
            && self.success_color == other.success_color
            && self.body_size == other.body_size
            && self.meta_size == other.meta_size
            && self.micro_size == other.micro_size
            && self.code_font == other.code_font
            && self.style_epoch == other.style_epoch
            && self.handlers_epoch == other.handlers_epoch
            && option_arc_ptr_eq(&self.code_languages, &other.code_languages)
            && option_arc_ptr_eq(&self.repository, &other.repository)
            && self.expanded_thinking == other.expanded_thinking
            && self.expanded_tool == other.expanded_tool
            && self.expanded_session_message == other.expanded_session_message
            && self.expanded_tool_content == other.expanded_tool_content
            && self.step_frame == other.step_frame
            && self.step_frame_hovered == other.step_frame_hovered
            && self.active_streaming == other.active_streaming
            && self.can_fork == other.can_fork
            && self.is_edit_target == other.is_edit_target
            && self.user_time_label == other.user_time_label
            && self
                .assistant_text_view
                .as_ref()
                .map(|(s, _)| s.entity_id())
                == other
                    .assistant_text_view
                    .as_ref()
                    .map(|(s, _)| s.entity_id())
            && self.user_body_view.as_ref().map(Entity::entity_id)
                == other.user_body_view.as_ref().map(Entity::entity_id)
            && self.thinking_view.as_ref().map(Entity::entity_id)
                == other.thinking_view.as_ref().map(Entity::entity_id)
            && match (&self.tool_views, &other.tool_views) {
                (Some((ad, aa, ao)), Some((bd, ba, bo))) => {
                    ad.as_ref().map(Entity::entity_id) == bd.as_ref().map(Entity::entity_id)
                        && aa.as_ref().map(Entity::entity_id) == ba.as_ref().map(Entity::entity_id)
                        && ao.as_ref().map(|(t, s)| (t, s.entity_id()))
                            == bo.as_ref().map(|(t, s)| (t, s.entity_id()))
                }
                (None, None) => true,
                _ => false,
            }
            && self.bash_output_view.as_ref().map(Entity::entity_id)
                == other.bash_output_view.as_ref().map(Entity::entity_id)
            && option_arc_ptr_eq(&self.row_highlights, &other.row_highlights)
    }
}

fn option_arc_ptr_eq<T: ?Sized>(a: &Option<Arc<T>>, b: &Option<Arc<T>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

struct TranscriptRowView {
    snapshot: CachedRowSnapshot,
    #[cfg(test)]
    row_render_count: Rc<Cell<usize>>,
}

impl Render for TranscriptRowView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        self.row_render_count.set(self.row_render_count.get() + 1);

        self.snapshot.render()
    }
}

/// Isolated, virtualized transcript view rendered via `gpui::list(ListState)`.
///
/// Never reads `Workspace` during `render()`, so scrolling, streaming tail
/// updates, and tool/thinking toggles repaint only this view without
/// triggering `Workspace::render()`, and typing in the composer/editor skips
/// re-rendering this view via `.cached(...)`.
pub(in crate::workspace) struct AgentTranscriptView {
    pub(super) workspace: WeakEntity<Workspace>,
    pub(super) list_state: ListState,
    pub(super) rows: Vec<TranscriptRow>,
    synced_item_count: usize,
    turns: Vec<TurnEntry>,
    has_waiting_indicator: bool,
    active_streaming: bool,
    tail_has_visible_assistant: bool,
    editing_from_item: Option<usize>,
    can_fork: bool,
    fork_entry_ids: HashMap<usize, SharedString>,
    expanded_groups: HashSet<SharedString>,
    hovered_step_group: Option<(SharedString, SharedString)>,
    expanded_thinking: HashSet<SharedString>,
    expanded_tools: HashSet<SharedString>,
    expanded_session_messages: HashSet<SharedString>,
    promoted_groups: HashSet<SharedString>,
    seen_text_keys: HashSet<SharedString>,
    expanded_tool_cache: HashMap<SharedString, ToolExpandedContent>,
    running_activity_states: HashMap<SharedString, ThrottledActivityState>,
    running_activity_timer: Task<()>,
    relative_time_now_secs: i64,
    relative_time_timer: Task<()>,
    relative_time_timer_armed: bool,
    pub(super) text_view_cache: HashMap<SharedString, CachedTextView>,
    text_view_focus_ids: HashSet<ElementId>,
    row_pool: HashMap<SharedString, PooledRowView>,
    pub(super) search: AgentSearchState,
    lru_clock: u64,
    style_epoch: u64,
    handlers_epoch: u64,
    notify_generation: u64,
    code_languages: Option<CodeLanguages>,
    repository: Option<Arc<Repository>>,
    displayed_images: Entity<DisplayedImages>,
    image_thumbnails: Entity<ImageThumbnails>,
    link_preview_host: Entity<LinkPreviewHost>,
    pub(super) font_size: Pixels,
    cached_md_style: Option<(StyleCacheKey, DocumentMarkdownStyle)>,
    cached_handlers: Option<CachedTextViewHandlers>,
    last_viewport_width: Rc<Cell<Option<Pixels>>>,
    _theme_subscription: Subscription,
    _image_subscription: Subscription,
    #[cfg(test)]
    pub(crate) render_count: Cell<usize>,
    #[cfg(test)]
    pub(crate) last_frame_rendered_rows: Cell<usize>,
    #[cfg(test)]
    pub(crate) row_render_count: Rc<Cell<usize>>,
}

impl AgentTranscriptView {
    pub(in crate::workspace) fn new(
        workspace: WeakEntity<Workspace>,
        list_state: ListState,
        font_size: Pixels,
        cx: &mut Context<Self>,
    ) -> Self {
        list_state.set_follow_mode(FollowMode::Tail);
        list_state.set_pixel_aligned_scroll(true);
        let theme_subscription = cx.observe_global::<Theme>(|this, cx| {
            this.cached_md_style = None;
            this.cached_handlers = None;
            this.style_epoch += 1;
            this.handlers_epoch += 1;
            this.invalidate_all_pooled_rows(cx);
            this.list_state.remeasure();
            cx.notify();
        });
        let displayed_images = DisplayedImages::new(cx);
        let image_thumbnails = ImageThumbnails::new(cx);
        let _image_subscription = Self::subscribe_displayed_images(&displayed_images, cx);
        Self {
            workspace,
            list_state,
            rows: Vec::new(),
            synced_item_count: 0,
            turns: Vec::new(),
            has_waiting_indicator: false,
            active_streaming: false,
            tail_has_visible_assistant: false,
            editing_from_item: None,
            can_fork: false,
            fork_entry_ids: HashMap::new(),
            expanded_groups: HashSet::new(),
            hovered_step_group: None,
            expanded_thinking: HashSet::new(),
            expanded_tools: HashSet::new(),
            expanded_session_messages: HashSet::new(),
            promoted_groups: HashSet::new(),
            seen_text_keys: HashSet::new(),
            expanded_tool_cache: HashMap::new(),
            running_activity_states: HashMap::new(),
            running_activity_timer: Task::ready(()),
            relative_time_now_secs: git_time::unix_now(),
            relative_time_timer: Task::ready(()),
            relative_time_timer_armed: false,
            text_view_cache: HashMap::new(),
            text_view_focus_ids: HashSet::new(),
            row_pool: HashMap::new(),
            search: AgentSearchState::default(),
            lru_clock: 0,
            style_epoch: 0,
            handlers_epoch: 0,
            notify_generation: 1,
            code_languages: LanguageResources::installed().code_languages(),
            repository: None,
            displayed_images,
            image_thumbnails,
            link_preview_host: cx.new(|_| LinkPreviewHost::new()),
            font_size,
            cached_md_style: None,
            cached_handlers: None,
            last_viewport_width: Rc::new(Cell::new(None)),
            _theme_subscription: theme_subscription,
            _image_subscription,
            #[cfg(test)]
            render_count: Cell::new(0),
            #[cfg(test)]
            last_frame_rendered_rows: Cell::new(0),
            #[cfg(test)]
            row_render_count: Rc::new(Cell::new(0)),
        }
    }

    #[cfg(test)]
    pub(in crate::workspace) fn font_size(&self) -> Pixels {
        self.font_size
    }

    pub(in crate::workspace) fn set_font_size(
        &mut self,
        font_size: Pixels,
        cx: &mut Context<Self>,
    ) {
        if self.font_size == font_size {
            return;
        }
        self.font_size = font_size;
        self.cached_md_style = None;
        self.style_epoch += 1;
        self.invalidate_all_pooled_rows(cx);
        self.list_state.remeasure();
        cx.notify();
    }

    fn subscribe_displayed_images(
        displayed_images: &Entity<DisplayedImages>,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.observe(displayed_images, |this, display, cx| {
            let blocks = display.update(cx, |images, _| images.take_changed_blocks());
            if !blocks.is_empty() {
                for entry in this.text_view_cache.values() {
                    entry
                        .state
                        .update(cx, |state, cx| state.invalidate_inline_layout(cx));
                }
                this.list_state.remeasure();
                cx.notify();
            }
        })
    }

    pub(in crate::workspace) fn set_code_languages(
        &mut self,
        code_languages: Option<CodeLanguages>,
        cx: &mut Context<Self>,
    ) {
        let same = match (&self.code_languages, &code_languages) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.code_languages = code_languages;
            self.cached_handlers = None;
            self.handlers_epoch += 1;
            self.invalidate_all_pooled_rows(cx);
            cx.notify();
        }
    }

    pub(in crate::workspace) fn set_repository(
        &mut self,
        repository: Option<Arc<Repository>>,
        cx: &mut Context<Self>,
    ) {
        let same = match (&self.repository, &repository) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.repository = repository;
            self.displayed_images = DisplayedImages::new(cx);
            self.image_thumbnails = ImageThumbnails::new(cx);
            self._image_subscription = Self::subscribe_displayed_images(&self.displayed_images, cx);
            self.cached_handlers = None;
            self.handlers_epoch += 1;
            self.invalidate_all_pooled_rows(cx);
            cx.notify();
        }
    }

    pub(in crate::workspace) fn set_streaming(&mut self, streaming: bool, cx: &mut Context<Self>) {
        let should_wait = streaming && !self.tail_has_visible_assistant;
        let waiting_changed = self.reconcile_waiting_indicator(should_wait);
        if self.active_streaming != streaming || waiting_changed {
            if self.active_streaming != streaming {
                if !streaming {
                    self.running_activity_states.clear();
                    self.running_activity_timer = Task::ready(());
                    let mut changed_rows = Vec::new();
                    for (row_idx, row) in self.rows.iter_mut().enumerate() {
                        if let TranscriptRow::TurnStepsSummary {
                            running,
                            running_activity,
                            ..
                        } = row
                            && (*running || running_activity.is_some())
                        {
                            *running = false;
                            *running_activity = None;
                            changed_rows.push(row_idx);
                        }
                    }
                    for row_idx in changed_rows {
                        self.list_state.remeasure_items(row_idx..row_idx + 1);
                    }
                }
                self.invalidate_all_pooled_rows(cx);
            }
            self.active_streaming = streaming;
            cx.notify();
        }
    }

    pub(in crate::workspace) fn set_editing_from(
        &mut self,
        item_idx: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        if self.editing_from_item != item_idx {
            self.editing_from_item = item_idx;
            self.invalidate_all_pooled_rows(cx);
            cx.notify();
        }
    }

    pub(in crate::workspace) fn sync_fork_state(
        &mut self,
        items: &[TranscriptItem],
        fork_messages: &[ForkMessage],
        can_fork: bool,
        cx: &mut Context<Self>,
    ) {
        let next_map = map_fork_entry_ids(items, fork_messages);
        if self.can_fork == can_fork && self.fork_entry_ids == next_map {
            return;
        }
        let can_fork_changed = self.can_fork != can_fork;
        self.can_fork = can_fork;
        self.fork_entry_ids = next_map;

        let mut changed_rows = Vec::new();
        for (row_idx, row) in self.rows.iter_mut().enumerate() {
            if let TranscriptRow::User {
                item_idx,
                fork_entry_id,
                ..
            } = row
            {
                let next_entry = self.fork_entry_ids.get(item_idx).cloned();
                if *fork_entry_id != next_entry {
                    *fork_entry_id = next_entry;
                    changed_rows.push(row_idx);
                }
            }
        }
        if can_fork_changed {
            self.invalidate_all_pooled_rows(cx);
        } else {
            for &row_idx in &changed_rows {
                if let Some(key) = self.rows.get(row_idx).and_then(row_pool_key) {
                    self.invalidate_pooled_row(&key, cx);
                }
            }
        }
        for row_idx in changed_rows {
            self.list_state.remeasure_items(row_idx..row_idx + 1);
        }
        cx.notify();
    }

    pub(in crate::workspace) fn reset_all(
        &mut self,
        items: &[TranscriptItem],
        _last_error: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.rows.clear();
        self.synced_item_count = items.len();
        self.turns.clear();
        self.expanded_groups.clear();
        self.hovered_step_group = None;
        self.expanded_thinking.clear();
        self.expanded_tools.clear();
        self.expanded_session_messages.clear();
        self.promoted_groups.clear();
        self.seen_text_keys.clear();
        self.expanded_tool_cache.clear();
        self.running_activity_states.clear();
        self.running_activity_timer = Task::ready(());
        self.text_view_cache.clear();
        self.text_view_focus_ids.clear();
        self.row_pool.clear();
        self.search.clear_for_reset();
        self.link_preview_host.update(cx, |host, cx| host.clear(cx));
        self.has_waiting_indicator = false;
        self.editing_from_item = None;
        self.relative_time_now_secs = git_time::unix_now();
        self.tail_has_visible_assistant = last_item_has_visible_assistant(items);

        for (item_idx, item) in items.iter().enumerate() {
            if let TranscriptItem::Assistant { id, blocks, .. } = item {
                for (block_idx, block) in blocks.iter().enumerate() {
                    if let AssistantBlock::Text { text } = block
                        && !text.trim().is_empty()
                    {
                        self.seen_text_keys
                            .insert(text_block_key(id, item_idx, block_idx));
                    }
                }
            }
        }

        let turn_ranges = partition_turns(items);
        let turn_count = turn_ranges.len();
        for (turn_idx, (turn_key, selector_id, item_range)) in turn_ranges.into_iter().enumerate() {
            let is_last_turn = turn_idx + 1 == turn_count;
            let mut built_rows = build_turn_rows(
                items,
                item_range.clone(),
                &turn_key,
                &selector_id,
                is_last_turn,
                self.active_streaming,
                &self.expanded_groups,
                &self.fork_entry_ids,
            );
            self.apply_running_activity_throttle(&mut built_rows, cx);
            let row_start = self.rows.len();
            self.rows.extend(built_rows);
            let row_end = self.rows.len();
            self.turns.push(TurnEntry {
                turn_key,
                selector_id,
                item_range,
                row_range: row_start..row_end,
            });
        }

        if should_show_waiting_indicator(self.active_streaming, items) {
            self.rows.push(TranscriptRow::WaitingIndicator);
            self.has_waiting_indicator = true;
        }

        let hints: Vec<Pixels> = self
            .rows
            .iter()
            .map(|row| estimate_row_height(row, false, self.font_size))
            .collect();
        self.list_state.reset(0);
        self.list_state.splice_with_height_hints(0..0, hints);
        self.list_state.set_follow_mode(FollowMode::Tail);
        self.list_state.scroll_to_end();
        self.refresh_relative_time_timer(cx);
        self.refresh_find_immediately(cx);
        cx.notify();
    }

    pub(in crate::workspace) fn on_turn_settled(
        &mut self,
        items: &[TranscriptItem],
        _aborted: bool,
        cx: &mut Context<Self>,
    ) {
        self.active_streaming = false;
        self.running_activity_states.clear();
        self.running_activity_timer = Task::ready(());
        self.tail_has_visible_assistant = last_item_has_visible_assistant(items);
        self.reconcile_waiting_indicator(false);
        if let Some(turn_idx) = self.turns.len().checked_sub(1) {
            self.rebuild_turn(turn_idx, items, cx);
        } else {
            cx.notify();
        }
        self.schedule_find_refresh(cx);
    }

    pub(in crate::workspace) fn sync_item_at(
        &mut self,
        items: &[TranscriptItem],
        item_idx: usize,
        cx: &mut Context<Self>,
    ) {
        if item_idx > self.synced_item_count || item_idx >= items.len() {
            return;
        }

        let item = &items[item_idx];
        self.refresh_expanded_tools_for_item(item);

        if item_idx == self.synced_item_count {
            if matches!(
                item,
                TranscriptItem::User { .. }
                    | TranscriptItem::SessionMessage {
                        from_parent: true,
                        ..
                    }
            ) || self.turns.is_empty()
            {
                let (turn_key, selector_id) = turn_identity(item_idx, item);
                let insert_at = self.content_row_end();
                self.turns.push(TurnEntry {
                    turn_key,
                    selector_id,
                    item_range: item_idx..item_idx + 1,
                    row_range: insert_at..insert_at,
                });
            } else if let Some(last_turn) = self.turns.last_mut() {
                last_turn.item_range.end = item_idx + 1;
            }
            self.synced_item_count += 1;
        }

        let Some(turn_idx) = self
            .turns
            .iter()
            .position(|turn| turn.item_range.contains(&item_idx))
        else {
            return;
        };

        let mut saw_new_text = false;
        if let TranscriptItem::Assistant { id, blocks, .. } = item {
            for (block_idx, block) in blocks.iter().enumerate() {
                if let AssistantBlock::Text { text } = block
                    && !text.trim().is_empty()
                    && self
                        .seen_text_keys
                        .insert(text_block_key(id, item_idx, block_idx))
                {
                    saw_new_text = true;
                }
            }
        }

        if saw_new_text {
            self.auto_collapse_expanded_details(turn_idx, items, cx);
        } else {
            self.promote_expanded_single_step_groups(turn_idx, items);
        }

        self.rebuild_turn(turn_idx, items, cx);
        if self.sync_waiting_indicator_for_items(items) {
            cx.notify();
        }
        self.schedule_find_refresh(cx);
    }

    pub(in crate::workspace) fn sync_tool_call(
        &mut self,
        items: &[TranscriptItem],
        item_idx: usize,
        call_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = items.get(item_idx) else {
            return;
        };
        let key = SharedString::from(call_id);
        if self.expanded_tools.contains(&key) {
            if let TranscriptItem::Assistant { blocks, .. } = item {
                for block in blocks {
                    if let AssistantBlock::ToolCall {
                        id,
                        name,
                        arguments,
                        arguments_raw,
                        partial_output,
                        output,
                        is_error,
                        ..
                    } = block
                        && id == call_id
                    {
                        self.expanded_tool_cache.insert(
                            key.clone(),
                            build_tool_expanded_content(
                                name,
                                arguments,
                                arguments_raw,
                                partial_output.as_deref(),
                                output.as_deref(),
                                *is_error,
                            ),
                        );
                        break;
                    }
                }
            }
            if let Some(row_idx) = self.find_tool_row_index(call_id) {
                self.invalidate_pooled_row(&key, cx);
                self.list_state.remeasure_items(row_idx..row_idx + 1);
                cx.notify();
            }
        }
        self.sync_item_at(items, item_idx, cx);
    }

    fn refresh_expanded_tools_for_item(&mut self, item: &TranscriptItem) {
        if !self.expanded_tools.is_empty()
            && let TranscriptItem::Assistant { blocks, .. } = item
        {
            for block in blocks {
                if let AssistantBlock::ToolCall {
                    id,
                    name,
                    arguments,
                    arguments_raw,
                    partial_output,
                    output,
                    is_error,
                    ..
                } = block
                {
                    let key = SharedString::from(id.as_str());
                    if self.expanded_tools.contains(&key) {
                        self.expanded_tool_cache.insert(
                            key,
                            build_tool_expanded_content(
                                name,
                                arguments,
                                arguments_raw,
                                partial_output.as_deref(),
                                output.as_deref(),
                                *is_error,
                            ),
                        );
                    }
                }
            }
        }
    }

    fn auto_collapse_expanded_details(
        &mut self,
        current_turn_idx: usize,
        items: &[TranscriptItem],
        cx: &mut Context<Self>,
    ) {
        if self.list_state.is_following_tail() {
            let earlier_turns: Vec<usize> = self
                .turns
                .iter()
                .enumerate()
                .filter(|(idx, turn)| {
                    *idx != current_turn_idx
                        && self
                            .expanded_groups
                            .iter()
                            .any(|key| key.starts_with(turn.turn_key.as_ref()))
                })
                .map(|(idx, _)| idx)
                .collect();

            let thinking_keys: Vec<SharedString> = self.expanded_thinking.drain().collect();
            let tool_keys: Vec<SharedString> = self.expanded_tools.drain().collect();
            let smsg_keys: Vec<SharedString> = self.expanded_session_messages.drain().collect();
            self.expanded_tool_cache.clear();
            self.expanded_groups.clear();
            self.prune_hovered_step_group();
            self.promoted_groups.clear();

            for key in thinking_keys {
                let pool_key = SharedString::from(format!("think:{key}"));
                self.invalidate_pooled_row(&pool_key, cx);
                if let Some(row_idx) = self.find_thinking_row_index(&key) {
                    self.list_state.remeasure_items(row_idx..row_idx + 1);
                }
            }
            for call_id in tool_keys {
                let pool_key = SharedString::from(format!("tool:{call_id}"));
                self.invalidate_pooled_row(&pool_key, cx);
                if let Some(row_idx) = self.find_tool_row_index(&call_id) {
                    self.list_state.remeasure_items(row_idx..row_idx + 1);
                }
            }
            for key in smsg_keys {
                let pool_key = SharedString::from(format!("smsg:{key}"));
                self.invalidate_pooled_row(&pool_key, cx);
                if let Some(row_idx) = self.find_session_message_row_index(&key) {
                    self.list_state.remeasure_items(row_idx..row_idx + 1);
                }
            }
            for earlier_idx in earlier_turns {
                self.rebuild_turn(earlier_idx, items, cx);
            }
            return;
        }

        let Some((turn_prefix, item_range)) = self
            .turns
            .get(current_turn_idx)
            .map(|turn| (format!("{}:", turn.turn_key), turn.item_range.clone()))
        else {
            return;
        };
        self.expanded_groups
            .retain(|key| !key.starts_with(&turn_prefix));
        self.prune_hovered_step_group();
        self.promoted_groups
            .retain(|key| !key.starts_with(&turn_prefix));
        for item_idx in item_range {
            if let Some(TranscriptItem::Assistant { id, blocks, .. }) = items.get(item_idx) {
                for (block_idx, block) in blocks.iter().enumerate() {
                    match block {
                        AssistantBlock::Thinking { .. } => {
                            let key = thinking_block_key(id, item_idx, block_idx);
                            if self.expanded_thinking.remove(&key) {
                                let pool_key = SharedString::from(format!("think:{key}"));
                                self.invalidate_pooled_row(&pool_key, cx);
                                if let Some(row_idx) = self.find_thinking_row_index(&key) {
                                    self.list_state.remeasure_items(row_idx..row_idx + 1);
                                }
                            }
                        }
                        AssistantBlock::ToolCall { id: call_id, .. } => {
                            let key = SharedString::from(call_id.as_str());
                            if self.expanded_tools.remove(&key) {
                                self.expanded_tool_cache.remove(&key);
                                let pool_key = SharedString::from(format!("tool:{key}"));
                                self.invalidate_pooled_row(&pool_key, cx);
                                if let Some(row_idx) = self.find_tool_row_index(call_id) {
                                    self.list_state.remeasure_items(row_idx..row_idx + 1);
                                }
                            }
                        }
                        AssistantBlock::SessionMessage {
                            message_id,
                            from_parent: false,
                            ..
                        } => {
                            let key =
                                session_message_key(id, item_idx, Some(block_idx), message_id);
                            if self.expanded_session_messages.remove(&key) {
                                let pool_key = SharedString::from(format!("smsg:{key}"));
                                self.invalidate_pooled_row(&pool_key, cx);
                                if let Some(row_idx) = self.find_session_message_row_index(&key) {
                                    self.list_state.remeasure_items(row_idx..row_idx + 1);
                                }
                            }
                        }
                        AssistantBlock::Text { .. }
                        | AssistantBlock::Subagent { .. }
                        | AssistantBlock::SessionMessage {
                            from_parent: true, ..
                        } => {}
                    }
                }
            } else if let Some(TranscriptItem::SessionMessage {
                id,
                message_id,
                from_parent: false,
                ..
            }) = items.get(item_idx)
            {
                let key = session_message_key(id, item_idx, None, message_id);
                if self.expanded_session_messages.remove(&key) {
                    let pool_key = SharedString::from(format!("smsg:{key}"));
                    self.invalidate_pooled_row(&pool_key, cx);
                    if let Some(row_idx) = self.find_session_message_row_index(&key) {
                        self.list_state.remeasure_items(row_idx..row_idx + 1);
                    }
                }
            }
        }
    }

    fn promote_expanded_single_step_groups(&mut self, turn_idx: usize, items: &[TranscriptItem]) {
        let Some(turn) = self.turns.get(turn_idx) else {
            return;
        };
        let is_last_turn = turn_idx + 1 == self.turns.len();
        for segment in segment_turn_items(
            items,
            turn.item_range.clone(),
            is_last_turn,
            self.active_streaming,
        ) {
            if let TurnSegment::Steps(steps, _) = segment
                && steps.len() >= 2
            {
                let group_key = steps[0].group_key(&turn.turn_key);
                if steps[0].is_expanded(
                    &self.expanded_thinking,
                    &self.expanded_tools,
                    &self.expanded_session_messages,
                ) && self.promoted_groups.insert(group_key.clone())
                {
                    self.expanded_groups.insert(group_key);
                }
            }
        }
    }

    fn apply_running_activity_throttle(
        &mut self,
        rows: &mut [TranscriptRow],
        cx: &mut Context<Self>,
    ) {
        let now = Instant::now();
        let mut min_delay: Option<Duration> = None;

        for row in rows.iter_mut() {
            if let TranscriptRow::TurnStepsSummary {
                group_key,
                running,
                running_activity,
                ..
            } = row
            {
                if !*running {
                    self.running_activity_states.remove(group_key);
                    *running_activity = None;
                    continue;
                }

                if let Some(state) = self.running_activity_states.get_mut(group_key) {
                    if let Some(delay) = state.update(running_activity.take(), now) {
                        min_delay = Some(min_delay.map_or(delay, |min| min.min(delay)));
                    }
                    *running_activity = Some(state.displayed.clone());
                } else {
                    let initial = running_activity.take().unwrap_or_else(|| {
                        SharedString::from(t!("agent.thinking_streaming").into_owned())
                    });
                    self.running_activity_states.insert(
                        group_key.clone(),
                        ThrottledActivityState::new(initial.clone(), now),
                    );
                    *running_activity = Some(initial);
                }
            }
        }

        if let Some(delay) = min_delay {
            self.schedule_running_activity_flush(delay, cx);
        } else if self.running_activity_states.is_empty() {
            self.running_activity_timer = Task::ready(());
        }
    }

    fn schedule_running_activity_flush(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let weak_view = cx.weak_entity();
        self.running_activity_timer = cx.spawn(async move |_, cx| {
            cx.background_executor().timer(delay).await;
            _ = weak_view.update(cx, |this, cx| {
                this.flush_pending_running_activities(cx);
            });
        });
    }

    fn flush_pending_running_activities(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let mut changed = false;
        let mut next_delay: Option<Duration> = None;
        let mut live_keys = HashSet::new();

        for (row_idx, row) in self.rows.iter_mut().enumerate() {
            if let TranscriptRow::TurnStepsSummary {
                group_key,
                running: true,
                running_activity,
                ..
            } = row
            {
                live_keys.insert(group_key.clone());
                if let Some(state) = self.running_activity_states.get_mut(group_key) {
                    let (row_changed, remaining) = state.flush_if_ready(now);
                    if let Some(delay) = remaining {
                        next_delay = Some(next_delay.map_or(delay, |min| min.min(delay)));
                    }
                    if row_changed || running_activity.as_ref() != Some(&state.displayed) {
                        *running_activity = Some(state.displayed.clone());
                        let pool_key = SharedString::from(format!("steps:{group_key}"));
                        if let Some(entry) = self.row_pool.get_mut(&pool_key) {
                            entry.notified_generation = self.notify_generation;
                            entry.entity.update(cx, |_, cx| cx.notify());
                        }
                        self.list_state.remeasure_items(row_idx..row_idx + 1);
                        changed = true;
                    }
                }
            }
        }

        self.running_activity_states
            .retain(|key, _| live_keys.contains(key));

        if let Some(delay) = next_delay {
            self.schedule_running_activity_flush(delay, cx);
        } else {
            self.running_activity_timer = Task::ready(());
        }

        if changed {
            cx.notify();
        }
    }

    fn format_relative_user_time(&self, timestamp_ms: u64) -> SharedString {
        let ts_secs = (timestamp_ms / 1000) as i64;
        let age = self.relative_time_now_secs.saturating_sub(ts_secs).max(0);
        SharedString::from(git_time::relative_age(age).into_owned())
    }

    fn refresh_relative_time_timer(&mut self, cx: &mut Context<Self>) {
        let has_user_timestamps = self.rows.iter().any(|row| {
            matches!(
                row,
                TranscriptRow::User {
                    timestamp_ms: Some(_),
                    ..
                }
            )
        });
        if !has_user_timestamps {
            self.relative_time_timer = Task::ready(());
            self.relative_time_timer_armed = false;
            return;
        }
        if self.relative_time_timer_armed {
            return;
        }
        self.relative_time_timer_armed = true;
        let weak_view = cx.weak_entity();
        self.relative_time_timer = cx.spawn(async move |_, cx| {
            cx.background_executor()
                .timer(Duration::from_secs(30))
                .await;
            _ = weak_view.update(cx, |this, cx| {
                this.tick_relative_times(cx);
            });
        });
    }

    fn tick_relative_times(&mut self, cx: &mut Context<Self>) {
        self.relative_time_timer_armed = false;
        let now_secs = git_time::unix_now();
        let mut changed = false;
        if now_secs != self.relative_time_now_secs {
            self.relative_time_now_secs = now_secs;
            let mut changed_keys = Vec::new();
            for (key, entry) in &self.row_pool {
                if let TranscriptRow::User {
                    timestamp_ms: Some(ts_ms),
                    ..
                } = &entry.snapshot.row
                {
                    let next_label = Some(self.format_relative_user_time(*ts_ms));
                    if entry.snapshot.user_time_label != next_label {
                        changed_keys.push((key.clone(), next_label));
                    }
                }
            }
            for (key, next_label) in changed_keys {
                if let Some(entry) = self.row_pool.get_mut(&key) {
                    entry.snapshot.user_time_label = next_label.clone();
                    entry.notified_generation = self.notify_generation;
                    entry.entity.update(cx, |view, cx| {
                        view.snapshot.user_time_label = next_label;
                        cx.notify();
                    });
                    changed = true;
                }
            }
        }
        if changed {
            cx.notify();
        }
        self.refresh_relative_time_timer(cx);
    }

    fn rebuild_turn(&mut self, turn_idx: usize, items: &[TranscriptItem], cx: &mut Context<Self>) {
        let Some(turn) = self.turns.get(turn_idx).cloned() else {
            return;
        };
        self.relative_time_now_secs = git_time::unix_now();
        let is_last_turn = turn_idx + 1 == self.turns.len();
        let old_range = turn.row_range.clone();
        let mut new_rows = build_turn_rows(
            items,
            turn.item_range.clone(),
            &turn.turn_key,
            &turn.selector_id,
            is_last_turn,
            self.active_streaming,
            &self.expanded_groups,
            &self.fork_entry_ids,
        );
        self.apply_running_activity_throttle(&mut new_rows, cx);
        let old_len = old_range.len();
        let new_len = new_rows.len();

        if old_len == new_len {
            let mut changed_any = false;
            for (offset, new_row) in new_rows.into_iter().enumerate() {
                let row_idx = old_range.start + offset;
                if self.rows[row_idx] != new_row {
                    if let Some(key) = row_pool_key(&self.rows[row_idx]) {
                        self.invalidate_pooled_row(&key, cx);
                    }
                    if let Some(key) = row_pool_key(&new_row) {
                        self.invalidate_pooled_row(&key, cx);
                    }
                    self.sync_cached_text_for_row(&new_row, cx);
                    self.rows[row_idx] = new_row;
                    self.list_state.remeasure_items(row_idx..row_idx + 1);
                    changed_any = true;
                }
            }
            if changed_any {
                self.refresh_relative_time_timer(cx);
                cx.notify();
            }
            return;
        }

        let common_prefix = self.rows[old_range.clone()]
            .iter()
            .zip(new_rows.iter())
            .take_while(|(a, b)| a == b)
            .count();
        let remaining_old = old_len - common_prefix;
        let remaining_new = new_len - common_prefix;
        let common_suffix = self.rows[old_range.start + common_prefix..old_range.end]
            .iter()
            .rev()
            .zip(new_rows[common_prefix..].iter().rev())
            .take(remaining_old.min(remaining_new))
            .take_while(|(a, b)| a == b)
            .count();

        let splice_start = old_range.start + common_prefix;
        let splice_end = old_range.end - common_suffix;
        let middle_end_in_new = new_len - common_suffix;
        let middle_new: Vec<TranscriptRow> = new_rows
            .into_iter()
            .skip(common_prefix)
            .take(middle_end_in_new - common_prefix)
            .collect();

        for row in &middle_new {
            self.sync_cached_text_for_row(row, cx);
            if let Some(key) = row_pool_key(row) {
                self.invalidate_pooled_row(&key, cx);
            }
        }
        for idx in splice_start..splice_end {
            if let Some(key) = row_pool_key(&self.rows[idx]) {
                self.invalidate_pooled_row(&key, cx);
            }
        }
        let hints: Vec<Pixels> = middle_new
            .iter()
            .map(|row| self.estimate_current_row_height(row))
            .collect();

        self.rows.splice(splice_start..splice_end, middle_new);
        self.turns[turn_idx].row_range = old_range.start..old_range.start + new_len;

        let delta = new_len as isize - old_len as isize;
        if delta != 0 {
            for later_turn in &mut self.turns[turn_idx + 1..] {
                later_turn.row_range.start =
                    later_turn.row_range.start.saturating_add_signed(delta);
                later_turn.row_range.end = later_turn.row_range.end.saturating_add_signed(delta);
            }
        }

        self.list_state
            .splice_with_height_hints(splice_start..splice_end, hints);
        if old_len == 0 && new_len > 0 && splice_start > 0 && !self.has_waiting_indicator {
            if let Some(key) = self.rows.get(splice_start - 1).and_then(row_pool_key) {
                self.invalidate_pooled_row(&key, cx);
            }
            self.list_state
                .remeasure_items(splice_start - 1..splice_start);
        }
        self.refresh_relative_time_timer(cx);
        cx.notify();
    }

    fn prune_hovered_step_group(&mut self) {
        if self
            .hovered_step_group
            .as_ref()
            .is_some_and(|(group_key, _)| !self.expanded_groups.contains(group_key))
        {
            self.hovered_step_group = None;
        }
    }

    fn set_step_group_hover(
        &mut self,
        group_key: SharedString,
        row_key: SharedString,
        hovered: bool,
        cx: &mut Context<Self>,
    ) {
        let prev_group = self.hovered_step_group.as_ref().map(|(g, _)| g.clone());
        if hovered {
            if self.expanded_groups.contains(&group_key) {
                self.hovered_step_group = Some((group_key, row_key));
            }
        } else if self
            .hovered_step_group
            .as_ref()
            .is_some_and(|(g, r)| g == &group_key && r == &row_key)
        {
            self.hovered_step_group = None;
        }
        let next_group = self.hovered_step_group.as_ref().map(|(g, _)| g.clone());
        if prev_group != next_group {
            cx.notify();
        }
    }

    fn toggle_step_group(
        &mut self,
        turn_key: SharedString,
        group_key: SharedString,
        cx: &mut Context<Self>,
    ) {
        let collapsing = self.expanded_groups.remove(&group_key);
        if !collapsing {
            self.expanded_groups.insert(group_key.clone());
        }
        self.prune_hovered_step_group();
        let summary_was_visible = collapsing
            && self
                .rows
                .iter()
                .position(|row| {
                    matches!(
                        row,
                        TranscriptRow::TurnStepsSummary { group_key: gk, .. } if gk == &group_key
                    )
                })
                .is_some_and(|idx| self.list_state.bounds_for_item(idx).is_some());
        let Some(turn_idx) = self.turns.iter().position(|turn| turn.turn_key == turn_key) else {
            return;
        };
        let Ok(Some((item_range, turn_items))) = self.workspace.read_with(cx, |ws, _| {
            let range = self.turns[turn_idx].item_range.clone();
            let transcript = ws
                .agent_panel
                .focused_subagent()
                .map(|sub| sub.transcript.as_slice())
                .unwrap_or(&ws.agent_panel.transcript);
            transcript
                .get(range.clone())
                .map(|slice| (range, slice.to_vec()))
        }) else {
            return;
        };
        let mut padded_items = vec![
            TranscriptItem::SystemNotice {
                id: String::new(),
                message: String::new(),
            };
            item_range.start
        ];
        padded_items.extend(turn_items);
        self.rebuild_turn(turn_idx, &padded_items, cx);
        if collapsing
            && !summary_was_visible
            && !self.list_state.is_following_tail()
            && let Some(summary_idx) = self.rows.iter().position(|row| {
                matches!(
                    row,
                    TranscriptRow::TurnStepsSummary { group_key: gk, .. } if gk == &group_key
                )
            })
        {
            self.list_state
                .navigate_to_reveal_item(summary_idx, false, true);
        }
    }

    pub(in crate::workspace) fn set_last_error(
        &mut self,
        _error: Option<&str>,
        _cx: &mut Context<Self>,
    ) {
    }

    pub(in crate::workspace) fn scroll_lines(&mut self, lines: f32, cx: &mut Context<Self>) {
        if lines < 0.0 {
            self.list_state.pause_following_tail();
        }
        let step = self.font_size.as_f32() * 1.6 * lines;
        self.list_state.navigate_by(px(step));
        cx.notify();
    }

    pub(in crate::workspace) fn scroll_page(&mut self, fraction: f32, cx: &mut Context<Self>) {
        if fraction < 0.0 {
            self.list_state.pause_following_tail();
        }
        let height = self.list_state.viewport_bounds().size.height;
        let page = if height > px(0.) { height } else { px(240.) };
        self.list_state.navigate_by(page * fraction);
        cx.notify();
    }

    pub(in crate::workspace) fn scroll_to_top(&mut self, cx: &mut Context<Self>) {
        self.list_state.pause_following_tail();
        self.list_state.navigate_to(ListOffset::default());
        cx.notify();
    }

    pub(in crate::workspace) fn scroll_to_bottom(&mut self, cx: &mut Context<Self>) {
        self.list_state.set_follow_mode(FollowMode::Tail);
        self.list_state.scroll_to_end();
        self.refresh_relative_time_timer(cx);
        self.refresh_find_immediately(cx);
        cx.notify();
    }

    pub(in crate::workspace) fn animate_scroll_to_bottom(&mut self, cx: &mut Context<Self>) {
        self.list_state.navigate_to_end();
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn cached_text_view_count(&self) -> usize {
        self.text_view_cache.len()
    }

    #[cfg(test)]
    pub(crate) fn row_count(&self) -> usize {
        self.rows.len()
    }

    #[cfg(test)]
    pub(crate) fn expanded_tool_cache_entry(&self, call_id: &str) -> Option<&ToolExpandedContent> {
        self.expanded_tool_cache.get(call_id)
    }

    #[cfg(test)]
    pub(crate) fn is_tool_expanded(&self, call_id: &str) -> bool {
        self.expanded_tools.contains(call_id)
    }

    #[cfg(test)]
    pub(crate) fn is_thinking_expanded(&self, key: &str) -> bool {
        self.expanded_thinking.contains(key)
    }

    #[cfg(test)]
    pub(crate) fn is_session_message_expanded(&self, key: &str) -> bool {
        self.expanded_session_messages.contains(key)
    }

    #[cfg(test)]
    pub(crate) fn is_group_expanded(&self, selector_id: &str) -> bool {
        self.rows.iter().any(|row| {
            matches!(
                row,
                TranscriptRow::TurnStepsSummary {
                    selector_id: sid,
                    expanded: true,
                    ..
                } if sid.as_ref() == selector_id
            )
        })
    }

    #[cfg(test)]
    pub(super) fn hovered_step_group(&self) -> Option<&SharedString> {
        self.hovered_step_group.as_ref().map(|(g, _)| g)
    }

    #[cfg(test)]
    pub(crate) fn summary_info(&self, selector_id: &str) -> Option<(usize, Vec<String>, bool)> {
        self.rows.iter().find_map(|row| match row {
            TranscriptRow::TurnStepsSummary {
                selector_id: sid,
                step_count,
                edited_files,
                running,
                ..
            } if sid.as_ref() == selector_id => Some((
                *step_count,
                edited_files.iter().map(|s| s.to_string()).collect(),
                *running,
            )),
            _ => None,
        })
    }

    #[cfg(test)]
    pub(crate) fn row_index_of_tool(&self, call_id: &str) -> Option<usize> {
        self.find_tool_row_index(call_id)
    }

    #[cfg(test)]
    pub(crate) fn row_index_of_assistant_text_containing(&self, needle: &str) -> Option<usize> {
        self.rows.iter().rposition(|row| {
            matches!(
                row,
                TranscriptRow::AssistantTextChunk { text, .. } if text.contains(needle)
            )
        })
    }

    #[cfg(test)]
    pub(crate) fn row_pool_len(&self) -> usize {
        self.row_pool.len()
    }

    #[cfg(test)]
    pub(crate) fn list_state(&self) -> &ListState {
        &self.list_state
    }

    fn content_row_end(&self) -> usize {
        let trailing = self.has_waiting_indicator as usize;
        self.rows.len().saturating_sub(trailing)
    }

    fn sync_waiting_indicator_for_items(&mut self, items: &[TranscriptItem]) -> bool {
        self.tail_has_visible_assistant = last_item_has_visible_assistant(items);
        let should_show = should_show_waiting_indicator(self.active_streaming, items);
        self.reconcile_waiting_indicator(should_show)
    }

    fn reconcile_waiting_indicator(&mut self, should_show: bool) -> bool {
        match (self.has_waiting_indicator, should_show) {
            (false, false) | (true, true) => false,
            (false, true) => {
                let idx = self.content_row_end();
                let row = TranscriptRow::WaitingIndicator;
                let hint = estimate_row_height(&row, false, self.font_size);
                self.rows.splice(idx..idx, [row]);
                self.has_waiting_indicator = true;
                self.list_state.splice_with_height_hints(idx..idx, [hint]);
                if idx > 0 {
                    self.list_state.remeasure_items(idx - 1..idx);
                }
                true
            }
            (true, false) => {
                let idx = self.content_row_end();
                debug_assert!(matches!(
                    self.rows.get(idx),
                    Some(TranscriptRow::WaitingIndicator)
                ));
                self.rows.remove(idx);
                self.has_waiting_indicator = false;
                self.list_state.splice(idx..idx + 1, 0);
                if idx > 0 {
                    self.list_state.remeasure_items(idx - 1..idx);
                }
                true
            }
        }
    }

    fn estimate_current_row_height(&self, row: &TranscriptRow) -> Pixels {
        let expanded = match row {
            TranscriptRow::AssistantThinking { key, .. } => self.expanded_thinking.contains(key),
            TranscriptRow::AssistantToolCall { call_id, .. } => {
                self.expanded_tools.contains(call_id)
            }
            TranscriptRow::SessionMessage {
                key, from_parent, ..
            } => !*from_parent && self.expanded_session_messages.contains(key),
            _ => false,
        };
        estimate_row_height(row, expanded, self.font_size)
    }

    fn find_tool_row_index(&self, call_id: &str) -> Option<usize> {
        self.rows.iter().rposition(|row| {
            matches!(
                row,
                TranscriptRow::AssistantToolCall { call_id: id, .. } if id.as_ref() == call_id
            )
        })
    }

    fn find_thinking_row_index(&self, key: &str) -> Option<usize> {
        self.rows.iter().rposition(|row| {
            matches!(
                row,
                TranscriptRow::AssistantThinking { key: k, .. } if k.as_ref() == key
            )
        })
    }

    fn find_session_message_row_index(&self, key: &str) -> Option<usize> {
        self.rows.iter().rposition(|row| {
            matches!(
                row,
                TranscriptRow::SessionMessage { key: k, .. } if k.as_ref() == key
            )
        })
    }

    fn sync_cached_text_for_row(&mut self, row: &TranscriptRow, cx: &mut Context<Self>) {
        if let TranscriptRow::AssistantTextChunk {
            cache_key, text, ..
        } = row
            && let Some(entry) = self.text_view_cache.get_mut(cache_key)
            && entry.text.as_ref() != text.as_ref()
        {
            entry.text = text.clone();
            entry.raw_text = CachedRawText::Single(text.clone());
            let text_clone = text.clone();
            entry.state.update(cx, |state, cx| {
                state.set_text(text_clone.as_ref(), cx);
            });
        }
    }

    fn build_panel_state(
        text: SharedString,
        transcript: WeakEntity<Self>,
        workspace: WeakEntity<Workspace>,
        cx: &mut Context<TextViewState>,
    ) -> (TextViewState, MarkdownExtensions) {
        let on_graphics_ready = move |cx: &mut App| {
            _ = transcript.update(cx, |this, cx| {
                this.invalidate_all_pooled_rows(cx);
                this.list_state.remeasure();
                cx.notify();
            });
        };
        let on_diagram_preview: Arc<DiagramPreviewFn> =
            Arc::new(move |source, title, copy, window, cx| {
                let copy = copy.map(|copy| PreviewCopy {
                    svg: copy.svg,
                    mermaid_source: Some(copy.source),
                });
                _ = workspace.update(cx, |this, cx| {
                    this.open_image_preview(source, title, copy, window, cx);
                });
            });
        let menu_preview = on_diagram_preview.clone();
        let on_diagram_context_menu: Arc<DiagramContextMenuFn> =
            Arc::new(move |request, position, window, cx| {
                mark_agent_context_menu_target();
                let selected = gpui_base::TextSelection::selected_text(window, cx);
                let preview = menu_preview.clone();
                window.defer(cx, move |window, cx| {
                    use gpui_component::menu::PopupMenu;
                    let menu = PopupMenu::build(window, cx, move |menu, _, _| {
                        let menu = populate_diagram_menu(menu, request, Some(preview));
                        append_selection_copy_item(menu, &selected)
                    });
                    if !menu.read(cx).is_empty() {
                        PopupMenu::show_at(menu, position, window, cx);
                    }
                });
            });
        build_panel_text_view(
            text,
            on_graphics_ready,
            Some(on_diagram_preview),
            Some(on_diagram_context_menu),
            cx,
        )
    }

    fn update_panel_state(
        state: &Entity<TextViewState>,
        text: SharedString,
        transcript: WeakEntity<Self>,
        workspace: WeakEntity<Workspace>,
        cx: &mut App,
    ) -> MarkdownExtensions {
        state.update(cx, |state, cx| {
            let on_graphics_ready = move |cx: &mut App| {
                _ = transcript.update(cx, |this, cx| {
                    this.invalidate_all_pooled_rows(cx);
                    this.list_state.remeasure();
                    cx.notify();
                });
            };
            let on_diagram_preview: Arc<DiagramPreviewFn> =
                Arc::new(move |source, title, copy, window, cx| {
                    let copy = copy.map(|copy| PreviewCopy {
                        svg: copy.svg,
                        mermaid_source: Some(copy.source),
                    });
                    _ = workspace.update(cx, |this, cx| {
                        this.open_image_preview(source, title, copy, window, cx);
                    });
                });
            let menu_preview = on_diagram_preview.clone();
            let on_diagram_context_menu: Arc<DiagramContextMenuFn> =
                Arc::new(move |request, position, window, cx| {
                    mark_agent_context_menu_target();
                    let selected = gpui_base::TextSelection::selected_text(window, cx);
                    let preview = menu_preview.clone();
                    window.defer(cx, move |window, cx| {
                        use gpui_component::menu::PopupMenu;
                        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
                            let menu = populate_diagram_menu(menu, request, Some(preview));
                            append_selection_copy_item(menu, &selected)
                        });
                        if !menu.read(cx).is_empty() {
                            PopupMenu::show_at(menu, position, window, cx);
                        }
                    });
                });
            crate::docs::update_panel_text_view(
                state,
                text,
                on_graphics_ready,
                Some(on_diagram_preview),
                Some(on_diagram_context_menu),
                cx,
            )
        })
    }

    fn get_or_create_text_view(
        &mut self,
        cache_key: &SharedString,
        text: &SharedString,
        streaming: bool,
        cx: &mut Context<Self>,
    ) -> (Entity<TextViewState>, MarkdownExtensions) {
        self.lru_clock += 1;
        let clock = self.lru_clock;
        let transcript = cx.weak_entity();
        let workspace = self.workspace.clone();

        if let Some(entry) = self.text_view_cache.get_mut(cache_key) {
            entry.last_used = clock;
            if !streaming && !entry.has_rich_extensions {
                if needs_rich_markdown_extensions(text.as_ref()) {
                    entry.extensions = Self::update_panel_state(
                        &entry.state,
                        text.clone(),
                        transcript.clone(),
                        workspace.clone(),
                        cx,
                    );
                } else if entry.text.as_ref() != text.as_ref() {
                    let next_text = text.clone();
                    entry.state.update(cx, |state, cx| {
                        state.set_text(next_text.as_ref(), cx);
                    });
                }
                entry.has_rich_extensions = true;
                entry.text = text.clone();
                entry.raw_text = CachedRawText::Single(text.clone());
            } else if entry.text.as_ref() != text.as_ref() {
                if !streaming
                    && entry.has_rich_extensions
                    && needs_rich_markdown_extensions(text.as_ref())
                {
                    entry.extensions = Self::update_panel_state(
                        &entry.state,
                        text.clone(),
                        transcript.clone(),
                        workspace.clone(),
                        cx,
                    );
                } else {
                    let next_text = text.clone();
                    entry.state.update(cx, |state, cx| {
                        state.set_text(next_text.as_ref(), cx);
                    });
                }
                entry.text = text.clone();
                entry.raw_text = CachedRawText::Single(text.clone());
            }
            return (entry.state.clone(), entry.extensions.clone());
        }

        let mut extensions = MarkdownExtensions::default();
        let state = cx.new(|cx| {
            if !streaming {
                let (state, ext) = Self::build_panel_state(text.clone(), transcript, workspace, cx);
                extensions = ext;
                state
            } else {
                TextViewState::markdown(text.as_ref(), cx)
            }
        });
        let focus_id = ElementId::from(state.read(cx).focus_handle());
        self.text_view_focus_ids.insert(focus_id.clone());
        self.text_view_cache.insert(
            cache_key.clone(),
            CachedTextView {
                state: state.clone(),
                focus_id,
                extensions: extensions.clone(),
                has_rich_extensions: !streaming,
                text: text.clone(),
                raw_text: CachedRawText::Single(text.clone()),
                last_used: clock,
            },
        );
        self.evict_lru_text_view(cache_key, cx);
        (state, extensions)
    }

    fn get_or_create_static_text_view(
        &mut self,
        cache_key: &SharedString,
        raw_source: RawTextRef<'_>,
        format_markdown: impl FnOnce() -> String,
        cx: &mut Context<Self>,
    ) -> Entity<TextViewState> {
        self.lru_clock += 1;
        let clock = self.lru_clock;

        if let Some(entry) = self.text_view_cache.get_mut(cache_key) {
            entry.last_used = clock;
            if !entry.raw_text.matches(&raw_source) {
                let markdown: SharedString = format_markdown().into();
                entry.raw_text = raw_source.into_cached();
                entry.text = markdown.clone();
                entry.state.update(cx, |state, cx| {
                    state.set_text(markdown.as_ref(), cx);
                });
            }
            return entry.state.clone();
        }

        let markdown: SharedString = format_markdown().into();
        let state = cx.new(|cx| TextViewState::markdown(markdown.as_ref(), cx));
        let focus_id = ElementId::from(state.read(cx).focus_handle());
        self.text_view_focus_ids.insert(focus_id.clone());
        self.text_view_cache.insert(
            cache_key.clone(),
            CachedTextView {
                state: state.clone(),
                focus_id,
                extensions: MarkdownExtensions::default(),
                has_rich_extensions: false,
                text: markdown,
                raw_text: raw_source.into_cached(),
                last_used: clock,
            },
        );
        self.evict_lru_text_view(cache_key, cx);
        state
    }

    fn evict_lru_text_view(&mut self, keep: &SharedString, cx: &App) {
        let protected_owner = self.link_preview_host.read(cx).active_owner_id(cx);
        if self.text_view_cache.len() > MAX_TEXT_VIEW_CACHE
            && let Some(evict_key) = self
                .text_view_cache
                .iter()
                .filter(|(k, v)| *k != keep && Some(v.state.entity_id()) != protected_owner)
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone())
        {
            if let Some(evicted) = self.text_view_cache.remove(&evict_key) {
                self.text_view_focus_ids.remove(&evicted.focus_id);
            }
        }
    }

    fn evict_lru_row_view(&mut self, keep: &SharedString) {
        while self.row_pool.len() > MAX_ROW_VIEW_POOL {
            let Some(evict_key) = self
                .row_pool
                .iter()
                .filter(|(k, _)| *k != keep)
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.row_pool.remove(&evict_key);
        }
    }

    pub(super) fn invalidate_pooled_row(&mut self, key: &SharedString, cx: &mut Context<Self>) {
        if let Some(entry) = self.row_pool.get_mut(key) {
            entry.notified_generation = self.notify_generation;
            entry.entity.update(cx, |_, cx| cx.notify());
        }
    }

    fn invalidate_all_pooled_rows(&mut self, cx: &mut Context<Self>) {
        let generation = self.notify_generation;
        for entry in self.row_pool.values_mut() {
            entry.notified_generation = generation;
            entry.entity.update(cx, |_, cx| cx.notify());
        }
    }

    fn markdown_style(&mut self, colors: Palette, cx: &App) -> (Pixels, DocumentMarkdownStyle) {
        let theme = cx.theme();
        let body_size = self.font_size;
        let code_size = derived_code_size(body_size);
        let rem_size = f32::from(theme.font_size).max(1.0);
        let paragraph_gap = rems(0.65 * f32::from(body_size) / rem_size);
        let code_font = ui_code_font(cx);
        let key = StyleCacheKey {
            is_dark: theme.is_dark(),
            body_size_bits: f32::from(body_size).to_bits(),
            rem_size_bits: rem_size.to_bits(),
            code_font,
            bg: colors.bg,
            soft_bg: colors.soft,
            fg: colors.ink,
            highlight_ptr: Arc::as_ptr(&theme.highlight_theme) as usize,
        };
        if let Some((cached_key, cached_style)) = &self.cached_md_style
            && *cached_key == key
        {
            return (body_size, cached_style.clone());
        }

        let style = document_markdown_style(body_size, code_size, paragraph_gap, true, cx);
        self.cached_md_style = Some((key, style.clone()));
        self.style_epoch += 1;
        (body_size, style)
    }

    fn text_view_handlers(&mut self, cx: &App) -> CachedTextViewHandlers {
        let key = HandlerCacheKey {
            repository_ptr: self
                .repository
                .as_ref()
                .map_or(0, |r| Arc::as_ptr(r) as usize),
            code_languages_ptr: self
                .code_languages
                .as_ref()
                .map_or(0, |langs| Arc::as_ptr(langs) as usize),
            theme_mode: cx.theme().mode,
        };
        if let Some(cached) = &self.cached_handlers
            && cached.key == key
        {
            return cached.clone();
        }

        let code_block_actions: CodeBlockActionsArc = Arc::new(|code, _, cx| {
            crate::docs::code_block_overlay(
                code.lang().filter(|l| !l.is_empty()),
                code.code(),
                "agent-code-lang",
                "agent-code-copy",
                true,
                cx,
            )
        });
        let workspace = self.workspace.clone();
        let link_click: LinkClickArc = Arc::new(move |href, event, window, cx| {
            if event.is_right_click() {
                show_agent_link_context_menu(
                    workspace.clone(),
                    href.clone(),
                    event.position(),
                    window,
                    cx,
                );
                return;
            }
            if matches!(
                event,
                ClickEvent::Mouse(click)
                    if matches!(click.up.button, MouseButton::Navigate(_))
            ) {
                return;
            }
            let href = href.as_ref();
            _ = workspace.update(cx, |this, cx| {
                this.open_agent_link(href, window, cx);
            });
        });
        let link_source =
            LinkPreviewSource::for_agent(self.repository.clone(), self.workspace.clone());
        let link_tooltip: LinkTooltipArc =
            Arc::new(move |target, window, cx| link_source.agent_link_tooltip(target, window, cx));
        let repo = self.repository.clone();
        let interactive_link: InteractiveLinkArc = Arc::new(move |target| {
            matches!(
                resolve_agent_destination(repo.as_deref(), target),
                Some(Destination::Local { .. })
            )
        });
        let (image_source, image_click, image_context_menu) = if let Some(repo) =
            self.repository.as_ref()
        {
            let doc_images = DocumentImages {
                root: repo.root.clone(),
                document: repo.root.join("AGENTS.md"),
                remote: None,
                allow_embedded: false,
                confined: true,
                display: self.displayed_images.clone(),
            };
            let thumbnails = self.image_thumbnails.clone();
            let preview_images = doc_images.clone();
            let menu_images = doc_images.clone();
            let preview_ws = self.workspace.clone();
            let menu_ws = self.workspace.clone();
            let source: ImageSourceArc = Arc::new(move |uri, block| {
                doc_images
                    .source(uri, block)
                    .map(|source| source.fit_to_display(&thumbnails))
                    .unwrap_or_else(|| {
                        ImageSource::Custom(Arc::new(|_, _| {
                            Some(Err(anyhow::anyhow!("Unsupported agent image source").into()))
                        }))
                    })
            });
            let click: ImageClickArc = Arc::new(move |uri, _, window, cx| {
                let Some(source) = preview_images.preview_source(uri, cx) else {
                    return;
                };
                let copy = preview_images
                    .svg_copy_source(uri, cx)
                    .map(|svg| PreviewCopy {
                        svg,
                        mermaid_source: None,
                    });
                let title: SharedString = if is_data_url(uri) {
                    t!("image.embedded").into_owned().into()
                } else {
                    uri.clone()
                };
                _ = preview_ws.update(cx, |this, cx| {
                    this.open_image_preview(source, title, copy, window, cx);
                });
            });
            let context_menu: ImageContextMenuArc =
                Arc::new(move |uri, link, event, window, cx| {
                    let uri = uri.clone();
                    let link = link.cloned();
                    let position = event.position();
                    let images = menu_images.clone();
                    let ws = menu_ws.clone();
                    mark_agent_context_menu_target();
                    let selected = gpui_base::TextSelection::selected_text(window, cx);
                    window.defer(cx, move |window, cx| {
                        use gpui_component::menu::{PopupMenu, PopupMenuItem};

                        let menu = PopupMenu::build(window, cx, move |menu, _, cx| {
                            let mut slot = Some(menu);
                            if let Some(link) = link.as_ref() {
                                _ = ws.read_with(cx, |this, _| {
                                    if let Some(menu) = slot.take() {
                                        let resolution =
                                            this.resolve_agent_link_target(link.as_ref());
                                        slot = Some(this.build_agent_link_menu(
                                            menu,
                                            resolution,
                                            link.as_ref(),
                                            &ws,
                                        ));
                                    }
                                });
                            }
                            let mut menu = slot.expect("menu slot remains populated");
                            let mut image_items = Vec::new();
                            if images.can_preview(&uri) {
                                let images_for_preview = images.clone();
                                let ws_for_preview = ws.clone();
                                let preview_uri = uri.clone();
                                image_items.push(
                                    PopupMenuItem::new(t!("docs.preview_image"))
                                        .icon(IconName::Eye)
                                        .on_click(move |_, window, cx| {
                                            let images_for_preview = images_for_preview.clone();
                                            let ws_for_preview = ws_for_preview.clone();
                                            let preview_uri = preview_uri.clone();
                                            window.defer(cx, move |window, cx| {
                                                let Some(source) = images_for_preview
                                                    .preview_source(&preview_uri, cx)
                                                else {
                                                    return;
                                                };
                                                let copy = images_for_preview
                                                    .svg_copy_source(&preview_uri, cx)
                                                    .map(|svg| PreviewCopy {
                                                        svg,
                                                        mermaid_source: None,
                                                    });
                                                let title: SharedString =
                                                    if is_data_url(&preview_uri) {
                                                        t!("image.embedded").into_owned().into()
                                                    } else {
                                                        preview_uri.clone()
                                                    };
                                                _ = ws_for_preview.update(cx, |this, cx| {
                                                    this.open_image_preview(
                                                        source, title, copy, window, cx,
                                                    );
                                                });
                                            });
                                        }),
                                );
                            }
                            if let Some(svg) = images.svg_copy_source(&uri, cx) {
                                image_items.extend(svg_copy_menu_items(svg));
                            }
                            if !is_data_url(&uri) {
                                let doc_path = images.document.clone();
                                let copy_label = match destination(&doc_path, &uri) {
                                    Some(Destination::Local { path, .. }) => {
                                        if crate::image_viewer::is_image(&path) {
                                            let ws_open = ws.clone();
                                            let open_uri = uri.clone();
                                            image_items.push(
                                                PopupMenuItem::new(t!("docs.open_in_workspace"))
                                                    .icon(IconName::FileInput)
                                                    .on_click(move |_, window, cx| {
                                                        _ = ws_open.update(cx, |this, cx| {
                                                            this.open_agent_link(
                                                                &open_uri, window, cx,
                                                            );
                                                        });
                                                    }),
                                            );
                                        }
                                        t!("docs.copy_image_path")
                                    }
                                    Some(Destination::External(url))
                                        if matches!(url.scheme(), "http" | "https") =>
                                    {
                                        image_items.push(PopupMenuItem::link(
                                            t!("docs.open_in_browser"),
                                            url.as_str(),
                                        ));
                                        t!("docs.copy_image_address")
                                    }
                                    _ => t!("docs.copy_image_address"),
                                };
                                let copy_uri = uri.clone();
                                image_items.push(
                                    PopupMenuItem::new(copy_label)
                                        .icon(IconName::Copy)
                                        .on_click(move |_, window, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy_uri.to_string(),
                                            ));
                                            toast::copied(copy_uri.as_ref(), window, cx);
                                        }),
                                );
                            }
                            if !image_items.is_empty() && !menu.is_empty() {
                                menu = menu.separator();
                            }
                            for item in image_items {
                                menu = menu.item(item);
                            }
                            append_selection_copy_item(menu, &selected)
                        });
                        if !menu.read(cx).is_empty() {
                            PopupMenu::show_at(menu, position, window, cx);
                        }
                    });
                });
            (Some(source), Some(click), Some(context_menu))
        } else {
            (None, None, None)
        };

        let handlers = CachedTextViewHandlers {
            key,
            code_block_actions,
            link_click,
            link_tooltip,
            interactive_link,
            image_source,
            image_click,
            image_context_menu,
        };
        self.cached_handlers = Some(handlers.clone());
        self.handlers_epoch += 1;
        handlers
    }

    fn toggle_thinking(&mut self, key: SharedString, cx: &mut Context<Self>) {
        if !self.expanded_thinking.remove(&key) {
            self.expanded_thinking.insert(key.clone());
        }
        let pool_key = SharedString::from(format!("think:{key}"));
        self.invalidate_pooled_row(&pool_key, cx);
        if let Some(row_idx) = self.find_thinking_row_index(&key) {
            self.list_state.remeasure_items(row_idx..row_idx + 1);
        }
        cx.notify();
    }

    fn toggle_session_message(&mut self, key: SharedString, cx: &mut Context<Self>) {
        if !self.expanded_session_messages.remove(&key) {
            self.expanded_session_messages.insert(key.clone());
        }
        let pool_key = SharedString::from(format!("smsg:{key}"));
        self.invalidate_pooled_row(&pool_key, cx);
        if let Some(row_idx) = self.find_session_message_row_index(&key) {
            self.list_state.remeasure_items(row_idx..row_idx + 1);
        }
        cx.notify();
    }

    fn toggle_tool_call(&mut self, call_id: SharedString, cx: &mut Context<Self>) {
        if self.expanded_tools.remove(&call_id) {
            self.expanded_tool_cache.remove(&call_id);
        } else {
            self.expanded_tools.insert(call_id.clone());
            if let Ok(Some(expanded)) = self.workspace.read_with(cx, |ws, _| {
                let transcript = ws
                    .agent_panel
                    .focused_subagent()
                    .map(|sub| sub.transcript.as_slice())
                    .unwrap_or(&ws.agent_panel.transcript);
                find_tool_call_in_transcript(transcript, &call_id)
            }) {
                self.expanded_tool_cache.insert(call_id.clone(), expanded);
            }
        }
        let pool_key = SharedString::from(format!("tool:{call_id}"));
        self.invalidate_pooled_row(&pool_key, cx);
        if let Some(row_idx) = self.find_tool_row_index(&call_id) {
            self.list_state.remeasure_items(row_idx..row_idx + 1);
        }
        cx.notify();
    }

    fn row_item_index(&self, _index: usize, row: &TranscriptRow) -> Option<usize> {
        match row {
            TranscriptRow::User { item_idx, .. }
            | TranscriptRow::AssistantTextChunk { item_idx, .. }
            | TranscriptRow::AssistantThinking { item_idx, .. }
            | TranscriptRow::AssistantToolCall { item_idx, .. }
            | TranscriptRow::AssistantError { item_idx, .. }
            | TranscriptRow::Compaction { item_idx, .. }
            | TranscriptRow::BranchSummary { item_idx, .. }
            | TranscriptRow::BashExecution { item_idx, .. }
            | TranscriptRow::Custom { item_idx, .. }
            | TranscriptRow::SystemNotice { item_idx, .. }
            | TranscriptRow::SubagentCard { item_idx, .. }
            | TranscriptRow::SessionMessage { item_idx, .. }
            | TranscriptRow::TurnFooter { item_idx, .. } => Some(*item_idx),
            TranscriptRow::TurnStepsSummary { first_item_idx, .. } => Some(*first_item_idx),
            TranscriptRow::WaitingIndicator => None,
        }
    }

    fn render_row(&mut self, index: usize, row_count: usize, cx: &mut Context<Self>) -> AnyElement {
        #[cfg(test)]
        self.last_frame_rendered_rows
            .set(self.last_frame_rendered_rows.get() + 1);

        let Some(row) = self.rows.get(index).cloned() else {
            return div().into_any_element();
        };

        let colors = Palette::for_mode(cx.theme().mode);
        let body_size = self.font_size;
        let meta_size = derived_meta_size(body_size);
        let bottom_pad =
            compute_row_bottom_pad(index, row_count, &row, self.rows.get(index + 1), None);

        let Some(key) = row_pool_key(&row) else {
            // Skip pooling for the animated WaitingIndicator.
            let dim_for_edit = self.compute_dim_for_edit(index, &row);
            let inner = h_flex()
                .id("agent-waiting-indicator")
                .debug_selector(|| "agent-waiting-indicator".into())
                .px_2()
                .py_1p5()
                .gap_2()
                .items_center()
                .child(Spinner::new().with_size(Size::XSmall).color(colors.accent))
                .child(
                    div()
                        .text_size(meta_size)
                        .text_color(colors.muted)
                        .child(t!("agent.waiting_for_response")),
                )
                .into_any_element();
            return div()
                .w_full()
                .min_w_0()
                .px_3()
                .when(index == 0, |row| row.pt_3())
                .pb(bottom_pad)
                .when(dim_for_edit, |row| row.opacity(0.45))
                .child(inner)
                .into_any_element();
        };

        let snapshot = self.prepare_row_snapshot(index, row_count, row, colors, cx);
        self.lru_clock += 1;
        let clock = self.lru_clock;
        let current_gen = self.notify_generation;

        let row_entity = if let Some(entry) = self.row_pool.get_mut(&key) {
            entry.last_used = clock;
            if !snapshot.same_visual(&entry.snapshot) {
                let already_notified_this_frame = entry.notified_generation + 1 == current_gen;
                entry.snapshot = snapshot.clone();
                entry.entity.update(cx, |view, cx| {
                    view.snapshot = snapshot;
                    if !already_notified_this_frame {
                        cx.notify();
                    }
                });
            }
            entry.entity.clone()
        } else {
            #[cfg(test)]
            let row_render_count = self.row_render_count.clone();
            let snapshot_for_view = snapshot.clone();
            let entity = cx.new(|_| TranscriptRowView {
                snapshot: snapshot_for_view,
                #[cfg(test)]
                row_render_count,
            });
            self.row_pool.insert(
                key.clone(),
                PooledRowView {
                    entity: entity.clone(),
                    snapshot,
                    last_used: clock,
                    notified_generation: 0,
                },
            );
            self.evict_lru_row_view(&key);
            entity
        };

        let viewport_w = self.last_viewport_width.get().unwrap_or(px(0.));
        let row_style = if viewport_w > px(0.) {
            div().w(viewport_w).style().clone()
        } else {
            div().w_full().style().clone()
        };
        row_entity.cached_movable(row_style)
    }

    fn compute_dim_for_edit(&self, index: usize, row: &TranscriptRow) -> bool {
        self.editing_from_item.is_some_and(|edit_target| {
            self.row_item_index(index, row)
                .is_some_and(|idx| idx > edit_target)
        })
    }

    fn apply_search_state_to_text_view(
        &mut self,
        cache_key: &SharedString,
        state: &Entity<TextViewState>,
        cx: &mut Context<Self>,
    ) {
        if let Some(ranges) = self.search.text_view_highlights.get(cache_key) {
            let accent = cx.theme().accent;
            super::search::apply_text_view_highlights(state, ranges, accent, cx);
            self.search.highlighted_text_views.insert(cache_key.clone());
        } else if self.search.highlighted_text_views.remove(cache_key) {
            state.update(cx, |tv, cx| tv.clear_range_highlights(cx));
        }
        if self
            .search
            .pending_reveal
            .as_ref()
            .is_some_and(|(pending_key, _)| pending_key == cache_key)
            && let Some((_, local_range)) = self.search.pending_reveal.take()
        {
            state.update(cx, |tv, cx| {
                _ = tv.scroll_to_range(local_range, None, true, cx);
            });
        }
    }

    fn prepare_row_snapshot(
        &mut self,
        index: usize,
        row_count: usize,
        row: TranscriptRow,
        colors: Palette,
        cx: &mut Context<Self>,
    ) -> CachedRowSnapshot {
        let step_frame = step_group_frame_for_row(&self.rows, index);
        let step_frame_hovered = step_frame.as_ref().is_some_and(|f| {
            self.hovered_step_group
                .as_ref()
                .is_some_and(|(hg, _)| hg == &f.group_key)
        });
        let bottom_pad = compute_row_bottom_pad(
            index,
            row_count,
            &row,
            self.rows.get(index + 1),
            step_frame.as_ref().map(|f| f.role),
        );
        let dim_for_edit = self.compute_dim_for_edit(index, &row);
        let success_color = cx.theme().success;
        let (body_size, md_style) = self.markdown_style(colors, cx);
        let meta_size = derived_meta_size(body_size);
        let micro_size = derived_micro_size(body_size);
        let code_font = ui_code_font(cx);
        let handlers = self.text_view_handlers(cx);

        let mut is_edit_target = false;
        let mut user_time_label = None;
        let mut expanded_thinking = false;
        let mut expanded_tool = false;
        let mut expanded_session_message = false;
        let mut expanded_tool_content = None;
        let row_highlights =
            row_pool_key(&row).and_then(|key| self.search.row_highlights.get(&key).cloned());
        let mut assistant_text_view = None;
        let mut user_body_view = None;
        let mut thinking_view = None;
        let mut tool_views = None;
        let mut bash_output_view = None;

        match &row {
            TranscriptRow::User {
                item_idx,
                id,
                body,
                timestamp_ms,
                ..
            } => {
                is_edit_target = self.editing_from_item == Some(*item_idx);
                user_time_label = timestamp_ms.map(|ts| self.format_relative_user_time(ts));
                if !body.trim().is_empty() {
                    let cache_key = SharedString::from(format!("agent-user-body:{id}:{item_idx}"));
                    let state = self.get_or_create_static_text_view(
                        &cache_key,
                        RawTextRef::Single(body),
                        || escape_literal_markdown(body.as_ref()),
                        cx,
                    );
                    self.apply_search_state_to_text_view(&cache_key, &state, cx);
                    user_body_view = Some(state);
                }
            }
            TranscriptRow::AssistantTextChunk {
                cache_key,
                text,
                streaming,
                ..
            } => {
                let (state, ext) = self.get_or_create_text_view(cache_key, text, *streaming, cx);
                self.apply_search_state_to_text_view(cache_key, &state, cx);
                assistant_text_view = Some((state, ext));
            }
            TranscriptRow::AssistantThinking {
                key,
                thinking,
                redacted,
                ..
            } => {
                expanded_thinking = !redacted && self.expanded_thinking.contains(key);
                if expanded_thinking && !redacted && !thinking.is_empty() {
                    let cache_key = SharedString::from(format!("agent-thinking-body:{key}"));
                    thinking_view = Some(self.get_or_create_static_text_view(
                        &cache_key,
                        RawTextRef::Single(thinking),
                        || escape_literal_markdown(thinking.as_ref()),
                        cx,
                    ));
                }
            }
            TranscriptRow::SessionMessage {
                key, from_parent, ..
            } => {
                expanded_session_message =
                    !*from_parent && self.expanded_session_messages.contains(key);
            }
            TranscriptRow::AssistantToolCall { call_id, .. } => {
                expanded_tool = self.expanded_tools.contains(call_id);
                if expanded_tool {
                    expanded_tool_content = self.expanded_tool_cache.get(call_id).cloned();
                    if let Some(detail) = &expanded_tool_content {
                        let diff_state =
                            detail.edit_diff.as_ref().and_then(|(old_text, new_text)| {
                                if old_text.is_empty() && new_text.is_empty() {
                                    return None;
                                }
                                let key = SharedString::from(format!("agent-tool-diff:{call_id}"));
                                Some(self.get_or_create_static_text_view(
                                    &key,
                                    RawTextRef::Pair(old_text, new_text),
                                    || {
                                        let mut diff_lines = Vec::new();
                                        for line in old_text.lines() {
                                            diff_lines.push(format!("- {line}"));
                                        }
                                        for line in new_text.lines() {
                                            diff_lines.push(format!("+ {line}"));
                                        }
                                        fenced_markdown("diff", &diff_lines.join("\n"))
                                    },
                                    cx,
                                ))
                            });
                        let args_state = detail.args_pretty.as_ref().map(|args| {
                            let key = SharedString::from(format!("agent-tool-args:{call_id}"));
                            self.get_or_create_static_text_view(
                                &key,
                                RawTextRef::Single(args),
                                || fenced_markdown("json", args.as_ref()),
                                cx,
                            )
                        });
                        let output_state = detail.output.as_ref().map(|out| {
                            let key = SharedString::from(format!("agent-tool-output:{call_id}"));
                            (
                                out.clone(),
                                self.get_or_create_static_text_view(
                                    &key,
                                    RawTextRef::Single(out),
                                    || fenced_markdown("", out.as_ref()),
                                    cx,
                                ),
                            )
                        });
                        tool_views = Some((diff_state, args_state, output_state));
                    }
                }
            }
            TranscriptRow::BashExecution {
                item_idx,
                id,
                output,
                ..
            } => {
                if !output.trim().is_empty() {
                    let key = SharedString::from(format!("agent-bash-output:{id}:{item_idx}"));
                    let state = self.get_or_create_static_text_view(
                        &key,
                        RawTextRef::Single(output),
                        || fenced_markdown("", output.as_ref()),
                        cx,
                    );
                    self.apply_search_state_to_text_view(&key, &state, cx);
                    bash_output_view = Some(state);
                }
            }
            _ => {}
        }

        CachedRowSnapshot {
            row,
            is_first: index == 0,
            bottom_pad,
            dim_for_edit,
            colors,
            success_color,
            body_size,
            meta_size,
            micro_size,
            code_font,
            style_epoch: self.style_epoch,
            handlers_epoch: self.handlers_epoch,
            md_style,
            handlers,
            code_languages: self.code_languages.clone(),
            repository: self.repository.clone(),
            workspace: self.workspace.clone(),
            transcript: cx.weak_entity(),
            link_preview_host: self.link_preview_host.clone(),
            expanded_thinking,
            expanded_tool,
            expanded_session_message,
            expanded_tool_content,
            step_frame,
            step_frame_hovered,
            active_streaming: self.active_streaming,
            can_fork: self.can_fork,
            is_edit_target,
            user_time_label,
            assistant_text_view,
            user_body_view,
            thinking_view,
            tool_views,
            bash_output_view,
            row_highlights,
        }
    }
}

fn compute_row_bottom_pad(
    index: usize,
    row_count: usize,
    row: &TranscriptRow,
    next_row: Option<&TranscriptRow>,
    step_frame_role: Option<StepGroupFrameRole>,
) -> Pixels {
    match step_frame_role {
        Some(StepGroupFrameRole::Header | StepGroupFrameRole::Child) => {
            return px(0.);
        }
        Some(StepGroupFrameRole::LastChild) => {
            return if matches!(next_row, Some(TranscriptRow::TurnFooter { .. })) {
                px(4.)
            } else {
                px(12.)
            };
        }
        None => {}
    }
    if matches!(next_row, Some(TranscriptRow::TurnFooter { .. })) {
        return px(4.);
    }
    if index + 1 == row_count {
        px(12.)
    } else {
        match row {
            TranscriptRow::AssistantTextChunk {
                is_last_chunk_of_block,
                is_last_in_turn,
                ..
            } => {
                if !is_last_chunk_of_block {
                    px(6.)
                } else if *is_last_in_turn {
                    px(12.)
                } else {
                    px(8.)
                }
            }
            TranscriptRow::AssistantThinking {
                is_last_in_turn, ..
            }
            | TranscriptRow::AssistantToolCall {
                is_last_in_turn, ..
            } => {
                if *is_last_in_turn {
                    px(12.)
                } else {
                    px(8.)
                }
            }
            TranscriptRow::TurnStepsSummary { .. } => px(8.),
            TranscriptRow::TurnFooter { .. } => px(12.),
            _ => px(12.),
        }
    }
}

pub(super) fn row_pool_key(row: &TranscriptRow) -> Option<SharedString> {
    Some(match row {
        TranscriptRow::User { item_idx, id, .. } => {
            SharedString::from(format!("user:{item_idx}:{id}"))
        }
        TranscriptRow::TurnStepsSummary { group_key, .. } => {
            SharedString::from(format!("steps:{group_key}"))
        }
        TranscriptRow::AssistantTextChunk { cache_key, .. } => {
            SharedString::from(format!("asst:{cache_key}"))
        }
        TranscriptRow::AssistantThinking { key, .. } => SharedString::from(format!("think:{key}")),
        TranscriptRow::AssistantToolCall { call_id, .. } => {
            SharedString::from(format!("tool:{call_id}"))
        }
        TranscriptRow::AssistantError { item_idx, id, .. } => {
            SharedString::from(format!("err:{id}:{item_idx}"))
        }
        TranscriptRow::Compaction { item_idx, id, .. } => {
            SharedString::from(format!("compact:{id}:{item_idx}"))
        }
        TranscriptRow::BranchSummary { item_idx, id, .. } => {
            SharedString::from(format!("branch:{id}:{item_idx}"))
        }
        TranscriptRow::BashExecution { item_idx, id, .. } => {
            SharedString::from(format!("bash:{id}:{item_idx}"))
        }
        TranscriptRow::Custom { item_idx, id, .. } => {
            SharedString::from(format!("custom:{id}:{item_idx}"))
        }
        TranscriptRow::SystemNotice { item_idx, id, .. } => {
            SharedString::from(format!("notice:{id}:{item_idx}"))
        }
        TranscriptRow::SubagentCard {
            item_idx,
            session_id,
            ..
        } => SharedString::from(format!("subagent:{session_id}:{item_idx}")),
        TranscriptRow::SessionMessage { key, .. } => SharedString::from(format!("smsg:{key}")),
        TranscriptRow::TurnFooter { turn_key, .. } => {
            SharedString::from(format!("footer:{turn_key}"))
        }
        TranscriptRow::WaitingIndicator => return None,
    })
}

impl CachedRowSnapshot {
    fn render(&self) -> AnyElement {
        let colors = self.colors;
        let meta_size = self.meta_size;
        let micro_size = self.micro_size;

        let inner = match &self.row {
            TranscriptRow::User {
                item_idx,
                id,
                chips,
                body,
                raw_text,
                fork_entry_id,
                ..
            } => self.render_user_row(*item_idx, id, chips, body, raw_text, fork_entry_id.as_ref()),
            TranscriptRow::TurnStepsSummary {
                turn_key,
                group_key,
                selector_id,
                step_count,
                thinking_count,
                tool_count,
                subagent_count,
                edit_count,
                edited_files,
                error_count,
                running,
                running_activity,
                expanded,
                ..
            } => self.render_turn_steps_summary_row(
                turn_key,
                group_key,
                selector_id,
                *step_count,
                *thinking_count,
                *tool_count,
                *subagent_count,
                *edit_count,
                edited_files,
                *error_count,
                *running,
                running_activity.as_ref(),
                *expanded,
            ),
            TranscriptRow::AssistantTextChunk { cache_key, .. } => {
                self.render_assistant_text_chunk(cache_key)
            }
            TranscriptRow::AssistantThinking {
                item_idx,
                block_idx,
                key,
                thinking,
                redacted,
                streaming,
                ..
            } => self
                .render_thinking_row(*item_idx, *block_idx, key, thinking, *redacted, *streaming),
            TranscriptRow::AssistantToolCall {
                call_id,
                display_name,
                summary,
                primary_path,
                target_line,
                status,
                is_error,
                duration_ms,
                ..
            } => self.render_tool_row(
                call_id,
                display_name,
                summary.as_ref(),
                primary_path.as_ref(),
                *target_line,
                *status,
                *is_error,
                *duration_ms,
            ),
            TranscriptRow::AssistantError {
                item_idx,
                id,
                message,
            } => div()
                .id(SharedString::from(format!(
                    "agent-asst-err:{id}:{item_idx}"
                )))
                .px_2p5()
                .py_2()
                .rounded(px(8.))
                .bg(colors.danger.opacity(0.09))
                .text_size(meta_size)
                .text_color(colors.danger)
                .child(self.highlight_field(message.clone(), PlainField::Primary))
                .into_any_element(),
            TranscriptRow::Compaction {
                item_idx,
                id,
                tokens_before,
                summary,
            } => v_flex()
                .id(SharedString::from(format!("agent-compact:{id}:{item_idx}")))
                .px_2p5()
                .py_2()
                .gap_1()
                .rounded(px(8.))
                .bg(colors.soft.opacity(0.45))
                .child(
                    div()
                        .text_size(micro_size)
                        .font_medium()
                        .text_color(colors.muted)
                        .child(t!("agent.compaction_summary", tokens = tokens_before)),
                )
                .child(
                    div()
                        .text_size(meta_size)
                        .text_color(colors.ink)
                        .child(self.highlight_field(summary.clone(), PlainField::Primary)),
                )
                .into_any_element(),
            TranscriptRow::BranchSummary {
                item_idx,
                id,
                summary,
            } => v_flex()
                .id(SharedString::from(format!("agent-branch:{id}:{item_idx}")))
                .px_2p5()
                .py_2()
                .gap_1()
                .rounded(px(8.))
                .bg(colors.soft.opacity(0.45))
                .child(
                    div()
                        .text_size(micro_size)
                        .font_medium()
                        .text_color(colors.muted)
                        .child(t!("agent.branch_summary")),
                )
                .child(
                    div()
                        .text_size(meta_size)
                        .text_color(colors.ink)
                        .child(self.highlight_field(summary.clone(), PlainField::Primary)),
                )
                .into_any_element(),
            TranscriptRow::BashExecution {
                item_idx,
                id,
                command,
                output,
                exit_code,
                cancelled,
            } => self.render_bash_row(*item_idx, id, command, output, *exit_code, *cancelled),
            TranscriptRow::Custom {
                item_idx,
                id,
                custom_type,
                content,
            } => v_flex()
                .id(SharedString::from(format!("agent-custom:{id}:{item_idx}")))
                .px_2p5()
                .py_2()
                .gap_1()
                .rounded(px(8.))
                .bg(colors.soft.opacity(0.4))
                .child(
                    div()
                        .text_size(micro_size)
                        .font_medium()
                        .text_color(colors.muted)
                        .child(self.highlight_field(custom_type.clone(), PlainField::Secondary)),
                )
                .child(
                    div()
                        .text_size(meta_size)
                        .text_color(colors.ink)
                        .child(self.highlight_field(content.clone(), PlainField::Primary)),
                )
                .into_any_element(),
            TranscriptRow::SystemNotice {
                item_idx,
                id,
                message,
            } => div()
                .id(SharedString::from(format!("agent-notice:{id}:{item_idx}")))
                .px_2()
                .py_1()
                .text_size(meta_size)
                .text_color(colors.muted)
                .child(self.highlight_field(message.clone(), PlainField::Primary))
                .into_any_element(),
            TranscriptRow::SubagentCard {
                item_idx,
                session_id,
                title,
                description,
                state,
                can_cancel,
                latest_activity,
                ..
            } => self.render_subagent_card_row(
                *item_idx,
                session_id,
                title,
                description.as_ref(),
                state,
                *can_cancel,
                latest_activity.as_ref(),
            ),
            TranscriptRow::SessionMessage {
                item_idx,
                key,
                message_id,
                sender_session_id,
                recipient_session_id,
                incoming,
                from_parent,
                peer_title,
                text,
                ..
            } => self.render_session_message_row(
                *item_idx,
                key,
                message_id,
                sender_session_id.as_ref(),
                recipient_session_id.as_ref(),
                *incoming,
                *from_parent,
                peer_title.as_ref(),
                text,
            ),
            TranscriptRow::TurnFooter {
                turn_key,
                selector_id,
                duration_ms,
                copy_item_idx,
                copy_fallback_text,
                ..
            } => self.render_turn_footer(
                turn_key,
                selector_id,
                *duration_ms,
                *copy_item_idx,
                copy_fallback_text.as_ref(),
            ),
            TranscriptRow::WaitingIndicator => div().into_any_element(),
        };

        let framed_inner = if let Some(frame) = self.step_frame.as_ref() {
            let colors = self.colors;
            let border_color = self.step_frame_border_color(frame);
            let sel = frame.selector_id.clone();
            match frame.role {
                StepGroupFrameRole::Header => {
                    let divider_color = if frame.has_error {
                        colors.danger.opacity(0.16)
                    } else if frame.running {
                        colors.accent.opacity(0.16)
                    } else {
                        colors.border.opacity(0.5)
                    };
                    v_flex()
                        .debug_selector(move || format!("agent-step-box-hdr:{sel}"))
                        .w_full()
                        .min_w_0()
                        .rounded_t(px(STEP_BOX_RADIUS))
                        .border_t_1()
                        .border_l_1()
                        .border_r_1()
                        .border_color(border_color)
                        .overflow_hidden()
                        .child(inner)
                        .child(div().w_full().h(px(1.)).bg(divider_color))
                        .into_any_element()
                }
                StepGroupFrameRole::Child => {
                    let idx = frame.child_index.unwrap_or(0);
                    v_flex()
                        .debug_selector(move || format!("agent-step-box-row:{sel}:{idx}"))
                        .w_full()
                        .min_w_0()
                        .border_l_1()
                        .border_r_1()
                        .border_color(border_color)
                        .bg(colors.soft.opacity(0.22))
                        .when(idx > 0, |el| {
                            el.child(div().mx_2().h(px(1.)).bg(colors.border.opacity(0.26)))
                        })
                        .child(inner)
                        .into_any_element()
                }
                StepGroupFrameRole::LastChild => {
                    let idx = frame.child_index.unwrap_or(0);
                    v_flex()
                        .debug_selector(move || format!("agent-step-box-row:{sel}:{idx}"))
                        .w_full()
                        .min_w_0()
                        .rounded_b(px(STEP_BOX_RADIUS))
                        .overflow_hidden()
                        .border_l_1()
                        .border_r_1()
                        .border_b_1()
                        .border_color(border_color)
                        .bg(colors.soft.opacity(0.22))
                        .when(idx > 0, |el| {
                            el.child(div().mx_2().h(px(1.)).bg(colors.border.opacity(0.26)))
                        })
                        .child(inner)
                        .into_any_element()
                }
            }
        } else {
            inner
        };

        div()
            .w_full()
            .min_w_0()
            .when(self.is_first, |row| row.pt_3())
            .when(
                !self.is_first && matches!(self.row, TranscriptRow::User { .. }),
                |row| row.pt(px(8.)),
            )
            .when(self.dim_for_edit, |row| row.opacity(0.45))
            .child(
                div().w_full().min_w_0().px_3().pb(self.bottom_pad).child(
                    div()
                        .relative()
                        .w_full()
                        .min_w_0()
                        .child(framed_inner)
                        .when_some(self.step_frame.as_ref(), |row, frame| {
                            row.child(self.render_step_box_collapse_hitbox(frame))
                        }),
                ),
            )
            .into_any_element()
    }

    fn in_step_group(&self) -> bool {
        matches!(
            self.step_frame.as_ref().map(|f| f.role),
            Some(StepGroupFrameRole::Child | StepGroupFrameRole::LastChild)
        )
    }

    fn is_last_in_step_group(&self) -> bool {
        matches!(
            self.step_frame.as_ref().map(|f| f.role),
            Some(StepGroupFrameRole::LastChild)
        )
    }

    fn step_frame_border_color(&self, frame: &StepGroupFrame) -> Hsla {
        let colors = self.colors;
        if self.step_frame_hovered {
            colors.accent.opacity(0.65)
        } else if frame.has_error {
            colors.danger.opacity(0.32)
        } else if frame.running {
            colors.accent.opacity(0.38)
        } else {
            colors.border
        }
    }

    fn render_step_box_collapse_hitbox(&self, frame: &StepGroupFrame) -> AnyElement {
        let colors = self.colors;
        let (element_id, debug_id, row_key) = match frame.role {
            StepGroupFrameRole::Header => (
                SharedString::from(format!("agent-step-box-collapse-hdr:{}", frame.group_key)),
                format!("agent-step-box-collapse-hdr:{}", frame.selector_id),
                frame.group_key.clone(),
            ),
            StepGroupFrameRole::Child | StepGroupFrameRole::LastChild => {
                let child_idx = frame.child_index.unwrap_or(0);
                let row_key = row_pool_key(&self.row).unwrap_or_else(|| {
                    SharedString::from(format!("{}:{child_idx}", frame.group_key))
                });
                (
                    SharedString::from(format!("agent-step-box-collapse:{row_key}")),
                    format!("agent-step-box-collapse:{}:{child_idx}", frame.selector_id),
                    row_key,
                )
            }
        };
        let hover_group_key = frame.group_key.clone();
        let hover_row_key = row_key;
        let click_turn_key = frame.turn_key.clone();
        let click_group_key = frame.group_key.clone();
        let hover_transcript = self.transcript.clone();
        let click_transcript = self.transcript.clone();
        let role = frame.role;

        div()
            .id(element_id)
            .debug_selector(move || debug_id.clone())
            .absolute()
            .left(px(STEP_BOX_COLLAPSE_HITBOX_LEFT))
            .w(px(STEP_BOX_COLLAPSE_HITBOX_WIDTH))
            .map(|el| match role {
                StepGroupFrameRole::Header => el.top_0().bottom(px(-1.)),
                StepGroupFrameRole::Child => el.top_0().bottom_0(),
                StepGroupFrameRole::LastChild => el.top_0().bottom_0(),
            })
            .cursor_pointer()
            .on_hover(move |hovered, _, cx| {
                _ = hover_transcript.update(cx, |this, cx| {
                    this.set_step_group_hover(
                        hover_group_key.clone(),
                        hover_row_key.clone(),
                        *hovered,
                        cx,
                    );
                });
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                _ = click_transcript.update(cx, |this, cx| {
                    this.toggle_step_group(click_turn_key.clone(), click_group_key.clone(), cx);
                });
            })
            .when(self.step_frame_hovered, |hitbox| {
                hitbox.child(
                    div()
                        .absolute()
                        .left(px(STEP_BOX_LEFT_ACCENT_OFFSET))
                        .w(px(2.))
                        .map(|bar| match role {
                            StepGroupFrameRole::Header => bar.top(px(6.)).bottom_0(),
                            StepGroupFrameRole::Child => bar.top_0().bottom_0(),
                            StepGroupFrameRole::LastChild => bar.top_0().bottom(px(6.)),
                        })
                        .bg(colors.accent),
                )
            })
            .into_any_element()
    }

    fn highlight_field(&self, text: SharedString, field: PlainField) -> AnyElement {
        let ranges = self
            .row_highlights
            .as_deref()
            .map_or(&[][..], |hl| hl.get(field));
        render_highlighted_text(text, ranges, self.colors)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_subagent_card_row(
        &self,
        _item_idx: usize,
        session_id: &SharedString,
        title: &SharedString,
        description: Option<&SharedString>,
        state: &SubagentState,
        can_cancel: bool,
        latest_activity: Option<&SharedString>,
    ) -> AnyElement {
        let colors = self.colors;
        let meta_size = self.meta_size;
        let micro_size = self.micro_size;
        let active = state.is_active();

        let status_label = match state {
            SubagentState::Running => t!("agent.subagent_status_running"),
            SubagentState::RequiresAction => t!("agent.subagent_status_requires_action"),
            SubagentState::Idle {
                stop_reason: Some(reason),
                ..
            } if reason == "cancelled" => t!("agent.subagent_status_cancelled"),
            SubagentState::Idle { .. } | SubagentState::Unknown => t!("agent.subagent_status_idle"),
        };

        let status_color = match state {
            SubagentState::Running => colors.accent,
            SubagentState::RequiresAction => colors.warning,
            SubagentState::Idle {
                error_message: Some(_),
                ..
            } => colors.danger,
            SubagentState::Idle {
                stop_reason: Some(reason),
                ..
            } if reason == "cancelled" => colors.muted,
            SubagentState::Idle { .. } => self.success_color,
            SubagentState::Unknown => colors.muted,
        };

        let lead_indicator = match state {
            SubagentState::Running => Spinner::new()
                .with_size(gpui_component::Size::XSmall)
                .into_any_element(),
            SubagentState::RequiresAction => {
                icon(IconName::CircleAlert, colors.warning, 13.).into_any_element()
            }
            SubagentState::Idle {
                error_message: Some(_),
                ..
            } => icon(IconName::TriangleAlert, colors.danger, 13.).into_any_element(),
            SubagentState::Idle {
                stop_reason: Some(reason),
                ..
            } if reason == "cancelled" => icon(IconName::X, colors.muted, 13.).into_any_element(),
            SubagentState::Idle { .. } => {
                icon(IconName::Check, self.success_color, 13.).into_any_element()
            }
            SubagentState::Unknown => icon(IconName::Bot, colors.muted, 13.).into_any_element(),
        };

        let display_title = SharedString::from(collapse_single_line(title.as_ref()));
        let subtitle = match state {
            SubagentState::Idle {
                error_message: Some(err),
                ..
            } => Some((collapse_single_line(err), PlainField::Tertiary)),
            _ => latest_activity
                .map(|s| (collapse_single_line(s.as_ref()), PlainField::Tertiary))
                .filter(|(s, _)| !s.is_empty()),
        }
        .or_else(|| {
            description
                .map(|d| (collapse_single_line(d.as_ref()), PlainField::Secondary))
                .filter(|(s, _)| !s.is_empty())
        });
        let has_detail = subtitle.is_some();

        let selector_id = format!("agent-subagent-card:{session_id}");
        let cancel_selector = format!("agent-subagent-card-cancel:{session_id}");
        let click_session = session_id.to_string();
        let cancel_session = session_id.to_string();
        let focus_ws = self.workspace.clone();
        let cancel_ws = self.workspace.clone();

        let in_box = self.in_step_group();
        let is_last_in_box = self.is_last_in_step_group();

        h_flex()
            .id(SharedString::from(selector_id.clone()))
            .debug_selector(move || selector_id.clone())
            .w_full()
            .min_w_0()
            .min_h(px(26.))
            .px_2()
            .when(in_box, |row| row.py(px(5.)))
            .when(!in_box, |row| row.py_1())
            .gap_1p5()
            .items_center()
            .when(!in_box, |row| {
                row.rounded(px(7.))
                    .border_1()
                    .border_color(if active {
                        colors.accent.opacity(0.35)
                    } else {
                        colors.border
                    })
                    .bg(colors.surface.opacity(0.75))
            })
            .when(in_box, |row| {
                row.bg(if active {
                    colors.accent.opacity(0.08)
                } else {
                    gpui::transparent_black()
                })
                .when(is_last_in_box, |row| {
                    row.rounded_b(px(STEP_BOX_INNER_RADIUS))
                })
            })
            .cursor_pointer()
            .hover(|s| {
                if in_box {
                    s.bg(if active {
                        colors.accent.opacity(0.14)
                    } else {
                        colors.hover.opacity(0.45)
                    })
                } else {
                    s.bg(colors.hover)
                }
            })
            .on_click(move |_, window, cx| {
                _ = focus_ws.update(cx, |ws, cx| {
                    ws.focus_subagent(click_session.clone(), window, cx);
                });
            })
            .child(lead_indicator)
            .child(
                div()
                    .min_w_0()
                    .when(!has_detail, |el| el.flex_1())
                    .when(has_detail, |el| el.max_w(px(170.)))
                    .truncate()
                    .text_size(meta_size)
                    .font_medium()
                    .text_color(colors.ink)
                    .child(if display_title.as_ref() == title.as_ref() {
                        self.highlight_field(display_title, PlainField::Primary)
                    } else {
                        display_title.into_any_element()
                    }),
            )
            .when_some(subtitle, |row, (line, field)| {
                let is_raw = match field {
                    PlainField::Secondary => {
                        description.is_some_and(|d| d.as_ref() == line.as_str())
                    }
                    PlainField::Tertiary => {
                        latest_activity.is_some_and(|a| a.as_ref() == line.as_str())
                    }
                    _ => false,
                };
                let shared_line = SharedString::from(line);
                row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(micro_size)
                        .text_color(colors.muted)
                        .child(if is_raw {
                            self.highlight_field(shared_line, field)
                        } else {
                            shared_line.into_any_element()
                        }),
                )
            })
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(micro_size)
                    .text_color(status_color)
                    .child(status_label),
            )
            .when(can_cancel && active, |row| {
                row.child(
                    compact_icon_button(
                        SharedString::from(cancel_selector.clone()),
                        IconName::Square,
                        t!("agent.subagent_cancel"),
                    )
                    .debug_selector(move || cancel_selector.clone())
                    .size(px(18.))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        _ = cancel_ws.update(cx, |ws, cx| {
                            ws.cancel_subagent(cancel_session.clone(), cx);
                        });
                    }),
                )
            })
            .child(icon(IconName::ChevronRight, colors.muted, 11.))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_session_message_row(
        &self,
        item_idx: usize,
        key: &SharedString,
        message_id: &SharedString,
        sender_session_id: Option<&SharedString>,
        recipient_session_id: Option<&SharedString>,
        incoming: bool,
        from_parent: bool,
        peer_title: Option<&SharedString>,
        text: &SharedString,
    ) -> AnyElement {
        let colors = self.colors;
        let meta_size = self.meta_size;
        let micro_size = self.micro_size;
        let label = if from_parent {
            t!("agent.session_message_from_parent")
        } else if incoming {
            t!("agent.session_message_from_subagent")
        } else {
            t!("agent.session_message_outgoing")
        };
        let fallback_peer = if incoming {
            sender_session_id
        } else {
            recipient_session_id
        };
        let peer_badge = peer_title
            .map(|s| collapse_single_line(s.as_ref()))
            .filter(|s| !s.is_empty())
            .or_else(|| {
                fallback_peer
                    .map(|s| collapse_single_line(s.as_ref()))
                    .filter(|s| !s.is_empty())
            });
        let selector_id = format!("agent-session-message:{message_id}");

        if from_parent {
            return v_flex()
                .id(SharedString::from(format!(
                    "agent-session-message:{message_id}:{item_idx}"
                )))
                .debug_selector(move || selector_id.clone())
                .w_full()
                .min_w_0()
                .px_2p5()
                .py_2()
                .gap_1()
                .rounded(px(8.))
                .border_1()
                .border_color(colors.border.opacity(0.8))
                .bg(colors.soft.opacity(0.45))
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_1p5()
                        .items_center()
                        .child(icon(IconName::Bot, colors.accent, 12.))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(micro_size)
                                .font_medium()
                                .text_color(colors.accent)
                                .child(label),
                        )
                        .when_some(peer_badge, |row, hint| {
                            row.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(micro_size)
                                    .text_color(colors.muted)
                                    .child(hint),
                            )
                        }),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(meta_size)
                        .text_color(colors.ink)
                        .child(self.highlight_field(text.clone(), PlainField::Primary)),
                )
                .into_any_element();
        }

        let expanded = self.expanded_session_message;
        let toggle_key = key.clone();
        let transcript = self.transcript.clone();
        let copy_text = text.clone();
        let toggle_selector = format!("agent-session-message-toggle:{message_id}");
        let body_selector = format!("agent-session-message-body:{message_id}");
        let preview_text = normalize_preview_lines(text.as_ref(), 2);
        let has_text = !text.trim().is_empty();
        let has_body = (!expanded && !preview_text.is_empty()) || (expanded && has_text);

        let in_box = self.in_step_group();
        let is_last_in_box = self.is_last_in_step_group();

        v_flex()
            .id(SharedString::from(format!(
                "agent-session-message:{message_id}:{item_idx}"
            )))
            .debug_selector(move || selector_id.clone())
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .when(!in_box, |card| {
                card.rounded(px(8.))
                    .border_1()
                    .border_color(colors.border.opacity(0.65))
                    .bg(colors.soft.opacity(0.38))
            })
            .when(in_box && is_last_in_box, |card| {
                card.rounded_b(px(STEP_BOX_INNER_RADIUS))
            })
            .when(in_box && expanded, |card| {
                card.bg(colors.soft.opacity(0.28))
            })
            .child(
                h_flex()
                    .id(SharedString::from(format!(
                        "agent-session-message-hdr:{message_id}:{item_idx}"
                    )))
                    .debug_selector(move || toggle_selector.clone())
                    .w_full()
                    .min_w_0()
                    .min_h(px(26.))
                    .px_2()
                    .py_1()
                    .gap_1p5()
                    .items_center()
                    .when(!in_box && has_body, |hdr| hdr.rounded_t(px(7.)))
                    .when(!in_box && !has_body, |hdr| hdr.rounded(px(7.)))
                    .when(in_box && is_last_in_box && !has_body, |hdr| {
                        hdr.rounded_b(px(STEP_BOX_INNER_RADIUS))
                    })
                    .cursor_pointer()
                    .hover(|s| s.bg(colors.hover.opacity(0.45)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| {
                        _ = transcript.update(cx, |this, cx| {
                            this.toggle_session_message(toggle_key.clone(), cx);
                        });
                    })
                    .child(icon(
                        if expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        },
                        colors.muted,
                        11.,
                    ))
                    .child(icon(IconName::Bot, colors.accent, 12.))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(micro_size)
                            .font_medium()
                            .text_color(colors.accent)
                            .child(label),
                    )
                    .when_some(peer_badge, |row, hint| {
                        row.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(micro_size)
                                .text_color(colors.muted)
                                .child(hint),
                        )
                    })
                    .when(expanded && has_text, |hdr| {
                        hdr.child(
                            compact_icon_button(
                                SharedString::from(format!(
                                    "agent-session-message-copy:{message_id}:{item_idx}"
                                )),
                                IconName::Copy,
                                t!("messages.copy"),
                            )
                            .size(px(18.))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    copy_text.to_string(),
                                ));
                                toast::copied(copy_text.as_ref(), window, cx);
                            }),
                        )
                    }),
            )
            .when(!expanded && !preview_text.is_empty(), |card| {
                card.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .px_2()
                        .pb_1()
                        .overflow_hidden()
                        .line_clamp(2)
                        .text_ellipsis()
                        .text_size(micro_size)
                        .text_color(colors.muted)
                        .child(preview_text),
                )
            })
            .when(expanded && has_text, |card| {
                card.child(
                    div()
                        .debug_selector(move || body_selector.clone())
                        .w_full()
                        .min_w_0()
                        .px_2p5()
                        .pb_2()
                        .text_size(meta_size)
                        .text_color(colors.ink)
                        .child(truncate_inline_display(
                            text.as_ref(),
                            MAX_INLINE_THINKING_BYTES,
                            MAX_INLINE_THINKING_LINES,
                        )),
                )
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_user_row(
        &self,
        item_idx: usize,
        id: &SharedString,
        chips: &Arc<[ParsedUserChip]>,
        body: &SharedString,
        raw_text: &SharedString,
        fork_entry_id: Option<&SharedString>,
    ) -> AnyElement {
        let colors = self.colors;
        let workspace = self.workspace.clone();
        let body_size = self.body_size;
        let meta_size = self.meta_size;
        let copy_text = if body.trim().is_empty() {
            raw_text.clone()
        } else {
            body.clone()
        };
        let can_show_fork = self.can_fork && fork_entry_id.is_some();
        let fork_id_owned = fork_entry_id.cloned();
        let has_actions = can_show_fork || !copy_text.trim().is_empty();
        let group_id = SharedString::from(format!("agent-user-group:{id}:{item_idx}"));

        let has_chips = !chips.is_empty();
        let is_dark = colors.is_dark();
        let card_bg = colors.soft;
        let card_border = if self.is_edit_target {
            colors.accent.opacity(0.75)
        } else {
            colors.border
        };
        let card_shadow = if is_dark {
            vec![BoxShadow {
                color: hsla(0., 0., 0., 0.22),
                offset: point(px(0.), px(1.5)),
                blur_radius: px(5.),
                spread_radius: px(0.),
                inset: false,
            }]
        } else {
            vec![
                BoxShadow {
                    color: hsla(0., 0., 0., 0.05),
                    offset: point(px(0.), px(1.5)),
                    blur_radius: px(5.),
                    spread_radius: px(0.),
                    inset: false,
                },
                BoxShadow {
                    color: hsla(0., 0., 0., 0.03),
                    offset: point(px(0.), px(1.)),
                    blur_radius: px(2.),
                    spread_radius: px(0.),
                    inset: false,
                },
            ]
        };
        let body_view = self
            .user_body_view
            .as_ref()
            .map(|state| (state.clone(), self.md_style.base_style.clone()));

        v_flex()
            .w_full()
            .gap(px(4.))
            .group(group_id.clone())
            .child(
                v_flex()
                    .id(SharedString::from(format!("agent-user:{id}:{item_idx}")))
                    .debug_selector(move || format!("agent-user-msg:{item_idx}"))
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_1p5()
                    .rounded(px(10.))
                    .bg(card_bg)
                    .border_1()
                    .border_color(card_border)
                    .shadow(card_shadow)
                    .when(has_chips, |card| {
                        card.child(h_flex().w_full().flex_wrap().gap_1().children(
                            chips.iter().enumerate().map(|(cidx, chip)| {
                                let path = chip.path.clone();
                                let line = chip.line;
                                let ws = workspace.clone();
                                let icon_name = match chip.kind {
                                    UserChipKind::File => IconName::FileText,
                                    UserChipKind::Selection => IconName::Code,
                                    UserChipKind::LeanGoal => IconName::Sparkles,
                                };
                                let chip_path = path.clone();
                                let chip_el = h_flex()
                                    .id(SharedString::from(format!(
                                        "agent-user-chip:{item_idx}:{cidx}"
                                    )))
                                    .debug_selector(move || {
                                        format!("agent-user-chip:{item_idx}:{cidx}")
                                    })
                                    .gap_1()
                                    .px_1p5()
                                    .py(px(1.))
                                    .items_center()
                                    .rounded(px(5.))
                                    .bg(colors.bg.opacity(0.8))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(colors.hover))
                                    .on_click(move |_, window, cx| {
                                        _ = ws.update(cx, |this, cx| {
                                            this.open_agent_repo_path(&path, line, window, cx);
                                        });
                                    })
                                    .child(icon(icon_name, colors.accent, 11.))
                                    .child(
                                        div()
                                            .text_size(meta_size)
                                            .font_medium()
                                            .text_color(colors.ink)
                                            .child(self.highlight_field(
                                                SharedString::from(chip.label.clone()),
                                                PlainField::UserChip(cidx),
                                            )),
                                    );
                                attach_agent_path_hover(
                                    chip_el,
                                    workspace.clone(),
                                    self.repository.clone(),
                                    chip_path,
                                    line,
                                    Placement::Left,
                                )
                            }),
                        ))
                    })
                    .when_some(body_view, |card, (state, style)| {
                        card.child(
                            div().w_full().min_w_0().child(
                                TextView::new(&state)
                                    .base_style(style)
                                    .text_size(body_size)
                                    .line_height(relative(1.55))
                                    .text_color(colors.ink),
                            ),
                        )
                    }),
            )
            .when(has_actions || self.user_time_label.is_some(), |container| {
                let edit_ws = workspace.clone();
                let fork_ws = workspace.clone();
                let time_label = self.user_time_label.clone();
                container.child(
                    h_flex()
                        .w_full()
                        .min_h(px(20.))
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(div().min_w_0().when_some(time_label, |slot, label| {
                            slot.debug_selector(move || format!("agent-user-time:{item_idx}"))
                                .ml(px(5.))
                                .text_size(self.micro_size)
                                .text_color(colors.muted)
                                .child(label)
                        }))
                        .when(has_actions, |bar| {
                            bar.child(
                                h_flex()
                                    .items_center()
                                    .gap(px(2.))
                                    .opacity(0.45)
                                    .group_hover(group_id, |bar| bar.opacity(1.))
                                    .when(can_show_fork, |row| {
                                        let entry_id_edit =
                                            fork_id_owned.clone().unwrap_or_default();
                                        let entry_id_fork =
                                            fork_id_owned.clone().unwrap_or_default();
                                        row.child(
                                            compact_icon_button(
                                                SharedString::from(format!(
                                                    "agent-user-edit:{item_idx}"
                                                )),
                                                IconName::Pencil,
                                                t!("agent.edit_message_tooltip"),
                                            )
                                            .debug_selector(move || {
                                                format!("agent-user-edit:{item_idx}")
                                            })
                                            .size(px(20.))
                                            .disabled(self.active_streaming)
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation()
                                            })
                                            .on_click(
                                                move |_, window, cx| {
                                                    cx.stop_propagation();
                                                    _ = edit_ws.update(cx, |this, cx| {
                                                        this.edit_agent_from_entry(
                                                            entry_id_edit.to_string(),
                                                            item_idx,
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                },
                                            ),
                                        )
                                        .child(
                                            compact_icon_button(
                                                SharedString::from(format!(
                                                    "agent-user-fork:{item_idx}"
                                                )),
                                                IconName::GitFork,
                                                t!("agent.fork_message_tooltip"),
                                            )
                                            .debug_selector(move || {
                                                format!("agent-user-fork:{item_idx}")
                                            })
                                            .size(px(20.))
                                            .disabled(self.active_streaming)
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation()
                                            })
                                            .on_click(
                                                move |_, window, cx| {
                                                    cx.stop_propagation();
                                                    _ = fork_ws.update(cx, |this, cx| {
                                                        this.fork_agent_from_entry(
                                                            entry_id_fork.to_string(),
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                },
                                            ),
                                        )
                                    })
                                    .when(!copy_text.trim().is_empty(), |row| {
                                        let text = copy_text.clone();
                                        row.child(
                                            compact_icon_button(
                                                SharedString::from(format!(
                                                    "agent-user-copy:{item_idx}"
                                                )),
                                                IconName::Copy,
                                                t!("messages.copy"),
                                            )
                                            .debug_selector(move || {
                                                format!("agent-user-copy:{item_idx}")
                                            })
                                            .size(px(20.))
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation()
                                            })
                                            .on_click(
                                                move |_, window, cx| {
                                                    cx.stop_propagation();
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(text.to_string()),
                                                    );
                                                    toast::copied(text.as_ref(), window, cx);
                                                },
                                            ),
                                        )
                                    }),
                            )
                        }),
                )
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_turn_steps_summary_row(
        &self,
        turn_key: &SharedString,
        group_key: &SharedString,
        selector_id: &SharedString,
        step_count: usize,
        thinking_count: usize,
        tool_count: usize,
        subagent_count: usize,
        edit_count: usize,
        edited_files: &[SharedString],
        error_count: usize,
        running: bool,
        running_activity: Option<&SharedString>,
        expanded: bool,
    ) -> AnyElement {
        let colors = self.colors;
        let edit_summary = format_edited_files_summary(edited_files, edit_count);
        let base = t!("agent.turn_steps_summary", count = step_count).into_owned();
        let settled_text = if let Some(edits) = &edit_summary {
            format!("{base} · {edits}")
        } else {
            let mut details = Vec::new();
            if thinking_count > 0 {
                details.push(t!("agent.turn_steps_thinking", count = thinking_count).into_owned());
            }
            if tool_count > 0 {
                details.push(t!("agent.turn_steps_tools", count = tool_count).into_owned());
            }
            if subagent_count > 0 {
                details.push(t!("agent.turn_steps_subagents", count = subagent_count).into_owned());
            }
            if details.is_empty() {
                base.clone()
            } else {
                format!("{base} ({})", details.join(" · "))
            }
        };

        let show_step_count_badge = running && running_activity.is_some();
        let running_edit_badge = if running && let Some(activity) = running_activity {
            format_running_edit_badge(edited_files, edit_count, activity.as_ref())
        } else {
            None
        };
        let summary_text = normalize_preview_lines(
            if running && let Some(activity) = running_activity {
                activity.as_ref()
            } else {
                settled_text.as_str()
            },
            2,
        );

        let toggle_turn_key = turn_key.clone();
        let toggle_group_key = group_key.clone();
        let sel_id = selector_id.clone();
        let edits_sel_id = selector_id.clone();
        let count_sel_id = selector_id.clone();
        let err_sel_id = selector_id.clone();
        let transcript = self.transcript.clone();
        let meta_size = self.meta_size;
        let micro_size = self.micro_size;

        h_flex()
            .id(SharedString::from(format!("agent-turn-steps:{group_key}")))
            .debug_selector(move || format!("agent-turn-steps:{sel_id}"))
            .w_full()
            .min_w_0()
            .min_h(px(26.))
            .py_1()
            .px_2()
            .gap_1p5()
            .items_center()
            .when(!expanded, |row| {
                row.rounded(px(7.))
                    .border_1()
                    .border_color(gpui::transparent_black())
            })
            .when(expanded, |row| row.rounded_t(px(STEP_BOX_INNER_RADIUS)))
            .overflow_hidden()
            .bg(if !expanded {
                if error_count > 0 {
                    colors.danger.opacity(0.08)
                } else {
                    colors.soft.opacity(0.32)
                }
            } else if error_count > 0 {
                colors.danger.opacity(0.09)
            } else if running {
                colors.accent.opacity(0.06)
            } else {
                colors.soft.opacity(0.65)
            })
            .cursor_pointer()
            .hover(|s| {
                s.bg(if error_count > 0 {
                    colors.danger.opacity(if expanded { 0.14 } else { 0.13 })
                } else if expanded && running {
                    colors.accent.opacity(0.11)
                } else {
                    colors.hover.opacity(0.55)
                })
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, _, cx| {
                _ = transcript.update(cx, |this, cx| {
                    this.toggle_step_group(toggle_turn_key.clone(), toggle_group_key.clone(), cx);
                });
            })
            .child(icon(
                if expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                },
                if expanded && self.step_frame_hovered {
                    colors.accent
                } else {
                    colors.muted
                },
                11.,
            ))
            .when(running, |row| {
                row.child(
                    div()
                        .flex_shrink_0()
                        .child(Spinner::new().with_size(Size::XSmall).color(colors.accent)),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .line_clamp(2)
                    .text_ellipsis()
                    .text_size(meta_size)
                    .text_color(colors.muted)
                    .child(summary_text),
            )
            .when_some(running_edit_badge, |row, badge| {
                row.child(
                    div()
                        .debug_selector(move || format!("agent-turn-steps-edits:{edits_sel_id}"))
                        .flex_shrink_0()
                        .max_w(px(108.))
                        .min_w_0()
                        .truncate()
                        .px_1p5()
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(colors.bg.opacity(0.65))
                        .text_size(micro_size)
                        .text_color(colors.muted)
                        .child(badge),
                )
            })
            .when(show_step_count_badge, |row| {
                row.child(
                    div()
                        .debug_selector(move || format!("agent-turn-steps-count:{count_sel_id}"))
                        .flex_shrink_0()
                        .text_size(micro_size)
                        .text_color(colors.muted)
                        .child(t!("agent.turn_steps_summary", count = step_count)),
                )
            })
            .when(error_count > 0, |row| {
                row.child(
                    div()
                        .debug_selector(move || format!("agent-turn-steps-errors:{err_sel_id}"))
                        .flex_shrink_0()
                        .px_1p5()
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(colors.danger.opacity(0.12))
                        .text_size(micro_size)
                        .text_color(colors.danger)
                        .child(t!("agent.turn_steps_errors", count = error_count)),
                )
            })
            .into_any_element()
    }

    fn render_assistant_text_chunk(&self, cache_key: &SharedString) -> AnyElement {
        let Some((state, extensions)) = self.assistant_text_view.clone() else {
            return div().into_any_element();
        };
        let group_id = SharedString::from(format!("agent-asst-group:{cache_key}"));

        let mut text_view = TextView::new(&state)
            .code_languages(self.code_languages.clone())
            .markdown_extensions(extensions)
            .base_style(self.md_style.base_style.clone())
            .inline_code_style(self.md_style.inline_code_style.clone())
            .blockquote_style(StyleRefinement::default().border_color(self.md_style.quote_border))
            .text_size(self.body_size)
            .line_height(relative(1.6))
            .text_color(self.md_style.body_foreground)
            .shared_code_block_actions(self.handlers.code_block_actions.clone())
            .shared_interactive_link_tooltip(
                self.handlers.link_tooltip.clone(),
                self.handlers.interactive_link.clone(),
            )
            .shared_link_preview_host(self.link_preview_host.clone())
            .shared_link_click_handler(self.handlers.link_click.clone());

        if let (Some(image_source), Some(image_click)) = (
            self.handlers.image_source.clone(),
            self.handlers.image_click.clone(),
        ) {
            text_view = text_view
                .shared_image_source(image_source)
                .shared_image_click_handler(image_click);
        }
        if let Some(image_context_menu) = self.handlers.image_context_menu.clone() {
            text_view = text_view.shared_image_context_menu_handler(image_context_menu);
        }

        v_flex()
            .min_w_0()
            .w_full()
            .group(group_id)
            .child(text_view)
            .into_any_element()
    }

    fn render_turn_footer(
        &self,
        turn_key: &SharedString,
        selector_id: &SharedString,
        duration_ms: Option<u64>,
        copy_item_idx: Option<usize>,
        copy_fallback_text: Option<&SharedString>,
    ) -> AnyElement {
        let colors = self.colors;
        let footer_sel = selector_id.clone();
        let dur_sel = selector_id.clone();
        let copy_ws = self.workspace.clone();
        let fallback_text = copy_fallback_text.cloned().unwrap_or_default();

        h_flex()
            .id(SharedString::from(format!("agent-turn-footer:{turn_key}")))
            .debug_selector(move || format!("agent-turn-footer:{footer_sel}"))
            .w_full()
            .min_h(px(20.))
            .justify_between()
            .items_center()
            .gap_2()
            .child(div().min_w_0().when_some(duration_ms, |slot, ms| {
                slot.debug_selector(move || format!("agent-turn-duration:{dur_sel}"))
                    .text_size(self.micro_size)
                    .text_color(colors.muted)
                    .child(format_turn_duration(ms))
            }))
            .when_some(copy_item_idx, |row, cidx| {
                row.child(
                    div()
                        .flex_shrink_0()
                        .opacity(0.55)
                        .hover(|s| s.opacity(1.))
                        .child(
                            compact_icon_button(
                                SharedString::from(format!("agent-asst-copy:{cidx}")),
                                IconName::Copy,
                                t!("agent.copy_response"),
                            )
                            .debug_selector(move || format!("agent-asst-copy:{cidx}"))
                            .size(px(20.))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                let full = copy_ws
                                    .read_with(cx, |this, _| {
                                        let items = this
                                            .agent_panel
                                            .focused_subagent_id
                                            .as_deref()
                                            .and_then(|sid| this.agent_panel.subagents.get(sid))
                                            .map_or(
                                                this.agent_panel.transcript.as_slice(),
                                                |sub| sub.transcript.as_slice(),
                                            );
                                        items.get(cidx).map(extract_assistant_conclusion_text)
                                    })
                                    .ok()
                                    .flatten()
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or_else(|| fallback_text.to_string());
                                cx.write_to_clipboard(ClipboardItem::new_string(full));
                                toast::copied(fallback_text.as_ref(), window, cx);
                            }),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_thinking_row(
        &self,
        item_idx: usize,
        block_idx: usize,
        key: &SharedString,
        thinking: &SharedString,
        redacted: bool,
        streaming: bool,
    ) -> AnyElement {
        let colors = self.colors;
        let expanded = !redacted && self.expanded_thinking;
        let meta_size = self.meta_size;
        let thinking_view = self
            .thinking_view
            .as_ref()
            .filter(|_| expanded && !thinking.is_empty())
            .map(|state| (state.clone(), self.md_style.base_style.clone()));
        let preview = if redacted {
            None
        } else {
            thinking_preview(thinking)
        };
        let header_text = if redacted {
            t!("agent.thinking_redacted").into_owned()
        } else if expanded {
            t!("agent.thinking_label").into_owned()
        } else if let Some(line) = preview {
            line
        } else if streaming {
            t!("agent.thinking_streaming").into_owned()
        } else {
            t!("agent.thinking_label").into_owned()
        };

        let toggle_key = key.clone();
        let transcript = self.transcript.clone();
        let copy_text = thinking.clone();
        let lead_icon = if streaming && !redacted {
            div()
                .flex_shrink_0()
                .child(Spinner::new().with_size(Size::XSmall).color(colors.muted))
                .into_any_element()
        } else {
            icon(IconName::Brain, colors.muted, 12.).into_any_element()
        };

        let in_box = self.in_step_group();
        let is_last_in_box = self.is_last_in_step_group();

        v_flex()
            .id(SharedString::from(format!("agent-thinking:{key}")))
            .debug_selector(move || format!("agent-thinking:{item_idx}:{block_idx}"))
            .w_full()
            .min_w_0()
            .when(!in_box, |card| card.rounded(px(8.)))
            .when(in_box && is_last_in_box, |card| {
                card.rounded_b(px(STEP_BOX_INNER_RADIUS))
            })
            .overflow_hidden()
            .when(expanded, |card| {
                card.bg(colors.soft.opacity(if in_box { 0.30 } else { 0.35 }))
            })
            .child(
                h_flex()
                    .id(SharedString::from(format!("agent-thinking-toggle:{key}")))
                    .w_full()
                    .min_w_0()
                    .px_2()
                    .when(in_box, |hdr| hdr.py(px(5.)))
                    .when(!in_box, |hdr| hdr.py_1().rounded(px(7.)))
                    .when(in_box && is_last_in_box && !expanded, |hdr| {
                        hdr.rounded_b(px(STEP_BOX_INNER_RADIUS))
                    })
                    .gap_1p5()
                    .items_center()
                    .overflow_hidden()
                    .when(!redacted, |hdr| {
                        hdr.cursor_pointer()
                            .hover(|s| s.bg(colors.hover.opacity(0.45)))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_, _, cx| {
                                _ = transcript.update(cx, |this, cx| {
                                    this.toggle_thinking(toggle_key.clone(), cx);
                                });
                            })
                    })
                    .when(!redacted, |hdr| {
                        hdr.child(icon(
                            if expanded {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            },
                            colors.muted,
                            11.,
                        ))
                    })
                    .child(lead_icon)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .line_clamp(2)
                            .text_ellipsis()
                            .text_size(meta_size)
                            .text_color(colors.muted)
                            .child(normalize_preview_lines(&header_text, 2)),
                    )
                    .when(expanded && !copy_text.is_empty(), |hdr| {
                        hdr.child(
                            compact_icon_button(
                                SharedString::from(format!(
                                    "agent-thinking-copy:{item_idx}:{block_idx}"
                                )),
                                IconName::Copy,
                                t!("messages.copy"),
                            )
                            .size(px(18.))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    copy_text.to_string(),
                                ));
                                toast::copied(copy_text.as_ref(), window, cx);
                            }),
                        )
                    }),
            )
            .when_some(thinking_view, |card, (state, style)| {
                card.child(
                    div().px_2p5().pb_2().child(
                        TextView::new(&state)
                            .base_style(style)
                            .text_size(meta_size)
                            .line_height(relative(1.5))
                            .text_color(colors.muted),
                    ),
                )
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_tool_row(
        &self,
        call_id: &SharedString,
        display_name: &SharedString,
        summary: Option<&SharedString>,
        primary_path: Option<&SharedString>,
        target_line: Option<u32>,
        status: ToolCallStatus,
        is_error: bool,
        duration_ms: Option<u64>,
    ) -> AnyElement {
        let colors = self.colors;
        let expanded = self.expanded_tool;
        let code_font = self.code_font.clone();
        let workspace = self.workspace.clone();
        let transcript = self.transcript.clone();
        let meta_size = self.meta_size;
        let micro_size = self.micro_size;
        let code_languages = self.code_languages.clone();
        let md_style: Option<gpui_component::text::BaseTextViewStyle> = if expanded {
            Some(self.md_style.base_style.clone())
        } else {
            None
        };

        let status_el = match status {
            ToolCallStatus::StreamingArgs | ToolCallStatus::Running => div()
                .flex_shrink_0()
                .child(Spinner::new().with_size(Size::XSmall).color(colors.accent))
                .into_any_element(),
            ToolCallStatus::Completed => {
                icon(IconName::Check, self.success_color, 12.).into_any_element()
            }
            ToolCallStatus::Error => {
                icon(IconName::CircleAlert, colors.danger, 12.).into_any_element()
            }
        };

        let toggle_id = call_id.clone();
        let debug_call_id = call_id.clone();
        let dur_call_id = call_id.clone();
        let chev_call_id = call_id.clone();
        let expanded_content = if expanded {
            self.tool_views
                .as_ref()
                .zip(self.expanded_tool_content.as_ref())
                .map(|((diff_state, args_state, output_state), detail)| {
                    (
                        diff_state.clone(),
                        args_state.clone(),
                        output_state.clone(),
                        detail.is_error,
                    )
                })
        } else {
            None
        };

        let left_group = h_flex()
            .flex_1()
            .min_w_0()
            .gap_1p5()
            .items_center()
            .overflow_hidden()
            .child(status_el)
            .child(
                div()
                    .min_w_0()
                    .when(primary_path.is_none() && summary.is_none(), |el| {
                        el.flex_1()
                    })
                    .when(primary_path.is_some() || summary.is_some(), |el| {
                        el.flex_shrink(1.)
                    })
                    .overflow_hidden()
                    .line_clamp(2)
                    .text_ellipsis()
                    .text_size(meta_size)
                    .font_semibold()
                    .text_color(colors.ink)
                    .child(normalize_preview_lines(display_name.as_ref(), 2)),
            )
            .when_some(primary_path.cloned(), |row, path| {
                let click_path = path.to_string();
                let label = file_name(std::path::Path::new(path.as_ref())).to_owned();
                let selector_path = path.to_string();
                let ws = workspace.clone();
                let hover_path = path.to_string();
                let chip_el = h_flex()
                    .id(SharedString::from(format!("agent-tool-path:{call_id}")))
                    .debug_selector(move || format!("agent-tool-path:{selector_path}"))
                    .min_w_0()
                    .flex_shrink(1.)
                    .max_w(px(180.))
                    .px_1p5()
                    .py(px(1.))
                    .gap_1()
                    .items_center()
                    .rounded(px(5.))
                    .overflow_hidden()
                    .bg(colors.bg.opacity(0.8))
                    .cursor_pointer()
                    .hover(|s| s.bg(colors.hover))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        _ = ws.update(cx, |this, cx| {
                            this.open_agent_repo_path(&click_path, target_line, window, cx);
                        });
                    })
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(micro_size)
                            .text_color(colors.accent)
                            .child(label),
                    );
                row.child(attach_agent_path_hover(
                    chip_el,
                    workspace.clone(),
                    self.repository.clone(),
                    hover_path,
                    target_line,
                    Placement::Left,
                ))
            })
            .when_some(summary.cloned(), |row, summary| {
                row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .line_clamp(2)
                        .text_ellipsis()
                        .font_family(code_font.clone())
                        .text_size(micro_size)
                        .text_color(colors.muted)
                        .child(normalize_preview_lines(summary.as_ref(), 2)),
                )
            });

        let has_expanded_content = expanded_content.is_some();
        let in_box = self.in_step_group();
        let is_last_in_box = self.is_last_in_step_group();

        v_flex()
            .id(SharedString::from(format!("agent-tool:{call_id}")))
            .debug_selector(move || format!("agent-tool-card:{debug_call_id}"))
            .w_full()
            .min_w_0()
            .when(!in_box, |card| card.rounded(px(8.)))
            .when(in_box && is_last_in_box, |card| {
                card.rounded_b(px(STEP_BOX_INNER_RADIUS))
            })
            .bg(if in_box {
                if is_error {
                    colors.danger.opacity(0.08)
                } else if expanded {
                    colors.soft.opacity(0.30)
                } else {
                    gpui::transparent_black()
                }
            } else if is_error {
                colors.danger.opacity(0.08)
            } else {
                colors.soft.opacity(0.42)
            })
            .overflow_hidden()
            .child(
                h_flex()
                    .id(SharedString::from(format!("agent-tool-hdr:{call_id}")))
                    .w_full()
                    .min_w_0()
                    .min_h(px(28.))
                    .when(in_box, |hdr| hdr.py(px(5.)))
                    .when(!in_box, |hdr| hdr.py_1())
                    .px_2()
                    .gap_1p5()
                    .items_center()
                    .when(!in_box && has_expanded_content, |hdr| hdr.rounded_t(px(8.)))
                    .when(!in_box && !has_expanded_content, |hdr| hdr.rounded(px(8.)))
                    .when(in_box && is_last_in_box && !has_expanded_content, |hdr| {
                        hdr.rounded_b(px(STEP_BOX_INNER_RADIUS))
                    })
                    .overflow_hidden()
                    .cursor_pointer()
                    .hover(|s| s.bg(colors.hover.opacity(0.5)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| {
                        _ = transcript.update(cx, |this, cx| {
                            this.toggle_tool_call(toggle_id.clone(), cx);
                        });
                    })
                    .child(left_group)
                    .when_some(duration_ms, |row, ms| {
                        let text = if ms >= 1000 {
                            format!("{:.1}s", ms as f64 / 1000.0)
                        } else {
                            format!("{ms}ms")
                        };
                        row.child(
                            div()
                                .debug_selector(move || {
                                    format!("agent-tool-duration:{dur_call_id}")
                                })
                                .flex_shrink_0()
                                .text_size(micro_size)
                                .text_color(colors.muted)
                                .child(text),
                        )
                    })
                    .child(
                        div()
                            .debug_selector(move || format!("agent-tool-chevron:{chev_call_id}"))
                            .flex_shrink_0()
                            .child(icon(
                                if expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                },
                                colors.muted,
                                11.,
                            )),
                    ),
            )
            .when_some(
                expanded_content,
                |card, (diff_state, args_state, output_state, detail_is_error)| {
                    let style = md_style.unwrap_or_default();
                    card.child(
                        v_flex()
                            .px_2p5()
                            .pb_2()
                            .pt_1()
                            .gap_1p5()
                            .when_some(diff_state, |body, state| {
                                body.child(
                                    TextView::new(&state)
                                        .code_languages(code_languages.clone())
                                        .base_style(style.clone())
                                        .text_size(micro_size)
                                        .text_color(colors.ink),
                                )
                            })
                            .when_some(args_state, |body, state| {
                                body.child(
                                    v_flex()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .text_size(micro_size)
                                                .font_medium()
                                                .text_color(colors.muted)
                                                .child(t!("agent.tool_args")),
                                        )
                                        .child(
                                            TextView::new(&state)
                                                .code_languages(code_languages.clone())
                                                .base_style(style.clone())
                                                .text_size(micro_size)
                                                .text_color(colors.ink),
                                        ),
                                )
                            })
                            .when_some(output_state, |body, (out, state)| {
                                let ws = workspace.clone();
                                let copy_call_id = call_id.clone();
                                let fallback_out = out;
                                body.child(
                                    v_flex()
                                        .gap_0p5()
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .justify_between()
                                                .child(
                                                    div()
                                                        .text_size(micro_size)
                                                        .font_medium()
                                                        .text_color(if detail_is_error {
                                                            colors.danger
                                                        } else {
                                                            colors.muted
                                                        })
                                                        .child(if detail_is_error {
                                                            t!("agent.tool_error")
                                                        } else {
                                                            t!("agent.tool_output")
                                                        }),
                                                )
                                                .child(
                                                    compact_icon_button(
                                                        SharedString::from(format!(
                                                            "agent-tool-copy:{call_id}"
                                                        )),
                                                        IconName::Copy,
                                                        t!("messages.copy"),
                                                    )
                                                    .size(px(18.))
                                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                        cx.stop_propagation()
                                                    })
                                                    .on_click(move |_, window, cx| {
                                                        cx.stop_propagation();
                                                        let full = ws
                                                            .read_with(cx, |this, _| {
                                                                let transcript = this
                                                                    .agent_panel
                                                                    .focused_subagent()
                                                                    .map(|sub| {
                                                                        sub.transcript.as_slice()
                                                                    })
                                                                    .unwrap_or(
                                                                        &this
                                                                            .agent_panel
                                                                            .transcript,
                                                                    );
                                                                find_full_tool_output(
                                                                    transcript,
                                                                    copy_call_id.as_ref(),
                                                                )
                                                            })
                                                            .ok()
                                                            .flatten()
                                                            .unwrap_or_else(|| {
                                                                fallback_out.to_string()
                                                            });
                                                        cx.write_to_clipboard(
                                                            ClipboardItem::new_string(full),
                                                        );
                                                        toast::copied(
                                                            fallback_out.as_ref(),
                                                            window,
                                                            cx,
                                                        );
                                                    }),
                                                ),
                                        )
                                        .child(
                                            TextView::new(&state)
                                                .code_languages(code_languages.clone())
                                                .base_style(style.clone())
                                                .text_size(micro_size)
                                                .text_color(if detail_is_error {
                                                    colors.danger
                                                } else {
                                                    colors.ink
                                                }),
                                        ),
                                )
                            }),
                    )
                },
            )
            .into_any_element()
    }

    fn render_bash_row(
        &self,
        item_idx: usize,
        id: &SharedString,
        command: &SharedString,
        output: &SharedString,
        exit_code: Option<i32>,
        cancelled: bool,
    ) -> AnyElement {
        let colors = self.colors;
        let code_font = self.code_font.clone();
        let meta_size = self.meta_size;
        let micro_size = self.micro_size;
        let has_output = !output.trim().is_empty();
        let output_view = self
            .bash_output_view
            .as_ref()
            .map(|state| (state.clone(), self.md_style.base_style.clone()));
        let copy_text = if has_output {
            output.clone()
        } else {
            command.clone()
        };
        let in_box = self.in_step_group();
        let is_last_in_box = self.is_last_in_step_group();
        v_flex()
            .id(SharedString::from(format!("agent-bash:{id}:{item_idx}")))
            .when(in_box, |card| {
                card.px_2().py_1p5().when(is_last_in_box, |card| {
                    card.rounded_b(px(STEP_BOX_INNER_RADIUS))
                })
            })
            .when(!in_box, |card| {
                card.px_2p5()
                    .py_2()
                    .rounded(px(8.))
                    .bg(colors.soft.opacity(0.45))
            })
            .gap_1p5()
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1p5()
                            .items_center()
                            .child(icon(IconName::Terminal, colors.muted, 12.))
                            .child({
                                let clamped_cmd = normalize_preview_lines(command.as_ref(), 2);
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .font_family(code_font)
                                    .text_size(meta_size)
                                    .text_color(colors.ink)
                                    .overflow_hidden()
                                    .line_clamp(2)
                                    .text_ellipsis()
                                    .child(if clamped_cmd == command.as_ref() {
                                        self.highlight_field(
                                            command.clone(),
                                            PlainField::BashCommand,
                                        )
                                    } else {
                                        clamped_cmd.into_any_element()
                                    })
                            }),
                    )
                    .when(cancelled, |row| {
                        row.child(
                            div()
                                .text_size(micro_size)
                                .text_color(colors.warning)
                                .child(t!("agent.bash_cancelled")),
                        )
                    })
                    .when_some(exit_code, |row, code| {
                        row.child(
                            div()
                                .text_size(micro_size)
                                .text_color(if code == 0 {
                                    colors.muted
                                } else {
                                    colors.danger
                                })
                                .child(t!("agent.bash_exit_code", code = code)),
                        )
                    })
                    .child(
                        compact_icon_button(
                            SharedString::from(format!("agent-bash-copy:{item_idx}")),
                            IconName::Copy,
                            t!("messages.copy"),
                        )
                        .debug_selector(move || format!("agent-bash-copy:{item_idx}"))
                        .size(px(18.))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_text.to_string()));
                            toast::copied(copy_text.as_ref(), window, cx);
                        }),
                    ),
            )
            .when_some(output_view, |card, (state, style)| {
                card.child(
                    TextView::new(&state)
                        .base_style(style)
                        .text_size(micro_size)
                        .text_color(colors.muted),
                )
            })
            .into_any_element()
    }
}

pub(super) fn escape_literal_markdown(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n");
    let mut out = String::with_capacity(normalized.len() + 32);
    let mut lines = normalized.split('\n').peekable();
    while let Some(line) = lines.next() {
        let trimmed_start = line.trim_start();
        let at_line_start = line.len() - trimmed_start.len();
        for (byte_idx, ch) in line.char_indices() {
            let need_list_escape = (byte_idx == at_line_start
                && matches!(ch, '-' | '+' | '*')
                && trimmed_start.get(1..2).is_some_and(|s| s == " "))
                || (ch == '.'
                    && byte_idx > at_line_start
                    && line[at_line_start..byte_idx]
                        .chars()
                        .all(|c| c.is_ascii_digit())
                    && line[byte_idx + 1..].starts_with(' '))
                || (byte_idx == at_line_start && matches!(ch, '-' | '='));
            if need_list_escape
                || matches!(
                    ch,
                    '\\' | '[' | ']' | '~' | '`' | '*' | '_' | '<' | '>' | '#' | '$' | '|' | '!'
                )
            {
                out.push('\\');
            }
            out.push(ch);
        }
        if let Some(&next) = lines.peek() {
            if !line.is_empty() && !next.is_empty() {
                out.push_str("  \n");
            } else {
                out.push('\n');
            }
        }
    }
    out
}

impl Render for AgentTranscriptView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.render_count.set(self.render_count.get() + 1);
            self.last_frame_rendered_rows.set(0);
        }
        self.notify_generation += 1;

        let view = cx.entity();
        let row_count = self.rows.len();
        let list_el = list(self.list_state.clone(), move |index, _window, cx| {
            view.update(cx, |this, cx| this.render_row(index, row_count, cx))
        })
        .size_full()
        .min_h_0();

        let last_width = self.last_viewport_width.clone();
        let width_list_state = self.list_state.clone();
        let weak_view = cx.weak_entity();
        let focus_ws = self.workspace.clone();
        let focus_view = cx.weak_entity();
        let width_observer = canvas(
            move |bounds, window, cx| {
                let width = bounds.size.width;
                if width > px(0.) {
                    if let Some(prev) = last_width.get() {
                        if (prev - width).abs() > px(0.5) {
                            last_width.set(Some(width));
                            width_list_state.remeasure();
                            let view = weak_view.clone();
                            window.defer(cx, move |_, cx| {
                                _ = view.update(cx, |_, cx| cx.notify());
                            });
                        }
                    } else {
                        last_width.set(Some(width));
                    }
                }
                let focused_tv = window.focused(cx).is_some_and(|handle| {
                    let focus_id = ElementId::from(&handle);
                    focus_view
                        .read_with(cx, |tv, _| tv.text_view_focus_ids.contains(&focus_id))
                        .unwrap_or(false)
                });
                if focused_tv {
                    let ws = focus_ws.clone();
                    let view = focus_view.clone();
                    window.defer(cx, move |window, cx| {
                        let needs_focus = ws
                            .read_with(cx, |ws, cx| {
                                !ws.agent_panel.panel_focus.contains_focused(window, cx)
                            })
                            .unwrap_or(false);
                        if needs_focus {
                            let still_focused_tv = window.focused(cx).is_some_and(|handle| {
                                let focus_id = ElementId::from(&handle);
                                view.read_with(cx, |tv, _| {
                                    tv.text_view_focus_ids.contains(&focus_id)
                                })
                                .unwrap_or(false)
                            });
                            if still_focused_tv {
                                _ = ws.update(cx, |ws, cx| {
                                    ws.agent_panel.transcript_focus.focus(window, cx);
                                    cx.notify();
                                });
                            }
                        }
                    });
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .inset_0();

        let colors = Palette::for_mode(cx.theme().mode);
        let max_y = self.list_state.max_offset_for_scrollbar().y;
        let offset_y = self.list_state.scroll_px_offset_for_scrollbar().y;
        let show_scroll_to_bottom =
            !self.list_state.is_following_tail() && max_y > px(8.) && (offset_y + max_y) > px(12.);
        let streaming = self.active_streaming;
        let scroll_list = self.list_state.clone();
        let scroll_viewport = div()
            .relative()
            .size_full()
            .min_h_0()
            .min_w_0()
            .when(colors.bg.is_opaque(), |viewport| {
                viewport
                    .partial_scroll(move |_| scroll_list.painted_scroll_offset())
                    .child(scroll_viewport_background(colors.bg))
            })
            .child(list_el)
            .on_mouse_up(MouseButton::Right, |event, window, cx| {
                show_agent_selection_context_menu(event.position, window, cx);
            });

        v_flex()
            .id("agent-transcript-container")
            .debug_selector(|| "agent-transcript".into())
            .relative()
            .size_full()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .child(scroll_viewport)
            .child(width_observer)
            .child(pane_scrollbar(&self.list_state))
            .child(self.link_preview_host.clone())
            .when(show_scroll_to_bottom, |container| {
                container.child(
                    div().absolute().right(px(14.)).bottom(px(12.)).child(
                        h_flex()
                            .id("agent-scroll-to-bottom")
                            .debug_selector(|| "agent-scroll-to-bottom".into())
                            .h(px(28.))
                            .px_2()
                            .gap_1()
                            .items_center()
                            .rounded_full()
                            .bg(colors.elevated)
                            .border_1()
                            .border_color(colors.border)
                            .shadow_md()
                            .cursor_pointer()
                            .hover(|s| s.bg(colors.hover))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.animate_scroll_to_bottom(cx);
                            }))
                            .when(streaming, |btn| {
                                btn.child(div().size(px(6.)).rounded_full().bg(colors.accent))
                            })
                            .child(icon(IconName::ArrowDown, colors.ink, 12.)),
                    ),
                )
            })
    }
}

fn find_full_tool_output(transcript: &[TranscriptItem], call_id: &str) -> Option<String> {
    for item in transcript.iter().rev() {
        if let TranscriptItem::Assistant { blocks, .. } = item {
            for block in blocks {
                if let AssistantBlock::ToolCall {
                    id,
                    partial_output,
                    output,
                    ..
                } = block
                    && id == call_id
                {
                    return output
                        .as_deref()
                        .or(partial_output.as_deref())
                        .map(ToOwned::to_owned);
                }
            }
        }
    }
    None
}

fn extract_assistant_conclusion_text(item: &TranscriptItem) -> String {
    let TranscriptItem::Assistant { blocks, .. } = item else {
        return String::new();
    };
    let start = trailing_conclusion_block_start(blocks).unwrap_or(0);
    blocks[start..]
        .iter()
        .filter_map(|block| match block {
            AssistantBlock::Text { text } if !text.trim().is_empty() => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Extracts a concise single-line preview for a collapsed thinking block by taking its
/// first non-empty line and stripping leading Markdown prefixes.
pub(super) fn thinking_preview(thinking: &str) -> Option<String> {
    let first_line = thinking
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let mut cleaned = first_line;
    loop {
        let next = cleaned.trim_start();
        if let Some(rest) = next.strip_prefix('#') {
            let after_hashes = rest.trim_start_matches('#');
            if after_hashes.starts_with(char::is_whitespace) {
                cleaned = after_hashes.trim_start();
                continue;
            }
        }
        if let Some(rest) = next.strip_prefix('>') {
            cleaned = rest.trim_start();
            continue;
        }
        if let Some(rest) = next
            .strip_prefix("- ")
            .or_else(|| next.strip_prefix("* "))
            .or_else(|| next.strip_prefix("+ "))
        {
            cleaned = rest.trim_start();
            continue;
        }
        let digits = next.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits > 0
            && let Some(rest) = next[digits..]
                .strip_prefix(". ")
                .or_else(|| next[digits..].strip_prefix(") "))
        {
            cleaned = rest.trim_start();
            continue;
        }
        cleaned = next;
        break;
    }
    let stripped = cleaned.replace("**", "").replace("__", "").replace('`', "");
    let collapsed = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    (!collapsed.is_empty()).then_some(collapsed)
}

fn map_fork_entry_ids(
    items: &[TranscriptItem],
    fork_messages: &[ForkMessage],
) -> HashMap<usize, SharedString> {
    let mut mapped = HashMap::new();
    let user_items: Vec<(usize, &str)> = items
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| match item {
            TranscriptItem::User { text, .. } => Some((idx, text.as_str())),
            _ => None,
        })
        .collect();
    let mut cursor = 0usize;
    for fork_msg in fork_messages {
        let target = fork_msg.text.trim();
        if let Some(pos) = user_items[cursor..]
            .iter()
            .position(|(_, text)| *text == fork_msg.text || text.trim() == target)
        {
            let (item_idx, _) = user_items[cursor + pos];
            mapped.insert(item_idx, SharedString::from(fork_msg.entry_id.as_str()));
            cursor += pos + 1;
        }
    }
    mapped
}

fn item_id_str(item: &TranscriptItem) -> &str {
    match item {
        TranscriptItem::User { id, .. }
        | TranscriptItem::Assistant { id, .. }
        | TranscriptItem::CompactionSummary { id, .. }
        | TranscriptItem::BranchSummary { id, .. }
        | TranscriptItem::BashExecution { id, .. }
        | TranscriptItem::Custom { id, .. }
        | TranscriptItem::SystemNotice { id, .. }
        | TranscriptItem::SubagentCard { id, .. }
        | TranscriptItem::SessionMessage { id, .. } => id,
    }
}

fn turn_identity(start_idx: usize, item: &TranscriptItem) -> (SharedString, SharedString) {
    let raw_id = item_id_str(item);
    let selector_id = if raw_id.is_empty() {
        SharedString::from(format!("turn-{start_idx}"))
    } else {
        SharedString::from(raw_id.to_owned())
    };
    let turn_key = SharedString::from(format!("{selector_id}:{start_idx}"));
    (turn_key, selector_id)
}

fn partition_turns(items: &[TranscriptItem]) -> Vec<(SharedString, SharedString, Range<usize>)> {
    let mut turns = Vec::new();
    if items.is_empty() {
        return turns;
    }
    let mut start = 0usize;
    for (idx, item) in items.iter().enumerate().skip(1) {
        if matches!(
            item,
            TranscriptItem::User { .. }
                | TranscriptItem::SessionMessage {
                    from_parent: true,
                    ..
                }
        ) {
            let (turn_key, selector_id) = turn_identity(start, &items[start]);
            turns.push((turn_key, selector_id, start..idx));
            start = idx;
        }
    }
    let (turn_key, selector_id) = turn_identity(start, &items[start]);
    turns.push((turn_key, selector_id, start..items.len()));
    turns
}

fn trailing_conclusion_block_start(blocks: &[AssistantBlock]) -> Option<usize> {
    let mut start = blocks.len();
    while start > 0 {
        if matches!(blocks[start - 1], AssistantBlock::Text { .. }) {
            start -= 1;
        } else {
            break;
        }
    }
    if start == blocks.len() {
        return None;
    }
    let has_non_empty = blocks[start..].iter().any(|block| match block {
        AssistantBlock::Text { text } => !text.trim().is_empty(),
        _ => false,
    });
    has_non_empty.then_some(start)
}

fn thinking_block_key(id: &str, item_idx: usize, block_idx: usize) -> SharedString {
    if id.is_empty() {
        SharedString::from(format!("idx-{item_idx}:{block_idx}"))
    } else {
        SharedString::from(format!("{id}:{block_idx}"))
    }
}

fn text_block_key(id: &str, item_idx: usize, block_idx: usize) -> SharedString {
    if id.is_empty() {
        SharedString::from(format!("idx-{item_idx}:{block_idx}"))
    } else {
        SharedString::from(format!("{id}:{block_idx}"))
    }
}

pub(super) fn is_file_editing_tool(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "edit" | "write" | "patch" | "apply_patch" | "multiedit" | "notebookedit"
    ) {
        return true;
    }
    let mut has_create = false;
    let mut has_file = false;
    for token in lower
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|t| !t.is_empty())
    {
        if matches!(
            token,
            "edit"
                | "editing"
                | "write"
                | "writing"
                | "patch"
                | "patching"
                | "apply_patch"
                | "multiedit"
                | "notebookedit"
                | "delete"
                | "deleting"
                | "rename"
                | "renaming"
                | "move"
                | "moving"
                | "replace"
                | "replacing"
        ) {
            return true;
        }
        if token == "create" || token == "creating" {
            has_create = true;
        } else if token == "file" || token == "files" {
            has_file = true;
        }
    }
    has_create && has_file
}

fn tool_primary_path<'a>(arguments: &'a Value, repo_paths: &'a [String]) -> Option<&'a str> {
    if let Some(first) = repo_paths
        .first()
        .map(String::as_str)
        .filter(|s| !s.is_empty())
    {
        return Some(first);
    }
    for key in [
        "path",
        "file_path",
        "filePath",
        "TargetFile",
        "target_file",
        "filename",
    ] {
        if let Some(path) = arguments
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return Some(path);
        }
    }
    None
}

fn collect_edited_file_names(
    name: &str,
    arguments: &Value,
    repo_paths: &[String],
    out: &mut Vec<SharedString>,
) {
    if !is_file_editing_tool(name) {
        return;
    }
    let mut push_path = |raw: &str| {
        let name_only = file_name(std::path::Path::new(raw));
        if !name_only.is_empty() && !out.iter().any(|existing| existing.as_ref() == name_only) {
            out.push(SharedString::from(name_only.to_owned()));
        }
    };
    let mut saw_repo_path = false;
    for path in repo_paths {
        if !path.is_empty() {
            saw_repo_path = true;
            push_path(path);
        }
    }
    if !saw_repo_path && let Some(path) = tool_primary_path(arguments, repo_paths) {
        push_path(path);
    }
}

pub(super) fn format_edited_files_summary(
    edited_files: &[SharedString],
    edit_count: usize,
) -> Option<String> {
    match edited_files {
        [] if edit_count > 0 => {
            Some(t!("agent.turn_steps_edited_count", count = edit_count).into_owned())
        }
        [] => None,
        [file] => Some(t!("agent.turn_steps_edited_one", file = file.as_ref()).into_owned()),
        [first, second] => Some(
            t!(
                "agent.turn_steps_edited_two",
                first = first.as_ref(),
                second = second.as_ref()
            )
            .into_owned(),
        ),
        [first, ..] => Some(
            t!(
                "agent.turn_steps_edited_many",
                first = first.as_ref(),
                count = edited_files.len()
            )
            .into_owned(),
        ),
    }
}

pub(super) fn format_running_edit_badge(
    edited_files: &[SharedString],
    edit_count: usize,
    activity: &str,
) -> Option<String> {
    if edited_files.len() == 1 && activity.contains(edited_files[0].as_ref()) {
        return None;
    }
    match edited_files {
        [] if edit_count > 0 => {
            Some(t!("agent.turn_steps_edited_count", count = edit_count).into_owned())
        }
        [] => None,
        [file] => Some(t!("agent.turn_steps_edited_one", file = file.as_ref()).into_owned()),
        [_, ..] => Some(
            t!(
                "agent.turn_steps_edited_files_count",
                count = edited_files.len()
            )
            .into_owned(),
        ),
    }
}

pub(super) fn collapse_single_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn normalize_preview_lines(text: &str, max_lines: usize) -> String {
    if max_lines == 0 {
        return String::new();
    }
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let kept: Vec<&str> = lines.by_ref().take(max_lines).collect();
    if kept.is_empty() {
        return String::new();
    }
    let has_more = lines.next().is_some();
    let mut out = kept.join("\n");
    if has_more {
        out.push('…');
    }
    out
}

fn session_message_key(
    item_id: &str,
    item_idx: usize,
    block_idx: Option<usize>,
    message_id: &str,
) -> SharedString {
    if !message_id.is_empty() {
        SharedString::from(message_id.to_owned())
    } else if let Some(b) = block_idx {
        SharedString::from(format!("{item_id}:{item_idx}:{b}"))
    } else {
        SharedString::from(format!("{item_id}:{item_idx}"))
    }
}

fn format_running_tool_activity(name: &str, arguments: &Value, repo_paths: &[String]) -> String {
    let disp = collapse_single_line(&display_tool_name(name));
    if let Some(path) = tool_primary_path(arguments, repo_paths) {
        let fname = file_name(std::path::Path::new(path));
        if !fname.is_empty() {
            if disp.contains(fname) {
                return disp;
            }
            return format!("{disp} {fname}");
        }
    }
    if let Some(summary) = tool_call_summary(name, arguments, repo_paths) {
        let clean = collapse_single_line(&summary);
        if !clean.is_empty() {
            return format!("{disp} {clean}");
        }
    }
    disp
}

enum TurnStep<'a> {
    Thinking {
        item_idx: usize,
        item_id: &'a str,
        block_idx: usize,
        key: SharedString,
        thinking: &'a str,
        redacted: bool,
        streaming: bool,
    },
    ToolCall {
        item_idx: usize,
        item_id: &'a str,
        block_idx: usize,
        id: &'a str,
        name: &'a str,
        arguments: &'a Value,
        repo_paths: &'a [String],
        status: ToolCallStatus,
        is_error: bool,
        duration_ms: Option<u64>,
    },
    BashExecution {
        item_idx: usize,
        id: &'a str,
        command: &'a str,
        output: &'a str,
        exit_code: Option<i32>,
        cancelled: bool,
    },
    Subagent {
        item_idx: usize,
        item_id: &'a str,
        block_idx: Option<usize>,
        session_id: &'a str,
        title: &'a str,
        description: Option<&'a str>,
        state: &'a SubagentState,
        can_cancel: bool,
        latest_activity: Option<&'a str>,
    },
    SessionMessage {
        item_idx: usize,
        item_id: &'a str,
        block_idx: Option<usize>,
        key: SharedString,
        message_id: &'a str,
        sender_session_id: Option<&'a str>,
        recipient_session_id: Option<&'a str>,
        incoming: bool,
        from_parent: bool,
        peer_title: Option<&'a str>,
        text: &'a str,
    },
}

impl TurnStep<'_> {
    fn first_item_idx(&self) -> usize {
        match self {
            Self::Thinking { item_idx, .. }
            | Self::ToolCall { item_idx, .. }
            | Self::BashExecution { item_idx, .. }
            | Self::Subagent { item_idx, .. }
            | Self::SessionMessage { item_idx, .. } => *item_idx,
        }
    }

    fn group_key(&self, turn_key: &SharedString) -> SharedString {
        match self {
            Self::Thinking {
                item_idx,
                item_id,
                block_idx,
                ..
            }
            | Self::ToolCall {
                item_idx,
                item_id,
                block_idx,
                ..
            } => {
                if item_id.is_empty() {
                    SharedString::from(format!("{turn_key}:g:idx-{item_idx}:{block_idx}"))
                } else {
                    SharedString::from(format!("{turn_key}:g:{item_id}:{block_idx}"))
                }
            }
            Self::BashExecution { item_idx, id, .. } => {
                if id.is_empty() {
                    SharedString::from(format!("{turn_key}:g:bash:idx-{item_idx}"))
                } else {
                    SharedString::from(format!("{turn_key}:g:bash:{id}:{item_idx}"))
                }
            }
            Self::Subagent {
                item_idx,
                item_id,
                block_idx,
                session_id,
                ..
            } => {
                if item_id.is_empty() {
                    SharedString::from(format!("{turn_key}:g:sub:{item_idx}:{session_id}"))
                } else {
                    SharedString::from(format!(
                        "{turn_key}:g:sub:{item_id}:{}:{session_id}",
                        block_idx.unwrap_or(0)
                    ))
                }
            }
            Self::SessionMessage {
                item_idx,
                block_idx,
                message_id,
                ..
            } => match block_idx {
                Some(b) => {
                    SharedString::from(format!("{turn_key}:g:smsg:{message_id}:{item_idx}:{b}"))
                }
                None => SharedString::from(format!("{turn_key}:g:smsg:{message_id}:{item_idx}")),
            },
        }
    }

    fn is_expanded(
        &self,
        expanded_thinking: &HashSet<SharedString>,
        expanded_tools: &HashSet<SharedString>,
        expanded_session_messages: &HashSet<SharedString>,
    ) -> bool {
        match self {
            Self::Thinking { key, redacted, .. } => !*redacted && expanded_thinking.contains(key),
            Self::ToolCall { id, .. } => expanded_tools.contains(*id),
            Self::SessionMessage {
                key, from_parent, ..
            } => !*from_parent && expanded_session_messages.contains(key),
            Self::BashExecution { .. } | Self::Subagent { .. } => false,
        }
    }

    fn push_row(&self, out: &mut Vec<TranscriptRow>) {
        match self {
            Self::Thinking {
                item_idx,
                block_idx,
                key,
                thinking,
                redacted,
                streaming,
                ..
            } => {
                let bounded = if *redacted {
                    SharedString::default()
                } else {
                    truncate_inline_display(
                        thinking,
                        MAX_INLINE_THINKING_BYTES,
                        MAX_INLINE_THINKING_LINES,
                    )
                };
                out.push(TranscriptRow::AssistantThinking {
                    item_idx: *item_idx,
                    block_idx: *block_idx,
                    key: key.clone(),
                    thinking: bounded,
                    redacted: *redacted,
                    streaming: *streaming,
                    is_last_in_turn: false,
                });
            }
            Self::ToolCall {
                item_idx,
                id,
                name,
                arguments,
                repo_paths,
                status,
                is_error,
                duration_ms,
                ..
            } => {
                out.push(TranscriptRow::AssistantToolCall {
                    item_idx: *item_idx,
                    call_id: SharedString::from(*id),
                    display_name: SharedString::from(display_tool_name(name)),
                    summary: tool_call_summary(name, arguments, repo_paths).map(SharedString::from),
                    primary_path: repo_paths.first().cloned().map(SharedString::from),
                    target_line: tool_target_line(arguments),
                    status: *status,
                    is_error: *is_error,
                    duration_ms: *duration_ms,
                    is_last_in_turn: false,
                });
            }
            Self::BashExecution {
                item_idx,
                id,
                command,
                output,
                exit_code,
                cancelled,
            } => {
                out.push(TranscriptRow::BashExecution {
                    item_idx: *item_idx,
                    id: SharedString::from(*id),
                    command: SharedString::from(*command),
                    output: truncate_inline_display(
                        output,
                        MAX_INLINE_OUTPUT_BYTES,
                        MAX_INLINE_OUTPUT_LINES,
                    ),
                    exit_code: *exit_code,
                    cancelled: *cancelled,
                });
            }
            Self::Subagent {
                item_idx,
                item_id,
                session_id,
                title,
                description,
                state,
                can_cancel,
                latest_activity,
                ..
            } => {
                out.push(TranscriptRow::SubagentCard {
                    item_idx: *item_idx,
                    id: SharedString::from(*item_id),
                    session_id: SharedString::from(*session_id),
                    title: SharedString::from(*title),
                    description: description.map(SharedString::from),
                    state: (*state).clone(),
                    can_cancel: *can_cancel,
                    latest_activity: latest_activity.map(SharedString::from),
                });
            }
            Self::SessionMessage {
                item_idx,
                item_id,
                key,
                message_id,
                sender_session_id,
                recipient_session_id,
                incoming,
                from_parent,
                peer_title,
                text,
                ..
            } => {
                out.push(TranscriptRow::SessionMessage {
                    item_idx: *item_idx,
                    id: SharedString::from(*item_id),
                    key: key.clone(),
                    message_id: SharedString::from(*message_id),
                    sender_session_id: sender_session_id.map(SharedString::from),
                    recipient_session_id: recipient_session_id.map(SharedString::from),
                    incoming: *incoming,
                    from_parent: *from_parent,
                    peer_title: peer_title.map(SharedString::from),
                    text: SharedString::from(*text),
                });
            }
        }
    }
}

enum TurnSegment<'a> {
    Steps(Vec<TurnStep<'a>>, bool),
    Item(usize),
    TextBlock {
        item_idx: usize,
        item_id: &'a str,
        block_idx: usize,
        text: &'a str,
        streaming: bool,
    },
    AssistantError {
        item_idx: usize,
        item_id: &'a str,
        message: &'a str,
    },
}

fn segment_turn_items<'a>(
    items: &'a [TranscriptItem],
    item_range: Range<usize>,
    is_last_turn: bool,
    active_streaming: bool,
) -> Vec<TurnSegment<'a>> {
    let slice = &items[item_range.clone()];
    let turn_is_streaming = (active_streaming && is_last_turn)
        || slice.iter().any(|item| {
            matches!(
                item,
                TranscriptItem::Assistant {
                    streaming: true,
                    ..
                }
            )
        });

    let mut segments = Vec::new();
    let mut pending_steps = Vec::new();
    let flush_steps =
        |pending: &mut Vec<TurnStep<'a>>, is_tail: bool, out: &mut Vec<TurnSegment<'a>>| {
            if !pending.is_empty() {
                out.push(TurnSegment::Steps(std::mem::take(pending), is_tail));
            }
        };

    for idx in item_range {
        match &items[idx] {
            TranscriptItem::Assistant {
                id,
                blocks,
                error_message,
                streaming,
                ..
            } => {
                let effective_streaming = *streaming || turn_is_streaming;
                for (block_idx, block) in blocks.iter().enumerate() {
                    match block {
                        AssistantBlock::Thinking { thinking, redacted } => {
                            if !*redacted && !effective_streaming && thinking.trim().is_empty() {
                                continue;
                            }
                            pending_steps.push(TurnStep::Thinking {
                                item_idx: idx,
                                item_id: id,
                                block_idx,
                                key: thinking_block_key(id, idx, block_idx),
                                thinking,
                                redacted: *redacted,
                                streaming: *streaming,
                            });
                        }
                        AssistantBlock::ToolCall {
                            id: call_id,
                            name,
                            arguments,
                            repo_paths,
                            status,
                            is_error,
                            duration_ms,
                            ..
                        } => {
                            pending_steps.push(TurnStep::ToolCall {
                                item_idx: idx,
                                item_id: id,
                                block_idx,
                                id: call_id,
                                name,
                                arguments,
                                repo_paths,
                                status: *status,
                                is_error: *is_error,
                                duration_ms: *duration_ms,
                            });
                        }
                        AssistantBlock::Text { text } => {
                            if text.trim().is_empty() {
                                continue;
                            }
                            flush_steps(&mut pending_steps, false, &mut segments);
                            segments.push(TurnSegment::TextBlock {
                                item_idx: idx,
                                item_id: id,
                                block_idx,
                                text,
                                streaming: *streaming,
                            });
                        }
                        AssistantBlock::Subagent {
                            session_id,
                            title,
                            description,
                            state,
                            can_cancel,
                            latest_activity,
                        } => {
                            pending_steps.push(TurnStep::Subagent {
                                item_idx: idx,
                                item_id: id,
                                block_idx: Some(block_idx),
                                session_id,
                                title,
                                description: description.as_deref(),
                                state,
                                can_cancel: *can_cancel,
                                latest_activity: latest_activity.as_deref(),
                            });
                        }
                        AssistantBlock::SessionMessage {
                            message_id,
                            sender_session_id,
                            recipient_session_id,
                            incoming,
                            from_parent,
                            peer_title,
                            text,
                        } => {
                            pending_steps.push(TurnStep::SessionMessage {
                                item_idx: idx,
                                item_id: id,
                                block_idx: Some(block_idx),
                                key: session_message_key(id, idx, Some(block_idx), message_id),
                                message_id,
                                sender_session_id: sender_session_id.as_deref(),
                                recipient_session_id: recipient_session_id.as_deref(),
                                incoming: *incoming,
                                from_parent: *from_parent,
                                peer_title: peer_title.as_deref(),
                                text,
                            });
                        }
                    }
                }
                if let Some(message) = error_message {
                    flush_steps(&mut pending_steps, false, &mut segments);
                    segments.push(TurnSegment::AssistantError {
                        item_idx: idx,
                        item_id: id,
                        message,
                    });
                }
            }
            TranscriptItem::BashExecution {
                id,
                command,
                output,
                exit_code,
                cancelled,
                ..
            } => {
                pending_steps.push(TurnStep::BashExecution {
                    item_idx: idx,
                    id,
                    command,
                    output,
                    exit_code: *exit_code,
                    cancelled: *cancelled,
                });
            }
            TranscriptItem::SubagentCard {
                id,
                session_id,
                title,
                description,
                state,
                can_cancel,
                latest_activity,
                ..
            } => {
                pending_steps.push(TurnStep::Subagent {
                    item_idx: idx,
                    item_id: id,
                    block_idx: None,
                    session_id,
                    title,
                    description: description.as_deref(),
                    state,
                    can_cancel: *can_cancel,
                    latest_activity: latest_activity.as_deref(),
                });
            }
            TranscriptItem::SessionMessage {
                id,
                message_id,
                sender_session_id,
                recipient_session_id,
                incoming,
                from_parent: false,
                peer_title,
                text,
                ..
            } => {
                pending_steps.push(TurnStep::SessionMessage {
                    item_idx: idx,
                    item_id: id,
                    block_idx: None,
                    key: session_message_key(id, idx, None, message_id),
                    message_id,
                    sender_session_id: sender_session_id.as_deref(),
                    recipient_session_id: recipient_session_id.as_deref(),
                    incoming: *incoming,
                    from_parent: false,
                    peer_title: peer_title.as_deref(),
                    text,
                });
            }
            TranscriptItem::User { .. }
            | TranscriptItem::CompactionSummary { .. }
            | TranscriptItem::BranchSummary { .. }
            | TranscriptItem::Custom { .. }
            | TranscriptItem::SystemNotice { .. }
            | TranscriptItem::SessionMessage {
                from_parent: true, ..
            } => {
                flush_steps(&mut pending_steps, false, &mut segments);
                segments.push(TurnSegment::Item(idx));
            }
        }
    }

    flush_steps(&mut pending_steps, true, &mut segments);
    segments
}

#[allow(clippy::too_many_arguments)]
fn build_turn_rows(
    items: &[TranscriptItem],
    item_range: Range<usize>,
    turn_key: &SharedString,
    turn_selector_id: &SharedString,
    is_last_turn: bool,
    active_streaming: bool,
    expanded_groups: &HashSet<SharedString>,
    fork_entry_ids: &HashMap<usize, SharedString>,
) -> Vec<TranscriptRow> {
    let slice = &items[item_range.clone()];
    let turn_is_streaming = (active_streaming && is_last_turn)
        || slice.iter().any(|item| {
            matches!(
                item,
                TranscriptItem::Assistant {
                    streaming: true,
                    ..
                }
            )
        });

    let segments = segment_turn_items(items, item_range.clone(), is_last_turn, active_streaming);
    let mut rows = Vec::new();
    let mut group_counter = 0usize;

    for segment in segments {
        match segment {
            TurnSegment::Steps(steps, is_tail) => {
                if steps.len() == 1 {
                    steps[0].push_row(&mut rows);
                    continue;
                }

                let group_key = steps[0].group_key(turn_key);
                let selector_id = if group_counter == 0 {
                    turn_selector_id.clone()
                } else {
                    SharedString::from(format!("{turn_selector_id}:{group_counter}"))
                };
                group_counter += 1;

                let first_item_idx = steps[0].first_item_idx();
                let step_count = steps.len();
                let mut thinking_count = 0usize;
                let mut tool_count = 0usize;
                let mut subagent_count = 0usize;
                let mut edit_count = 0usize;
                let mut edited_files = Vec::new();
                let mut error_count = 0usize;

                for step in &steps {
                    match step {
                        TurnStep::Thinking { .. } => {
                            thinking_count += 1;
                        }
                        TurnStep::ToolCall {
                            name,
                            arguments,
                            repo_paths,
                            is_error,
                            ..
                        } => {
                            tool_count += 1;
                            if *is_error {
                                error_count += 1;
                            }
                            if is_file_editing_tool(name) {
                                edit_count += 1;
                                collect_edited_file_names(
                                    name,
                                    arguments,
                                    repo_paths,
                                    &mut edited_files,
                                );
                            }
                        }
                        TurnStep::BashExecution {
                            exit_code,
                            cancelled,
                            ..
                        } => {
                            tool_count += 1;
                            if *cancelled || exit_code.is_some_and(|c| c != 0) {
                                error_count += 1;
                            }
                        }
                        TurnStep::Subagent { state, .. } => {
                            subagent_count += 1;
                            if matches!(
                                state,
                                SubagentState::Idle {
                                    error_message: Some(_),
                                    ..
                                }
                            ) {
                                error_count += 1;
                            }
                        }
                        TurnStep::SessionMessage { .. } => {
                            subagent_count += 1;
                        }
                    }
                }

                let active_running_tool = steps
                    .iter()
                    .rev()
                    .find_map(|step| match step {
                        TurnStep::ToolCall {
                            name,
                            arguments,
                            repo_paths,
                            status: ToolCallStatus::Running,
                            ..
                        } => Some((*name, *arguments, *repo_paths)),
                        _ => None,
                    })
                    .or_else(|| {
                        steps.iter().rev().find_map(|step| match step {
                            TurnStep::ToolCall {
                                name,
                                arguments,
                                repo_paths,
                                status: ToolCallStatus::StreamingArgs,
                                ..
                            } if tool_primary_path(arguments, repo_paths).is_some()
                                || tool_call_summary(name, arguments, repo_paths).is_some() =>
                            {
                                Some((*name, *arguments, *repo_paths))
                            }
                            _ => None,
                        })
                    });

                let active_subagent = steps.iter().rev().find_map(|step| match step {
                    TurnStep::Subagent {
                        title,
                        state,
                        latest_activity,
                        ..
                    } if state.is_active() => Some((*title, *latest_activity)),
                    _ => None,
                });

                let running = active_running_tool.is_some()
                    || active_subagent.is_some()
                    || steps.iter().any(|step| {
                        matches!(
                            step,
                            TurnStep::ToolCall {
                                status: ToolCallStatus::StreamingArgs | ToolCallStatus::Running,
                                ..
                            }
                        )
                    })
                    || (is_tail && turn_is_streaming);
                let running_activity =
                    if let Some((name, arguments, repo_paths)) = active_running_tool {
                        Some(SharedString::from(format_running_tool_activity(
                            name, arguments, repo_paths,
                        )))
                    } else if let Some((title, latest_activity)) = active_subagent {
                        let clean_title = collapse_single_line(title);
                        let clean_act = latest_activity
                            .map(collapse_single_line)
                            .filter(|s| !s.is_empty());
                        let text = match (clean_title.is_empty(), clean_act) {
                            (false, Some(act)) => format!("{clean_title}: {act}"),
                            (false, None) => clean_title,
                            (true, Some(act)) => act,
                            (true, None) => t!("agent.subagent_status_running").into_owned(),
                        };
                        Some(SharedString::from(text))
                    } else if running && matches!(steps.last(), Some(TurnStep::Thinking { .. })) {
                        Some(SharedString::from(
                            t!("agent.thinking_streaming").into_owned(),
                        ))
                    } else {
                        None
                    };

                let expanded = expanded_groups.contains(&group_key);
                rows.push(TranscriptRow::TurnStepsSummary {
                    turn_key: turn_key.clone(),
                    group_key,
                    selector_id,
                    first_item_idx,
                    step_count,
                    thinking_count,
                    tool_count,
                    subagent_count,
                    edit_count,
                    edited_files: Arc::from(edited_files),
                    error_count,
                    running,
                    running_activity,
                    expanded,
                });

                if expanded {
                    for step in &steps {
                        step.push_row(&mut rows);
                    }
                }
            }
            TurnSegment::Item(idx) => {
                build_rows_for_item(
                    idx,
                    &items[idx],
                    fork_entry_ids.get(&idx).cloned(),
                    &mut rows,
                );
            }
            TurnSegment::TextBlock {
                item_idx,
                item_id,
                block_idx,
                text,
                streaming,
            } => {
                let item_key = if item_id.is_empty() {
                    format!("idx-{item_idx}")
                } else {
                    item_id.to_owned()
                };
                let chunks = split_large_markdown(text);
                let chunk_count = chunks.len();
                for (chunk_idx, chunk) in chunks.into_iter().enumerate() {
                    rows.push(TranscriptRow::AssistantTextChunk {
                        item_idx,
                        block_idx,
                        chunk_idx,
                        cache_key: SharedString::from(format!(
                            "agent-md:{item_key}:{block_idx}:{chunk_idx}"
                        )),
                        text: SharedString::from(chunk.to_owned()),
                        streaming,
                        is_last_chunk_of_block: chunk_idx + 1 == chunk_count,
                        is_last_in_turn: false,
                    });
                }
            }
            TurnSegment::AssistantError {
                item_idx,
                item_id,
                message,
            } => {
                rows.push(TranscriptRow::AssistantError {
                    item_idx,
                    id: SharedString::from(item_id),
                    message: SharedString::from(message),
                });
            }
        }
    }

    if let Some(last) = rows.last_mut() {
        match last {
            TranscriptRow::AssistantTextChunk {
                is_last_in_turn, ..
            }
            | TranscriptRow::AssistantThinking {
                is_last_in_turn, ..
            }
            | TranscriptRow::AssistantToolCall {
                is_last_in_turn, ..
            } => *is_last_in_turn = true,
            _ => {}
        }
    }

    if !turn_is_streaming {
        let last_assistant_idx = item_range
            .clone()
            .rev()
            .find(|&idx| matches!(items[idx], TranscriptItem::Assistant { .. }));
        if let Some(last_asst_idx) = last_assistant_idx {
            let duration_ms = slice.iter().rev().find_map(|item| match item {
                TranscriptItem::Assistant {
                    duration_ms: Some(ms),
                    ..
                } => Some(*ms),
                _ => None,
            });
            let copy_target = item_range.clone().rev().find_map(|idx| {
                let item = &items[idx];
                matches!(item, TranscriptItem::Assistant { .. }).then(|| {
                    let conclusion = extract_assistant_conclusion_text(item);
                    (!conclusion.is_empty()).then(|| (idx, SharedString::from(conclusion)))
                })?
            });
            if duration_ms.is_some() || copy_target.is_some() {
                let (copy_item_idx, copy_fallback_text) = match copy_target {
                    Some((idx, text)) => (Some(idx), Some(text)),
                    None => (None, None),
                };
                rows.push(TranscriptRow::TurnFooter {
                    turn_key: turn_key.clone(),
                    selector_id: turn_selector_id.clone(),
                    item_idx: copy_item_idx.unwrap_or(last_asst_idx),
                    duration_ms,
                    copy_item_idx,
                    copy_fallback_text,
                });
            }
        }
    }

    rows
}

pub(super) fn format_turn_duration(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else if ms < 3_600_000 {
        let total_secs = ms / 1_000;
        let mins = total_secs / 60;
        let secs = total_secs % 60;
        if secs == 0 {
            format!("{mins}m")
        } else {
            format!("{mins}m {secs}s")
        }
    } else {
        let total_mins = ms / 60_000;
        let hours = total_mins / 60;
        let mins = total_mins % 60;
        if mins == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h {mins}m")
        }
    }
}

fn find_tool_call_in_transcript(
    transcript: &[TranscriptItem],
    call_id: &str,
) -> Option<ToolExpandedContent> {
    for item in transcript.iter().rev() {
        if let TranscriptItem::Assistant { blocks, .. } = item {
            for block in blocks {
                if let AssistantBlock::ToolCall {
                    id,
                    name,
                    arguments,
                    arguments_raw,
                    partial_output,
                    output,
                    is_error,
                    ..
                } = block
                    && id == call_id
                {
                    return Some(build_tool_expanded_content(
                        name,
                        arguments,
                        arguments_raw,
                        partial_output.as_deref(),
                        output.as_deref(),
                        *is_error,
                    ));
                }
            }
        }
    }
    None
}

fn build_tool_expanded_content(
    name: &str,
    arguments: &Value,
    arguments_raw: &str,
    partial_output: Option<&str>,
    output: Option<&str>,
    is_error: bool,
) -> ToolExpandedContent {
    let edit_diff = extract_edit_diff(name, arguments).map(|(old_text, new_text)| {
        (
            truncate_inline_display(&old_text, MAX_INLINE_ARGS_BYTES, MAX_INLINE_ARGS_LINES),
            truncate_inline_display(&new_text, MAX_INLINE_ARGS_BYTES, MAX_INLINE_ARGS_LINES),
        )
    });
    let args_pretty = if !arguments.is_null() {
        serde_json::to_string_pretty(arguments)
            .ok()
            .map(|s| truncate_inline_display(&s, MAX_INLINE_ARGS_BYTES, MAX_INLINE_ARGS_LINES))
    } else if !arguments_raw.trim().is_empty() {
        Some(truncate_inline_display(
            arguments_raw,
            MAX_INLINE_ARGS_BYTES,
            MAX_INLINE_ARGS_LINES,
        ))
    } else {
        None
    };
    let output = output
        .or(partial_output)
        .map(|s| truncate_inline_display(s, MAX_INLINE_OUTPUT_BYTES, MAX_INLINE_OUTPUT_LINES));
    ToolExpandedContent {
        edit_diff,
        args_pretty,
        output,
        is_error,
    }
}

fn build_assistant_blocks_range(
    item_idx: usize,
    id: &str,
    blocks: &[AssistantBlock],
    block_offset: usize,
    streaming: bool,
    mark_last_in_turn: bool,
    out: &mut Vec<TranscriptRow>,
) {
    let start_idx = out.len();
    for (rel_idx, block) in blocks.iter().enumerate() {
        let block_idx = block_offset + rel_idx;
        match block {
            AssistantBlock::Text { text } => {
                let item_key = if id.is_empty() {
                    format!("idx-{item_idx}")
                } else {
                    id.to_owned()
                };
                let chunks = split_large_markdown(text);
                let chunk_count = chunks.len();
                for (chunk_idx, chunk) in chunks.into_iter().enumerate() {
                    out.push(TranscriptRow::AssistantTextChunk {
                        item_idx,
                        block_idx,
                        chunk_idx,
                        cache_key: SharedString::from(format!(
                            "agent-md:{item_key}:{block_idx}:{chunk_idx}"
                        )),
                        text: SharedString::from(chunk.to_owned()),
                        streaming,
                        is_last_chunk_of_block: chunk_idx + 1 == chunk_count,
                        is_last_in_turn: false,
                    });
                }
            }
            AssistantBlock::Thinking { thinking, redacted } => {
                if !*redacted && !streaming && thinking.trim().is_empty() {
                    continue;
                }
                let bounded = if *redacted {
                    SharedString::default()
                } else {
                    truncate_inline_display(
                        thinking,
                        MAX_INLINE_THINKING_BYTES,
                        MAX_INLINE_THINKING_LINES,
                    )
                };
                out.push(TranscriptRow::AssistantThinking {
                    item_idx,
                    block_idx,
                    key: thinking_block_key(id, item_idx, block_idx),
                    thinking: bounded,
                    redacted: *redacted,
                    streaming,
                    is_last_in_turn: false,
                });
            }
            AssistantBlock::ToolCall {
                id: call_id,
                name,
                arguments,
                status,
                is_error,
                duration_ms,
                repo_paths,
                ..
            } => {
                out.push(TranscriptRow::AssistantToolCall {
                    item_idx,
                    call_id: SharedString::from(call_id.as_str()),
                    display_name: SharedString::from(display_tool_name(name)),
                    summary: tool_call_summary(name, arguments, repo_paths).map(SharedString::from),
                    primary_path: repo_paths.first().cloned().map(SharedString::from),
                    target_line: tool_target_line(arguments),
                    status: *status,
                    is_error: *is_error,
                    duration_ms: *duration_ms,
                    is_last_in_turn: false,
                });
            }
            AssistantBlock::Subagent {
                session_id,
                title,
                description,
                state,
                can_cancel,
                latest_activity,
            } => {
                out.push(TranscriptRow::SubagentCard {
                    item_idx,
                    id: SharedString::from(id),
                    session_id: SharedString::from(session_id.as_str()),
                    title: SharedString::from(title.as_str()),
                    description: description.as_deref().map(SharedString::from),
                    state: state.clone(),
                    can_cancel: *can_cancel,
                    latest_activity: latest_activity.as_deref().map(SharedString::from),
                });
            }
            AssistantBlock::SessionMessage {
                message_id,
                sender_session_id,
                recipient_session_id,
                incoming,
                from_parent,
                peer_title,
                text,
            } => {
                out.push(TranscriptRow::SessionMessage {
                    item_idx,
                    id: SharedString::from(id),
                    key: session_message_key(id, item_idx, Some(block_idx), message_id),
                    message_id: SharedString::from(message_id.as_str()),
                    sender_session_id: sender_session_id.as_deref().map(SharedString::from),
                    recipient_session_id: recipient_session_id.as_deref().map(SharedString::from),
                    incoming: *incoming,
                    from_parent: *from_parent,
                    peer_title: peer_title.as_deref().map(SharedString::from),
                    text: SharedString::from(text.as_str()),
                });
            }
        }
    }

    if mark_last_in_turn && out.len() > start_idx {
        match out.last_mut() {
            Some(TranscriptRow::AssistantTextChunk {
                is_last_in_turn, ..
            })
            | Some(TranscriptRow::AssistantThinking {
                is_last_in_turn, ..
            })
            | Some(TranscriptRow::AssistantToolCall {
                is_last_in_turn, ..
            }) => *is_last_in_turn = true,
            _ => {}
        }
    }
}

pub(super) fn build_rows_for_item(
    item_idx: usize,
    item: &TranscriptItem,
    fork_entry_id: Option<SharedString>,
    out: &mut Vec<TranscriptRow>,
) {
    match item {
        TranscriptItem::User {
            id,
            text,
            timestamp_ms,
        } => {
            let parsed = parse_user_message(text);
            out.push(TranscriptRow::User {
                item_idx,
                id: SharedString::from(id.as_str()),
                chips: Arc::from(parsed.chips),
                body: SharedString::from(parsed.body),
                raw_text: SharedString::from(text.as_str()),
                fork_entry_id,
                timestamp_ms: *timestamp_ms,
            });
        }
        TranscriptItem::Assistant {
            id,
            blocks,
            error_message,
            streaming,
            ..
        } => {
            build_assistant_blocks_range(
                item_idx,
                id,
                blocks,
                0,
                *streaming,
                error_message.is_none(),
                out,
            );
            if let Some(message) = error_message {
                out.push(TranscriptRow::AssistantError {
                    item_idx,
                    id: SharedString::from(id.as_str()),
                    message: SharedString::from(message.as_str()),
                });
            }
        }
        TranscriptItem::CompactionSummary {
            id,
            summary,
            tokens_before,
            ..
        } => {
            out.push(TranscriptRow::Compaction {
                item_idx,
                id: SharedString::from(id.as_str()),
                tokens_before: *tokens_before,
                summary: truncate_inline_display(
                    summary,
                    MAX_INLINE_OUTPUT_BYTES,
                    MAX_INLINE_OUTPUT_LINES,
                ),
            });
        }
        TranscriptItem::BranchSummary { id, summary, .. } => {
            out.push(TranscriptRow::BranchSummary {
                item_idx,
                id: SharedString::from(id.as_str()),
                summary: truncate_inline_display(
                    summary,
                    MAX_INLINE_OUTPUT_BYTES,
                    MAX_INLINE_OUTPUT_LINES,
                ),
            });
        }
        TranscriptItem::BashExecution {
            id,
            command,
            output,
            exit_code,
            cancelled,
            ..
        } => {
            out.push(TranscriptRow::BashExecution {
                item_idx,
                id: SharedString::from(id.as_str()),
                command: SharedString::from(command.as_str()),
                output: truncate_inline_display(
                    output,
                    MAX_INLINE_OUTPUT_BYTES,
                    MAX_INLINE_OUTPUT_LINES,
                ),
                exit_code: *exit_code,
                cancelled: *cancelled,
            });
        }
        TranscriptItem::Custom {
            id,
            custom_type,
            content,
            ..
        } => {
            out.push(TranscriptRow::Custom {
                item_idx,
                id: SharedString::from(id.as_str()),
                custom_type: SharedString::from(custom_type.as_str()),
                content: truncate_inline_display(
                    content,
                    MAX_INLINE_OUTPUT_BYTES,
                    MAX_INLINE_OUTPUT_LINES,
                ),
            });
        }
        TranscriptItem::SystemNotice { id, message } => {
            out.push(TranscriptRow::SystemNotice {
                item_idx,
                id: SharedString::from(id.as_str()),
                message: SharedString::from(message.as_str()),
            });
        }
        TranscriptItem::SubagentCard {
            id,
            session_id,
            title,
            description,
            state,
            can_cancel,
            latest_activity,
            ..
        } => {
            out.push(TranscriptRow::SubagentCard {
                item_idx,
                id: SharedString::from(id.as_str()),
                session_id: SharedString::from(session_id.as_str()),
                title: SharedString::from(title.as_str()),
                description: description.as_deref().map(SharedString::from),
                state: state.clone(),
                can_cancel: *can_cancel,
                latest_activity: latest_activity.as_deref().map(SharedString::from),
            });
        }
        TranscriptItem::SessionMessage {
            id,
            message_id,
            sender_session_id,
            recipient_session_id,
            incoming,
            from_parent,
            peer_title,
            text,
            ..
        } => {
            out.push(TranscriptRow::SessionMessage {
                item_idx,
                id: SharedString::from(id.as_str()),
                key: session_message_key(id, item_idx, None, message_id),
                message_id: SharedString::from(message_id.as_str()),
                sender_session_id: sender_session_id.as_deref().map(SharedString::from),
                recipient_session_id: recipient_session_id.as_deref().map(SharedString::from),
                incoming: *incoming,
                from_parent: *from_parent,
                peer_title: peer_title.as_deref().map(SharedString::from),
                text: SharedString::from(text.as_str()),
            });
        }
    }
}

pub(super) fn estimate_row_height(
    row: &TranscriptRow,
    expanded: bool,
    font_size: Pixels,
) -> Pixels {
    let scale = (f32::from(font_size) / 13.0).max(0.5);
    let scaled = |base: f32| px(base * scale);
    match row {
        TranscriptRow::AssistantToolCall { .. } => {
            if expanded {
                scaled(160.)
            } else {
                scaled(36.)
            }
        }
        TranscriptRow::AssistantThinking { thinking, .. } => {
            if expanded {
                let lines = thinking.lines().take(20).count().max(1) as f32;
                scaled(44. + lines * 15.)
            } else {
                scaled(32.)
            }
        }
        TranscriptRow::User {
            body,
            chips,
            fork_entry_id,
            raw_text,
            timestamp_ms,
            ..
        } => {
            let chip_height = if chips.is_empty() { 0. } else { 22. };
            let action_pad =
                if fork_entry_id.is_some() || !raw_text.trim().is_empty() || timestamp_ms.is_some()
                {
                    24.
                } else {
                    0.
                };
            let lines = estimate_wrapped_lines(body, 38).min(12) as f32;
            px(24. + chip_height + action_pad + lines * 20. * scale)
        }
        TranscriptRow::TurnStepsSummary { .. } => scaled(34.),
        TranscriptRow::TurnFooter { .. } => scaled(24.),
        TranscriptRow::AssistantTextChunk { text, .. } => {
            let lines = estimate_wrapped_lines(text, 42).clamp(1, 32) as f32;
            px(16. + lines * 21. * scale)
        }
        TranscriptRow::BashExecution { output, .. } => {
            if output.trim().is_empty() {
                scaled(44.)
            } else {
                let lines = output.lines().take(12).count().max(1) as f32;
                px(52. + lines * 15. * scale)
            }
        }
        TranscriptRow::AssistantError { message, .. } => {
            let lines = estimate_wrapped_lines(message, 44).clamp(1, 8) as f32;
            px(24. + lines * 16. * scale)
        }
        TranscriptRow::Compaction { summary, .. }
        | TranscriptRow::BranchSummary { summary, .. } => {
            let lines = estimate_wrapped_lines(summary, 44).clamp(1, 10) as f32;
            px(38. + lines * 16. * scale)
        }
        TranscriptRow::Custom { content, .. } => {
            let lines = estimate_wrapped_lines(content, 44).clamp(1, 10) as f32;
            px(36. + lines * 16. * scale)
        }
        TranscriptRow::SystemNotice { message, .. } => {
            let lines = estimate_wrapped_lines(message, 48).clamp(1, 4) as f32;
            px(16. + lines * 15. * scale)
        }
        TranscriptRow::SubagentCard { .. } => scaled(34.),
        TranscriptRow::SessionMessage {
            text, from_parent, ..
        } => {
            if *from_parent || expanded {
                let lines = estimate_wrapped_lines(text, 44).clamp(1, 12) as f32;
                px(38. + lines * 16. * scale)
            } else {
                scaled(54.)
            }
        }
        TranscriptRow::WaitingIndicator => scaled(32.),
    }
}

fn last_item_has_visible_assistant(items: &[TranscriptItem]) -> bool {
    match items.last() {
        Some(TranscriptItem::Assistant { blocks, .. }) => blocks.iter().any(|block| match block {
            AssistantBlock::Text { text } => !text.trim().is_empty(),
            AssistantBlock::Thinking { thinking, redacted } => {
                *redacted || !thinking.trim().is_empty()
            }
            AssistantBlock::ToolCall { .. }
            | AssistantBlock::Subagent { .. }
            | AssistantBlock::SessionMessage { .. } => true,
        }),
        Some(TranscriptItem::SubagentCard { .. } | TranscriptItem::SessionMessage { .. }) => true,
        _ => false,
    }
}

fn should_show_waiting_indicator(active_streaming: bool, items: &[TranscriptItem]) -> bool {
    active_streaming && !last_item_has_visible_assistant(items)
}

fn estimate_wrapped_lines(text: &str, chars_per_line: usize) -> usize {
    let mut lines = 0usize;
    for line in text.lines() {
        lines += (line.len().div_ceil(chars_per_line)).max(1);
    }
    lines.max(1)
}

/// Truncate large text payloads for inline inspection UI on valid UTF-8 and line
/// boundaries so super-long tool outputs or thinking blocks stay fast to render.
pub(super) fn truncate_inline_display(
    text: &str,
    max_bytes: usize,
    max_lines: usize,
) -> SharedString {
    if text.is_empty() {
        return SharedString::default();
    }
    let total_lines = text.lines().count();
    if text.len() <= max_bytes && total_lines <= max_lines {
        return SharedString::from(text.to_owned());
    }

    let mut cut = 0usize;
    let mut kept_lines = 0usize;
    for segment in text.split_inclusive('\n') {
        if kept_lines >= max_lines || cut + segment.len() > max_bytes {
            if kept_lines == 0 {
                cut = text.floor_char_boundary(max_bytes);
            }
            break;
        }
        cut += segment.len();
        kept_lines += 1;
    }

    let prefix = text[..cut].trim_end_matches(['\r', '\n']);
    let size_kb = (text.len() / 1024).max(1);
    SharedString::from(format!(
        "{prefix}\n… ({total_lines} lines / {size_kb} KB truncated)"
    ))
}

/// Split very large Markdown messages at top-level blank lines into prefix-stable
/// chunks so `gpui::list` can virtualize within a single long assistant reply.
pub(super) fn split_large_markdown(text: &str) -> Vec<&str> {
    if text.len() <= LARGE_MARKDOWN_SPLIT_THRESHOLD {
        return vec![text];
    }

    // Do not split if the message defines reference-style links `[id]: url`.
    let mut fence: Option<(char, usize)> = None;
    let mut line_start = 0usize;
    let mut candidates = Vec::new();
    let mut saw_blank = false;

    for raw_line in text.split_inclusive('\n') {
        let line_no_nl = raw_line.trim_end_matches(['\r', '\n']);
        let trimmed_start = trim_up_to_3_spaces(line_no_nl);

        if let Some((fence_ch, fence_len)) = fence {
            if is_closing_fence(trimmed_start, fence_ch, fence_len) {
                fence = None;
            }
            saw_blank = false;
            line_start += raw_line.len();
            continue;
        }

        if let Some(next_fence) = parse_opening_fence(trimmed_start) {
            if saw_blank {
                candidates.push(line_start);
                saw_blank = false;
            }
            fence = Some(next_fence);
            line_start += raw_line.len();
            continue;
        }

        if is_reference_link_definition(trimmed_start) {
            return vec![text];
        }

        if line_no_nl.trim().is_empty() {
            saw_blank = true;
        } else {
            if saw_blank && is_safe_top_level_block_start(line_no_nl) {
                candidates.push(line_start);
            }
            saw_blank = false;
        }

        line_start += raw_line.len();
    }

    if candidates.is_empty() {
        return vec![text];
    }

    let mut chunks = Vec::new();
    let mut chunk_start = 0usize;
    for split_at in candidates {
        if split_at - chunk_start >= LARGE_MARKDOWN_CHUNK_TARGET {
            chunks.push(&text[chunk_start..split_at]);
            chunk_start = split_at;
        }
    }
    if chunk_start < text.len() {
        chunks.push(&text[chunk_start..]);
    }
    if chunks.is_empty() {
        vec![text]
    } else {
        chunks
    }
}

fn trim_up_to_3_spaces(line: &str) -> &str {
    let spaces = line.bytes().take(3).take_while(|b| *b == b' ').count();
    &line[spaces..]
}

fn parse_opening_fence(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|ch| *ch == first).count();
    if count < 3 {
        return None;
    }
    let info = &trimmed[count..];
    if first == '`' && info.contains('`') {
        return None;
    }
    Some((first, count))
}

fn is_closing_fence(trimmed: &str, fence_ch: char, open_len: usize) -> bool {
    let count = trimmed.chars().take_while(|ch| *ch == fence_ch).count();
    count >= open_len && trimmed[count..].trim().is_empty()
}

fn is_reference_link_definition(trimmed: &str) -> bool {
    let Some(rest) = trimmed.strip_prefix('[') else {
        return false;
    };
    let Some(close) = rest.find("]:") else {
        return false;
    };
    let label = &rest[..close];
    !label.is_empty()
        && !label.contains('\n')
        && rest[close + 2..]
            .chars()
            .next()
            .is_none_or(|ch| ch.is_whitespace())
}

fn is_safe_top_level_block_start(line: &str) -> bool {
    if line.starts_with([' ', '\t', '>', '|']) {
        return false;
    }
    if line.starts_with("- ") || line.starts_with("* ") || line.starts_with("+ ") {
        return false;
    }
    let digits = line.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 {
        let rest = &line[digits..];
        if rest.starts_with(". ") || rest.starts_with(") ") {
            return false;
        }
    }
    true
}

fn display_tool_name(name: &str) -> String {
    match name.to_ascii_lowercase().as_str() {
        "read" => "Read".into(),
        "edit" => "Edit".into(),
        "write" => "Write".into(),
        "bash" => "Bash".into(),
        "grep" => "Grep".into(),
        "find" => "Find".into(),
        "ls" => "Ls".into(),
        other => other.to_owned(),
    }
}

fn tool_call_summary(name: &str, arguments: &Value, repo_paths: &[String]) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "bash" => arguments
            .get("command")
            .and_then(Value::as_str)
            .map(|cmd| cmd.lines().next().unwrap_or("").trim().to_owned())
            .filter(|s| !s.is_empty()),
        "grep" => {
            let pattern = arguments.get("pattern").and_then(Value::as_str)?;
            let path = arguments
                .get("path")
                .and_then(Value::as_str)
                .or_else(|| repo_paths.first().map(String::as_str));
            Some(match path {
                Some(p) => format!("/{pattern}/ in {p}"),
                None => format!("/{pattern}/"),
            })
        }
        "find" => arguments
            .get("pattern")
            .and_then(Value::as_str)
            .map(str::to_owned),
        _ => {
            if !repo_paths.is_empty() {
                None
            } else {
                arguments
                    .get("path")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            }
        }
    }
}

fn tool_target_line(arguments: &Value) -> Option<u32> {
    arguments
        .get("offset")
        .or_else(|| arguments.get("line"))
        .or_else(|| arguments.get("StartLine"))
        .or_else(|| arguments.get("start_line"))
        .and_then(Value::as_u64)
        .map(|n| n.max(1) as u32)
}

fn extract_edit_diff(name: &str, arguments: &Value) -> Option<(String, String)> {
    if !name.eq_ignore_ascii_case("edit") {
        return None;
    }
    let old_text = arguments.get("oldText").and_then(Value::as_str)?;
    let new_text = arguments.get("newText").and_then(Value::as_str)?;
    Some((old_text.to_owned(), new_text.to_owned()))
}

pub(super) fn split_path_and_line(raw: &str) -> (&str, Option<u32>) {
    if let Some((path, line_str)) = raw.rsplit_once(':')
        && let Ok(line) = line_str.parse::<u32>()
        && !path.is_empty()
    {
        return (path, Some(line));
    }
    (raw, None)
}

pub(super) fn parse_user_message(text: &str) -> ParsedUserMessage {
    let mut chips = Vec::new();
    let mut remaining = text;

    loop {
        let trimmed = remaining.trim_start();
        if let Some(rest) = trimmed.strip_prefix("[Context File: ")
            && let Some(end) = rest.find(']')
        {
            let path = rest[..end].trim().to_owned();
            chips.push(ParsedUserChip {
                kind: UserChipKind::File,
                label: file_name(std::path::Path::new(&path)).to_owned(),
                path,
                line: None,
            });
            remaining = &rest[end + 1..];
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("[Context Selection: ")
            && let Some(end) = rest.find(']')
        {
            let spec = rest[..end].trim();
            let after_hdr = rest[end + 1..].trim_start();
            if let Some(after_fence) = skip_fenced_block(after_hdr) {
                let (path_part, line) = parse_selection_spec(spec);
                chips.push(ParsedUserChip {
                    kind: UserChipKind::Selection,
                    label: match line {
                        Some(l) => format!("{}:{l}", file_name(std::path::Path::new(path_part))),
                        None => file_name(std::path::Path::new(path_part)).to_owned(),
                    },
                    path: path_part.to_owned(),
                    line,
                });
                remaining = after_fence;
                continue;
            }
        }
        if let Some(rest) = trimmed.strip_prefix("[Context Lean Goal: ")
            && let Some(end) = rest.find(']')
        {
            let spec = rest[..end].trim();
            let after_hdr = rest[end + 1..].trim_start();
            if let Some(after_fence) = skip_fenced_block(after_hdr) {
                let (path_part, line) = split_path_and_line(spec);
                chips.push(ParsedUserChip {
                    kind: UserChipKind::LeanGoal,
                    label: match line {
                        Some(l) => format!(
                            "{} {}:{l}",
                            t!("agent.lean_goal_chip"),
                            file_name(std::path::Path::new(path_part))
                        ),
                        None => t!("agent.lean_goal_chip").into_owned(),
                    },
                    path: path_part.to_owned(),
                    line,
                });
                remaining = after_fence;
                continue;
            }
        }
        break;
    }

    let body = remaining.trim().to_owned();
    for token in body.split_whitespace() {
        let Some(mention) = token.strip_prefix('@') else {
            continue;
        };
        let clean = mention.trim_end_matches([',', '.', ';', ')', ']']);
        if clean.is_empty() {
            continue;
        }
        let (path, line) = split_path_and_line(clean);
        if path.contains('/') || path.contains('.') {
            let label = match line {
                Some(l) => format!("@{}:{l}", file_name(std::path::Path::new(path))),
                None => format!("@{}", file_name(std::path::Path::new(path))),
            };
            let chip = ParsedUserChip {
                kind: UserChipKind::File,
                path: path.to_owned(),
                line,
                label,
            };
            if !chips
                .iter()
                .any(|existing| existing.path == chip.path && existing.line == chip.line)
            {
                chips.push(chip);
            }
        }
    }

    ParsedUserMessage { chips, body }
}

fn parse_selection_spec(spec: &str) -> (&str, Option<u32>) {
    if let Some((path, range)) = spec.rsplit_once(':')
        && let Some((start, _end)) = range.split_once('-')
        && let Ok(line) = start.parse::<u32>()
    {
        return (path, Some(line));
    }
    split_path_and_line(spec)
}

fn skip_fenced_block(input: &str) -> Option<&str> {
    let rest = input.strip_prefix("```")?;
    let after_open = rest.find('\n').map(|idx| &rest[idx + 1..])?;
    let close = after_open.find("\n```")?;
    let after_close = &after_open[close + 4..];
    Some(after_close.strip_prefix('\n').unwrap_or(after_close))
}

#[cfg(test)]
mod unit_tests {
    use super::{LARGE_MARKDOWN_SPLIT_THRESHOLD, split_large_markdown, truncate_inline_display};

    #[test]
    fn split_large_markdown_keeps_short_fenced_list_and_ref_links_safe() {
        assert_eq!(split_large_markdown("short text"), vec!["short text"]);

        // Blank lines inside code fences must never be split.
        let mut inside_fence = String::from("```rust\n");
        for i in 0..220 {
            inside_fence.push_str(&format!("fn f_{i}() {{ let x = {i}; }}\n\n"));
        }
        inside_fence.push_str("```\n");
        assert!(inside_fence.len() > LARGE_MARKDOWN_SPLIT_THRESHOLD);
        assert_eq!(
            split_large_markdown(&inside_fence),
            vec![inside_fence.as_str()]
        );

        // Reference-style link definitions keep the whole block together.
        let mut with_refs = "Intro [ref][link1]\n\n".repeat(260);
        with_refs.push_str("[link1]: https://example.com\n");
        assert_eq!(split_large_markdown(&with_refs), vec![with_refs.as_str()]);

        // Lists following blank lines stay attached to their chunk.
        let mut with_list = "Paragraph alpha beta gamma.\n\n".repeat(120);
        with_list.push_str("- item 1\n\n- item 2\n\n");
        let list_tail_start = with_list.len();
        with_list.push_str(&"After list paragraph.\n\n".repeat(160));
        let chunks = split_large_markdown(&with_list);
        assert!(chunks.len() >= 2);
        assert_eq!(chunks.concat(), with_list);
        for chunk in &chunks {
            assert!(!chunk.starts_with("- item 2"));
        }
        let _ = list_tail_start;
    }

    #[test]
    fn split_large_markdown_is_prefix_stable_during_streaming() {
        let para = "This is a top-level markdown paragraph with Chinese 中文 and ASCII text.\n\n";
        let full = para.repeat(140);
        let chunks_full = split_large_markdown(&full);
        assert!(chunks_full.len() >= 2);

        let prefix_len = full.floor_char_boundary(
            (chunks_full[0].len() + 1_200).max(LARGE_MARKDOWN_SPLIT_THRESHOLD + 256),
        );
        let partial = &full[..prefix_len.min(full.len())];
        let chunks_partial = split_large_markdown(partial);
        assert_eq!(chunks_partial[0], chunks_full[0]);
    }

    #[test]
    fn truncate_inline_display_respects_utf8_bytes_and_lines() {
        assert_eq!(
            truncate_inline_display("hello\nworld", 100, 10).as_ref(),
            "hello\nworld"
        );

        let many_lines = (0..30).map(|i| format!("line {i}\n")).collect::<String>();
        let by_lines = truncate_inline_display(&many_lines, 10_000, 5);
        assert!(by_lines.contains("line 4"));
        assert!(!by_lines.contains("line 5"));
        assert!(by_lines.contains("30 lines"));

        let utf8 = "你好世界".repeat(50);
        let by_bytes = truncate_inline_display(&utf8, 25, 100);
        assert!(by_bytes.contains("truncated"));
        assert!(by_bytes.len() < 100);
    }

    #[test]
    fn thinking_preview_extracts_first_non_empty_line_and_strips_markdown() {
        assert_eq!(super::thinking_preview("   \n\n  "), None);
        assert_eq!(
            super::thinking_preview("\n\n## **Checking** `src/lib.rs`\nSecond line"),
            Some("Checking src/lib.rs".to_owned())
        );
        assert_eq!(
            super::thinking_preview("> - Inspecting   the   tree\nmore details"),
            Some("Inspecting the tree".to_owned())
        );
        assert_eq!(
            super::thinking_preview("1. First step `foo_bar`\n2. Second"),
            Some("First step foo_bar".to_owned())
        );
    }

    #[test]
    fn waiting_indicator_predicate_tracks_streaming_and_visible_assistant_blocks() {
        use crate::agent::protocol::{AssistantBlock, ToolCallStatus, TranscriptItem};
        use serde_json::json;

        let assistant = |id: &str, blocks: Vec<AssistantBlock>| TranscriptItem::Assistant {
            id: id.into(),
            blocks,
            model: None,
            provider: None,
            usage: None,
            stop_reason: None,
            error_message: None,
            streaming: true,
            timestamp_ms: None,
            duration_ms: None,
        };

        assert!(!super::should_show_waiting_indicator(false, &[]));
        assert!(super::should_show_waiting_indicator(true, &[]));

        let user_item = TranscriptItem::User {
            id: "u1".into(),
            text: "hi".into(),
            timestamp_ms: None,
        };
        assert!(super::should_show_waiting_indicator(
            true,
            std::slice::from_ref(&user_item)
        ));

        let empty_assistant = assistant(
            "a1",
            vec![
                AssistantBlock::Text { text: "  ".into() },
                AssistantBlock::Thinking {
                    thinking: "".into(),
                    redacted: false,
                },
            ],
        );
        assert!(super::should_show_waiting_indicator(
            true,
            &[user_item.clone(), empty_assistant]
        ));

        let text_assistant = assistant(
            "a2",
            vec![AssistantBlock::Text {
                text: "Hello".into(),
            }],
        );
        assert!(!super::should_show_waiting_indicator(
            true,
            &[user_item.clone(), text_assistant]
        ));

        let redacted_thinking_assistant = assistant(
            "a3",
            vec![AssistantBlock::Thinking {
                thinking: String::new(),
                redacted: true,
            }],
        );
        assert!(!super::should_show_waiting_indicator(
            true,
            &[user_item.clone(), redacted_thinking_assistant]
        ));

        let tool_assistant = assistant(
            "a4",
            vec![AssistantBlock::ToolCall {
                id: "tc1".into(),
                name: "read".into(),
                arguments: json!({}),
                arguments_raw: String::new(),
                status: ToolCallStatus::Running,
                partial_output: None,
                output: None,
                is_error: false,
                duration_ms: None,
                repo_paths: vec![],
            }],
        );
        assert!(!super::should_show_waiting_indicator(
            true,
            &[user_item, tool_assistant]
        ));
    }

    #[test]
    fn file_editing_tool_classification_and_summary_formatting() {
        assert!(super::is_file_editing_tool("edit"));
        assert!(super::is_file_editing_tool("Write"));
        assert!(super::is_file_editing_tool("apply_patch"));
        assert!(super::is_file_editing_tool("Editing src/lib.rs"));
        assert!(super::is_file_editing_tool("Create file foo.rs"));
        assert!(!super::is_file_editing_tool("read"));
        assert!(!super::is_file_editing_tool("Read src/editor.rs"));
        assert!(!super::is_file_editing_tool("bash"));
        assert!(!super::is_file_editing_tool("grep"));

        assert_eq!(super::format_edited_files_summary(&[], 0), None);
        let one = [gpui::SharedString::from("auth.rs")];
        assert!(super::format_edited_files_summary(&one, 1).is_some());
        let two = [
            gpui::SharedString::from("auth.rs"),
            gpui::SharedString::from("lib.rs"),
        ];
        assert!(super::format_edited_files_summary(&two, 2).is_some());
        let three = [
            gpui::SharedString::from("auth.rs"),
            gpui::SharedString::from("lib.rs"),
            gpui::SharedString::from("mod.rs"),
        ];
        assert!(super::format_edited_files_summary(&three, 3).is_some());
        assert!(super::format_edited_files_summary(&[], 2).is_some());

        assert_eq!(
            super::format_running_edit_badge(&one, 1, "Edit auth.rs"),
            None
        );
        assert!(super::format_running_edit_badge(&one, 1, "Bash cargo test --release").is_some());
        assert!(super::format_running_edit_badge(&three, 3, "Edit auth.rs").is_some());
        assert!(super::format_running_edit_badge(&[], 2, "Bash cargo test").is_some());
        assert_eq!(
            super::format_running_edit_badge(&[], 0, "Bash cargo test"),
            None
        );
    }

    #[test]
    fn build_turn_rows_segments_process_groups_flattens_single_steps_and_keeps_summaries() {
        use crate::agent::protocol::{AssistantBlock, ToolCallStatus, TranscriptItem};
        use gpui::SharedString;
        use serde_json::json;
        use std::collections::{HashMap, HashSet};

        let tool =
            |id: &str, name: &str, path: &str, status: ToolCallStatus| AssistantBlock::ToolCall {
                id: id.into(),
                name: name.into(),
                arguments: json!({ "path": path }),
                arguments_raw: String::new(),
                status,
                partial_output: None,
                output: None,
                is_error: false,
                duration_ms: None,
                repo_paths: vec![path.into()],
            };

        // 1. Single step does NOT wrap in TurnStepsSummary (no nesting doll).
        let single_items = vec![
            TranscriptItem::User {
                id: "u1".into(),
                text: "check".into(),
                timestamp_ms: None,
            },
            TranscriptItem::Assistant {
                id: "a1".into(),
                blocks: vec![
                    AssistantBlock::Thinking {
                        thinking: "only one thought".into(),
                        redacted: false,
                    },
                    AssistantBlock::Text {
                        text: "Done.".into(),
                    },
                ],
                model: None,
                provider: None,
                usage: None,
                stop_reason: None,
                error_message: None,
                streaming: false,
                timestamp_ms: None,
                duration_ms: None,
            },
        ];
        let single_rows = super::build_turn_rows(
            &single_items,
            0..single_items.len(),
            &SharedString::from("u1:0"),
            &SharedString::from("u1"),
            true,
            false,
            &HashSet::new(),
            &HashMap::new(),
        );
        assert_eq!(single_rows.len(), 4);
        assert!(matches!(
            single_rows[1],
            super::TranscriptRow::AssistantThinking { .. }
        ));
        assert!(matches!(
            single_rows[2],
            super::TranscriptRow::AssistantTextChunk { .. }
        ));
        assert!(matches!(
            single_rows[3],
            super::TranscriptRow::TurnFooter {
                duration_ms: None,
                copy_item_idx: Some(1),
                ..
            }
        ));

        // 2. Multi-phase turn across multiple Assistant items segments into Group 1 -> Text 1 -> Group 2 -> Text 2,
        // deduplicates edited files, and preserves intermediate summary text.
        let multi_items = vec![
            TranscriptItem::User {
                id: "u2".into(),
                text: "fix bug".into(),
                timestamp_ms: None,
            },
            TranscriptItem::Assistant {
                id: "a2".into(),
                blocks: vec![
                    AssistantBlock::Thinking {
                        thinking: "Inspecting auth".into(),
                        redacted: false,
                    },
                    tool("tc1", "edit", "src/auth.rs", ToolCallStatus::Completed),
                    tool("tc2", "edit", "src/auth.rs", ToolCallStatus::Completed),
                    AssistantBlock::Text {
                        text: "Found race condition.".into(),
                    },
                ],
                model: None,
                provider: None,
                usage: None,
                stop_reason: None,
                error_message: None,
                streaming: false,
                timestamp_ms: None,
                duration_ms: None,
            },
            TranscriptItem::Assistant {
                id: "a3".into(),
                blocks: vec![
                    AssistantBlock::Thinking {
                        thinking: "Running tests".into(),
                        redacted: false,
                    },
                    tool("tc3", "edit", "src/lib.rs", ToolCallStatus::Running),
                ],
                model: None,
                provider: None,
                usage: None,
                stop_reason: None,
                error_message: None,
                streaming: true,
                timestamp_ms: None,
                duration_ms: None,
            },
        ];

        let multi_rows = super::build_turn_rows(
            &multi_items,
            0..multi_items.len(),
            &SharedString::from("u2:0"),
            &SharedString::from("u2"),
            true,
            true,
            &HashSet::new(),
            &HashMap::new(),
        );
        assert_eq!(multi_rows.len(), 4);
        match &multi_rows[1] {
            super::TranscriptRow::TurnStepsSummary {
                selector_id,
                step_count,
                edit_count,
                edited_files,
                running,
                ..
            } => {
                assert_eq!(selector_id.as_ref(), "u2");
                assert_eq!(*step_count, 3);
                assert_eq!(*edit_count, 2);
                assert_eq!(edited_files.len(), 1);
                assert_eq!(edited_files[0].as_ref(), "auth.rs");
                assert!(!*running);
            }
            other => panic!("expected first group summary, got {other:?}"),
        }
        assert!(matches!(
            &multi_rows[2],
            super::TranscriptRow::AssistantTextChunk { text, .. } if text.as_ref() == "Found race condition."
        ));
        match &multi_rows[3] {
            super::TranscriptRow::TurnStepsSummary {
                selector_id,
                step_count,
                edit_count,
                edited_files,
                running,
                running_activity,
                ..
            } => {
                assert_eq!(selector_id.as_ref(), "u2:1");
                assert_eq!(*step_count, 2);
                assert_eq!(*edit_count, 1);
                assert_eq!(edited_files.len(), 1);
                assert_eq!(edited_files[0].as_ref(), "lib.rs");
                assert!(*running);
                assert_eq!(
                    running_activity.as_ref().map(|s| s.as_ref()),
                    Some("Edit lib.rs")
                );
            }
            other => panic!("expected second group summary, got {other:?}"),
        }
    }

    #[test]
    fn running_activity_throttle_coalesces_rapid_changes_and_sticky_holds_gaps() {
        use crate::agent::protocol::{AssistantBlock, ToolCallStatus, TranscriptItem};
        use gpui::SharedString;
        use rust_i18n::t;
        use serde_json::json;
        use std::collections::{HashMap, HashSet};
        use std::time::{Duration, Instant};

        let t0 = Instant::now();
        let mut state = super::ThrottledActivityState::new(SharedString::from("Edit auth.rs"), t0);
        assert_eq!(state.displayed.as_ref(), "Edit auth.rs");

        // Gap (`None`) sticky-holds previous displayed activity.
        assert_eq!(state.update(None, t0 + Duration::from_millis(50)), None);
        assert_eq!(state.displayed.as_ref(), "Edit auth.rs");

        // Rapid updates within 500ms keep initial displayed text and coalesce to latest pending.
        let delay1 = state.update(
            Some(SharedString::from("Read lib.rs")),
            t0 + Duration::from_millis(100),
        );
        assert_eq!(delay1, Some(Duration::from_millis(400)));
        assert_eq!(state.displayed.as_ref(), "Edit auth.rs");

        let delay2 = state.update(
            Some(SharedString::from("Bash cargo test")),
            t0 + Duration::from_millis(250),
        );
        assert_eq!(delay2, Some(Duration::from_millis(250)));
        assert_eq!(state.displayed.as_ref(), "Edit auth.rs");

        // Not ready yet at 400ms.
        let (changed_early, remaining) = state.flush_if_ready(t0 + Duration::from_millis(400));
        assert!(!changed_early);
        assert_eq!(remaining, Some(Duration::from_millis(100)));
        assert_eq!(state.displayed.as_ref(), "Edit auth.rs");

        // Ready at 500ms: promotes latest pending activity.
        let (changed_ready, remaining_done) = state.flush_if_ready(t0 + Duration::from_millis(500));
        assert!(changed_ready);
        assert_eq!(remaining_done, None);
        assert_eq!(state.displayed.as_ref(), "Bash cargo test");

        // Streaming thinking step emits stable localized label without per-token preview text,
        // and completed tool without next step emits `None` so throttle layer sticky-holds.
        let thinking_items = vec![
            TranscriptItem::User {
                id: "u1".into(),
                text: "go".into(),
                timestamp_ms: None,
            },
            TranscriptItem::Assistant {
                id: "a1".into(),
                blocks: vec![
                    AssistantBlock::ToolCall {
                        id: "tc1".into(),
                        name: "read".into(),
                        arguments: json!({ "path": "src/lib.rs" }),
                        arguments_raw: String::new(),
                        status: ToolCallStatus::Completed,
                        partial_output: None,
                        output: Some("ok".into()),
                        is_error: false,
                        duration_ms: Some(4),
                        repo_paths: vec!["src/lib.rs".into()],
                    },
                    AssistantBlock::Thinking {
                        thinking: "First token of thought that keeps changing".into(),
                        redacted: false,
                    },
                ],
                model: None,
                provider: None,
                usage: None,
                stop_reason: None,
                error_message: None,
                streaming: true,
                timestamp_ms: None,
                duration_ms: None,
            },
        ];
        let rows = super::build_turn_rows(
            &thinking_items,
            0..thinking_items.len(),
            &SharedString::from("u1:0"),
            &SharedString::from("u1"),
            true,
            true,
            &HashSet::new(),
            &HashMap::new(),
        );
        match &rows[1] {
            super::TranscriptRow::TurnStepsSummary {
                running,
                running_activity,
                ..
            } => {
                assert!(*running);
                assert_eq!(
                    running_activity.as_ref().map(|s| s.as_ref()),
                    Some(t!("agent.thinking_streaming").as_ref())
                );
            }
            other => panic!("expected TurnStepsSummary, got {other:?}"),
        }
    }

    #[test]
    fn derived_font_sizes_stay_below_or_equal_to_body_across_global_bounds() {
        use gpui::px;

        assert_eq!(super::derived_code_size(px(13.)), px(12.));
        assert_eq!(super::derived_meta_size(px(13.)), px(12.));
        assert_eq!(super::derived_micro_size(px(13.)), px(11.5));

        for size in [10.0_f32, 10.5, 11.0, 12.0, 13.0, 18.0, 32.0] {
            let body = px(size);
            let code = super::derived_code_size(body);
            let meta = super::derived_meta_size(body);
            let micro = super::derived_micro_size(body);
            assert!(code <= body, "code={code:?} exceeded body={body:?}");
            assert!(meta <= body, "meta={meta:?} exceeded body={body:?}");
            assert!(micro <= body, "micro={micro:?} exceeded body={body:?}");
        }

        assert!(super::derived_code_size(px(32.)) > super::derived_code_size(px(13.)));
        assert!(super::derived_meta_size(px(13.)) > super::derived_meta_size(px(10.)));
        assert!(super::derived_micro_size(px(13.)) > super::derived_micro_size(px(10.)));
    }

    #[test]
    fn collapse_single_line_and_normalize_preview_lines_handle_newlines_and_utf8() {
        assert_eq!(
            super::collapse_single_line("  Graph\r\n\tExplorer  \n  子智能体  "),
            "Graph Explorer 子智能体"
        );
        assert_eq!(super::collapse_single_line("\n\r\t  "), "");

        let multiline = "\n  Message Type: MESSAGE\r\n\n  Sender: /root/graph  \n  Payload: 完成检查  \n  Extra line\n";
        assert_eq!(
            super::normalize_preview_lines(multiline, 2),
            "Message Type: MESSAGE\nSender: /root/graph…"
        );
        assert_eq!(
            super::normalize_preview_lines("单行标题\n\n第二行", 2),
            "单行标题\n第二行"
        );
        assert_eq!(super::normalize_preview_lines("   \n\t\r\n  ", 2), "");
        assert_eq!(super::normalize_preview_lines("a\nb\nc", 0), "");
    }

    #[test]
    fn build_turn_rows_folds_subagents_and_subagent_session_messages_without_splitting_turns() {
        use crate::agent::protocol::{
            AssistantBlock, SubagentState, ToolCallStatus, TranscriptItem,
        };
        use gpui::SharedString;
        use serde_json::json;
        use std::collections::{HashMap, HashSet};

        let items = vec![
            TranscriptItem::User {
                id: "u1".into(),
                text: "Analyze repo".into(),
                timestamp_ms: None,
            },
            TranscriptItem::Assistant {
                id: "a1".into(),
                blocks: vec![
                    AssistantBlock::Thinking {
                        thinking: "Delegating graph analysis".into(),
                        redacted: false,
                    },
                    AssistantBlock::ToolCall {
                        id: "tc1".into(),
                        name: "spawn_agent".into(),
                        arguments: json!({}),
                        arguments_raw: String::new(),
                        status: ToolCallStatus::Completed,
                        partial_output: None,
                        output: Some("spawned".into()),
                        is_error: false,
                        duration_ms: Some(12),
                        repo_paths: Vec::new(),
                    },
                    AssistantBlock::Subagent {
                        session_id: "sub-graph".into(),
                        title: "Graph\nExplorer".into(),
                        description: Some("Code graph".into()),
                        state: SubagentState::Running,
                        can_cancel: true,
                        latest_activity: Some("Scan\nfiles".into()),
                    },
                    AssistantBlock::SessionMessage {
                        message_id: "sm-1".into(),
                        sender_session_id: Some("sub-graph".into()),
                        recipient_session_id: Some("root-1".into()),
                        incoming: true,
                        from_parent: false,
                        peer_title: Some("Graph Explorer".into()),
                        text: "Line 1\nLine 2\nLine 3".into(),
                    },
                    AssistantBlock::Text {
                        text: "Final summary.".into(),
                    },
                ],
                model: None,
                provider: None,
                usage: None,
                stop_reason: None,
                error_message: None,
                streaming: false,
                timestamp_ms: None,
                duration_ms: None,
            },
            // Late non-from_parent SessionMessage must NOT split the turn!
            TranscriptItem::SessionMessage {
                id: "sm-item".into(),
                message_id: "sm-2".into(),
                sender_session_id: Some("sub-graph".into()),
                recipient_session_id: Some("root-1".into()),
                incoming: true,
                from_parent: false,
                peer_title: Some("Graph Explorer".into()),
                text: "Follow-up from subagent".into(),
                timestamp_ms: None,
            },
            // Parent prompt inside subagent view DOES start a new turn.
            TranscriptItem::SessionMessage {
                id: "sm-parent".into(),
                message_id: "sm-p1".into(),
                sender_session_id: Some("root-1".into()),
                recipient_session_id: Some("sub-graph".into()),
                incoming: true,
                from_parent: true,
                peer_title: Some("Root".into()),
                text: "Focus on graph".into(),
                timestamp_ms: None,
            },
        ];

        let turns = super::partition_turns(&items);
        assert_eq!(
            turns.len(),
            2,
            "only from_parent SessionMessage splits turn"
        );
        assert_eq!(turns[0].2, 0..3);
        assert_eq!(turns[1].2, 3..4);

        let rows = super::build_turn_rows(
            &items,
            0..3,
            &SharedString::from("u1:0"),
            &SharedString::from("u1"),
            false,
            false,
            &HashSet::new(),
            &HashMap::new(),
        );
        assert_eq!(rows.len(), 5);
        match &rows[1] {
            super::TranscriptRow::TurnStepsSummary {
                step_count,
                thinking_count,
                tool_count,
                subagent_count,
                running,
                running_activity,
                ..
            } => {
                assert_eq!(*step_count, 4);
                assert_eq!(*thinking_count, 1);
                assert_eq!(*tool_count, 1);
                assert_eq!(*subagent_count, 2);
                assert!(*running, "active subagent marks group running");
                assert_eq!(
                    running_activity.as_deref(),
                    Some("Graph Explorer: Scan files")
                );
            }
            other => panic!("expected TurnStepsSummary before final text, got {other:?}"),
        }
        assert!(matches!(
            &rows[2],
            super::TranscriptRow::AssistantTextChunk { text, .. } if text.as_ref() == "Final summary."
        ));
        assert!(matches!(
            &rows[3],
            super::TranscriptRow::SessionMessage {
                from_parent: false,
                ..
            }
        ));
        assert!(matches!(
            &rows[4],
            super::TranscriptRow::TurnFooter {
                copy_item_idx: Some(1),
                ..
            }
        ));

        // Subagent with error increments error_count on TurnStepsSummary.
        let err_items = vec![
            TranscriptItem::User {
                id: "u-err".into(),
                text: "Run".into(),
                timestamp_ms: None,
            },
            TranscriptItem::Assistant {
                id: "a-err".into(),
                blocks: vec![
                    AssistantBlock::Thinking {
                        thinking: "Checking".into(),
                        redacted: false,
                    },
                    AssistantBlock::Subagent {
                        session_id: "sub-fail".into(),
                        title: "Worker".into(),
                        description: None,
                        state: SubagentState::Idle {
                            stop_reason: Some("error".into()),
                            error_message: Some("boom".into()),
                        },
                        can_cancel: false,
                        latest_activity: None,
                    },
                ],
                model: None,
                provider: None,
                usage: None,
                stop_reason: None,
                error_message: None,
                streaming: false,
                timestamp_ms: None,
                duration_ms: None,
            },
        ];
        let err_rows = super::build_turn_rows(
            &err_items,
            0..err_items.len(),
            &SharedString::from("u-err:0"),
            &SharedString::from("u-err"),
            true,
            false,
            &HashSet::new(),
            &HashMap::new(),
        );
        match &err_rows[1] {
            super::TranscriptRow::TurnStepsSummary {
                subagent_count,
                error_count,
                running,
                ..
            } => {
                assert_eq!(*subagent_count, 1);
                assert_eq!(*error_count, 1);
                assert!(!*running);
            }
            other => panic!("expected TurnStepsSummary, got {other:?}"),
        }

        // Expanded group reveals SubagentCard and SessionMessage rows in order.
        let mut expanded_groups = HashSet::new();
        if let super::TranscriptRow::TurnStepsSummary { group_key, .. } = &rows[1] {
            expanded_groups.insert(group_key.clone());
        }
        let expanded_rows = super::build_turn_rows(
            &items,
            0..3,
            &SharedString::from("u1:0"),
            &SharedString::from("u1"),
            false,
            false,
            &expanded_groups,
            &HashMap::new(),
        );
        assert!(matches!(
            &expanded_rows[4],
            super::TranscriptRow::SubagentCard { session_id, .. } if session_id.as_ref() == "sub-graph"
        ));
        assert!(matches!(
            &expanded_rows[5],
            super::TranscriptRow::SessionMessage {
                message_id,
                from_parent: false,
                peer_title,
                ..
            } if message_id.as_ref() == "sm-1" && peer_title.as_deref() == Some("Graph Explorer")
        ));
    }

    #[test]
    fn format_turn_duration_covers_ms_seconds_minutes_and_hours() {
        assert_eq!(super::format_turn_duration(0), "0ms");
        assert_eq!(super::format_turn_duration(842), "842ms");
        assert_eq!(super::format_turn_duration(1_000), "1.0s");
        assert_eq!(super::format_turn_duration(4_250), "4.2s");
        assert_eq!(super::format_turn_duration(60_000), "1m");
        assert_eq!(super::format_turn_duration(72_000), "1m 12s");
        assert_eq!(super::format_turn_duration(3_600_000), "1h");
        assert_eq!(super::format_turn_duration(3_720_000), "1h 2m");
    }

    #[test]
    fn build_turn_rows_emits_unified_turn_footer_for_settled_turns() {
        use crate::agent::protocol::{AssistantBlock, ToolCallStatus, TranscriptItem};
        use gpui::SharedString;
        use serde_json::json;
        use std::collections::{HashMap, HashSet};

        let make_user = |id: &str, ts: Option<u64>| TranscriptItem::User {
            id: id.into(),
            text: "go".into(),
            timestamp_ms: ts,
        };

        // Text + duration -> footer has both duration and copy target.
        let text_items = vec![
            make_user("u1", Some(1_000)),
            TranscriptItem::Assistant {
                id: "a1".into(),
                blocks: vec![AssistantBlock::Text {
                    text: "All done.".into(),
                }],
                model: None,
                provider: None,
                usage: None,
                stop_reason: Some("end_turn".into()),
                error_message: None,
                streaming: false,
                timestamp_ms: Some(5_200),
                duration_ms: Some(4_200),
            },
        ];
        let text_rows = super::build_turn_rows(
            &text_items,
            0..2,
            &SharedString::from("u1:0"),
            &SharedString::from("u1"),
            true,
            false,
            &HashSet::new(),
            &HashMap::new(),
        );
        assert!(matches!(
            &text_rows[0],
            super::TranscriptRow::User {
                timestamp_ms: Some(1_000),
                ..
            }
        ));
        assert!(matches!(
            text_rows.last(),
            Some(super::TranscriptRow::TurnFooter {
                duration_ms: Some(4_200),
                copy_item_idx: Some(1),
                ..
            })
        ));

        // Tool-only + duration -> footer shows duration, omits copy.
        let tool_items = vec![
            make_user("u2", None),
            TranscriptItem::Assistant {
                id: "a2".into(),
                blocks: vec![AssistantBlock::ToolCall {
                    id: "tc1".into(),
                    name: "read".into(),
                    arguments: json!({}),
                    arguments_raw: String::new(),
                    status: ToolCallStatus::Completed,
                    partial_output: None,
                    output: Some("ok".into()),
                    is_error: false,
                    duration_ms: Some(15),
                    repo_paths: Vec::new(),
                }],
                model: None,
                provider: None,
                usage: None,
                stop_reason: Some("end_turn".into()),
                error_message: None,
                streaming: false,
                timestamp_ms: None,
                duration_ms: Some(900),
            },
        ];
        let tool_rows = super::build_turn_rows(
            &tool_items,
            0..2,
            &SharedString::from("u2:0"),
            &SharedString::from("u2"),
            true,
            false,
            &HashSet::new(),
            &HashMap::new(),
        );
        assert!(matches!(
            tool_rows.last(),
            Some(super::TranscriptRow::TurnFooter {
                duration_ms: Some(900),
                copy_item_idx: None,
                copy_fallback_text: None,
                ..
            })
        ));

        // Error + duration -> footer shows duration, omits copy.
        let err_items = vec![
            make_user("u3", None),
            TranscriptItem::Assistant {
                id: "a3".into(),
                blocks: vec![],
                model: None,
                provider: None,
                usage: None,
                stop_reason: Some("error".into()),
                error_message: Some("boom".into()),
                streaming: false,
                timestamp_ms: None,
                duration_ms: Some(300),
            },
        ];
        let err_rows = super::build_turn_rows(
            &err_items,
            0..2,
            &SharedString::from("u3:0"),
            &SharedString::from("u3"),
            true,
            false,
            &HashSet::new(),
            &HashMap::new(),
        );
        assert!(matches!(
            err_rows.last(),
            Some(super::TranscriptRow::TurnFooter {
                duration_ms: Some(300),
                copy_item_idx: None,
                ..
            })
        ));

        // Streaming turn -> no footer yet.
        let streaming_items = vec![
            make_user("u4", Some(1_000)),
            TranscriptItem::Assistant {
                id: "a4".into(),
                blocks: vec![AssistantBlock::Text {
                    text: "Working...".into(),
                }],
                model: None,
                provider: None,
                usage: None,
                stop_reason: None,
                error_message: None,
                streaming: true,
                timestamp_ms: None,
                duration_ms: None,
            },
        ];
        let streaming_rows = super::build_turn_rows(
            &streaming_items,
            0..2,
            &SharedString::from("u4:0"),
            &SharedString::from("u4"),
            true,
            true,
            &HashSet::new(),
            &HashMap::new(),
        );
        assert!(
            !streaming_rows
                .iter()
                .any(|row| matches!(row, super::TranscriptRow::TurnFooter { .. }))
        );
    }

    #[test]
    fn step_group_frame_and_spacing_track_expanded_step_boundaries() {
        use crate::agent::protocol::{
            AssistantBlock, SubagentState, ToolCallStatus, TranscriptItem,
        };
        use gpui::{SharedString, px};
        use serde_json::json;
        use std::collections::{HashMap, HashSet};

        let items = vec![
            TranscriptItem::User {
                id: "u1".into(),
                text: "run".into(),
                timestamp_ms: None,
            },
            TranscriptItem::Assistant {
                id: "a1".into(),
                blocks: vec![
                    AssistantBlock::Thinking {
                        thinking: "plan".into(),
                        redacted: false,
                    },
                    AssistantBlock::ToolCall {
                        id: "tc1".into(),
                        name: "bash".into(),
                        arguments: json!({"command": "echo hi"}),
                        arguments_raw: String::new(),
                        partial_output: None,
                        output: Some("hi".into()),
                        is_error: false,
                        status: ToolCallStatus::Completed,
                        duration_ms: Some(12),
                        repo_paths: vec![],
                    },
                    AssistantBlock::Subagent {
                        session_id: "sub-1".into(),
                        title: "Refinement".into(),
                        description: Some("check".into()),
                        state: SubagentState::Running,
                        can_cancel: true,
                        latest_activity: Some("building".into()),
                    },
                    AssistantBlock::Text {
                        text: "Done.".into(),
                    },
                ],
                model: None,
                provider: None,
                usage: None,
                stop_reason: Some("end_turn".into()),
                error_message: None,
                streaming: false,
                timestamp_ms: None,
                duration_ms: Some(500),
            },
        ];

        // Collapsed summary emits no frame.
        let collapsed = super::build_turn_rows(
            &items,
            0..2,
            &SharedString::from("u1:0"),
            &SharedString::from("u1"),
            true,
            false,
            &HashSet::new(),
            &HashMap::new(),
        );
        assert!(super::step_group_frame_for_row(&collapsed, 1).is_none());

        // Single standalone step emits no frame.
        let single_items = vec![
            TranscriptItem::User {
                id: "u-single".into(),
                text: "hi".into(),
                timestamp_ms: None,
            },
            TranscriptItem::Assistant {
                id: "a-single".into(),
                blocks: vec![AssistantBlock::ToolCall {
                    id: "tc-only".into(),
                    name: "bash".into(),
                    arguments: json!({"command": "ls"}),
                    arguments_raw: String::new(),
                    partial_output: None,
                    output: None,
                    is_error: false,
                    status: ToolCallStatus::Completed,
                    duration_ms: None,
                    repo_paths: vec![],
                }],
                model: None,
                provider: None,
                usage: None,
                stop_reason: None,
                error_message: None,
                streaming: false,
                timestamp_ms: None,
                duration_ms: None,
            },
        ];
        let single_rows = super::build_turn_rows(
            &single_items,
            0..2,
            &SharedString::from("u-single:0"),
            &SharedString::from("u-single"),
            true,
            false,
            &HashSet::new(),
            &HashMap::new(),
        );
        assert!(super::step_group_frame_for_row(&single_rows, 1).is_none());

        // Expanded group assigns Header, Child, Child, LastChild with running flag propagated.
        let mut expanded_groups = HashSet::new();
        let group_key = match &collapsed[1] {
            super::TranscriptRow::TurnStepsSummary { group_key, .. } => group_key.clone(),
            other => panic!("expected TurnStepsSummary, got {other:?}"),
        };
        expanded_groups.insert(group_key.clone());

        let expanded = super::build_turn_rows(
            &items,
            0..2,
            &SharedString::from("u1:0"),
            &SharedString::from("u1"),
            true,
            false,
            &expanded_groups,
            &HashMap::new(),
        );
        assert!(super::step_group_frame_for_row(&expanded, 0).is_none());

        let f_hdr = super::step_group_frame_for_row(&expanded, 1).expect("header frame");
        assert_eq!(f_hdr.role, super::StepGroupFrameRole::Header);
        assert_eq!(f_hdr.group_key, group_key);
        assert_eq!(f_hdr.child_index, None);
        assert!(f_hdr.running);
        assert!(!f_hdr.has_error);

        let f_c0 = super::step_group_frame_for_row(&expanded, 2).expect("child 0 frame");
        assert_eq!(f_c0.role, super::StepGroupFrameRole::Child);
        assert_eq!(f_c0.child_index, Some(0));
        assert!(f_c0.running);

        let f_c1 = super::step_group_frame_for_row(&expanded, 3).expect("child 1 frame");
        assert_eq!(f_c1.role, super::StepGroupFrameRole::Child);
        assert_eq!(f_c1.child_index, Some(1));

        let f_last = super::step_group_frame_for_row(&expanded, 4).expect("last child frame");
        assert_eq!(f_last.role, super::StepGroupFrameRole::LastChild);
        assert_eq!(f_last.child_index, Some(2));
        assert!(f_last.running);
        assert!(!f_last.has_error);

        assert!(super::step_group_frame_for_row(&expanded, 5).is_none());

        // Zero vertical gap stitches box slices seamlessly; opens back up after LastChild.
        let len = expanded.len();
        assert_eq!(
            super::compute_row_bottom_pad(1, len, &expanded[1], expanded.get(2), Some(f_hdr.role)),
            px(0.)
        );
        assert_eq!(
            super::compute_row_bottom_pad(2, len, &expanded[2], expanded.get(3), Some(f_c0.role)),
            px(0.)
        );
        assert_eq!(
            super::compute_row_bottom_pad(3, len, &expanded[3], expanded.get(4), Some(f_c1.role)),
            px(0.)
        );
        assert_eq!(
            super::compute_row_bottom_pad(4, len, &expanded[4], expanded.get(5), Some(f_last.role)),
            px(12.)
        );

        // LastChild immediately followed by TurnFooter tightens to 4px.
        let footer = super::TranscriptRow::TurnFooter {
            turn_key: "u1:0".into(),
            selector_id: "u1".into(),
            item_idx: 1,
            duration_ms: Some(100),
            copy_item_idx: None,
            copy_fallback_text: None,
        };
        assert_eq!(
            super::compute_row_bottom_pad(4, 6, &expanded[4], Some(&footer), Some(f_last.role)),
            px(4.)
        );
    }
}

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    ops::Range,
    rc::Rc,
    sync::Arc,
};

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Placement, Sizable as _, Size, StyledExt, Theme, h_flex,
    spinner::Spinner,
    text::{CodeLanguages, MarkdownExtensions, TextView, TextViewState},
    v_flex,
};
use gpui_kit_assets::IconName;
use rust_i18n::t;
use serde_json::Value;

use crate::{
    agent::protocol::{AssistantBlock, ForkMessage, ToolCallStatus, TranscriptItem},
    docs::{
        DocumentMarkdownStyle, document_markdown_style, hover_markdown_extensions,
        link_preview::{LinkPreviewSource, resolve_agent_destination},
        online_images::{DisplayedImages, DocumentImages, is_data_url},
    },
    language::resources::LanguageResources,
    lsp::fenced_markdown,
    repository::Repository,
    workspace::{
        Palette, Workspace, compact_icon_button, file_name, icon, pane_scrollbar, toast,
        ui_code_font,
    },
};

use super::attach_agent_path_hover;

pub(super) const TRANSCRIPT_OVERDRAW: Pixels = px(240.);
pub(super) const MAX_TEXT_VIEW_CACHE: usize = 160;
pub(super) const LARGE_MARKDOWN_SPLIT_THRESHOLD: usize = 4_096;
pub(super) const LARGE_MARKDOWN_CHUNK_TARGET: usize = 3_072;
pub(super) const MAX_INLINE_OUTPUT_BYTES: usize = 16 * 1024;
pub(super) const MAX_INLINE_OUTPUT_LINES: usize = 240;
pub(super) const MAX_INLINE_ARGS_BYTES: usize = 8 * 1024;
pub(super) const MAX_INLINE_ARGS_LINES: usize = 160;
pub(super) const MAX_INLINE_THINKING_BYTES: usize = 16 * 1024;
pub(super) const MAX_INLINE_THINKING_LINES: usize = 240;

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
    },
    TurnStepsSummary {
        turn_key: SharedString,
        selector_id: SharedString,
        step_count: usize,
        thinking_count: usize,
        tool_count: usize,
        error_count: usize,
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
    WaitingIndicator,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::workspace) struct ToolExpandedContent {
    pub(super) edit_diff: Option<(SharedString, SharedString)>,
    pub(super) args_pretty: Option<SharedString>,
    pub(super) output: Option<SharedString>,
    pub(super) is_error: bool,
}

struct CachedTextView {
    state: Entity<TextViewState>,
    extensions: MarkdownExtensions,
    has_rich_extensions: bool,
    text: SharedString,
    last_used: u64,
}

#[derive(Clone, PartialEq, Eq)]
struct StyleCacheKey {
    is_dark: bool,
    body_size_bits: u32,
    code_font: SharedString,
    soft_bg: Hsla,
    fg: Hsla,
    highlight_ptr: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TurnEntry {
    turn_key: SharedString,
    selector_id: SharedString,
    item_range: Range<usize>,
    row_range: Range<usize>,
    collapsed: bool,
}

/// Isolated, virtualized transcript view rendered via `gpui::list(ListState)`.
///
/// Never reads `Workspace` during `render()`, so scrolling, streaming tail
/// updates, and tool/thinking toggles repaint only this view without
/// triggering `Workspace::render()`, and typing in the composer/editor skips
/// re-rendering this view via `.cached(...)`.
pub(in crate::workspace) struct AgentTranscriptView {
    workspace: WeakEntity<Workspace>,
    list_state: ListState,
    rows: Vec<TranscriptRow>,
    item_row_ranges: Vec<Range<usize>>,
    turns: Vec<TurnEntry>,
    has_waiting_indicator: bool,
    active_streaming: bool,
    tail_has_visible_assistant: bool,
    editing_from_item: Option<usize>,
    can_fork: bool,
    fork_entry_ids: HashMap<usize, SharedString>,
    expanded_turns: HashSet<SharedString>,
    expanded_thinking: HashSet<SharedString>,
    expanded_tools: HashSet<SharedString>,
    expanded_tool_cache: HashMap<SharedString, ToolExpandedContent>,
    text_view_cache: HashMap<SharedString, CachedTextView>,
    lru_clock: u64,
    code_languages: Option<CodeLanguages>,
    repository: Option<Arc<Repository>>,
    displayed_images: Entity<DisplayedImages>,
    image_thumbnails: Entity<ImageThumbnails>,
    cached_md_style: Option<(StyleCacheKey, DocumentMarkdownStyle)>,
    last_viewport_width: Rc<Cell<Option<Pixels>>>,
    _theme_subscription: Subscription,
    _image_subscription: Subscription,
    #[cfg(test)]
    pub(crate) render_count: Cell<usize>,
    #[cfg(test)]
    pub(crate) last_frame_rendered_rows: Cell<usize>,
}

impl AgentTranscriptView {
    pub(in crate::workspace) fn new(
        workspace: WeakEntity<Workspace>,
        list_state: ListState,
        cx: &mut Context<Self>,
    ) -> Self {
        list_state.set_follow_mode(FollowMode::Tail);
        list_state.set_pixel_aligned_scroll(true);
        let theme_subscription = cx.observe_global::<Theme>(|this, cx| {
            this.cached_md_style = None;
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
            item_row_ranges: Vec::new(),
            turns: Vec::new(),
            has_waiting_indicator: false,
            active_streaming: false,
            tail_has_visible_assistant: false,
            editing_from_item: None,
            can_fork: false,
            fork_entry_ids: HashMap::new(),
            expanded_turns: HashSet::new(),
            expanded_thinking: HashSet::new(),
            expanded_tools: HashSet::new(),
            expanded_tool_cache: HashMap::new(),
            text_view_cache: HashMap::new(),
            lru_clock: 0,
            code_languages: LanguageResources::installed().code_languages(),
            repository: None,
            displayed_images,
            image_thumbnails,
            cached_md_style: None,
            last_viewport_width: Rc::new(Cell::new(None)),
            _theme_subscription: theme_subscription,
            _image_subscription,
            #[cfg(test)]
            render_count: Cell::new(0),
            #[cfg(test)]
            last_frame_rendered_rows: Cell::new(0),
        }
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
            cx.notify();
        }
    }

    pub(in crate::workspace) fn set_streaming(&mut self, streaming: bool, cx: &mut Context<Self>) {
        let should_wait = streaming && !self.tail_has_visible_assistant;
        let waiting_changed = self.reconcile_waiting_indicator(should_wait);
        if self.active_streaming != streaming || waiting_changed {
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
        self.item_row_ranges.clear();
        self.item_row_ranges.resize(items.len(), 0..0);
        self.turns.clear();
        self.expanded_turns.clear();
        self.expanded_thinking.clear();
        self.expanded_tools.clear();
        self.expanded_tool_cache.clear();
        self.text_view_cache.clear();
        self.has_waiting_indicator = false;
        self.editing_from_item = None;
        self.tail_has_visible_assistant = last_item_has_visible_assistant(items);

        let turn_ranges = partition_turns(items);
        let turn_count = turn_ranges.len();
        for (turn_idx, (turn_key, selector_id, item_range)) in turn_ranges.into_iter().enumerate() {
            let is_last_turn = turn_idx + 1 == turn_count;
            let built = build_turn_rows(
                items,
                item_range.clone(),
                &turn_key,
                &selector_id,
                is_last_turn,
                self.active_streaming,
                &self.expanded_turns,
                &self.fork_entry_ids,
                self.rows.len(),
                &mut self.item_row_ranges,
            );
            let row_start = self.rows.len();
            self.rows.extend(built.rows);
            let row_end = self.rows.len();
            self.turns.push(TurnEntry {
                turn_key,
                selector_id,
                item_range,
                row_range: row_start..row_end,
                collapsed: built.collapsed,
            });
        }

        if should_show_waiting_indicator(self.active_streaming, items) {
            self.rows.push(TranscriptRow::WaitingIndicator);
            self.has_waiting_indicator = true;
        }

        let hints: Vec<Pixels> = self
            .rows
            .iter()
            .map(|row| estimate_row_height(row, false))
            .collect();
        self.list_state.reset(0);
        self.list_state.splice_with_height_hints(0..0, hints);
        self.list_state.set_follow_mode(FollowMode::Tail);
        self.list_state.scroll_to_end();
        cx.notify();
    }

    pub(in crate::workspace) fn on_turn_settled(
        &mut self,
        items: &[TranscriptItem],
        aborted: bool,
        cx: &mut Context<Self>,
    ) {
        self.active_streaming = false;
        self.tail_has_visible_assistant = last_item_has_visible_assistant(items);
        self.reconcile_waiting_indicator(false);
        if let Some(last_turn) = self.turns.last() {
            let turn_idx = self.turns.len() - 1;
            if aborted {
                self.expanded_turns.insert(last_turn.turn_key.clone());
            }
            self.rebuild_turn(turn_idx, items, cx);
        } else {
            cx.notify();
        }
    }

    pub(in crate::workspace) fn sync_item_at(
        &mut self,
        items: &[TranscriptItem],
        item_idx: usize,
        cx: &mut Context<Self>,
    ) {
        if item_idx > self.item_row_ranges.len() || item_idx >= items.len() {
            return;
        }

        let item = &items[item_idx];
        self.refresh_expanded_tools_for_item(item);

        if item_idx == self.item_row_ranges.len() {
            if matches!(item, TranscriptItem::User { .. }) || self.turns.is_empty() {
                let (turn_key, selector_id) = turn_identity(item_idx, item);
                let mut new_rows = Vec::new();
                build_rows_for_item(
                    item_idx,
                    item,
                    self.fork_entry_ids.get(&item_idx).cloned(),
                    &mut new_rows,
                );
                let insert_at = self.content_row_end();
                let new_len = new_rows.len();
                let hints: Vec<Pixels> = new_rows
                    .iter()
                    .map(|row| self.estimate_current_row_height(row))
                    .collect();
                self.rows.splice(insert_at..insert_at, new_rows);
                self.item_row_ranges.push(insert_at..insert_at + new_len);
                self.turns.push(TurnEntry {
                    turn_key,
                    selector_id,
                    item_range: item_idx..item_idx + 1,
                    row_range: insert_at..insert_at + new_len,
                    collapsed: false,
                });
                self.list_state
                    .splice_with_height_hints(insert_at..insert_at, hints);
                if insert_at > 0 && new_len > 0 && !self.has_waiting_indicator {
                    self.list_state.remeasure_items(insert_at - 1..insert_at);
                }
                self.sync_waiting_indicator_for_items(items);
                cx.notify();
                return;
            }

            let last_turn_idx = self.turns.len() - 1;
            self.turns[last_turn_idx].item_range.end = item_idx + 1;
            self.item_row_ranges.push(0..0);

            if self.turns[last_turn_idx].collapsed {
                self.rebuild_turn(last_turn_idx, items, cx);
                self.sync_waiting_indicator_for_items(items);
                return;
            }

            let mut new_rows = Vec::new();
            build_rows_for_item(
                item_idx,
                item,
                self.fork_entry_ids.get(&item_idx).cloned(),
                &mut new_rows,
            );
            let insert_at = self.content_row_end();
            let new_len = new_rows.len();
            let hints: Vec<Pixels> = new_rows
                .iter()
                .map(|row| self.estimate_current_row_height(row))
                .collect();
            self.rows.splice(insert_at..insert_at, new_rows);
            self.item_row_ranges[item_idx] = insert_at..insert_at + new_len;
            self.turns[last_turn_idx].row_range.end += new_len;
            self.list_state
                .splice_with_height_hints(insert_at..insert_at, hints);
            if insert_at > 0 && new_len > 0 && !self.has_waiting_indicator {
                self.list_state.remeasure_items(insert_at - 1..insert_at);
            }
            self.sync_waiting_indicator_for_items(items);
            cx.notify();
            return;
        }

        let Some(turn_idx) = self
            .turns
            .iter()
            .position(|turn| turn.item_range.contains(&item_idx))
        else {
            return;
        };

        if self.turns[turn_idx].collapsed {
            self.rebuild_turn(turn_idx, items, cx);
            self.sync_waiting_indicator_for_items(items);
            return;
        }

        let mut new_rows = Vec::new();
        build_rows_for_item(
            item_idx,
            item,
            self.fork_entry_ids.get(&item_idx).cloned(),
            &mut new_rows,
        );

        let old_range = self.item_row_ranges[item_idx].clone();
        let old_len = old_range.len();
        let new_len = new_rows.len();

        if old_len == new_len {
            let mut changed_any = false;
            for (offset, new_row) in new_rows.into_iter().enumerate() {
                let row_idx = old_range.start + offset;
                if self.rows[row_idx] != new_row {
                    self.sync_cached_text_for_row(&new_row, cx);
                    self.rows[row_idx] = new_row;
                    self.list_state.remeasure_items(row_idx..row_idx + 1);
                    changed_any = true;
                }
            }
            let waiting_changed = self.sync_waiting_indicator_for_items(items);
            if changed_any || waiting_changed {
                cx.notify();
            }
            return;
        }

        let common_prefix = self.rows[old_range.clone()]
            .iter()
            .zip(new_rows.iter())
            .take_while(|(a, b)| a == b)
            .count();

        let splice_start = old_range.start + common_prefix;
        let splice_end = old_range.end;
        let tail_new: Vec<TranscriptRow> = new_rows.into_iter().skip(common_prefix).collect();
        for row in &tail_new {
            self.sync_cached_text_for_row(row, cx);
        }
        let hints: Vec<Pixels> = tail_new
            .iter()
            .map(|row| self.estimate_current_row_height(row))
            .collect();
        let inserted = tail_new.len();
        let removed = splice_end - splice_start;

        self.rows.splice(splice_start..splice_end, tail_new);
        let updated_end = old_range.start + new_len;
        self.item_row_ranges[item_idx].end = updated_end;

        let delta = inserted as isize - removed as isize;
        if delta != 0 {
            for range in &mut self.item_row_ranges[item_idx + 1..] {
                range.start = range.start.saturating_add_signed(delta);
                range.end = range.end.saturating_add_signed(delta);
            }
            self.turns[turn_idx].row_range.end = self.turns[turn_idx]
                .row_range
                .end
                .saturating_add_signed(delta);
            for turn in &mut self.turns[turn_idx + 1..] {
                turn.row_range.start = turn.row_range.start.saturating_add_signed(delta);
                turn.row_range.end = turn.row_range.end.saturating_add_signed(delta);
            }
        }

        self.list_state
            .splice_with_height_hints(splice_start..splice_end, hints);
        if old_len == 0 && new_len > 0 && splice_start > 0 {
            self.list_state
                .remeasure_items(splice_start - 1..splice_start);
        }
        self.sync_waiting_indicator_for_items(items);
        cx.notify();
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

    fn rebuild_turn(&mut self, turn_idx: usize, items: &[TranscriptItem], cx: &mut Context<Self>) {
        let Some(turn) = self.turns.get(turn_idx).cloned() else {
            return;
        };
        let is_last_turn = turn_idx + 1 == self.turns.len();
        let old_range = turn.row_range.clone();
        let built = build_turn_rows(
            items,
            turn.item_range.clone(),
            &turn.turn_key,
            &turn.selector_id,
            is_last_turn,
            self.active_streaming,
            &self.expanded_turns,
            &self.fork_entry_ids,
            old_range.start,
            &mut self.item_row_ranges,
        );
        for row in &built.rows {
            self.sync_cached_text_for_row(row, cx);
        }
        let new_len = built.rows.len();
        let old_len = old_range.len();
        let hints: Vec<Pixels> = built
            .rows
            .iter()
            .map(|row| self.estimate_current_row_height(row))
            .collect();

        self.rows.splice(old_range.clone(), built.rows);
        self.turns[turn_idx].row_range = old_range.start..old_range.start + new_len;
        self.turns[turn_idx].collapsed = built.collapsed;

        let delta = new_len as isize - old_len as isize;
        if delta != 0 {
            let next_item_start = turn.item_range.end;
            for range in &mut self.item_row_ranges[next_item_start..] {
                range.start = range.start.saturating_add_signed(delta);
                range.end = range.end.saturating_add_signed(delta);
            }
            for later_turn in &mut self.turns[turn_idx + 1..] {
                later_turn.row_range.start =
                    later_turn.row_range.start.saturating_add_signed(delta);
                later_turn.row_range.end = later_turn.row_range.end.saturating_add_signed(delta);
            }
        }

        self.list_state.splice_with_height_hints(old_range, hints);
        cx.notify();
    }

    fn toggle_turn_steps(&mut self, turn_key: SharedString, cx: &mut Context<Self>) {
        if !self.expanded_turns.remove(&turn_key) {
            self.expanded_turns.insert(turn_key.clone());
        }
        let Some(turn_idx) = self.turns.iter().position(|turn| turn.turn_key == turn_key) else {
            return;
        };
        let Ok(Some((item_range, turn_items))) = self.workspace.read_with(cx, |ws, _| {
            let range = self.turns[turn_idx].item_range.clone();
            ws.agent_panel
                .transcript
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
    }

    pub(in crate::workspace) fn set_last_error(
        &mut self,
        _error: Option<&str>,
        _cx: &mut Context<Self>,
    ) {
    }

    pub(in crate::workspace) fn scroll_to_bottom(&mut self, cx: &mut Context<Self>) {
        self.list_state.set_follow_mode(FollowMode::Tail);
        self.list_state.scroll_to_end();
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
    pub(crate) fn row_index_of_tool(&self, call_id: &str) -> Option<usize> {
        self.find_tool_row_index(call_id)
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
                let hint = estimate_row_height(&row, false);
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
            _ => false,
        };
        estimate_row_height(row, expanded)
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

    fn sync_cached_text_for_row(&mut self, row: &TranscriptRow, cx: &mut Context<Self>) {
        if let TranscriptRow::AssistantTextChunk {
            cache_key, text, ..
        } = row
            && let Some(entry) = self.text_view_cache.get_mut(cache_key)
            && entry.text.as_ref() != text.as_ref()
        {
            entry.text = text.clone();
            let text_clone = text.clone();
            entry.state.update(cx, |state, cx| {
                state.set_text(text_clone.as_ref(), cx);
            });
        }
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

        if let Some(entry) = self.text_view_cache.get_mut(cache_key) {
            entry.last_used = clock;
            if !streaming && !entry.has_rich_extensions {
                let mut next_extensions = MarkdownExtensions::default();
                let next_state = cx.new(|cx| {
                    next_extensions = hover_markdown_extensions(text.as_ref(), cx.weak_entity());
                    TextViewState::markdown_with_extensions(
                        text.as_ref(),
                        next_extensions.clone(),
                        cx,
                    )
                });
                entry.state = next_state;
                entry.extensions = next_extensions;
                entry.has_rich_extensions = true;
                entry.text = text.clone();
            } else if entry.text.as_ref() != text.as_ref() {
                entry.text = text.clone();
                let next_text = text.clone();
                entry.state.update(cx, |state, cx| {
                    state.set_text(next_text.as_ref(), cx);
                });
            }
            return (entry.state.clone(), entry.extensions.clone());
        }

        let mut extensions = MarkdownExtensions::default();
        let state = cx.new(|cx| {
            if !streaming {
                extensions = hover_markdown_extensions(text.as_ref(), cx.weak_entity());
            }
            TextViewState::markdown_with_extensions(text.as_ref(), extensions.clone(), cx)
        });
        self.text_view_cache.insert(
            cache_key.clone(),
            CachedTextView {
                state: state.clone(),
                extensions: extensions.clone(),
                has_rich_extensions: !streaming,
                text: text.clone(),
                last_used: clock,
            },
        );
        self.evict_lru_text_view(cache_key);
        (state, extensions)
    }

    fn get_or_create_static_text_view(
        &mut self,
        cache_key: &SharedString,
        markdown: &str,
        cx: &mut Context<Self>,
    ) -> Entity<TextViewState> {
        self.lru_clock += 1;
        let clock = self.lru_clock;

        if let Some(entry) = self.text_view_cache.get_mut(cache_key) {
            entry.last_used = clock;
            if entry.text.as_ref() != markdown {
                let next_text: SharedString = markdown.to_owned().into();
                entry.text = next_text;
                entry.state.update(cx, |state, cx| {
                    state.set_text(markdown, cx);
                });
            }
            return entry.state.clone();
        }

        let state = cx.new(|cx| TextViewState::markdown(markdown, cx));
        self.text_view_cache.insert(
            cache_key.clone(),
            CachedTextView {
                state: state.clone(),
                extensions: MarkdownExtensions::default(),
                has_rich_extensions: false,
                text: SharedString::from(markdown.to_owned()),
                last_used: clock,
            },
        );
        self.evict_lru_text_view(cache_key);
        state
    }

    fn evict_lru_text_view(&mut self, keep: &SharedString) {
        if self.text_view_cache.len() > MAX_TEXT_VIEW_CACHE
            && let Some(evict_key) = self
                .text_view_cache
                .iter()
                .filter(|(k, _)| *k != keep)
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone())
        {
            self.text_view_cache.remove(&evict_key);
        }
    }

    fn markdown_style(&mut self, colors: Palette, cx: &App) -> (Pixels, DocumentMarkdownStyle) {
        let theme = cx.theme();
        let body_size = theme.font_size;
        let code_size = (body_size - px(1.)).max(px(11.));
        let code_font = ui_code_font(cx);
        let key = StyleCacheKey {
            is_dark: theme.is_dark(),
            body_size_bits: f32::from(body_size).to_bits(),
            code_font,
            soft_bg: colors.soft,
            fg: colors.ink,
            highlight_ptr: Arc::as_ptr(&theme.highlight_theme) as usize,
        };
        if let Some((cached_key, cached_style)) = &self.cached_md_style
            && *cached_key == key
        {
            return (body_size, cached_style.clone());
        }

        let style = document_markdown_style(body_size, code_size, rems(0.65), true, cx);
        self.cached_md_style = Some((key, style.clone()));
        (body_size, style)
    }

    fn toggle_thinking(&mut self, key: SharedString, cx: &mut Context<Self>) {
        if !self.expanded_thinking.remove(&key) {
            self.expanded_thinking.insert(key.clone());
        }
        if let Some(row_idx) = self.find_thinking_row_index(&key) {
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
                find_tool_call_in_transcript(&ws.agent_panel.transcript, &call_id)
            }) {
                self.expanded_tool_cache.insert(call_id.clone(), expanded);
            }
        }
        if let Some(row_idx) = self.find_tool_row_index(&call_id) {
            self.list_state.remeasure_items(row_idx..row_idx + 1);
        }
        cx.notify();
    }

    fn row_item_index(&self, index: usize, row: &TranscriptRow) -> Option<usize> {
        match row {
            TranscriptRow::User { item_idx, .. }
            | TranscriptRow::AssistantTextChunk { item_idx, .. }
            | TranscriptRow::AssistantThinking { item_idx, .. }
            | TranscriptRow::AssistantError { item_idx, .. }
            | TranscriptRow::Compaction { item_idx, .. }
            | TranscriptRow::BranchSummary { item_idx, .. }
            | TranscriptRow::BashExecution { item_idx, .. }
            | TranscriptRow::Custom { item_idx, .. }
            | TranscriptRow::SystemNotice { item_idx, .. } => Some(*item_idx),
            TranscriptRow::AssistantToolCall { .. } => {
                self.item_row_ranges.iter().position(|r| r.contains(&index))
            }
            TranscriptRow::TurnStepsSummary { .. } => self
                .turns
                .iter()
                .find(|t| t.row_range.contains(&index))
                .map(|t| t.item_range.start),
            TranscriptRow::WaitingIndicator => None,
        }
    }

    fn render_row(&mut self, index: usize, row_count: usize, cx: &mut Context<Self>) -> AnyElement {
        #[cfg(test)]
        self.last_frame_rendered_rows
            .set(self.last_frame_rendered_rows.get() + 1);

        let colors = Palette::for_mode(cx.theme().mode);
        let body_size = cx.theme().font_size;
        let meta_size = (body_size - px(1.)).max(px(11.));
        let micro_size = (body_size - px(1.5)).max(px(10.5));
        let Some(row) = self.rows.get(index).cloned() else {
            return div().into_any_element();
        };

        let bottom_pad = if index + 1 == row_count {
            px(12.)
        } else {
            match &row {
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
                _ => px(12.),
            }
        };

        let inner = match &row {
            TranscriptRow::User {
                item_idx,
                id,
                chips,
                body,
                raw_text,
                fork_entry_id,
            } => self.render_user_row(
                *item_idx,
                id,
                chips,
                body,
                raw_text,
                fork_entry_id.as_ref(),
                self.editing_from_item == Some(*item_idx),
                cx,
                colors,
            ),
            TranscriptRow::TurnStepsSummary {
                turn_key,
                selector_id,
                step_count,
                thinking_count,
                tool_count,
                error_count,
                expanded,
            } => self.render_turn_steps_summary_row(
                turn_key,
                selector_id,
                *step_count,
                *thinking_count,
                *tool_count,
                *error_count,
                *expanded,
                cx,
                colors,
            ),
            TranscriptRow::AssistantTextChunk {
                item_idx,
                cache_key,
                text,
                streaming,
                is_last_chunk_of_block,
                is_last_in_turn,
                ..
            } => self.render_assistant_text_chunk(
                *item_idx,
                cache_key,
                text,
                *streaming,
                !*streaming && *is_last_chunk_of_block && *is_last_in_turn,
                cx,
                colors,
            ),
            TranscriptRow::AssistantThinking {
                item_idx,
                block_idx,
                key,
                thinking,
                redacted,
                streaming,
                ..
            } => self.render_thinking_row(
                *item_idx, *block_idx, key, thinking, *redacted, *streaming, cx, colors,
            ),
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
                cx,
                colors,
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
                .child(message.clone())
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
                        .child(summary.clone()),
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
                        .child(summary.clone()),
                )
                .into_any_element(),
            TranscriptRow::BashExecution {
                item_idx,
                id,
                command,
                output,
                exit_code,
                cancelled,
            } => self.render_bash_row(
                *item_idx, id, command, output, *exit_code, *cancelled, cx, colors,
            ),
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
                        .child(custom_type.clone()),
                )
                .child(
                    div()
                        .text_size(meta_size)
                        .text_color(colors.ink)
                        .child(content.clone()),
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
                .child(message.clone())
                .into_any_element(),
            TranscriptRow::WaitingIndicator => h_flex()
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
                .into_any_element(),
        };

        let dim_for_edit = self.editing_from_item.is_some_and(|edit_target| {
            if matches!(row, TranscriptRow::TurnStepsSummary { .. }) {
                self.turns
                    .iter()
                    .find(|t| t.row_range.contains(&index))
                    .is_some_and(|t| {
                        t.item_range.start > edit_target
                            || (t.item_range.start == edit_target
                                && t.item_range.end > edit_target + 1)
                    })
            } else {
                self.row_item_index(index, &row)
                    .is_some_and(|idx| idx > edit_target)
            }
        });

        div()
            .w_full()
            .min_w_0()
            .px_3()
            .when(index == 0, |row| row.pt_3())
            .pb(bottom_pad)
            .when(dim_for_edit, |row| row.opacity(0.45))
            .child(inner)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_user_row(
        &mut self,
        item_idx: usize,
        id: &SharedString,
        chips: &Arc<[ParsedUserChip]>,
        body: &SharedString,
        raw_text: &SharedString,
        fork_entry_id: Option<&SharedString>,
        is_edit_target: bool,
        cx: &mut Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let workspace = self.workspace.clone();
        let body_size = cx.theme().font_size;
        let meta_size = (body_size - px(1.)).max(px(11.));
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
        let has_body = !body.trim().is_empty();
        let body_view = if has_body {
            let escaped = escape_literal_markdown(body.as_ref());
            let cache_key = SharedString::from(format!("agent-user-body:{id}:{item_idx}"));
            let state = self.get_or_create_static_text_view(&cache_key, &escaped, cx);
            let (_, md_style) = self.markdown_style(colors, cx);
            Some((state, md_style.style))
        } else {
            None
        };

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
                    .bg(colors.soft)
                    .when(is_edit_target, |card| {
                        card.border_1().border_color(colors.accent.opacity(0.65))
                    })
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
                                            .child(chip.label.clone()),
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
                                    .style(style)
                                    .text_size(body_size)
                                    .line_height(relative(1.55))
                                    .text_color(colors.ink),
                            ),
                        )
                    }),
            )
            .when(has_actions, |container| {
                let edit_ws = workspace.clone();
                let fork_ws = workspace.clone();
                container.child(
                    h_flex()
                        .w_full()
                        .justify_end()
                        .items_center()
                        .gap(px(2.))
                        .opacity(0.65)
                        .group_hover(group_id, |bar| bar.opacity(1.))
                        .when(can_show_fork, |row| {
                            let entry_id_edit = fork_id_owned.clone().unwrap_or_default();
                            let entry_id_fork = fork_id_owned.clone().unwrap_or_default();
                            row.child(
                                compact_icon_button(
                                    SharedString::from(format!("agent-user-edit:{item_idx}")),
                                    IconName::Pencil,
                                    t!("agent.edit_message_tooltip"),
                                )
                                .debug_selector(move || format!("agent-user-edit:{item_idx}"))
                                .size(px(20.))
                                .disabled(self.active_streaming)
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    _ = edit_ws.update(cx, |this, cx| {
                                        this.edit_agent_from_entry(
                                            entry_id_edit.to_string(),
                                            item_idx,
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                            )
                            .child(
                                compact_icon_button(
                                    SharedString::from(format!("agent-user-fork:{item_idx}")),
                                    IconName::GitFork,
                                    t!("agent.fork_message_tooltip"),
                                )
                                .debug_selector(move || format!("agent-user-fork:{item_idx}"))
                                .size(px(20.))
                                .disabled(self.active_streaming)
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    _ = fork_ws.update(cx, |this, cx| {
                                        this.fork_agent_from_entry(
                                            entry_id_fork.to_string(),
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                            )
                        })
                        .when(!copy_text.trim().is_empty(), |row| {
                            let text = copy_text.clone();
                            row.child(
                                compact_icon_button(
                                    SharedString::from(format!("agent-user-copy:{item_idx}")),
                                    IconName::Copy,
                                    t!("messages.copy"),
                                )
                                .debug_selector(move || format!("agent-user-copy:{item_idx}"))
                                .size(px(20.))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        text.to_string(),
                                    ));
                                    toast::info(window, cx, t!("messages.copied"));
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
        selector_id: &SharedString,
        step_count: usize,
        thinking_count: usize,
        tool_count: usize,
        error_count: usize,
        expanded: bool,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let mut details = Vec::new();
        if thinking_count > 0 {
            details.push(t!("agent.turn_steps_thinking", count = thinking_count).into_owned());
        }
        if tool_count > 0 {
            details.push(t!("agent.turn_steps_tools", count = tool_count).into_owned());
        }
        let base = t!("agent.turn_steps_summary", count = step_count).into_owned();
        let summary_text = if details.is_empty() {
            base
        } else {
            format!("{base} ({})", details.join(" · "))
        };
        let toggle_key = turn_key.clone();
        let sel_id = selector_id.clone();
        let meta_size = (cx.theme().font_size - px(1.)).max(px(11.));
        let micro_size = (cx.theme().font_size - px(1.5)).max(px(10.5));

        h_flex()
            .id(SharedString::from(format!("agent-turn-steps:{turn_key}")))
            .debug_selector(move || format!("agent-turn-steps:{sel_id}"))
            .w_full()
            .h(px(26.))
            .px_2()
            .gap_1p5()
            .items_center()
            .rounded(px(7.))
            .bg(if error_count > 0 {
                colors.danger.opacity(0.08)
            } else {
                colors.soft.opacity(0.32)
            })
            .cursor_pointer()
            .hover(|s| {
                s.bg(if error_count > 0 {
                    colors.danger.opacity(0.13)
                } else {
                    colors.hover.opacity(0.55)
                })
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_turn_steps(toggle_key.clone(), cx);
            }))
            .child(icon(
                if expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                },
                colors.muted,
                11.,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(meta_size)
                    .text_color(colors.muted)
                    .child(summary_text),
            )
            .when(error_count > 0, |row| {
                row.child(
                    div()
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

    #[allow(clippy::too_many_arguments)]
    fn render_assistant_text_chunk(
        &mut self,
        item_idx: usize,
        cache_key: &SharedString,
        text: &SharedString,
        streaming: bool,
        show_copy: bool,
        cx: &mut Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let (state, extensions) = self.get_or_create_text_view(cache_key, text, streaming, cx);
        let (body_size, md_style) = self.markdown_style(colors, cx);
        let workspace = self.workspace.clone();
        let copy_ws = workspace.clone();
        let fallback_text = text.clone();
        let group_id = SharedString::from(format!("agent-asst-group:{cache_key}"));

        let mut text_view = TextView::new(&state)
            .code_languages(self.code_languages.clone())
            .markdown_extensions(extensions)
            .style(md_style.style)
            .inline_code_style(md_style.inline_code_style)
            .blockquote_style(StyleRefinement::default().border_color(md_style.quote_border))
            .text_size(body_size)
            .line_height(relative(1.6))
            .text_color(md_style.body_foreground)
            .code_block_actions(move |code, _, cx| {
                crate::docs::code_block_overlay(
                    code.lang().filter(|l| !l.is_empty()),
                    code.code(),
                    "agent-code-lang",
                    "agent-code-copy",
                    true,
                    cx,
                )
            })
            .interactive_link_tooltip(
                {
                    let link_source =
                        LinkPreviewSource::for_agent(self.repository.clone(), workspace.clone());
                    move |target, window, cx| link_source.agent_link_tooltip(target, window, cx)
                },
                {
                    let repo = self.repository.clone();
                    move |target| {
                        matches!(
                            resolve_agent_destination(repo.as_deref(), target),
                            Some(crate::docs::Destination::Local { .. })
                        )
                    }
                },
            )
            .on_link_click(move |href, event, window, cx| {
                if event.is_right_click()
                    || matches!(
                        event,
                        ClickEvent::Mouse(click)
                            if matches!(click.up.button, MouseButton::Navigate(_))
                    )
                {
                    return;
                }
                let href = href.as_ref();
                _ = workspace.update(cx, |this, cx| {
                    this.open_agent_link(href, window, cx);
                });
            });

        if let Some(repo) = self.repository.as_ref() {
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
            let preview_ws = self.workspace.clone();
            text_view = text_view
                .image_source_with_block(move |uri, block| {
                    doc_images
                        .source(uri, block)
                        .map(|source| source.fit_to_display(&thumbnails))
                        .unwrap_or_else(|| {
                            ImageSource::Custom(Arc::new(|_, _| {
                                Some(Err(anyhow::anyhow!("Unsupported agent image source").into()))
                            }))
                        })
                })
                .on_image_click(move |uri, _, window, cx| {
                    let Some(source) = preview_images.preview_source(uri, cx) else {
                        return;
                    };
                    let title: SharedString = if is_data_url(uri) {
                        t!("image.embedded").into_owned().into()
                    } else {
                        uri.clone()
                    };
                    _ = preview_ws.update(cx, |this, cx| {
                        this.open_image_preview(source, title, window, cx);
                    });
                });
        }

        v_flex()
            .min_w_0()
            .w_full()
            .group(group_id.clone())
            .child(text_view)
            .when(show_copy && !text.trim().is_empty(), |col| {
                col.child(
                    h_flex()
                        .w_full()
                        .justify_end()
                        .pt(px(4.))
                        .opacity(0.65)
                        .group_hover(group_id, |bar| bar.opacity(1.))
                        .child(
                            compact_icon_button(
                                SharedString::from(format!("agent-asst-copy:{item_idx}")),
                                IconName::Copy,
                                t!("agent.copy_response"),
                            )
                            .debug_selector(move || format!("agent-asst-copy:{item_idx}"))
                            .size(px(20.))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                let full = copy_ws
                                    .read_with(cx, |this, _| {
                                        this.agent_panel
                                            .transcript
                                            .get(item_idx)
                                            .map(extract_assistant_conclusion_text)
                                    })
                                    .ok()
                                    .flatten()
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or_else(|| fallback_text.to_string());
                                cx.write_to_clipboard(ClipboardItem::new_string(full));
                                toast::info(window, cx, t!("messages.copied"));
                            }),
                        ),
                )
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_thinking_row(
        &mut self,
        item_idx: usize,
        block_idx: usize,
        key: &SharedString,
        thinking: &SharedString,
        redacted: bool,
        streaming: bool,
        cx: &mut Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let expanded = !redacted && self.expanded_thinking.contains(key);
        let meta_size = (cx.theme().font_size - px(1.)).max(px(11.));
        let thinking_view = if expanded && !redacted && !thinking.is_empty() {
            let escaped = escape_literal_markdown(thinking.as_ref());
            let cache_key = SharedString::from(format!("agent-thinking-body:{key}"));
            let state = self.get_or_create_static_text_view(&cache_key, &escaped, cx);
            let (_, md_style) = self.markdown_style(colors, cx);
            Some((state, md_style.style))
        } else {
            None
        };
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
        let copy_text = thinking.clone();
        let lead_icon = if streaming && !redacted {
            Spinner::new()
                .with_size(Size::XSmall)
                .color(colors.muted)
                .into_any_element()
        } else {
            icon(IconName::Brain, colors.muted, 12.).into_any_element()
        };

        v_flex()
            .id(SharedString::from(format!("agent-thinking:{key}")))
            .debug_selector(move || format!("agent-thinking:{item_idx}:{block_idx}"))
            .w_full()
            .rounded(px(8.))
            .when(expanded, |card| card.bg(colors.soft.opacity(0.35)))
            .child(
                h_flex()
                    .id(SharedString::from(format!("agent-thinking-toggle:{key}")))
                    .px_2()
                    .py_1()
                    .gap_1p5()
                    .items_center()
                    .rounded(px(7.))
                    .when(!redacted, |hdr| {
                        hdr.cursor_pointer()
                            .hover(|s| s.bg(colors.hover.opacity(0.45)))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_thinking(toggle_key.clone(), cx);
                            }))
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
                            .truncate()
                            .text_size(meta_size)
                            .text_color(colors.muted)
                            .child(header_text),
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
                                toast::info(window, cx, t!("messages.copied"));
                            }),
                        )
                    }),
            )
            .when_some(thinking_view, |card, (state, style)| {
                card.child(
                    div().px_2p5().pb_2().child(
                        TextView::new(&state)
                            .style(style)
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
        &mut self,
        call_id: &SharedString,
        display_name: &SharedString,
        summary: Option<&SharedString>,
        primary_path: Option<&SharedString>,
        target_line: Option<u32>,
        status: ToolCallStatus,
        is_error: bool,
        duration_ms: Option<u64>,
        cx: &mut Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let expanded = self.expanded_tools.contains(call_id);
        let code_font = ui_code_font(cx);
        let workspace = self.workspace.clone();
        let meta_size = (cx.theme().font_size - px(1.)).max(px(11.));
        let micro_size = (cx.theme().font_size - px(1.5)).max(px(10.5));
        let code_languages = self.code_languages.clone();
        let md_style = if expanded {
            Some(self.markdown_style(colors, cx).1.style)
        } else {
            None
        };

        let status_el = match status {
            ToolCallStatus::StreamingArgs | ToolCallStatus::Running => div()
                .flex_shrink_0()
                .child(Spinner::new().with_size(Size::XSmall).color(colors.accent))
                .into_any_element(),
            ToolCallStatus::Completed => {
                icon(IconName::Check, cx.theme().success, 12.).into_any_element()
            }
            ToolCallStatus::Error => {
                icon(IconName::CircleAlert, colors.danger, 12.).into_any_element()
            }
        };

        let toggle_id = call_id.clone();
        let debug_call_id = call_id.clone();
        let expanded_content = if expanded {
            self.expanded_tool_cache
                .get(call_id)
                .cloned()
                .map(|detail| {
                    let diff_state = detail.edit_diff.as_ref().and_then(|(old_text, new_text)| {
                        if old_text.is_empty() && new_text.is_empty() {
                            return None;
                        }
                        let mut diff_lines = Vec::new();
                        for line in old_text.lines() {
                            diff_lines.push(format!("- {line}"));
                        }
                        for line in new_text.lines() {
                            diff_lines.push(format!("+ {line}"));
                        }
                        let md = fenced_markdown("diff", &diff_lines.join("\n"));
                        let key = SharedString::from(format!("agent-tool-diff:{call_id}"));
                        Some(self.get_or_create_static_text_view(&key, &md, cx))
                    });
                    let args_state = detail.args_pretty.as_ref().map(|args| {
                        let md = fenced_markdown("json", args.as_ref());
                        let key = SharedString::from(format!("agent-tool-args:{call_id}"));
                        self.get_or_create_static_text_view(&key, &md, cx)
                    });
                    let output_state = detail.output.as_ref().map(|out| {
                        let md = fenced_markdown("", out.as_ref());
                        let key = SharedString::from(format!("agent-tool-output:{call_id}"));
                        (
                            out.clone(),
                            self.get_or_create_static_text_view(&key, &md, cx),
                        )
                    });
                    (diff_state, args_state, output_state, detail.is_error)
                })
        } else {
            None
        };
        let has_spacer = primary_path.is_none() && summary.is_none();

        v_flex()
            .id(SharedString::from(format!("agent-tool:{call_id}")))
            .debug_selector(move || format!("agent-tool-card:{debug_call_id}"))
            .w_full()
            .rounded(px(8.))
            .bg(if is_error {
                colors.danger.opacity(0.08)
            } else {
                colors.soft.opacity(0.42)
            })
            .overflow_hidden()
            .child(
                h_flex()
                    .id(SharedString::from(format!("agent-tool-hdr:{call_id}")))
                    .h(px(28.))
                    .px_2()
                    .gap_1p5()
                    .items_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(colors.hover.opacity(0.5)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_tool_call(toggle_id.clone(), cx);
                    }))
                    .child(status_el)
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(meta_size)
                            .font_semibold()
                            .text_color(colors.ink)
                            .child(display_name.clone()),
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
                            .flex_shrink_0()
                            .max_w(px(180.))
                            .px_1p5()
                            .py(px(1.))
                            .gap_1()
                            .items_center()
                            .rounded(px(5.))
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
                                .truncate()
                                .font_family(code_font.clone())
                                .text_size(micro_size)
                                .text_color(colors.muted)
                                .child(summary),
                        )
                    })
                    .when(has_spacer, |row| row.child(div().flex_1()))
                    .when_some(duration_ms, |row, ms| {
                        let text = if ms >= 1000 {
                            format!("{:.1}s", ms as f64 / 1000.0)
                        } else {
                            format!("{ms}ms")
                        };
                        row.child(
                            div()
                                .flex_shrink_0()
                                .text_size(micro_size)
                                .text_color(colors.muted)
                                .child(text),
                        )
                    })
                    .child(icon(
                        if expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        },
                        colors.muted,
                        11.,
                    )),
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
                                        .style(style.clone())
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
                                                .style(style.clone())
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
                                                                find_full_tool_output(
                                                                    &this.agent_panel.transcript,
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
                                                        toast::info(
                                                            window,
                                                            cx,
                                                            t!("messages.copied"),
                                                        );
                                                    }),
                                                ),
                                        )
                                        .child(
                                            TextView::new(&state)
                                                .code_languages(code_languages.clone())
                                                .style(style.clone())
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

    #[allow(clippy::too_many_arguments)]
    fn render_bash_row(
        &mut self,
        item_idx: usize,
        id: &SharedString,
        command: &SharedString,
        output: &SharedString,
        exit_code: Option<i32>,
        cancelled: bool,
        cx: &mut Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let code_font = ui_code_font(cx);
        let meta_size = (cx.theme().font_size - px(1.)).max(px(11.));
        let micro_size = (cx.theme().font_size - px(1.5)).max(px(10.5));
        let has_output = !output.trim().is_empty();
        let output_view = if has_output {
            let md = fenced_markdown("", output.as_ref());
            let key = SharedString::from(format!("agent-bash-output:{id}:{item_idx}"));
            let state = self.get_or_create_static_text_view(&key, &md, cx);
            let (_, md_style) = self.markdown_style(colors, cx);
            Some((state, md_style.style))
        } else {
            None
        };
        let copy_text = if has_output {
            output.clone()
        } else {
            command.clone()
        };
        v_flex()
            .id(SharedString::from(format!("agent-bash:{id}:{item_idx}")))
            .px_2p5()
            .py_2()
            .gap_1p5()
            .rounded(px(8.))
            .bg(colors.soft.opacity(0.45))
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
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .font_family(code_font)
                                    .text_size(meta_size)
                                    .text_color(colors.ink)
                                    .truncate()
                                    .child(command.clone()),
                            ),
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
                            toast::info(window, cx, t!("messages.copied"));
                        }),
                    ),
            )
            .when_some(output_view, |card, (state, style)| {
                card.child(
                    TextView::new(&state)
                        .style(style)
                        .text_size(micro_size)
                        .text_color(colors.muted),
                )
            })
            .into_any_element()
    }
}

fn escape_literal_markdown(text: &str) -> String {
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
        let width_observer = canvas(
            move |bounds, window, cx| {
                let width = bounds.size.width;
                if width <= px(0.) {
                    return;
                }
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

        v_flex()
            .id("agent-transcript-container")
            .debug_selector(|| "agent-transcript".into())
            .relative()
            .size_full()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .child(list_el)
            .child(width_observer)
            .child(pane_scrollbar(&self.list_state))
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
                                this.scroll_to_bottom(cx);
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
        | TranscriptItem::SystemNotice { id, .. } => id,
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
        if matches!(item, TranscriptItem::User { .. }) {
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

struct BuiltTurnRows {
    rows: Vec<TranscriptRow>,
    collapsed: bool,
}

#[allow(clippy::too_many_arguments)]
fn build_turn_rows(
    items: &[TranscriptItem],
    item_range: Range<usize>,
    turn_key: &SharedString,
    selector_id: &SharedString,
    is_last_turn: bool,
    active_streaming: bool,
    expanded_turns: &HashSet<SharedString>,
    fork_entry_ids: &HashMap<usize, SharedString>,
    base_row_offset: usize,
    item_row_ranges: &mut [Range<usize>],
) -> BuiltTurnRows {
    let slice = &items[item_range.clone()];
    let has_streaming = (active_streaming && is_last_turn)
        || slice.iter().any(|item| {
            matches!(
                item,
                TranscriptItem::Assistant {
                    streaming: true,
                    ..
                }
            )
        });
    let has_error = slice.iter().any(|item| {
        matches!(
            item,
            TranscriptItem::Assistant {
                error_message: Some(_),
                ..
            }
        )
    });

    let conclusion = if !has_streaming && !has_error {
        slice
            .iter()
            .enumerate()
            .rev()
            .find(|(_, item)| !matches!(item, TranscriptItem::SystemNotice { .. }))
            .and_then(|(rel_idx, item)| match item {
                TranscriptItem::Assistant { blocks, .. } => trailing_conclusion_block_start(blocks)
                    .map(|block_start| (item_range.start + rel_idx, block_start)),
                _ => None,
            })
    } else {
        None
    };

    let mut step_count = 0usize;
    let mut thinking_count = 0usize;
    let mut tool_count = 0usize;
    let mut error_count = 0usize;

    if let Some((conclusion_item_idx, conclusion_block_start)) = conclusion {
        for idx in item_range.clone() {
            match &items[idx] {
                TranscriptItem::Assistant { blocks, .. } => {
                    let end_block = if idx == conclusion_item_idx {
                        conclusion_block_start
                    } else {
                        blocks.len()
                    };
                    for block in &blocks[..end_block] {
                        match block {
                            AssistantBlock::Thinking { thinking, redacted } => {
                                if *redacted || !thinking.trim().is_empty() {
                                    thinking_count += 1;
                                    step_count += 1;
                                }
                            }
                            AssistantBlock::ToolCall { is_error, .. } => {
                                tool_count += 1;
                                step_count += 1;
                                if *is_error {
                                    error_count += 1;
                                }
                            }
                            AssistantBlock::Text { text } => {
                                if !text.trim().is_empty() {
                                    step_count += 1;
                                }
                            }
                        }
                    }
                }
                TranscriptItem::BashExecution {
                    exit_code,
                    cancelled,
                    ..
                } => {
                    tool_count += 1;
                    step_count += 1;
                    if *cancelled || exit_code.is_some_and(|c| c != 0) {
                        error_count += 1;
                    }
                }
                _ => {}
            }
        }
    }

    let collapsible = conclusion.is_some() && step_count > 0;
    if !collapsible {
        let mut rows = Vec::new();
        for idx in item_range {
            let start = base_row_offset + rows.len();
            build_rows_for_item(
                idx,
                &items[idx],
                fork_entry_ids.get(&idx).cloned(),
                &mut rows,
            );
            let end = base_row_offset + rows.len();
            item_row_ranges[idx] = start..end;
        }
        return BuiltTurnRows {
            rows,
            collapsed: false,
        };
    }

    let (conclusion_item_idx, conclusion_block_start) = conclusion.unwrap();
    let collapsed = !expanded_turns.contains(turn_key);
    let mut rows = Vec::new();

    // Emit user & non-step system/summary items outside the collapsed steps block.
    for idx in item_range.clone() {
        if matches!(
            items[idx],
            TranscriptItem::User { .. }
                | TranscriptItem::CompactionSummary { .. }
                | TranscriptItem::BranchSummary { .. }
                | TranscriptItem::Custom { .. }
                | TranscriptItem::SystemNotice { .. }
        ) {
            let start = base_row_offset + rows.len();
            build_rows_for_item(
                idx,
                &items[idx],
                fork_entry_ids.get(&idx).cloned(),
                &mut rows,
            );
            let end = base_row_offset + rows.len();
            item_row_ranges[idx] = start..end;
        }
    }

    let summary_row_idx = base_row_offset + rows.len();
    rows.push(TranscriptRow::TurnStepsSummary {
        turn_key: turn_key.clone(),
        selector_id: selector_id.clone(),
        step_count,
        thinking_count,
        tool_count,
        error_count,
        expanded: !collapsed,
    });

    if collapsed {
        for idx in item_range.clone() {
            if matches!(
                items[idx],
                TranscriptItem::Assistant { .. } | TranscriptItem::BashExecution { .. }
            ) {
                item_row_ranges[idx] = summary_row_idx..summary_row_idx;
            }
        }
    } else {
        for idx in item_range.clone() {
            match &items[idx] {
                TranscriptItem::Assistant {
                    id,
                    blocks,
                    streaming,
                    ..
                } => {
                    let end_block = if idx == conclusion_item_idx {
                        conclusion_block_start
                    } else {
                        blocks.len()
                    };
                    let start = base_row_offset + rows.len();
                    build_assistant_blocks_range(
                        idx,
                        id,
                        &blocks[..end_block],
                        0,
                        *streaming,
                        false,
                        &mut rows,
                    );
                    let end = base_row_offset + rows.len();
                    item_row_ranges[idx] = start..end;
                }
                TranscriptItem::BashExecution { .. } => {
                    let start = base_row_offset + rows.len();
                    build_rows_for_item(idx, &items[idx], None, &mut rows);
                    let end = base_row_offset + rows.len();
                    item_row_ranges[idx] = start..end;
                }
                _ => {}
            }
        }
    }

    // Emit the final conclusion text chunks at the end of the turn.
    if let TranscriptItem::Assistant {
        id,
        blocks,
        streaming,
        ..
    } = &items[conclusion_item_idx]
    {
        let start = base_row_offset + rows.len();
        build_assistant_blocks_range(
            conclusion_item_idx,
            id,
            &blocks[conclusion_block_start..],
            conclusion_block_start,
            *streaming,
            true,
            &mut rows,
        );
        let end = base_row_offset + rows.len();
        if collapsed {
            item_row_ranges[conclusion_item_idx] = start..end;
        } else {
            item_row_ranges[conclusion_item_idx].end = end;
        }
    }

    BuiltTurnRows { rows, collapsed }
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
                let chunks = split_large_markdown(text);
                let chunk_count = chunks.len();
                for (chunk_idx, chunk) in chunks.into_iter().enumerate() {
                    out.push(TranscriptRow::AssistantTextChunk {
                        item_idx,
                        block_idx,
                        chunk_idx,
                        cache_key: SharedString::from(format!(
                            "agent-md:{id}:{block_idx}:{chunk_idx}"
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
                    key: SharedString::from(format!("{id}:{block_idx}")),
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
        TranscriptItem::User { id, text, .. } => {
            let parsed = parse_user_message(text);
            out.push(TranscriptRow::User {
                item_idx,
                id: SharedString::from(id.as_str()),
                chips: Arc::from(parsed.chips),
                body: SharedString::from(parsed.body),
                raw_text: SharedString::from(text.as_str()),
                fork_entry_id,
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
    }
}

pub(super) fn estimate_row_height(row: &TranscriptRow, expanded: bool) -> Pixels {
    match row {
        TranscriptRow::AssistantToolCall { .. } => {
            if expanded {
                px(160.)
            } else {
                px(36.)
            }
        }
        TranscriptRow::AssistantThinking { thinking, .. } => {
            if expanded {
                let lines = thinking.lines().take(20).count().max(1) as f32;
                px(44. + lines * 15.)
            } else {
                px(32.)
            }
        }
        TranscriptRow::User {
            body,
            chips,
            fork_entry_id,
            raw_text,
            ..
        } => {
            let chip_height = if chips.is_empty() { 0. } else { 22. };
            let action_pad = if fork_entry_id.is_some() || !raw_text.trim().is_empty() {
                24.
            } else {
                0.
            };
            let lines = estimate_wrapped_lines(body, 38).min(12) as f32;
            px(24. + chip_height + action_pad + lines * 20.)
        }
        TranscriptRow::TurnStepsSummary { .. } => px(34.),
        TranscriptRow::AssistantTextChunk {
            text,
            streaming,
            is_last_chunk_of_block,
            is_last_in_turn,
            ..
        } => {
            let lines = estimate_wrapped_lines(text, 42).clamp(1, 32) as f32;
            let action_pad = if !*streaming && *is_last_chunk_of_block && *is_last_in_turn {
                24.
            } else {
                0.
            };
            px(16. + action_pad + lines * 21.)
        }
        TranscriptRow::BashExecution { output, .. } => {
            if output.trim().is_empty() {
                px(44.)
            } else {
                let lines = output.lines().take(12).count().max(1) as f32;
                px(52. + lines * 15.)
            }
        }
        TranscriptRow::AssistantError { message, .. } => {
            let lines = estimate_wrapped_lines(message, 44).clamp(1, 8) as f32;
            px(24. + lines * 16.)
        }
        TranscriptRow::Compaction { summary, .. }
        | TranscriptRow::BranchSummary { summary, .. } => {
            let lines = estimate_wrapped_lines(summary, 44).clamp(1, 10) as f32;
            px(38. + lines * 16.)
        }
        TranscriptRow::Custom { content, .. } => {
            let lines = estimate_wrapped_lines(content, 44).clamp(1, 10) as f32;
            px(36. + lines * 16.)
        }
        TranscriptRow::SystemNotice { message, .. } => {
            let lines = estimate_wrapped_lines(message, 48).clamp(1, 4) as f32;
            px(16. + lines * 15.)
        }
        TranscriptRow::WaitingIndicator => px(32.),
    }
}

fn last_item_has_visible_assistant(items: &[TranscriptItem]) -> bool {
    let Some(TranscriptItem::Assistant { blocks, .. }) = items.last() else {
        return false;
    };
    blocks.iter().any(|block| match block {
        AssistantBlock::Text { text } => !text.trim().is_empty(),
        AssistantBlock::Thinking { thinking, redacted } => *redacted || !thinking.trim().is_empty(),
        AssistantBlock::ToolCall { .. } => true,
    })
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
}

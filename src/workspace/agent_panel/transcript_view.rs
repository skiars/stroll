use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    ops::Range,
    rc::Rc,
    sync::Arc,
};

use gpui::{prelude::FluentBuilder as _, *};
use gpui_base::text::{TextView as BaseTextView, TextViewState, TextViewStyle};
use gpui_component::{
    ActiveTheme as _, Sizable as _, Size, StyledExt, Theme, h_flex, spinner::Spinner, v_flex,
};
use gpui_kit_assets::IconName;
use rust_i18n::t;
use serde_json::Value;

use crate::{
    agent::protocol::{AssistantBlock, ToolCallStatus, TranscriptItem},
    workspace::{Palette, Workspace, file_name, icon, pane_scrollbar, ui_code_font},
};

pub(super) const TRANSCRIPT_OVERDRAW: Pixels = px(240.);
pub(super) const MAX_TEXT_VIEW_CACHE: usize = 96;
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
    },
    AssistantTextChunk {
        item_idx: usize,
        block_idx: usize,
        chunk_idx: usize,
        cache_key: SharedString,
        text: SharedString,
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
    ErrorBanner {
        message: SharedString,
    },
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
    text: SharedString,
    last_used: u64,
}

#[derive(Clone, PartialEq, Eq)]
struct StyleCacheKey {
    is_dark: bool,
    code_font: SharedString,
    soft_bg: Hsla,
    fg: Hsla,
    highlight_ptr: usize,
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
    has_error_banner: bool,
    expanded_thinking: HashSet<SharedString>,
    expanded_tools: HashSet<SharedString>,
    expanded_tool_cache: HashMap<SharedString, ToolExpandedContent>,
    text_view_cache: HashMap<SharedString, CachedTextView>,
    lru_clock: u64,
    cached_md_style: Option<(StyleCacheKey, TextViewStyle)>,
    last_viewport_width: Rc<Cell<Option<Pixels>>>,
    _theme_subscription: Subscription,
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
        Self {
            workspace,
            list_state,
            rows: Vec::new(),
            item_row_ranges: Vec::new(),
            has_error_banner: false,
            expanded_thinking: HashSet::new(),
            expanded_tools: HashSet::new(),
            expanded_tool_cache: HashMap::new(),
            text_view_cache: HashMap::new(),
            lru_clock: 0,
            cached_md_style: None,
            last_viewport_width: Rc::new(Cell::new(None)),
            _theme_subscription: theme_subscription,
            #[cfg(test)]
            render_count: Cell::new(0),
            #[cfg(test)]
            last_frame_rendered_rows: Cell::new(0),
        }
    }

    pub(in crate::workspace) fn reset_all(
        &mut self,
        items: &[TranscriptItem],
        last_error: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.rows.clear();
        self.item_row_ranges.clear();
        self.item_row_ranges.reserve(items.len());
        self.expanded_thinking.clear();
        self.expanded_tools.clear();
        self.expanded_tool_cache.clear();
        self.text_view_cache.clear();
        self.has_error_banner = false;

        for (item_idx, item) in items.iter().enumerate() {
            let start = self.rows.len();
            build_rows_for_item(item_idx, item, &mut self.rows);
            let end = self.rows.len();
            self.item_row_ranges.push(start..end);
        }

        if let Some(error) = last_error {
            self.rows.push(TranscriptRow::ErrorBanner {
                message: SharedString::from(error.to_owned()),
            });
            self.has_error_banner = true;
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

    pub(in crate::workspace) fn sync_item_at(
        &mut self,
        item_idx: usize,
        item: &TranscriptItem,
        cx: &mut Context<Self>,
    ) {
        if item_idx > self.item_row_ranges.len() {
            return;
        }

        let mut new_rows = Vec::new();
        build_rows_for_item(item_idx, item, &mut new_rows);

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

        if item_idx == self.item_row_ranges.len() {
            let insert_at = self.content_row_end();
            let new_len = new_rows.len();
            let hints: Vec<Pixels> = new_rows
                .iter()
                .map(|row| self.estimate_current_row_height(row))
                .collect();
            self.rows.splice(insert_at..insert_at, new_rows);
            self.item_row_ranges.push(insert_at..insert_at + new_len);
            self.list_state
                .splice_with_height_hints(insert_at..insert_at, hints);
            if insert_at > 0 && new_len > 0 && !self.has_error_banner {
                self.list_state.remeasure_items(insert_at - 1..insert_at);
            }
            cx.notify();
            return;
        }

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
            if changed_any {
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
        }

        self.list_state
            .splice_with_height_hints(splice_start..splice_end, hints);
        if old_len == 0 && new_len > 0 && splice_start > 0 {
            self.list_state
                .remeasure_items(splice_start - 1..splice_start);
        }
        cx.notify();
    }

    pub(in crate::workspace) fn sync_tool_call(
        &mut self,
        item_idx: usize,
        item: &TranscriptItem,
        call_id: &str,
        cx: &mut Context<Self>,
    ) {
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
        self.sync_item_at(item_idx, item, cx);
    }

    pub(in crate::workspace) fn set_last_error(
        &mut self,
        error: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        match (self.has_error_banner, error) {
            (false, None) => {}
            (true, Some(message)) => {
                if let Some(TranscriptRow::ErrorBanner { message: existing }) = self.rows.last_mut()
                    && existing.as_ref() != message
                {
                    *existing = SharedString::from(message.to_owned());
                    let idx = self.rows.len() - 1;
                    self.list_state.remeasure_items(idx..idx + 1);
                    cx.notify();
                }
            }
            (false, Some(message)) => {
                let idx = self.rows.len();
                let row = TranscriptRow::ErrorBanner {
                    message: SharedString::from(message.to_owned()),
                };
                let hint = estimate_row_height(&row, false);
                self.rows.push(row);
                self.has_error_banner = true;
                self.list_state.splice_with_height_hints(idx..idx, [hint]);
                if idx > 0 {
                    self.list_state.remeasure_items(idx - 1..idx);
                }
                cx.notify();
            }
            (true, None) => {
                let idx = self.rows.len() - 1;
                self.rows.pop();
                self.has_error_banner = false;
                self.list_state.splice(idx..idx + 1, 0);
                if idx > 0 {
                    self.list_state.remeasure_items(idx - 1..idx);
                }
                cx.notify();
            }
        }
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
        if self.has_error_banner {
            self.rows.len().saturating_sub(1)
        } else {
            self.rows.len()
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
        cx: &mut Context<Self>,
    ) -> Entity<TextViewState> {
        self.lru_clock += 1;
        let clock = self.lru_clock;

        if let Some(entry) = self.text_view_cache.get_mut(cache_key) {
            entry.last_used = clock;
            if entry.text.as_ref() != text.as_ref() {
                entry.text = text.clone();
                let next_text = text.clone();
                entry.state.update(cx, |state, cx| {
                    state.set_text(next_text.as_ref(), cx);
                });
            }
            return entry.state.clone();
        }

        let state = cx.new(|cx| TextViewState::markdown(text.as_ref(), cx));
        self.text_view_cache.insert(
            cache_key.clone(),
            CachedTextView {
                state: state.clone(),
                text: text.clone(),
                last_used: clock,
            },
        );
        if self.text_view_cache.len() > MAX_TEXT_VIEW_CACHE
            && let Some(evict_key) = self
                .text_view_cache
                .iter()
                .filter(|(k, _)| *k != cache_key)
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone())
        {
            self.text_view_cache.remove(&evict_key);
        }
        state
    }

    fn markdown_style(&mut self, colors: Palette, cx: &App) -> TextViewStyle {
        let theme = cx.theme();
        let code_font = ui_code_font(cx);
        let key = StyleCacheKey {
            is_dark: theme.is_dark(),
            code_font: code_font.clone(),
            soft_bg: colors.soft,
            fg: colors.ink,
            highlight_ptr: Arc::as_ptr(&theme.highlight_theme) as usize,
        };
        if let Some((cached_key, cached_style)) = &self.cached_md_style
            && *cached_key == key
        {
            return cached_style.clone();
        }

        let code_theme = &theme.highlight_theme.style;
        let mut code_block = StyleRefinement::default()
            .rounded(px(6.))
            .text_size(px(11.5));
        if let Some(foreground) = code_theme.editor_foreground {
            code_block = code_block.text_color(foreground);
        }
        if let Some(background) = code_theme.code_block_background {
            code_block = code_block.bg(background);
        }
        code_block.overflow.x = Some(Overflow::Scroll);
        code_block.restrict_scroll_to_axis = Some(true);

        let mut table = StyleRefinement::default().rounded(px(6.));
        table.overflow.x = Some(Overflow::Scroll);
        table.restrict_scroll_to_axis = Some(true);

        let table_head = StyleRefinement::default()
            .bg(theme.table_head)
            .text_color(theme.table_head_foreground);

        let style = TextViewStyle::default()
            .with_foreground(colors.ink)
            .with_muted_foreground(theme.muted_foreground)
            .with_link(theme.link)
            .with_selection(theme.selection)
            .with_code_background(theme.muted)
            .with_border(theme.border)
            .with_paragraph_gap(rems(0.45))
            .with_heading(|level| {
                let base_size = px(12.5);
                let text_size = match level {
                    1 => base_size * 1.25,
                    2 => base_size * 1.15,
                    _ => base_size * 1.05,
                };
                StyleRefinement::default().text_size(text_size)
            })
            .with_code_block(code_block)
            .with_table(table)
            .with_table_head(table_head)
            .with_inline_code(HighlightStyle {
                background_color: Some(colors.soft),
                ..HighlightStyle::default()
            })
            .with_inline_code_style(StyleRefinement::default().font_family(code_font))
            .with_dark(key.is_dark);

        self.cached_md_style = Some((key, style.clone()));
        style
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

    fn render_row(&mut self, index: usize, row_count: usize, cx: &mut Context<Self>) -> AnyElement {
        #[cfg(test)]
        self.last_frame_rendered_rows
            .set(self.last_frame_rendered_rows.get() + 1);

        let colors = Palette::for_mode(cx.theme().mode);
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
                _ => px(12.),
            }
        };

        let inner = match &row {
            TranscriptRow::User {
                item_idx,
                id,
                chips,
                body,
            } => self.render_user_row(*item_idx, id, chips, body, cx, colors),
            TranscriptRow::AssistantTextChunk {
                cache_key, text, ..
            } => self.render_assistant_text_chunk(cache_key, text, cx, colors),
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
                .p_2()
                .rounded(px(6.))
                .bg(colors.danger.opacity(0.1))
                .border_1()
                .border_color(colors.danger.opacity(0.35))
                .text_xs()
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
                .p_2()
                .gap_1()
                .rounded(px(6.))
                .bg(colors.soft.opacity(0.5))
                .border_1()
                .border_color(colors.border)
                .child(
                    div()
                        .text_size(px(11.))
                        .font_medium()
                        .text_color(colors.muted)
                        .child(t!("agent.compaction_summary", tokens = tokens_before)),
                )
                .child(
                    div()
                        .text_xs()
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
                .p_2()
                .gap_1()
                .rounded(px(6.))
                .bg(colors.soft.opacity(0.5))
                .border_1()
                .border_color(colors.border)
                .child(
                    div()
                        .text_size(px(11.))
                        .font_medium()
                        .text_color(colors.muted)
                        .child(t!("agent.branch_summary")),
                )
                .child(
                    div()
                        .text_xs()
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
                .p_2()
                .gap_1()
                .rounded(px(6.))
                .bg(colors.soft.opacity(0.4))
                .border_1()
                .border_color(colors.border)
                .child(
                    div()
                        .text_size(px(10.5))
                        .font_medium()
                        .text_color(colors.muted)
                        .child(custom_type.clone()),
                )
                .child(
                    div()
                        .text_xs()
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
                .text_xs()
                .text_color(colors.muted)
                .child(message.clone())
                .into_any_element(),
            TranscriptRow::ErrorBanner { message } => h_flex()
                .debug_selector(|| "agent-error-banner".into())
                .p_2()
                .gap_2()
                .items_start()
                .rounded(px(6.))
                .bg(colors.danger.opacity(0.1))
                .border_1()
                .border_color(colors.danger.opacity(0.35))
                .child(icon(IconName::CircleAlert, colors.danger, 14.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(colors.danger)
                        .child(message.clone()),
                )
                .into_any_element(),
        };

        div()
            .w_full()
            .min_w_0()
            .px_3()
            .when(index == 0, |row| row.pt_3())
            .pb(bottom_pad)
            .child(inner)
            .into_any_element()
    }

    fn render_user_row(
        &self,
        item_idx: usize,
        id: &SharedString,
        chips: &Arc<[ParsedUserChip]>,
        body: &SharedString,
        _cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let workspace = self.workspace.clone();
        v_flex()
            .id(SharedString::from(format!("agent-user:{id}:{item_idx}")))
            .debug_selector(move || format!("agent-user-msg:{item_idx}"))
            .w_full()
            .px_2p5()
            .py_2()
            .gap_1p5()
            .rounded(px(8.))
            .bg(colors.soft)
            .border_1()
            .border_color(colors.border.opacity(0.6))
            .when(!chips.is_empty(), |card| {
                card.child(
                    h_flex()
                        .flex_wrap()
                        .gap_1()
                        .children(chips.iter().enumerate().map(|(cidx, chip)| {
                            let path = chip.path.clone();
                            let line = chip.line;
                            let ws = workspace.clone();
                            let icon_name = match chip.kind {
                                UserChipKind::File => IconName::FileText,
                                UserChipKind::Selection => IconName::Code,
                                UserChipKind::LeanGoal => IconName::Sparkles,
                            };
                            h_flex()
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
                                .rounded(px(4.))
                                .bg(colors.bg)
                                .border_1()
                                .border_color(colors.border)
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
                                        .text_size(px(11.))
                                        .font_medium()
                                        .text_color(colors.ink)
                                        .child(chip.label.clone()),
                                )
                        })),
                )
            })
            .when(!body.trim().is_empty(), |card| {
                card.child(div().text_xs().text_color(colors.ink).child(body.clone()))
            })
            .into_any_element()
    }

    fn render_assistant_text_chunk(
        &mut self,
        cache_key: &SharedString,
        text: &SharedString,
        cx: &mut Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let state = self.get_or_create_text_view(cache_key, text, cx);
        let md_style = self.markdown_style(colors, cx);
        let workspace = self.workspace.clone();

        div()
            .min_w_0()
            .w_full()
            .child(
                BaseTextView::new(&state)
                    .style(md_style)
                    .text_size(px(12.5))
                    .text_color(colors.ink)
                    .on_link_click(move |href, _, window, cx| {
                        let href = href.as_ref();
                        if href.starts_with("http://") || href.starts_with("https://") {
                            cx.open_url(href);
                        } else {
                            let (path, line) = split_path_and_line(href);
                            _ = workspace.update(cx, |this, cx| {
                                this.open_agent_repo_path(path, line, window, cx);
                            });
                        }
                    }),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_thinking_row(
        &self,
        item_idx: usize,
        block_idx: usize,
        key: &SharedString,
        thinking: &SharedString,
        redacted: bool,
        streaming: bool,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let expanded = self.expanded_thinking.contains(key);
        let label = if redacted {
            t!("agent.thinking_redacted").into_owned()
        } else if streaming {
            t!("agent.thinking_streaming").into_owned()
        } else {
            t!("agent.thinking_label").into_owned()
        };
        let toggle_key = key.clone();
        v_flex()
            .id(SharedString::from(format!("agent-thinking:{key}")))
            .debug_selector(move || format!("agent-thinking:{item_idx}:{block_idx}"))
            .w_full()
            .rounded(px(6.))
            .bg(colors.soft.opacity(0.4))
            .border_1()
            .border_color(colors.border.opacity(0.6))
            .child(
                h_flex()
                    .id(SharedString::from(format!("agent-thinking-toggle:{key}")))
                    .px_2()
                    .py_1()
                    .gap_1p5()
                    .items_center()
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_thinking(toggle_key.clone(), cx);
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
                    .child(icon(IconName::Brain, colors.muted, 12.))
                    .child(div().text_xs().text_color(colors.muted).child(label)),
            )
            .when(expanded && !redacted && !thinking.is_empty(), |card| {
                card.child(
                    div()
                        .px_2p5()
                        .pb_2()
                        .text_xs()
                        .text_color(colors.muted)
                        .child(thinking.clone()),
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
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let expanded = self.expanded_tools.contains(call_id);
        let code_font = ui_code_font(cx);
        let workspace = self.workspace.clone();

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
            self.expanded_tool_cache.get(call_id).cloned()
        } else {
            None
        };
        let has_spacer = primary_path.is_none() && summary.is_none();

        v_flex()
            .id(SharedString::from(format!("agent-tool:{call_id}")))
            .debug_selector(move || format!("agent-tool-card:{debug_call_id}"))
            .w_full()
            .rounded(px(6.))
            .bg(colors.soft.opacity(0.45))
            .border_1()
            .border_color(if is_error {
                colors.danger.opacity(0.4)
            } else {
                colors.border.opacity(0.8)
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
                    .hover(|s| s.bg(colors.hover.opacity(0.6)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_tool_call(toggle_id.clone(), cx);
                    }))
                    .child(status_el)
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .font_semibold()
                            .text_color(colors.ink)
                            .child(display_name.clone()),
                    )
                    .when_some(primary_path.cloned(), |row, path| {
                        let click_path = path.to_string();
                        let label = file_name(std::path::Path::new(path.as_ref())).to_owned();
                        let selector_path = path.to_string();
                        let ws = workspace.clone();
                        row.child(
                            h_flex()
                                .id(SharedString::from(format!("agent-tool-path:{call_id}")))
                                .debug_selector(move || format!("agent-tool-path:{selector_path}"))
                                .flex_shrink_0()
                                .max_w(px(180.))
                                .px_1p5()
                                .py(px(1.))
                                .gap_1()
                                .items_center()
                                .rounded(px(4.))
                                .bg(colors.bg)
                                .border_1()
                                .border_color(colors.border)
                                .cursor_pointer()
                                .hover(|s| s.bg(colors.hover))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    _ = ws.update(cx, |this, cx| {
                                        this.open_agent_repo_path(
                                            &click_path,
                                            target_line,
                                            window,
                                            cx,
                                        );
                                    });
                                })
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(11.))
                                        .text_color(colors.accent)
                                        .child(label),
                                ),
                        )
                    })
                    .when_some(summary.cloned(), |row, summary| {
                        row.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(code_font.clone())
                                .text_size(px(11.))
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
                                .text_size(px(10.5))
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
            .when_some(expanded_content, |card, detail| {
                card.child(
                    v_flex()
                        .p_2()
                        .gap_1p5()
                        .border_t_1()
                        .border_color(colors.border.opacity(0.6))
                        .when_some(detail.edit_diff, |body, (old_text, new_text)| {
                            body.child(
                                v_flex()
                                    .gap_1()
                                    .p_1p5()
                                    .rounded(px(4.))
                                    .bg(colors.bg)
                                    .font_family(code_font.clone())
                                    .text_size(px(11.))
                                    .when(!old_text.is_empty(), |d| {
                                        d.child(
                                            div()
                                                .text_color(colors.danger)
                                                .child(format!("- {old_text}")),
                                        )
                                    })
                                    .when(!new_text.is_empty(), |d| {
                                        d.child(
                                            div()
                                                .text_color(cx.theme().success)
                                                .child(format!("+ {new_text}")),
                                        )
                                    }),
                            )
                        })
                        .when_some(detail.args_pretty, |body, args| {
                            body.child(
                                v_flex()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .font_medium()
                                            .text_color(colors.muted)
                                            .child(t!("agent.tool_args")),
                                    )
                                    .child(
                                        div()
                                            .p_1p5()
                                            .rounded(px(4.))
                                            .bg(colors.bg)
                                            .font_family(code_font.clone())
                                            .text_size(px(11.))
                                            .text_color(colors.ink)
                                            .child(args),
                                    ),
                            )
                        })
                        .when_some(detail.output, |body, out| {
                            body.child(
                                v_flex()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .font_medium()
                                            .text_color(if detail.is_error {
                                                colors.danger
                                            } else {
                                                colors.muted
                                            })
                                            .child(if detail.is_error {
                                                t!("agent.tool_error")
                                            } else {
                                                t!("agent.tool_output")
                                            }),
                                    )
                                    .child(
                                        div()
                                            .p_1p5()
                                            .rounded(px(4.))
                                            .bg(colors.bg)
                                            .font_family(code_font.clone())
                                            .text_size(px(11.))
                                            .text_color(if detail.is_error {
                                                colors.danger
                                            } else {
                                                colors.ink
                                            })
                                            .child(out),
                                    ),
                            )
                        }),
                )
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_bash_row(
        &self,
        item_idx: usize,
        id: &SharedString,
        command: &SharedString,
        output: &SharedString,
        exit_code: Option<i32>,
        cancelled: bool,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let code_font = ui_code_font(cx);
        v_flex()
            .id(SharedString::from(format!("agent-bash:{id}:{item_idx}")))
            .p_2()
            .gap_1()
            .rounded(px(6.))
            .bg(colors.soft.opacity(0.55))
            .border_1()
            .border_color(colors.border)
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
                                    .font_family(code_font.clone())
                                    .text_xs()
                                    .text_color(colors.ink)
                                    .truncate()
                                    .child(command.clone()),
                            ),
                    )
                    .when(cancelled, |row| {
                        row.child(
                            div()
                                .text_size(px(10.5))
                                .text_color(colors.warning)
                                .child(t!("agent.bash_cancelled")),
                        )
                    })
                    .when_some(exit_code, |row, code| {
                        row.child(
                            div()
                                .text_size(px(10.5))
                                .text_color(if code == 0 {
                                    colors.muted
                                } else {
                                    colors.danger
                                })
                                .child(t!("agent.bash_exit_code", code = code)),
                        )
                    }),
            )
            .when(!output.trim().is_empty(), |card| {
                card.child(
                    div()
                        .p_1p5()
                        .rounded(px(4.))
                        .bg(colors.bg)
                        .font_family(code_font)
                        .text_size(px(11.))
                        .text_color(colors.muted)
                        .child(output.clone()),
                )
            })
            .into_any_element()
    }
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

pub(super) fn build_rows_for_item(
    item_idx: usize,
    item: &TranscriptItem,
    out: &mut Vec<TranscriptRow>,
) {
    let start_idx = out.len();
    match item {
        TranscriptItem::User { id, text, .. } => {
            let parsed = parse_user_message(text);
            out.push(TranscriptRow::User {
                item_idx,
                id: SharedString::from(id.as_str()),
                chips: Arc::from(parsed.chips),
                body: SharedString::from(parsed.body),
            });
        }
        TranscriptItem::Assistant {
            id,
            blocks,
            error_message,
            streaming,
            ..
        } => {
            for (block_idx, block) in blocks.iter().enumerate() {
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
                                is_last_chunk_of_block: chunk_idx + 1 == chunk_count,
                                is_last_in_turn: false,
                            });
                        }
                    }
                    AssistantBlock::Thinking { thinking, redacted } => {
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
                            streaming: *streaming,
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
                            summary: tool_call_summary(name, arguments, repo_paths)
                                .map(SharedString::from),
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
            if let Some(message) = error_message {
                out.push(TranscriptRow::AssistantError {
                    item_idx,
                    id: SharedString::from(id.as_str()),
                    message: SharedString::from(message.as_str()),
                });
            } else if out.len() > start_idx {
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
        TranscriptRow::User { body, chips, .. } => {
            let chip_height = if chips.is_empty() { 0. } else { 22. };
            let lines = estimate_wrapped_lines(body, 40).min(12) as f32;
            px(28. + chip_height + lines * 16.)
        }
        TranscriptRow::AssistantTextChunk { text, .. } => {
            let lines = estimate_wrapped_lines(text, 44).clamp(1, 32) as f32;
            px(16. + lines * 18.)
        }
        TranscriptRow::BashExecution { output, .. } => {
            if output.trim().is_empty() {
                px(44.)
            } else {
                let lines = output.lines().take(12).count().max(1) as f32;
                px(52. + lines * 15.)
            }
        }
        TranscriptRow::AssistantError { message, .. } | TranscriptRow::ErrorBanner { message } => {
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
    }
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
}

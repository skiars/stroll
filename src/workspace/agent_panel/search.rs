use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use gpui::{
    AnyElement, App, Context, Entity, HighlightStyle, IntoElement as _, SharedString, StyledText,
    Subscription, Task, Window,
};
use gpui_base::input::{Rope, SearchOptions, SearchSession};
use gpui_component::{
    ActiveTheme as _,
    input::{FindHistoryEntry, SearchHistory, SearchPanel, SearchTarget},
    text::{MarkdownExtensions, RangeHighlight, TextViewState, rendered_markdown_text},
};

use crate::{
    lsp::fenced_markdown,
    workspace::{Palette, find},
};

use super::transcript_view::{AgentTranscriptView, TranscriptRow, escape_literal_markdown};

const SEARCH_REFRESH_DEBOUNCE: Duration = Duration::from_millis(80);
const DOCUMENT_HIGHLIGHT_LIMIT: usize = 5000;

/// Plain-text search highlight ranges for a single non-`TextView` field inside a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum PlainField {
    UserChip(usize),
    BashCommand,
    Primary,
    Secondary,
    Tertiary,
}

/// Per-row highlight map attached to `CachedRowSnapshot` so untouched rows skip re-render.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct RowSearchHighlights {
    pub(super) fields: Vec<(PlainField, Vec<(Range<usize>, bool)>)>,
}

impl RowSearchHighlights {
    pub(super) fn get(&self, field: PlainField) -> &[(Range<usize>, bool)] {
        self.fields
            .iter()
            .find(|(candidate, _)| *candidate == field)
            .map_or(&[], |(_, ranges)| ranges.as_slice())
    }
}

#[derive(Clone, Debug)]
enum SpanTarget {
    Plain {
        pool_key: SharedString,
        field: PlainField,
    },
    TextView {
        cache_key: SharedString,
    },
}

#[derive(Clone, Debug)]
struct SearchSpan {
    row_idx: usize,
    byte_range: Range<usize>,
    target: SpanTarget,
}

#[derive(Clone, Debug)]
struct ActiveSearchMatch {
    row_idx: usize,
    text_view_key: Option<SharedString>,
    local_range: Range<usize>,
}

#[derive(Default)]
pub(super) struct AgentSearchState {
    pub(super) panel: Option<Entity<SearchPanel<AgentTranscriptView>>>,
    panel_subscription: Option<Subscription>,
    last_search_open: bool,
    pub(super) history: Option<Rc<dyn SearchHistory<FindHistoryEntry>>>,
    spans: Vec<SearchSpan>,
    rendered_markdown_cache: HashMap<SharedString, (SharedString, String)>,
    pub(super) text_view_highlights: HashMap<SharedString, Vec<(Range<usize>, bool)>>,
    pub(super) row_highlights: HashMap<SharedString, Arc<RowSearchHighlights>>,
    pub(super) highlighted_text_views: HashSet<SharedString>,
    active_target: Option<ActiveSearchMatch>,
    pub(super) pending_reveal: Option<(SharedString, Range<usize>)>,
    query_options: Option<(bool, SearchOptions)>,
    refresh_task: Option<Task<()>>,
    pub(super) match_count: usize,
    /// Incremented whenever the highlight maps change so pooled rows detect updates cleanly.
    pub(super) generation: u64,
}

impl AgentSearchState {
    pub(super) fn is_open(&self, cx: &App) -> bool {
        self.panel
            .as_ref()
            .is_some_and(|panel| panel.read(cx).is_open())
    }

    pub(super) fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.panel
            .as_ref()
            .is_some_and(|panel| panel.read(cx).has_focus(window, cx))
    }

    pub(super) fn is_composing(&self, cx: &App) -> bool {
        self.panel
            .as_ref()
            .is_some_and(|panel| panel.read(cx).is_composing(cx))
    }

    pub(super) fn clear_for_reset(&mut self) {
        self.spans.clear();
        self.rendered_markdown_cache.clear();
        self.text_view_highlights.clear();
        self.row_highlights.clear();
        self.highlighted_text_views.clear();
        self.active_target = None;
        self.pending_reveal = None;
        self.refresh_task = None;
        self.match_count = 0;
        self.generation = self.generation.wrapping_add(1);
    }

    pub(super) fn clear_highlights(&mut self) {
        self.spans.clear();
        self.rendered_markdown_cache.clear();
        self.text_view_highlights.clear();
        self.row_highlights.clear();
        self.active_target = None;
        self.pending_reveal = None;
        self.query_options = None;
        self.refresh_task = None;
        self.match_count = 0;
        self.generation = self.generation.wrapping_add(1);
    }
}

pub(super) fn render_highlighted_text(
    text: SharedString,
    ranges: &[(Range<usize>, bool)],
    colors: Palette,
) -> AnyElement {
    if ranges.is_empty() {
        return text.into_any_element();
    }
    let len = text.len();
    let passive_bg = colors.accent.opacity(0.22);
    let active_bg = colors.accent.opacity(0.48);
    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = ranges
        .iter()
        .filter(|(r, _)| {
            r.start < r.end
                && r.end <= len
                && text.is_char_boundary(r.start)
                && text.is_char_boundary(r.end)
        })
        .map(|(r, is_active)| {
            let bg = if *is_active { active_bg } else { passive_bg };
            (
                r.clone(),
                HighlightStyle {
                    background_color: Some(bg),
                    ..Default::default()
                },
            )
        })
        .collect();
    if highlights.is_empty() {
        return text.into_any_element();
    }
    highlights.sort_by_key(|(r, _)| (r.start, r.end));
    StyledText::new(text)
        .with_highlights(highlights)
        .into_any_element()
}

pub(super) fn apply_text_view_highlights(
    state: &Entity<TextViewState>,
    ranges: &[(Range<usize>, bool)],
    accent: gpui::Hsla,
    cx: &mut App,
) {
    state.update(cx, |tv, cx| {
        if ranges.is_empty() {
            tv.clear_range_highlights(cx);
            return;
        }
        let rendered = tv.rendered_text();
        let text = rendered.as_str();
        let len = text.len();
        let items: Vec<RangeHighlight> = ranges
            .iter()
            .take(DOCUMENT_HIGHLIGHT_LIMIT)
            .filter(|(r, _)| {
                r.start < r.end
                    && r.end <= len
                    && text.is_char_boundary(r.start)
                    && text.is_char_boundary(r.end)
            })
            .map(|(r, is_active)| {
                let alpha = if *is_active { 0.48 } else { 0.22 };
                RangeHighlight::new(r.clone(), accent.opacity(alpha))
            })
            .collect();
        if items.is_empty() {
            tv.clear_range_highlights(cx);
        } else {
            _ = tv.set_range_highlights(items, cx);
        }
    });
}

fn push_span(
    corpus: &mut String,
    spans: &mut Vec<SearchSpan>,
    row_idx: usize,
    text: &str,
    target: SpanTarget,
) {
    if text.is_empty() {
        return;
    }
    if !corpus.is_empty() {
        corpus.push('\n');
    }
    let start = corpus.len();
    corpus.push_str(text);
    let end = corpus.len();
    spans.push(SearchSpan {
        row_idx,
        byte_range: start..end,
        target,
    });
}

impl AgentTranscriptView {
    pub(in crate::workspace) fn set_find_history(
        &mut self,
        history: Rc<dyn SearchHistory<FindHistoryEntry>>,
        cx: &mut Context<Self>,
    ) {
        self.search.history = Some(history.clone());
        if let Some(panel) = &self.search.panel {
            panel.update(cx, |panel, _| panel.set_history(history));
        }
    }

    pub(in crate::workspace) fn search_panel(
        &self,
    ) -> Option<Entity<SearchPanel<AgentTranscriptView>>> {
        self.search.panel.clone()
    }

    pub(in crate::workspace) fn search_is_open(&self, cx: &App) -> bool {
        self.search.is_open(cx)
    }

    pub(in crate::workspace) fn search_has_focus(&self, window: &Window, cx: &App) -> bool {
        self.search.has_focus(window, cx)
    }

    pub(in crate::workspace) fn search_is_composing(&self, cx: &App) -> bool {
        self.search.is_composing(cx)
    }

    pub(in crate::workspace) fn ensure_search_panel(
        view: &Entity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<SearchPanel<AgentTranscriptView>> {
        if let Some(panel) = view.read(cx).search.panel.clone() {
            return panel;
        }
        let panel = SearchPanel::new(view.clone(), window, cx);
        let history = view.read(cx).search.history.clone();
        if let Some(history) = history {
            panel.update(cx, |panel, _| panel.set_history(history));
        }
        view.update(cx, |this, cx| {
            let open = panel.read(cx).is_open();
            this.search.last_search_open = open;
            let subscription = cx.observe(&panel, |this, panel, cx| {
                let is_open = panel.read(cx).is_open();
                if is_open != this.search.last_search_open {
                    this.search.last_search_open = is_open;
                    let workspace = this.workspace.clone();
                    _ = workspace.update(cx, |ws, cx| {
                        ws.agent_panel.header_view.update(cx, |_, cx| cx.notify());
                        cx.notify();
                    });
                }
            });
            this.search.panel_subscription = Some(subscription);
            this.search.panel = Some(panel.clone());
            cx.notify();
        });
        panel
    }

    pub(in crate::workspace) fn open_find(view: &Entity<Self>, window: &mut Window, cx: &mut App) {
        let panel = Self::ensure_search_panel(view, window, cx);
        let selection = (!panel.read(cx).is_open())
            .then(|| view.read(cx).selected_search_query(cx))
            .flatten();
        panel.update(cx, |panel, cx| {
            panel.open_with_query(selection.as_deref().unwrap_or_default(), window, cx);
        });
    }

    pub(in crate::workspace) fn dismiss_find(
        view: &Entity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(panel) = view.read(cx).search.panel.clone() {
            panel.update(cx, |panel, cx| panel.dismiss(window, cx));
        }
    }

    pub(in crate::workspace) fn step_find_match(view: &Entity<Self>, previous: bool, cx: &mut App) {
        if let Some(panel) = view.read(cx).search.panel.clone()
            && panel.read(cx).is_open()
        {
            panel.update(cx, |panel, cx| panel.step(previous, cx));
        }
    }

    fn selected_search_query(&self, cx: &App) -> Option<String> {
        for entry in self.text_view_cache.values() {
            let selected = entry.state.read(cx).selected_text();
            if !selected.is_empty() && !selected.contains(['\r', '\n']) {
                return Some(selected);
            }
        }
        None
    }

    pub(super) fn schedule_find_refresh(&mut self, cx: &Context<Self>) {
        if self.search.query_options.is_none() || self.search.refresh_task.is_some() {
            return;
        }
        let Some(panel) = self.search.panel.as_ref() else {
            return;
        };
        let panel = panel.downgrade();
        self.search.refresh_task = Some(cx.spawn(async move |view, cx| {
            cx.background_executor()
                .timer(SEARCH_REFRESH_DEBOUNCE)
                .await;
            _ = view.update(cx, |this, _| this.search.refresh_task = None);
            _ = panel.update(cx, |panel, cx| panel.refresh(cx));
        }));
    }

    pub(super) fn refresh_find_immediately(&mut self, cx: &Context<Self>) {
        let Some(panel) = self.search.panel.clone() else {
            return;
        };
        if !panel.read(cx).is_open() {
            return;
        }
        let panel = panel.downgrade();
        self.search.refresh_task = Some(cx.spawn(async move |view, cx| {
            _ = view.update(cx, |this, _| this.search.refresh_task = None);
            _ = panel.update(cx, |panel, cx| panel.refresh(cx));
        }));
    }

    fn cached_or_rendered_markdown(
        &mut self,
        cache_key: &SharedString,
        raw: &SharedString,
        format_source: impl FnOnce(&str) -> String,
        cx: &App,
    ) -> String {
        if let Some(entry) = self.text_view_cache.get(cache_key)
            && entry.text.as_ref() == raw.as_ref()
        {
            return entry.state.read(cx).rendered_text().as_str().to_owned();
        }
        if let Some(entry) = self.text_view_cache.get(cache_key) {
            // For static views (user body / bash output), entry.text holds formatted markdown
            // while entry.raw_text holds the original source.
            match &entry.raw_text {
                super::transcript_view::CachedRawText::Single(cached_raw)
                    if cached_raw.as_ref() == raw.as_ref() =>
                {
                    return entry.state.read(cx).rendered_text().as_str().to_owned();
                }
                _ => {}
            }
        }
        if let Some((cached_raw, rendered)) = self.search.rendered_markdown_cache.get(cache_key)
            && cached_raw.as_ref() == raw.as_ref()
        {
            return rendered.clone();
        }
        let source = format_source(raw.as_ref());
        let rendered = rendered_markdown_text(&source, Arc::new(MarkdownExtensions::default()));
        self.search
            .rendered_markdown_cache
            .insert(cache_key.clone(), (raw.clone(), rendered.clone()));
        rendered
    }

    fn build_search_corpus(&mut self, cx: &App) -> (Rope, Vec<SearchSpan>) {
        let mut corpus = String::new();
        let mut spans = Vec::new();
        let rows = self.rows.clone();
        let mut live_keys = HashSet::new();

        for (row_idx, row) in rows.iter().enumerate() {
            let Some(pool_key) = super::transcript_view::row_pool_key(row) else {
                continue;
            };
            match row {
                // Explicitly skip collapsible rows and transient indicators.
                TranscriptRow::TurnStepsSummary { .. }
                | TranscriptRow::TurnFooter { .. }
                | TranscriptRow::AssistantThinking { .. }
                | TranscriptRow::AssistantToolCall { .. }
                | TranscriptRow::SessionMessage {
                    from_parent: false, ..
                }
                | TranscriptRow::WaitingIndicator => {}

                TranscriptRow::User {
                    item_idx,
                    id,
                    chips,
                    body,
                    ..
                } => {
                    for (cidx, chip) in chips.iter().enumerate() {
                        push_span(
                            &mut corpus,
                            &mut spans,
                            row_idx,
                            &chip.label,
                            SpanTarget::Plain {
                                pool_key: pool_key.clone(),
                                field: PlainField::UserChip(cidx),
                            },
                        );
                    }
                    if !body.trim().is_empty() {
                        let cache_key =
                            SharedString::from(format!("agent-user-body:{id}:{item_idx}"));
                        live_keys.insert(cache_key.clone());
                        let rendered = self.cached_or_rendered_markdown(
                            &cache_key,
                            body,
                            escape_literal_markdown,
                            cx,
                        );
                        push_span(
                            &mut corpus,
                            &mut spans,
                            row_idx,
                            &rendered,
                            SpanTarget::TextView { cache_key },
                        );
                    }
                }
                TranscriptRow::AssistantTextChunk {
                    cache_key, text, ..
                } => {
                    live_keys.insert(cache_key.clone());
                    let rendered =
                        self.cached_or_rendered_markdown(cache_key, text, ToOwned::to_owned, cx);
                    push_span(
                        &mut corpus,
                        &mut spans,
                        row_idx,
                        &rendered,
                        SpanTarget::TextView {
                            cache_key: cache_key.clone(),
                        },
                    );
                }
                TranscriptRow::AssistantError { message, .. } => {
                    push_span(
                        &mut corpus,
                        &mut spans,
                        row_idx,
                        message.as_ref(),
                        SpanTarget::Plain {
                            pool_key,
                            field: PlainField::Primary,
                        },
                    );
                }
                TranscriptRow::Compaction { summary, .. }
                | TranscriptRow::BranchSummary { summary, .. } => {
                    push_span(
                        &mut corpus,
                        &mut spans,
                        row_idx,
                        summary.as_ref(),
                        SpanTarget::Plain {
                            pool_key,
                            field: PlainField::Primary,
                        },
                    );
                }
                TranscriptRow::BashExecution {
                    item_idx,
                    id,
                    command,
                    output,
                    ..
                } => {
                    push_span(
                        &mut corpus,
                        &mut spans,
                        row_idx,
                        command.as_ref(),
                        SpanTarget::Plain {
                            pool_key: pool_key.clone(),
                            field: PlainField::BashCommand,
                        },
                    );
                    if !output.trim().is_empty() {
                        let cache_key =
                            SharedString::from(format!("agent-bash-output:{id}:{item_idx}"));
                        live_keys.insert(cache_key.clone());
                        let rendered = self.cached_or_rendered_markdown(
                            &cache_key,
                            output,
                            |raw| fenced_markdown("", raw),
                            cx,
                        );
                        push_span(
                            &mut corpus,
                            &mut spans,
                            row_idx,
                            &rendered,
                            SpanTarget::TextView { cache_key },
                        );
                    }
                }
                TranscriptRow::Custom {
                    custom_type,
                    content,
                    ..
                } => {
                    push_span(
                        &mut corpus,
                        &mut spans,
                        row_idx,
                        custom_type.as_ref(),
                        SpanTarget::Plain {
                            pool_key: pool_key.clone(),
                            field: PlainField::Secondary,
                        },
                    );
                    push_span(
                        &mut corpus,
                        &mut spans,
                        row_idx,
                        content.as_ref(),
                        SpanTarget::Plain {
                            pool_key,
                            field: PlainField::Primary,
                        },
                    );
                }
                TranscriptRow::SystemNotice { message, .. } => {
                    push_span(
                        &mut corpus,
                        &mut spans,
                        row_idx,
                        message.as_ref(),
                        SpanTarget::Plain {
                            pool_key,
                            field: PlainField::Primary,
                        },
                    );
                }
                TranscriptRow::SubagentCard {
                    title,
                    description,
                    latest_activity,
                    ..
                } => {
                    push_span(
                        &mut corpus,
                        &mut spans,
                        row_idx,
                        title.as_ref(),
                        SpanTarget::Plain {
                            pool_key: pool_key.clone(),
                            field: PlainField::Primary,
                        },
                    );
                    if let Some(desc) = description.as_ref().filter(|d| !d.trim().is_empty()) {
                        push_span(
                            &mut corpus,
                            &mut spans,
                            row_idx,
                            desc.as_ref(),
                            SpanTarget::Plain {
                                pool_key: pool_key.clone(),
                                field: PlainField::Secondary,
                            },
                        );
                    }
                    if let Some(act) = latest_activity.as_ref().filter(|a| !a.trim().is_empty()) {
                        push_span(
                            &mut corpus,
                            &mut spans,
                            row_idx,
                            act.as_ref(),
                            SpanTarget::Plain {
                                pool_key,
                                field: PlainField::Tertiary,
                            },
                        );
                    }
                }
                TranscriptRow::SessionMessage {
                    text,
                    from_parent: true,
                    ..
                } => {
                    push_span(
                        &mut corpus,
                        &mut spans,
                        row_idx,
                        text.as_ref(),
                        SpanTarget::Plain {
                            pool_key,
                            field: PlainField::Primary,
                        },
                    );
                }
            }
        }

        self.search
            .rendered_markdown_cache
            .retain(|key, _| live_keys.contains(key));
        (Rope::from(corpus), spans)
    }

    fn apply_search_matches(&mut self, session: &SearchSession, cx: &mut Context<Self>) {
        let ranges = session.matcher.matched_ranges();
        let active_ix = session.matcher.current();
        let mut next_tv: HashMap<SharedString, Vec<(Range<usize>, bool)>> = HashMap::new();
        let mut next_plain: HashMap<SharedString, Vec<(PlainField, Vec<(Range<usize>, bool)>)>> =
            HashMap::new();
        let mut active_target = None;

        for (match_ix, range) in ranges.iter().enumerate() {
            let is_active = Some(match_ix) == active_ix;
            let first_span = self
                .search
                .spans
                .partition_point(|span| span.byte_range.end <= range.start);
            for span in &self.search.spans[first_span..] {
                if span.byte_range.start >= range.end {
                    break;
                }
                let start = range.start.max(span.byte_range.start) - span.byte_range.start;
                let end = range.end.min(span.byte_range.end) - span.byte_range.start;
                if start >= end {
                    continue;
                }
                let local = start..end;
                if is_active && active_target.is_none() {
                    active_target = Some(ActiveSearchMatch {
                        row_idx: span.row_idx,
                        text_view_key: match &span.target {
                            SpanTarget::TextView { cache_key } => Some(cache_key.clone()),
                            SpanTarget::Plain { .. } => None,
                        },
                        local_range: local.clone(),
                    });
                }
                match &span.target {
                    SpanTarget::TextView { cache_key } => {
                        next_tv
                            .entry(cache_key.clone())
                            .or_default()
                            .push((local, is_active));
                    }
                    SpanTarget::Plain { pool_key, field } => {
                        let fields = next_plain.entry(pool_key.clone()).or_default();
                        if let Some((_, list)) = fields.iter_mut().find(|(f, _)| f == field) {
                            list.push((local, is_active));
                        } else {
                            fields.push((*field, vec![(local, is_active)]));
                        }
                    }
                }
            }
        }

        let next_row_highlights: HashMap<SharedString, Arc<RowSearchHighlights>> = next_plain
            .into_iter()
            .map(|(k, fields)| (k, Arc::new(RowSearchHighlights { fields })))
            .collect();

        let accent = cx.theme().accent;
        let prev_tv = std::mem::take(&mut self.search.highlighted_text_views);
        for key in prev_tv {
            if !next_tv.contains_key(&key)
                && let Some(entry) = self.text_view_cache.get(&key)
            {
                entry
                    .state
                    .update(cx, |tv, cx| tv.clear_range_highlights(cx));
            }
        }
        for (key, ranges) in &next_tv {
            if let Some(entry) = self.text_view_cache.get(key) {
                apply_text_view_highlights(&entry.state, ranges, accent, cx);
            }
            self.search.highlighted_text_views.insert(key.clone());
        }

        let prev_rows: HashSet<SharedString> = self.search.row_highlights.keys().cloned().collect();
        let next_rows: HashSet<SharedString> = next_row_highlights.keys().cloned().collect();
        self.search.text_view_highlights = next_tv;
        self.search.row_highlights = next_row_highlights;
        self.search.active_target = active_target;
        self.search.generation = self.search.generation.wrapping_add(1);

        for key in prev_rows.union(&next_rows) {
            self.invalidate_pooled_row(key, cx);
        }
    }

    fn reveal_active_match(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.search.active_target.clone() else {
            self.search.pending_reveal = None;
            return;
        };
        if target.row_idx >= self.rows.len() {
            self.search.pending_reveal = None;
            return;
        }
        self.list_state.pause_following_tail();

        if let Some(cache_key) = target.text_view_key {
            let on_screen = self.list_state.bounds_for_item(target.row_idx).is_some();
            if on_screen && let Some(entry) = self.text_view_cache.get(&cache_key) {
                self.search.pending_reveal = None;
                let local = target.local_range;
                entry.state.update(cx, |tv, cx| {
                    _ = tv.scroll_to_range(local, None, true, cx);
                });
                self.list_state
                    .navigate_to_reveal_item(target.row_idx, false, true);
            } else {
                // Bring the row into the viewport and reveal the exact line once its TextView mounts.
                self.search.pending_reveal = Some((cache_key, target.local_range));
                self.list_state
                    .navigate_to_reveal_item(target.row_idx, true, true);
            }
        } else {
            self.search.pending_reveal = None;
            self.list_state
                .navigate_to_reveal_item(target.row_idx, true, true);
        }
    }

    fn clear_all_search_highlights(&mut self, cx: &mut Context<Self>) {
        let prev_tv = std::mem::take(&mut self.search.highlighted_text_views);
        for key in prev_tv {
            if let Some(entry) = self.text_view_cache.get(&key) {
                entry
                    .state
                    .update(cx, |tv, cx| tv.clear_range_highlights(cx));
            }
        }
        let prev_rows: Vec<SharedString> = self.search.row_highlights.keys().cloned().collect();
        self.search.clear_highlights();
        for key in prev_rows {
            self.invalidate_pooled_row(&key, cx);
        }
    }

    fn viewport_anchor_byte_offset(&self) -> usize {
        let top_row = self.list_state.logical_scroll_top().item_ix;
        self.search
            .spans
            .iter()
            .find(|span| span.row_idx >= top_row)
            .map_or(0, |span| span.byte_range.start)
    }

    #[cfg(test)]
    pub(crate) fn search_match_count(&self) -> usize {
        self.search.match_count
    }

    #[cfg(test)]
    pub(crate) fn search_active_row(&self) -> Option<usize> {
        self.search.active_target.as_ref().map(|t| t.row_idx)
    }
}

impl SearchTarget for AgentTranscriptView {
    fn has_advanced_find(&self) -> bool {
        true
    }

    fn update_query(&mut self, query: &str, session: &mut SearchSession, cx: &mut Context<Self>) {
        self.search.refresh_task = None;
        let case_insensitive = session.case_insensitive;
        let options = session.options;
        let changed = session.query != query
            || self.search.query_options != Some((case_insensitive, options));
        if session.query != query {
            session.query = query.to_owned();
        }
        self.search.query_options = (!query.is_empty()).then_some((case_insensitive, options));

        if query.is_empty() {
            session
                .matcher
                .update_document(Rope::new(), "", case_insensitive);
            self.clear_all_search_highlights(cx);
            cx.notify();
            return;
        }

        let previous_index = session.matcher.current();
        let (corpus, spans) = self.build_search_corpus(cx);
        self.search.spans = spans;

        if options.regex || options.whole_word {
            let pattern = find::compile(query, case_insensitive, options);
            session.matcher.update_compiled_document(corpus, pattern);
        } else {
            session
                .matcher
                .update_document(corpus, query, case_insensitive);
        }

        if !session.matcher.is_empty() {
            if changed {
                let anchor = self.viewport_anchor_byte_offset();
                session.matcher.update_cursor_by_offset(anchor);
            } else if let Some(prev) = previous_index {
                let target = prev.min(session.matcher.len() - 1);
                let current = session.matcher.current_match_index();
                if target > current {
                    for _ in current..target {
                        session.matcher.next();
                    }
                } else if target < current {
                    for _ in target..current {
                        session.matcher.next_back();
                    }
                }
            }
        }

        self.search.match_count = session.matcher.len();
        self.apply_search_matches(session, cx);
        if changed && !session.matcher.is_empty() {
            self.reveal_active_match(cx);
        }
        cx.notify();
    }

    fn step_match(&mut self, previous: bool, session: &mut SearchSession, cx: &mut Context<Self>) {
        if self.search.refresh_task.is_some() {
            let query = session.query.clone();
            self.update_query(&query, session, cx);
        }
        if previous {
            session.matcher.next_back();
        } else {
            session.matcher.next();
        }
        self.search.match_count = session.matcher.len();
        self.apply_search_matches(session, cx);
        self.reveal_active_match(cx);
        cx.notify();
    }

    fn close_search(&mut self, cx: &mut Context<Self>) {
        self.clear_all_search_highlights(cx);
        cx.notify();
    }

    fn focus_search_target(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            _ = workspace.update(cx, |this, cx| {
                this.focus_agent_transcript(window, cx);
            });
        });
    }

    fn set_search_bar_height(&mut self, height: gpui::Pixels, cx: &mut Context<Self>) {
        let reveal_margin = if height > gpui::px(0.) {
            self.font_size * 3.2
        } else {
            gpui::px(0.)
        };
        self.list_state.set_top_inset(height, reveal_margin);
        cx.notify();
    }
}

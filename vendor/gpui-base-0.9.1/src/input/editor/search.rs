use crate::input::InputModeKind;
use aho_corasick::AhoCorasick;
use gpui::{Context, Window};
use ropey::{LineType, Rope, RopeSlice};
use std::{
    io::{self, Read},
    ops::Range,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use super::{
    InputBaseState, Replace, Search, cursor::CursorSelection, movement::MoveDirection,
    multi_cursor::MAX_MULTI_CURSORS, state::ScrollPadding,
};

pub(super) const ASYNC_SEARCH_THRESHOLD: usize = 64 * 1024;
const MAX_SEARCH_MATCHES: usize = 1_000_000;
const LONG_LINE_REGEX_CHUNK_BYTES: usize = 512 * 1024;
const LONG_LINE_REGEX_OVERLAP_BYTES: usize = 4 * 1024;

struct RopeSliceReader<'a> {
    chunks: ropey::iter::Chunks<'a>,
    current: &'a [u8],
    pos: usize,
}

impl<'a> RopeSliceReader<'a> {
    fn new(slice: RopeSlice<'a>) -> Self {
        Self {
            chunks: slice.chunks(),
            current: &[],
            pos: 0,
        }
    }
}

impl Read for RopeSliceReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while self.pos >= self.current.len() {
            match self.chunks.next() {
                Some(chunk) => {
                    self.current = chunk.as_bytes();
                    self.pos = 0;
                }
                None => return Ok(0),
            }
        }
        let avail = self.current.len() - self.pos;
        let to_copy = avail.min(buf.len());
        buf[..to_copy].copy_from_slice(&self.current[self.pos..self.pos + to_copy]);
        self.pos += to_copy;
        Ok(to_copy)
    }
}

fn scan_aho_corasick_rope(
    query: &AhoCorasick,
    text: &Rope,
    scope: Option<&Range<usize>>,
    cancel: &AtomicBool,
) -> Vec<Range<usize>> {
    let len = text.len();
    let base = scope.map_or(0, |r| r.start.min(len));
    let end = scope.map_or(len, |r| r.end.min(len)).max(base);
    if base >= end {
        return Vec::new();
    }
    let slice = text.slice(base..end);
    let mut ranges = Vec::new();
    for (idx, result) in query
        .stream_find_iter(RopeSliceReader::new(slice))
        .enumerate()
    {
        if (idx & 1023) == 0 && cancel.load(Ordering::Relaxed) {
            break;
        }
        if let Ok(mat) = result {
            let start = base + mat.start();
            let stop = base + mat.end();
            ranges.push(start..stop);
            if ranges.len() >= MAX_SEARCH_MATCHES {
                break;
            }
        }
    }
    ranges
}

fn scan_unicode_regex_rope(
    regex: &regex::Regex,
    raw_query: &str,
    text: &Rope,
    scope: Option<&Range<usize>>,
    cancel: &AtomicBool,
) -> Vec<Range<usize>> {
    let len = text.len();
    let base = scope.map_or(0, |r| text.floor_char_boundary(r.start.min(len)));
    let end = scope
        .map_or(len, |r| text.ceil_char_boundary(r.end.min(len)))
        .max(base);
    if base >= end {
        return Vec::new();
    }
    let scoped = text.slice(base..end);
    if scoped.len() <= ASYNC_SEARCH_THRESHOLD || raw_query.contains('\n') {
        let s = scoped.to_string();
        return regex
            .find_iter(&s)
            .take(MAX_SEARCH_MATCHES)
            .map(|m| base + m.start()..base + m.end())
            .collect();
    }

    let mut ranges = Vec::new();
    let overlap = raw_query
        .len()
        .saturating_mul(4)
        .max(LONG_LINE_REGEX_OVERLAP_BYTES)
        .min(LONG_LINE_REGEX_CHUNK_BYTES / 2);
    let mut line_offset = 0usize;
    for (row, line) in scoped.lines(LineType::LF).enumerate() {
        if (row & 255) == 0 && cancel.load(Ordering::Relaxed) {
            break;
        }
        let line_len = line.len();
        if line_len <= LONG_LINE_REGEX_CHUNK_BYTES {
            let line_str = line.to_string();
            for m in regex.find_iter(&line_str) {
                ranges.push(base + line_offset + m.start()..base + line_offset + m.end());
                if ranges.len() >= MAX_SEARCH_MATCHES {
                    return ranges;
                }
            }
        } else {
            let mut win_start = 0usize;
            let mut next_min_match_start = 0usize;
            while win_start < line_len {
                if cancel.load(Ordering::Relaxed) {
                    return ranges;
                }
                let win_end = line
                    .ceil_char_boundary((win_start + LONG_LINE_REGEX_CHUNK_BYTES).min(line_len));
                let chunk_str = line.slice(win_start..win_end).to_string();
                for m in regex.find_iter(&chunk_str) {
                    let abs_in_line_start = win_start + m.start();
                    let abs_in_line_end = win_start + m.end();
                    if abs_in_line_start >= next_min_match_start {
                        ranges.push(
                            base + line_offset + abs_in_line_start
                                ..base + line_offset + abs_in_line_end,
                        );
                        next_min_match_start = abs_in_line_end;
                        if ranges.len() >= MAX_SEARCH_MATCHES {
                            return ranges;
                        }
                    }
                }
                if win_end >= line_len {
                    break;
                }
                let next_start = line.floor_char_boundary(win_end.saturating_sub(overlap));
                win_start = next_start.max(line.ceil_char_boundary(win_start + 1));
            }
        }
        line_offset += line_len;
    }
    ranges
}

/// Options shared by the Find controls and the application's pattern compiler.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    pub whole_word: bool,
    pub regex: bool,
}

type Scan = dyn Fn(&str, Option<&Range<usize>>) -> Result<Vec<Range<usize>>, String> + Send + Sync;
type ScanRope = dyn Fn(&Rope, Option<&Range<usize>>, &AtomicBool) -> Result<Vec<Range<usize>>, String>
    + Send
    + Sync;
type Expand = dyn Fn(&str, &[Range<usize>], &str) -> Result<Vec<String>, String> + Send + Sync;
type ExpandRope = dyn Fn(&Rope, &[Range<usize>], &str) -> Result<Vec<String>, String> + Send + Sync;

/// A compiled pattern and its replacement expander.
#[derive(Clone)]
pub struct CompiledSearch {
    scan: Arc<Scan>,
    scan_rope: Option<Arc<ScanRope>>,
    expand: Arc<Expand>,
    expand_rope: Option<Arc<ExpandRope>>,
}

impl CompiledSearch {
    pub fn new(
        scan: impl Fn(&str, Option<&Range<usize>>) -> Result<Vec<Range<usize>>, String>
        + Send
        + Sync
        + 'static,
        expand: impl Fn(&str, &[Range<usize>], &str) -> Result<Vec<String>, String>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self {
            scan: Arc::new(scan),
            scan_rope: None,
            expand: Arc::new(expand),
            expand_rope: None,
        }
    }

    pub fn with_rope_scanner(
        mut self,
        scan_rope: impl Fn(
            &Rope,
            Option<&Range<usize>>,
            &AtomicBool,
        ) -> Result<Vec<Range<usize>>, String>
        + Send
        + Sync
        + 'static,
        expand_rope: impl Fn(&Rope, &[Range<usize>], &str) -> Result<Vec<String>, String>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.scan_rope = Some(Arc::new(scan_rope));
        self.expand_rope = Some(Arc::new(expand_rope));
        self
    }
}

impl std::fmt::Debug for CompiledSearch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("CompiledSearch")
    }
}

pub type SearchCompiler = fn(&str, bool, SearchOptions) -> Result<CompiledSearch, String>;

type MatchRanges = Rc<dyn Fn(&str) -> Vec<Range<usize>>>;

#[derive(Clone)]
struct SearchPattern(MatchRanges);

impl std::fmt::Debug for SearchPattern {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SearchPattern")
    }
}

/// Stateful, presentation-independent search engine used by text inputs.
#[derive(Debug, Clone)]
pub struct SearchMatcher {
    text: Rope,
    raw_query: String,
    pub query: Option<AhoCorasick>,
    unicode_query: Option<regex::Regex>,
    pattern: Option<SearchPattern>,
    advanced: Option<CompiledSearch>,
    compile_error: Option<String>,
    scan_error: Option<String>,
    scope: Option<Range<usize>>,
    matched_ranges: Rc<Vec<Range<usize>>>,
    current_match_ix: usize,
    replacing: bool,
    dirty_query: bool,
    scanned_revision: Option<u64>,
    generation: u64,
    cancel: Arc<AtomicBool>,
    searching: bool,
}

/// One search over an input: the query, how the built-in panel shows it, and
/// its matches. Read it through [`InputBaseState::search_session`]; it is
/// written only through the input state's search methods, and it grows, so
/// build it with `Default` and do not destructure it exhaustively.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SearchSession {
    /// The built-in search panel is showing.
    pub open: bool,
    pub replace_mode: bool,
    pub case_insensitive: bool,
    pub query: String,
    pub options: SearchOptions,
    pub in_selection: bool,
    selection_scope: Option<Range<usize>>,
    replacement_failure: Option<(String, String)>,
    pub replacement: String,
    pub anchor_offset: Option<usize>,
    pub matcher: SearchMatcher,
    /// A search is in progress and its matches are highlighted: the panel is
    /// open, or a query was set without it and not closed since.
    active: bool,
}

impl Default for SearchSession {
    fn default() -> Self {
        Self {
            open: false,
            active: false,
            replace_mode: false,
            case_insensitive: true,
            query: String::new(),
            options: SearchOptions::default(),
            in_selection: false,
            selection_scope: None,
            replacement_failure: None,
            replacement: String::new(),
            anchor_offset: None,
            matcher: SearchMatcher::new(),
        }
    }
}

impl SearchSession {
    pub fn is_searching(&self) -> bool {
        self.matcher.searching
    }

    pub(crate) fn open(&mut self, replace_mode: bool, replaceable: bool) {
        self.open = true;
        self.active = true;
        self.replace_mode = replace_mode && replaceable;
    }

    /// Start a search without the built-in panel. A custom search UI drives
    /// the session through [`InputBaseState::set_search_query`], and the
    /// editor highlights the matches the same way it does for the panel.
    pub(crate) fn activate(&mut self) {
        self.active = true;
    }

    pub(crate) fn close(&mut self) {
        self.open = false;
        self.active = false;
    }

    /// Whether a search is in progress: the built-in panel is open, or a
    /// query was set without it and [`InputBaseState::close_search`] has not
    /// run since. Matches are highlighted while this holds.
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// The last failed replacement for this template and search snapshot.
    pub fn replacement_failure(&self, replacement: &str) -> Option<&str> {
        self.replacement_failure
            .as_ref()
            .filter(|(template, _)| template == replacement)
            .map(|(_, error)| error.as_str())
    }

    pub(crate) fn set_query_pending(&mut self, query: impl Into<String>, case_insensitive: bool) {
        let query = query.into();
        if self.query == query && self.case_insensitive == case_insensitive {
            return;
        }

        self.query = query;
        self.case_insensitive = case_insensitive;
        self.matcher
            .set_query_pending(&self.query, case_insensitive);
    }
}

impl<M: InputModeKind> InputBaseState<M> {
    /// Open the search session, or re-invoke it if it is already open.
    ///
    /// This is not idempotent: every call advances
    /// [`InputBaseState::search_activation_revision`], and the presentation
    /// layer answers that by re-focusing the search field and selecting its
    /// contents, the same as pressing the shortcut a second time. Call it from
    /// an action or another user gesture, never from a render pass or an
    /// observer that runs every frame — that would re-select the field under
    /// the user on every frame and make it impossible to type.
    pub fn open_search(&mut self, replace_mode: bool, cx: &mut Context<Self>) {
        if !self.searchable {
            return;
        }
        self.search_activation_revision = self.search_activation_revision.wrapping_add(1);
        self.search_session
            .open(replace_mode, self.is_replaceable());
        let selected = if self.has_advanced_find() {
            if let Some(selection) = self.explicit_search_selection() {
                self.search_session.selection_scope = Some(selection.clone());
                self.text.slice(selection).to_string()
            } else {
                String::new()
            }
        } else {
            self.selected_text().to_string()
        };
        let query = if selected.is_empty() {
            self.search_session.query.clone()
        } else {
            selected
        };
        let query_changed = query != self.search_session.query;
        // A retained query resumes its previous occurrence. Only a new query
        // is anchored to the current viewport.
        self.search_session.anchor_offset = if query_changed {
            self.last_layout
                .as_ref()
                .map(|layout| layout.visible_range_offset.start)
        } else {
            None
        };
        let case_insensitive = self.search_session.case_insensitive;
        self.update_find_query(query, case_insensitive, self.search_session.options);
        self.sync_search_matcher(cx);
        if query_changed
            && !self.search_session.matcher.searching
            && let Some(anchor) = self.search_session.anchor_offset.take()
        {
            self.search_session.matcher.update_cursor_by_offset(anchor);
        }
        cx.notify();
    }

    pub fn search_session(&self) -> &SearchSession {
        &self.search_session
    }

    /// A counter that advances every time [`InputBaseState::open_search`] runs,
    /// including while the session is already open.
    ///
    /// Re-invoking search leaves the session itself identical, so a presentation
    /// layer that decides what to rebuild by comparing session state cannot see
    /// the second request. Fold this into that comparison to notice it.
    pub fn search_activation_revision(&self) -> u64 {
        self.search_activation_revision
    }

    /// Consume the explicit focus request once, even if the panel is remounted later.
    #[doc(hidden)]
    pub fn take_search_focus_request(&self) -> bool {
        let revision = self.search_activation_revision();
        self.presented_search_activation_revision.replace(revision) != revision
    }

    #[doc(hidden)]
    pub fn set_search_replace_mode(&mut self, replace_mode: bool, cx: &mut Context<Self>) {
        self.search_session.replace_mode = replace_mode && self.is_replaceable();
        cx.notify();
    }

    /// Returns true if the search panel can replace the matches.
    ///
    /// This is false when the input is not `replaceable`, or when it is
    /// `disabled` or `readonly`.
    pub fn is_replaceable(&self) -> bool {
        self.replaceable && self.is_editable()
    }

    /// Set the search query and highlight its matches.
    ///
    /// This is the entry point for a custom search UI: it needs neither
    /// `searchable` nor the built-in panel. Navigate the matches with
    /// [`InputBaseState::next_search_match`] and
    /// [`InputBaseState::previous_search_match`], read the count and the
    /// current index from [`InputBaseState::search_session`], and end the
    /// search with [`InputBaseState::close_search`].
    ///
    /// A changed query or case mode starts at the current viewport. Setting
    /// the same query and case mode again retains the current occurrence.
    pub fn set_search_query(
        &mut self,
        query: impl Into<String>,
        case_insensitive: bool,
        cx: &mut Context<Self>,
    ) {
        self.set_find_query(query, case_insensitive, self.search_session.options, cx);
    }

    /// Opt in to advanced source Find with the application's query semantics.
    pub fn set_search_compiler(&mut self, compiler: SearchCompiler) {
        self.search_compiler = Some(compiler);
    }

    pub fn has_advanced_find(&self) -> bool {
        self.search_compiler.is_some()
    }

    /// Select all current search matches as multiple cursors (non-Vim code editors only).
    pub fn select_all_search_matches(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.supports_multi_cursor() {
            return false;
        }
        let ranges = self.search_session.matcher.matched_ranges();
        if ranges.is_empty() {
            return false;
        }

        let count = ranges.len().min(MAX_MULTI_CURSORS);
        let active_ix = self
            .search_session
            .matcher
            .current_match_index()
            .min(count - 1);

        self.push_selection_history();
        self.reset_multi_cursor_modes();
        self.undo_manager.break_transaction_coalescing();
        self.find_generated_selection = None;
        self.selected_word_range = None;
        self.cursor_line_end_affinity = false;

        let mut selections = Vec::with_capacity(count);
        let active_range = &ranges[active_ix];
        let mut active_sel = CursorSelection::new(
            self.selections.generate_id(),
            active_range.start,
            active_range.end,
        );
        active_sel.column_anchor = self.preferred_column_for(active_range.end);
        selections.push(active_sel);

        for (ix, range) in ranges.iter().take(count).enumerate() {
            if ix == active_ix {
                continue;
            }
            let mut sel =
                CursorSelection::new(self.selections.generate_id(), range.start, range.end);
            sel.column_anchor = self.preferred_column_for(range.end);
            selections.push(sel);
        }

        self.selections.replace_all(selections);
        self.selections.merge_overlapping();
        let reveal_offset = self.active_selection().cursor_offset();
        self.scroll_to(reveal_offset, None, cx);
        self.pause_blink_cursor(cx);
        cx.notify();
        true
    }

    pub fn explicit_search_selection(&self) -> Option<Range<usize>> {
        let range = self.selected_range();
        (!range.is_empty()
            && self.selection_endpoints().nth(1).is_none()
            && self.find_generated_selection.as_ref() != Some(&range))
        .then_some(range)
    }

    pub fn is_selecting_text(&self) -> bool {
        self.selecting
    }

    pub fn can_find_in_selection(&self) -> bool {
        self.explicit_search_selection().is_some() || self.search_session.selection_scope.is_some()
    }

    pub fn set_find_in_selection(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if enabled && let Some(selection) = self.explicit_search_selection() {
            self.search_session.selection_scope = Some(selection);
        }
        self.search_session.in_selection = enabled;
        self.search_session.replacement_failure = None;
        self.sync_search_matcher(cx);
        cx.notify();
    }

    pub(super) fn adjust_search_scope(&mut self, replaced: &Range<usize>, inserted: usize) {
        let Some(scope) = self.search_session.selection_scope.as_mut() else {
            return;
        };
        if replaced.start > scope.end || (!replaced.is_empty() && replaced.start == scope.end) {
            return;
        }
        if inserted == 0 && replaced.start <= scope.start && replaced.end >= scope.end {
            self.search_session.selection_scope = None;
            return;
        }
        let map = |offset: usize, end: bool| {
            if offset < replaced.start || (offset == replaced.start && !end) {
                offset
            } else if offset >= replaced.end {
                offset - replaced.len() + inserted
            } else if end {
                replaced.start + inserted
            } else {
                replaced.start
            }
        };
        *scope = map(scope.start, false)..map(scope.end, true);
    }

    pub fn set_find_query(
        &mut self,
        query: impl Into<String>,
        case_insensitive: bool,
        options: SearchOptions,
        cx: &mut Context<Self>,
    ) {
        let query = query.into();
        let query_changed = query != self.search_session.query
            || case_insensitive != self.search_session.case_insensitive
            || options != self.search_session.options;
        self.search_session.anchor_offset = if query_changed {
            self.last_layout
                .as_ref()
                .map(|layout| layout.visible_range_offset.start)
        } else {
            None
        };
        self.search_session.activate();
        self.update_find_query(query, case_insensitive, options);
        self.sync_search_matcher(cx);
        if query_changed
            && !self.search_session.matcher.searching
            && let Some(anchor) = self.search_session.anchor_offset.take()
        {
            self.search_session.matcher.update_cursor_by_offset(anchor);
        }
        cx.notify();
    }

    fn update_find_query(&mut self, query: String, case_insensitive: bool, options: SearchOptions) {
        let session = &mut self.search_session;
        if let Some(compiler) = self.search_compiler {
            if session.query == query
                && session.case_insensitive == case_insensitive
                && session.options == options
            {
                return;
            }
            session.replacement_failure = None;
            session.query = query;
            session.case_insensitive = case_insensitive;
            session.options = options;
            let compiled = if session.query.is_empty() {
                Ok(None)
            } else {
                compiler(&session.query, case_insensitive, options).map(Some)
            };
            session.matcher.set_compiled_pending(&self.text, compiled);
        } else {
            session.set_query_pending(query, case_insensitive);
        }
    }

    /// Seed Find with a caller-provided pattern. The next change to the query
    /// or case option resumes the built-in literal matcher.
    pub fn set_search_pattern(
        &mut self,
        query: String,
        case_insensitive: bool,
        matches: impl Fn(&str) -> Vec<Range<usize>> + 'static,
        cx: &mut Context<Self>,
    ) {
        self.set_search_query(query, case_insensitive, cx);
        self.search_session.matcher.advanced = None;
        self.search_session.matcher.compile_error = None;
        self.search_session.matcher.pattern = Some(SearchPattern(Rc::new(matches)));
        self.search_session.matcher.update_matches();
        if let Some(anchor) = self.search_session.anchor_offset {
            self.search_session.matcher.update_cursor_by_offset(anchor);
        }
        cx.notify();
    }

    /// End the search: hide the built-in panel and the match highlights. The
    /// query is kept so the next [`InputBaseState::open_search`] resumes it.
    pub fn close_search(&mut self, cx: &mut Context<Self>) {
        self.search_session.matcher.cancel_async();
        self.search_session.close();
        self.take_search_focus_request();
        self.set_top_scroll_inset(gpui::px(0.), cx);
        cx.notify();
    }

    pub fn next_search_match(&mut self, cx: &mut Context<Self>) -> Option<Range<usize>> {
        self.sync_search_matcher(cx);
        let range = self.search_session.matcher.next()?;
        self.select_search_match(&range, false, cx);
        Some(range)
    }

    pub fn previous_search_match(&mut self, cx: &mut Context<Self>) -> Option<Range<usize>> {
        self.sync_search_matcher(cx);
        let range = self.search_session.matcher.next_back()?;
        self.select_search_match(&range, true, cx);
        Some(range)
    }

    /// Navigate from the editor selection and reopen a retained Find without
    /// moving keyboard focus away from the editor.
    #[doc(hidden)]
    pub fn navigate_search_from_editor(&mut self, previous: bool, cx: &mut Context<Self>) -> bool {
        if !self.searchable || self.search_session.query.is_empty() {
            return false;
        }
        self.sync_search_matcher(cx);
        let ranges = self.search_session.matcher.matched_ranges();
        if ranges.is_empty() {
            return false;
        }
        let selection = self.selected_range();
        let index = if previous {
            ranges
                .partition_point(|range| range.end <= selection.start)
                .checked_sub(1)
                .unwrap_or(ranges.len() - 1)
        } else {
            ranges.partition_point(|range| range.start < selection.end) % ranges.len()
        };
        if !self.search_session.open {
            self.search_session.open(false, self.is_replaceable());
            self.search_session.anchor_offset = None;
        }
        self.search_session.matcher.current_match_ix = index;
        self.select_search_match(&ranges[index], previous, cx);
        true
    }

    /// Navigate from a modal caret without turning the match into a selection.
    #[doc(hidden)]
    pub fn modal_search_match(
        &mut self,
        origin: usize,
        previous: bool,
        count: usize,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        if self.search_session.query.is_empty() {
            return None;
        }
        self.search_session.activate();
        self.sync_search_matcher(cx);
        let matcher = &mut self.search_session.matcher;
        let ranges = matcher.matched_ranges();
        let len = ranges.len();
        if len == 0 {
            return None;
        }

        let steps = count.saturating_sub(1) % len;
        let index = if previous {
            (ranges.partition_point(|range| range.start < origin) + len - 1 - steps) % len
        } else {
            (ranges.partition_point(|range| range.start <= origin) + steps) % len
        };
        let start = ranges[index].start;
        matcher.current_match_ix = index;
        cx.notify();
        Some(start)
    }

    fn select_search_match(
        &mut self,
        range: &Range<usize>,
        reversed: bool,
        cx: &mut Context<Self>,
    ) {
        self.set_selected_range_with_direction(range.clone(), reversed, cx);
        self.find_generated_selection = Some(self.selected_range());
        // Match order does not describe viewport direction after a manual
        // scroll. Always allow search navigation to reveal the active match.
        self.scroll_to_with_padding(self.cursor(), None, ScrollPadding::SurroundingLines, cx);
        self.animate_pending_scroll();
    }

    /// Replace the current match and move on to the next one. Returns whether
    /// there was a match to replace.
    pub fn replace_current_search_match(
        &mut self,
        replacement: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_replaceable() {
            return false;
        }
        self.sync_search_matcher(cx);
        let matcher = &self.search_session.matcher;
        let Some(range) = matcher
            .matched_ranges()
            .get(matcher.current_match_index())
            .cloned()
        else {
            return false;
        };
        if !self.can_edit_ranges(std::slice::from_ref(&range), cx) {
            return false;
        }
        let Some(mut replacements) =
            self.expand_search_replacements(std::slice::from_ref(&range), replacement, cx)
        else {
            return false;
        };
        let Some(replacement) = replacements.pop() else {
            return false;
        };
        let range_utf16 = self.range_to_utf16(&range);
        self.replace_text_in_range_silent(Some(range_utf16), &replacement, window, cx);
        self.sync_search_matcher(cx);
        // Start after the inserted text, even if that text still matches.
        let end = self.cursor();
        let matcher = &mut self.search_session.matcher;
        let next = matcher
            .matched_ranges
            .partition_point(|candidate| candidate.start < end);
        matcher.current_match_ix = if next < matcher.len() { next } else { 0 };
        if let Some(offset) = matcher
            .matched_ranges
            .get(matcher.current_match_ix)
            .map(|range| range.end)
        {
            self.scroll_to_with_padding(offset, None, ScrollPadding::SurroundingLines, cx);
        }
        true
    }

    /// Replace every match. Returns how many were replaced.
    pub fn replace_all_search_matches(
        &mut self,
        replacement: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        if !self.is_replaceable() {
            return 0;
        }
        self.sync_search_matcher(cx);
        let ranges: Vec<_> = self
            .search_session
            .matcher
            .matched_ranges()
            .iter()
            .filter(|range| self.can_edit_ranges(std::slice::from_ref(range), cx))
            .cloned()
            .collect();
        let Some(replacements) = self.expand_search_replacements(&ranges, replacement, cx) else {
            return 0;
        };
        let edits: Vec<_> = ranges.into_iter().zip(replacements).collect();
        if edits.is_empty() {
            return 0;
        }
        self.search_session.matcher.begin_replacement();
        let count = edits.len();
        self.apply_editor_edits(&edits, true, window, cx);
        self.scroll_to(0, Some(MoveDirection::Down), cx);
        count
    }

    fn expand_search_replacements(
        &mut self,
        ranges: &[Range<usize>],
        replacement: &str,
        cx: &mut Context<Self>,
    ) -> Option<Vec<String>> {
        let session = &mut self.search_session;
        session.replacement_failure = None;
        match session.matcher.replacements(ranges, replacement) {
            Ok(replacements) => Some(replacements),
            Err(error) => {
                session.replacement_failure = Some((replacement.to_owned(), error));
                cx.notify();
                None
            }
        }
    }

    /// Keep the matches in step with an edit. A closed search skips the scan:
    /// it copies and searches the whole document, and nothing reads the
    /// matches until the search is resumed or navigated, which sync first.
    pub(super) fn update_search(&mut self, cx: &mut Context<Self>) {
        if !self.search_session.is_active() {
            self.search_session.matcher.dirty_query = true;
            return;
        }
        self.search_session.replacement_failure = None;
        self.sync_search_matcher(cx);
    }

    /// Recompute the matches if the text changed since the last scan.
    fn sync_search_matcher(&mut self, cx: &mut Context<Self>) {
        let scope = if self.search_session.in_selection {
            Some(self.search_session.selection_scope.clone().unwrap_or(0..0))
        } else {
            None
        };
        let revision = self.document_revision;
        let matcher = &mut self.search_session.matcher;
        if matcher.scanned_revision == Some(revision)
            && !matcher.dirty_query
            && matcher.scope == scope
        {
            matcher.replacing = false;
            return;
        }
        matcher.text = self.text.clone();
        matcher.scope = scope.clone();
        matcher.dirty_query = false;
        matcher.scanned_revision = Some(revision);
        matcher.cancel_async();
        matcher.generation = matcher.generation.wrapping_add(1);
        let generation = matcher.generation;

        if matcher.pattern.is_some() || self.text.len() <= ASYNC_SEARCH_THRESHOLD {
            matcher.update_matches();
            return;
        }

        let has_work = !matcher.scope.as_ref().is_some_and(Range::is_empty)
            && (matcher.advanced.is_some()
                || matcher.unicode_query.is_some()
                || matcher.query.is_some());
        if !has_work {
            matcher.scan_error = None;
            matcher.matched_ranges = Rc::new(Vec::new());
            matcher.current_match_ix = 0;
            matcher.replacing = false;
            return;
        }

        let cancel = Arc::new(AtomicBool::new(false));
        matcher.cancel = cancel.clone();
        matcher.searching = true;
        matcher.scan_error = None;
        matcher.matched_ranges = Rc::new(Vec::new());
        matcher.current_match_ix = 0;

        let text = self.text.clone();
        let raw_query = matcher.raw_query.clone();
        let advanced = matcher.advanced.clone();
        let unicode_query = matcher.unicode_query.clone();
        let query = matcher.query.clone();

        let scan_task = cx.background_executor().spawn(async move {
            let mut ranges = Vec::new();
            let mut scan_error = None;
            if let Some(pattern) = &advanced {
                let res = if let Some(scan_rope) = &pattern.scan_rope {
                    scan_rope(&text, scope.as_ref(), &cancel)
                } else {
                    (pattern.scan)(&text.to_string(), scope.as_ref())
                };
                match res {
                    Ok(matches) => ranges = matches,
                    Err(error) => scan_error = Some(error),
                }
            } else if let Some(regex) = &unicode_query {
                ranges = scan_unicode_regex_rope(regex, &raw_query, &text, scope.as_ref(), &cancel);
            } else if let Some(ac) = &query {
                ranges = scan_aho_corasick_rope(ac, &text, scope.as_ref(), &cancel);
            }
            (ranges, scan_error)
        });

        cx.spawn(async move |this, cx| {
            let (ranges, scan_error) = scan_task.await;
            _ = this.update(cx, |state, cx| {
                if state.search_session.matcher.generation != generation {
                    return;
                }
                let anchor = state.search_session.anchor_offset.take();
                let matcher = &mut state.search_session.matcher;
                matcher.searching = false;
                matcher.scan_error = scan_error;
                matcher.matched_ranges = Rc::new(ranges);
                if let Some(anchor) = anchor {
                    matcher.update_cursor_by_offset(anchor);
                } else if !matcher.replacing || matcher.is_empty() {
                    matcher.current_match_ix = 0;
                } else {
                    matcher.current_match_ix = matcher.current_match_ix.min(matcher.len() - 1);
                }
                matcher.replacing = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// An input that is not `searchable` leaves the shortcut to its
    /// ancestors, so a custom search UI can take it.
    pub(super) fn on_action_search(&mut self, _: &Search, _: &mut Window, cx: &mut Context<Self>) {
        if !self.searchable {
            cx.propagate();
            return;
        }
        self.open_search(false, cx);
    }

    pub(super) fn on_action_replace(
        &mut self,
        _: &Replace,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.searchable {
            cx.propagate();
            return;
        }
        self.open_search(true, cx);
    }
}

impl Default for SearchMatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl SearchMatcher {
    pub fn new() -> Self {
        Self {
            text: "".into(),
            raw_query: String::new(),
            query: None,
            unicode_query: None,
            pattern: None,
            advanced: None,
            compile_error: None,
            scan_error: None,
            scope: None,
            matched_ranges: Rc::new(Vec::new()),
            current_match_ix: 0,
            replacing: false,
            dirty_query: false,
            scanned_revision: None,
            generation: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            searching: false,
        }
    }

    fn cancel_async(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.searching = false;
    }

    /// Update the source text and recompute matches.
    pub fn update(&mut self, text: &Rope) {
        self.update_scoped(text, None);
    }

    fn update_scoped(&mut self, text: &Rope, scope: Option<Range<usize>>) {
        if self.text.len() == text.len() && self.text.eq(text) && self.scope == scope {
            self.replacing = false;
            return;
        }
        self.text = text.clone();
        self.scope = scope;
        self.dirty_query = false;
        self.scanned_revision = None;
        self.cancel_async();
        self.generation = self.generation.wrapping_add(1);
        self.update_matches();
    }

    fn set_query_pending(&mut self, query: &str, case_insensitive: bool) {
        self.raw_query = query.to_owned();
        self.pattern = None;
        self.advanced = None;
        self.compile_error = None;
        self.unicode_query = if !query.is_empty() && case_insensitive {
            regex::RegexBuilder::new(&regex::escape(query))
                .case_insensitive(true)
                .build()
                .ok()
        } else {
            None
        };
        self.query = (!query.is_empty() && self.unicode_query.is_none()).then(|| {
            // Keep the literal matcher as a fallback if the regex size limit
            // rejects a large query.
            AhoCorasick::builder()
                .ascii_case_insensitive(case_insensitive)
                .build([query])
                .expect("failed to build input search query")
        });
        self.dirty_query = true;
    }

    pub fn update_query(&mut self, query: &str, case_insensitive: bool) {
        self.set_query_pending(query, case_insensitive);
        self.dirty_query = false;
        self.scanned_revision = None;
        self.update_matches();
    }

    fn set_compiled_pending(
        &mut self,
        text: &Rope,
        compiled: Result<Option<CompiledSearch>, String>,
    ) {
        self.text = text.clone();
        self.raw_query.clear();
        self.pattern = None;
        self.query = None;
        self.unicode_query = None;
        (self.advanced, self.compile_error) = match compiled {
            Ok(pattern) => (pattern, None),
            Err(error) => (None, Some(error)),
        };
        self.dirty_query = true;
    }

    pub fn error(&self) -> Option<&str> {
        self.compile_error.as_deref().or(self.scan_error.as_deref())
    }

    pub fn replacement_error(&self, replacement: &str) -> Option<String> {
        self.replacements(&[], replacement).err()
    }

    fn replacements(
        &self,
        ranges: &[Range<usize>],
        replacement: &str,
    ) -> Result<Vec<String>, String> {
        if let Some(error) = self.error() {
            return Err(error.to_owned());
        }
        if let Some(pattern) = &self.advanced {
            if let Some(expand_rope) = &pattern.expand_rope {
                return expand_rope(&self.text, ranges, replacement);
            }
            let text = if ranges.is_empty() {
                String::new()
            } else {
                self.text.to_string()
            };
            return (pattern.expand)(&text, ranges, replacement);
        }
        Ok(vec![replacement.to_owned(); ranges.len()])
    }

    /// Update the rendered text and the literal query in a single scan.
    pub fn update_document(&mut self, text: Rope, query: &str, case_insensitive: bool) {
        self.text = text;
        self.update_query(query, case_insensitive);
    }

    /// Set a compiled query for an external target that scans on the UI thread.
    #[doc(hidden)]
    pub fn update_compiled_document(
        &mut self,
        text: Rope,
        mut pattern: Result<CompiledSearch, String>,
    ) {
        if let Ok(pattern) = &mut pattern {
            pattern.scan_rope = None;
        }
        self.set_compiled_pending(&text, pattern.map(Some));
        self.dirty_query = false;
        self.scanned_revision = None;
        self.update_matches();
    }

    pub fn matched_ranges(&self) -> Rc<Vec<Range<usize>>> {
        self.matched_ranges.clone()
    }

    pub fn current_match_index(&self) -> usize {
        self.current_match_ix
    }

    /// The index of the current match into [`SearchMatcher::matched_ranges`],
    /// `None` while there is no match.
    pub fn current(&self) -> Option<usize> {
        (!self.is_empty()).then_some(self.current_match_ix)
    }

    pub fn len(&self) -> usize {
        self.matched_ranges.len()
    }

    pub fn is_empty(&self) -> bool {
        self.matched_ranges.is_empty()
    }

    /// `2/5`: the current match and the total, `0/0` without matches.
    pub fn label(&self) -> String {
        match self.current() {
            Some(ix) => format!("{}/{}", ix + 1, self.len()),
            None => "0/0".into(),
        }
    }

    fn has_next_without_wrap(&self) -> bool {
        self.current_match_ix < self.matched_ranges.len().saturating_sub(1)
    }

    pub fn update_cursor_by_offset(&mut self, offset: usize) {
        if self.matched_ranges.is_empty() {
            self.current_match_ix = 0;
            return;
        }
        let ix = self.matched_ranges.partition_point(|r| r.end < offset);
        self.current_match_ix = ix.min(self.matched_ranges.len() - 1);
    }

    /// Preserve the current logical match while a replacement mutates text.
    fn begin_replacement(&mut self) {
        self.replacing = true;
    }

    #[cfg(test)]
    fn set_current_match_index(&mut self, index: usize) {
        self.current_match_ix = index.min(self.matched_ranges.len().saturating_sub(1));
    }

    fn next_index(&self) -> Option<usize> {
        if self.is_empty() {
            None
        } else if self.has_next_without_wrap() {
            Some(self.current_match_ix + 1)
        } else {
            Some(0)
        }
    }

    fn update_matches(&mut self) {
        let mut ranges = Vec::new();
        self.scan_error = None;
        let never_cancel = AtomicBool::new(false);
        if let Some(pattern) = &self.advanced {
            if !self.scope.as_ref().is_some_and(Range::is_empty) {
                let res = if let Some(scan_rope) = &pattern.scan_rope {
                    scan_rope(&self.text, self.scope.as_ref(), &never_cancel)
                } else {
                    (pattern.scan)(&self.text.to_string(), self.scope.as_ref())
                };
                match res {
                    Ok(matches) => ranges = matches,
                    Err(error) => self.scan_error = Some(error),
                }
            }
        } else if let Some(pattern) = &self.pattern {
            ranges = (pattern.0)(&self.text.to_string());
        } else if let Some(query) = &self.unicode_query {
            ranges = scan_unicode_regex_rope(
                query,
                &self.raw_query,
                &self.text,
                self.scope.as_ref(),
                &never_cancel,
            );
        } else if let Some(query) = &self.query {
            ranges = scan_aho_corasick_rope(query, &self.text, self.scope.as_ref(), &never_cancel);
        }
        self.matched_ranges = Rc::new(ranges);
        if !self.replacing || self.is_empty() {
            self.current_match_ix = 0;
        } else {
            self.current_match_ix = self.current_match_ix.min(self.len() - 1);
        }
        self.replacing = false;
    }
}

impl Iterator for SearchMatcher {
    type Item = Range<usize>;

    fn next(&mut self) -> Option<Self::Item> {
        let ix = self.next_index()?;
        self.current_match_ix = ix;
        self.matched_ranges.get(ix).cloned()
    }
}

impl DoubleEndedIterator for SearchMatcher {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.is_empty() {
            return None;
        }
        if self.current_match_ix == 0 {
            self.current_match_ix = self.len();
        }
        self.current_match_ix -= 1;
        self.matched_ranges.get(self.current_match_ix).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_navigates_and_preserves_replacement_position() {
        let mut matcher = SearchMatcher::new();
        matcher.update(&Rope::from("foo FOO foo"));
        matcher.update_query("foo", true);
        assert_eq!(&*matcher.matched_ranges(), &[0..3, 4..7, 8..11]);
        assert_eq!(matcher.next(), Some(4..7));
        assert_eq!(matcher.next_back(), Some(0..3));

        matcher.set_current_match_index(2);
        matcher.begin_replacement();
        matcher.update(&Rope::from("foo FOO bar"));
        assert_eq!(matcher.current_match_index(), 1);
    }

    #[test]
    fn next_wraps_to_start() {
        let mut matcher = SearchMatcher::new();
        matcher.update(&Rope::from(".....aaaaa.....aaaaa.....aaaaa"));
        matcher.update_query("aaaaa", false);
        matcher.set_current_match_index(2);
        assert_eq!(matcher.next(), Some(5..10));
    }

    #[test]
    fn a_query_set_without_the_panel_keeps_the_session_active_until_closed() {
        let mut session = SearchSession::default();
        assert!(!session.is_active());

        session.open(false, true);
        assert!(session.is_active());
        session.close();
        assert!(!session.is_active());

        // A custom search UI never opens the panel; setting a query is what
        // turns the match highlights on, and closing turns them off again.
        session.activate();
        assert!(session.is_active());
        assert!(!session.open);
        session.close();
        assert!(!session.is_active());
    }

    #[test]
    fn identical_query_keeps_the_current_match() {
        let mut session = SearchSession::default();
        session.update_query("foo", true);
        session.matcher.update(&Rope::from("foo bar foo baz foo"));
        session.matcher.update_cursor_by_offset(12);
        assert_eq!(session.matcher.current_match_index(), 2);

        // Reopening Find and the styled search panel's initial query echo both
        // update the session with the same query. Neither should reset the
        // previously active occurrence.
        session.update_query("foo", true);

        assert_eq!(session.matcher.current_match_index(), 2);
        assert_eq!(session.matcher.label(), "3/3");
    }

    #[test]
    fn replacement_keeps_current_match_index_on_next_match() {
        let mut matcher = SearchMatcher::new();
        matcher.update(&Rope::from("foo foo foo"));
        matcher.update_query("foo", true);
        assert_eq!(matcher.label(), "1/3");

        assert!(matcher.has_next_without_wrap());
        matcher.begin_replacement();
        matcher.update(&Rope::from("bar foo foo"));
        assert_eq!(matcher.current_match_index(), 0);
        assert_eq!(matcher.matched_ranges()[0], 4..7);
        assert_eq!(matcher.label(), "1/2");

        matcher.set_current_match_index(1);
        assert!(!matcher.has_next_without_wrap());
        matcher.set_current_match_index(0);
        matcher.begin_replacement();
        matcher.update(&Rope::from("bar foo bar"));
        assert_eq!(matcher.current_match_index(), 0);
        assert_eq!(matcher.matched_ranges()[0], 4..7);
        assert_eq!(matcher.label(), "1/1");
    }

    #[test]
    fn update_matches_clamps_current_match_index_while_replacing() {
        let mut matcher = SearchMatcher::new();
        matcher.update(&Rope::from("foo foo foo"));
        matcher.update_query("foo", true);
        matcher.set_current_match_index(2);
        matcher.begin_replacement();

        matcher.update(&Rope::from("foo xoo foo"));

        assert_eq!(matcher.len(), 2);
        assert_eq!(matcher.current_match_index(), 1);
        assert_eq!(matcher.label(), "2/2");
    }
}

use gpui_base::input::{InputModeKind, SearchSession};
use ropey::Rope;
use rust_i18n::t;
use serde::{Deserialize, Serialize};
use std::{ops::Range, rc::Rc};

use gpui::{
    AnyElement, App, AppContext as _, AvailableSpace, ContentMask, Context, Empty, Entity,
    FocusHandle, Focusable, Half, Hsla, InteractiveElement as _, IntoElement, KeyBinding,
    ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, WeakEntity, Window, actions, canvas, div, prelude::FluentBuilder as _, px, rems,
    size,
};

use crate::{
    ActiveTheme, Colorize as _, Disableable, ElementExt, Icon, Selectable, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    input::{
        Enter, Escape, IndentInline, Input, InputBaseState, InputEvent, InputState, MoveDown,
        MoveUp, OutdentInline, Replace, SelectAllSearchMatches, TextareaState,
    },
    label::Label,
    popover::Popover,
    text::{RangeHighlight, TextViewState},
    tooltip::Tooltip,
    v_flex,
};

use gpui_kit_assets::IconName;

use super::search_history::{SearchHistory, SearchHistoryCursor};

const CONTEXT: &'static str = "SearchPanel";
const DOCUMENT_HIGHLIGHT_LIMIT: usize = 5000;

actions!(input, [Tab]);

pub(super) fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("escape", Escape, Some("DocumentFind")),
        KeyBinding::new(
            "alt-enter",
            SelectAllSearchMatches,
            Some("SearchPanel && !VimMode"),
        ),
    ]);
}

pub type DocumentFind = SearchPanel<TextViewState>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindHistoryEntry {
    pub query: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
}

/// Mount a full-width floating [`SearchPanel`] in a clipped deferred draw layer
/// (priority `0`) so its backdrop blur never sits inside a `partial_scroll`
/// region or splits sibling panes into the overlay pass.
#[doc(hidden)]
pub fn floating_search_overlay(panel: AnyElement) -> AnyElement {
    let mut panel = Some(panel);
    canvas(
        move |bounds, window, cx| {
            let Some(panel) = panel.take() else {
                return;
            };
            if bounds.size.width <= px(0.) {
                return;
            }
            let clip = ContentMask {
                bounds: bounds.intersect(&window.content_mask().bounds),
            };
            let mut overlay = div().w(bounds.size.width).child(panel).into_any_element();
            overlay.layout_as_root(
                size(
                    AvailableSpace::Definite(bounds.size.width),
                    AvailableSpace::MaxContent,
                ),
                window,
                cx,
            );
            window.defer_draw(overlay, bounds.origin, 0, Some(clip));
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

/// A surface that supplies text and presents the shared panel's matches.
#[doc(hidden)]
pub trait SearchTarget: Sized + 'static {
    fn update_query(&mut self, query: &str, session: &mut SearchSession, cx: &mut Context<Self>);
    fn update_query_with_reveal(
        &mut self,
        query: &str,
        session: &mut SearchSession,
        _reveal: bool,
        cx: &mut Context<Self>,
    ) {
        self.update_query(query, session, cx);
    }
    fn step_match(&mut self, previous: bool, session: &mut SearchSession, cx: &mut Context<Self>);
    fn close_search(&mut self, cx: &mut Context<Self>);
    fn focus_search_target(&mut self, window: &mut Window, cx: &mut Context<Self>);
    fn has_advanced_find(&self) -> bool {
        false
    }
    fn supports_multiline_find(&self) -> bool {
        false
    }
    fn supports_selection_scope(&self) -> bool {
        false
    }
    fn set_search_bar_height(&mut self, _: Pixels, _: &mut Context<Self>) {}
    fn can_find_in_selection(&self) -> bool {
        false
    }
    fn set_find_in_selection(&mut self, _: bool, _: &mut Context<Self>) {}
    fn can_replace(&self) -> bool {
        false
    }
    fn set_replace_mode(&mut self, _: bool, _: &mut Context<Self>) {}
    fn replace_match(&mut self, _: &str, _: bool, _: &mut Window, _: &mut Context<Self>) {}
    fn select_all_matches(&mut self, _: &mut Context<Self>) -> bool {
        false
    }
}

impl<M: InputModeKind> SearchTarget for InputBaseState<M> {
    fn update_query(&mut self, query: &str, session: &mut SearchSession, cx: &mut Context<Self>) {
        self.set_find_query(query, session.case_insensitive, session.options, cx);
        *session = self.search_session().clone();
    }

    fn step_match(&mut self, previous: bool, session: &mut SearchSession, cx: &mut Context<Self>) {
        if previous {
            self.previous_search_match(cx);
        } else {
            self.next_search_match(cx);
        }
        *session = self.search_session().clone();
    }

    fn close_search(&mut self, cx: &mut Context<Self>) {
        InputBaseState::close_search(self, cx);
    }

    fn focus_search_target(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus(window, cx);
    }

    fn has_advanced_find(&self) -> bool {
        InputBaseState::has_advanced_find(self)
    }

    fn supports_multiline_find(&self) -> bool {
        InputBaseState::has_advanced_find(self)
    }

    fn supports_selection_scope(&self) -> bool {
        InputBaseState::has_advanced_find(self)
    }

    fn set_search_bar_height(&mut self, height: Pixels, cx: &mut Context<Self>) {
        self.set_top_scroll_inset(height, cx);
    }

    fn can_find_in_selection(&self) -> bool {
        InputBaseState::can_find_in_selection(self)
    }

    fn set_find_in_selection(&mut self, enabled: bool, cx: &mut Context<Self>) {
        InputBaseState::set_find_in_selection(self, enabled, cx);
    }

    fn can_replace(&self) -> bool {
        self.is_replaceable()
    }

    fn set_replace_mode(&mut self, replace: bool, cx: &mut Context<Self>) {
        self.set_search_replace_mode(replace, cx);
    }

    fn replace_match(
        &mut self,
        replacement: &str,
        all: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if all {
            self.replace_all_search_matches(replacement, window, cx);
        } else {
            self.replace_current_search_match(replacement, window, cx);
        }
    }

    fn select_all_matches(&mut self, cx: &mut Context<Self>) -> bool {
        self.select_all_search_matches(cx)
    }
}

impl SearchTarget for TextViewState {
    fn has_advanced_find(&self) -> bool {
        self.search_compiler().is_some()
    }

    fn update_query(&mut self, query: &str, session: &mut SearchSession, cx: &mut Context<Self>) {
        self.update_query_with_reveal(query, session, true, cx);
    }

    fn update_query_with_reveal(
        &mut self,
        query: &str,
        session: &mut SearchSession,
        reveal: bool,
        cx: &mut Context<Self>,
    ) {
        if session.query != query {
            session.query = query.to_owned();
        }
        if query.is_empty() {
            session
                .matcher
                .update_document(Rope::new(), "", session.case_insensitive);
        } else if let Some(compiler) = self.search_compiler()
            && (session.options.regex || session.options.whole_word)
        {
            let pattern = compiler(query, session.case_insensitive, session.options);
            session
                .matcher
                .update_compiled_document(Rope::from(self.rendered_text().as_str()), pattern);
        } else {
            session.matcher.update_document(
                Rope::from(self.rendered_text().as_str()),
                query,
                session.case_insensitive,
            );
        }
        paint_document_matches(self, session, reveal, cx);
    }

    fn step_match(&mut self, previous: bool, session: &mut SearchSession, cx: &mut Context<Self>) {
        if previous {
            session.matcher.next_back();
        } else {
            session.matcher.next();
        }
        paint_document_matches(self, session, true, cx);
    }

    fn close_search(&mut self, cx: &mut Context<Self>) {
        self.clear_range_highlights(cx);
    }

    fn focus_search_target(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle().clone().focus(window, cx);
    }

    fn set_search_bar_height(&mut self, height: Pixels, cx: &mut Context<Self>) {
        if height > px(0.) {
            let top_gap = cx.theme().font_size;
            let inset = height + top_gap;
            let reveal_margin = cx.theme().font_size * 2.0;
            self.set_top_scroll_inset(inset, reveal_margin, cx);
        } else {
            self.set_top_scroll_inset(px(0.), px(0.), cx);
        }
    }
}

fn paint_document_matches(
    text: &mut TextViewState,
    session: &SearchSession,
    reveal: bool,
    cx: &mut Context<TextViewState>,
) {
    let accent = cx.theme().accent;
    let ranges = session.matcher.matched_ranges();
    let active = session.matcher.current().map(|index| &ranges[index]);
    // Bound the passive highlights while keeping the entire match list navigable.
    let passive = ranges
        .iter()
        .take(DOCUMENT_HIGHLIGHT_LIMIT)
        .filter(|range| Some(*range) != active)
        .map(|range| RangeHighlight::new(range.clone(), accent.opacity(0.22)));
    let active_highlight =
        active.map(|range| RangeHighlight::new(range.clone(), accent.opacity(0.48)));
    _ = text.set_range_highlights(passive.chain(active_highlight), cx);
    if reveal && let Some(range) = active {
        _ = text.scroll_to_range(range.clone(), None, true, cx);
    }
}

#[cfg(test)]
use gpui_base::input::SearchMatcher;

#[derive(Clone, Copy)]
#[cfg(test)]
enum MoveDirection {
    Up,
    Down,
}

#[cfg(test)]
fn next_scroll_direction(
    previous_match_ix: usize,
    current_match_ix: usize,
) -> Option<MoveDirection> {
    if current_match_ix <= previous_match_ix {
        None
    } else {
        Some(MoveDirection::Down)
    }
}

#[cfg(test)]
fn prev_scroll_direction(
    previous_match_ix: usize,
    current_match_ix: usize,
) -> Option<MoveDirection> {
    if current_match_ix >= previous_match_ix {
        None
    } else {
        Some(MoveDirection::Up)
    }
}

enum SearchField {
    Single(Entity<InputState>),
    Multi(Entity<TextareaState>),
}

impl SearchField {
    fn new(advanced: bool, placeholder: &str, window: &mut Window, cx: &mut App) -> Self {
        if advanced {
            Self::Multi(cx.new(|cx| {
                TextareaState::new(window, cx)
                    .placeholder(placeholder.to_owned())
                    .find_field()
            }))
        } else {
            Self::Single(
                cx.new(|cx| InputState::new(window, cx).placeholder(placeholder.to_owned())),
            )
        }
    }

    fn input(&self) -> Input {
        match self {
            Self::Single(field) => Input::new(field),
            Self::Multi(field) => Input::from_state(field.clone()),
        }
    }

    fn value(&self, cx: &App) -> gpui::SharedString {
        match self {
            Self::Single(field) => field.read(cx).value(),
            Self::Multi(field) => field.read(cx).value(),
        }
    }

    fn is_composing(&self, cx: &App) -> bool {
        match self {
            Self::Single(field) => field.read(cx).is_composing(),
            Self::Multi(field) => field.read(cx).is_composing(),
        }
    }

    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self {
            Self::Single(field) => field.read(cx).focus_handle(cx),
            Self::Multi(field) => field.read(cx).focus_handle(cx),
        }
    }

    fn focus(&self, window: &mut Window, cx: &mut App) {
        match self {
            Self::Single(field) => field.update(cx, |field, cx| field.focus(window, cx)),
            Self::Multi(field) => field.update(cx, |field, cx| field.focus(window, cx)),
        }
    }

    fn select_query(&self, query: &str, window: &mut Window, cx: &mut App) {
        fn select<M: InputModeKind>(
            field: &Entity<InputBaseState<M>>,
            query: Option<&str>,
            window: &mut Window,
            cx: &mut App,
        ) {
            field.update(cx, |field, cx| {
                if let Some(query) = query {
                    field.set_value(query, window, cx);
                }
                field.select_all(window, cx);
            });
        }
        match self {
            Self::Single(field) => select(field, (!query.is_empty()).then_some(query), window, cx),
            Self::Multi(field) => select(field, Some(query), window, cx),
        }
    }

    fn set_value(&self, query: &str, window: &mut Window, cx: &mut App) {
        match self {
            Self::Single(field) => field.update(cx, |field, cx| field.set_value(query, window, cx)),
            Self::Multi(field) => field.update(cx, |field, cx| field.set_value(query, window, cx)),
        }
    }

    fn subscribe<T: SearchTarget>(
        &self,
        query: bool,
        cx: &mut Context<SearchPanel<T>>,
    ) -> Subscription {
        fn changed<T: SearchTarget>(
            panel: &mut SearchPanel<T>,
            query: bool,
            event: &InputEvent,
            cx: &mut Context<SearchPanel<T>>,
        ) {
            if matches!(event, InputEvent::Change) {
                if query {
                    panel.history_edited();
                    panel.update_search_query(None, true, cx);
                } else {
                    cx.notify();
                }
            }
        }
        match self {
            Self::Single(field) => cx.subscribe(field, move |panel, _, event, cx| {
                changed(panel, query, event, cx)
            }),
            Self::Multi(field) => cx.subscribe(field, move |panel, _, event, cx| {
                changed(panel, query, event, cx)
            }),
        }
    }
}

#[doc(hidden)]
pub struct SearchPanel<T: SearchTarget> {
    target: WeakEntity<T>,
    search_input: SearchField,
    replace_input: SearchField,
    advanced: bool,
    multiline: bool,
    selection_scope: bool,
    compact: bool,
    floating: bool,
    session: gpui_base::input::SearchSession,
    panel_width: Option<Pixels>,
    panel_height: Option<Pixels>,
    history: Option<Rc<dyn SearchHistory<FindHistoryEntry>>>,
    history_cursor: SearchHistoryCursor<FindHistoryEntry>,
    history_changed: bool,

    _subscriptions: Vec<Subscription>,
}

impl<T: SearchTarget> SearchPanel<T> {
    pub fn is_composing(&self, cx: &App) -> bool {
        self.search_input.is_composing(cx) || self.replace_input.is_composing(cx)
    }

    pub fn has_matches(&self) -> bool {
        self.session.open && !self.session.matcher.is_empty()
    }

    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_open() {
            self.hide(window, cx);
        } else {
            cx.propagate();
        }
    }

    pub(super) fn replace_mode(&self) -> bool {
        self.session.replace_mode
    }

    fn estimated_height(replace_mode: bool, window: &Window) -> Pixels {
        let rows = if replace_mode { 4. } else { 2. };
        let chrome = if replace_mode { 21. } else { 17. };
        window.rem_size() * rows + px(chrome)
    }

    pub(super) fn set_floating(&mut self, floating: bool) {
        self.floating = floating && !self.compact;
        if !self.floating {
            self.panel_height = None;
        }
    }

    pub(super) fn sync_session(&mut self, session: &gpui_base::input::SearchSession) {
        if !session.open {
            self.panel_height = None;
        }
        self.session = session.clone();
    }

    /// The query the panel's search input currently holds.
    pub(super) fn query(&self, cx: &App) -> gpui::SharedString {
        self.search_input.value(cx)
    }

    /// The panel's search input, so a test can assert what re-invoking search
    /// does to its value and selection.
    #[cfg(test)]
    pub(super) fn search_input(&self) -> &Entity<InputState> {
        match &self.search_input {
            SearchField::Single(field) => field,
            SearchField::Multi(_) => unreachable!("test uses a single-line target"),
        }
    }

    pub fn new(target: Entity<T>, window: &mut Window, cx: &mut App) -> Entity<Self> {
        Self::build(target, false, window, cx)
    }

    /// A single-line Find panel with all matching options for floating surfaces.
    pub fn new_compact(target: Entity<T>, window: &mut Window, cx: &mut App) -> Entity<Self> {
        Self::build(target, true, window, cx)
    }

    fn build(target: Entity<T>, compact: bool, window: &mut Window, cx: &mut App) -> Entity<Self> {
        let advanced = compact || target.read(cx).has_advanced_find();
        let multiline = !compact && target.read(cx).supports_multiline_find();
        let selection_scope = !compact && target.read(cx).supports_selection_scope();
        let search_input = SearchField::new(multiline, "Find…", window, cx);
        let replace_input = SearchField::new(multiline, "Replace…", window, cx);

        cx.new(|cx| {
            let _subscriptions = vec![
                search_input.subscribe(true, cx),
                replace_input.subscribe(false, cx),
            ];

            Self {
                target: target.downgrade(),
                search_input,
                replace_input,
                advanced,
                multiline,
                selection_scope,
                compact,
                floating: !compact,
                session: gpui_base::input::SearchSession::default(),
                panel_width: None,
                panel_height: None,
                history: None,
                history_cursor: SearchHistoryCursor::default(),
                history_changed: false,
                _subscriptions,
            }
        })
    }

    pub fn is_open(&self) -> bool {
        self.session.open
    }

    /// Show Find, seeding the field when a nonempty query is supplied.
    pub fn open_with_query(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.show_with_focus(&Rope::from(query), false, None, true, window, cx);
    }

    /// Refresh an open search after the target's contents change.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.is_open() {
            self.update_search_query(None, false, cx);
        }
    }

    #[doc(hidden)]
    pub fn set_history(&mut self, history: Rc<dyn SearchHistory<FindHistoryEntry>>) {
        self.history = Some(history);
    }

    fn history_entry(&self, cx: &App) -> FindHistoryEntry {
        FindHistoryEntry {
            query: self.query(cx).to_string(),
            case_sensitive: !self.session.case_insensitive,
            whole_word: self.session.options.whole_word,
            regex: self.session.options.regex,
        }
    }

    fn compatible_history(
        history: &dyn SearchHistory<FindHistoryEntry>,
        advanced: bool,
        multiline: bool,
    ) -> Vec<FindHistoryEntry> {
        let mut entries = history.entries();
        entries.retain(|entry| {
            (advanced || (!entry.regex && !entry.whole_word))
                && (multiline || !entry.query.contains(['\r', '\n']))
        });
        entries
    }

    fn history_edited(&mut self) {
        self.history_cursor.reset();
        self.history_changed = true;
    }

    fn record_history(&mut self, explicit: bool, cx: &App) {
        let Some(history) = &self.history else { return };
        if (!explicit && !self.history_changed)
            || self.is_composing(cx)
            || self.session.is_searching()
            || self.session.matcher.error().is_some()
        {
            return;
        }
        let entry = self.history_entry(cx);
        if !entry.query.is_empty() {
            history.record(entry);
            self.history_changed = false;
        }
    }

    fn recall_history(
        &mut self,
        entry: FindHistoryEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.history_changed = false;
        self.session.case_insensitive = !entry.case_sensitive;
        self.session.options.whole_word = entry.whole_word;
        self.session.options.regex = entry.regex;
        self.search_input.set_value(&entry.query, window, cx);
        self.update_search_query(None, true, cx);
    }

    fn navigate_history(&mut self, previous: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(history) = self.history.clone() else {
            return;
        };
        if !self.search_input.focus_handle(cx).is_focused(window) || self.is_composing(cx) {
            return;
        }
        let current = self.history_entry(cx);
        let advanced = self.advanced;
        let multiline = self.multiline;
        if let Some((entry, changed)) =
            self.history_cursor
                .recall(previous, current, self.history_changed, || {
                    Self::compatible_history(history.as_ref(), advanced, multiline)
                })
        {
            self.recall_history(entry, window, cx);
            self.history_changed = changed;
        }
        cx.stop_propagation();
    }

    pub(super) fn show_with_focus(
        &mut self,
        selected_text: &Rope,
        replace_mode: bool,
        visible_range_offset: Option<Range<usize>>,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mode_changed = self.session.replace_mode != replace_mode;
        self.session.open = true;
        self.session.replace_mode = replace_mode;
        if mode_changed {
            self.panel_height = None;
        }
        if focus {
            // A field created during this frame can receive focus before its listener is active.
            self.search_input.focus(window, cx);
        }

        let selected_text = selected_text.to_string();
        if !selected_text.is_empty() && selected_text != self.query(cx).as_ref() {
            self.history_cursor.reset();
            self.history_changed = false;
        }
        self.search_input.select_query(&selected_text, window, cx);

        if self.floating {
            let height = self
                .panel_height
                .unwrap_or_else(|| Self::estimated_height(replace_mode, window));
            _ = self.target.update(cx, |target, cx| {
                target.set_search_bar_height(height, cx);
            });
        }

        // The `set_value` does not emit `InputEvent::Change`, so update the query
        // here to match the value of the search input. Reopening with a retained
        // query keeps the viewport where the user left it.
        let reveal = !selected_text.is_empty();
        self.update_search_query(visible_range_offset, reveal, cx);
    }

    /// Update the matcher by the value of the search input.
    ///
    /// The `visible_range_offset` is to select the nearest match of the visible range,
    /// it is passed in, because the editor may be borrowed by the caller.
    fn update_search_query(
        &mut self,
        visible_range_offset: Option<Range<usize>>,
        reveal: bool,
        cx: &mut Context<Self>,
    ) {
        let query = self.search_input.value(cx);
        _ = self.target.update(cx, |target, cx| {
            target.update_query_with_reveal(&query, &mut self.session, reveal, cx);
        });
        if let Some(visible_range_offset) = visible_range_offset {
            self.session
                .matcher
                .update_cursor_by_offset(visible_range_offset.start);
        }
        cx.notify();
    }

    fn replaceable(&self, cx: &App) -> bool {
        self.target
            .read_with(cx, |target, _| target.can_replace())
            .unwrap_or(false)
    }

    pub(super) fn hide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hide_with_focus(true, window, cx);
    }

    pub(super) fn hide_with_focus(
        &mut self,
        focus_editor: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.open {
            self.record_history(false, cx);
        }
        self.history_cursor.reset();
        self.history_changed = false;
        self.session.open = false;
        self.panel_height = None;
        let floating = self.floating;
        _ = self.target.update(cx, |target, cx| {
            if floating {
                target.set_search_bar_height(px(0.), cx);
            }
            target.close_search(cx);
            if focus_editor {
                target.focus_search_target(window, cx);
            }
        });
        cx.notify();
    }

    fn on_action_enter(&mut self, action: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        if action.shift {
            self.step(true, cx);
        } else if !action.secondary
            && self.session.replace_mode
            && self.replace_input.focus_handle(cx).is_focused(window)
        {
            self.replace_next(window, cx);
        } else {
            self.step(false, cx);
        }
    }

    fn on_action_escape(&mut self, _: &Escape, window: &mut Window, cx: &mut Context<Self>) {
        self.hide(window, cx);
    }

    fn on_action_tab(&mut self, _: &IndentInline, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_focus(window, cx);
    }

    fn on_action_tab_prev(
        &mut self,
        _: &OutdentInline,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cycle_focus(window, cx);
    }

    /// Cycle focus between the search and the replace input, to keep the Tab key
    /// staying in the panel.
    ///
    /// There are only 2 inputs, so the forward and the backward are the same.
    fn cycle_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.session.replace_mode || !self.replaceable(cx) {
            cx.propagate();
            return;
        }

        let search = self.search_input.focus_handle(cx);
        let replace = self.replace_input.focus_handle(cx);
        if search.is_focused(window) {
            replace.focus(window, cx);
        } else if replace.is_focused(window) {
            search.focus(window, cx);
        } else {
            cx.propagate();
        }
    }

    fn on_action_replace(&mut self, _: &Replace, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_replace_mode(window, cx);
    }

    fn on_action_select_all_matches(
        &mut self,
        _: &SelectAllSearchMatches,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = self
            .target
            .update(cx, |target, cx| {
                let selected = target.select_all_matches(cx);
                if selected {
                    target.focus_search_target(window, cx);
                }
                selected
            })
            .unwrap_or(false);
        if !selected {
            cx.propagate();
        }
    }

    /// Toggle the replace field, and move focus to the field that is going to be used.
    fn toggle_replace_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.replaceable(cx) {
            return;
        }

        self.session.replace_mode = !self.session.replace_mode;
        let replace_mode = self.session.replace_mode;
        if self.floating {
            self.panel_height = None;
        }
        let floating = self.floating;
        let estimated = Self::estimated_height(replace_mode, window);
        _ = self.target.update(cx, |target, cx| {
            target.set_replace_mode(replace_mode, cx);
            if floating {
                target.set_search_bar_height(estimated, cx);
            }
        });
        let focus_handle = if self.session.replace_mode {
            self.replace_input.focus_handle(cx)
        } else {
            self.search_input.focus_handle(cx)
        };
        focus_handle.focus(window, cx);
        cx.notify();
    }

    /// Navigate the retained query in the current target.
    pub fn step(&mut self, previous: bool, cx: &mut Context<Self>) {
        if self.session.open {
            self.record_history(true, cx);
        }
        _ = self.target.update(cx, |target, cx| {
            target.step_match(previous, &mut self.session, cx);
        });
        cx.notify();
    }

    fn replace_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.replaceable(cx) {
            self.session.replace_mode = false;
            cx.notify();
            return;
        }

        self.record_history(true, cx);
        let replacement = self.replace_input.value(cx);
        _ = self.target.update(cx, |target, cx| {
            target.replace_match(&replacement, false, window, cx)
        });
    }

    fn replace_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.replaceable(cx) {
            self.session.replace_mode = false;
            cx.notify();
            return;
        }

        self.record_history(true, cx);
        let replacement = self.replace_input.value(cx);
        _ = self.target.update(cx, |target, cx| {
            target.replace_match(&replacement, true, window, cx)
        });
    }
}

impl DocumentFind {
    pub fn for_document(
        target: Entity<TextViewState>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        Self::new(target, window, cx)
    }

    pub fn set_placeholder(
        &mut self,
        label: impl Into<gpui::SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let SearchField::Single(input) = &self.search_input {
            input.update(cx, |input, cx| input.set_placeholder(label, window, cx));
        }
    }

    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_open() {
            self.dismiss(window, cx);
        } else {
            self.open_with_query("", window, cx);
        }
    }

    #[doc(hidden)]
    pub fn retained_query(&self) -> &str {
        &self.session.query
    }

    /// Return to the document from its Find input. An old query cancels the
    /// in-progress search and is retained the next time the field opens.
    #[doc(hidden)]
    pub fn finish_modal_find(
        &mut self,
        restore_query: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.session.open || !self.has_focus(window, cx) || self.is_composing(cx) {
            return false;
        }
        if let Some(query) = restore_query {
            self.history_changed = false;
            if let SearchField::Single(field) = &self.search_input {
                field.update(cx, |field, cx| field.set_value(query, window, cx));
            }
            self.update_search_query(None, false, cx);
            self.hide(window, cx);
        } else {
            self.record_history(true, cx);
            _ = self
                .target
                .update(cx, |target, cx| target.focus_search_target(window, cx));
        }
        true
    }
}

impl<T: SearchTarget> SearchPanel<T> {
    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.search_input
            .focus_handle(cx)
            .contains_focused(window, cx)
            || self
                .replace_input
                .focus_handle(cx)
                .contains_focused(window, cx)
    }
}

impl<T: SearchTarget> Focusable for SearchPanel<T> {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search_input.focus_handle(cx)
    }
}

fn find_button(
    id: &'static str,
    icon: impl Into<Icon>,
    label: impl Into<SharedString>,
    size: Pixels,
    icon_size: Pixels,
) -> Button {
    let label = label.into();
    Button::new(id)
        .rounded(px(4.))
        .with_size(size)
        .ghost()
        .compact()
        .icon(Icon::new(icon))
        .icon_size(icon_size)
        .accessibility_label(label.clone())
        .tooltip(label)
}

fn find_selected(button: Button, selected: bool, cx: &App) -> Button {
    button.selected(selected).when(selected, |button| {
        let theme = cx.theme();
        button
            .bg(theme.primary.mix_oklab(theme.popover, 0.33))
            .text_color(theme.primary.mix_oklab(theme.foreground, 0.35))
    })
}

fn find_field(
    input: Input,
    id: &'static str,
    label: impl Into<SharedString>,
    error: Option<String>,
    danger: Hsla,
    background: Hsla,
    compact_height: Option<Pixels>,
) -> impl IntoElement {
    let label = label.into();
    let accessible_name = match &error {
        Some(error) => format!("{label}. {error}").into(),
        None => label,
    };
    let invalid = error.is_some();
    div()
        .id(id)
        .debug_selector(move || id.into())
        .flex_1()
        .min_w_0()
        .h(rems(2.))
        .when_some(compact_height, |field, height| field.h(height))
        .when_some(error, |field, error| {
            field.tooltip(move |window, cx| Tooltip::new(error.clone()).build(window, cx))
        })
        .child(
            input
                .compact_field()
                .bg(background)
                .when_some(compact_height, |input, height| input.h(height))
                .aria_label(accessible_name)
                .focus_bordered(!invalid)
                .w_full()
                .shadow_none()
                .when(invalid, |input| input.border_color(danger)),
        )
}

#[derive(Clone, Copy)]
pub enum FindMatchOption {
    Case,
    WholeWord,
    Regex,
}

#[derive(Clone, Copy)]
pub enum FindMatchOptionsLayout {
    CaseOnly,
    Inline,
    Popover,
    ModalPopover,
}

pub fn find_match_options(
    layout: FindMatchOptionsLayout,
    [case_sensitive, whole_word, regex]: [bool; 3],
    on_toggle: impl Fn(FindMatchOption, &mut Window, &mut App) + Clone + 'static,
    window: &Window,
    cx: &App,
) -> gpui::AnyElement {
    let icon_size = cx.theme().control_font_size;
    let size = (window.rem_size() * 2. - px(4.)).max(icon_size + px(2.));
    find_match_options_with_size(
        layout,
        [case_sensitive, whole_word, regex],
        on_toggle,
        size,
        cx,
    )
}

fn find_match_options_with_size(
    layout: FindMatchOptionsLayout,
    [case_sensitive, whole_word, regex]: [bool; 3],
    on_toggle: impl Fn(FindMatchOption, &mut Window, &mut App) + Clone + 'static,
    size: Pixels,
    cx: &App,
) -> gpui::AnyElement {
    let icon_size = cx.theme().control_font_size;
    let buttons = move |cx: &App| {
        let letter_size = icon_size + px(2.);
        [
            (
                FindMatchOption::Case,
                "find-case",
                Icon::default().data(include_bytes!("icons/find-match-case.svg")),
                t!("Input.Find match case"),
                letter_size,
                case_sensitive,
            ),
            (
                FindMatchOption::WholeWord,
                "find-whole-word",
                Icon::default().data(include_bytes!("icons/find-whole-word.svg")),
                t!("Input.Find whole word"),
                letter_size,
                whole_word,
            ),
            (
                FindMatchOption::Regex,
                "find-regex",
                IconName::Regex.into(),
                t!("Input.Find regex"),
                icon_size,
                regex,
            ),
        ]
        .map(|(option, id, icon, label, icon_size, selected)| {
            let on_toggle = on_toggle.clone();
            find_selected(find_button(id, icon, label, size, icon_size), selected, cx)
                .debug_selector(move || id.into())
                .toggled(selected)
                .on_click(move |_, window, cx| on_toggle(option, window, cx))
        })
    };
    match layout {
        FindMatchOptionsLayout::CaseOnly | FindMatchOptionsLayout::Inline => {
            let count = if matches!(layout, FindMatchOptionsLayout::CaseOnly) {
                1
            } else {
                3
            };
            h_flex()
                .gap(px(2.))
                .children(buttons(cx).into_iter().take(count))
                .into_any_element()
        }
        FindMatchOptionsLayout::Popover | FindMatchOptionsLayout::ModalPopover => {
            let active = case_sensitive || whole_word || regex;
            let popover = Popover::new("find-options-popup")
                .when(
                    matches!(layout, FindMatchOptionsLayout::ModalPopover),
                    |popover| {
                        popover
                            .anchor(gpui::Anchor::TopRight)
                            .popup_priority(crate::MODAL_POPUP_PRIORITY + 1)
                    },
                )
                .trigger(find_selected(
                    find_button(
                        "find-options",
                        IconName::Ellipsis,
                        t!("Input.Find options"),
                        size,
                        icon_size,
                    ),
                    active,
                    cx,
                ))
                .content(move |_, _, cx| {
                    h_flex()
                        .id("find-options-actions")
                        .debug_selector(|| "find-options-actions".into())
                        .gap(px(3.))
                        .children(buttons(cx))
                });
            div()
                .debug_selector(|| "find-options-trigger".into())
                .child(popover)
                .into_any_element()
        }
    }
}

impl<T: SearchTarget> Render for SearchPanel<T> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.session.open {
            return Empty.into_any_element();
        }

        let allow_replace = self.replaceable(cx);
        let replace_open = allow_replace && self.session.replace_mode;
        self.session.replace_mode = replace_open;
        let scope_available = self
            .target
            .read_with(cx, |target, _| target.can_find_in_selection())
            .unwrap_or(false);
        let scope_missing = self.session.in_selection && !scope_available;
        let matcher = &self.session.matcher;
        let has_matches = !matcher.is_empty();
        let search_error = matcher.error().map(str::to_owned);
        let replacement_error = if replace_open && has_matches {
            matcher.replacement_error(&self.replace_input.value(cx))
        } else {
            None
        };
        let can_replace = has_matches && search_error.is_none() && replacement_error.is_none();
        let replacement_error = replacement_error.or_else(|| {
            self.session
                .replacement_failure(&self.replace_input.value(cx))
                .map(str::to_owned)
        });

        let icon_size = cx.theme().control_font_size;
        let button_size = if self.compact {
            (window.rem_size() * 1.5).max(icon_size + px(4.))
        } else {
            (window.rem_size() * 2. - px(4.)).max(icon_size + px(2.))
        };
        let compact_height = self.compact.then_some(button_size + px(2.));
        let gap = px(3.);
        let side_padding = px(if self.compact { 6. } else { 8. });
        let count_chars = matcher.len().to_string().len() * 2 + 1;
        let count_width = icon_size * (count_chars as f32 * 0.62).max(3.3);
        let selection_scope = self.selection_scope;
        let leading_buttons = u8::from(allow_replace) + u8::from(selection_scope);
        let before_navigation = count_width + (button_size + gap) * f32::from(leading_buttons);
        let expanded_width =
            before_navigation + (button_size + gap) * 6. + side_padding * 2. + icon_size * 5.;
        let narrow = self.advanced && self.panel_width.is_some_and(|width| width < expanded_width);
        let danger = cx.theme().danger;
        let progress_color = if search_error.is_some() {
            danger
        } else {
            cx.theme().muted_foreground
        };
        let entity = cx.weak_entity();
        let options_layout = if narrow {
            FindMatchOptionsLayout::Popover
        } else if self.advanced {
            FindMatchOptionsLayout::Inline
        } else {
            FindMatchOptionsLayout::CaseOnly
        };
        let options = find_match_options_with_size(
            options_layout,
            [
                !self.session.case_insensitive,
                self.session.options.whole_word,
                self.session.options.regex,
            ],
            {
                let entity = entity.clone();
                move |option, _, cx| {
                    _ = entity.update(cx, |panel, cx| {
                        match option {
                            FindMatchOption::Case => {
                                panel.session.case_insensitive = !panel.session.case_insensitive
                            }
                            FindMatchOption::WholeWord => {
                                panel.session.options.whole_word = !panel.session.options.whole_word
                            }
                            FindMatchOption::Regex => {
                                panel.session.options.regex = !panel.session.options.regex
                            }
                        }
                        panel.history_edited();
                        panel.update_search_query(None, true, cx);
                    });
                }
            },
            button_size,
            cx,
        );

        v_flex()
            .id("search-panel")
            .debug_selector(|| "find-bar".into())
            .occlude()
            .track_focus(&self.focus_handle(cx))
            .key_context(CONTEXT)
            .capture_action(cx.listener(|panel, _: &MoveUp, window, cx| {
                panel.navigate_history(true, window, cx);
            }))
            .capture_action(cx.listener(|panel, _: &MoveDown, window, cx| {
                panel.navigate_history(false, window, cx);
            }))
            .on_action(cx.listener(Self::on_action_enter))
            .on_action(cx.listener(Self::on_action_escape))
            .on_action(cx.listener(Self::on_action_tab))
            .on_action(cx.listener(Self::on_action_tab_prev))
            .on_action(cx.listener(Self::on_action_replace))
            .on_action(cx.listener(Self::on_action_select_all_matches))
            .on_prepaint({
                let entity = cx.weak_entity();
                move |bounds, window, cx| {
                    let width = bounds.size.width;
                    let height = bounds.size.height;
                    _ = entity.update(cx, |panel, cx| {
                        let width_changed = panel.panel_width != Some(width);
                        if width_changed {
                            panel.panel_width = Some(width);
                        }
                        if panel.floating
                            && panel
                                .panel_height
                                .is_none_or(|prev| (prev - height).abs() > px(0.5))
                        {
                            panel.panel_height = Some(height);
                            let target = panel.target.clone();
                            let panel_entity = entity.clone();
                            window.defer(cx, move |_, cx| {
                                if !panel_entity
                                    .read_with(cx, |panel, _| panel.is_open() && panel.floating)
                                    .unwrap_or(false)
                                {
                                    return;
                                }
                                _ = target.update(cx, |target, cx| {
                                    target.set_search_bar_height(height, cx);
                                });
                            });
                        }
                        if width_changed {
                            cx.notify();
                        }
                    });
                }
            })
            .font_family(cx.theme().font_family.clone())
            .py(px(if self.compact { 2. } else { 8. }))
            .px(side_padding)
            .w_full()
            .gap(px(4.))
            .when(self.compact, |panel| {
                crate::popup_material(panel.border_1().shadow_md(), cx)
                    .rounded(cx.theme().radius.half())
            })
            .when(self.floating, |panel| {
                crate::popup_material(panel.border_b_1().shadow_md(), cx)
            })
            .when(!self.compact && !self.floating, |panel| {
                panel.bg(cx.theme().tokens.popover).border_b_1()
            })
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap(gap)
                    .child(find_field(
                        self.search_input.input().suffix(options),
                        "find-query-field",
                        t!("Input.Find"),
                        search_error,
                        danger,
                        cx.theme().background.alpha(0.48),
                        compact_height,
                    ))
                    .when(allow_replace, |row| {
                        row.child(
                            find_button(
                                "replace-mode",
                                IconName::PanelTopOpen,
                                t!("Input.Find toggle replace"),
                                button_size,
                                icon_size,
                            )
                            .map(|button| find_selected(button, replace_open, cx))
                            .toggled(replace_open)
                            .on_click(cx.listener(
                                |this, _, window, cx| this.toggle_replace_mode(window, cx),
                            )),
                        )
                    })
                    .when(selection_scope, |row| {
                        let scope_label = if scope_missing {
                            t!("Input.Find selection missing")
                        } else {
                            t!("Input.Find selection description")
                        };
                        row.child(
                            find_button(
                                "find-in-selection",
                                IconName::ScanText,
                                scope_label,
                                button_size,
                                icon_size,
                            )
                            .map(|button| find_selected(button, self.session.in_selection, cx))
                            .toggled(self.session.in_selection)
                            .disabled(!scope_available && !self.session.in_selection)
                            .when(scope_missing, |button| button.text_color(danger))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let enabled = !this.session.in_selection;
                                _ = this.target.update(cx, |target, cx| {
                                    target.set_find_in_selection(enabled, cx)
                                });
                                this.session.in_selection = enabled;
                                cx.notify();
                            })),
                        )
                    })
                    .child(
                        Label::new(matcher.label())
                            .w(count_width)
                            .text_size(icon_size)
                            .text_center()
                            .text_color(progress_color)
                            .flex_shrink_0(),
                    )
                    .child(
                        find_button(
                            "prev",
                            IconName::ChevronUp,
                            t!("Input.Find previous match"),
                            button_size,
                            icon_size,
                        )
                        .disabled(!has_matches)
                        .on_click(cx.listener(|this, _, _, cx| this.step(true, cx))),
                    )
                    .child(
                        find_button(
                            "next",
                            IconName::ChevronDown,
                            t!("Input.Find next match"),
                            button_size,
                            icon_size,
                        )
                        .disabled(!has_matches)
                        .on_click(cx.listener(|this, _, _, cx| this.step(false, cx))),
                    )
                    .child(
                        find_button(
                            "close",
                            IconName::Close,
                            t!("Input.Find close"),
                            button_size,
                            icon_size,
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.hide(window, cx))),
                    ),
            )
            .when(replace_open, |panel| {
                panel.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap(gap)
                        .child(find_field(
                            self.replace_input.input(),
                            "find-replacement-field",
                            t!("Input.Replace"),
                            replacement_error,
                            danger,
                            cx.theme().background.alpha(0.48),
                            compact_height,
                        ))
                        .child(div().w(before_navigation).flex_shrink_0())
                        .child(
                            find_button(
                                "replace-one",
                                IconName::Replace,
                                t!("Input.Find replace current"),
                                button_size,
                                icon_size,
                            )
                            .disabled(!can_replace)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.replace_next(window, cx)),
                            ),
                        )
                        .child(
                            find_button(
                                "replace-all",
                                IconName::ReplaceAll,
                                t!("Input.Replace All"),
                                button_size,
                                icon_size,
                            )
                            .disabled(!can_replace)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.replace_all(window, cx)),
                            ),
                        )
                        .child(div().w(button_size).flex_shrink_0()),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ropey::Rope;

    #[test]
    fn test_search() {
        let mut matcher = SearchMatcher::new();
        matcher.update(&Rope::from("Hello 世界 this is a Is test string."));
        matcher.update_query("Is", true);

        assert_eq!(matcher.len(), 3);
        let mut matches = matcher.clone();
        assert_eq!(matches.current_match_index(), 0);
        assert_eq!(matches.next(), Some(18..20));
        assert_eq!(matches.next(), Some(23..25));
        assert_eq!(matches.current_match_index(), 2);
        assert_eq!(matches.next(), Some(15..17));
        assert_eq!(matches.current_match_index(), 0);
        assert_eq!(matches.next_back(), Some(23..25));
        assert_eq!(matches.current_match_index(), 2);
        assert_eq!(matches.next_back(), Some(18..20));
        assert_eq!(matches.current_match_index(), 1);
        assert_eq!(matches.next_back(), Some(15..17));
        assert_eq!(matches.current_match_index(), 0);
        assert_eq!(matches.next_back(), Some(23..25));

        matcher.update_query("IS", false);
        assert_eq!(matcher.len(), 0);
        assert_eq!(matcher.next(), None);
        assert_eq!(matcher.next_back(), None);
    }

    #[test]
    fn test_search_label() {
        let mut matcher = SearchMatcher::new();
        matcher.update(&Rope::from("Hello 世界 this is a Is test string."));
        matcher.update_query("Is", true);
        assert_eq!(matcher.label(), "1/3");
        matcher.next();
        assert_eq!(matcher.label(), "2/3");
        matcher.next();
        assert_eq!(matcher.label(), "3/3");
        matcher.next();
        assert_eq!(matcher.label(), "1/3");

        matcher.update_query("IS", false);
        assert_eq!(matcher.label(), "0/0");
    }

    #[test]
    fn test_select_range_start() {
        let mut matcher = SearchMatcher::new();
        matcher.update(&Rope::from(".....aaaaa.....aaaaa.....aaaaa"));
        matcher.update_query("aaaaa", false);
        matcher.update_cursor_by_offset(0);
        assert_eq!(matcher.current_match_index(), 0);

        matcher.update_cursor_by_offset(5);
        assert_eq!(matcher.current_match_index(), 0);

        matcher.update_cursor_by_offset(12);
        assert_eq!(matcher.current_match_index(), 1);

        matcher.update_cursor_by_offset(16);
        assert_eq!(matcher.current_match_index(), 1);

        matcher.update_cursor_by_offset(30);
        assert_eq!(matcher.current_match_index(), 2);

        matcher.update_cursor_by_offset(31);
        assert_eq!(matcher.current_match_index(), 2);
    }

    #[test]
    fn test_next_scroll_direction_returns_down_without_wrap() {
        assert!(matches!(
            next_scroll_direction(0, 1),
            Some(MoveDirection::Down)
        ));
    }

    #[test]
    fn test_next_scroll_direction_returns_none_on_wrap() {
        assert!(next_scroll_direction(2, 0).is_none());
    }

    #[test]
    fn test_next_scroll_direction_returns_none_for_single_match() {
        assert!(next_scroll_direction(0, 0).is_none());
    }

    #[test]
    fn test_prev_scroll_direction_returns_up_without_wrap() {
        assert!(matches!(
            prev_scroll_direction(2, 1),
            Some(MoveDirection::Up)
        ));
    }

    #[test]
    fn test_prev_scroll_direction_returns_none_on_wrap() {
        assert!(prev_scroll_direction(0, 2).is_none());
    }

    #[test]
    fn test_prev_scroll_direction_returns_none_for_single_match() {
        assert!(prev_scroll_direction(0, 0).is_none());
    }
}

use std::time::Duration;

use gpui::{App, Context, Entity, Task, Window};
use gpui_base::input::{Rope, SearchMatcher, SearchOptions, SearchSession};
use gpui_component::input::{SearchPanel, SearchTarget};

use crate::terminal::SearchMatches;

use super::Session;

#[derive(Default)]
pub(super) struct Find {
    pub(super) panel: Option<Entity<SearchPanel<Session>>>,
    pub(super) matches: SearchMatches,
    query_options: Option<(bool, SearchOptions)>,
    refresh: Option<Task<()>>,
}

impl Session {
    pub(super) fn open_find(session: &Entity<Self>, window: &mut Window, cx: &mut App) {
        let panel = session.read(cx).find.panel.clone().unwrap_or_else(|| {
            let panel = SearchPanel::new_compact(session.clone(), window, cx);
            session.update(cx, |this, cx| {
                this.find.panel = Some(panel.clone());
                cx.notify();
            });
            panel
        });
        let selection = (!panel.read(cx).is_open())
            .then(|| session.read(cx).selection_text())
            .flatten()
            .filter(|text| !text.contains(['\r', '\n']));
        panel.update(cx, |panel, cx| {
            panel.open_with_query(selection.as_deref().unwrap_or_default(), window, cx);
        });
    }

    pub(super) fn schedule_find_refresh(&mut self, cx: &Context<Self>) {
        if self.find.query_options.is_none() || self.find.refresh.is_some() {
            return;
        }
        let Some(panel) = self.find.panel.as_ref() else {
            return;
        };
        let panel = panel.downgrade();
        // Group successive PTY writes into one scan of the scrollback buffer.
        self.find.refresh = Some(cx.spawn(async move |session, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(80))
                .await;
            _ = session.update(cx, |this, _| this.find.refresh = None);
            _ = panel.update(cx, |panel, cx| panel.refresh(cx));
        }));
    }

    fn reveal_find_match(&mut self, cx: &mut Context<Self>) {
        if let Some(emulator) = &mut self.emulator {
            emulator.reveal_search_match(&self.find.matches);
            self.dirty = true;
            self.show_scrollbar(cx);
        }
    }
}

impl SearchTarget for Session {
    fn update_query(&mut self, query: &str, session: &mut SearchSession, cx: &mut Context<Self>) {
        self.find.refresh = None;
        let case_insensitive = session.case_insensitive;
        let options = session.options;
        let changed =
            session.query != query || self.find.query_options != Some((case_insensitive, options));
        if session.query != query {
            session.query = query.to_owned();
        }
        self.find.query_options = (!query.is_empty()).then_some((case_insensitive, options));
        let update_matcher = |matcher: &mut SearchMatcher, text: Rope| {
            if !changed {
                matcher.update(&text);
            } else if options.regex || options.whole_word {
                let pattern = crate::workspace::find::compile(query, case_insensitive, options);
                matcher.update_compiled_document(text, pattern);
            } else {
                matcher.update_document(text, query, case_insensitive);
            }
        };
        if query.is_empty() {
            session
                .matcher
                .update_document(Rope::new(), "", case_insensitive);
            self.find.matches = SearchMatches::default();
        } else if let Some(emulator) = &self.emulator {
            self.find.matches = emulator.search(&mut session.matcher, changed, update_matcher);
        } else {
            update_matcher(&mut session.matcher, Rope::new());
        }
        if changed && !session.matcher.is_empty() {
            self.reveal_find_match(cx);
        }
        cx.notify();
    }

    fn step_match(&mut self, previous: bool, session: &mut SearchSession, cx: &mut Context<Self>) {
        if self.find.refresh.is_some() {
            let query = session.query.clone();
            self.update_query(&query, session, cx);
        }
        if previous {
            session.matcher.next_back();
        } else {
            session.matcher.next();
        }
        self.find.matches.set_active(session.matcher.current());
        self.reveal_find_match(cx);
        cx.notify();
    }

    fn close_search(&mut self, cx: &mut Context<Self>) {
        self.find.query_options = None;
        self.find.refresh = None;
        self.find.matches = SearchMatches::default();
        cx.notify();
    }

    fn focus_search_target(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }
}

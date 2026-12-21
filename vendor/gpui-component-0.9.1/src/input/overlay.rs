use std::collections::HashMap;
use std::rc::Rc;

use gpui::{AnyElement, App, Entity, EntityId, Global, IntoElement, WeakEntity, Window};
use ropey::Rope;

use super::{
    FindHistoryEntry, InputBaseState, InputModeKind,
    popovers::{CodeActionMenu, CompletionMenu, HoverPopover},
    search::SearchPanel,
    search_history::SearchHistory,
};
use gpui_base::input::CompletionHighlighter;

#[derive(Default)]
struct EditorSearchHistories(HashMap<EntityId, Rc<dyn SearchHistory<FindHistoryEntry>>>);

impl Global for EditorSearchHistories {}

pub(super) fn set_editor_search_history(
    state: &Entity<crate::input::EditorState>,
    history: Rc<dyn SearchHistory<FindHistoryEntry>>,
    cx: &mut App,
) {
    if !cx.has_global::<EditorSearchHistories>() {
        cx.set_global(EditorSearchHistories::default());
    }
    let id = state.entity_id();
    let previous = cx
        .global_mut::<EditorSearchHistories>()
        .0
        .insert(id, history);
    if previous.is_none() {
        cx.observe_release(state, move |_, cx| {
            cx.global_mut::<EditorSearchHistories>().0.remove(&id);
        })
        .detach();
    }
}

struct InputOverlayRegistry<M: OverlayMode> {
    hosts: HashMap<EntityId, (WeakEntity<InputBaseState<M>>, InputOverlayHost<M>)>,
}

impl<M: OverlayMode> Default for InputOverlayRegistry<M> {
    fn default() -> Self {
        Self {
            hosts: HashMap::default(),
        }
    }
}

impl<M: OverlayMode> Global for InputOverlayRegistry<M> {}

struct InputOverlayHost<M: OverlayMode> {
    search: Entity<SearchPanel<InputBaseState<M>>>,
    search_signature: SearchSignature,
    /// The language-feature popovers. Only a code editor has them.
    lsp: Option<LspOverlays>,
}

/// Identifies one version of the search session, as the search panel shows it.
///
/// Everything the panel renders from is here, so an unchanged frame compares
/// equal and rebuilds nothing. Explicit focus requests are tracked by the
/// editor across mounts.
#[derive(PartialEq, Eq, Default)]
struct SearchSignature {
    open: bool,
    replace_mode: bool,
    query: String,
    anchor_offset: Option<usize>,
}

/// Identifies one version of an overlay's content.
///
/// Sync runs on every frame, so the check for "did this change" must not touch
/// the content itself: the completion list can hold hundreds of items, each
/// with its own documentation. The engine bumps a revision when it swaps the
/// content, and the popovers are keyed by cheap identity instead — a revision,
/// an `Rc` pointer, or a range.
#[derive(PartialEq, Eq, Default)]
struct OverlaySignature {
    open: bool,
    revision: u64,
}

/// The popovers driven by language features: completion, code actions, hover
/// and diagnostics. They belong to a code editor, so they are built and synced
/// by [`OverlayMode`], where the state's kind is concrete.
pub(crate) struct LspOverlays {
    completion: Entity<CompletionMenu>,
    code_actions: Entity<CodeActionMenu>,
    hover: Option<Entity<HoverPopover>>,
    completion_signature: OverlaySignature,
    code_action_signature: OverlaySignature,
    /// Highlighter last copied onto the completion menu.
    ///
    /// Compared by `Rc` identity, so swapping the host's closure repaints an
    /// open menu without rebuilding its items.
    completion_highlight: Option<Rc<CompletionHighlighter>>,
}

/// What the state read out of the engine for one sync pass.
///
/// Deliberately free of content: only what is needed to decide whether a
/// popover is shown and whether it changed. The content is read from the state
/// again, on the frames where it actually did.
pub(crate) struct LspSnapshot {
    completion: OverlaySignature,
    completion_start: Option<usize>,
    code_action: OverlaySignature,
    hover: bool,
}

impl LspSnapshot {
    fn has_overlay(&self) -> bool {
        self.completion.open || self.code_action.open || self.hover
    }
}

/// What the UI layer needs from each kind of input.
///
/// The UI layer is generic over the mode, so it cannot name the editor's state
/// type. This trait is the seam: the code-editor implementation is the only one
/// that builds language-feature popovers, and inside it the state is an
/// `Entity<EditorState>`, which those popovers take.
///
/// Entirely internal: nothing public is generic over the mode any more.
pub(crate) trait OverlayMode: InputModeKind + Sized {
    /// Reads the language-feature state this mode shows, if any.
    fn lsp_snapshot(_state: &InputBaseState<Self>, _cx: &App) -> Option<LspSnapshot> {
        None
    }

    /// Installs the routing that lets an open menu consume actions first.
    fn code_action_indicator(
        _state: &Entity<InputBaseState<Self>>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<AnyElement> {
        None
    }

    fn install_action_handler(_state: &Entity<InputBaseState<Self>>, _cx: &mut App) {}

    fn build_lsp(
        _state: &Entity<InputBaseState<Self>>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<LspOverlays> {
        None
    }

    fn sync_lsp(
        _lsp: &mut LspOverlays,
        _state: &Entity<InputBaseState<Self>>,
        _snapshot: &LspSnapshot,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }
}

impl OverlayMode for crate::input::InputMode {}
impl OverlayMode for crate::input::TextareaMode {}

impl OverlayMode for crate::input::EditorMode {
    fn code_action_indicator(
        state: &Entity<InputBaseState<Self>>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        state.update(cx, |editor, cx| {
            editor.refresh_code_action_indicator(window, cx)
        });
        super::popovers::code_action_indicator(state, window, cx)
    }

    fn install_action_handler(state: &Entity<InputBaseState<Self>>, cx: &mut App) {
        let id = state.entity_id();
        state.update(cx, move |state, _| {
            state.set_overlay_action_handler(move |kind, action, window, cx| {
                let menus = cx
                    .try_global::<InputOverlayRegistry<Self>>()
                    .and_then(|registry| registry.hosts.get(&id))
                    .and_then(|(_, host)| host.lsp.as_ref())
                    .map(|lsp| (lsp.completion.clone(), lsp.code_actions.clone()));
                let Some((completion, code_actions)) = menus else {
                    return false;
                };
                match kind {
                    gpui_base::input::InputOverlayKind::Completion => {
                        completion.update(cx, |menu, cx| menu.handle_action(action, window, cx))
                    }
                    gpui_base::input::InputOverlayKind::CodeAction => {
                        code_actions.update(cx, |menu, cx| menu.handle_action(action, window, cx))
                    }
                }
            });
        });
    }

    fn lsp_snapshot(state: &InputBaseState<Self>, _cx: &App) -> Option<LspSnapshot> {
        let completion = state.completion_menu_state();
        let code_actions = state.code_action_menu_state();
        Some(LspSnapshot {
            completion: OverlaySignature {
                open: completion.open,
                revision: completion.revision(),
            },
            completion_start: completion.trigger_start_offset,
            code_action: OverlaySignature {
                open: code_actions.open,
                revision: code_actions.revision(),
            },
            hover: state.hover_popover().is_some(),
        })
    }

    fn build_lsp(
        state: &Entity<InputBaseState<Self>>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<LspOverlays> {
        Some(LspOverlays {
            completion: CompletionMenu::new(state.clone(), window, cx),
            code_actions: CodeActionMenu::new(state.clone(), cx),
            hover: None,
            completion_signature: OverlaySignature::default(),
            code_action_signature: OverlaySignature::default(),
            completion_highlight: None,
        })
    }

    fn sync_lsp(
        lsp: &mut LspOverlays,
        state: &Entity<InputBaseState<Self>>,
        snapshot: &LspSnapshot,
        window: &mut Window,
        cx: &mut App,
    ) {
        let highlight = state.read(cx).lsp().completion_highlighter().clone();
        if lsp
            .completion_highlight
            .as_ref()
            .is_none_or(|current| !Rc::ptr_eq(current, &highlight))
        {
            lsp.completion_highlight = Some(highlight.clone());
            lsp.completion
                .update(cx, |menu, cx| menu.set_highlight(highlight, cx));
        }

        if snapshot.completion != lsp.completion_signature {
            lsp.completion_signature = OverlaySignature {
                open: snapshot.completion.open,
                revision: snapshot.completion.revision,
            };
            let open = snapshot.completion.open;
            let start = snapshot.completion_start;
            // Read the items only now, on a frame where they changed.
            let (query, items, (document_revision, caret), placement_session) = {
                let menu = state.read(cx).completion_menu_state();
                (
                    menu.query.clone(),
                    menu.items.clone(),
                    menu.origin(),
                    menu.placement_session(),
                )
            };
            lsp.completion.update(cx, |menu, cx| {
                if open {
                    menu.update_query(start.unwrap_or(caret), query);
                    menu.set_revision(
                        document_revision,
                        snapshot.completion.revision,
                        placement_session,
                    );
                    menu.show(caret, items, window, cx);
                } else {
                    menu.hide(cx);
                }
            });
        }

        // A code action session keeps the existing hover anchor and diagnostic rows.
        // Documentation can still arrive for that target.
        let hover = {
            let state = state.read(cx);
            state
                .code_action_hover()
                .or_else(|| state.hover_popover().cloned())
        };
        match (lsp.hover.as_ref(), hover) {
            (Some(surface), Some(hover)) => {
                if surface.read(cx).needs_update(&hover) {
                    surface.update(cx, |surface, cx| surface.update_hover(hover, cx));
                }
            }
            (None, Some(hover)) => {
                lsp.hover = Some(HoverPopover::new(state.clone(), hover, cx));
            }
            (Some(surface), None) if !surface.read(cx).closing() => {
                surface.update(cx, |surface, cx| surface.close(cx));
            }
            _ => {}
        }
        if snapshot.code_action != lsp.code_action_signature {
            let menu_state = state.read(cx).code_action_menu_state().clone();
            let open = snapshot.code_action.open;
            lsp.code_action_signature = OverlaySignature {
                open,
                revision: snapshot.code_action.revision,
            };
            if let Some(surface) = &lsp.hover {
                let scroll = surface.read(cx).scroll_handle().clone();
                lsp.code_actions
                    .update(cx, |menu, cx| menu.sync(menu_state, &scroll, cx));
                surface.update(cx, |surface, cx| {
                    surface.set_code_actions(open.then(|| lsp.code_actions.clone()), cx);
                });
            }
        }
        if lsp
            .hover
            .as_ref()
            .is_some_and(|hover| !hover.read(cx).visible(window, cx))
        {
            lsp.hover = None;
        }
    }
}

#[derive(Default)]
pub(super) struct InputOverlays {
    pub search: Option<AnyElement>,
    pub floating: Vec<AnyElement>,
}

impl InputOverlays {
    #[cfg(test)]
    fn len(&self) -> usize {
        usize::from(self.search.is_some()) + self.floating.len()
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.search.is_none() && self.floating.is_empty()
    }
}

impl<M: OverlayMode> InputOverlayHost<M> {
    fn new(state: Entity<InputBaseState<M>>, window: &mut Window, cx: &mut App) -> Self {
        let search = SearchPanel::new(state.clone(), window, cx);
        if let Some(history) = cx
            .try_global::<EditorSearchHistories>()
            .and_then(|registry| registry.0.get(&state.entity_id()))
            .cloned()
        {
            search.update(cx, |search, _| search.set_history(history));
        }
        Self {
            search,
            search_signature: SearchSignature::default(),
            lsp: M::build_lsp(&state, window, cx),
        }
    }

    fn sync(
        &mut self,
        state: &Entity<InputBaseState<M>>,
        floating_search: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> InputOverlays {
        let snapshot = M::lsp_snapshot(state.read(cx), cx);
        let (search_open, replace_mode, focus_requested, search_session) = {
            let state = state.read(cx);
            let search = state.search_session();
            (
                search.open,
                search.replace_mode,
                state.take_search_focus_request(),
                search.clone(),
            )
        };

        let panel_replace_mode = self.search.read(cx).replace_mode();
        self.search.update(cx, |panel, _| {
            panel.set_floating(floating_search);
            panel.sync_session(&search_session);
        });

        let search_signature = SearchSignature {
            open: search_open,
            replace_mode,
            query: search_session.query.clone(),
            anchor_offset: search_session.anchor_offset,
        };
        if focus_requested || search_signature != self.search_signature {
            // The panel writes query and replacement-mode changes back into the
            // session. Re-showing it for that echo would select the query or steal
            // focus from replacement, so preserve changes the panel already holds.
            // External mode changes still move focus out of a hidden replace field.
            //
            // `anchor_offset` stays out of this comparison. A changed query records
            // the viewport there in the same write the panel just made, and treating
            // that as a new session selects the field, so the next character
            // replaces the one just typed.
            let was = &self.search_signature;
            let query_echo = search_open
                && was.open
                && (was.replace_mode == search_signature.replace_mode
                    || panel_replace_mode == search_signature.replace_mode)
                && !focus_requested
                && self.search.read(cx).query(cx) == search_session.query;
            self.search_signature = search_signature;
            if !query_echo {
                self.search.update(cx, |panel, cx| {
                    if search_open {
                        let selected = Rope::from(search_session.query.clone());
                        let visible = search_session.anchor_offset.map(|offset| offset..offset);
                        panel.show_with_focus(
                            &selected,
                            replace_mode,
                            visible,
                            focus_requested && !cfg!(test),
                            window,
                            cx,
                        );
                    } else {
                        let was_focused = panel.has_focus(window, cx);
                        panel.hide_with_focus(was_focused && !cfg!(test), window, cx);
                    }
                });
            }
        }

        if let (Some(lsp), Some(snapshot)) = (self.lsp.as_mut(), snapshot.as_ref()) {
            M::sync_lsp(lsp, state, snapshot, window, cx);
        }

        let search = search_open.then(|| self.search.clone().into_any_element());
        let mut floating = Vec::with_capacity(3);
        if let (Some(lsp), Some(snapshot)) = (self.lsp.as_ref(), snapshot.as_ref()) {
            if snapshot.completion.open {
                floating.push(lsp.completion.clone().into_any_element());
            }
            if let Some(hover) = lsp.hover.as_ref() {
                floating.push(hover.clone().into_any_element());
            }
        }
        InputOverlays { search, floating }
    }
}

pub(super) fn search_has_focus(
    state: &Entity<crate::input::EditorState>,
    window: &Window,
    cx: &App,
) -> bool {
    cx.try_global::<InputOverlayRegistry<crate::input::EditorMode>>()
        .and_then(|registry| registry.hosts.get(&state.entity_id()))
        .is_some_and(|(_, host)| host.search.read(cx).has_focus(window, cx))
}

pub(super) fn search_is_composing(state: &Entity<crate::input::EditorState>, cx: &App) -> bool {
    cx.try_global::<InputOverlayRegistry<crate::input::EditorMode>>()
        .and_then(|registry| registry.hosts.get(&state.entity_id()))
        .is_some_and(|(_, host)| host.search.read(cx).is_composing(cx))
}

pub(super) fn render_overlays<M: OverlayMode>(
    state: &Entity<InputBaseState<M>>,
    floating_search: bool,
    window: &mut Window,
    cx: &mut App,
) -> InputOverlays {
    M::install_action_handler(state, cx);
    let indicator = M::code_action_indicator(state, window, cx);
    let has_overlay = {
        let state = state.read(cx);
        state.search_session().open
            || M::lsp_snapshot(state, cx).is_some_and(|lsp| lsp.has_overlay())
    };
    let leaving = cx
        .try_global::<InputOverlayRegistry<M>>()
        .and_then(|registry| registry.hosts.get(&state.entity_id()))
        .and_then(|(_, host)| host.lsp.as_ref())
        .is_some_and(|lsp| lsp.hover.is_some());
    if !has_overlay && !leaving {
        if cx.has_global::<InputOverlayRegistry<M>>() {
            let registry = cx.global_mut::<InputOverlayRegistry<M>>();
            registry.hosts.remove(&state.entity_id());
            registry
                .hosts
                .retain(|_, (owner, _)| owner.upgrade().is_some());
        }
        return InputOverlays {
            search: None,
            floating: indicator.into_iter().collect(),
        };
    }

    if !cx.has_global::<InputOverlayRegistry<M>>() {
        cx.set_global(InputOverlayRegistry::<M>::default());
    }

    let id = state.entity_id();
    let mut host = cx
        .global_mut::<InputOverlayRegistry<M>>()
        .hosts
        .remove(&id)
        .map(|(_, host)| host)
        .unwrap_or_else(|| InputOverlayHost::new(state.clone(), window, cx));
    let mut overlays = host.sync(state, floating_search, window, cx);
    overlays.floating.extend(indicator);
    if has_overlay || !overlays.floating.is_empty() {
        // A keyed token keeps the host available to action dispatch while this
        // editor is mounted. Its release removes strong references held by the
        // registry after the editor is switched out or closed.
        window.use_keyed_state(("input-overlay-lifetime", id), cx, |_, cx| {
            cx.on_release(move |_: &mut (), cx| {
                cx.global_mut::<InputOverlayRegistry<M>>().hosts.remove(&id);
            })
            .detach();
        });
        cx.global_mut::<InputOverlayRegistry<M>>()
            .hosts
            .insert(id, (state.downgrade(), host));
    }
    overlays
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext as _, ParentElement, Render, SharedString, Styled, div};
    use gpui_base::input::CodeActionItem;
    use gpui_base::input::DiagnosticEntry;
    use lsp_types::{CodeAction, CompletionItem, Hover, HoverContents, MarkedString};

    struct OverlayProbe {
        state: Entity<crate::input::EditorState>,
    }

    impl Render for OverlayProbe {
        fn render(
            &mut self,
            _window: &mut Window,
            _cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            div()
        }
    }

    /// Asking for search again, while it is already open, must re-select the query.
    ///
    /// Re-invoking search leaves every other part of the session identical, so a
    /// sync keyed only on that state reads it as an unchanged frame and drops the
    /// request: the field keeps whatever caret the user left in it and the
    /// shortcut looks dead. `activation_revision` is what carries the second
    /// request through, and the echo guard below it is what must survive that.
    #[gpui::test]
    fn reopening_search_reselects_the_query(cx: &mut gpui::TestAppContext) {
        cx.update(crate::init);
        let (probe, cx) = cx.add_window_view(|window, cx| OverlayProbe {
            state: cx.new(|cx| crate::input::EditorState::new(window, cx).searchable(true)),
        });
        let state = probe.read_with(cx, |probe, _| probe.state.clone());

        cx.update(|window, cx| {
            state.update(cx, |state, cx| {
                state.set_value("foo bar foo", window, cx);
                state.set_selected_range(0..3, cx);
                state.open_search(false, cx);
            });

            let mut host = InputOverlayHost::new(state.clone(), window, cx);
            host.sync(&state, window, cx);

            let search_input = host.search.read(cx).search_input().clone();
            assert_eq!(search_input.read(cx).value(), "foo");
            assert_eq!(
                search_input.read(cx).selected_range(),
                0..3,
                "opening search selects the query it seeded the field with"
            );

            // The user drops the caret into the field. An untouched frame must
            // leave it there — this is the echo guard, and a fix that reshows the
            // panel on every frame would fail here instead of silently annoying.
            search_input.update(cx, |input, cx| input.unselect(window, cx));
            host.sync(&state, window, cx);
            assert!(
                search_input.read(cx).selected_range().is_empty(),
                "an unchanged frame must not touch the field"
            );

            // The shortcut again, with the session already open and nothing else
            // about it moved.
            state.update(cx, |state, cx| state.open_search(false, cx));
            host.sync(&state, window, cx);
            assert_eq!(
                search_input.read(cx).selected_range(),
                0..3,
                "re-invoking search must select the query again"
            );
        });
    }

    /// Reopening search must preserve navigation already owned by Base.
    ///
    /// Closing and reopening Find keeps the previous occurrence in browsers.
    /// Neither Base reopening the session nor the styled panel echoing its
    /// retained query may reset the current match to zero.
    #[gpui::test]
    fn reopening_search_panel_preserves_the_previous_match(cx: &mut gpui::TestAppContext) {
        cx.update(crate::init);
        let (probe, cx) = cx.add_window_view(|window, cx| OverlayProbe {
            state: cx.new(|cx| crate::input::EditorState::new(window, cx).searchable(true)),
        });
        let state = probe.read_with(cx, |probe, _| probe.state.clone());

        cx.update(|window, cx| {
            state.update(cx, |state, cx| {
                state.set_value("foo bar foo baz foo", window, cx);
                state.open_search(false, cx);
                state.set_search_query("foo", true, cx);
                assert_eq!(state.next_search_match(cx), Some(8..11));
                assert_eq!(state.search_session().matcher.current_match_index(), 1);
                state.close_search(cx);
                state.open_search(false, cx);
                assert_eq!(state.search_session().matcher.current_match_index(), 1);
            });

            let mut host = InputOverlayHost::new(state.clone(), window, cx);
            host.sync(&state, window, cx);

            state.read_with(cx, |state, _| {
                assert_eq!(state.search_session().matcher.current_match_index(), 1);
                assert_eq!(state.search_session().matcher.label(), "2/3");
            });

            state.update(cx, |state, cx| {
                assert_eq!(state.next_search_match(cx), Some(16..19));
            });
        });
    }

    /// A frame that changed nothing must not rebuild the popovers.
    ///
    /// Sync runs every frame, so the change check has to be cheap and stable.
    /// It is keyed on a revision the engine bumps when it swaps the content;
    /// forgetting to bump, or comparing the content itself again, both show up
    /// here.
    #[gpui::test]
    fn unchanged_content_keeps_the_overlay_signature(cx: &mut gpui::TestAppContext) {
        cx.update(crate::init);
        let (probe, cx) = cx.add_window_view(|window, cx| OverlayProbe {
            state: cx.new(|cx| crate::input::EditorState::new(window, cx).language("sql")),
        });
        let state = probe.read_with(cx, |probe, _| probe.state.clone());

        cx.update(|window, cx| {
            state.update(cx, |state, cx| {
                state.present_completion_items(
                    0,
                    "f",
                    vec![CompletionItem {
                        label: "foo".into(),
                        ..Default::default()
                    }],
                    cx,
                );
            });

            let mut host = InputOverlayHost::new(state.clone(), window, cx);
            host.sync(&state, window, cx);
            let after_first = host.lsp.as_ref().unwrap().completion_signature.revision;

            // A second pass over untouched content.
            host.sync(&state, window, cx);
            assert_eq!(
                host.lsp.as_ref().unwrap().completion_signature.revision,
                after_first,
                "an unchanged frame must not bump the signature"
            );

            // Swapping the items must be noticed.
            state.update(cx, |state, cx| {
                state.present_completion_items(
                    0,
                    "f",
                    vec![CompletionItem {
                        label: "bar".into(),
                        ..Default::default()
                    }],
                    cx,
                );
            });
            host.sync(&state, window, cx);
            assert_ne!(
                host.lsp.as_ref().unwrap().completion_signature.revision,
                after_first,
                "new items must be noticed"
            );
        });
    }

    #[gpui::test]
    fn facade_materializes_all_base_overlay_sessions(cx: &mut gpui::TestAppContext) {
        cx.update(crate::init);
        let (probe, cx) = cx.add_window_view(|window, cx| OverlayProbe {
            state: cx.new(|cx| {
                crate::input::EditorState::new(window, cx)
                    .language("sql")
                    .searchable(true)
                    .replaceable(true)
            }),
        });
        let state = probe.read_with(cx, |probe, _| probe.state.clone());
        cx.update(|window, cx| {
            assert!(render_overlays(&state, true, window, cx).is_empty());
            assert!(state.read(cx).has_overlay_action_handler());
            state.update(cx, |state, cx| {
                state.set_value("foo bar foo", window, cx);
                state.set_selected_range(4..7, cx);
                state.open_search(true, cx);
                assert_eq!(state.search_session().query, "bar");
                assert!(state.search_session().replace_mode);
                state.present_completion_items(
                    0,
                    "f",
                    vec![CompletionItem {
                        label: "foo".into(),
                        ..Default::default()
                    }],
                    cx,
                );
                state.present_code_actions(
                    vec![CodeActionItem {
                        provider_id: SharedString::from("test"),
                        action: CodeAction {
                            title: "Fix".into(),
                            ..Default::default()
                        },
                    }],
                    cx,
                );
                state.present_hover(
                    0..1,
                    Hover {
                        contents: HoverContents::Scalar(MarkedString::String("docs".into())),
                        range: None,
                    },
                    cx,
                );
                state.present_diagnostic(DiagnosticEntry::default(), cx);
            });

            let mut host = InputOverlayHost::new(state.clone(), window, cx);
            let overlays = host.sync(&state, true, window, cx);
            assert!(overlays.search.is_some());
            assert_eq!(overlays.floating.len(), 2);
            assert_eq!(overlays.len(), 3);
            assert_eq!(render_overlays(&state, true, window, cx).len(), 3);
            assert!(
                cx.global::<InputOverlayRegistry<crate::input::EditorMode>>()
                    .hosts
                    .contains_key(&state.entity_id())
            );

            state.update(cx, |state, cx| {
                assert!(state.route_overlay_action(Box::new(super::super::Escape), window, cx));
                assert!(!state.completion_menu_state().open);
                state.dismiss_code_action_overlay(cx);
                state.close_search(cx);
                state.clear_hover_state(cx);
                state.clear_diagnostic_popover(cx);
            });
            assert!(host.sync(&state, true, window, cx).is_empty());
            assert!(render_overlays(&state, true, window, cx).is_empty());
            assert!(
                !cx.global::<InputOverlayRegistry<crate::input::EditorMode>>()
                    .hosts
                    .contains_key(&state.entity_id())
            );
        });

        let dropped_owner = cx.update(|window, cx| {
            let ephemeral = cx.new(|cx| {
                crate::input::EditorState::new(window, cx)
                    .language("sql")
                    .searchable(true)
            });
            ephemeral.update(cx, |state, cx| state.open_search(false, cx));
            assert_eq!(render_overlays(&ephemeral, true, window, cx).len(), 1);
            ephemeral.update(cx, |state, cx| state.close_search(cx));
            assert!(render_overlays(&ephemeral, true, window, cx).is_empty());
            assert!(
                !cx.global::<InputOverlayRegistry<crate::input::EditorMode>>()
                    .hosts
                    .contains_key(&ephemeral.entity_id())
            );
            let owner = ephemeral.downgrade();
            drop(ephemeral);
            owner
        });
        cx.run_until_parked();
        assert!(dropped_owner.upgrade().is_none());
    }

    /// Typing a query must keep every character, including the first.
    ///
    /// Opening search anchors nothing when the query did not change. The first
    /// character anchors the matcher to the viewport, and that anchor change
    /// used to look like a new search session: the next frame selected the
    /// field, so the following character replaced the one just typed.
    ///
    /// Each character is its own update, with a frame after the query write,
    /// the same split as a real keystroke. One update that types the whole
    /// word hides the bug, because the anchor is set and cleared again before
    /// the overlay looks.
    #[gpui::test]
    fn typing_a_search_query_keeps_the_first_character(cx: &mut gpui::TestAppContext) {
        use crate::input::Editor;
        use gpui::{Bounds, WindowBounds, WindowOptions, px, size};

        struct SearchProbe {
            state: Entity<crate::input::EditorState>,
        }

        impl Render for SearchProbe {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .child(Editor::new(&self.state).size_full())
            }
        }

        cx.update(crate::init);
        let mut editor = None;
        let window = cx
            .update(|cx| {
                cx.open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds {
                            origin: Default::default(),
                            size: size(px(800.), px(480.)),
                        })),
                        ..Default::default()
                    },
                    |window, cx| {
                        let state = cx.new(|cx| {
                            crate::input::EditorState::new(window, cx)
                                .default_value("{\"host\": \"a.test\"}")
                        });
                        editor = Some(state.clone());
                        let probe = cx.new(|_| SearchProbe { state });
                        cx.new(|cx| crate::Root::new(probe, window, cx))
                    },
                )
            })
            .unwrap();
        let state = editor.unwrap();
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);

        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        cx.update(|_window, cx| {
            state.update(cx, |state, cx| state.open_search(false, cx));
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });

        let search_input = cx.update(|_, cx| {
            cx.global::<InputOverlayRegistry<crate::input::EditorMode>>()
                .hosts
                .get(&state.entity_id())
                .expect("open search registers an overlay host")
                .1
                .search
                .clone()
        });
        let search_input = search_input.read_with(&cx, |panel, _| panel.search_input().clone());
        cx.update(|window, cx| {
            search_input.update(cx, |input, cx| input.focus(window, cx));
        });

        let mut expected = String::new();
        for ch in ['h', 'o', 's', 't'] {
            cx.update(|window, cx| {
                let text = ch.to_string();
                let mut key = gpui::Keystroke::parse_with_os(&text, cx.platform_info().os)
                    .expect("a letter is a keystroke");
                key.key_char = Some(text.into());
                window.dispatch_keystroke(key, cx);
            });
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
            });
            expected.push(ch);
            search_input.read_with(&cx, |input, _| {
                assert_eq!(
                    input.value().to_string(),
                    expected,
                    "the search field must keep every character typed so far"
                );
            });
        }
        state.read_with(&cx, |state, _| {
            assert_eq!(state.search_session().query, "host");
        });
    }
}

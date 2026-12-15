use gpui::{App, Div, Entity, InteractiveElement as _, IntoElement, RenderOnce, Stateful, Window};

use super::{EditorMode, InputBaseState, InputModeKind};

/// State for source-code editing.
///
/// This is the shared editing engine in its code-editor kind. Languages, line
/// numbers, folding, indent guides, diagnostics, decorations, and the LSP
/// providers exist on this kind only, so an ordinary input or textarea never
/// exposes them.
pub type EditorState = InputBaseState<EditorMode>;

impl InputModeKind for EditorMode {
    const MULTI_LINE: bool = true;
    const CODE_EDITOR: bool = true;

    type Extras = super::EditorExtras;

    fn hover_definition_style(
        state: &InputBaseState<Self>,
        _cx: &App,
    ) -> Option<(std::ops::Range<usize>, gpui::HighlightStyle)> {
        state.hover_definition_style()
    }

    fn hover_definition_hitbox(
        state: &InputBaseState<Self>,
        window: &mut Window,
        _cx: &App,
    ) -> Option<gpui::Hitbox> {
        state.hover_definition_hitbox(window)
    }

    fn matching_bracket_highlights(
        state: &InputBaseState<Self>,
        cx: &App,
    ) -> Vec<(std::ops::Range<usize>, &'static str)> {
        state.matching_bracket_highlights(cx)
    }

    fn reset_language_features(state: &mut InputBaseState<Self>) {
        state.extras.lsp.reset();
    }

    fn pause_language_features_for_ime(
        state: &mut InputBaseState<Self>,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) {
        state.hide_context_menu_for_edit(cx);
        state.clear_inline_completion(cx);
        state.extras.hover_popover = None;
        state.extras.dismissed_hover_target = None;
        state.extras.hover_definition.clear();
        state.extras.lsp.pause_for_ime();
    }

    fn reset_annotations(state: &mut InputBaseState<Self>) {
        state.extras.hover_popover = None;
        state.extras.dismissed_hover_target = None;
        state.extras.lsp._hover_task = gpui::Task::ready(Ok(()));
        state.extras.lsp.reset_semantic_tokens();
        state.extras.decorations.clear();
        state.extras.range_decorations.clear();
        state.extras.gutter_decorations.clear();
        state.extras.gutter_icons.clear();
        state.extras.gutter_hunk = None;
        state.extras.overview_ruler_decorations.clear();
    }

    fn editing_syntax_context(state: &InputBaseState<Self>, offset: usize) -> super::SyntaxContext {
        state.syntax_context_at(offset)
    }

    fn adjust_annotations(
        state: &mut InputBaseState<Self>,
        range: &std::ops::Range<usize>,
        new_len: usize,
    ) {
        state.adjust_language_hover_for_edit(range, new_len);
        state
            .extras
            .lsp
            .adjust_semantic_tokens(state.document_revision, range, new_len);
        state.extras.decorations.adjust_for_edit(range, new_len);
        state
            .extras
            .range_decorations
            .adjust_for_edit(range, new_len);
        state
            .extras
            .gutter_decorations
            .adjust_for_edit(range, new_len);
        state.extras.gutter_icons.adjust_for_edit(range, new_len);
        state
            .extras
            .overview_ruler_decorations
            .adjust_for_edit(range, new_len);
    }

    fn refresh_language_features(
        state: &mut InputBaseState<Self>,
        window: &mut Window,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) {
        let text = state.text().clone();
        state
            .extras
            .lsp
            .update(&text, state.document_revision, window, cx);
    }

    fn accept_inline_completion(
        state: &mut InputBaseState<Self>,
        window: &mut Window,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) -> bool {
        state.accept_inline_completion(window, cx)
    }

    fn has_inline_completion(state: &InputBaseState<Self>) -> bool {
        state.has_inline_completion()
    }

    fn on_click(
        state: &mut InputBaseState<Self>,
        event: &gpui::MouseDownEvent,
        offset: usize,
        window: &mut Window,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) -> bool {
        state.handle_click_hover_definition(event, offset, window, cx)
    }

    fn clear_hover_state(
        state: &mut InputBaseState<Self>,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) {
        state.clear_hover_state(cx);
    }

    fn leave_hover_hitbox(state: &gpui::Entity<InputBaseState<Self>>, cx: &mut App) {
        let editor = state.read(cx);
        if editor.has_pending_pointer_hover() || editor.extras.dismissed_hover_target.is_some() {
            state.update(cx, |editor, cx| {
                editor.extras.dismissed_hover_target = None;
                if editor.has_pending_pointer_hover() {
                    editor.clear_hover_state(cx);
                }
            });
        }
    }

    fn cancel_pending_keyboard_hover(state: &gpui::Entity<InputBaseState<Self>>, cx: &mut App) {
        if state.read(cx).has_pending_keyboard_hover() {
            state.update(cx, |editor, cx| editor.clear_hover_state(cx));
        }
    }

    fn dismiss_hover(
        state: &mut InputBaseState<Self>,
        window: &mut Window,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) -> bool {
        state.dismiss_language_hover(window, cx)
    }

    fn validate_hover_anchor(
        state: &mut InputBaseState<Self>,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) {
        state.validate_language_hover(cx);
    }

    fn on_text_typed(
        state: &mut InputBaseState<Self>,
        range: &std::ops::Range<usize>,
        text: &str,
        window: &mut Window,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) {
        state.handle_completion_trigger(range, text, window, cx);
    }

    fn on_text_deleted(
        state: &mut InputBaseState<Self>,
        text: ropey::RopeSlice<'_>,
        window: &mut Window,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) {
        state.handle_completion_deletion(text, window, cx);
    }

    fn clear_inline_completion(
        state: &mut InputBaseState<Self>,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) {
        state.clear_inline_completion(cx);
    }

    fn hide_context_menu(
        state: &mut InputBaseState<Self>,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) {
        state.hide_context_menu(cx);
    }

    fn hide_context_menu_for_edit(
        state: &mut InputBaseState<Self>,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) {
        state.hide_context_menu_for_edit(cx);
    }

    fn is_context_menu_open(state: &InputBaseState<Self>, cx: &App) -> bool {
        state.is_context_menu_open(cx)
    }

    fn handle_context_menu_action(
        state: &mut InputBaseState<Self>,
        action: Box<dyn gpui::Action>,
        window: &mut Window,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) -> bool {
        state.handle_action_for_context_menu(action, window, cx)
    }

    fn on_hover_definition(
        state: &mut InputBaseState<Self>,
        offset: usize,
        window: &mut Window,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) {
        state.handle_hover_definition(offset, window, cx);
    }

    fn on_mouse_move(
        state: &mut InputBaseState<Self>,
        event: &gpui::MouseMoveEvent,
        window: &mut Window,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) {
        state.handle_mouse_move(event, window, cx);
    }

    fn drive_highlighter(
        highlighter: &std::rc::Rc<std::cell::RefCell<Option<Box<dyn super::InputHighlighter>>>>,
        edit: super::InputEdit,
        text: &ropey::Rope,
        folding: bool,
        window: &mut Window,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) {
        let mut highlighter = highlighter.borrow_mut();
        let Some(highlighter) = highlighter.as_mut() else {
            return;
        };
        highlighter.update(Some(edit), text, folding, window, cx);
    }

    fn drive_highlighter_batch(
        highlighter: &std::rc::Rc<std::cell::RefCell<Option<Box<dyn super::InputHighlighter>>>>,
        edits: &[(super::InputEdit, ropey::Rope)],
        folding: bool,
        window: &mut Window,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) {
        let mut highlighter = highlighter.borrow_mut();
        let Some(highlighter) = highlighter.as_mut() else {
            return;
        };
        highlighter.update_batch(edits, folding, window, cx);
    }

    fn register_actions(
        element: Stateful<Div>,
        entity: &Entity<InputBaseState<Self>>,
        window: &mut Window,
    ) -> Stateful<Div> {
        element
            .key_context("Input mode=editor")
            .on_action(window.listener_for(entity, InputBaseState::on_action_toggle_code_actions))
            .on_action(window.listener_for(entity, InputBaseState::on_action_rename_symbol))
            .on_action(window.listener_for(entity, InputBaseState::on_action_show_completions))
            .on_action(window.listener_for(entity, InputBaseState::on_action_go_to_definition))
            .on_action(window.listener_for(entity, InputBaseState::add_cursor_above))
            .on_action(window.listener_for(entity, InputBaseState::add_cursor_below))
            .on_action(window.listener_for(entity, InputBaseState::select_next_occurrence))
            .on_action(window.listener_for(entity, InputBaseState::skip_next_occurrence))
            .on_action(window.listener_for(entity, InputBaseState::select_all_occurrences))
            .on_action(window.listener_for(entity, InputBaseState::add_cursors_to_line_ends))
            .on_action(window.listener_for(entity, InputBaseState::undo_cursor))
            .on_action(window.listener_for(entity, InputBaseState::redo_cursor))
    }
}

impl EditorState {
    /// The LSP providers and their cached results.
    ///
    /// This exists on the editor alone: an ordinary input or textarea has no
    /// language server, and no field to reach one through.
    pub fn lsp(&self) -> &super::Lsp {
        &self.extras.lsp
    }

    /// The LSP providers, mutably. Configure the providers through this.
    pub fn lsp_mut(&mut self) -> &mut super::Lsp {
        &mut self.extras.lsp
    }

    pub(crate) fn file_highlight_styles(
        &self,
        range: &std::ops::Range<usize>,
        resolver: &dyn super::HighlightStyleResolver,
    ) -> Vec<(std::ops::Range<usize>, gpui::HighlightStyle)> {
        let highlighter = self.mode.highlighter();
        let syntax = highlighter
            .and_then(|highlighter| Some(highlighter.borrow().as_ref()?.styles(range, resolver)))
            .unwrap_or_default();
        let semantics = self.lsp().semantic_tokens_for_range(
            self.text(),
            self.document_revision,
            range,
            resolver,
        );
        let brackets = highlighter
            .and_then(|highlighter| {
                Some(
                    highlighter
                        .borrow()
                        .as_ref()?
                        .bracket_styles(range, resolver),
                )
            })
            .unwrap_or_default();
        super::element::combine_highlights(syntax, semantics.into_iter().chain(brackets))
    }

    /// Return the matched UTF-8 byte ranges and capture name of the bracket pair adjacent to `offset`.
    pub fn matching_bracket_pair_at(
        &self,
        offset: usize,
        check_before: bool,
    ) -> Option<(std::ops::Range<usize>, std::ops::Range<usize>, &'static str)> {
        self.mode
            .highlighter()?
            .borrow()
            .as_ref()?
            .matching_bracket_pair(offset, check_before)
    }

    /// Return the matched bracket byte ranges and capture names at the active cursor, if any.
    pub fn matching_bracket_highlights(
        &self,
        cx: &App,
    ) -> Vec<(std::ops::Range<usize>, &'static str)> {
        if !self.selected_range().is_empty() || self.is_composing() || self.masked {
            return Vec::new();
        }
        let cursor = self.cursor();
        let check_before = !self.modal_editing;
        if self.has_projected_source() {
            return self
                .projected_bracket_matcher
                .as_ref()
                .map_or_else(Vec::new, |matcher| matcher(cursor, check_before, cx));
        }
        let Some((a, b, capture)) = self.matching_bracket_pair_at(cursor, check_before) else {
            return Vec::new();
        };
        let is_valid_bracket = |range: &std::ops::Range<usize>| {
            range.len() == 1
                && range.end <= self.text.len()
                && matches!(
                    self.text.byte(range.start),
                    b'(' | b')' | b'[' | b']' | b'{' | b'}'
                )
        };
        if is_valid_bracket(&a) && is_valid_bracket(&b) {
            vec![(a, capture), (b, capture)]
        } else {
            Vec::new()
        }
    }

    /// Return the matched bracket byte ranges at the active cursor, if any.
    pub fn matching_bracket_ranges(&self, cx: &App) -> Vec<std::ops::Range<usize>> {
        self.matching_bracket_highlights(cx)
            .into_iter()
            .map(|(range, _)| range)
            .collect()
    }

    /// Syntax context at `offset`, or `Code` when the language has no provider.
    #[doc(hidden)]
    pub fn syntax_context_at(&self, offset: usize) -> super::SyntaxContext {
        self.mode.syntax_context_at(&self.text, offset)
    }
}

/// An unstyled source-code editor.
#[derive(IntoElement)]
pub struct Editor {
    state: Entity<EditorState>,
}

impl Editor {
    pub fn new(state: &Entity<EditorState>) -> Self {
        Self {
            state: state.clone(),
        }
    }
}

impl RenderOnce for Editor {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.state
    }
}

/// What a code editor exposes to the renderer. See [`crate::input::InputExtras`].
impl crate::input::InputExtras for super::EditorExtras {
    fn decoration_layers(&self) -> Vec<&[super::TextDecoration]> {
        self.decorations.iter().collect()
    }

    fn range_decorations(&self, ranges: &[std::ops::Range<usize>]) -> Vec<&super::RangeDecoration> {
        self.range_decorations.intersecting(ranges)
    }

    fn gutter_decorations_width(&self) -> Option<gpui::Pixels> {
        self.gutter_decorations
            .has_collections()
            .then_some(self.gutter_decorations_width)
    }

    fn interactive_gutter(&self) -> bool {
        self.interactive_gutter
    }

    fn gutter_hunk(&self) -> Option<&super::GutterHunk> {
        self.gutter_hunk.as_ref()
    }

    fn gutter_decorations(&self, range: std::ops::Range<usize>) -> Vec<&super::GutterDecoration> {
        self.gutter_decorations.intersecting(&[range])
    }

    fn gutter_icons(&self, range: std::ops::Range<usize>) -> Vec<&super::GutterIcon> {
        self.gutter_icons.intersecting(&[range])
    }

    fn has_gutter_icons(&self) -> bool {
        self.gutter_icons.iter().any(|icons| !icons.is_empty())
    }

    fn overview_ruler_decorations(&self) -> Vec<&super::OverviewRulerDecoration> {
        self.overview_ruler_decorations.iter().flatten().collect()
    }

    fn overview_ruler_revision(&self) -> u64 {
        self.overview_ruler_decorations.revision()
    }

    fn overview_ruler_gutter_revision(&self) -> Option<u64> {
        self.navigable_overview_ruler
            .then(|| self.gutter_decorations.revision())
    }

    fn overview_ruler_gutter(&self) -> Vec<&super::GutterDecoration> {
        self.gutter_decorations
            .iter()
            .flatten()
            .filter(|mark| mark.shows_in_overview())
            .collect()
    }

    fn semantic_token_styles(
        &self,
        text: &ropey::Rope,
        revision: u64,
        range: &std::ops::Range<usize>,
        resolver: &dyn crate::input::HighlightStyleResolver,
    ) -> Vec<(std::ops::Range<usize>, gpui::HighlightStyle)> {
        self.lsp
            .semantic_tokens_for_range(text, revision, range, resolver)
    }

    fn document_color_swatches(
        &self,
        text: &ropey::Rope,
        range: &std::ops::Range<usize>,
    ) -> Vec<(std::ops::Range<usize>, gpui::Hsla)> {
        self.lsp.document_colors_for_range(text, range)
    }

    fn hover_symbol_range(&self) -> Option<std::ops::Range<usize>> {
        self.hover_popover
            .as_ref()
            .filter(|session| session.hover.is_some() && session.diagnostics.is_empty())
            .map(|session| session.symbol_range.clone())
    }

    fn inline_completion_item(&self) -> Option<&lsp_types::InlineCompletionItem> {
        self.inline_completion.item.as_ref()
    }

    fn context_menu_capabilities(&self) -> (bool, bool, bool) {
        (
            self.lsp.definition_provider.is_some(),
            self.lsp
                .code_action_providers
                .iter()
                .any(|provider| provider.supports_code_actions()),
            self.lsp
                .code_action_providers
                .iter()
                .any(|provider| provider.supports_rename()),
        )
    }
}

mod clear_button;
mod content_type;
mod input;
mod token;
pub use gpui_base::input::{
    ActivateToken, InlineToken, InlineTokenClickEvent, InlineTokenContext, InlineTokenError,
    InlineTokenHoverEvent, InlineTokenSpan, InputContent,
};
pub use token::InputToken;
pub mod language_config;
mod number_input;
mod otp_input;
mod overlay;
pub(crate) mod popovers;
pub use popovers::{
    CaretAnchoredPopup, render_link_hover, set_hover_markdown_extensions, style_hover_preview,
};
mod search;
pub use search::DocumentFind;
#[doc(hidden)]
pub use search::{
    FindMatchOption, FindMatchOptionsLayout, SearchPanel, SearchTarget, find_match_options,
    floating_search_overlay,
};
mod search_history;
#[doc(hidden)]
pub use search::FindHistoryEntry;
#[doc(hidden)]
pub use search_history::{SearchHistory, SearchHistoryCursor};
mod syntax_context;

pub(crate) use clear_button::*;
pub use content_type::*;
#[cfg(not(feature = "tree-sitter"))]
pub struct Tree;
pub use gpui_base::input::CursorBlink;
/// The shared editing engine. Internal to the framework: components reach it
/// through the concrete state of their control, never across the public API.
pub(crate) use gpui_base::input::InputBaseState;
pub use gpui_base::input::{
    AddCursorAbove, AddCursorBelow, AddCursorsToLineEnds, Backspace, BufferPoint, CodeActionItem,
    CodeActionProvider, CompletionHighlighter, CompletionInput, CompletionMenuOptions,
    CompletionProvider, Copy, Cut, DefinitionProvider, Delete, DeleteToBeginningOfLine,
    DeleteToEndOfLine, DeleteToNextWordEnd, DeleteToPreviousWordStart, DisplayMap, DisplayPoint,
    DocumentColorProvider, DocumentRangeSemanticTokensProvider, EditorState, Enter, Escape,
    FoldRange, GoToDefinition, GutterDecoration, GutterDecorationCollection,
    GutterDecorationPlacement, GutterIcon, GutterIconCollection, GutterIconKind,
    HighlightStyleResolver, HoverDocumentation, HoverParagraph, HoverPopoverState, HoverProvider,
    Indent, IndentInline, InlayHint, InputEdit, InputEditsEvent, InputEvent, InputHighlighter,
    InputHighlighterFactory, InputState, Lsp, MaskPattern, MoveDown, MoveEnd, MoveHome, MoveLeft,
    MovePageDown, MovePageUp, MoveRight, MoveToEnd, MoveToEndOfLine, MoveToNextWord,
    MoveToPreviousWord, MoveToStart, MoveToStartOfLine, MoveUp, Outdent, OutdentInline,
    OverviewRulerDecoration, OverviewRulerDecorationCollection, OverviewRulerLane, Paste, Point,
    PrepaintCaretGeometry, RangeDecoration, RangeDecorationCollection, RangeDecorationStyle, Redo,
    RedoCursor, RenderWhitespace, Replace, Rope, RopeExt, RopeLines, Search, SelectAll,
    SelectAllOccurrences, SelectAllSearchMatches, SelectNextOccurrence, SelectToEnd,
    SelectToEndOfLine, SelectToNextWordEnd, SelectToPreviousWordStart, SelectToStart,
    SelectToStartOfLine, Selection, ShowCharacterPalette, ShowCompletions, ShowDocumentHandler,
    SkipNextOccurrence, TabSize, TextDecoration, TextDecorationCollection, TextareaState,
    ToggleCodeActions, Undo, UndoCursor, WrappingIndent, highlight_characters, highlight_contains,
    highlight_prefix,
};
pub use gpui_base::input::{EditorMode, InputMode, InputModeKind, TextareaMode};
pub use gpui_base::input::{
    GutterHunkSection, HUNK_TOOLBAR_HEIGHT, LineBackground, LineOverlay, VirtualLineSection,
    hovered_hunk_top,
};
#[doc(hidden)]
mod editor;
mod group;
mod state;
mod textarea;
pub use editor::Editor;
pub use gpui_base::input::{
    AutoClosingPair, BracketPair, IndentationRules, LanguageProvider, SyntaxContext,
    SyntaxContextProvider, set_language_config, set_language_provider,
};
pub use group::*;
pub use input::*;
pub use lsp_types::Position;
pub use number_input::{NumberInput, NumberInputEvent, NumberStep, StepAction};
pub use otp_input::*;
pub use state::AnyInputState;
pub use textarea::Textarea;

pub(crate) fn init(cx: &mut gpui::App) {
    language_config::init(cx);
    search::init(cx);
}

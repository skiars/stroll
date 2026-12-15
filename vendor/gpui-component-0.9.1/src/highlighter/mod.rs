mod language_name;
pub use gpui_base::input::{
    Diagnostic, DiagnosticEntry, DiagnosticRelatedInformation, DiagnosticSet, DiagnosticSeverity,
    DiagnosticSummary, DiagnosticTag, RelatedInformation,
};
pub(crate) use language_name::language_name;
pub use language_name::{
    emacs_local_variables_mode, is_bash_source, modeline_language, modeline_token,
    resolve_builtin_modeline, shebang_language,
};

mod diagnostic_styles;
pub(crate) use diagnostic_styles::*;

#[cfg(feature = "tree-sitter")]
mod input_adapter;
#[cfg(feature = "tree-sitter")]
pub use input_adapter::input_highlighter_factory;

// The lighter highlighter, used when tree-sitter is not enabled.
#[cfg(all(feature = "syntect", not(feature = "tree-sitter")))]
mod syntect_backend;
#[cfg(all(feature = "syntect", not(feature = "tree-sitter")))]
pub(crate) use syntect_backend::highlight_code;
#[cfg(all(feature = "syntect", not(feature = "tree-sitter")))]
pub use syntect_backend::input_highlighter_factory;

#[cfg(not(any(feature = "tree-sitter", feature = "syntect")))]
pub fn input_highlighter_factory() -> gpui_base::input::InputHighlighterFactory {
    std::rc::Rc::new(|_| None)
}

// Native implementation with full tree-sitter support
#[cfg(feature = "tree-sitter")]
mod brackets;
#[cfg(feature = "tree-sitter")]
mod doc_comments;
#[cfg(feature = "tree-sitter")]
mod highlighter;
#[cfg(feature = "tree-sitter")]
mod languages;
#[cfg(feature = "tree-sitter")]
mod registry;

#[cfg(feature = "tree-sitter")]
pub(crate) use highlighter::parse_input_bytes;
#[cfg(feature = "tree-sitter")]
pub use highlighter::*;
#[cfg(feature = "tree-sitter")]
pub use languages::*;
#[cfg(feature = "tree-sitter")]
pub use registry::*;

// WASM stub implementation (no tree-sitter support or disabled)
#[cfg(not(feature = "tree-sitter"))]
mod wasm_stub;
#[cfg(not(feature = "tree-sitter"))]
pub use wasm_stub::*;

/// A code background and the syntax colors adjusted for it.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, schemars::JsonSchema, serde::Serialize, serde::Deserialize,
)]
pub struct TintedSyntax {
    pub background: gpui::Hsla,
    pub syntax: SyntaxColors,
}

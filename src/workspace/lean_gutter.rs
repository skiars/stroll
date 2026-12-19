use std::{cmp::Reverse, path::Path, time::Duration};

use gpui::{App, AppContext as _, Context, Task, Window};
use gpui_base::input::{DiagnosticEntry, DiagnosticSeverity};
use gpui_component::{
    ActiveTheme as _,
    input::{
        EditorState, FoldRange, GutterDecoration, GutterDecorationCollection,
        GutterDecorationPlacement, GutterIcon, GutterIconCollection, GutterIconKind, Rope,
        RopeExt as _,
    },
};
use lsp_types::{DocumentSymbol, FoldingRange, Range as LspRange, SymbolInformation};
use rust_i18n::t;

use crate::lsp::{
    self,
    lean::{FILE_PROGRESS_FATAL_ERROR, FileProgressProcessingInfo},
};

use super::{Palette, Workspace, reveal_editor_range};

pub(super) const SYMBOL_DEBOUNCE_MS: u64 = 250;
pub(super) const FOLD_DEBOUNCE_MS: u64 = 250;
const HEADER_SCAN_LIMIT: usize = 65_536;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LeanProofDecl {
    pub(super) name: String,
    pub(super) header_line: usize,
    pub(super) start_line: usize,
    pub(super) end_line: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProofStatus {
    Verified,
    Sorry,
    Error,
    Elaborating,
}

pub(in crate::workspace) struct LeanGutterState {
    pub(super) proof_icons: GutterIconCollection,
    pub(super) progress_marks: GutterDecorationCollection,
    pub(super) declarations: Vec<LeanProofDecl>,
    pub(super) declarations_revision: u64,
    pub(super) symbols_task: Task<()>,
    pub(super) icon_targets: Vec<usize>,
}

impl LeanGutterState {
    pub(super) fn new(editor: &gpui::Entity<EditorState>, cx: &mut App) -> Self {
        let (proof_icons, progress_marks) = editor.update(cx, |editor, cx| {
            (
                editor.create_gutter_icons_collection(Vec::new(), cx),
                editor.create_gutter_decorations_collection(Vec::new(), cx),
            )
        });
        Self {
            proof_icons,
            progress_marks,
            declarations: Vec::new(),
            declarations_revision: 0,
            symbols_task: Task::ready(()),
            icon_targets: Vec::new(),
        }
    }

    pub(super) fn clear(&mut self, cx: &mut App) {
        self.symbols_task = Task::ready(());
        self.declarations.clear();
        self.declarations_revision = 0;
        self.icon_targets.clear();
        self.proof_icons.clear(cx);
        self.progress_marks.clear(cx);
    }
}

pub(super) fn convert_lsp_folding_ranges(
    ranges: &[FoldingRange],
    line_count: usize,
) -> Vec<FoldRange> {
    if line_count < 2 {
        return Vec::new();
    }
    let max_line = line_count - 1;
    let mut converted: Vec<(usize, usize)> = ranges
        .iter()
        .filter_map(|range| {
            let start = (range.start_line as usize).min(max_line);
            let end = (range.end_line as usize).min(max_line);
            (start < end).then_some((start, end))
        })
        .collect();
    converted.sort_unstable_by_key(|&(start, end)| (start, Reverse(end)));
    converted.dedup_by_key(|(start, _)| *start);
    converted
        .into_iter()
        .map(|(start, end)| FoldRange::new(start, end))
        .collect()
}

pub(super) fn extract_proof_declarations(
    text: &Rope,
    raw_symbols: &serde_json::Value,
) -> Vec<LeanProofDecl> {
    let mut raw_ranges: Vec<(String, LspRange)> = Vec::new();
    if let Ok(symbols) = serde_json::from_value::<Vec<DocumentSymbol>>(raw_symbols.clone()) {
        collect_document_symbols(&symbols, &mut raw_ranges);
    } else if let Ok(symbols) =
        serde_json::from_value::<Vec<SymbolInformation>>(raw_symbols.clone())
    {
        for symbol in symbols {
            raw_ranges.push((symbol.name, symbol.location.range));
        }
    }

    let mut decls = Vec::new();
    for (name, range) in raw_ranges {
        let start_pos = lsp::editor_position(text, range.start).unwrap_or(range.start);
        let end_pos = lsp::editor_position(text, range.end).unwrap_or(range.end);
        let start_offset = text.position_to_offset(&start_pos).min(text.len());
        let mut end_offset = text.position_to_offset(&end_pos).min(text.len());
        if end_offset <= start_offset {
            end_offset = text
                .line_end_offset(start_pos.line as usize)
                .min(text.len());
        }
        let scan_end = text
            .floor_char_boundary(end_offset.min(start_offset.saturating_add(HEADER_SCAN_LIMIT)));
        if scan_end <= start_offset {
            continue;
        }
        let slice = text.slice(start_offset..scan_end).to_string();
        let Some(keyword_rel_offset) = find_proof_keyword_offset(&slice) else {
            continue;
        };
        let header_line = text.offset_to_point(start_offset + keyword_rel_offset).row;
        let start_line = start_pos.line as usize;
        let end_line = normalized_end_line(end_pos.line as usize, end_pos.character, start_line)
            .max(header_line);
        decls.push(LeanProofDecl {
            name,
            header_line,
            start_line,
            end_line,
        });
    }

    decls.sort_unstable_by_key(|decl| decl.header_line);
    decls.dedup_by_key(|decl| decl.header_line);
    decls
}

fn collect_document_symbols(symbols: &[DocumentSymbol], out: &mut Vec<(String, LspRange)>) {
    for symbol in symbols {
        out.push((symbol.name.clone(), symbol.range));
        if let Some(children) = &symbol.children {
            collect_document_symbols(children, out);
        }
    }
}

fn find_proof_keyword_offset(slice: &str) -> Option<usize> {
    let bytes = slice.as_bytes();
    let mut pos = 0usize;

    while pos < slice.len() {
        let rest = &slice[pos..];
        if let Some(ch) = rest.chars().next()
            && ch.is_whitespace()
        {
            pos += ch.len_utf8();
            continue;
        }
        if bytes[pos..].starts_with(b"--") {
            match bytes[pos..].iter().position(|&b| b == b'\n') {
                Some(nl) => pos += nl + 1,
                None => return None,
            }
            continue;
        }
        if bytes[pos..].starts_with(b"/-") {
            pos = skip_block_comment(bytes, pos)?;
            continue;
        }
        if bytes[pos..].starts_with(b"@[") {
            pos = skip_attribute_block(bytes, pos)?;
            continue;
        }

        let token_start = pos;
        let mut token_end = pos;
        for ch in slice[pos..].chars() {
            if ch.is_alphanumeric() || ch == '_' || ch == '\'' {
                token_end += ch.len_utf8();
            } else {
                break;
            }
        }
        if token_end == token_start {
            return None;
        }
        let token = &slice[token_start..token_end];
        match token {
            "private" | "protected" | "noncomputable" | "partial" | "unsafe" | "scoped"
            | "local" | "meta" | "nonrec" => {
                pos = token_end;
            }
            "theorem" | "lemma" | "example" => return Some(token_start),
            _ => return None,
        }
    }

    None
}

fn skip_block_comment(bytes: &[u8], start: usize) -> Option<usize> {
    let mut pos = start + 2;
    let mut depth = 1usize;
    while pos + 1 < bytes.len() {
        if bytes[pos] == b'/' && bytes[pos + 1] == b'-' {
            depth += 1;
            pos += 2;
        } else if bytes[pos] == b'-' && bytes[pos + 1] == b'/' {
            depth -= 1;
            pos += 2;
            if depth == 0 {
                return Some(pos);
            }
        } else {
            pos += 1;
        }
    }
    None
}

fn skip_attribute_block(bytes: &[u8], start: usize) -> Option<usize> {
    let mut pos = start + 2;
    let mut depth = 1usize;
    while pos < bytes.len() {
        if bytes[pos..].starts_with(b"/-") {
            pos = skip_block_comment(bytes, pos)?;
            continue;
        }
        if bytes[pos..].starts_with(b"--") {
            match bytes[pos..].iter().position(|&b| b == b'\n') {
                Some(nl) => pos += nl + 1,
                None => return None,
            }
            continue;
        }
        match bytes[pos] {
            b'"' => {
                pos += 1;
                while pos < bytes.len() {
                    if bytes[pos] == b'\\' {
                        pos = (pos + 2).min(bytes.len());
                    } else if bytes[pos] == b'"' {
                        pos += 1;
                        break;
                    } else {
                        pos += 1;
                    }
                }
            }
            b'[' => {
                depth += 1;
                pos += 1;
            }
            b']' => {
                depth -= 1;
                pos += 1;
                if depth == 0 {
                    return Some(pos);
                }
            }
            _ => pos += 1,
        }
    }
    None
}

fn normalized_end_line(end_line: usize, end_character: u32, start_line: usize) -> usize {
    if end_character == 0 && end_line > start_line {
        end_line - 1
    } else {
        end_line
    }
}

fn lines_overlap(a_start: usize, a_end: usize, b_start: usize, b_end: usize) -> bool {
    a_start <= b_end && b_start <= a_end
}

pub(super) fn diagnostic_is_sorry(diag: &DiagnosticEntry) -> bool {
    diag.severity == DiagnosticSeverity::Warning && diag.message.contains("sorry")
}

pub(super) fn compute_proof_statuses(
    decls: &[LeanProofDecl],
    progress: &[FileProgressProcessingInfo],
    diagnostics: &[DiagnosticEntry],
) -> Vec<ProofStatus> {
    decls
        .iter()
        .map(|decl| {
            let overlaps_progress = |fatal: bool| {
                progress.iter().any(|info| {
                    let is_fatal = info.kind == Some(FILE_PROGRESS_FATAL_ERROR);
                    if is_fatal != fatal {
                        return false;
                    }
                    let start = info.range.start.line as usize;
                    let end = normalized_end_line(
                        info.range.end.line as usize,
                        info.range.end.character,
                        start,
                    );
                    lines_overlap(decl.start_line, decl.end_line, start, end)
                })
            };

            let diag_range = |diag: &DiagnosticEntry| {
                let start = diag.diagnostic.range.start.line as usize;
                let end = normalized_end_line(
                    diag.diagnostic.range.end.line as usize,
                    diag.diagnostic.range.end.character,
                    start,
                );
                (start, end)
            };

            let has_error = overlaps_progress(true)
                || diagnostics.iter().any(|diag| {
                    diag.severity == DiagnosticSeverity::Error && {
                        let (start, end) = diag_range(diag);
                        lines_overlap(decl.start_line, decl.end_line, start, end)
                    }
                });
            if has_error {
                return ProofStatus::Error;
            }

            if overlaps_progress(false) {
                return ProofStatus::Elaborating;
            }

            let has_sorry = diagnostics.iter().any(|diag| {
                diagnostic_is_sorry(diag) && {
                    let (start, end) = diag_range(diag);
                    lines_overlap(decl.start_line, decl.end_line, start, end)
                }
            });
            if has_sorry {
                return ProofStatus::Sorry;
            }

            ProofStatus::Verified
        })
        .collect()
}

impl Workspace {
    pub(super) fn schedule_lsp_folding_refresh(
        &mut self,
        path: &Path,
        delay_ms: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.files.get_mut(path) else {
            return;
        };
        let Some(document) = file
            .language_server
            .as_ref()
            .filter(|server| !file.large_file && server.document.supports_folding_ranges())
            .map(|server| server.document.clone())
        else {
            file.lsp_folding_task = Task::ready(());
            file.editor.update(cx, |editor, cx| {
                editor.set_lsp_fold_candidates(None, cx);
            });
            return;
        };

        let revision = file.revision;
        let text = file.editor.read(cx).text().clone();
        let path_owned = path.to_owned();
        file.lsp_folding_task = cx.spawn(async move |workspace, cx| {
            if delay_ms > 0 {
                cx.background_executor()
                    .timer(Duration::from_millis(delay_ms))
                    .await;
            }
            let result = cx
                .background_spawn({
                    let document = document.clone();
                    let text = text.clone();
                    async move { document.folding_ranges(text).await }
                })
                .await;
            let Ok(ranges) = result else {
                return;
            };
            let line_count = text.lines_len();
            let fold_ranges = convert_lsp_folding_ranges(&ranges, line_count);
            _ = workspace.update(cx, |this, cx| {
                let Some(file) = this.files.get(&path_owned) else {
                    return;
                };
                if file.revision != revision {
                    return;
                }
                let still_same_server = file
                    .language_server
                    .as_ref()
                    .is_some_and(|server| std::sync::Arc::ptr_eq(&server.document, &document));
                if !still_same_server {
                    return;
                }
                file.editor.update(cx, |editor, cx| {
                    editor.set_lsp_fold_candidates(Some(fold_ranges), cx);
                });
            });
        });
    }

    pub(super) fn schedule_lean_symbols_refresh(
        &mut self,
        path: &Path,
        delay_ms: u64,
        cx: &mut Context<Self>,
    ) {
        if !self.is_lean_file(path) {
            if let Some(file) = self.files.get_mut(path) {
                file.lean_gutter.clear(cx);
            }
            return;
        }
        let Some(file) = self.files.get_mut(path) else {
            return;
        };
        let Some(document) = file
            .language_server
            .as_ref()
            .filter(|server| !file.large_file && server.document.supports_locator_symbols(false))
            .map(|server| server.document.clone())
        else {
            file.lean_gutter.clear(cx);
            return;
        };

        let revision = file.revision;
        let text = file.editor.read(cx).text().clone();
        let path_owned = path.to_owned();
        file.lean_gutter.symbols_task = cx.spawn(async move |workspace, cx| {
            if delay_ms > 0 {
                cx.background_executor()
                    .timer(Duration::from_millis(delay_ms))
                    .await;
            }
            let result = cx
                .background_spawn({
                    let document = document.clone();
                    let text = text.clone();
                    async move { document.locator_symbols(text, None).await }
                })
                .await;
            let Ok(raw_symbols) = result else {
                return;
            };
            let declarations = extract_proof_declarations(&text, &raw_symbols);
            _ = workspace.update(cx, |this, cx| {
                if !this.is_lean_file(&path_owned) {
                    return;
                }
                let Some(file) = this.files.get_mut(&path_owned) else {
                    return;
                };
                if file.revision != revision {
                    return;
                }
                let still_same_server = file
                    .language_server
                    .as_ref()
                    .is_some_and(|server| std::sync::Arc::ptr_eq(&server.document, &document));
                if !still_same_server {
                    return;
                }
                file.lean_gutter.declarations = declarations;
                file.lean_gutter.declarations_revision = revision;
                this.sync_lean_gutter_indicators(&path_owned, cx);
            });
        });
    }

    pub(super) fn sync_lean_gutter_indicators(&mut self, path: &Path, cx: &mut Context<Self>) {
        if !self.is_lean_file(path) {
            if let Some(file) = self.files.get_mut(path) {
                file.lean_gutter.clear(cx);
            }
            return;
        }

        let colors = Palette::for_mode(cx.theme().mode);
        let success = cx.theme().success;
        let progress: Vec<FileProgressProcessingInfo> = self
            .lean_infoview
            .progress
            .get(path)
            .cloned()
            .unwrap_or_default();

        let Some(file) = self.files.get_mut(path) else {
            return;
        };
        let is_ready = !file.large_file
            && file
                .language_server
                .as_ref()
                .is_some_and(|server| server.document.is_ready());
        if !is_ready {
            file.lean_gutter.icon_targets.clear();
            file.lean_gutter.proof_icons.clear(cx);
            file.lean_gutter.progress_marks.clear(cx);
            return;
        }

        let (text, diagnostics) = {
            let editor = file.editor.read(cx);
            let diagnostics: Vec<DiagnosticEntry> = editor
                .diagnostics()
                .map(|set| set.iter().cloned().collect())
                .unwrap_or_default();
            (editor.text().clone(), diagnostics)
        };
        let line_count = text.lines_len();

        let progress_decorations: Vec<GutterDecoration> = if line_count == 0 {
            Vec::new()
        } else {
            let max_line = line_count - 1;
            progress
                .iter()
                .map(|info| {
                    let start_line = (info.range.start.line as usize).min(max_line);
                    let end_line = normalized_end_line(
                        info.range.end.line as usize,
                        info.range.end.character,
                        start_line,
                    )
                    .min(max_line)
                    .max(start_line);
                    let start = text.line_start_offset(start_line);
                    let end = text.line_end_offset(end_line).max(start);
                    let color = if info.kind == Some(FILE_PROGRESS_FATAL_ERROR) {
                        colors.danger.opacity(0.85)
                    } else {
                        colors.accent.opacity(0.55)
                    };
                    GutterDecoration::new(start..end)
                        .with_color(color)
                        .with_placement(GutterDecorationPlacement::FoldEdge)
                        .without_overview_marker()
                })
                .collect()
        };
        file.lean_gutter
            .progress_marks
            .set(progress_decorations, cx);

        let statuses =
            compute_proof_statuses(&file.lean_gutter.declarations, &progress, &diagnostics);
        file.lean_gutter.icon_targets.clear();
        let mut icons = Vec::with_capacity(statuses.len());
        for (decl, status) in file.lean_gutter.declarations.iter().zip(statuses) {
            if line_count == 0 {
                continue;
            }
            let line = decl.header_line.min(line_count - 1);
            let offset = text.line_start_offset(line);
            let (kind, color, tooltip) = match status {
                ProofStatus::Verified => {
                    (GutterIconKind::Check, success, t!("lean_gutter.verified"))
                }
                ProofStatus::Sorry => (
                    GutterIconKind::Warning,
                    colors.warning,
                    t!("lean_gutter.sorry"),
                ),
                ProofStatus::Error => (
                    GutterIconKind::Error,
                    colors.danger,
                    t!("lean_gutter.error"),
                ),
                ProofStatus::Elaborating => (
                    GutterIconKind::Spinner,
                    colors.accent,
                    t!("lean_gutter.elaborating"),
                ),
            };
            let action = file.lean_gutter.icon_targets.len();
            file.lean_gutter.icon_targets.push(line);
            icons.push(
                GutterIcon::new(offset..offset, kind, color)
                    .with_tooltip(tooltip)
                    .with_action(action),
            );
        }
        file.lean_gutter.proof_icons.set(icons, cx);
    }

    pub(super) fn handle_lean_gutter_icon_click(
        &mut self,
        path: &Path,
        action: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.files.get(path) else {
            return;
        };
        let Some(&line) = file.lean_gutter.icon_targets.get(action) else {
            return;
        };
        let editor = file.editor.clone();
        editor.update(cx, |editor, cx| {
            let text = editor.text();
            let line = line.min(text.lines_len().saturating_sub(1));
            let offset = text.line_start_offset(line);
            reveal_editor_range(editor, offset..offset, None, true, Some(window), cx);
        });
        self.refresh_lean_infoview(&editor, true, cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::Position;
    use serde_json::json;

    #[test]
    fn converts_clamps_and_deduplicates_lsp_folding_ranges() {
        let ranges = vec![
            FoldingRange {
                start_line: 4,
                start_character: None,
                end_line: 8,
                end_character: None,
                kind: None,
                collapsed_text: None,
            },
            FoldingRange {
                start_line: 4,
                start_character: None,
                end_line: 12,
                end_character: None,
                kind: None,
                collapsed_text: None,
            },
            FoldingRange {
                start_line: 1,
                start_character: None,
                end_line: 99,
                end_character: None,
                kind: None,
                collapsed_text: None,
            },
            FoldingRange {
                start_line: 6,
                start_character: None,
                end_line: 6,
                end_character: None,
                kind: None,
                collapsed_text: None,
            },
        ];
        assert_eq!(
            convert_lsp_folding_ranges(&ranges, 10),
            vec![FoldRange::new(1, 9), FoldRange::new(4, 9)]
        );
    }

    #[test]
    fn extracts_proof_declarations_skipping_docs_attrs_and_modifiers() {
        let source = "\
namespace Foo
/-- A doc comment
theorem fake_in_comment : False := by sorry -/
@[simp]
private noncomputable theorem my_thm : True := by
  trivial

-- line comment
@[inline]
lemma my_lemma : True := trivial

example : 1 = 1 := rfl

def helper : Nat := 0
instance : Inhabited Nat := ⟨0⟩
axiom ax : False
end Foo
";
        let text = Rope::from(source);
        let raw = json!([
            {
                "name": "Foo",
                "kind": 3,
                "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 16, "character": 7 } },
                "selectionRange": { "start": { "line": 0, "character": 10 }, "end": { "line": 0, "character": 13 } },
                "children": [
                    {
                        "name": "my_thm",
                        "kind": 6,
                        "range": { "start": { "line": 1, "character": 0 }, "end": { "line": 5, "character": 9 } },
                        "selectionRange": { "start": { "line": 4, "character": 30 }, "end": { "line": 4, "character": 36 } }
                    },
                    {
                        "name": "my_lemma",
                        "kind": 6,
                        "range": { "start": { "line": 7, "character": 0 }, "end": { "line": 9, "character": 32 } },
                        "selectionRange": { "line": 9, "character": 6, "start": { "line": 9, "character": 6 }, "end": { "line": 9, "character": 14 } }
                    },
                    {
                        "name": "example",
                        "kind": 6,
                        "range": { "start": { "line": 11, "character": 0 }, "end": { "line": 11, "character": 22 } },
                        "selectionRange": { "start": { "line": 11, "character": 0 }, "end": { "line": 11, "character": 7 } }
                    },
                    {
                        "name": "helper",
                        "kind": 6,
                        "range": { "start": { "line": 13, "character": 0 }, "end": { "line": 13, "character": 21 } },
                        "selectionRange": { "start": { "line": 13, "character": 4 }, "end": { "line": 13, "character": 10 } }
                    },
                    {
                        "name": "inst",
                        "kind": 6,
                        "range": { "start": { "line": 14, "character": 0 }, "end": { "line": 14, "character": 31 } },
                        "selectionRange": { "start": { "line": 14, "character": 0 }, "end": { "line": 14, "character": 8 } }
                    },
                    {
                        "name": "ax",
                        "kind": 6,
                        "range": { "start": { "line": 15, "character": 0 }, "end": { "line": 15, "character": 16 } },
                        "selectionRange": { "start": { "line": 15, "character": 6 }, "end": { "line": 15, "character": 8 } }
                    }
                ]
            }
        ]);
        let decls = extract_proof_declarations(&text, &raw);
        assert_eq!(
            decls,
            vec![
                LeanProofDecl {
                    name: "my_thm".into(),
                    header_line: 4,
                    start_line: 1,
                    end_line: 5,
                },
                LeanProofDecl {
                    name: "my_lemma".into(),
                    header_line: 9,
                    start_line: 7,
                    end_line: 9,
                },
                LeanProofDecl {
                    name: "example".into(),
                    header_line: 11,
                    start_line: 11,
                    end_line: 11,
                },
            ]
        );
    }

    #[test]
    fn computes_proof_statuses_with_sorry_only_warnings() {
        use gpui_base::input::Diagnostic as EditorDiagnostic;
        let decls = vec![
            LeanProofDecl {
                name: "verified_with_unused_warn".into(),
                header_line: 0,
                start_line: 0,
                end_line: 2,
            },
            LeanProofDecl {
                name: "uses_sorry".into(),
                header_line: 4,
                start_line: 4,
                end_line: 6,
            },
            LeanProofDecl {
                name: "elaborating".into(),
                header_line: 8,
                start_line: 8,
                end_line: 10,
            },
            LeanProofDecl {
                name: "errored".into(),
                header_line: 12,
                start_line: 12,
                end_line: 14,
            },
        ];
        let diag = |line: u32, severity: DiagnosticSeverity, message: &str| DiagnosticEntry {
            range: 0..0,
            diagnostic: EditorDiagnostic {
                range: Position::new(line, 0)..Position::new(line, 4),
                severity,
                message: message.to_owned().into(),
                ..Default::default()
            },
        };
        let diagnostics = vec![
            diag(1, DiagnosticSeverity::Warning, "unused variable `x`"),
            diag(5, DiagnosticSeverity::Warning, "declaration uses `sorry`"),
            diag(13, DiagnosticSeverity::Error, "type mismatch"),
        ];
        let progress = vec![FileProgressProcessingInfo {
            range: LspRange::new(Position::new(8, 0), Position::new(11, 0)),
            kind: Some(1),
        }];
        assert_eq!(
            compute_proof_statuses(&decls, &progress, &diagnostics),
            vec![
                ProofStatus::Verified,
                ProofStatus::Sorry,
                ProofStatus::Elaborating,
                ProofStatus::Error,
            ]
        );
    }

    #[test]
    fn extracts_proof_declarations_when_scan_limit_hits_multibyte_utf8() {
        let mut source = String::from("namespace Big\n-- ");
        source.push_str(&"a".repeat(HEADER_SCAN_LIMIT - 1 - source.len()));
        source.push_str("→\ntheorem thm_after_boundary : True := by trivial\nend Big\n");
        let text = Rope::from(source.as_str());
        assert!(!text.is_char_boundary(HEADER_SCAN_LIMIT));

        let raw = json!([
            {
                "name": "Big",
                "kind": 3,
                "range": {
                    "start": { "line": 0, "character": 0 },
                    "end": { "line": 3, "character": 7 }
                },
                "selectionRange": {
                    "start": { "line": 0, "character": 10 },
                    "end": { "line": 0, "character": 13 }
                },
                "children": [
                    {
                        "name": "thm_after_boundary",
                        "kind": 6,
                        "range": {
                            "start": { "line": 2, "character": 0 },
                            "end": { "line": 2, "character": 47 }
                        },
                        "selectionRange": {
                            "start": { "line": 2, "character": 8 },
                            "end": { "line": 2, "character": 26 }
                        }
                    }
                ]
            }
        ]);

        let decls = extract_proof_declarations(&text, &raw);
        assert_eq!(
            decls,
            vec![LeanProofDecl {
                name: "thm_after_boundary".into(),
                header_line: 2,
                start_line: 2,
                end_line: 2,
            }]
        );
    }
}

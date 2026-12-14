use std::{cell::RefCell, ops::Range, path::PathBuf};

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, Icon, Sizable as _, h_flex,
    highlighter::{HighlightTheme, SyntaxHighlighter},
    input::Rope,
    spinner::Spinner,
    v_flex,
};
use gpui_kit_assets::IconName;
use lsp_types::Position;

use crate::lsp::lean::{
    CodeWithInfos, GoToKind, InteractiveDiagnostic, MessageData, MsgEmbed, RpcRef, StrictOrLazy,
    SubexprInfo, TaggedText,
};

use super::{
    LeanCodeContext, Palette, Workspace, render_interactive_goal, trace_is_expanded, ui_code_font,
};

thread_local! {
    static LEAN_HIGHLIGHTER: RefCell<SyntaxHighlighter> =
        RefCell::new(SyntaxHighlighter::new("lean4"));
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SubexprSpan {
    pub(super) range: Range<usize>,
    pub(super) subexpr: SubexprInfo,
    pub(super) depth: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct InnermostSpan {
    pub(super) range: Range<usize>,
    pub(super) subexpr: SubexprInfo,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct FlattenedCode {
    pub(super) plain_text: String,
    pub(super) innermost_spans: Vec<InnermostSpan>,
    pub(super) all_spans: Vec<SubexprSpan>,
}

impl FlattenedCode {
    #[cfg(test)]
    pub(super) fn hit_test(&self, offset: usize) -> Option<(usize, &InnermostSpan)> {
        hit_test_span(&self.innermost_spans, offset)
    }
}

pub(super) fn flatten_code_with_infos(code: &CodeWithInfos) -> FlattenedCode {
    let mut builder = FlattenedBuilder::default();
    builder.push_code(code, 0);
    builder.finish()
}

pub(super) fn hit_test_span(
    spans: &[InnermostSpan],
    offset: usize,
) -> Option<(usize, &InnermostSpan)> {
    let idx = spans.partition_point(|span| span.range.end <= offset);
    let span = spans.get(idx)?;
    (span.range.start <= offset && offset < span.range.end).then_some((idx, span))
}

#[derive(Default)]
struct FlattenedBuilder {
    plain_text: String,
    all_spans: Vec<SubexprSpan>,
}

impl FlattenedBuilder {
    fn push_text(&mut self, text: &str) {
        self.plain_text.push_str(text);
    }

    fn push_code(&mut self, code: &CodeWithInfos, depth: usize) {
        match code {
            TaggedText::Text(text) => self.plain_text.push_str(text),
            TaggedText::Append(items) => {
                for item in items {
                    self.push_code(item, depth);
                }
            }
            TaggedText::Tag(subexpr, inner) => {
                let start = self.plain_text.len();
                self.push_code(inner, depth + 1);
                let end = self.plain_text.len();
                if start < end {
                    self.all_spans.push(SubexprSpan {
                        range: start..end,
                        subexpr: subexpr.clone(),
                        depth,
                    });
                }
            }
        }
    }

    fn finish(self) -> FlattenedCode {
        let innermost_spans = compute_innermost_spans(&self.all_spans);
        FlattenedCode {
            plain_text: self.plain_text,
            innermost_spans,
            all_spans: self.all_spans,
        }
    }
}

fn compute_innermost_spans(all_spans: &[SubexprSpan]) -> Vec<InnermostSpan> {
    if all_spans.is_empty() {
        return Vec::new();
    }
    let mut boundaries = Vec::with_capacity(all_spans.len() * 2);
    for span in all_spans {
        if !span.range.is_empty() {
            boundaries.push(span.range.start);
            boundaries.push(span.range.end);
        }
    }
    boundaries.sort_unstable();
    boundaries.dedup();

    let mut result: Vec<InnermostSpan> = Vec::new();
    let mut last_winner: Option<usize> = None;

    for pair in boundaries.windows(2) {
        let a = pair[0];
        let b = pair[1];
        if a >= b {
            continue;
        }
        let mut best: Option<(usize, usize)> = None;
        for (idx, span) in all_spans.iter().enumerate() {
            if span.range.start <= a && b <= span.range.end {
                let candidate = (span.depth, idx);
                if best.is_none_or(|(best_depth, best_idx)| candidate > (best_depth, best_idx)) {
                    best = Some((span.depth, idx));
                }
            }
        }
        if let Some((_, winner_idx)) = best {
            if last_winner == Some(winner_idx)
                && let Some(prev) = result.last_mut()
                && prev.range.end == a
            {
                prev.range.end = b;
                continue;
            }
            result.push(InnermostSpan {
                range: a..b,
                subexpr: all_spans[winner_idx].subexpr.clone(),
            });
            last_winner = Some(winner_idx);
        } else {
            last_winner = None;
        }
    }
    result
}

pub(super) fn merge_highlight_layers(
    text: &str,
    base: &[(Range<usize>, HighlightStyle)],
    overlays: &[(Range<usize>, HighlightStyle)],
) -> Vec<(Range<usize>, HighlightStyle)> {
    let text_len = text.len();
    if text_len == 0 {
        return Vec::new();
    }
    let is_valid_range = |range: &Range<usize>| {
        range.start < range.end
            && range.end <= text_len
            && text.is_char_boundary(range.start)
            && text.is_char_boundary(range.end)
    };
    let valid_base: Vec<(Range<usize>, &HighlightStyle)> = base
        .iter()
        .filter(|(range, _)| is_valid_range(range))
        .map(|(range, style)| (range.clone(), style))
        .collect();
    let valid_overlays: Vec<(Range<usize>, &HighlightStyle)> = overlays
        .iter()
        .filter(|(range, _)| is_valid_range(range))
        .map(|(range, style)| (range.clone(), style))
        .collect();

    let mut boundaries = Vec::with_capacity((valid_base.len() + valid_overlays.len()) * 2 + 2);
    boundaries.push(0);
    boundaries.push(text_len);
    for (range, _) in valid_base.iter().chain(valid_overlays.iter()) {
        boundaries.push(range.start);
        boundaries.push(range.end);
    }
    boundaries.sort_unstable();
    boundaries.dedup();

    let mut merged: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    for pair in boundaries.windows(2) {
        let a = pair[0];
        let b = pair[1];
        if a >= b {
            continue;
        }
        let mut style = HighlightStyle::default();
        for (range, item) in &valid_base {
            if range.start <= a && b <= range.end {
                apply_highlight_overlay(&mut style, item);
            }
        }
        for (range, item) in &valid_overlays {
            if range.start <= a && b <= range.end {
                apply_highlight_overlay(&mut style, item);
            }
        }
        if style != HighlightStyle::default() {
            if let Some((prev_range, prev_style)) = merged.last_mut()
                && prev_range.end == a
                && *prev_style == style
            {
                prev_range.end = b;
            } else {
                merged.push((a..b, style));
            }
        }
    }
    merged
}

fn apply_highlight_overlay(target: &mut HighlightStyle, overlay: &HighlightStyle) {
    if overlay.color.is_some() {
        target.color = overlay.color;
    }
    if overlay.font_weight.is_some() {
        target.font_weight = overlay.font_weight;
    }
    if overlay.font_style.is_some() {
        target.font_style = overlay.font_style;
    }
    if overlay.background_color.is_some() {
        target.background_color = overlay.background_color;
    }
    if overlay.underline.is_some() {
        target.underline = overlay.underline;
    }
    if overlay.strikethrough.is_some() {
        target.strikethrough = overlay.strikethrough;
    }
    if overlay.fade_out.is_some() {
        target.fade_out = overlay.fade_out;
    }
}

fn build_lean_highlights(
    flattened: &FlattenedCode,
    highlight_theme: &HighlightTheme,
    colors: Palette,
    success: Hsla,
    hovered_range: Option<&Range<usize>>,
) -> Vec<(Range<usize>, HighlightStyle)> {
    if flattened.plain_text.is_empty() {
        return Vec::new();
    }
    let text_len = flattened.plain_text.len();
    let syntax_runs = LEAN_HIGHLIGHTER.with(|cell| {
        let mut highlighter = cell.borrow_mut();
        let rope = Rope::from(flattened.plain_text.as_str());
        highlighter.update(None, &rope, None);
        highlighter.styles(&(0..text_len), highlight_theme)
    });

    let mut overlays: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    let mut sorted_spans: Vec<&SubexprSpan> = flattened
        .all_spans
        .iter()
        .filter(|span| span.subexpr.diff_status.is_some())
        .collect();
    sorted_spans.sort_by_key(|span| span.depth);
    for span in sorted_spans {
        let Some(status) = span.subexpr.diff_status.as_deref() else {
            continue;
        };
        let style = match status {
            "wasChanged" => HighlightStyle {
                background_color: Some(colors.warning.opacity(0.16)),
                underline: Some(UnderlineStyle {
                    color: Some(colors.warning.opacity(0.7)),
                    thickness: px(1.),
                    wavy: false,
                    ..Default::default()
                }),
                ..Default::default()
            },
            "wasInserted" => HighlightStyle {
                background_color: Some(success.opacity(0.18)),
                underline: Some(UnderlineStyle {
                    color: Some(success.opacity(0.7)),
                    thickness: px(1.),
                    wavy: false,
                    ..Default::default()
                }),
                ..Default::default()
            },
            "wasDeleted" => HighlightStyle {
                color: Some(colors.muted),
                strikethrough: Some(StrikethroughStyle {
                    thickness: px(1.),
                    color: Some(colors.muted),
                }),
                ..Default::default()
            },
            _ => continue,
        };
        overlays.push((span.range.clone(), style));
    }

    if let Some(range) = hovered_range {
        overlays.push((
            range.clone(),
            HighlightStyle {
                background_color: Some(colors.accent.opacity(0.22)),
                underline: Some(UnderlineStyle {
                    color: Some(colors.accent.opacity(0.85)),
                    thickness: px(1.),
                    wavy: false,
                    ..Default::default()
                }),
                ..Default::default()
            },
        ));
    }

    merge_highlight_layers(&flattened.plain_text, &syntax_runs, &overlays)
}

#[derive(Clone)]
pub(super) struct LeanCodeTarget {
    pub(super) path: PathBuf,
    pub(super) position: Position,
    pub(super) context: LeanCodeContext,
    pub(super) push_inspector_history: bool,
}

pub(super) fn render_code_with_infos(
    id: impl Into<SharedString>,
    code: &CodeWithInfos,
    target: Option<LeanCodeTarget>,
    workspace: &Workspace,
    cx: &Context<Workspace>,
    colors: Palette,
) -> AnyElement {
    let flattened = flatten_code_with_infos(code);
    render_flattened_code(id, flattened, target, workspace, cx, colors)
}

pub(super) fn render_flattened_code(
    id: impl Into<SharedString>,
    flattened: FlattenedCode,
    target: Option<LeanCodeTarget>,
    workspace: &Workspace,
    cx: &Context<Workspace>,
    colors: Palette,
) -> AnyElement {
    let id: SharedString = id.into();
    if flattened.plain_text.is_empty() {
        return div().into_any_element();
    }
    let hovered_range = workspace
        .lean_infoview
        .hovered_subexpr
        .as_ref()
        .filter(|hovered| {
            hovered.element_id == id
                && flattened
                    .innermost_spans
                    .iter()
                    .any(|span| span.range == hovered.range)
        })
        .map(|hovered| hovered.range.clone());
    let highlights = build_lean_highlights(
        &flattened,
        &cx.theme().highlight_theme,
        colors,
        cx.theme().success,
        hovered_range.as_ref(),
    );
    let styled = StyledText::new(flattened.plain_text.clone()).with_highlights(highlights);
    let interactive = !flattened.innermost_spans.is_empty() && target.is_some();

    let code_font = ui_code_font(cx);
    if !interactive {
        return div()
            .min_w_0()
            .font_family(code_font)
            .text_color(colors.ink)
            .child(styled)
            .into_any_element();
    }

    let clickable_ranges: Vec<Range<usize>> = flattened
        .innermost_spans
        .iter()
        .map(|span| span.range.clone())
        .collect();
    let click_spans = flattened.innermost_spans.clone();
    let hover_spans = flattened.innermost_spans;
    let target = target.expect("checked target.is_some()");
    let hover_id = id.clone();
    let hover_workspace = cx.weak_entity();
    let click_workspace = cx.weak_entity();

    let element_id: ElementId = id.clone().into();
    let text_el = InteractiveText::new(element_id, styled)
        .on_hover(move |offset, _event, _window, cx| {
            let next = offset
                .and_then(|ix| hit_test_span(&hover_spans, ix))
                .map(|(_, span)| span.range.clone());
            _ = hover_workspace.update(cx, |this, cx| {
                this.update_hovered_lean_subexpr(hover_id.clone(), next, cx);
            });
        })
        .on_click(clickable_ranges, move |range_ix, window, cx| {
            let Some(span) = click_spans.get(range_ix) else {
                return;
            };
            let info = span.subexpr.info.clone();
            let modifiers = window.modifiers();
            let goto_def = modifiers.control || modifiers.platform;
            let target = target.clone();
            _ = click_workspace.update(cx, |this, cx| {
                if goto_def {
                    this.lean_goto_subexpr(
                        &target.path,
                        target.position,
                        &target.context,
                        GoToKind::Definition,
                        info,
                        window,
                        cx,
                    );
                } else {
                    this.lean_inspect_subexpr(
                        &target.path,
                        target.position,
                        &target.context,
                        info,
                        target.push_inspector_history,
                        window,
                        cx,
                    );
                }
            });
        });

    let leave_id = id.clone();
    let leave_workspace = cx.weak_entity();
    div()
        .id(SharedString::from(format!("{id}:wrap")))
        .min_w_0()
        .debug_selector({
            let id = id.clone();
            move || id.to_string()
        })
        .font_family(code_font)
        .text_color(colors.ink)
        .on_hover(move |hovered, _, cx| {
            if !*hovered {
                _ = leave_workspace.update(cx, |this, cx| {
                    this.clear_hovered_lean_subexpr(&leave_id, cx);
                });
            }
        })
        .child(text_el)
        .into_any_element()
}

pub(super) fn render_message_data(
    scope: &str,
    message: &MessageData,
    target: Option<LeanCodeTarget>,
    workspace: &Workspace,
    cx: &Context<Workspace>,
    colors: Palette,
) -> AnyElement {
    let mut blocks: Vec<AnyElement> = Vec::new();
    let mut inline = FlattenedBuilder::default();
    let mut inline_seq = 0usize;
    let mut trace_seq = 0usize;
    let mut goal_seq = 0usize;

    render_message_walk(
        scope,
        message,
        target.as_ref(),
        workspace,
        cx,
        colors,
        &mut inline,
        &mut inline_seq,
        &mut trace_seq,
        &mut goal_seq,
        &mut blocks,
    );
    flush_inline(
        scope,
        &mut inline,
        &mut inline_seq,
        target.as_ref(),
        workspace,
        cx,
        colors,
        &mut blocks,
    );

    if blocks.is_empty() {
        div().into_any_element()
    } else if blocks.len() == 1 {
        blocks.pop().unwrap()
    } else {
        v_flex()
            .min_w_0()
            .gap_1()
            .children(blocks)
            .into_any_element()
    }
}

#[allow(clippy::too_many_arguments)]
fn flush_inline(
    scope: &str,
    inline: &mut FlattenedBuilder,
    inline_seq: &mut usize,
    target: Option<&LeanCodeTarget>,
    workspace: &Workspace,
    cx: &Context<Workspace>,
    colors: Palette,
    blocks: &mut Vec<AnyElement>,
) {
    if inline.plain_text.is_empty() {
        return;
    }
    let taken = std::mem::take(inline);
    let flattened = taken.finish();
    let id = format!("{scope}:inline:{}", *inline_seq);
    *inline_seq += 1;
    blocks.push(render_flattened_code(
        id,
        flattened,
        target.cloned(),
        workspace,
        cx,
        colors,
    ));
}

#[allow(clippy::too_many_arguments)]
fn render_message_walk(
    scope: &str,
    message: &MessageData,
    target: Option<&LeanCodeTarget>,
    workspace: &Workspace,
    cx: &Context<Workspace>,
    colors: Palette,
    inline: &mut FlattenedBuilder,
    inline_seq: &mut usize,
    trace_seq: &mut usize,
    goal_seq: &mut usize,
    blocks: &mut Vec<AnyElement>,
) {
    match message {
        TaggedText::Text(text) => {
            inline.push_text(text);
        }
        TaggedText::Append(items) => {
            for item in items {
                render_message_walk(
                    scope, item, target, workspace, cx, colors, inline, inline_seq, trace_seq,
                    goal_seq, blocks,
                );
            }
        }
        TaggedText::Tag(embed, inner) => {
            let inner_text = inner.plain_text();
            if !inner_text.is_empty() {
                inline.push_text(&inner_text);
                return;
            }
            match embed {
                MsgEmbed::Expr(code) => {
                    inline.push_code(code, 0);
                }
                MsgEmbed::Goal(goal) => {
                    flush_inline(
                        scope, inline, inline_seq, target, workspace, cx, colors, blocks,
                    );
                    let goal_scope = format!("{scope}:embedded-goal:{}", *goal_seq);
                    *goal_seq += 1;
                    blocks.push(
                        div()
                            .min_w_0()
                            .p_2()
                            .rounded(px(6.))
                            .bg(colors.soft.opacity(0.65))
                            .border_1()
                            .border_color(colors.border)
                            .child(render_interactive_goal(
                                &goal_scope,
                                0,
                                goal,
                                target.cloned(),
                                workspace,
                                cx,
                                colors,
                            ))
                            .into_any_element(),
                    );
                }
                MsgEmbed::Trace {
                    indent,
                    cls,
                    msg,
                    collapsed,
                    children,
                } => {
                    flush_inline(
                        scope, inline, inline_seq, target, workspace, cx, colors, blocks,
                    );
                    let trace_key = format!("{scope}:trace:{}", *trace_seq);
                    *trace_seq += 1;
                    blocks.push(render_trace_row(
                        &trace_key, *indent, cls, msg, *collapsed, children, target, workspace, cx,
                        colors,
                    ));
                }
                MsgEmbed::Widget { alt } => {
                    if let Some(alt) = alt {
                        render_message_walk(
                            scope, alt, target, workspace, cx, colors, inline, inline_seq,
                            trace_seq, goal_seq, blocks,
                        );
                    } else {
                        flush_inline(
                            scope, inline, inline_seq, target, workspace, cx, colors, blocks,
                        );
                        blocks.push(
                            div()
                                .text_xs()
                                .text_color(colors.muted)
                                .child("[Widget]")
                                .into_any_element(),
                        );
                    }
                }
                MsgEmbed::Unknown(_) => {
                    if inline.plain_text.is_empty() && blocks.is_empty() {
                        blocks.push(
                            div()
                                .text_xs()
                                .text_color(colors.muted)
                                .child("[Widget]")
                                .into_any_element(),
                        );
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_trace_row(
    trace_key: &str,
    indent: u32,
    cls: &str,
    msg: &MessageData,
    default_collapsed: bool,
    children: &StrictOrLazy,
    target: Option<&LeanCodeTarget>,
    workspace: &Workspace,
    cx: &Context<Workspace>,
    colors: Palette,
) -> AnyElement {
    let expanded = trace_is_expanded(workspace, trace_key, default_collapsed);
    let lazy_state = workspace.lean_infoview.trace_expansions.get(trace_key);
    let toggle_key = trace_key.to_owned();
    let lazy_ref: Option<RpcRef> = match children {
        StrictOrLazy::Lazy(rpc_ref) => Some(rpc_ref.clone()),
        StrictOrLazy::Strict(_) => None,
    };
    let toggle_target = target.cloned();

    let header = h_flex()
        .id(SharedString::from(format!("lean-trace-toggle:{trace_key}")))
        .items_start()
        .gap_1p5()
        .py(px(2.))
        .px(px(4.))
        .rounded(px(4.))
        .cursor_pointer()
        .hover(|s| s.bg(colors.hover))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.toggle_lean_trace(
                toggle_key.clone(),
                default_collapsed,
                lazy_ref.clone(),
                toggle_target.as_ref(),
                cx,
            );
        }))
        .child(
            div().pt(px(2.)).flex_shrink_0().child(
                Icon::new(if expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size(px(12.))
                .text_color(colors.muted),
            ),
        )
        .when(!cls.is_empty(), |row| {
            row.child(
                div()
                    .flex_shrink_0()
                    .px(px(4.))
                    .py(px(1.))
                    .rounded(px(3.))
                    .bg(colors.soft)
                    .text_xs()
                    .text_color(colors.muted)
                    .child(format!("[{cls}]")),
            )
        })
        .child(div().flex_1().min_w_0().child(render_message_data(
            &format!("{trace_key}:msg"),
            msg,
            target.cloned(),
            workspace,
            cx,
            colors,
        )));

    let indent_px = px((indent.min(12) as f32) * 12.);
    v_flex()
        .min_w_0()
        .pl(indent_px)
        .child(header)
        .when(expanded, |col| {
            let child_area = match children {
                StrictOrLazy::Strict(items) => v_flex()
                    .min_w_0()
                    .pl(px(14.))
                    .gap_1()
                    .children(items.iter().enumerate().map(|(ix, item)| {
                        render_message_data(
                            &format!("{trace_key}:strict:{ix}"),
                            item,
                            target.cloned(),
                            workspace,
                            cx,
                            colors,
                        )
                    }))
                    .into_any_element(),
                StrictOrLazy::Lazy(_) => match lazy_state.and_then(|s| s.lazy.as_ref()) {
                    Some(super::LazyTraceState::Loading) => h_flex()
                        .pl(px(14.))
                        .py(px(2.))
                        .gap_1p5()
                        .text_xs()
                        .text_color(colors.muted)
                        .child(Spinner::new().with_size(gpui_component::Size::XSmall))
                        .child("Loading trace…")
                        .into_any_element(),
                    Some(super::LazyTraceState::Loaded(items)) => v_flex()
                        .min_w_0()
                        .pl(px(14.))
                        .gap_1()
                        .children(items.iter().enumerate().map(|(ix, item)| {
                            render_message_data(
                                &format!("{trace_key}:lazy:{ix}"),
                                item,
                                target.cloned(),
                                workspace,
                                cx,
                                colors,
                            )
                        }))
                        .into_any_element(),
                    Some(super::LazyTraceState::Error(err)) => div()
                        .pl(px(14.))
                        .text_xs()
                        .text_color(colors.danger)
                        .child(err.clone())
                        .into_any_element(),
                    None => div().into_any_element(),
                },
            };
            col.child(child_area)
        })
        .into_any_element()
}

pub(super) fn diagnostic_covers_line(diag: &InteractiveDiagnostic, line: u32) -> bool {
    let range = diag.full_range.unwrap_or(diag.range);
    range.start.line <= line && line <= range.end.line
}

pub(super) fn message_contains_sorry(diag: &InteractiveDiagnostic) -> bool {
    diag.message.plain_text().contains("sorry")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn subexpr(id: i64, diff: Option<&str>) -> SubexprInfo {
        SubexprInfo {
            info: RpcRef(json!({ "p": id })),
            subexpr_pos: format!("/{id}"),
            diff_status: diff.map(str::to_owned),
        }
    }

    #[::core::prelude::v1::test]
    fn flatten_nested_and_multibyte_utf8_spans_are_disjoint_and_hit_testable() {
        // Outer: "∀ x : ℕ, x = 𝕏"
        // Inner 1: "ℕ"
        // Inner 2: "x = 𝕏" with nested innermost "𝕏"
        let code: CodeWithInfos = TaggedText::Tag(
            subexpr(1, Some("wasChanged")),
            Box::new(TaggedText::Append(vec![
                TaggedText::Text("∀ x : ".to_owned()),
                TaggedText::Tag(subexpr(2, None), Box::new(TaggedText::Text("ℕ".to_owned()))),
                TaggedText::Text(", ".to_owned()),
                TaggedText::Tag(
                    subexpr(3, Some("wasInserted")),
                    Box::new(TaggedText::Append(vec![
                        TaggedText::Text("x = ".to_owned()),
                        TaggedText::Tag(
                            subexpr(4, None),
                            Box::new(TaggedText::Text("𝕏".to_owned())),
                        ),
                    ])),
                ),
            ])),
        );

        let flattened = flatten_code_with_infos(&code);
        assert_eq!(flattened.plain_text, "∀ x : ℕ, x = 𝕏");
        assert!(
            flattened
                .plain_text
                .is_char_boundary(flattened.plain_text.len())
        );

        // Verify all innermost spans are sorted, non-empty, disjoint, and on UTF-8 boundaries.
        let mut prev_end = 0;
        for span in &flattened.innermost_spans {
            assert!(!span.range.is_empty());
            assert!(span.range.start >= prev_end);
            assert!(flattened.plain_text.is_char_boundary(span.range.start));
            assert!(flattened.plain_text.is_char_boundary(span.range.end));
            prev_end = span.range.end;
        }
        assert_eq!(prev_end, flattened.plain_text.len());

        let nat_start = flattened.plain_text.find('ℕ').unwrap();
        let nat_end = nat_start + 'ℕ'.len_utf8();
        let (_, nat_hit) = flattened.hit_test(nat_start).unwrap();
        assert_eq!(nat_hit.subexpr.info, RpcRef(json!({ "p": 2 })));
        assert_eq!(nat_hit.range, nat_start..nat_end);

        let x_bb_start = flattened.plain_text.find('𝕏').unwrap();
        let (_, x_bb_hit) = flattened.hit_test(x_bb_start).unwrap();
        assert_eq!(x_bb_hit.subexpr.info, RpcRef(json!({ "p": 4 })));

        let eq_start = flattened.plain_text.find("x = ").unwrap();
        let (_, eq_hit) = flattened.hit_test(eq_start).unwrap();
        assert_eq!(eq_hit.subexpr.info, RpcRef(json!({ "p": 3 })));

        let forall_start = 0;
        let (_, outer_hit) = flattened.hit_test(forall_start).unwrap();
        assert_eq!(outer_hit.subexpr.info, RpcRef(json!({ "p": 1 })));

        assert!(flattened.hit_test(flattened.plain_text.len()).is_none());
    }

    #[::core::prelude::v1::test]
    fn merge_highlight_layers_splits_overlapping_ranges_cleanly() {
        let text = "∀ n : ℕ";
        let base = vec![(
            0..text.len(),
            HighlightStyle {
                color: Some(gpui::red()),
                ..Default::default()
            },
        )];
        let nat_start = text.find('ℕ').unwrap();
        let nat_end = nat_start + 'ℕ'.len_utf8();
        let overlays = vec![(
            nat_start..nat_end,
            HighlightStyle {
                background_color: Some(gpui::blue()),
                ..Default::default()
            },
        )];
        let merged = merge_highlight_layers(text, &base, &overlays);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].0, 0..nat_start);
        assert_eq!(merged[0].1.color, Some(gpui::red()));
        assert_eq!(merged[0].1.background_color, None);
        assert_eq!(merged[1].0, nat_start..nat_end);
        assert_eq!(merged[1].1.color, Some(gpui::red()));
        assert_eq!(merged[1].1.background_color, Some(gpui::blue()));

        let utf8_text = "∀ x : ℕ, x → ℕ";
        let utf8_base = vec![(
            0..utf8_text.len(),
            HighlightStyle {
                color: Some(gpui::red()),
                ..Default::default()
            },
        )];
        let bad_overlays = vec![
            (
                1..4, // mid-char boundary inside '∀' (0..3) and space
                HighlightStyle {
                    background_color: Some(gpui::blue()),
                    ..Default::default()
                },
            ),
            (
                0..999, // out of bounds
                HighlightStyle {
                    background_color: Some(gpui::green()),
                    ..Default::default()
                },
            ),
        ];
        let safe = merge_highlight_layers(utf8_text, &utf8_base, &bad_overlays);
        assert_eq!(safe.len(), 1);
        assert_eq!(safe[0].0, 0..utf8_text.len());
        assert_eq!(safe[0].1.background_color, None);
        for (range, _) in &safe {
            assert!(utf8_text.is_char_boundary(range.start));
            assert!(utf8_text.is_char_boundary(range.end));
        }
    }
}

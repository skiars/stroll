use std::{cell::Cell, rc::Rc};

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    Placement, h_flex,
    popover::Popover,
    tooltip::{ManagedTooltipExt as _, Positioner, TooltipRequest},
};
use gpui_kit_assets::IconName;
use rust_i18n::t;

use crate::{git, workspace::ui_code_font};

use super::{
    CommitRow, GIT_BADGE_SIZE, Palette, file_count,
    history_rows::{References, ref_badge_colors, ref_icon},
    icon,
    inline_arrow::ArrowLabel,
};

const MARGIN: Pixels = px(8.);
const GAP: Pixels = px(10.);
const WIDTH: Pixels = px(340.);
const ARROW_INSET: Pixels = px(18.);
const MAX_PREVIEW_REFS: usize = 12;
const BADGE_HEIGHT: Pixels = px(19.);
const BADGE_ICON: f32 = 11.;

pub(super) fn preview_body(body: String) -> SharedString {
    const MAX_BYTES: usize = 2048;
    let end = body.floor_char_boundary(MAX_BYTES);
    if end == body.len() {
        body.into()
    } else {
        format!("{}…", body[..end].trim_end()).into()
    }
}

pub(super) fn attach(
    row: Stateful<Div>,
    title_y: Rc<Cell<Pixels>>,
    colors: Palette,
    content: impl Fn() -> PreviewContent + 'static,
) -> Stateful<Div> {
    row.managed_tooltip_request(true, move |row, window, _| {
        let target = point(row.right(), title_y.get().clamp(row.top(), row.bottom()));
        available_width(Positioner::viewport_bounds(window, MARGIN), target.x)?;
        let position = point(target.x + GAP, target.y - ARROW_INSET);
        let content = content();
        Some(
            TooltipRequest::new(row, move |_, cx| {
                cx.new(|_| Preview {
                    content: content.clone(),
                    colors,
                    target,
                })
                .into()
            })
            .with_positioner(move || Positioner::corner(Anchor::TopLeft, position).margin(MARGIN))
            .paint_only(),
        )
    })
}

fn available_width(viewport: Bounds<Pixels>, row_right: Pixels) -> Option<Pixels> {
    let width = (viewport.right() - row_right - GAP - px(1.)).min(WIDTH);
    (width >= px(160.) && viewport.size.height >= px(164.)).then_some(width)
}

#[derive(Clone)]
pub(super) struct PreviewContent {
    subject: SharedString,
    short: SharedString,
    author: SharedString,
    committed_at: SharedString,
    details: SharedString,
    lane_color: Option<Hsla>,
    merge: bool,
    refs: Vec<git::Reference>,
    extra_refs: usize,
    body: SharedString,
}

impl PreviewContent {
    pub(super) fn worktree(
        subject: SharedString,
        count: Option<(usize, (usize, usize, usize))>,
    ) -> Self {
        let details = count.map(|(total, (staged, unstaged, untracked))| {
            t!(
                "git.worktree_count",
                total = file_count(total),
                staged = staged,
                unstaged = unstaged,
                untracked = untracked
            )
            .into_owned()
        });
        Self {
            subject,
            short: SharedString::default(),
            author: SharedString::default(),
            committed_at: SharedString::default(),
            details: details.unwrap_or_default().into(),
            lane_color: None,
            merge: false,
            refs: Vec::new(),
            extra_refs: 0,
            body: SharedString::default(),
        }
    }

    pub(super) fn commit(commit: &CommitRow, references: &References, lane_color: Hsla) -> Self {
        let subject = if commit.subject.is_empty() {
            t!("git.empty_subject").into()
        } else {
            commit.subject.clone()
        };
        let references = references
            .get(commit.oid.as_str())
            .map(Vec::as_slice)
            .unwrap_or_default();
        let refs = references.iter().take(MAX_PREVIEW_REFS).cloned().collect();
        let extra_refs = references.len().saturating_sub(MAX_PREVIEW_REFS);
        Self {
            subject,
            short: commit.short.clone(),
            author: commit.author.clone(),
            committed_at: super::review::display_date(&commit.committed_at).into(),
            details: SharedString::default(),
            lane_color: Some(lane_color),
            merge: commit.merge,
            refs,
            extra_refs,
            body: commit.body_preview.clone(),
        }
    }
}

struct Preview {
    content: PreviewContent,
    colors: Palette,
    target: Point<Pixels>,
}

fn preview_badge() -> Div {
    h_flex()
        .h(BADGE_HEIGHT)
        .max_w_full()
        .min_w_0()
        .px(px(6.))
        .gap(px(4.))
        .rounded(px(5.))
        .border_1()
        .text_size(GIT_BADGE_SIZE)
        .line_height(BADGE_HEIGHT - px(2.))
        .font_weight(FontWeight::NORMAL)
}

impl Render for Preview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = Positioner::viewport_bounds(window, MARGIN);
        let Some(width) = available_width(viewport, self.target.x) else {
            return div().into_any_element();
        };
        let PreviewContent {
            subject,
            short,
            author,
            committed_at,
            details,
            lane_color,
            merge,
            refs,
            extra_refs,
            body,
        } = &self.content;
        let badge_count = refs.len() + usize::from(*merge) + usize::from(*extra_refs > 0);
        let badge_rows = if badge_count == 0 {
            0
        } else {
            badge_count.div_ceil(2).clamp(1, 4)
        };
        let body_lines = (((viewport.size.height - px(110. + badge_rows as f32 * 22.)).as_f32()
            / 18.) as usize)
            .clamp(2, 8);
        let has_meta = !short.is_empty() || !author.is_empty() || !committed_at.is_empty();
        let colors = self.colors;
        Popover::surface_with_arrow(Placement::Right, self.target, window, cx)
            .id("git-history-preview")
            .role(gpui::Role::Tooltip)
            .relative()
            .w(width)
            .px(px(13.))
            .py(px(10.))
            .gap(px(5.))
            .text_size(super::GIT_TEXT_SIZE)
            .line_height(px(18.))
            .child(
                div()
                    .w_full()
                    .font_weight(FontWeight::SEMIBOLD)
                    .line_clamp(3)
                    .text_ellipsis()
                    .child(subject.clone()),
            )
            .when(!details.is_empty(), |card| {
                card.child(
                    div()
                        .w_full()
                        .truncate()
                        .text_color(colors.muted)
                        .child(details.clone()),
                )
            })
            .when(has_meta, |card| {
                let mut meta = h_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(5.))
                    .text_color(colors.muted);
                let mut has_prev = false;
                if !short.is_empty() {
                    meta = meta.child(
                        div()
                            .flex_shrink_0()
                            .font_family(ui_code_font(cx))
                            .child(short.clone()),
                    );
                    has_prev = true;
                }
                if !author.is_empty() {
                    if has_prev {
                        meta = meta.child(div().flex_shrink_0().child("·"));
                    }
                    meta = meta.child(div().min_w_0().truncate().child(author.clone()));
                    has_prev = true;
                }
                if !committed_at.is_empty() {
                    if has_prev {
                        meta = meta.child(div().flex_shrink_0().child("·"));
                    }
                    meta = meta.child(div().flex_shrink_0().child(committed_at.clone()));
                }
                card.child(meta)
            })
            .when(!refs.is_empty() || *merge, |card| {
                let lane_color = lane_color.unwrap_or(colors.accent);
                card.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .gap(px(4.))
                        .pt(px(2.))
                        .children(refs.iter().map(|reference| {
                            let style = ref_badge_colors(reference, lane_color, colors);
                            preview_badge()
                                .border_color(style.border)
                                .bg(style.bg)
                                .text_color(style.fg)
                                .child(icon(ref_icon(reference), style.fg, BADGE_ICON))
                                .child(
                                    ArrowLabel::reference(reference)
                                        .render(div().min_w_0().truncate()),
                                )
                        }))
                        .when(*extra_refs > 0, |row| {
                            row.child(
                                preview_badge()
                                    .flex_shrink_0()
                                    .border_color(colors.border)
                                    .bg(colors.soft.opacity(0.85))
                                    .text_color(colors.muted)
                                    .child(format!("+{extra_refs}")),
                            )
                        })
                        .when(*merge, |row| {
                            row.child(
                                preview_badge()
                                    .flex_shrink_0()
                                    .border_color(colors.border)
                                    .bg(colors.soft.opacity(0.85))
                                    .text_color(colors.muted)
                                    .child(icon(IconName::GitMerge, colors.muted, BADGE_ICON))
                                    .child(t!("git.merge").into_owned()),
                            )
                        }),
                )
            })
            .when(!body.is_empty(), |card| {
                card.child(
                    div()
                        .w_full()
                        .pt(px(3.))
                        .line_clamp(body_lines)
                        .text_ellipsis()
                        .child(body.clone()),
                )
            })
            .into_any_element()
    }
}

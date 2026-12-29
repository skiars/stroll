use std::{cell::Cell, collections::HashMap, rc::Rc, sync::Arc};

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{ElementExt as _, h_flex, v_flex};
use gpui_kit_assets::IconName;
use rust_i18n::t;

use crate::{git, workspace::ui_code_font};

use super::{
    CommitRow, GIT_BADGE_SIZE, GIT_RESIZE_GUTTER, GIT_TEXT_SIZE, MESSAGE_LINE_HEIGHT, Palette,
    file_count, icon, inline_arrow::ArrowLabel, text_base_size,
};

pub(super) const LEFT_INSET: Pixels = px(8.);
pub(super) const GRAPH_GAP: Pixels = px(4.);
pub(super) fn right_inset() -> Pixels {
    GIT_RESIZE_GUTTER + px(14.)
}

const BADGE_HEIGHT: Pixels = px(16.);
const BADGE_PADDING: Pixels = px(5.);
const BADGE_GAP: Pixels = px(4.);
const REF_ICON: Pixels = px(10.);
const REF_ICON_GAP: Pixels = px(3.);

pub(super) type References = Arc<HashMap<String, Vec<git::Reference>>>;

fn title_text(title_y: Rc<Cell<Pixels>>, cx: &App) -> Div {
    let line_height = px(text_base_size(cx) * MESSAGE_LINE_HEIGHT);
    div()
        .min_w_0()
        .text_size(px(text_base_size(cx)))
        .line_height(relative(MESSAGE_LINE_HEIGHT))
        .font_weight(FontWeight::NORMAL)
        .line_clamp(2)
        .text_ellipsis()
        .on_prepaint(move |bounds, window, _| {
            title_y.set(bounds.top() + window.pixel_snap(line_height) / 2.);
        })
}

fn badge() -> Div {
    h_flex()
        .h(BADGE_HEIGHT)
        .flex_shrink_0()
        .min_w_0()
        .px(BADGE_PADDING)
        .gap(REF_ICON_GAP)
        .rounded(px(4.))
        .text_size(GIT_BADGE_SIZE)
        .line_height(BADGE_HEIGHT)
}

pub(super) struct RefBadgeColors {
    pub fg: Hsla,
    pub bg: Hsla,
    pub border: Hsla,
}

pub(super) fn ref_badge_colors(
    reference: &git::Reference,
    lane_color: Hsla,
    colors: Palette,
) -> RefBadgeColors {
    let dark = colors.is_dark();
    if reference.tag {
        let tint = colors.warning;
        RefBadgeColors {
            fg: colors.ink.blend(tint.opacity(0.75)),
            bg: tint.opacity(if dark { 0.16 } else { 0.12 }),
            border: tint.opacity(if dark { 0.32 } else { 0.28 }),
        }
    } else if reference.remote {
        let tint = colors.accent;
        RefBadgeColors {
            fg: colors.ink.blend(tint.opacity(0.72)),
            bg: tint.opacity(if dark { 0.15 } else { 0.10 }),
            border: tint.opacity(if dark { 0.30 } else { 0.24 }),
        }
    } else if reference.head {
        RefBadgeColors {
            fg: colors.ink.blend(lane_color.opacity(0.72)),
            bg: lane_color.opacity(if dark { 0.22 } else { 0.16 }),
            border: lane_color.opacity(if dark { 0.36 } else { 0.26 }),
        }
    } else {
        RefBadgeColors {
            fg: colors.ink.blend(lane_color.opacity(0.68)),
            bg: lane_color.opacity(if dark { 0.13 } else { 0.09 }),
            border: lane_color.opacity(if dark { 0.28 } else { 0.22 }),
        }
    }
}

pub(super) fn ref_icon(reference: &git::Reference) -> IconName {
    if reference.tag {
        IconName::Tag
    } else if reference.remote {
        IconName::Cloud
    } else {
        IconName::GitBranch
    }
}

fn text_width(text: &str, mut run: TextRun, size: Pixels, window: &Window) -> Pixels {
    run.len = text.len();
    window
        .text_system()
        .layout_line(text, size, &[run], None)
        .width
        .ceil()
}

fn fitting_time_label(
    (preferred, fallback): (SharedString, Option<SharedString>),
    available: Pixels,
    font: &TextRun,
    window: &Window,
) -> Option<(SharedString, Pixels)> {
    std::iter::once(preferred)
        .chain(fallback)
        .filter(|label| !label.is_empty())
        .map(|label| {
            let width = text_width(&label, font.clone(), GIT_TEXT_SIZE, window);
            (label, width)
        })
        .find(|(_, width)| *width <= available)
}

#[cfg(all(test, target_os = "linux"))]
#[::core::prelude::v1::test]
fn commit_time_uses_the_most_precise_label_that_fits() -> anyhow::Result<()> {
    let platform = gpui_platform::current_platform(true);
    let mut cx = HeadlessAppContext::new(platform.text_system());
    let window = cx.open_window(size(px(230.), px(160.)), |_, cx| cx.new(|_| Empty))?;
    cx.update_window(window.into(), |_, window, _| {
        let font = window.text_style().to_run(0);
        for locale in ["en", "zh-CN"] {
            let preferred = t!(
                "git.commit_age_hours_minutes",
                locale = locale,
                hours = 23,
                minutes = 59
            );
            let fallback = t!("git.commit_age_hours", locale = locale, count = 23);
            let preferred_width = text_width(&preferred, font.clone(), GIT_TEXT_SIZE, window);
            let fallback_width = text_width(&fallback, font.clone(), GIT_TEXT_SIZE, window);
            assert!(fallback_width < preferred_width, "{locale}");

            let fit = |width| {
                let labels = (preferred.clone().into(), Some(fallback.clone().into()));
                fitting_time_label(labels, width, &font, window).map(|(label, _)| label)
            };
            assert_eq!(fit(preferred_width).unwrap().as_str(), preferred);
            assert_eq!(fit(preferred_width - px(1.)).unwrap().as_str(), fallback);
            assert_eq!(fit(fallback_width).unwrap().as_str(), fallback);
            assert_eq!(fit(fallback_width - px(1.)), None);
        }
    })?;
    Ok(())
}

pub(super) fn worktree_content(
    title: SharedString,
    count: Option<(usize, (usize, usize, usize))>,
    colors: Palette,
    main: Hsla,
    cx: &App,
    title_y: Rc<Cell<Pixels>>,
) -> impl IntoElement {
    v_flex()
        .id("git-worktree-label")
        .flex_1()
        .min_w_0()
        .gap(px(3.))
        .child(
            h_flex()
                .min_w_0()
                .gap(BADGE_GAP)
                .items_start()
                .child(title_text(title_y, cx).flex_1().child(title))
                .when_some(count, |line, (total, _)| {
                    line.child(
                        badge()
                            .bg(colors.soft)
                            .text_color(colors.muted)
                            .child(file_count(total)),
                    )
                }),
        )
        .when_some(
            count.filter(|(total, _)| *total != 0),
            |body, (_, (staged, unstaged, untracked))| {
                body.child(
                    h_flex()
                        .gap_2()
                        .overflow_hidden()
                        .font_family(ui_code_font(cx))
                        .text_size(GIT_TEXT_SIZE)
                        .line_height(px(15.))
                        .child(div().text_color(main).child(format!("S {staged}")))
                        .child(
                            div()
                                .text_color(colors.warning)
                                .child(format!("W {unstaged}")),
                        )
                        .child(
                            div()
                                .text_color(colors.accent)
                                .child(format!("? {untracked}")),
                        ),
                )
            },
        )
}

pub(super) fn commit_content(
    commit: &CommitRow,
    time_labels: (SharedString, Option<SharedString>),
    refs: &References,
    width: Pixels,
    lane_color: Hsla,
    colors: Palette,
    window: &Window,
    cx: &App,
    title_y: Rc<Cell<Pixels>>,
) -> impl IntoElement {
    let subject = if commit.subject.is_empty() {
        t!("git.empty_subject").into()
    } else {
        commit.subject.clone()
    };
    let mut regular = window.text_style().to_run(0);
    regular.font.weight = FontWeight::NORMAL;
    let mono_family = ui_code_font(cx);
    let mut mono = regular.clone();
    mono.font.family = mono_family.clone();
    let gap = px(6.);
    let hash_width = text_width(&commit.short, mono, GIT_TEXT_SIZE, window);
    let remaining = width - hash_width - gap;
    let time = fitting_time_label(time_labels, remaining, &regular, window);
    let author_width = remaining - time.as_ref().map_or(px(0.), |(_, width)| *width + gap);
    let title = title_text(title_y, cx).w_full().child(subject);
    let info = v_flex().w_full().min_w_0().gap(px(3.)).child(title).child(
        h_flex()
            .w_full()
            .min_w_0()
            .gap(gap)
            .overflow_hidden()
            .font_weight(FontWeight::NORMAL)
            .text_size(GIT_TEXT_SIZE)
            .line_height(px(15.))
            .text_color(colors.muted)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(mono_family)
                    .child(commit.short.clone()),
            )
            .when(
                author_width >= px(12.) && !commit.author.is_empty(),
                |row| {
                    row.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(commit.author.clone()),
                    )
                },
            )
            .when_some(time, |row, (label, _)| {
                row.child(div().ml_auto().flex_shrink_0().child(label))
            }),
    );
    v_flex().w_full().min_w_0().gap(px(3.)).child(info).when(
        commit.merge || refs.contains_key(commit.oid.as_str()),
        |body| {
            body.child(ref_strip(
                commit, refs, width, lane_color, colors, regular, window,
            ))
        },
    )
}

fn ref_strip(
    commit: &CommitRow,
    refs: &References,
    width: Pixels,
    lane_color: Hsla,
    colors: Palette,
    run: TextRun,
    window: &Window,
) -> impl IntoElement {
    let references = refs
        .get(commit.oid.as_str())
        .map(Vec::as_slice)
        .unwrap_or_default();
    let merge = t!("git.merge");
    let measure_badge = |label: &str| {
        text_width(label, run.clone(), GIT_BADGE_SIZE, window) + BADGE_PADDING * 2. + px(2.)
    };
    let more_width = |count: usize| measure_badge(&format!("+{count}"));
    let budget = if commit.merge {
        (width - measure_badge(&merge) - BADGE_GAP).max(px(0.))
    } else {
        width
    };
    let mut visible = Vec::new();
    let mut used = px(0.);
    for reference in references {
        let width = measure_badge(&reference.label) + REF_ICON + REF_ICON_GAP;
        let next = used
            + width
            + if visible.is_empty() {
                px(0.)
            } else {
                BADGE_GAP
            };
        if next > budget {
            break;
        }
        visible.push(width);
        used = next;
    }
    while visible.len() < references.len() && !visible.is_empty() {
        let overflow = more_width(references.len() - visible.len());
        if used + BADGE_GAP + overflow <= budget {
            break;
        }
        used = (used - visible.pop().unwrap() - BADGE_GAP).max(px(0.));
    }
    if visible.is_empty() && !references.is_empty() {
        let available = if references.len() == 1 {
            budget
        } else {
            budget - more_width(references.len() - 1) - BADGE_GAP
        };
        if available >= px(32.) {
            visible.push(available);
        }
    }
    let hidden = references.len() - visible.len();

    h_flex()
        .id("git-commit-refs")
        .h(BADGE_HEIGHT)
        .min_w_0()
        .gap(BADGE_GAP)
        .font_weight(FontWeight::NORMAL)
        .when(commit.merge, |row| {
            row.child(
                badge()
                    .bg(colors.soft)
                    .text_color(colors.muted)
                    .child(merge.into_owned()),
            )
        })
        .children(references.iter().zip(visible).map(|(reference, width)| {
            let label = ArrowLabel::reference(reference);
            let style = ref_badge_colors(reference, lane_color, colors);
            badge()
                .w(width)
                .border_1()
                .border_color(style.border)
                .bg(style.bg)
                .text_color(style.fg)
                .child(icon(ref_icon(reference), style.fg, REF_ICON.as_f32()))
                .child(label.render(div().min_w_0().truncate()))
        }))
        .when(hidden > 0, |row| {
            row.child(
                badge()
                    .w(more_width(hidden).min(budget))
                    .justify_center()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.soft)
                    .text_color(colors.muted)
                    .child(format!("+{hidden}")),
            )
        })
}

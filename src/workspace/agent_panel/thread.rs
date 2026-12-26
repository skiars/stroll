use std::{
    path::Path,
    time::{Duration, Instant},
};

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, Placement, Sizable as _, StyledExt,
    button::ButtonVariants as _,
    checkbox::Checkbox,
    h_flex,
    input::{Escape as InputEscape, Input, Search as InputSearch},
    menu::{DropdownMenu as _, PopupMenuItem},
    popover::{Popover, PopoverState},
    spinner::Spinner,
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit_assets::IconName;
use rust_i18n::t;

use crate::{
    agent::protocol::{
        AgentRunState, FormFieldKind, InteractionRequest, InteractionResponse,
        PermissionOptionKind, SubagentState, WidgetPlacement,
    },
    session::{RightInspectorLayout, RightInspectorTab},
    workspace::{
        FindNextMatch, FindPreviousMatch, Palette, Workspace, WorkspaceView, action_button,
        compact_icon_button, file_name, file_tabs::TabDrag, icon, quiet_button, shortcuts, toast,
        tree_transfer::TreeDrag, ui_code_font,
    },
};

use super::{
    FindInAgent, SubagentViewState, attach_agent_path_hover,
    transcript_view::{collapse_single_line, split_path_and_line},
};

pub(in crate::workspace) struct AgentHeaderView(pub(super) WeakEntity<Workspace>);

impl Render for AgentHeaderView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = Palette::for_mode(cx.theme().mode);
        self.0
            .update(cx, |this, cx| {
                let lean_coexisting = this.view == WorkspaceView::Editor
                    && this
                        .active_file()
                        .is_some_and(|file| this.lean_infoview_visible(&file.path, cx));
                this.render_agent_header(lean_coexisting, cx, colors)
            })
            .unwrap_or_else(|_| div().into_any_element())
    }
}

const COLLAPSED_TICKER_INTERVAL: Duration = Duration::from_millis(3500);
const COLLAPSED_TICKER_TRANSITION: Duration = Duration::from_millis(220);
const COLLAPSED_TICKER_HEIGHT: f32 = 20.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CollapsedTickerSlot {
    Plan,
    Subagents,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CollapsedStatusKind {
    Running,
    Attention,
    Error,
    Pending,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CollapsedStatusItem {
    key: SharedString,
    primary: SharedString,
    secondary: Option<SharedString>,
    kind: CollapsedStatusKind,
}

struct TickerTransition {
    outgoing: CollapsedStatusItem,
    started_at: Instant,
}

struct CollapsedTickerRenderFrame {
    current: CollapsedStatusItem,
    outgoing: Option<(CollapsedStatusItem, f32)>,
    active_index: usize,
    total_items: usize,
}

#[derive(Default)]
struct CollapsedStatusTicker {
    scope_key: Option<String>,
    active_key: Option<SharedString>,
    active_index: usize,
    transition: Option<TickerTransition>,
    hovered: bool,
    timer_gen: u64,
    timer_task: Option<Task<()>>,
}

impl CollapsedStatusTicker {
    #[allow(clippy::too_many_arguments)]
    fn reconcile(
        &mut self,
        collapsed: bool,
        scope_key: &str,
        items: &[CollapsedStatusItem],
        now: Instant,
        reduce_motion: bool,
        slot: CollapsedTickerSlot,
        window: &Window,
        cx: &mut Context<AgentBottomChromeView>,
    ) -> Option<CollapsedTickerRenderFrame> {
        if !collapsed || items.is_empty() {
            self.timer_task = None;
            self.timer_gen = self.timer_gen.wrapping_add(1);
            self.transition = None;
            self.active_key = None;
            self.active_index = 0;
            self.scope_key = None;
            if !collapsed {
                self.hovered = false;
            }
            return None;
        }

        if self.scope_key.as_deref() != Some(scope_key) {
            self.scope_key = Some(scope_key.to_owned());
            self.transition = None;
            self.active_key = None;
            self.active_index = 0;
            self.timer_task = None;
            self.timer_gen = self.timer_gen.wrapping_add(1);
        }

        if let Some(pos) = self
            .active_key
            .as_ref()
            .and_then(|key| items.iter().position(|item| &item.key == key))
        {
            self.active_index = pos;
        } else {
            self.active_index %= items.len();
            self.active_key = Some(items[self.active_index].key.clone());
        }

        // Only keep a timer armed when collapsed with multiple items and not hovered.
        if items.len() < 2 || self.hovered {
            if self.timer_task.is_some() {
                self.timer_task = None;
                self.timer_gen = self.timer_gen.wrapping_add(1);
            }
        } else if self.timer_task.is_none() {
            self.timer_gen = self.timer_gen.wrapping_add(1);
            let generation = self.timer_gen;
            self.timer_task = Some(cx.spawn(async move |view, cx| {
                cx.background_executor()
                    .timer(COLLAPSED_TICKER_INTERVAL)
                    .await;
                _ = view.update(cx, |this, cx| {
                    this.advance_ticker(slot, generation, cx);
                });
            }));
        }

        let outgoing = match &self.transition {
            Some(tr) if reduce_motion => {
                self.transition = None;
                None
            }
            Some(tr) => {
                let elapsed = now.saturating_duration_since(tr.started_at);
                if elapsed >= COLLAPSED_TICKER_TRANSITION {
                    self.transition = None;
                    None
                } else {
                    let t = (elapsed.as_secs_f32() / COLLAPSED_TICKER_TRANSITION.as_secs_f32())
                        .clamp(0., 1.);
                    let eased = 1. - (1. - t).powi(3);
                    window.request_animation_frame();
                    Some((tr.outgoing.clone(), eased))
                }
            }
            None => None,
        };

        Some(CollapsedTickerRenderFrame {
            current: items[self.active_index].clone(),
            outgoing,
            active_index: self.active_index,
            total_items: items.len(),
        })
    }

    #[cfg(test)]
    fn test_state(&self) -> (Option<SharedString>, usize, bool, bool, bool) {
        (
            self.active_key.clone(),
            self.active_index,
            self.timer_task.is_some(),
            self.transition.is_some(),
            self.hovered,
        )
    }
}

pub(in crate::workspace) struct AgentBottomChromeView {
    workspace: WeakEntity<Workspace>,
    plan_ticker: CollapsedStatusTicker,
    subagents_ticker: CollapsedStatusTicker,
}

impl AgentBottomChromeView {
    pub(super) fn new(workspace: WeakEntity<Workspace>) -> Self {
        Self {
            workspace,
            plan_ticker: CollapsedStatusTicker::default(),
            subagents_ticker: CollapsedStatusTicker::default(),
        }
    }

    fn ticker_mut(&mut self, slot: CollapsedTickerSlot) -> &mut CollapsedStatusTicker {
        match slot {
            CollapsedTickerSlot::Plan => &mut self.plan_ticker,
            CollapsedTickerSlot::Subagents => &mut self.subagents_ticker,
        }
    }

    fn advance_ticker(
        &mut self,
        slot: CollapsedTickerSlot,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        let (expected_scope, cur_key, cur_index) = {
            let ticker = self.ticker_mut(slot);
            if ticker.timer_gen != generation || ticker.hovered {
                return;
            }
            ticker.timer_task = None;
            (
                ticker.scope_key.clone(),
                ticker.active_key.clone(),
                ticker.active_index,
            )
        };

        let Ok((collapsed, scope_key, items)) = self.workspace.read_with(cx, |ws, _| match slot {
            CollapsedTickerSlot::Plan => ws.collapsed_plan_ticker_state(),
            CollapsedTickerSlot::Subagents => ws.collapsed_subagents_ticker_state(),
        }) else {
            return;
        };

        let reduce_motion = cx.reduce_motion();
        let now = cx.background_executor().now();
        let ticker = self.ticker_mut(slot);
        if !collapsed || items.len() < 2 || expected_scope.as_deref() != Some(scope_key.as_str()) {
            ticker.transition = None;
            return;
        }

        let current_idx = cur_key
            .as_ref()
            .and_then(|key| items.iter().position(|item| &item.key == key))
            .unwrap_or(cur_index % items.len());
        let next_idx = (current_idx + 1) % items.len();
        let outgoing = items[current_idx].clone();
        ticker.active_index = next_idx;
        ticker.active_key = Some(items[next_idx].key.clone());
        ticker.transition = (!reduce_motion).then_some(TickerTransition {
            outgoing,
            started_at: now,
        });
        cx.notify();
    }

    fn set_ticker_hovered(
        &mut self,
        slot: CollapsedTickerSlot,
        hovered: bool,
        cx: &mut Context<Self>,
    ) {
        let ticker = self.ticker_mut(slot);
        if ticker.hovered == hovered {
            return;
        }
        ticker.hovered = hovered;
        if hovered {
            ticker.timer_task = None;
            ticker.timer_gen = ticker.timer_gen.wrapping_add(1);
        } else if ticker.active_key.is_some() {
            cx.notify();
        }
    }

    #[cfg(test)]
    pub(super) fn plan_ticker_state(&self) -> (Option<SharedString>, usize, bool, bool, bool) {
        self.plan_ticker.test_state()
    }

    #[cfg(test)]
    pub(super) fn subagents_ticker_state(&self) -> (Option<SharedString>, usize, bool, bool, bool) {
        self.subagents_ticker.test_state()
    }
}

impl Render for AgentBottomChromeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = Palette::for_mode(cx.theme().mode);
        let Ok((plan_collapsed, plan_scope, plan_items, sub_collapsed, sub_scope, sub_items)) =
            self.workspace.read_with(cx, |ws, _| {
                let (pc, ps, pi) = ws.collapsed_plan_ticker_state();
                let (sc, ss, si) = ws.collapsed_subagents_ticker_state();
                (pc, ps, pi, sc, ss, si)
            })
        else {
            return div().into_any_element();
        };

        let now = cx.background_executor().now();
        let reduce_motion = cx.reduce_motion();
        let plan_frame = self.plan_ticker.reconcile(
            plan_collapsed,
            &plan_scope,
            &plan_items,
            now,
            reduce_motion,
            CollapsedTickerSlot::Plan,
            window,
            cx,
        );
        let subagents_frame = self.subagents_ticker.reconcile(
            sub_collapsed,
            &sub_scope,
            &sub_items,
            now,
            reduce_motion,
            CollapsedTickerSlot::Subagents,
            window,
            cx,
        );
        let chrome = cx.weak_entity();
        self.workspace
            .update(cx, |this, cx| {
                this.render_agent_bottom_chrome(
                    chrome,
                    plan_frame,
                    subagents_frame,
                    window,
                    cx,
                    colors,
                )
            })
            .unwrap_or_else(|_| div().into_any_element())
    }
}

fn subagent_error_message(sub: &SubagentViewState) -> Option<&str> {
    match &sub.info.state {
        SubagentState::Idle {
            error_message: Some(err),
            ..
        } => Some(err.as_str()),
        _ => sub.last_error.as_deref().or_else(|| match &sub.run_state {
            AgentRunState::Failed(err) => Some(err.as_str()),
            _ => None,
        }),
    }
}

fn truncate_display_columns(text: &str, max_cols: usize) -> String {
    let mut cols = 0usize;
    let mut end_byte = 0usize;
    let mut truncated = false;
    for (idx, ch) in text.char_indices() {
        let w = if ch.is_ascii() { 1 } else { 2 };
        if cols + w > max_cols {
            truncated = true;
            break;
        }
        cols += w;
        end_byte = idx + ch.len_utf8();
    }
    if truncated {
        let prefix = text[..end_byte].trim_end();
        format!("{prefix}…")
    } else {
        text.to_owned()
    }
}

fn render_collapsed_status_ticker(
    viewport_selector: &'static str,
    counter_selector: &'static str,
    frame: &CollapsedTickerRenderFrame,
    text_size: Pixels,
    colors: Palette,
) -> Div {
    let slot_height = px(COLLAPSED_TICKER_HEIGHT);
    let render_item_line = |item: &CollapsedStatusItem| {
        let primary_color = match item.kind {
            CollapsedStatusKind::Running => colors.ink,
            CollapsedStatusKind::Attention => colors.warning,
            CollapsedStatusKind::Error => colors.danger,
            CollapsedStatusKind::Pending => colors.muted,
        };
        let secondary_color = if item.kind == CollapsedStatusKind::Error {
            colors.danger.opacity(0.85)
        } else {
            colors.muted
        };
        let line = div()
            .w_full()
            .h(slot_height)
            .min_w_0()
            .truncate()
            .text_size(text_size)
            .line_height(slot_height);
        if let Some(sec) = item.secondary.as_ref() {
            let short_primary = truncate_display_columns(item.primary.as_ref(), 14);
            let sep = " · ";
            let combined = format!("{short_primary}{sep}{sec}");
            let sep_start = short_primary.len();
            let sep_end = sep_start + sep.len();
            let sec_start = sep_end;
            line.child(StyledText::new(combined.clone()).with_highlights(vec![
                (
                    0..sep_start,
                    HighlightStyle {
                        color: Some(primary_color),
                        font_weight: Some(FontWeight::MEDIUM),
                        ..Default::default()
                    },
                ),
                (
                    sep_start..sep_end,
                    HighlightStyle {
                        color: Some(colors.muted.opacity(0.65)),
                        ..Default::default()
                    },
                ),
                (
                    sec_start..combined.len(),
                    HighlightStyle {
                        color: Some(secondary_color),
                        ..Default::default()
                    },
                ),
            ]))
        } else {
            line.text_color(primary_color).child(item.primary.clone())
        }
    };

    let viewport = div()
        .debug_selector(move || viewport_selector.into())
        .relative()
        .flex_1()
        .min_w_0()
        .h(slot_height)
        .overflow_hidden();

    let viewport = if let Some((outgoing, eased)) = &frame.outgoing {
        viewport
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(-COLLAPSED_TICKER_HEIGHT * *eased))
                    .h(slot_height)
                    .opacity((1. - *eased).clamp(0., 1.))
                    .child(render_item_line(outgoing)),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(COLLAPSED_TICKER_HEIGHT * (1. - *eased)))
                    .h(slot_height)
                    .opacity((*eased).clamp(0., 1.))
                    .child(render_item_line(&frame.current)),
            )
    } else {
        viewport.child(render_item_line(&frame.current))
    };

    h_flex()
        .flex_1()
        .min_w_0()
        .items_center()
        .gap_1p5()
        .child(
            div()
                .flex_shrink_0()
                .w(px(1.))
                .h(px(12.))
                .bg(colors.muted.opacity(0.28)),
        )
        .child(viewport)
        .when(frame.total_items >= 2, |row| {
            row.child(
                h_flex()
                    .debug_selector(move || counter_selector.into())
                    .flex_shrink_0()
                    .h(px(16.))
                    .px_1p5()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .bg(colors.hover.opacity(0.8))
                    .text_size(px(10.))
                    .line_height(px(12.))
                    .text_color(colors.muted)
                    .child(format!("{}/{}", frame.active_index + 1, frame.total_items)),
            )
        })
}

impl Workspace {
    fn render_agent_bottom_chrome(
        &self,
        chrome: WeakEntity<AgentBottomChromeView>,
        plan_ticker: Option<CollapsedTickerRenderFrame>,
        subagents_ticker: Option<CollapsedTickerRenderFrame>,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let composer = self.render_agent_composer(window, cx, colors);
        let error_banner = self.render_agent_error_banner(cx, colors);
        let readonly_banner = self
            .render_agent_subagent_readonly_banner(cx, colors)
            .or_else(|| self.render_agent_read_only_banner(cx, colors));
        let subagents_strip =
            self.render_agent_subagents_strip(chrome.clone(), subagents_ticker, cx, colors);
        let plan_strip = self.render_agent_plan_strip(chrome, plan_ticker, cx, colors);
        let interaction = self.render_agent_interaction_bar(window, cx, colors);
        let queue_strip = self.render_agent_queue_strip(cx, colors);
        let context_strip = self.render_agent_context_strip(cx, colors);
        let status_strip = self.render_agent_extension_statuses(cx, colors);
        let run_status_banner = self.render_agent_status_banner(cx, colors);
        let above_widgets = self.render_agent_widgets(WidgetPlacement::AboveEditor, cx, colors);
        let below_widgets = self.render_agent_widgets(WidgetPlacement::BelowEditor, cx, colors);

        v_flex()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .when_some(status_strip, |panel, strip| panel.child(strip))
            .when_some(above_widgets, |panel, w| panel.child(w))
            .when_some(error_banner, |panel, banner| panel.child(banner))
            .when_some(readonly_banner, |panel, banner| panel.child(banner))
            .when_some(run_status_banner, |panel, banner| panel.child(banner))
            .when_some(subagents_strip, |panel, strip| panel.child(strip))
            .when_some(plan_strip, |panel, strip| panel.child(strip))
            .when_some(interaction, |panel, bar| panel.child(bar))
            .when_some(queue_strip, |panel, strip| panel.child(strip))
            .when_some(context_strip, |panel, strip| panel.child(strip))
            .child(composer)
            .when_some(below_widgets, |panel, w| panel.child(w))
            .into_any_element()
    }

    pub(super) fn render_agent_panel(
        &self,
        _lean_coexisting: bool,
        rail_width: Pixels,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let header = self
            .agent_panel
            .header_view
            .clone()
            .cached(div().w_full().h(px(36.)).flex_shrink_0().style().clone());
        let body_focused =
            self.config.current().keyboard.vim_mode && self.agent_transcript_focused(window, cx);
        let search_panel = self
            .agent_panel
            .transcript_view
            .read(cx)
            .search_panel()
            .filter(|panel| panel.read(cx).is_open());
        let body = div()
            .id("agent-body-region")
            .debug_selector(|| "agent-body-region".into())
            .track_focus(&self.agent_panel.transcript_focus)
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .w_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if !window.default_prevented() && !this.agent_transcript_focused(window, cx) {
                        this.agent_panel.transcript_focus.focus(window, cx);
                        cx.notify();
                    }
                }),
            )
            .child(self.render_agent_body(cx, colors))
            .when_some(search_panel, |region, panel| {
                region.child(gpui_component::input::floating_search_overlay(
                    panel.into_any_element(),
                ))
            })
            .when(body_focused, |region| {
                region.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(2.))
                        .bg(colors.accent.opacity(0.45)),
                )
            });
        let subagent_breadcrumb = self.render_agent_subagent_breadcrumb(cx, colors);
        let bottom_chrome = self
            .agent_panel
            .bottom_chrome_view
            .clone()
            .cached_movable(div().w(rail_width).flex_shrink_0().style().clone());

        let drop_workspace = cx.weak_entity();
        let accepts_drop = self.accepts_agent_drop();

        v_flex()
            .id("agent-panel")
            .debug_selector(|| "agent-panel".into())
            .key_context("AgentThread")
            .track_focus(&self.agent_panel.panel_focus)
            .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, window, cx| {
                if event.button == MouseButton::Left
                    && !this.agent_panel.panel_focus.contains_focused(window, cx)
                {
                    this.agent_panel.transcript_focus.focus(window, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &FindInAgent, window, cx| {
                this.open_agent_find(window, cx);
            }))
            .on_action(cx.listener(|this, _: &InputSearch, window, cx| {
                this.open_agent_find(window, cx);
            }))
            .on_action(cx.listener(|this, _: &FindNextMatch, _, cx| {
                this.step_agent_find_match(false, cx);
            }))
            .on_action(cx.listener(|this, _: &FindPreviousMatch, _, cx| {
                this.step_agent_find_match(true, cx);
            }))
            .on_action(cx.listener(|this, _: &InputEscape, window, cx| {
                let tv = this.agent_panel.transcript_view.clone();
                if tv.read(cx).search_is_open(cx) {
                    super::AgentTranscriptView::dismiss_find(&tv, window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .bg(colors.bg)
            .overflow_hidden()
            .when(accepts_drop, |panel| {
                panel
                    .can_drop(move |value, _, cx| {
                        if let Some(drag) = value.downcast_ref::<TreeDrag>() {
                            return drop_workspace
                                .read_with(cx, |this, _| this.accepts_agent_tree_drag(drag))
                                .unwrap_or(false);
                        }
                        if let Some(drag) = value.downcast_ref::<TabDrag>() {
                            return drop_workspace
                                .read_with(cx, |this, _| {
                                    this.accepts_agent_tab_drag(drag, drop_workspace.entity_id())
                                })
                                .unwrap_or(false);
                        }
                        if let Some(paths) = value.downcast_ref::<ExternalPaths>() {
                            return !paths.paths().is_empty()
                                && drop_workspace
                                    .read_with(cx, |this, _| this.accepts_agent_drop())
                                    .unwrap_or(false);
                        }
                        false
                    })
                    .drag_over::<TreeDrag>(move |style, _, _, _| {
                        style.bg(colors.accent.opacity(0.08))
                    })
                    .drag_over::<TabDrag>(move |style, _, _, _| {
                        style.bg(colors.accent.opacity(0.08))
                    })
                    .drag_over::<ExternalPaths>(move |style, _, _, _| {
                        style.bg(colors.accent.opacity(0.08))
                    })
                    .on_drop(cx.listener(|this, drag: &TreeDrag, window, cx| {
                        cx.stop_propagation();
                        this.drop_tree_path_in_agent(drag, window, cx);
                    }))
                    .on_drop(cx.listener(|this, drag: &TabDrag, window, cx| {
                        cx.stop_propagation();
                        this.drop_tab_path_in_agent(drag, window, cx);
                    }))
                    .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                        cx.stop_propagation();
                        this.drop_external_paths_in_agent(paths, window, cx);
                    }))
            })
            .child(header)
            .when_some(subagent_breadcrumb, |panel, bar| panel.child(bar))
            .child(body)
            .child(bottom_chrome)
            .into_any_element()
    }

    fn render_agent_header(
        &self,
        lean_coexisting: bool,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let session_title = self.derived_session_title();
        let running = self.agent_panel.any_session_running();
        let attention = self.agent_panel.any_session_needs_attention();
        let active_profile = self.active_agent_profile();
        let profiles = self.effective_agent_settings().effective_profiles();
        let workspace = cx.weak_entity();
        let expanded = self.session.agent_expanded == Some(true);
        let renaming = self.agent_panel.renaming_session;
        let body_size = cx.theme().font_size;
        let meta_size = (body_size - px(1.)).max(px(11.));
        let layout = self
            .session
            .agent_lean_layout
            .unwrap_or(RightInspectorLayout::Stacked);

        h_flex()
            .id("agent-header")
            .debug_selector(|| "agent-header".into())
            .w_full()
            .min_w_0()
            .h(px(36.))
            .px_2p5()
            .gap_1p5()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(colors.border.opacity(0.45))
            .bg(colors.bg)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .items_center()
                    .when(renaming, |left| {
                        left.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .debug_selector(|| "agent-session-rename-input".into())
                                .capture_action(cx.listener(|this, _: &InputEscape, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                    this.cancel_rename_agent_session(window, cx);
                                }))
                                .on_key_down(cx.listener(
                                    |this, event: &KeyDownEvent, window, cx| {
                                        if crate::workspace::vim::is_escape_key(&event.keystroke) {
                                            window.prevent_default();
                                            cx.stop_propagation();
                                            this.cancel_rename_agent_session(window, cx);
                                        }
                                    },
                                ))
                                .child(
                                    Input::new(&self.agent_panel.session_rename_input)
                                        .small()
                                        .w_full(),
                                ),
                        )
                    })
                    .when(!renaming, |left| {
                        let picker_ws = workspace.clone();
                        let trigger = quiet_button("agent-session-picker-trigger")
                            .debug_selector(|| "agent-session-picker-trigger".into())
                            .w_full()
                            .h(px(24.))
                            .px_1p5()
                            .min_w_0()
                            .justify_start()
                            .toggled(self.agent_panel.session_picker_open)
                            .tooltip(t!("agent.sessions"))
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .gap_1p5()
                                    .items_center()
                                    .when(running || attention, |row| {
                                        row.child(
                                            div().flex_shrink_0().size(px(6.)).rounded_full().bg(
                                                if attention {
                                                    colors.warning
                                                } else {
                                                    colors.accent
                                                },
                                            ),
                                        )
                                    })
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(meta_size)
                                            .font_semibold()
                                            .text_color(colors.ink)
                                            .child(session_title),
                                    )
                                    .child(div().flex_shrink_0().child(icon(
                                        IconName::ChevronDown,
                                        colors.muted,
                                        11.,
                                    ))),
                            );
                        left.child(
                            div().flex_1().min_w_0().overflow_hidden().child(
                                Popover::new("agent-session-picker")
                                    .dropdown_motion()
                                    .scrollable(false)
                                    .anchor(Anchor::TopLeft)
                                    .offset(px(6.))
                                    .p_0()
                                    .open(self.agent_panel.session_picker_open)
                                    .trigger_style(div().w_full().min_w_0().style().clone())
                                    .track_focus(
                                        &self.agent_panel.session_filter.read(cx).focus_handle(cx),
                                    )
                                    .on_open_change(cx.listener(|this, &open, window, cx| {
                                        this.set_agent_session_picker_open(open, window, cx);
                                    }))
                                    .trigger(trigger)
                                    .content(move |_: &mut PopoverState, window, cx| {
                                        let popup = cx.weak_entity();
                                        let picker_ws = picker_ws.clone();
                                        picker_ws
                                            .update(cx, |this, cx| {
                                                this.render_agent_session_picker(
                                                    picker_ws.clone(),
                                                    popup,
                                                    window,
                                                    cx,
                                                    colors,
                                                )
                                            })
                                            .unwrap_or_else(|_| div().into_any_element())
                                    }),
                            ),
                        )
                        .child({
                            let actions_ws = workspace.clone();
                            compact_icon_button(
                                "agent-session-actions",
                                IconName::Ellipsis,
                                t!("agent.session_actions"),
                            )
                            .debug_selector(|| "agent-session-actions".into())
                            .size(px(22.))
                            .flex_shrink_0()
                            .dropdown_menu_with_anchor(
                                Anchor::TopRight,
                                move |mut menu, _, cx| {
                                    menu = menu.max_h(px(300.));
                                    let Some((
                                        has_handle,
                                        running,
                                        can_fork_session,
                                        session_id,
                                        deeplink,
                                        resume_cmd,
                                        has_repo,
                                    )) = actions_ws
                                        .read_with(cx, |this, _| {
                                            (
                                                this.agent_panel.active_handle.is_some(),
                                                this.agent_panel.is_streaming_or_active(),
                                                this.agent_panel.capabilities.supports_session_fork,
                                                this.agent_panel
                                                    .snapshot
                                                    .session_id
                                                    .clone()
                                                    .filter(|s| !s.trim().is_empty()),
                                                this.agent_session_deeplink(),
                                                this.agent_resume_command(),
                                                this.repository.is_some(),
                                            )
                                        })
                                        .ok()
                                    else {
                                        return menu;
                                    };

                                    let ws_rename = actions_ws.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(t!("agent.rename_session"))
                                            .icon(IconName::Pencil)
                                            .disabled(running || !has_handle)
                                            .on_click(move |_, window, cx| {
                                                _ = ws_rename.update(cx, |this, cx| {
                                                    this.begin_rename_agent_session(window, cx);
                                                });
                                            }),
                                    );

                                    if can_fork_session && session_id.is_some() {
                                        let ws_fork = actions_ws.clone();
                                        menu = menu.item(
                                            PopupMenuItem::new(t!("agent.fork_session"))
                                                .icon(IconName::GitFork)
                                                .disabled(running)
                                                .on_click(move |_, window, cx| {
                                                    _ = ws_fork.update(cx, |this, cx| {
                                                        this.fork_current_agent_session(window, cx);
                                                    });
                                                }),
                                        );
                                    }

                                    let has_copy_items = session_id.is_some()
                                        || deeplink.is_some()
                                        || resume_cmd.is_some();
                                    if has_copy_items {
                                        menu = menu.separator();
                                        if let Some(sid) = session_id {
                                            menu = menu.item(
                                                PopupMenuItem::new(t!("agent.copy_session_id"))
                                                    .icon(IconName::Hash)
                                                    .on_click(move |_, window, cx| {
                                                        cx.write_to_clipboard(
                                                            ClipboardItem::new_string(sid.clone()),
                                                        );
                                                        toast::info(
                                                            window,
                                                            cx,
                                                            t!("agent.copied_session_id"),
                                                        );
                                                    }),
                                            );
                                        }
                                        if let Some(link) = deeplink {
                                            menu = menu.item(
                                                PopupMenuItem::new(t!("agent.copy_deeplink"))
                                                    .icon(IconName::Link2)
                                                    .on_click(move |_, window, cx| {
                                                        cx.write_to_clipboard(
                                                            ClipboardItem::new_string(link.clone()),
                                                        );
                                                        toast::info(
                                                            window,
                                                            cx,
                                                            t!("agent.copied_deeplink"),
                                                        );
                                                    }),
                                            );
                                        }
                                        if let Some(cmd) = resume_cmd {
                                            menu = menu.item(
                                                PopupMenuItem::new(t!("agent.copy_resume_command"))
                                                    .icon(IconName::Terminal)
                                                    .on_click(move |_, window, cx| {
                                                        cx.write_to_clipboard(
                                                            ClipboardItem::new_string(cmd.clone()),
                                                        );
                                                        toast::info(
                                                            window,
                                                            cx,
                                                            t!("agent.copied_resume_command"),
                                                        );
                                                    }),
                                            );
                                        }
                                    }

                                    menu = menu.separator();
                                    let ws_find = actions_ws.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(t!("agent.find_in_conversation"))
                                            .icon(IconName::Search)
                                            .action(Box::new(FindInAgent))
                                            .on_click(move |_, window, _| {
                                                let ws_find = ws_find.clone();
                                                window.on_next_frame(move |window, cx| {
                                                    _ = ws_find.update(cx, |this, cx| {
                                                        this.open_agent_find(window, cx);
                                                    });
                                                });
                                            }),
                                    );

                                    menu = menu.separator();
                                    let ws_restart = actions_ws.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(t!("agent.restart_session"))
                                            .icon(IconName::RotateCcw)
                                            .disabled(!has_repo)
                                            .on_click(move |_, window, cx| {
                                                _ = ws_restart.update(cx, |this, cx| {
                                                    this.restart_active_agent_session(window, cx);
                                                });
                                            }),
                                    );
                                    menu
                                },
                            )
                        })
                        .child(
                            compact_icon_button(
                                "agent-new-session",
                                IconName::Plus,
                                t!("agent.new_session"),
                            )
                            .debug_selector(|| "agent-new-session".into())
                            .size(px(22.))
                            .flex_shrink_0()
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.start_new_agent_session(window, cx);
                                },
                            )),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap(px(2.))
                    .items_center()
                    .child(
                        quiet_button("agent-profile-badge")
                            .debug_selector(|| "agent-profile-badge".into())
                            .h(px(22.))
                            .px_1p5()
                            .min_w_0()
                            .max_w(px(72.))
                            .label_size(meta_size)
                            .label_tooltip_on_overflow()
                            .label(active_profile.label.clone())
                            .tooltip(t!("agent.profile"))
                            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, cx| {
                                let (probes, bg_indicators): (Vec<_>, Vec<_>) = workspace
                                    .read_with(cx, |this, _| {
                                        let indicators = profiles
                                            .iter()
                                            .map(|p| this.profile_background_indicator(&p.id))
                                            .collect();
                                        (this.agent_panel.probes.clone(), indicators)
                                    })
                                    .unwrap_or_default();
                                for (idx, profile) in profiles.iter().enumerate() {
                                    let ws = workspace.clone();
                                    let id = profile.id.clone();
                                    let checked = profile.id == active_profile.id;
                                    let unavailable = probes
                                        .iter()
                                        .find(|p| p.profile_id == profile.id)
                                        .is_some_and(|p| !p.available);
                                    let label = if unavailable {
                                        format!(
                                            "{} · {}",
                                            profile.label,
                                            t!("agent.probe_unavailable")
                                        )
                                    } else {
                                        profile.label.clone()
                                    };
                                    let bg_indicator = bg_indicators.get(idx).copied().flatten();
                                    let dot_color = bg_indicator.map(|ind| match ind {
                                        super::BackgroundSessionIndicator::Attention => {
                                            colors.warning
                                        }
                                        super::BackgroundSessionIndicator::Running => colors.accent,
                                        super::BackgroundSessionIndicator::Unread => {
                                            colors.accent.opacity(0.85)
                                        }
                                        super::BackgroundSessionIndicator::Idle => {
                                            colors.muted.opacity(0.65)
                                        }
                                    });
                                    let item = if let Some(color) = dot_color {
                                        let sel_id = profile.id.clone();
                                        PopupMenuItem::element(move |_, _| {
                                            let dot_id = sel_id.clone();
                                            h_flex()
                                                .w_full()
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .child(div().truncate().child(label.clone()))
                                                .child(
                                                    div()
                                                        .debug_selector(move || {
                                                            format!("agent-profile-bg-dot:{dot_id}")
                                                        })
                                                        .flex_shrink_0()
                                                        .size(px(6.))
                                                        .rounded_full()
                                                        .bg(color),
                                                )
                                        })
                                    } else {
                                        PopupMenuItem::new(label)
                                    };
                                    menu = menu.item(item.checked(checked).on_click(
                                        move |_, window, cx| {
                                            _ = ws.update(cx, |this, cx| {
                                                this.select_agent_profile(id.clone(), window, cx);
                                            });
                                        },
                                    ));
                                }
                                menu
                            }),
                    )
                    .when(
                        lean_coexisting && layout == RightInspectorLayout::Stacked,
                        |actions| {
                            actions.child(
                                compact_icon_button(
                                    "agent-lean-layout-toggle",
                                    IconName::SquareStack,
                                    t!("agent.switch_to_tabbed"),
                                )
                                .debug_selector(|| "agent-lean-layout-toggle".into())
                                .size(px(22.))
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.session.agent_lean_layout =
                                            Some(RightInspectorLayout::Tabbed);
                                        this.session.agent_lean_active_tab =
                                            Some(RightInspectorTab::Agent);
                                        this.window_session.session_revision += 1;
                                        cx.notify();
                                    },
                                )),
                            )
                        },
                    )
                    .child(
                        compact_icon_button(
                            "agent-expand-toggle",
                            if expanded {
                                IconName::Minimize2
                            } else {
                                IconName::Maximize2
                            },
                            if expanded {
                                t!("agent.restore_width")
                            } else {
                                t!("agent.expand_width")
                            },
                        )
                        .debug_selector(|| "agent-expand-toggle".into())
                        .size(px(22.))
                        .toggled(expanded)
                        .on_click(cx.listener(|this, _, _, cx| {
                            let next = !(this.session.agent_expanded == Some(true));
                            this.session.agent_expanded = next.then_some(true);
                            this.window_session.session_revision += 1;
                            cx.notify();
                        })),
                    )
                    .child({
                        let label = shortcuts::hint(
                            t!("agent.close").as_ref(),
                            "workspace.toggle_agent",
                            cx,
                        );
                        compact_icon_button("agent-close", IconName::X, label)
                            .debug_selector(|| "agent-close".into())
                            .size(px(22.))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_agent_panel(window, cx);
                            }))
                    }),
            )
            .into_any_element()
    }

    fn render_agent_body(&self, cx: &Context<Self>, colors: Palette) -> AnyElement {
        if let Some(sub) = self.agent_panel.focused_subagent() {
            if sub.transcript.is_empty() {
                let active = sub.is_active();
                let meta_size = (cx.theme().font_size - px(1.)).max(px(11.));
                return v_flex()
                    .id("agent-subagent-empty")
                    .debug_selector(|| "agent-subagent-empty".into())
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .p_4()
                    .child(if active {
                        Spinner::new()
                            .with_size(gpui_component::Size::Small)
                            .color(colors.accent)
                            .into_any_element()
                    } else {
                        icon(IconName::Bot, colors.muted, 18.).into_any_element()
                    })
                    .child(
                        div()
                            .text_size(meta_size)
                            .text_color(colors.muted)
                            .child(if active {
                                t!("agent.subagent_empty_running")
                            } else {
                                t!("agent.subagent_empty_idle")
                            }),
                    )
                    .into_any_element();
            }

            return self
                .agent_panel
                .transcript_view
                .clone()
                .cached(div().flex_1().min_h_0().min_w_0().w_full().style().clone())
                .into_any_element();
        }

        if let Some(diagnostic) = self.render_agent_diagnostic_card(cx, colors) {
            return v_flex()
                .id("agent-transcript-area")
                .flex_1()
                .min_h_0()
                .min_w_0()
                .w_full()
                .overflow_y_scroll()
                .p_3()
                .child(diagnostic)
                .into_any_element();
        }

        if self.agent_panel.transcript.is_empty() {
            if self.agent_panel.session_loading
                || self
                    .agent_panel
                    .read_only_session
                    .as_ref()
                    .is_some_and(|r| r.refreshing)
                || (matches!(self.agent_panel.run_state, AgentRunState::Starting)
                    && self.session.agent_session_path.is_some())
            {
                return v_flex()
                    .id("agent-session-loading")
                    .debug_selector(|| "agent-session-loading".into())
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .p_4()
                    .child(
                        Spinner::new()
                            .with_size(gpui_component::Size::Small)
                            .color(colors.accent),
                    )
                    .child(
                        div()
                            .text_size((cx.theme().font_size - px(1.)).max(px(11.)))
                            .text_color(colors.muted)
                            .child(t!("agent.loading_session")),
                    )
                    .into_any_element();
            }
            return self.render_agent_empty_state(cx, colors);
        }

        self.agent_panel
            .transcript_view
            .clone()
            .cached(div().flex_1().min_h_0().min_w_0().w_full().style().clone())
            .into_any_element()
    }

    fn failed_error_detail(&self, err: &str) -> String {
        if err.trim().is_empty() {
            self.agent_panel
                .last_error
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| t!("agent.status_error").into_owned())
        } else {
            err.to_owned()
        }
    }

    fn has_agent_diagnostic(&self) -> bool {
        if self.agent_panel.remote_disconnected || self.agent_panel.remote_unsupported {
            return true;
        }
        if matches!(self.agent_panel.run_state, AgentRunState::Failed(_))
            && self.agent_panel.transcript.is_empty()
        {
            return true;
        }
        if self.agent_panel.active_handle.is_some() {
            return false;
        }
        let active_profile = self.active_agent_profile();
        let active_probe_unavailable = self
            .agent_panel
            .probes
            .iter()
            .find(|p| p.profile_id == active_profile.id)
            .is_some_and(|p| !p.available);
        self.agent_panel.probe_error.is_some()
            || active_probe_unavailable
            || self.agent_panel.last_error.is_some()
    }

    fn render_agent_error_banner(&self, cx: &Context<Self>, colors: Palette) -> Option<AnyElement> {
        if self.has_agent_diagnostic()
            || matches!(self.agent_panel.run_state, AgentRunState::Failed(_))
        {
            return None;
        }
        let error = self.agent_panel.last_error.as_ref()?;
        let meta_size = (cx.theme().font_size - px(1.)).max(px(11.));
        Some(
            h_flex()
                .id("agent-error-banner")
                .debug_selector(|| "agent-error-banner".into())
                .mx_2()
                .mb_1p5()
                .px_2p5()
                .py_2()
                .gap_2()
                .flex_shrink_0()
                .items_start()
                .rounded(px(8.))
                .bg(colors.danger.opacity(0.09))
                .child(icon(IconName::CircleAlert, colors.danger, 14.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(meta_size)
                        .text_color(colors.danger)
                        .child(error.clone()),
                )
                .child(
                    compact_icon_button(
                        "agent-error-dismiss",
                        IconName::X,
                        t!("agent.dismiss_error"),
                    )
                    .debug_selector(|| "agent-error-dismiss".into())
                    .size(px(18.))
                    .flex_shrink_0()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_agent_last_error(None, cx);
                        cx.notify();
                    })),
                )
                .into_any_element(),
        )
    }

    fn render_agent_read_only_banner(
        &self,
        cx: &Context<Self>,
        colors: Palette,
    ) -> Option<AnyElement> {
        let ro = self.agent_panel.read_only_session.as_ref()?;
        let body_size = cx.theme().font_size;
        let meta_size = (body_size - px(1.)).max(px(11.));
        let micro_size = (body_size - px(1.5)).max(px(10.5));
        let reason = ro.reason.trim();

        Some(
            v_flex()
                .id("agent-readonly-banner")
                .debug_selector(|| "agent-readonly-banner".into())
                .mx_2()
                .mb_1p5()
                .px_2p5()
                .py_2()
                .gap_1p5()
                .flex_shrink_0()
                .rounded(px(8.))
                .bg(colors.warning.opacity(0.10))
                .border_1()
                .border_color(colors.warning.opacity(0.28))
                .child(
                    v_flex()
                        .gap_0p5()
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(icon(IconName::Lock, colors.warning, 13.))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(meta_size)
                                        .font_semibold()
                                        .text_color(colors.ink)
                                        .child(t!("agent.readonly_occupied_title")),
                                ),
                        )
                        .when(!reason.is_empty(), |col| {
                            col.child(
                                div()
                                    .text_size(micro_size)
                                    .text_color(colors.muted)
                                    .child(reason.to_owned()),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_1p5()
                        .items_center()
                        .child(
                            action_button("agent-readonly-retry")
                                .debug_selector(|| "agent-readonly-retry".into())
                                .secondary()
                                .xsmall()
                                .label(t!("agent.readonly_retry"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.retry_takeover_read_only_session(window, cx);
                                })),
                        )
                        .child(
                            action_button("agent-readonly-refresh")
                                .debug_selector(|| "agent-readonly-refresh".into())
                                .secondary()
                                .xsmall()
                                .disabled(ro.refreshing)
                                .when(ro.refreshing, |btn| {
                                    btn.icon(Spinner::new().with_size(gpui_component::Size::XSmall))
                                })
                                .label(t!("agent.readonly_refresh"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.refresh_read_only_session(window, cx);
                                })),
                        )
                        .when(ro.can_fork, |row| {
                            row.child(
                                action_button("agent-readonly-fork")
                                    .debug_selector(|| "agent-readonly-fork".into())
                                    .secondary()
                                    .xsmall()
                                    .label(t!("agent.readonly_fork"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.fork_read_only_session(window, cx);
                                    })),
                            )
                        }),
                )
                .into_any_element(),
        )
    }

    fn render_agent_diagnostic_card(
        &self,
        cx: &Context<Self>,
        colors: Palette,
    ) -> Option<AnyElement> {
        let is_remote = self.repository.as_ref().is_some_and(|r| r.ssh.is_some());
        let active_profile = self.active_agent_profile();
        let active_probe = self
            .agent_panel
            .probes
            .iter()
            .find(|p| p.profile_id == active_profile.id);

        let (title, detail, can_reconnect, show_settings) = if self.agent_panel.remote_disconnected
        {
            (
                t!("agent.unavailable_title").into_owned(),
                t!("agent.remote_disconnected").into_owned(),
                true,
                false,
            )
        } else if self.agent_panel.remote_unsupported {
            (
                t!("agent.unavailable_title").into_owned(),
                t!("agent.remote_unsupported").into_owned(),
                false,
                false,
            )
        } else if self.agent_panel.active_handle.is_none()
            && let Some(err) = &self.agent_panel.probe_error
        {
            (
                t!("agent.unavailable_title").into_owned(),
                err.clone(),
                false,
                true,
            )
        } else if self.agent_panel.active_handle.is_none()
            && let Some(probe) = active_probe.filter(|p| !p.available)
        {
            let fallback = if is_remote {
                t!("agent.remote_missing").into_owned()
            } else {
                t!("agent.local_missing").into_owned()
            };
            (
                t!("agent.unavailable_title").into_owned(),
                probe.error.clone().unwrap_or(fallback),
                false,
                true,
            )
        } else if self.agent_panel.transcript.is_empty()
            && let AgentRunState::Failed(err) = &self.agent_panel.run_state
        {
            (
                t!("agent.unavailable_title").into_owned(),
                self.failed_error_detail(err),
                false,
                true,
            )
        } else if self.agent_panel.active_handle.is_none()
            && let Some(err) = &self.agent_panel.last_error
        {
            (
                t!("agent.unavailable_title").into_owned(),
                err.clone(),
                false,
                true,
            )
        } else {
            return None;
        };

        let body_size = cx.theme().font_size;
        let meta_size = (body_size - px(1.)).max(px(11.));
        let login_cmd = auth_login_command(&active_profile, &detail);

        Some(
            v_flex()
                .id("agent-diagnostic-card")
                .debug_selector(|| "agent-diagnostic-card".into())
                .w_full()
                .p_3()
                .gap_2()
                .rounded(px(10.))
                .bg(colors.soft.opacity(0.6))
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(icon(IconName::TriangleAlert, colors.warning, 15.))
                        .child(
                            div()
                                .text_size(body_size)
                                .font_semibold()
                                .text_color(colors.ink)
                                .child(title),
                        ),
                )
                .child(
                    div()
                        .text_size(meta_size)
                        .text_color(colors.muted)
                        .child(detail),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .pt_1()
                        .gap_2()
                        .when(can_reconnect, |row| {
                            row.child(
                                action_button("agent-diag-reconnect")
                                    .debug_selector(|| "agent-diag-reconnect".into())
                                    .secondary()
                                    .small()
                                    .label(t!("agent.reconnect_ssh"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.reconnect_ssh(window, cx);
                                    })),
                            )
                        })
                        .child(
                            action_button("agent-diag-retry")
                                .debug_selector(|| "agent-diag-retry".into())
                                .secondary()
                                .small()
                                .label(t!("common.retry"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.agent_panel.probed_project_key = None;
                                    this.set_agent_last_error(None, cx);
                                    if matches!(
                                        this.agent_panel.run_state,
                                        AgentRunState::Failed(_) | AgentRunState::Closed
                                    ) && this.agent_panel.active_handle.is_some()
                                    {
                                        this.restart_active_agent_session(window, cx);
                                    } else {
                                        this.ensure_agent_started(window, cx);
                                    }
                                })),
                        )
                        .when_some(login_cmd, |row, cmd| {
                            row.child(
                                copy_login_command_button("agent-diag-copy-login", cmd).small(),
                            )
                        })
                        .when(show_settings, |row| {
                            row.child(
                                action_button("agent-diag-settings")
                                    .debug_selector(|| "agent-diag-settings".into())
                                    .secondary()
                                    .small()
                                    .label(t!("agent.open_settings"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_settings(
                                            &super::super::ToggleSettings,
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                        }),
                )
                .into_any_element(),
        )
    }

    fn render_agent_status_banner(
        &self,
        cx: &Context<Self>,
        colors: Palette,
    ) -> Option<AnyElement> {
        let meta_size = (cx.theme().font_size - px(1.)).max(px(11.));
        match &self.agent_panel.run_state {
            AgentRunState::Compacting => Some(
                h_flex()
                    .id("agent-status-banner")
                    .debug_selector(|| "agent-status-banner".into())
                    .mx_2()
                    .mb_1p5()
                    .px_2p5()
                    .py_1p5()
                    .gap_2()
                    .flex_shrink_0()
                    .items_center()
                    .rounded(px(8.))
                    .bg(colors.soft.opacity(0.55))
                    .child(
                        Spinner::new()
                            .with_size(gpui_component::Size::XSmall)
                            .color(colors.accent),
                    )
                    .child(
                        div()
                            .text_size(meta_size)
                            .text_color(colors.muted)
                            .child(t!("agent.status_compacting")),
                    )
                    .into_any_element(),
            ),
            AgentRunState::Retrying {
                attempt,
                max_attempts,
                error_message,
                ..
            } => Some(
                h_flex()
                    .id("agent-status-banner")
                    .debug_selector(|| "agent-status-banner".into())
                    .mx_2()
                    .mb_1p5()
                    .px_2p5()
                    .py_1p5()
                    .gap_2()
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .rounded(px(8.))
                    .bg(colors.warning.opacity(0.10))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1p5()
                            .items_center()
                            .child(
                                Spinner::new()
                                    .with_size(gpui_component::Size::XSmall)
                                    .color(colors.warning),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(meta_size)
                                    .font_medium()
                                    .text_color(colors.ink)
                                    .child(t!(
                                        "agent.status_retrying",
                                        attempt = attempt,
                                        max = max_attempts
                                    )),
                            )
                            .when(!error_message.trim().is_empty(), |row| {
                                row.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(meta_size)
                                        .text_color(colors.muted)
                                        .child(error_message.clone()),
                                )
                            }),
                    )
                    .child(
                        action_button("agent-abort-retry")
                            .debug_selector(|| "agent-abort-retry".into())
                            .secondary()
                            .xsmall()
                            .label(t!("agent.abort_retry"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.abort_agent_retry(window, cx);
                            })),
                    )
                    .into_any_element(),
            ),
            AgentRunState::Failed(err) if !self.has_agent_diagnostic() => {
                let active_profile = self.active_agent_profile();
                let detail = self.failed_error_detail(err);
                let login_cmd = auth_login_command(&active_profile, &detail);
                Some(
                    h_flex()
                        .id("agent-status-banner")
                        .debug_selector(|| "agent-status-banner".into())
                        .mx_2()
                        .mb_1p5()
                        .px_2p5()
                        .py_1p5()
                        .gap_2()
                        .flex_shrink_0()
                        .items_center()
                        .justify_between()
                        .rounded(px(8.))
                        .bg(colors.danger.opacity(0.09))
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_1p5()
                                .items_center()
                                .child(icon(IconName::CircleAlert, colors.danger, 13.))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(meta_size)
                                        .text_color(colors.danger)
                                        .child(detail),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .gap_1p5()
                                .items_center()
                                .when_some(login_cmd, |row, cmd| {
                                    row.child(
                                        copy_login_command_button("agent-status-copy-login", cmd)
                                            .xsmall(),
                                    )
                                })
                                .child(
                                    action_button("agent-restart-session")
                                        .debug_selector(|| "agent-restart-session".into())
                                        .secondary()
                                        .xsmall()
                                        .label(t!("agent.restart_session"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.set_agent_last_error(None, cx);
                                            this.restart_active_agent_session(window, cx);
                                        })),
                                ),
                        )
                        .into_any_element(),
                )
            }
            AgentRunState::Closed if self.agent_panel.active_handle.is_some() => Some(
                h_flex()
                    .id("agent-status-banner")
                    .debug_selector(|| "agent-status-banner".into())
                    .mx_2()
                    .mb_1p5()
                    .px_2p5()
                    .py_1p5()
                    .gap_2()
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .rounded(px(8.))
                    .bg(colors.soft.opacity(0.55))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1p5()
                            .items_center()
                            .child(icon(IconName::TriangleAlert, colors.warning, 13.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(meta_size)
                                    .text_color(colors.muted)
                                    .child(t!("agent.status_closed")),
                            ),
                    )
                    .child(
                        action_button("agent-restart-session")
                            .debug_selector(|| "agent-restart-session".into())
                            .secondary()
                            .xsmall()
                            .label(t!("agent.restart_session"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_agent_last_error(None, cx);
                                this.restart_active_agent_session(window, cx);
                            })),
                    )
                    .into_any_element(),
            ),
            _ => None,
        }
    }

    fn render_agent_empty_state(&self, cx: &Context<Self>, colors: Palette) -> AnyElement {
        let profile = self.active_agent_profile();
        let probe = self
            .agent_panel
            .probes
            .iter()
            .find(|p| p.profile_id == profile.id);
        let version = probe.and_then(|p| p.version.as_deref());
        let status = if self.agent_panel.probing
            || matches!(self.agent_panel.run_state, AgentRunState::Starting)
        {
            t!("agent.status_starting").into_owned()
        } else {
            version
                .map(str::to_owned)
                .unwrap_or_else(|| profile.label.clone())
        };
        let body_size = cx.theme().font_size;
        let meta_size = (body_size - px(1.)).max(px(11.));
        let micro_size = (body_size - px(1.5)).max(px(10.5));

        let starters = [
            ("agent-starter-explain", t!("agent.starter_explain")),
            ("agent-starter-review", t!("agent.starter_review")),
            ("agent-starter-tests", t!("agent.starter_tests")),
        ];

        v_flex()
            .id("agent-empty-state")
            .debug_selector(|| "agent-empty-state".into())
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .p_4()
            .gap_3()
            .justify_center()
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(icon(IconName::Bot, colors.accent, 18.))
                            .child(
                                div()
                                    .text_size(body_size + px(1.))
                                    .font_semibold()
                                    .text_color(colors.ink)
                                    .child(t!("agent.empty_title")),
                            ),
                    )
                    .child(
                        div()
                            .text_size(meta_size)
                            .text_color(colors.muted)
                            .child(t!("agent.empty_subtitle")),
                    )
                    .child(
                        div()
                            .text_size(micro_size)
                            .text_color(colors.muted.opacity(0.85))
                            .child(format!("{} · {status}", profile.label)),
                    ),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .children(starters.into_iter().map(|(id, label)| {
                        let prompt = label.clone().into_owned();
                        quiet_button(id)
                            .debug_selector(move || id.into())
                            .w_full()
                            .justify_start()
                            .h(px(30.))
                            .px_2p5()
                            .rounded(px(8.))
                            .bg(colors.soft.opacity(0.55))
                            .label_size(meta_size)
                            .icon(
                                Icon::new(IconName::Sparkles)
                                    .size(px(12.))
                                    .text_color(colors.accent),
                            )
                            .label(label)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.send_starter_prompt(prompt.clone(), window, cx);
                            }))
                    })),
            )
            .into_any_element()
    }

    fn render_agent_context_strip(
        &self,
        cx: &Context<Self>,
        colors: Palette,
    ) -> Option<AnyElement> {
        if self.agent_panel.focused_subagent().is_some() {
            return None;
        }
        let repo = self.repository.as_ref()?;
        let mismatched_cwd = self.mismatched_agent_cwd();
        let show_for_new_session = self.agent_panel.transcript.is_empty()
            && !self.agent_panel.session_loading
            && !self.has_agent_diagnostic();
        if mismatched_cwd.is_none() && !show_for_new_session {
            return None;
        }

        let micro_size = (cx.theme().font_size - px(1.5)).max(px(10.5));
        let branch = repo.branch.trim();
        let repo_root_display = crate::paths::display(&repo.root);

        if let Some(agent_cwd) = mismatched_cwd {
            let agent_cwd_name = file_name(agent_cwd).to_owned();
            let agent_cwd_display = crate::paths::display(agent_cwd);
            let tooltip_text = t!(
                "agent.cwd_mismatch_tooltip",
                agent_cwd = agent_cwd_display,
                repo_root = repo_root_display
            )
            .into_owned();
            let current_label = if branch.is_empty() {
                repo.name.clone()
            } else {
                branch.to_owned()
            };
            let current_icon = if branch.is_empty() {
                IconName::FolderGit2
            } else {
                IconName::GitBranch
            };

            return Some(
                h_flex()
                    .id("agent-context-strip")
                    .debug_selector(|| "agent-context-strip-mismatch".into())
                    .mx_2()
                    .mb_1p5()
                    .px_2p5()
                    .py_1()
                    .gap_2()
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .rounded(px(8.))
                    .bg(colors.warning.opacity(0.10))
                    .border_1()
                    .border_color(colors.warning.opacity(0.28))
                    .managed_tooltip_at(Placement::Top, move |window, cx| {
                        let text = tooltip_text.clone();
                        Tooltip::element(move |_, _| {
                            div()
                                .debug_selector(|| "agent-context-strip-tooltip".into())
                                .child(text.clone())
                        })
                        .build(window, cx)
                    })
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1p5()
                            .items_center()
                            .child(icon(IconName::TriangleAlert, colors.warning, 11.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(micro_size)
                                    .font_medium()
                                    .text_color(colors.ink)
                                    .child(t!("agent.cwd_mismatch_label", cwd = agent_cwd_name)),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .max_w(px(120.))
                            .gap_1()
                            .items_center()
                            .child(icon(current_icon, colors.muted, 10.))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(micro_size)
                                    .text_color(colors.muted)
                                    .child(current_label),
                            ),
                    )
                    .into_any_element(),
            );
        }

        let is_remote = repo.ssh.is_some();
        let tooltip_text = repo_root_display;
        Some(
            h_flex()
                .id("agent-context-strip")
                .debug_selector(|| "agent-context-strip".into())
                .mx_2()
                .mb_1p5()
                .px_2p5()
                .py_1()
                .gap_2()
                .flex_shrink_0()
                .items_center()
                .justify_between()
                .rounded(px(8.))
                .bg(colors.soft.opacity(0.45))
                .border_1()
                .border_color(colors.border.opacity(0.35))
                .managed_tooltip_at(Placement::Top, move |window, cx| {
                    let text = tooltip_text.clone();
                    Tooltip::element(move |_, _| {
                        div()
                            .debug_selector(|| "agent-context-strip-tooltip".into())
                            .child(text.clone())
                    })
                    .build(window, cx)
                })
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1p5()
                        .items_center()
                        .child(icon(IconName::FolderGit2, colors.muted, 11.))
                        .child(
                            div()
                                .flex_shrink_0()
                                .max_w(px(150.))
                                .truncate()
                                .text_size(micro_size)
                                .font_medium()
                                .text_color(colors.ink.opacity(0.88))
                                .child(repo.name.clone()),
                        )
                        .when(!branch.is_empty(), |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(micro_size)
                                    .text_color(colors.muted.opacity(0.6))
                                    .child("·"),
                            )
                            .child(icon(IconName::GitBranch, colors.muted, 11.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(micro_size)
                                    .text_color(colors.muted)
                                    .child(branch.to_owned()),
                            )
                        }),
                )
                .when(is_remote, |row| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .px_1()
                            .py(px(0.5))
                            .rounded(px(4.))
                            .bg(colors.soft)
                            .text_size((micro_size - px(0.5)).max(px(9.5)))
                            .text_color(colors.muted)
                            .child("SSH"),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_agent_extension_statuses(
        &self,
        cx: &Context<Self>,
        colors: Palette,
    ) -> Option<AnyElement> {
        if self.agent_panel.extension_statuses.is_empty() {
            return None;
        }
        let micro_size = (cx.theme().font_size - px(1.5)).max(px(10.5));
        Some(
            h_flex()
                .id("agent-extension-status-strip")
                .debug_selector(|| "agent-extension-status-strip".into())
                .mx_2()
                .mb_1p5()
                .px_2p5()
                .py_1()
                .gap_2()
                .flex_wrap()
                .flex_shrink_0()
                .rounded(px(8.))
                .bg(colors.soft.opacity(0.45))
                .children(
                    self.agent_panel
                        .extension_statuses
                        .iter()
                        .map(|(key, val)| {
                            div()
                                .text_size(micro_size)
                                .text_color(colors.muted)
                                .child(format!("{key}: {val}"))
                        }),
                )
                .into_any_element(),
        )
    }

    fn render_agent_subagent_breadcrumb(
        &self,
        cx: &Context<Self>,
        colors: Palette,
    ) -> Option<AnyElement> {
        let sub = self.agent_panel.focused_subagent()?;
        let chain = self.subagent_breadcrumb_chain();
        let parent_target = chain
            .len()
            .checked_sub(2)
            .and_then(|idx| chain.get(idx))
            .and_then(|(id, _)| id.clone());
        let active = sub.is_active();
        let can_cancel = sub.info.capabilities.can_cancel;
        let abort_in_flight = sub.abort_in_flight;
        let sub_id = sub.info.session_id.clone();

        let meta_size = (cx.theme().font_size - px(1.)).max(px(11.));
        let micro_size = (cx.theme().font_size - px(1.5)).max(px(10.5));
        let (status_label, status_color) = match &sub.info.state {
            SubagentState::Running => (t!("agent.subagent_status_running"), colors.accent),
            SubagentState::RequiresAction => {
                (t!("agent.subagent_status_requires_action"), colors.warning)
            }
            SubagentState::Idle {
                stop_reason: Some(reason),
                ..
            } if reason == "cancelled" => (t!("agent.subagent_status_cancelled"), colors.muted),
            SubagentState::Idle {
                error_message: Some(_),
                ..
            } => (t!("agent.subagent_status_idle"), colors.danger),
            SubagentState::Idle { .. } | SubagentState::Unknown => {
                (t!("agent.subagent_status_idle"), colors.muted)
            }
        };

        let last_idx = chain.len().saturating_sub(1);

        Some(
            h_flex()
                .id("agent-subagent-breadcrumb")
                .debug_selector(|| "agent-subagent-breadcrumb".into())
                .w_full()
                .min_w_0()
                .px_2p5()
                .py_1()
                .gap_1p5()
                .items_center()
                .flex_shrink_0()
                .bg(colors.soft.opacity(0.45))
                .border_b_1()
                .border_color(colors.border.opacity(0.75))
                .child(
                    compact_icon_button(
                        "agent-subagent-back",
                        IconName::ArrowLeft,
                        t!("agent.subagent_back"),
                    )
                    .debug_selector(|| "agent-subagent-back".into())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.exit_subagent_view(parent_target.clone(), window, cx);
                    })),
                )
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .items_center()
                        .overflow_hidden()
                        .children(chain.into_iter().enumerate().map(
                            |(idx, (target_id, label))| {
                                let label = collapse_single_line(&label);
                                let is_current = idx == last_idx;
                                let sep = (idx > 0)
                                    .then(|| icon(IconName::ChevronRight, colors.muted, 11.));
                                h_flex()
                                    .min_w_0()
                                    .gap_1()
                                    .items_center()
                                    .when_some(sep, |row, s| row.child(s))
                                    .child(if is_current {
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(meta_size)
                                            .font_semibold()
                                            .text_color(colors.ink)
                                            .child(label)
                                            .into_any_element()
                                    } else {
                                        let click_target = target_id.clone();
                                        let selector = format!(
                                            "agent-breadcrumb-item:{}",
                                            target_id.as_deref().unwrap_or("root")
                                        );
                                        div()
                                            .id(SharedString::from(selector.clone()))
                                            .debug_selector(move || selector.clone())
                                            .min_w_0()
                                            .max_w(px(140.))
                                            .truncate()
                                            .px_1()
                                            .rounded(px(4.))
                                            .cursor_pointer()
                                            .hover(|s| s.bg(colors.hover))
                                            .text_size(meta_size)
                                            .text_color(colors.muted)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.exit_subagent_view(
                                                    click_target.clone(),
                                                    window,
                                                    cx,
                                                );
                                            }))
                                            .child(label)
                                            .into_any_element()
                                    })
                            },
                        )),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_1()
                        .items_center()
                        .when(
                            active && matches!(sub.info.state, SubagentState::Running),
                            |row| row.child(Spinner::new().with_size(gpui_component::Size::XSmall)),
                        )
                        .child(
                            div()
                                .text_size(micro_size)
                                .text_color(status_color)
                                .child(status_label),
                        ),
                )
                .when(can_cancel && active, |row| {
                    let cancel_sid = sub_id.clone();
                    row.child(
                        action_button("agent-subagent-header-cancel")
                            .debug_selector(|| "agent-subagent-header-cancel".into())
                            .danger()
                            .xsmall()
                            .h(px(20.))
                            .disabled(abort_in_flight)
                            .label(t!("agent.subagent_cancel"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.cancel_subagent(cancel_sid.clone(), cx);
                            })),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_agent_subagent_readonly_banner(
        &self,
        cx: &Context<Self>,
        colors: Palette,
    ) -> Option<AnyElement> {
        let sub = self.agent_panel.focused_subagent()?;
        if sub.info.capabilities.can_prompt {
            return None;
        }
        let meta_size = (cx.theme().font_size - px(1.)).max(px(11.));
        let active = sub.is_active();
        let can_cancel = sub.info.capabilities.can_cancel;
        let abort_in_flight = sub.abort_in_flight;
        let cancel_sid = sub.info.session_id.clone();

        Some(
            h_flex()
                .id("agent-subagent-readonly-banner")
                .debug_selector(|| "agent-subagent-readonly-banner".into())
                .mx_2()
                .mb_1p5()
                .px_2p5()
                .py_1p5()
                .gap_2()
                .items_center()
                .flex_shrink_0()
                .rounded(px(8.))
                .bg(colors.soft.opacity(0.6))
                .border_1()
                .border_color(colors.border)
                .child(icon(IconName::Bot, colors.muted, 13.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(meta_size)
                        .text_color(colors.muted)
                        .child(t!("agent.subagent_readonly_banner")),
                )
                .when(can_cancel && active, |row| {
                    row.child(
                        action_button("agent-subagent-banner-cancel")
                            .debug_selector(|| "agent-subagent-banner-cancel".into())
                            .danger()
                            .xsmall()
                            .h(px(22.))
                            .disabled(abort_in_flight)
                            .label(t!("agent.subagent_cancel"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.cancel_subagent(cancel_sid.clone(), cx);
                            })),
                    )
                })
                .child(
                    action_button("agent-subagent-return-main")
                        .debug_selector(|| "agent-subagent-return-main".into())
                        .secondary()
                        .xsmall()
                        .h(px(22.))
                        .label(t!("agent.subagent_return_main"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.exit_subagent_view(None, window, cx);
                        })),
                )
                .into_any_element(),
        )
    }

    fn visible_strip_subagents(&self) -> Vec<&SubagentViewState> {
        let focused_sid = self.agent_panel.focused_subagent_id.as_deref();
        let root_sid = self.agent_panel.snapshot.session_id.as_deref();
        self.agent_panel
            .subagent_order
            .iter()
            .filter_map(|sid| self.agent_panel.subagents.get(sid))
            .filter(|sub| match focused_sid {
                Some(parent_id) => sub.info.parent_session_id == parent_id,
                None => {
                    sub.info.parent_session_id.is_empty()
                        || root_sid.is_some_and(|r| sub.info.parent_session_id == r)
                        || !self
                            .agent_panel
                            .subagents
                            .contains_key(&sub.info.parent_session_id)
                }
            })
            .collect()
    }

    fn collapsed_ticker_scope_key(&self) -> String {
        let root = self
            .agent_panel
            .snapshot
            .session_id
            .as_deref()
            .unwrap_or("");
        let focused = self
            .agent_panel
            .focused_subagent_id
            .as_deref()
            .unwrap_or("");
        format!("{root}|{focused}")
    }

    fn collapsed_plan_ticker_state(&self) -> (bool, String, Vec<CollapsedStatusItem>) {
        let (entries, collapsed) = match self.agent_panel.focused_subagent() {
            Some(sub) => (&sub.plan_entries, sub.plan_collapsed),
            None => (
                &self.agent_panel.plan_entries,
                self.agent_panel.plan_collapsed,
            ),
        };
        let scope_key = self.collapsed_ticker_scope_key();
        if !collapsed || entries.is_empty() {
            return (false, scope_key, Vec::new());
        }

        let in_progress: Vec<CollapsedStatusItem> = entries
            .iter()
            .filter(|entry| entry.status == "in_progress")
            .map(|entry| {
                let text = SharedString::from(collapse_single_line(&entry.content));
                CollapsedStatusItem {
                    key: SharedString::from(entry.content.clone()),
                    primary: text,
                    secondary: None,
                    kind: CollapsedStatusKind::Running,
                }
            })
            .collect();
        if !in_progress.is_empty() {
            return (true, scope_key, in_progress);
        }

        if let Some(failed) = entries.iter().find(|entry| entry.status == "failed") {
            let text = SharedString::from(collapse_single_line(&failed.content));
            return (
                true,
                scope_key,
                vec![CollapsedStatusItem {
                    key: SharedString::from(failed.content.clone()),
                    primary: text,
                    secondary: None,
                    kind: CollapsedStatusKind::Error,
                }],
            );
        }

        let completed = entries
            .iter()
            .filter(|entry| matches!(entry.status.as_str(), "completed" | "done"))
            .count();
        if completed < entries.len()
            && let Some(pending) = entries.iter().find(|entry| {
                !matches!(
                    entry.status.as_str(),
                    "completed" | "done" | "in_progress" | "failed" | "skipped"
                )
            })
        {
            let text = SharedString::from(collapse_single_line(&pending.content));
            return (
                true,
                scope_key,
                vec![CollapsedStatusItem {
                    key: SharedString::from(pending.content.clone()),
                    primary: text,
                    secondary: None,
                    kind: CollapsedStatusKind::Pending,
                }],
            );
        }

        (true, scope_key, Vec::new())
    }

    fn collapsed_subagents_ticker_state(&self) -> (bool, String, Vec<CollapsedStatusItem>) {
        let scope_key = self.collapsed_ticker_scope_key();
        let collapsed = self.agent_panel.subagents_strip_collapsed;
        let children = self.visible_strip_subagents();
        if !collapsed || children.is_empty() {
            return (false, scope_key, Vec::new());
        }

        let mut active: Vec<CollapsedStatusItem> = Vec::new();
        let mut attention: Vec<CollapsedStatusItem> = Vec::new();
        for sub in &children {
            if !sub.is_active() {
                continue;
            }
            let primary = SharedString::from(collapse_single_line(&sub.display_title()));
            let secondary = sub
                .latest_activity
                .as_deref()
                .map(collapse_single_line)
                .filter(|s| !s.is_empty())
                .map(SharedString::from);
            let is_attention = matches!(sub.info.state, SubagentState::RequiresAction);
            let item = CollapsedStatusItem {
                key: SharedString::from(sub.info.session_id.clone()),
                primary,
                secondary,
                kind: if is_attention {
                    CollapsedStatusKind::Attention
                } else {
                    CollapsedStatusKind::Running
                },
            };
            if is_attention {
                attention.push(item);
            } else {
                active.push(item);
            }
        }
        if !attention.is_empty() || !active.is_empty() {
            attention.extend(active);
            return (true, scope_key, attention);
        }

        if let Some((sub, err)) = children
            .iter()
            .find_map(|sub| subagent_error_message(sub).map(|err| (*sub, err)))
        {
            let primary = SharedString::from(collapse_single_line(&sub.display_title()));
            let secondary = Some(collapse_single_line(err))
                .filter(|s| !s.is_empty())
                .map(SharedString::from);
            return (
                true,
                scope_key,
                vec![CollapsedStatusItem {
                    key: SharedString::from(sub.info.session_id.clone()),
                    primary,
                    secondary,
                    kind: CollapsedStatusKind::Error,
                }],
            );
        }

        (true, scope_key, Vec::new())
    }

    fn render_agent_subagents_strip(
        &self,
        chrome: WeakEntity<AgentBottomChromeView>,
        ticker: Option<CollapsedTickerRenderFrame>,
        cx: &Context<Self>,
        colors: Palette,
    ) -> Option<AnyElement> {
        let children = self.visible_strip_subagents();

        if children.is_empty() {
            return None;
        }

        let total = children.len();
        let running = children.iter().filter(|s| s.is_active()).count();
        let has_attention = children
            .iter()
            .any(|s| matches!(s.info.state, SubagentState::RequiresAction));
        let has_error = children.iter().any(|s| subagent_error_message(s).is_some());
        let collapsed = self.agent_panel.subagents_strip_collapsed;
        let meta_size = (cx.theme().font_size - px(1.)).max(px(11.));
        let micro_size = (cx.theme().font_size - px(1.5)).max(px(10.5));
        let slot_height = px(COLLAPSED_TICKER_HEIGHT);
        let has_ticker = collapsed && ticker.is_some();
        let header_label = if running > 0 {
            if collapsed {
                t!(
                    "agent.subagents_strip_running_compact",
                    running = running,
                    total = total
                )
            } else {
                t!(
                    "agent.subagents_strip_running",
                    running = running,
                    total = total
                )
            }
        } else {
            t!("agent.subagents_strip_count", total = total)
        };
        let header_icon = if collapsed && has_attention {
            icon(IconName::CircleAlert, colors.warning, 12.).into_any_element()
        } else if collapsed && running > 0 {
            Spinner::new()
                .with_size(gpui_component::Size::XSmall)
                .color(colors.accent)
                .into_any_element()
        } else if collapsed && has_error {
            icon(IconName::TriangleAlert, colors.danger, 12.).into_any_element()
        } else {
            icon(IconName::Bot, colors.accent, 12.).into_any_element()
        };

        Some(
            v_flex()
                .id("agent-subagents-strip")
                .debug_selector(|| "agent-subagents-strip".into())
                .mx_2()
                .mb_1p5()
                .rounded(px(8.))
                .overflow_hidden()
                .bg(colors.soft.opacity(0.5))
                .border_1()
                .border_color(colors.border.opacity(0.4))
                .flex_shrink_0()
                .child(
                    h_flex()
                        .id("agent-subagents-toggle")
                        .debug_selector(|| "agent-subagents-toggle".into())
                        .min_h(px(28.))
                        .px_2p5()
                        .py(px(3.))
                        .gap_1p5()
                        .items_center()
                        .when(collapsed, |hdr| hdr.rounded(px(7.)))
                        .when(!collapsed, |hdr| hdr.rounded_t(px(7.)))
                        .cursor_pointer()
                        .hover(|s| s.bg(colors.hover))
                        .on_hover(move |hovered, _, cx| {
                            _ = chrome.update(cx, |view, cx| {
                                view.set_ticker_hovered(
                                    CollapsedTickerSlot::Subagents,
                                    *hovered,
                                    cx,
                                );
                            });
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.agent_panel.subagents_strip_collapsed =
                                !this.agent_panel.subagents_strip_collapsed;
                            cx.notify();
                        }))
                        .child(icon(
                            if collapsed {
                                IconName::ChevronRight
                            } else {
                                IconName::ChevronDown
                            },
                            colors.muted,
                            11.,
                        ))
                        .child(header_icon)
                        .child(
                            div()
                                .when(has_ticker, |el| el.flex_shrink_0().whitespace_nowrap())
                                .when(!has_ticker, |el| el.flex_1().min_w_0())
                                .text_size(meta_size)
                                .line_height(slot_height)
                                .font_medium()
                                .text_color(colors.ink)
                                .child(header_label),
                        )
                        .when_some(ticker.as_ref().filter(|_| collapsed), |hdr, frame| {
                            hdr.child(render_collapsed_status_ticker(
                                "agent-subagents-collapsed-status",
                                "agent-subagents-ticker-counter",
                                frame,
                                meta_size,
                                colors,
                            ))
                        }),
                )
                .when(!collapsed, |strip| {
                    strip.child(
                        v_flex()
                            .id("agent-subagents-entries")
                            .debug_selector(|| "agent-subagents-entries".into())
                            .max_h(px(140.))
                            .overflow_y_scroll()
                            .px_2p5()
                            .pb_1p5()
                            .gap_1()
                            .children(children.into_iter().map(|sub| {
                                let sid = sub.info.session_id.clone();
                                let row_selector = format!("agent-subagent-strip-row:{sid}");
                                let cancel_selector = format!("agent-subagent-strip-cancel:{sid}");
                                let click_sid = sid.clone();
                                let cancel_sid = sid.clone();
                                let active = sub.is_active();
                                let can_cancel = sub.info.capabilities.can_cancel;
                                let abort_in_flight = sub.abort_in_flight;
                                let status_icon = match &sub.info.state {
                                    SubagentState::Running => Spinner::new()
                                        .with_size(gpui_component::Size::XSmall)
                                        .into_any_element(),
                                    SubagentState::RequiresAction => {
                                        icon(IconName::CircleAlert, colors.warning, 12.)
                                            .into_any_element()
                                    }
                                    SubagentState::Idle {
                                        error_message: Some(_),
                                        ..
                                    } => icon(IconName::TriangleAlert, colors.danger, 12.)
                                        .into_any_element(),
                                    SubagentState::Idle {
                                        stop_reason: Some(reason),
                                        ..
                                    } if reason == "cancelled" => {
                                        icon(IconName::X, colors.muted, 12.).into_any_element()
                                    }
                                    SubagentState::Idle { .. } => {
                                        icon(IconName::Check, colors.accent, 12.).into_any_element()
                                    }
                                    SubagentState::Unknown => {
                                        icon(IconName::Bot, colors.muted, 12.).into_any_element()
                                    }
                                };
                                let display_title = collapse_single_line(&sub.display_title());
                                let subtitle = match &sub.info.state {
                                    SubagentState::Idle {
                                        error_message: Some(err),
                                        ..
                                    } => Some(err.as_str()),
                                    _ => sub.latest_activity.as_deref(),
                                }
                                .map(collapse_single_line)
                                .filter(|s| !s.is_empty());
                                let has_subtitle = subtitle.is_some();

                                h_flex()
                                    .id(SharedString::from(row_selector.clone()))
                                    .debug_selector(move || row_selector.clone())
                                    .w_full()
                                    .min_w_0()
                                    .px_2()
                                    .py_1()
                                    .gap_1p5()
                                    .items_center()
                                    .rounded(px(6.))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(colors.hover))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.focus_subagent(click_sid.clone(), window, cx);
                                    }))
                                    .child(status_icon)
                                    .child(
                                        div()
                                            .min_w_0()
                                            .when(!has_subtitle, |el| el.flex_1())
                                            .when(has_subtitle, |el| el.max_w(px(170.)))
                                            .truncate()
                                            .text_size(micro_size)
                                            .font_medium()
                                            .text_color(colors.ink)
                                            .child(display_title),
                                    )
                                    .when_some(subtitle, |row, line| {
                                        row.child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(micro_size)
                                                .text_color(colors.muted)
                                                .child(line),
                                        )
                                    })
                                    .when(can_cancel && active, |row| {
                                        row.child(
                                            compact_icon_button(
                                                SharedString::from(cancel_selector.clone()),
                                                IconName::Square,
                                                t!("agent.subagent_cancel"),
                                            )
                                            .debug_selector(move || cancel_selector.clone())
                                            .size(px(18.))
                                            .disabled(abort_in_flight)
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation()
                                            })
                                            .on_click(
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.cancel_subagent(cancel_sid.clone(), cx);
                                                }),
                                            ),
                                        )
                                    })
                                    .child(icon(IconName::ChevronRight, colors.muted, 11.))
                            })),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_agent_plan_strip(
        &self,
        chrome: WeakEntity<AgentBottomChromeView>,
        ticker: Option<CollapsedTickerRenderFrame>,
        cx: &Context<Self>,
        colors: Palette,
    ) -> Option<AnyElement> {
        let focused_sid = self.agent_panel.focused_subagent_id.clone();
        let (entries, collapsed) = match self.agent_panel.focused_subagent() {
            Some(sub) => (&sub.plan_entries, sub.plan_collapsed),
            None => (
                &self.agent_panel.plan_entries,
                self.agent_panel.plan_collapsed,
            ),
        };
        if entries.is_empty() {
            return None;
        }
        let completed = entries
            .iter()
            .filter(|e| matches!(e.status.as_str(), "completed" | "done"))
            .count();
        let has_in_progress = entries.iter().any(|e| e.status == "in_progress");
        let has_failed = entries.iter().any(|e| e.status == "failed");
        let total = entries.len();
        let all_completed = completed == total;
        let font_size = cx.theme().font_size;
        let meta_size = (font_size - px(1.)).max(px(11.));
        let slot_height = px(COLLAPSED_TICKER_HEIGHT);
        let row_line_height = (font_size * 1.4).max(px(16.));
        let collapsed_status_icon = if collapsed {
            if has_in_progress {
                Some(
                    Spinner::new()
                        .with_size(gpui_component::Size::XSmall)
                        .color(colors.accent)
                        .into_any_element(),
                )
            } else if has_failed {
                Some(icon(IconName::X, colors.danger, 11.).into_any_element())
            } else if all_completed {
                Some(icon(IconName::Check, cx.theme().success, 11.).into_any_element())
            } else {
                None
            }
        } else {
            None
        };

        Some(
            v_flex()
                .id("agent-plan-strip")
                .debug_selector(|| "agent-plan-strip".into())
                .mx_2()
                .mb_1p5()
                .rounded(px(8.))
                .overflow_hidden()
                .bg(colors.soft.opacity(0.5))
                .border_1()
                .border_color(colors.border.opacity(0.4))
                .flex_shrink_0()
                .child(
                    h_flex()
                        .id("agent-plan-toggle")
                        .debug_selector(|| "agent-plan-toggle".into())
                        .min_h(px(28.))
                        .px_2p5()
                        .py(px(3.))
                        .gap_1p5()
                        .items_center()
                        .when(collapsed, |hdr| hdr.rounded(px(7.)))
                        .when(!collapsed, |hdr| hdr.rounded_t(px(7.)))
                        .cursor_pointer()
                        .hover(|s| s.bg(colors.hover))
                        .on_hover(move |hovered, _, cx| {
                            _ = chrome.update(cx, |view, cx| {
                                view.set_ticker_hovered(CollapsedTickerSlot::Plan, *hovered, cx);
                            });
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(sid) = focused_sid.as_deref() {
                                if let Some(sub) = this.agent_panel.subagents.get_mut(sid) {
                                    sub.plan_collapsed = !sub.plan_collapsed;
                                }
                            } else {
                                this.agent_panel.plan_collapsed = !this.agent_panel.plan_collapsed;
                            }
                            cx.notify();
                        }))
                        .child(icon(
                            if collapsed {
                                IconName::ChevronRight
                            } else {
                                IconName::ChevronDown
                            },
                            colors.muted,
                            11.,
                        ))
                        .when_some(collapsed_status_icon, |hdr, glyph| hdr.child(glyph))
                        .child(
                            div()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .text_size(meta_size)
                                .line_height(slot_height)
                                .font_medium()
                                .text_color(colors.ink)
                                .child(t!(
                                    "agent.plan_progress",
                                    completed = completed,
                                    total = total
                                )),
                        )
                        .when_some(ticker.as_ref().filter(|_| collapsed), |hdr, frame| {
                            hdr.child(render_collapsed_status_ticker(
                                "agent-plan-collapsed-status",
                                "agent-plan-ticker-counter",
                                frame,
                                meta_size,
                                colors,
                            ))
                        }),
                )
                .when(!collapsed, |strip| {
                    strip.child(
                        v_flex()
                            .id("agent-plan-entries")
                            .debug_selector(|| "agent-plan-entries".into())
                            .max_h(px(130.))
                            .overflow_y_scroll()
                            .px_2p5()
                            .pb_1p5()
                            .gap_1()
                            .children(entries.iter().map(|entry| {
                                let status_glyph = match entry.status.as_str() {
                                    "completed" | "done" => {
                                        icon(IconName::Check, cx.theme().success, 11.)
                                            .into_any_element()
                                    }
                                    "in_progress" => Spinner::new()
                                        .with_size(gpui_component::Size::XSmall)
                                        .color(colors.accent)
                                        .into_any_element(),
                                    "failed" => {
                                        icon(IconName::X, colors.danger, 11.).into_any_element()
                                    }
                                    "skipped" => div()
                                        .w(px(7.))
                                        .h(px(1.5))
                                        .rounded_full()
                                        .bg(colors.muted)
                                        .into_any_element(),
                                    _ => div()
                                        .size(px(7.))
                                        .rounded_full()
                                        .border_1()
                                        .border_color(colors.muted)
                                        .into_any_element(),
                                };
                                let status_icon = div()
                                    .w(px(12.))
                                    .h(row_line_height)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .flex_shrink_0()
                                    .child(status_glyph);
                                h_flex().gap_1p5().items_start().child(status_icon).child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(font_size)
                                        .line_height(row_line_height)
                                        .text_color(match entry.status.as_str() {
                                            "completed" | "done" | "skipped" => colors.muted,
                                            "failed" => colors.danger,
                                            _ => colors.ink,
                                        })
                                        .child(entry.content.clone()),
                                )
                            })),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_agent_widgets(
        &self,
        placement: WidgetPlacement,
        cx: &Context<Self>,
        colors: Palette,
    ) -> Option<AnyElement> {
        let widgets: Vec<_> = self
            .agent_panel
            .extension_widgets
            .values()
            .filter(|w| w.placement == placement && !w.lines.is_empty())
            .collect();
        if widgets.is_empty() {
            return None;
        }
        let meta_size = (cx.theme().font_size - px(1.)).max(px(11.));
        Some(
            v_flex()
                .mx_2()
                .mb_1p5()
                .px_2p5()
                .py_1p5()
                .gap_1()
                .flex_shrink_0()
                .rounded(px(8.))
                .bg(colors.soft.opacity(0.45))
                .children(widgets.into_iter().map(|widget| {
                    v_flex().gap_0p5().children(widget.lines.iter().map(|line| {
                        div()
                            .text_size(meta_size)
                            .text_color(colors.ink)
                            .child(line.clone())
                    }))
                }))
                .into_any_element(),
        )
    }

    fn render_agent_interaction_bar(
        &self,
        _window: &Window,
        cx: &Context<Self>,
        colors: Palette,
    ) -> Option<AnyElement> {
        let req = self.agent_panel.pending_interaction.as_ref()?;
        let queue_total = self.agent_panel.total_pending_interactions();
        let micro_size = (cx.theme().font_size - px(1.5)).max(px(10.5));
        let render_queue_pill = || {
            div()
                .debug_selector(|| "agent-interaction-queue-count".into())
                .flex_shrink_0()
                .px_1p5()
                .py(px(1.))
                .rounded(px(5.))
                .bg(colors.accent.opacity(0.14))
                .text_size(micro_size)
                .font_medium()
                .text_color(colors.accent)
                .child(t!(
                    "agent.interaction_queue_count",
                    current = 1,
                    total = queue_total
                ))
        };
        let cancel_id = super::interaction_request_id(req).to_owned();

        let bar = match req {
            InteractionRequest::Confirm {
                id, title, message, ..
            } => {
                let confirm_id = id.clone();
                let reject_id = id.clone();
                let key_confirm_id = id.clone();
                let key_cancel_id = id.clone();
                v_flex()
                    .id("agent-interaction-bar")
                    .debug_selector(|| "agent-interaction-bar".into())
                    .track_focus(&self.agent_panel.interaction_focus)
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                        let key = event.keystroke.key.as_str();
                        let unmodified = !event.keystroke.modifiers.modified();
                        if unmodified && matches!(key, "enter" | "y") {
                            cx.stop_propagation();
                            this.respond_agent_interaction(
                                InteractionResponse::Confirm {
                                    id: key_confirm_id.clone(),
                                    confirmed: true,
                                },
                                window,
                                cx,
                            );
                        } else if unmodified && key == "n" {
                            cx.stop_propagation();
                            this.respond_agent_interaction(
                                InteractionResponse::Confirm {
                                    id: key_cancel_id.clone(),
                                    confirmed: false,
                                },
                                window,
                                cx,
                            );
                        } else if crate::workspace::vim::is_escape_key(&event.keystroke) {
                            cx.stop_propagation();
                            this.respond_agent_interaction(
                                InteractionResponse::Cancel {
                                    id: key_cancel_id.clone(),
                                },
                                window,
                                cx,
                            );
                        }
                    }))
                    .mx_2()
                    .mb_1p5()
                    .p_2p5()
                    .gap_1p5()
                    .rounded(px(10.))
                    .bg(colors.soft.opacity(0.85))
                    .border_1()
                    .border_color(colors.accent.opacity(0.35))
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_1p5()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(colors.ink)
                                    .child(title.clone()),
                            )
                            .when(queue_total > 1, |hdr| hdr.child(render_queue_pill())),
                    )
                    .when(!message.is_empty(), |bar| {
                        bar.child(
                            div()
                                .text_xs()
                                .text_color(colors.muted)
                                .child(message.clone()),
                        )
                    })
                    .child(
                        h_flex()
                            .gap_2()
                            .justify_end()
                            .child(
                                action_button("agent-interaction-cancel")
                                    .debug_selector(|| "agent-interaction-cancel".into())
                                    .secondary()
                                    .small()
                                    .label(t!("agent.interaction_cancel"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.respond_agent_interaction(
                                            InteractionResponse::Confirm {
                                                id: reject_id.clone(),
                                                confirmed: false,
                                            },
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                action_button("agent-interaction-confirm")
                                    .debug_selector(|| "agent-interaction-confirm".into())
                                    .primary()
                                    .small()
                                    .label(t!("agent.interaction_confirm"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.respond_agent_interaction(
                                            InteractionResponse::Confirm {
                                                id: confirm_id.clone(),
                                                confirmed: true,
                                            },
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    )
                    .into_any_element()
            }
            InteractionRequest::Select {
                id, title, options, ..
            } => {
                let esc_id = cancel_id.clone();
                let footer_cancel_id = cancel_id.clone();
                let submit_id = id.clone();
                let key_id = id.clone();
                let key_options = options.clone();
                let selected = self
                    .agent_panel
                    .interaction_selected
                    .min(options.len().saturating_sub(1));
                let selected_value = options.get(selected).cloned();
                v_flex()
                    .id("agent-interaction-bar")
                    .debug_selector(|| "agent-interaction-bar".into())
                    .track_focus(&self.agent_panel.interaction_focus)
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                        let key = event.keystroke.key.as_str();
                        let unmodified = !event.keystroke.modifiers.modified();
                        let len = key_options.len();
                        if crate::workspace::vim::is_escape_key(&event.keystroke) {
                            cx.stop_propagation();
                            this.respond_agent_interaction(
                                InteractionResponse::Cancel { id: esc_id.clone() },
                                window,
                                cx,
                            );
                            return;
                        }
                        if !unmodified {
                            return;
                        }
                        match key {
                            "down" | "right" | "j" | "l" if len > 0 => {
                                cx.stop_propagation();
                                this.agent_panel.interaction_selected =
                                    (this.agent_panel.interaction_selected + 1) % len;
                                cx.notify();
                            }
                            "up" | "left" | "k" | "h" if len > 0 => {
                                cx.stop_propagation();
                                this.agent_panel.interaction_selected =
                                    if this.agent_panel.interaction_selected == 0 {
                                        len - 1
                                    } else {
                                        this.agent_panel.interaction_selected - 1
                                    };
                                cx.notify();
                            }
                            "enter" => {
                                cx.stop_propagation();
                                let idx = this
                                    .agent_panel
                                    .interaction_selected
                                    .min(len.saturating_sub(1));
                                if let Some(value) = key_options.get(idx).cloned() {
                                    this.respond_agent_interaction(
                                        InteractionResponse::Value {
                                            id: key_id.clone(),
                                            value,
                                        },
                                        window,
                                        cx,
                                    );
                                }
                            }
                            _ => {}
                        }
                    }))
                    .mx_2()
                    .mb_1p5()
                    .p_2p5()
                    .gap_1p5()
                    .rounded(px(10.))
                    .bg(colors.soft.opacity(0.85))
                    .border_1()
                    .border_color(colors.accent.opacity(0.35))
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_1p5()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(colors.ink)
                                    .child(title.clone()),
                            )
                            .when(queue_total > 1, |hdr| hdr.child(render_queue_pill()))
                            .child(
                                compact_icon_button(
                                    "agent-interaction-dismiss",
                                    IconName::X,
                                    t!("agent.interaction_cancel"),
                                )
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.respond_agent_interaction(
                                            InteractionResponse::Cancel {
                                                id: cancel_id.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                    },
                                )),
                            ),
                    )
                    .child(
                        v_flex()
                            .id("agent-interaction-select-options")
                            .max_h(px(260.))
                            .overflow_y_scroll()
                            .gap_1()
                            .children(options.iter().enumerate().map(|(opt_idx, option)| {
                                let is_selected = opt_idx == selected;
                                render_select_option_row(
                                    SharedString::from(format!(
                                        "agent-interaction-option:{opt_idx}"
                                    )),
                                    format!("agent-interaction-option:{opt_idx}"),
                                    option.clone(),
                                    None,
                                    is_selected,
                                    false,
                                    colors,
                                    cx.theme().button_primary_foreground,
                                    micro_size,
                                    cx.listener(move |this, _, _, cx| {
                                        this.agent_panel.interaction_selected = opt_idx;
                                        cx.notify();
                                    }),
                                )
                            })),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .justify_end()
                            .child(
                                action_button("agent-interaction-cancel")
                                    .debug_selector(|| "agent-interaction-cancel".into())
                                    .secondary()
                                    .small()
                                    .label(t!("agent.interaction_cancel"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.respond_agent_interaction(
                                            InteractionResponse::Cancel {
                                                id: footer_cancel_id.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                action_button("agent-interaction-submit")
                                    .debug_selector(|| "agent-interaction-submit".into())
                                    .primary()
                                    .small()
                                    .disabled(selected_value.is_none())
                                    .label(t!("agent.interaction_submit"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if let Some(value) = selected_value.clone() {
                                            this.respond_agent_interaction(
                                                InteractionResponse::Value {
                                                    id: submit_id.clone(),
                                                    value,
                                                },
                                                window,
                                                cx,
                                            );
                                        }
                                    })),
                            ),
                    )
                    .into_any_element()
            }
            InteractionRequest::Permission {
                id,
                source_session_id,
                source_session_title,
                title,
                detail,
                locations,
                options,
            } => {
                let esc_id = cancel_id.clone();
                let key_id = id.clone();
                let key_options = options.clone();
                let selected = self
                    .agent_panel
                    .interaction_selected
                    .min(options.len().saturating_sub(1));
                let code_font = ui_code_font(cx);
                v_flex()
                    .id("agent-interaction-bar")
                    .debug_selector(|| "agent-interaction-bar".into())
                    .track_focus(&self.agent_panel.interaction_focus)
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                        let key = event.keystroke.key.as_str();
                        let unmodified = !event.keystroke.modifiers.modified();
                        let len = key_options.len();
                        if crate::workspace::vim::is_escape_key(&event.keystroke) {
                            cx.stop_propagation();
                            this.respond_agent_interaction(
                                InteractionResponse::Cancel { id: esc_id.clone() },
                                window,
                                cx,
                            );
                            return;
                        }
                        if !unmodified {
                            return;
                        }
                        match key {
                            "down" | "right" | "j" | "l" if len > 0 => {
                                cx.stop_propagation();
                                this.agent_panel.interaction_selected =
                                    (this.agent_panel.interaction_selected + 1) % len;
                                cx.notify();
                            }
                            "up" | "left" | "k" | "h" if len > 0 => {
                                cx.stop_propagation();
                                this.agent_panel.interaction_selected =
                                    if this.agent_panel.interaction_selected == 0 {
                                        len - 1
                                    } else {
                                        this.agent_panel.interaction_selected - 1
                                    };
                                cx.notify();
                            }
                            "enter" => {
                                cx.stop_propagation();
                                let idx = this
                                    .agent_panel
                                    .interaction_selected
                                    .min(len.saturating_sub(1));
                                if let Some(option) = key_options.get(idx) {
                                    this.respond_agent_interaction(
                                        InteractionResponse::Value {
                                            id: key_id.clone(),
                                            value: option.id.clone(),
                                        },
                                        window,
                                        cx,
                                    );
                                }
                            }
                            _ => {}
                        }
                    }))
                    .mx_2()
                    .mb_1p5()
                    .p_2p5()
                    .gap_1p5()
                    .min_w_0()
                    .overflow_hidden()
                    .rounded(px(10.))
                    .bg(colors.soft.opacity(0.85))
                    .border_1()
                    .border_color(colors.accent.opacity(0.35))
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_1p5()
                            .children(self.render_interaction_subagent_badge(
                                source_session_id,
                                source_session_title,
                                cx,
                                colors,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .line_clamp(4)
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(colors.ink)
                                    .child(title.clone()),
                            )
                            .when(queue_total > 1, |hdr| hdr.child(render_queue_pill()))
                            .child(
                                compact_icon_button(
                                    "agent-interaction-dismiss",
                                    IconName::X,
                                    t!("agent.interaction_cancel"),
                                )
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.respond_agent_interaction(
                                            InteractionResponse::Cancel {
                                                id: cancel_id.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                    },
                                )),
                            ),
                    )
                    .when_some(
                        detail.as_ref().filter(|d| !d.trim().is_empty()),
                        |bar, d| {
                            bar.child(
                                div()
                                    .id("agent-permission-detail")
                                    .debug_selector(|| "agent-permission-detail".into())
                                    .w_full()
                                    .min_w_0()
                                    .max_h(px(120.))
                                    .overflow_y_scroll()
                                    .px_2()
                                    .py_1()
                                    .rounded(px(6.))
                                    .bg(colors.bg.opacity(0.6))
                                    .font_family(code_font)
                                    .text_size(micro_size)
                                    .text_color(colors.muted)
                                    .child(d.clone()),
                            )
                        },
                    )
                    .when(!locations.is_empty(), |bar| {
                        bar.child(h_flex().flex_wrap().gap_1().children(
                            locations.iter().enumerate().map(|(loc_idx, loc)| {
                                let (raw_path, line) = split_path_and_line(loc);
                                let rel_path = self.agent_display_path(Path::new(raw_path));
                                let chip_label = match line {
                                    Some(l) => format!("{}:{l}", file_name(Path::new(&rel_path))),
                                    None => file_name(Path::new(&rel_path)).to_owned(),
                                };
                                let jump_path = rel_path.clone();
                                let chip_el = h_flex()
                                    .id(SharedString::from(format!(
                                        "agent-permission-loc:{loc_idx}"
                                    )))
                                    .debug_selector(move || {
                                        format!("agent-permission-loc:{loc_idx}")
                                    })
                                    .h(px(20.))
                                    .max_w_full()
                                    .min_w_0()
                                    .px_1p5()
                                    .gap_1()
                                    .items_center()
                                    .rounded(px(5.))
                                    .bg(colors.bg.opacity(0.7))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(colors.hover))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_agent_repo_path(&jump_path, line, window, cx);
                                    }))
                                    .child(icon(IconName::FileText, colors.accent, 10.))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(micro_size)
                                            .text_color(colors.ink)
                                            .child(chip_label),
                                    );
                                attach_agent_path_hover(
                                    chip_el,
                                    cx.weak_entity(),
                                    self.repository.clone(),
                                    rel_path,
                                    line,
                                    Placement::Left,
                                )
                            }),
                        ))
                    })
                    .child(h_flex().min_w_0().flex_wrap().gap_1p5().children(
                        options.iter().enumerate().map(|(opt_idx, option)| {
                            let opt_id = id.clone();
                            let value = option.id.clone();
                            let is_selected = opt_idx == selected;
                            let btn = action_button(SharedString::from(format!(
                                "agent-interaction-option:{opt_idx}"
                            )))
                            .debug_selector(move || format!("agent-interaction-option:{opt_idx}"));
                            let btn = match option.kind {
                                PermissionOptionKind::AllowOnce => btn.primary(),
                                PermissionOptionKind::RejectOnce
                                | PermissionOptionKind::RejectAlways => btn.danger(),
                                PermissionOptionKind::AllowAlways | PermissionOptionKind::Other => {
                                    btn.secondary()
                                }
                            };
                            div()
                                .max_w_full()
                                .min_w_0()
                                .p(px(1.5))
                                .rounded(px(7.))
                                .border_2()
                                .border_color(if is_selected {
                                    colors.accent
                                } else {
                                    transparent_black()
                                })
                                .child(btn.small().label(option.label.clone()).on_click(
                                    cx.listener(move |this, _, window, cx| {
                                        this.respond_agent_interaction(
                                            InteractionResponse::Value {
                                                id: opt_id.clone(),
                                                value: value.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                    }),
                                ))
                        }),
                    ))
                    .into_any_element()
            }
            InteractionRequest::Form {
                id,
                title,
                message,
                description,
                fields,
                source_session_id,
                source_session_title,
            } => {
                let esc_action_id = cancel_id.clone();
                let esc_key_id = cancel_id.clone();
                let decline_id = id.clone();
                let footer_cancel_id = cancel_id.clone();
                let single_select_only = if fields.len() == 1 {
                    match &fields[0].kind {
                        FormFieldKind::SingleSelect { options, .. } => Some((
                            fields[0].name.clone(),
                            options
                                .iter()
                                .map(|opt| opt.value.clone())
                                .collect::<Vec<_>>(),
                        )),
                        _ => None,
                    }
                } else {
                    None
                };
                let heading = title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(message.as_str())
                    .to_owned();
                let has_explicit_title = title
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|s| !s.is_empty());
                let subtitle_message =
                    (has_explicit_title && !message.trim().is_empty() && message.trim() != heading)
                        .then(|| message.clone());
                let subtitle_description = description
                    .as_deref()
                    .map(str::trim)
                    .filter(|d| !d.is_empty() && *d != heading && *d != message.trim())
                    .map(ToOwned::to_owned);
                let form_state = self.agent_panel.interaction_form.as_ref();
                let validation_error = form_state.and_then(|f| f.validation_error.clone());
                let check_mark_color = cx.theme().button_primary_foreground;

                v_flex()
                    .id("agent-interaction-bar")
                    .debug_selector(|| "agent-interaction-bar".into())
                    .min_w_0()
                    .track_focus(&self.agent_panel.interaction_focus)
                    .capture_action(cx.listener(move |this, _: &InputEscape, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                        this.respond_agent_interaction(
                            InteractionResponse::Cancel {
                                id: esc_action_id.clone(),
                            },
                            window,
                            cx,
                        );
                    }))
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                        if crate::workspace::vim::is_escape_key(&event.keystroke) {
                            window.prevent_default();
                            cx.stop_propagation();
                            this.respond_agent_interaction(
                                InteractionResponse::Cancel {
                                    id: esc_key_id.clone(),
                                },
                                window,
                                cx,
                            );
                            return;
                        }
                        if event.keystroke.key == "enter"
                            && (event.keystroke.modifiers.platform
                                || event.keystroke.modifiers.control)
                        {
                            cx.stop_propagation();
                            this.submit_agent_form_interaction(window, cx);
                            return;
                        }
                        if let Some((field_name, option_values)) = &single_select_only
                            && !this.agent_panel_text_input_focused(window, cx)
                            && !event.keystroke.modifiers.modified()
                        {
                            let len = option_values.len();
                            match event.keystroke.key.as_str() {
                                "down" | "j" if len > 0 => {
                                    cx.stop_propagation();
                                    if let Some(form) = &mut this.agent_panel.interaction_form {
                                        let cur = form
                                            .single_select
                                            .get(field_name)
                                            .and_then(|val| {
                                                option_values.iter().position(|v| v == val)
                                            });
                                        let next = cur.map_or(0, |idx| (idx + 1) % len);
                                        form.single_select
                                            .insert(field_name.clone(), option_values[next].clone());
                                        form.validation_error = None;
                                        cx.notify();
                                    }
                                }
                                "up" | "k" if len > 0 => {
                                    cx.stop_propagation();
                                    if let Some(form) = &mut this.agent_panel.interaction_form {
                                        let cur = form
                                            .single_select
                                            .get(field_name)
                                            .and_then(|val| {
                                                option_values.iter().position(|v| v == val)
                                            });
                                        let next = cur.map_or(len - 1, |idx| {
                                            if idx == 0 { len - 1 } else { idx - 1 }
                                        });
                                        form.single_select
                                            .insert(field_name.clone(), option_values[next].clone());
                                        form.validation_error = None;
                                        cx.notify();
                                    }
                                }
                                "enter" => {
                                    cx.stop_propagation();
                                    this.submit_agent_form_interaction(window, cx);
                                }
                                _ => {}
                            }
                        }
                    }))
                    .mx_2()
                    .mb_1p5()
                    .p_2p5()
                    .gap_2()
                    .rounded(px(10.))
                    .bg(colors.soft.opacity(0.85))
                    .border_1()
                    .border_color(colors.accent.opacity(0.35))
                    .child(
                        v_flex()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .items_center()
                                    .justify_between()
                                    .gap_1p5()
                                    .children(self.render_interaction_subagent_badge(
                                        source_session_id,
                                        source_session_title,
                                        cx,
                                        colors,
                                    ))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_xs()
                                            .font_semibold()
                                            .text_color(colors.ink)
                                            .child(heading),
                                    )
                                    .when(queue_total > 1, |hdr| hdr.child(render_queue_pill()))
                                    .child(
                                        compact_icon_button(
                                            "agent-interaction-dismiss",
                                            IconName::X,
                                            t!("agent.interaction_cancel"),
                                        )
                                        .on_click(cx.listener(
                                            move |this, _, window, cx| {
                                                this.respond_agent_interaction(
                                                    InteractionResponse::Cancel {
                                                        id: cancel_id.clone(),
                                                    },
                                                    window,
                                                    cx,
                                                );
                                            },
                                        )),
                                    ),
                            )
                            .when_some(subtitle_message, |hdr, sub| {
                                hdr.child(div().text_xs().text_color(colors.muted).child(sub))
                            })
                            .when_some(subtitle_description, |hdr, desc| {
                                hdr.child(
                                    div()
                                        .text_size(micro_size)
                                        .text_color(colors.muted)
                                        .child(desc),
                                )
                            }),
                    )
                    .when(!fields.is_empty(), |card| {
                        card.child(
                            v_flex()
                                .id("agent-interaction-form-fields")
                                .w_full()
                                .min_w_0()
                                .max_h(px(320.))
                                .overflow_y_scroll()
                                .gap_2p5()
                                .children(fields.iter().enumerate().map(|(field_idx, field)| {
                                    let field_desc = field
                                        .description
                                        .as_deref()
                                        .map(str::trim)
                                        .filter(|d| !d.is_empty() && *d != field.title.trim())
                                        .map(ToOwned::to_owned);
                                    let control: AnyElement = match &field.kind {
                                        FormFieldKind::SingleSelect { options, .. } => {
                                            let selected_val = form_state
                                                .and_then(|f| f.single_select.get(&field.name))
                                                .map(String::as_str);
                                            v_flex()
                                                .w_full()
                                                .min_w_0()
                                                .gap_1()
                                                .children(options.iter().enumerate().map(
                                                    |(opt_idx, opt)| {
                                                        let is_selected = selected_val
                                                            == Some(opt.value.as_str());
                                                        let field_name = field.name.clone();
                                                        let opt_value = opt.value.clone();
                                                        render_select_option_row(
                                                            SharedString::from(format!(
                                                                "agent-interaction-field:{field_idx}:option:{opt_idx}"
                                                            )),
                                                            format!(
                                                                "agent-interaction-field:{field_idx}:option:{opt_idx}"
                                                            ),
                                                            opt.label.clone(),
                                                            opt.description.clone(),
                                                            is_selected,
                                                            false,
                                                            colors,
                                                            check_mark_color,
                                                            micro_size,
                                                            cx.listener(move |this, _, _, cx| {
                                                                if let Some(form) = &mut this
                                                                    .agent_panel
                                                                    .interaction_form
                                                                {
                                                                    form.single_select.insert(
                                                                        field_name.clone(),
                                                                        opt_value.clone(),
                                                                    );
                                                                    form.validation_error = None;
                                                                    cx.notify();
                                                                }
                                                            }),
                                                        )
                                                    },
                                                ))
                                                .into_any_element()
                                        }
                                        FormFieldKind::MultiSelect { options, .. } => {
                                            let selected_set = form_state
                                                .and_then(|f| f.multi_select.get(&field.name));
                                            v_flex()
                                                .w_full()
                                                .min_w_0()
                                                .gap_1()
                                                .children(options.iter().enumerate().map(
                                                    |(opt_idx, opt)| {
                                                        let is_checked = selected_set.is_some_and(
                                                            |set| set.contains(&opt.value),
                                                        );
                                                        let field_name = field.name.clone();
                                                        let opt_value = opt.value.clone();
                                                        render_select_option_row(
                                                            SharedString::from(format!(
                                                                "agent-interaction-field:{field_idx}:option:{opt_idx}"
                                                            )),
                                                            format!(
                                                                "agent-interaction-field:{field_idx}:option:{opt_idx}"
                                                            ),
                                                            opt.label.clone(),
                                                            opt.description.clone(),
                                                            is_checked,
                                                            true,
                                                            colors,
                                                            check_mark_color,
                                                            micro_size,
                                                            cx.listener(move |this, _, _, cx| {
                                                                if let Some(form) = &mut this
                                                                    .agent_panel
                                                                    .interaction_form
                                                                {
                                                                    let entry = form
                                                                        .multi_select
                                                                        .entry(field_name.clone())
                                                                        .or_default();
                                                                    if !entry.remove(&opt_value) {
                                                                        entry.insert(
                                                                            opt_value.clone(),
                                                                        );
                                                                    }
                                                                    form.validation_error = None;
                                                                    cx.notify();
                                                                }
                                                            }),
                                                        )
                                                    },
                                                ))
                                                .into_any_element()
                                        }
                                        FormFieldKind::Boolean { .. } => {
                                            let checked = form_state
                                                .and_then(|f| f.booleans.get(&field.name).copied())
                                                .unwrap_or(false);
                                            let field_name = field.name.clone();
                                            Checkbox::new(SharedString::from(format!(
                                                "agent-interaction-field:{field_idx}:toggle"
                                            )))
                                            .debug_selector(move || {
                                                format!("agent-interaction-field:{field_idx}:toggle")
                                            })
                                            .small()
                                            .w_full()
                                            .px_2()
                                            .py_1p5()
                                            .rounded(px(6.))
                                            .bg(colors.bg.opacity(0.6))
                                            .border_1()
                                            .border_color(if checked {
                                                colors.accent.opacity(0.55)
                                            } else {
                                                colors.border.opacity(0.5)
                                            })
                                            .checked(checked)
                                            .label(field.title.clone())
                                            .on_change(cx.listener(
                                                move |this, next_checked: &bool, _, cx| {
                                                    if let Some(form) =
                                                        &mut this.agent_panel.interaction_form
                                                    {
                                                        form.booleans.insert(
                                                            field_name.clone(),
                                                            *next_checked,
                                                        );
                                                        form.validation_error = None;
                                                        cx.notify();
                                                    }
                                                },
                                            ))
                                            .into_any_element()
                                        }
                                        FormFieldKind::Text { secret, .. } => {
                                            let is_secret = *secret;
                                            if let Some(input_entity) = form_state
                                                .and_then(|f| f.text_inputs.get(&field.name))
                                                .cloned()
                                            {
                                                div()
                                                    .debug_selector(move || {
                                                        format!(
                                                            "agent-interaction-field:{field_idx}:input"
                                                        )
                                                    })
                                                    .child(
                                                        Input::new(&input_entity)
                                                            .small()
                                                            .when(is_secret, |input| {
                                                                input.mask_toggle()
                                                            }),
                                                    )
                                                    .into_any_element()
                                            } else {
                                                div().into_any_element()
                                            }
                                        }
                                        FormFieldKind::Number { .. } => {
                                            if let Some(input_entity) = form_state
                                                .and_then(|f| f.text_inputs.get(&field.name))
                                                .cloned()
                                            {
                                                div()
                                                    .debug_selector(move || {
                                                        format!(
                                                            "agent-interaction-field:{field_idx}:input"
                                                        )
                                                    })
                                                    .child(Input::new(&input_entity).small())
                                                    .into_any_element()
                                            } else {
                                                div().into_any_element()
                                            }
                                        }
                                    };

                                    v_flex()
                                        .w_full()
                                        .min_w_0()
                                        .gap_1()
                                        .debug_selector(move || {
                                            format!("agent-interaction-field:{field_idx}")
                                        })
                                        .child(
                                            div()
                                                .debug_selector(move || {
                                                    format!(
                                                        "agent-interaction-field:{field_idx}:title"
                                                    )
                                                })
                                                .w_full()
                                                .min_w_0()
                                                .text_xs()
                                                .font_medium()
                                                .text_color(colors.ink)
                                                .child(if field.required {
                                                    let text = if field.title.is_empty() {
                                                        "*".to_owned()
                                                    } else {
                                                        format!("{} *", field.title)
                                                    };
                                                    let star_start = text.len() - 1;
                                                    StyledText::new(text)
                                                        .with_highlights(vec![(
                                                            star_start..star_start + 1,
                                                            HighlightStyle {
                                                                color: Some(colors.danger),
                                                                font_weight: Some(
                                                                    FontWeight::SEMIBOLD,
                                                                ),
                                                                ..Default::default()
                                                            },
                                                        )])
                                                        .into_any_element()
                                                } else {
                                                    field.title.clone().into_any_element()
                                                }),
                                        )
                                        .when_some(field_desc, |col, desc| {
                                            col.child(
                                                div()
                                                    .w_full()
                                                    .min_w_0()
                                                    .text_size(micro_size)
                                                    .text_color(colors.muted)
                                                    .child(desc),
                                            )
                                        })
                                        .child(control)
                                })),
                        )
                    })
                    .when_some(validation_error, |card, err| {
                        card.child(
                            div()
                                .debug_selector(|| "agent-interaction-validation-error".into())
                                .w_full()
                                .min_w_0()
                                .text_xs()
                                .text_color(colors.danger)
                                .child(err),
                        )
                    })
                    .child(
                        h_flex()
                            .gap_2()
                            .justify_end()
                            .child(
                                action_button("agent-interaction-decline")
                                    .debug_selector(|| "agent-interaction-decline".into())
                                    .secondary()
                                    .small()
                                    .label(t!("agent.interaction_decline"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.respond_agent_interaction(
                                            InteractionResponse::FormDecline {
                                                id: decline_id.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                action_button("agent-interaction-cancel")
                                    .debug_selector(|| "agent-interaction-cancel".into())
                                    .secondary()
                                    .small()
                                    .label(t!("agent.interaction_cancel"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.respond_agent_interaction(
                                            InteractionResponse::Cancel {
                                                id: footer_cancel_id.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                action_button("agent-interaction-submit")
                                    .debug_selector(|| "agent-interaction-submit".into())
                                    .primary()
                                    .small()
                                    .label(t!("agent.interaction_submit"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.submit_agent_form_interaction(window, cx);
                                    })),
                            ),
                    )
                    .into_any_element()
            }
            InteractionRequest::Input { id, title, .. }
            | InteractionRequest::Editor { id, title, .. } => {
                let submit_id = id.clone();
                let key_submit_id = id.clone();
                let esc_id = cancel_id.clone();
                let input_entity = self.agent_panel.interaction_input.clone();
                let esc_action_id = cancel_id.clone();
                v_flex()
                    .id("agent-interaction-bar")
                    .debug_selector(|| "agent-interaction-bar".into())
                    .track_focus(&self.agent_panel.interaction_focus)
                    .capture_action(cx.listener(move |this, _: &InputEscape, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                        this.respond_agent_interaction(
                            InteractionResponse::Cancel {
                                id: esc_action_id.clone(),
                            },
                            window,
                            cx,
                        );
                    }))
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key == "enter" && !event.keystroke.modifiers.modified() {
                            cx.stop_propagation();
                            let value = this
                                .agent_panel
                                .interaction_input
                                .as_ref()
                                .map(|input| input.read(cx).value().to_string())
                                .unwrap_or_default();
                            this.respond_agent_interaction(
                                InteractionResponse::Value {
                                    id: key_submit_id.clone(),
                                    value,
                                },
                                window,
                                cx,
                            );
                        } else if crate::workspace::vim::is_escape_key(&event.keystroke) {
                            window.prevent_default();
                            cx.stop_propagation();
                            this.respond_agent_interaction(
                                InteractionResponse::Cancel { id: esc_id.clone() },
                                window,
                                cx,
                            );
                        }
                    }))
                    .mx_2()
                    .mb_1p5()
                    .p_2p5()
                    .gap_1p5()
                    .rounded(px(10.))
                    .bg(colors.soft.opacity(0.85))
                    .border_1()
                    .border_color(colors.accent.opacity(0.35))
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_1p5()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(colors.ink)
                                    .child(title.clone()),
                            )
                            .when(queue_total > 1, |hdr| hdr.child(render_queue_pill())),
                    )
                    .when_some(input_entity, |bar, input| {
                        bar.child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(div().flex_1().min_w_0().child(Input::new(&input).small()))
                                .child(
                                    action_button("agent-interaction-cancel")
                                        .secondary()
                                        .small()
                                        .label(t!("agent.interaction_cancel"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.respond_agent_interaction(
                                                InteractionResponse::Cancel {
                                                    id: cancel_id.clone(),
                                                },
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    action_button("agent-interaction-submit")
                                        .debug_selector(|| "agent-interaction-submit".into())
                                        .primary()
                                        .small()
                                        .label(t!("agent.interaction_submit"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            let value = input.read(cx).value().to_string();
                                            this.respond_agent_interaction(
                                                InteractionResponse::Value {
                                                    id: submit_id.clone(),
                                                    value,
                                                },
                                                window,
                                                cx,
                                            );
                                        })),
                                ),
                        )
                    })
                    .into_any_element()
            }
        };

        Some(bar)
    }

    fn render_interaction_subagent_badge(
        &self,
        source_session_id: &Option<String>,
        source_session_title: &Option<String>,
        cx: &Context<Self>,
        colors: Palette,
    ) -> Option<AnyElement> {
        let sub_id = source_session_id.as_ref()?;
        let sub_label = source_session_title
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| {
                self.agent_panel
                    .subagents
                    .get(sub_id)
                    .map(|sub| sub.display_title())
            })
            .unwrap_or_else(|| sub_id.clone());
        let already_focused =
            self.agent_panel.focused_subagent_id.as_deref() == Some(sub_id.as_str());
        let view_sid = sub_id.clone();
        let view_selector = format!("agent-permission-view-subagent:{sub_id}");
        Some(
            h_flex()
                .flex_shrink_0()
                .gap_1()
                .items_center()
                .px_1p5()
                .py(px(1.))
                .rounded(px(4.))
                .bg(colors.accent.opacity(0.14))
                .child(
                    div()
                        .max_w(px(140.))
                        .truncate()
                        .text_size((cx.theme().font_size - px(2.)).max(px(10.)))
                        .font_medium()
                        .text_color(colors.accent)
                        .child(t!("agent.subagent_permission_badge", title = sub_label)),
                )
                .when(!already_focused, |badge| {
                    badge.child(
                        action_button(SharedString::from(view_selector.clone()))
                            .debug_selector(move || view_selector.clone())
                            .ghost()
                            .xsmall()
                            .h(px(18.))
                            .label(t!("agent.subagent_permission_view"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.focus_subagent(view_sid.clone(), window, cx);
                            })),
                    )
                })
                .into_any_element(),
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn render_select_option_row(
    id: SharedString,
    selector: String,
    label: String,
    description: Option<String>,
    selected: bool,
    multi: bool,
    colors: Palette,
    check_mark_color: Hsla,
    micro_size: Pixels,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let desc = description
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty() && *d != label.trim())
        .map(ToOwned::to_owned);
    let indicator = if multi {
        div()
            .flex_shrink_0()
            .mt(px(1.))
            .size(px(14.))
            .rounded(px(3.))
            .border_1()
            .border_color(if selected {
                colors.accent
            } else {
                colors.control
            })
            .bg(if selected {
                colors.accent
            } else {
                transparent_black()
            })
            .flex()
            .items_center()
            .justify_center()
            .when(selected, |box_el| {
                box_el.child(icon(IconName::Check, check_mark_color, 10.))
            })
            .into_any_element()
    } else {
        div()
            .flex_shrink_0()
            .mt(px(1.))
            .size(px(14.))
            .rounded_full()
            .border_1()
            .border_color(if selected {
                colors.accent
            } else {
                colors.control
            })
            .flex()
            .items_center()
            .justify_center()
            .when(selected, |circle| {
                circle.child(div().size(px(7.)).rounded_full().bg(colors.accent))
            })
            .into_any_element()
    };

    h_flex()
        .id(id)
        .debug_selector(move || selector.clone())
        .w_full()
        .items_start()
        .gap_2()
        .px_2()
        .py_1p5()
        .rounded(px(6.))
        .border_1()
        .border_color(if selected {
            colors.accent.opacity(0.6)
        } else {
            colors.border.opacity(0.45)
        })
        .bg(if selected {
            colors.accent.opacity(0.1)
        } else {
            colors.bg.opacity(0.6)
        })
        .cursor_pointer()
        .hover(|s| {
            s.bg(if selected {
                colors.accent.opacity(0.14)
            } else {
                colors.hover
            })
        })
        .on_click(on_click)
        .child(indicator)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(
                    div()
                        .text_xs()
                        .font_medium()
                        .text_color(colors.ink)
                        .child(label),
                )
                .when_some(desc, |col, d| {
                    col.child(
                        div()
                            .text_size(micro_size)
                            .text_color(colors.muted)
                            .child(d),
                    )
                }),
        )
        .into_any_element()
}

fn copy_login_command_button(
    id: &'static str,
    cmd: &'static str,
) -> gpui_component::button::Button {
    action_button(id)
        .debug_selector(move || id.into())
        .secondary()
        .label(t!("agent.copy_login_command"))
        .on_click(move |_, window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(cmd.to_owned()));
            toast::info(window, cx, t!("agent.copied_login_command", command = cmd));
        })
}

fn auth_login_command(profile: &crate::agent::AgentProfile, detail: &str) -> Option<&'static str> {
    let lower = detail.to_ascii_lowercase();
    let mentions_auth = lower.contains("authentication")
        || lower.contains("login")
        || lower.contains("unauthorized")
        || lower.contains("credential")
        || lower.contains("not logged in")
        || lower.contains("sign in")
        || lower.contains("codex login");
    if !mentions_auth {
        return None;
    }
    let cmd_name = Path::new(&profile.command)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&profile.command)
        .to_ascii_lowercase();
    let cmd_stem = cmd_name.strip_suffix(".exe").unwrap_or(&cmd_name);
    if cmd_stem == "agy" || profile.id == "agy" {
        Some("agy")
    } else if cmd_stem == "codex" || cmd_stem == "codex-acp" || profile.id == "codex" {
        Some("codex login")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::auth_login_command;

    #[test]
    fn auth_login_command_ignores_non_auth_agy_startup_errors() {
        let mut profile = crate::agent::AgentProfile::preset_antigravity();
        profile.command = "/home/badshun/stroll/scripts/agy-acp-proxy.py".into();

        assert_eq!(
            auth_login_command(
                &profile,
                "Failed to start agy: [Errno 2] No such file or directory: 'agy'",
            ),
            None
        );
        assert_eq!(
            auth_login_command(
                &profile,
                "ACP session/new requires authentication. (Authentication required)",
            ),
            Some("agy")
        );
    }
}

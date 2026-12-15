use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt,
    button::ButtonVariants as _,
    h_flex,
    input::{Escape as InputEscape, Input},
    menu::{DropdownMenu as _, PopupMenuItem},
    popover::{Popover, PopoverState},
    spinner::Spinner,
    v_flex,
};
use gpui_kit_assets::IconName;
use rust_i18n::t;

use crate::{
    agent::protocol::{AgentRunState, InteractionRequest, InteractionResponse, WidgetPlacement},
    session::{RightInspectorLayout, RightInspectorTab},
    workspace::{
        Palette, Workspace, action_button, compact_icon_button, icon, quiet_button, shortcuts,
    },
};

impl Workspace {
    pub(super) fn render_agent_panel(
        &self,
        lean_coexisting: bool,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let header = self.render_agent_header(lean_coexisting, cx, colors);
        let body = self.render_agent_body(cx, colors);
        let composer = self.render_agent_composer(window, cx, colors);
        let interaction = self.render_agent_interaction_bar(window, cx, colors);
        let status_strip = self.render_agent_extension_statuses(cx, colors);
        let run_status_banner = self.render_agent_status_banner(cx, colors);
        let above_widgets = self.render_agent_widgets(WidgetPlacement::AboveEditor, cx, colors);
        let below_widgets = self.render_agent_widgets(WidgetPlacement::BelowEditor, cx, colors);

        v_flex()
            .id("agent-panel")
            .debug_selector(|| "agent-panel".into())
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .bg(colors.bg)
            .overflow_hidden()
            .child(header)
            .child(body)
            .when_some(status_strip, |panel, strip| panel.child(strip))
            .when_some(above_widgets, |panel, w| panel.child(w))
            .when_some(run_status_banner, |panel, banner| panel.child(banner))
            .when_some(interaction, |panel, bar| panel.child(bar))
            .child(composer)
            .when_some(below_widgets, |panel, w| panel.child(w))
            .into_any_element()
    }

    fn render_agent_header(
        &self,
        lean_coexisting: bool,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let session_title = self.derived_session_title();
        let running = self.agent_panel.is_streaming_or_active();
        let attention = self.agent_panel.needs_attention();
        let active_profile = self.active_agent_profile();
        let profiles = self.config.current().agent.effective_profiles();
        let workspace = cx.weak_entity();
        let expanded = self.session.agent_expanded == Some(true);
        let renaming = self.agent_panel.renaming_session;
        let has_handle = self.agent_panel.active_handle.is_some();
        let body_size = cx.theme().font_size;
        let meta_size = (body_size - px(1.)).max(px(11.));
        let layout = self
            .session
            .agent_lean_layout
            .unwrap_or(RightInspectorLayout::Stacked);

        h_flex()
            .id("agent-header")
            .debug_selector(|| "agent-header".into())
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
                                        if event.keystroke.key == "escape" {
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
                                            .read_with(cx, |this, cx| {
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
                        .when(has_handle, |left| {
                            left.child(
                                compact_icon_button(
                                    "agent-rename-session",
                                    IconName::Pencil,
                                    t!("agent.rename_session"),
                                )
                                .debug_selector(|| "agent-rename-session".into())
                                .size(px(22.))
                                .flex_shrink_0()
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.begin_rename_agent_session(window, cx);
                                    },
                                )),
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
                            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                                for profile in &profiles {
                                    let ws = workspace.clone();
                                    let id = profile.id.clone();
                                    let checked = profile.id == active_profile.id;
                                    menu = menu.item(
                                        PopupMenuItem::new(profile.label.clone())
                                            .checked(checked)
                                            .on_click(move |_, window, cx| {
                                                _ = ws.update(cx, |this, cx| {
                                                    this.select_agent_profile(
                                                        id.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }),
                                    );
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
            return self.render_agent_empty_state(cx, colors);
        }

        self.agent_panel
            .transcript_view
            .clone()
            .cached(div().flex_1().min_h_0().min_w_0().w_full().style().clone())
            .into_any_element()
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
                                    this.ensure_agent_started(window, cx);
                                })),
                        )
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
                                let path = this.session.agent_session_path.clone();
                                this.spawn_agent_session(path, window, cx);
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
        let cancel_id = match req {
            InteractionRequest::Select { id, .. }
            | InteractionRequest::Confirm { id, .. }
            | InteractionRequest::Input { id, .. }
            | InteractionRequest::Editor { id, .. } => id.clone(),
        };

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
                        if event.keystroke.key == "enter" && !event.keystroke.modifiers.modified() {
                            cx.stop_propagation();
                            this.respond_agent_interaction(
                                InteractionResponse::Confirm {
                                    id: key_confirm_id.clone(),
                                    confirmed: true,
                                },
                                window,
                                cx,
                            );
                        } else if event.keystroke.key == "escape" {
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
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(colors.ink)
                            .child(title.clone()),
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
                let key_id = id.clone();
                let key_options = options.clone();
                let selected = self
                    .agent_panel
                    .interaction_selected
                    .min(options.len().saturating_sub(1));
                v_flex()
                    .id("agent-interaction-bar")
                    .debug_selector(|| "agent-interaction-bar".into())
                    .track_focus(&self.agent_panel.interaction_focus)
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                        let key = event.keystroke.key.as_str();
                        let len = key_options.len();
                        match key {
                            "down" | "right" if len > 0 => {
                                cx.stop_propagation();
                                this.agent_panel.interaction_selected =
                                    (this.agent_panel.interaction_selected + 1) % len;
                                cx.notify();
                            }
                            "up" | "left" if len > 0 => {
                                cx.stop_propagation();
                                this.agent_panel.interaction_selected =
                                    if this.agent_panel.interaction_selected == 0 {
                                        len - 1
                                    } else {
                                        this.agent_panel.interaction_selected - 1
                                    };
                                cx.notify();
                            }
                            "enter" if !event.keystroke.modifiers.modified() => {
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
                            "escape" => {
                                cx.stop_propagation();
                                this.respond_agent_interaction(
                                    InteractionResponse::Cancel { id: esc_id.clone() },
                                    window,
                                    cx,
                                );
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
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(colors.ink)
                                    .child(title.clone()),
                            )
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
                        h_flex()
                            .flex_wrap()
                            .gap_1p5()
                            .children(options.iter().enumerate().map(|(opt_idx, option)| {
                                let opt_id = id.clone();
                                let value = option.clone();
                                let is_selected = opt_idx == selected;
                                let btn = action_button(SharedString::from(format!(
                                    "agent-interaction-option:{opt_idx}"
                                )))
                                .debug_selector(move || {
                                    format!("agent-interaction-option:{opt_idx}")
                                });
                                let btn = if is_selected {
                                    btn.primary()
                                } else {
                                    btn.secondary()
                                };
                                btn.small().label(option.clone()).on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.respond_agent_interaction(
                                            InteractionResponse::Value {
                                                id: opt_id.clone(),
                                                value: value.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                    },
                                ))
                            })),
                    )
                    .into_any_element()
            }
            InteractionRequest::Input { id, title, .. }
            | InteractionRequest::Editor { id, title, .. } => {
                let submit_id = id.clone();
                let key_submit_id = id.clone();
                let esc_id = cancel_id.clone();
                let input_entity = self.agent_panel.interaction_input.clone();
                v_flex()
                    .id("agent-interaction-bar")
                    .debug_selector(|| "agent-interaction-bar".into())
                    .track_focus(&self.agent_panel.interaction_focus)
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
                        } else if event.keystroke.key == "escape" {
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
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(colors.ink)
                            .child(title.clone()),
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
}

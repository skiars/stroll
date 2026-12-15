use std::sync::Arc;

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, Icon, Sizable as _, Size, StyledExt,
    button::ButtonVariants as _,
    h_flex,
    input::Input,
    menu::{DropdownMenu as _, PopupMenuItem},
    spinner::Spinner,
    text::{TextView, TextViewStyle},
    v_flex,
};
use gpui_kit_assets::IconName;
use rust_i18n::t;
use serde_json::Value;

use crate::{
    agent::protocol::{
        AgentRunState, AssistantBlock, InteractionRequest, InteractionResponse, ToolCallStatus,
        TranscriptItem, WidgetPlacement,
    },
    session::{RightInspectorLayout, RightInspectorTab},
    workspace::{
        Palette, Workspace, action_button, compact_icon_button, file_name, icon, pane_scrollbar,
        quiet_button, shortcuts, ui_code_font,
    },
};

use super::sessions::agent_status_label;

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedUserChip {
    kind: UserChipKind,
    path: String,
    line: Option<u32>,
    label: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UserChipKind {
    File,
    Selection,
    LeanGoal,
}

struct ParsedUserMessage {
    chips: Vec<ParsedUserChip>,
    body: String,
}

impl Workspace {
    pub(super) fn render_agent_panel(
        &self,
        lean_coexisting: bool,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let header = self.render_agent_header(lean_coexisting, cx, colors);
        let body = self.render_agent_body(window, cx, colors);
        let composer = self.render_agent_composer(window, cx, colors);
        let interaction = self.render_agent_interaction_bar(window, cx, colors);
        let status_strip = self.render_agent_extension_statuses(cx, colors);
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
            .when(self.agent_panel.session_picker_open, |panel| {
                panel.child(self.render_agent_session_picker(window, cx, colors))
            })
            .child(body)
            .when_some(status_strip, |panel, strip| panel.child(strip))
            .when_some(above_widgets, |panel, w| panel.child(w))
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
        let session_title = self
            .agent_panel
            .title_override
            .clone()
            .or_else(|| self.agent_panel.snapshot.session_name.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| t!("agent.title").into_owned());
        let running = self.agent_panel.is_streaming_or_active();
        let attention = self.agent_panel.needs_attention();
        let active_profile = self.active_agent_profile();
        let profiles = self.config.current().agent.effective_profiles();
        let workspace = cx.weak_entity();
        let expanded = self.session.agent_expanded == Some(true);
        let layout = self
            .session
            .agent_lean_layout
            .unwrap_or(RightInspectorLayout::Stacked);

        h_flex()
            .id("agent-header")
            .debug_selector(|| "agent-header".into())
            .h(px(34.))
            .px_2()
            .gap_1()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.soft.opacity(0.45))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .items_center()
                    .child(
                        quiet_button("agent-session-picker-trigger")
                            .debug_selector(|| "agent-session-picker-trigger".into())
                            .h(px(24.))
                            .px_1p5()
                            .min_w_0()
                            .max_w_full()
                            .toggled(self.agent_panel.session_picker_open)
                            .tooltip(t!("agent.sessions"))
                            .child(
                                h_flex()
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
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .font_semibold()
                                            .text_color(colors.ink)
                                            .child(session_title),
                                    )
                                    .child(icon(IconName::ChevronDown, colors.muted, 11.)),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.agent_panel.session_picker_open =
                                    !this.agent_panel.session_picker_open;
                                if this.agent_panel.session_picker_open {
                                    this.refresh_agent_sessions(window, cx);
                                    this.agent_panel.session_filter.update(cx, |state, cx| {
                                        state.focus(window, cx);
                                    });
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        compact_icon_button(
                            "agent-new-session",
                            IconName::Plus,
                            t!("agent.new_session"),
                        )
                        .debug_selector(|| "agent-new-session".into())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.start_new_agent_session(window, cx);
                        })),
                    ),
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
                            .label_size(px(11.))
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
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_agent_panel(window, cx);
                            }))
                    }),
            )
            .into_any_element()
    }

    fn render_agent_body(
        &self,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        if let Some(diagnostic) = self.render_agent_diagnostic_card(cx, colors) {
            return div()
                .id("agent-transcript-area")
                .flex_1()
                .min_h_0()
                .min_w_0()
                .p_3()
                .child(diagnostic)
                .into_any_element();
        }

        if self.agent_panel.transcript.is_empty() {
            return self.render_agent_empty_state(cx, colors);
        }

        if self.agent_panel.stick_to_bottom {
            self.agent_panel.transcript_scroll.scroll_to_bottom();
        }

        let scroll_list = v_flex()
            .id("agent-transcript-scroll")
            .debug_selector(|| "agent-transcript".into())
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_y_scroll()
            .track_scroll(&self.agent_panel.transcript_scroll)
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, _| {
                let delta_y = event.delta.content_delta().y;
                if delta_y > px(0.) {
                    this.agent_panel.stick_to_bottom = false;
                } else if delta_y < px(0.) {
                    let max_y = this.agent_panel.transcript_scroll.max_offset().y;
                    let next_offset_y = this.agent_panel.transcript_scroll.offset().y + delta_y;
                    if max_y <= px(0.) || (next_offset_y + max_y) <= px(24.) {
                        this.agent_panel.stick_to_bottom = true;
                    }
                }
            }))
            .p_3()
            .gap_3()
            .children(
                self.agent_panel
                    .transcript
                    .iter()
                    .enumerate()
                    .map(|(idx, item)| self.render_transcript_item(idx, item, window, cx, colors)),
            )
            .when_some(self.agent_panel.last_error.as_ref(), |list, error| {
                list.child(
                    h_flex()
                        .debug_selector(|| "agent-error-banner".into())
                        .p_2()
                        .gap_2()
                        .items_start()
                        .rounded(px(6.))
                        .bg(colors.danger.opacity(0.1))
                        .border_1()
                        .border_color(colors.danger.opacity(0.35))
                        .child(icon(IconName::CircleAlert, colors.danger, 14.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(colors.danger)
                                .child(error.clone()),
                        ),
                )
            });

        div()
            .id("agent-transcript-container")
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .child(scroll_list)
            .child(pane_scrollbar(&self.agent_panel.transcript_scroll))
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

        Some(
            v_flex()
                .id("agent-diagnostic-card")
                .debug_selector(|| "agent-diagnostic-card".into())
                .w_full()
                .p_3()
                .gap_2()
                .rounded(px(8.))
                .bg(colors.soft.opacity(0.6))
                .border_1()
                .border_color(colors.border)
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(icon(IconName::TriangleAlert, colors.warning, 15.))
                        .child(
                            div()
                                .text_sm()
                                .font_semibold()
                                .text_color(colors.ink)
                                .child(title),
                        ),
                )
                .child(div().text_xs().text_color(colors.muted).child(detail))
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
                                    this.agent_panel.last_error = None;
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
            agent_status_label(&AgentRunState::Starting)
        } else {
            version
                .map(str::to_owned)
                .unwrap_or_else(|| profile.label.clone())
        };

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
                                    .text_sm()
                                    .font_semibold()
                                    .text_color(colors.ink)
                                    .child(t!("agent.empty_title")),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(colors.muted)
                            .child(t!("agent.empty_subtitle")),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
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
                            .h(px(28.))
                            .px_2p5()
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.soft.opacity(0.45))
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

    fn render_transcript_item(
        &self,
        idx: usize,
        item: &TranscriptItem,
        _window: &Window,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        match item {
            TranscriptItem::User { id, text, .. } => {
                self.render_user_message(idx, id, text, cx, colors)
            }
            TranscriptItem::Assistant {
                id,
                blocks,
                model,
                error_message,
                streaming,
                ..
            } => self.render_assistant_message(
                idx,
                id,
                blocks,
                model.as_deref(),
                error_message.as_deref(),
                *streaming,
                cx,
                colors,
            ),
            TranscriptItem::CompactionSummary {
                id,
                summary,
                tokens_before,
                ..
            } => v_flex()
                .id(SharedString::from(format!("agent-compact:{id}:{idx}")))
                .p_2()
                .gap_1()
                .rounded(px(6.))
                .bg(colors.soft.opacity(0.5))
                .border_1()
                .border_color(colors.border)
                .child(
                    div()
                        .text_size(px(11.))
                        .font_medium()
                        .text_color(colors.muted)
                        .child(t!("agent.compaction_summary", tokens = tokens_before)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(colors.ink)
                        .child(summary.clone()),
                )
                .into_any_element(),
            TranscriptItem::BranchSummary { id, summary, .. } => v_flex()
                .id(SharedString::from(format!("agent-branch:{id}:{idx}")))
                .p_2()
                .gap_1()
                .rounded(px(6.))
                .bg(colors.soft.opacity(0.5))
                .border_1()
                .border_color(colors.border)
                .child(
                    div()
                        .text_size(px(11.))
                        .font_medium()
                        .text_color(colors.muted)
                        .child(t!("agent.branch_summary")),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(colors.ink)
                        .child(summary.clone()),
                )
                .into_any_element(),
            TranscriptItem::BashExecution {
                id,
                command,
                output,
                exit_code,
                cancelled,
                ..
            } => {
                let code_font = ui_code_font(cx);
                v_flex()
                    .id(SharedString::from(format!("agent-bash:{id}:{idx}")))
                    .p_2()
                    .gap_1()
                    .rounded(px(6.))
                    .bg(colors.soft.opacity(0.55))
                    .border_1()
                    .border_color(colors.border)
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .justify_between()
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1p5()
                                    .items_center()
                                    .child(icon(IconName::Terminal, colors.muted, 12.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .font_family(code_font.clone())
                                            .text_xs()
                                            .text_color(colors.ink)
                                            .truncate()
                                            .child(command.clone()),
                                    ),
                            )
                            .when(*cancelled, |row| {
                                row.child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(colors.warning)
                                        .child(t!("agent.bash_cancelled")),
                                )
                            })
                            .when_some(*exit_code, |row, code| {
                                row.child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(if code == 0 {
                                            colors.muted
                                        } else {
                                            colors.danger
                                        })
                                        .child(t!("agent.bash_exit_code", code = code)),
                                )
                            }),
                    )
                    .when(!output.trim().is_empty(), |card| {
                        card.child(
                            div()
                                .p_1p5()
                                .rounded(px(4.))
                                .bg(colors.bg)
                                .font_family(code_font)
                                .text_size(px(11.))
                                .text_color(colors.muted)
                                .child(output.clone()),
                        )
                    })
                    .into_any_element()
            }
            TranscriptItem::Custom {
                id,
                custom_type,
                content,
                ..
            } => v_flex()
                .id(SharedString::from(format!("agent-custom:{id}:{idx}")))
                .p_2()
                .gap_1()
                .rounded(px(6.))
                .bg(colors.soft.opacity(0.4))
                .border_1()
                .border_color(colors.border)
                .child(
                    div()
                        .text_size(px(10.5))
                        .font_medium()
                        .text_color(colors.muted)
                        .child(custom_type.clone()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(colors.ink)
                        .child(content.clone()),
                )
                .into_any_element(),
            TranscriptItem::SystemNotice { id, message } => div()
                .id(SharedString::from(format!("agent-notice:{id}:{idx}")))
                .px_2()
                .py_1()
                .text_xs()
                .text_color(colors.muted)
                .child(message.clone())
                .into_any_element(),
        }
    }

    fn render_user_message(
        &self,
        idx: usize,
        id: &str,
        text: &str,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let parsed = parse_user_message(text);
        v_flex()
            .id(SharedString::from(format!("agent-user:{id}:{idx}")))
            .debug_selector(move || format!("agent-user-msg:{idx}"))
            .w_full()
            .px_2p5()
            .py_2()
            .gap_1p5()
            .rounded(px(8.))
            .bg(colors.soft)
            .border_1()
            .border_color(colors.border.opacity(0.6))
            .when(!parsed.chips.is_empty(), |card| {
                card.child(h_flex().flex_wrap().gap_1().children(
                    parsed.chips.into_iter().enumerate().map(|(cidx, chip)| {
                        let path = chip.path.clone();
                        let line = chip.line;
                        let icon_name = match chip.kind {
                            UserChipKind::File => IconName::FileText,
                            UserChipKind::Selection => IconName::Code,
                            UserChipKind::LeanGoal => IconName::Sparkles,
                        };
                        h_flex()
                            .id(SharedString::from(format!("agent-user-chip:{idx}:{cidx}")))
                            .debug_selector(move || format!("agent-user-chip:{idx}:{cidx}"))
                            .gap_1()
                            .px_1p5()
                            .py(px(1.))
                            .items_center()
                            .rounded(px(4.))
                            .bg(colors.bg)
                            .border_1()
                            .border_color(colors.border)
                            .cursor_pointer()
                            .hover(|s| s.bg(colors.hover))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_agent_repo_path(&path, line, window, cx);
                            }))
                            .child(icon(icon_name, colors.accent, 11.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_medium()
                                    .text_color(colors.ink)
                                    .child(chip.label),
                            )
                    }),
                ))
            })
            .when(!parsed.body.trim().is_empty(), |card| {
                card.child(div().text_xs().text_color(colors.ink).child(parsed.body))
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_assistant_message(
        &self,
        idx: usize,
        id: &str,
        blocks: &[AssistantBlock],
        _model: Option<&str>,
        error_message: Option<&str>,
        streaming: bool,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let code_font = ui_code_font(cx);
        let mut code_block = StyleRefinement::default()
            .rounded(px(6.))
            .text_size(px(11.5));
        code_block.overflow.x = Some(Overflow::Scroll);
        let mut table = StyleRefinement::default().rounded(px(6.));
        table.overflow.x = Some(Overflow::Scroll);
        let md_style = TextViewStyle {
            heading_base_font_size: px(12.5),
            heading_font_size: Some(Arc::new(|level, rem| match level {
                1 => rem * 1.25,
                2 => rem * 1.15,
                _ => rem * 1.05,
            })),
            highlight_theme: cx.theme().highlight_theme.clone(),
            code_block,
            table,
            inline_code: HighlightStyle {
                background_color: Some(colors.soft),
                ..HighlightStyle::default()
            },
            is_dark: cx.theme().is_dark(),
            ..TextViewStyle::default()
        }
        .paragraph_gap(rems(0.45));

        v_flex()
            .id(SharedString::from(format!("agent-assistant:{id}:{idx}")))
            .debug_selector(move || format!("agent-assistant-msg:{idx}"))
            .w_full()
            .min_w_0()
            .gap_2()
            .children(blocks.iter().enumerate().map(|(bidx, block)| match block {
                AssistantBlock::Text { text } => {
                    let md_id = SharedString::from(format!("agent-md:{id}:{bidx}"));
                    let workspace = cx.weak_entity();
                    div()
                        .min_w_0()
                        .w_full()
                        .child(
                            TextView::markdown(md_id, text.clone())
                                .style(md_style.clone())
                                .inline_code_style(
                                    StyleRefinement::default().font_family(code_font.clone()),
                                )
                                .text_size(px(12.5))
                                .text_color(colors.ink)
                                .on_link_click(move |href, _, window, cx| {
                                    let href = href.as_ref();
                                    if href.starts_with("http://") || href.starts_with("https://") {
                                        cx.open_url(href);
                                    } else {
                                        let (path, line) = split_path_and_line(href);
                                        _ = workspace.update(cx, |this, cx| {
                                            this.open_agent_repo_path(path, line, window, cx);
                                        });
                                    }
                                }),
                        )
                        .into_any_element()
                }
                AssistantBlock::Thinking { thinking, redacted } => {
                    let key = format!("{id}:{bidx}");
                    let expanded = self.agent_panel.expanded_thinking.contains(&key);
                    let label = if *redacted {
                        t!("agent.thinking_redacted").into_owned()
                    } else if streaming {
                        t!("agent.thinking_streaming").into_owned()
                    } else {
                        t!("agent.thinking_label").into_owned()
                    };
                    let toggle_key = key.clone();
                    v_flex()
                        .id(SharedString::from(format!("agent-thinking:{id}:{bidx}")))
                        .debug_selector(move || format!("agent-thinking:{idx}:{bidx}"))
                        .w_full()
                        .rounded(px(6.))
                        .bg(colors.soft.opacity(0.4))
                        .border_1()
                        .border_color(colors.border.opacity(0.6))
                        .child(
                            h_flex()
                                .id(SharedString::from(format!(
                                    "agent-thinking-toggle:{id}:{bidx}"
                                )))
                                .px_2()
                                .py_1()
                                .gap_1p5()
                                .items_center()
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if !this.agent_panel.expanded_thinking.remove(&toggle_key) {
                                        this.agent_panel
                                            .expanded_thinking
                                            .insert(toggle_key.clone());
                                    }
                                    cx.notify();
                                }))
                                .child(icon(
                                    if expanded {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronRight
                                    },
                                    colors.muted,
                                    11.,
                                ))
                                .child(icon(IconName::Brain, colors.muted, 12.))
                                .child(div().text_xs().text_color(colors.muted).child(label)),
                        )
                        .when(expanded && !*redacted && !thinking.is_empty(), |card| {
                            card.child(
                                div()
                                    .px_2p5()
                                    .pb_2()
                                    .text_xs()
                                    .text_color(colors.muted)
                                    .child(thinking.clone()),
                            )
                        })
                        .into_any_element()
                }
                AssistantBlock::ToolCall {
                    id: call_id,
                    name,
                    arguments,
                    arguments_raw,
                    status,
                    partial_output,
                    output,
                    is_error,
                    duration_ms,
                    repo_paths,
                } => self.render_tool_call_card(
                    call_id,
                    name,
                    arguments,
                    arguments_raw,
                    *status,
                    partial_output.as_deref(),
                    output.as_deref(),
                    *is_error,
                    *duration_ms,
                    repo_paths,
                    cx,
                    colors,
                ),
            }))
            .when_some(error_message, |col, err| {
                col.child(
                    div()
                        .p_2()
                        .rounded(px(6.))
                        .bg(colors.danger.opacity(0.1))
                        .border_1()
                        .border_color(colors.danger.opacity(0.35))
                        .text_xs()
                        .text_color(colors.danger)
                        .child(err.to_owned()),
                )
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_tool_call_card(
        &self,
        call_id: &str,
        name: &str,
        arguments: &Value,
        arguments_raw: &str,
        status: ToolCallStatus,
        partial_output: Option<&str>,
        output: Option<&str>,
        is_error: bool,
        duration_ms: Option<u64>,
        repo_paths: &[String],
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let expanded = self.agent_panel.expanded_tools.contains(call_id);
        let display_name = display_tool_name(name);
        let summary = tool_call_summary(name, arguments, repo_paths);
        let target_line = tool_target_line(arguments);
        let primary_path = repo_paths.first().cloned();
        let code_font = ui_code_font(cx);

        let status_el = match status {
            ToolCallStatus::StreamingArgs | ToolCallStatus::Running => div()
                .flex_shrink_0()
                .child(Spinner::new().with_size(Size::XSmall).color(colors.accent))
                .into_any_element(),
            ToolCallStatus::Completed => {
                icon(IconName::Check, cx.theme().success, 12.).into_any_element()
            }
            ToolCallStatus::Error => {
                icon(IconName::CircleAlert, colors.danger, 12.).into_any_element()
            }
        };

        let toggle_id = call_id.to_owned();
        let debug_call_id = call_id.to_owned();
        let body_output = output.or(partial_output);
        let edit_diff = extract_edit_diff(name, arguments);
        let args_pretty = if !arguments.is_null() {
            serde_json::to_string_pretty(arguments).ok()
        } else if !arguments_raw.trim().is_empty() {
            Some(arguments_raw.to_owned())
        } else {
            None
        };

        v_flex()
            .id(SharedString::from(format!("agent-tool:{call_id}")))
            .debug_selector(move || format!("agent-tool-card:{debug_call_id}"))
            .w_full()
            .rounded(px(6.))
            .bg(colors.soft.opacity(0.45))
            .border_1()
            .border_color(if is_error {
                colors.danger.opacity(0.4)
            } else {
                colors.border.opacity(0.8)
            })
            .overflow_hidden()
            .child(
                h_flex()
                    .id(SharedString::from(format!("agent-tool-hdr:{call_id}")))
                    .h(px(28.))
                    .px_2()
                    .gap_1p5()
                    .items_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(colors.hover.opacity(0.6)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.agent_panel.expanded_tools.remove(&toggle_id) {
                            this.agent_panel.expanded_tools.insert(toggle_id.clone());
                        }
                        cx.notify();
                    }))
                    .child(status_el)
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .font_semibold()
                            .text_color(colors.ink)
                            .child(display_name),
                    )
                    .when_some(primary_path, |row, path| {
                        let click_path = path.clone();
                        let label = file_name(std::path::Path::new(&path)).to_owned();
                        let selector_path = path.clone();
                        row.child(
                            h_flex()
                                .id(SharedString::from(format!("agent-tool-path:{call_id}")))
                                .debug_selector(move || format!("agent-tool-path:{selector_path}"))
                                .flex_shrink_0()
                                .max_w(px(180.))
                                .px_1p5()
                                .py(px(1.))
                                .gap_1()
                                .items_center()
                                .rounded(px(4.))
                                .bg(colors.bg)
                                .border_1()
                                .border_color(colors.border)
                                .cursor_pointer()
                                .hover(|s| s.bg(colors.hover))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.open_agent_repo_path(&click_path, target_line, window, cx);
                                }))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(11.))
                                        .text_color(colors.accent)
                                        .child(label),
                                ),
                        )
                    })
                    .when_some(summary, |row, summary| {
                        row.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(code_font.clone())
                                .text_size(px(11.))
                                .text_color(colors.muted)
                                .child(summary),
                        )
                    })
                    .when(
                        repo_paths.is_empty()
                            && tool_call_summary(name, arguments, repo_paths).is_none(),
                        |row| row.child(div().flex_1()),
                    )
                    .when_some(duration_ms, |row, ms| {
                        let text = if ms >= 1000 {
                            format!("{:.1}s", ms as f64 / 1000.0)
                        } else {
                            format!("{ms}ms")
                        };
                        row.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(10.5))
                                .text_color(colors.muted)
                                .child(text),
                        )
                    })
                    .child(icon(
                        if expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        },
                        colors.muted,
                        11.,
                    )),
            )
            .when(expanded, |card| {
                card.child(
                    v_flex()
                        .p_2()
                        .gap_1p5()
                        .border_t_1()
                        .border_color(colors.border.opacity(0.6))
                        .when_some(edit_diff, |body, (old_text, new_text)| {
                            body.child(
                                v_flex()
                                    .gap_1()
                                    .p_1p5()
                                    .rounded(px(4.))
                                    .bg(colors.bg)
                                    .font_family(code_font.clone())
                                    .text_size(px(11.))
                                    .when(!old_text.is_empty(), |d| {
                                        d.child(
                                            div()
                                                .text_color(colors.danger)
                                                .child(format!("- {old_text}")),
                                        )
                                    })
                                    .when(!new_text.is_empty(), |d| {
                                        d.child(
                                            div()
                                                .text_color(cx.theme().success)
                                                .child(format!("+ {new_text}")),
                                        )
                                    }),
                            )
                        })
                        .when_some(args_pretty, |body, args| {
                            body.child(
                                v_flex()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .font_medium()
                                            .text_color(colors.muted)
                                            .child(t!("agent.tool_args")),
                                    )
                                    .child(
                                        div()
                                            .p_1p5()
                                            .rounded(px(4.))
                                            .bg(colors.bg)
                                            .font_family(code_font.clone())
                                            .text_size(px(11.))
                                            .text_color(colors.ink)
                                            .child(args),
                                    ),
                            )
                        })
                        .when_some(body_output, |body, out| {
                            body.child(
                                v_flex()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .font_medium()
                                            .text_color(if is_error {
                                                colors.danger
                                            } else {
                                                colors.muted
                                            })
                                            .child(if is_error {
                                                t!("agent.tool_error")
                                            } else {
                                                t!("agent.tool_output")
                                            }),
                                    )
                                    .child(
                                        div()
                                            .p_1p5()
                                            .rounded(px(4.))
                                            .bg(colors.bg)
                                            .font_family(code_font.clone())
                                            .text_size(px(11.))
                                            .text_color(if is_error {
                                                colors.danger
                                            } else {
                                                colors.ink
                                            })
                                            .child(out.to_owned()),
                                    ),
                            )
                        }),
                )
            })
            .into_any_element()
    }

    fn render_agent_extension_statuses(
        &self,
        _cx: &Context<Self>,
        colors: Palette,
    ) -> Option<AnyElement> {
        if self.agent_panel.extension_statuses.is_empty() {
            return None;
        }
        Some(
            h_flex()
                .id("agent-extension-status-strip")
                .debug_selector(|| "agent-extension-status-strip".into())
                .px_2p5()
                .py_1()
                .gap_2()
                .flex_wrap()
                .flex_shrink_0()
                .border_t_1()
                .border_color(colors.border)
                .bg(colors.soft.opacity(0.4))
                .children(
                    self.agent_panel
                        .extension_statuses
                        .iter()
                        .map(|(key, val)| {
                            div()
                                .text_size(px(11.))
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
        _cx: &Context<Self>,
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
        Some(
            v_flex()
                .px_2p5()
                .py_1p5()
                .gap_1()
                .flex_shrink_0()
                .border_t_1()
                .border_color(colors.border)
                .bg(colors.soft.opacity(0.3))
                .children(widgets.into_iter().map(|widget| {
                    v_flex().gap_0p5().children(
                        widget
                            .lines
                            .iter()
                            .map(|line| div().text_xs().text_color(colors.ink).child(line.clone())),
                    )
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
                    .p_2p5()
                    .gap_1p5()
                    .border_t_1()
                    .border_color(colors.accent.opacity(0.45))
                    .bg(colors.soft)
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
                v_flex()
                    .id("agent-interaction-bar")
                    .debug_selector(|| "agent-interaction-bar".into())
                    .track_focus(&self.agent_panel.interaction_focus)
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape" {
                            cx.stop_propagation();
                            this.respond_agent_interaction(
                                InteractionResponse::Cancel { id: esc_id.clone() },
                                window,
                                cx,
                            );
                        }
                    }))
                    .p_2p5()
                    .gap_1p5()
                    .border_t_1()
                    .border_color(colors.accent.opacity(0.45))
                    .bg(colors.soft)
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
                                action_button(SharedString::from(format!(
                                    "agent-interaction-option:{opt_idx}"
                                )))
                                .debug_selector(move || {
                                    format!("agent-interaction-option:{opt_idx}")
                                })
                                .secondary()
                                .small()
                                .label(option.clone())
                                .on_click(cx.listener(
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
                    .p_2p5()
                    .gap_1p5()
                    .border_t_1()
                    .border_color(colors.accent.opacity(0.45))
                    .bg(colors.soft)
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

fn display_tool_name(name: &str) -> String {
    match name.to_ascii_lowercase().as_str() {
        "read" => "Read".into(),
        "edit" => "Edit".into(),
        "write" => "Write".into(),
        "bash" => "Bash".into(),
        "grep" => "Grep".into(),
        "find" => "Find".into(),
        "ls" => "Ls".into(),
        other => other.to_owned(),
    }
}

fn tool_call_summary(name: &str, arguments: &Value, repo_paths: &[String]) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "bash" => arguments
            .get("command")
            .and_then(Value::as_str)
            .map(|cmd| cmd.lines().next().unwrap_or("").trim().to_owned())
            .filter(|s| !s.is_empty()),
        "grep" => {
            let pattern = arguments.get("pattern").and_then(Value::as_str)?;
            let path = arguments
                .get("path")
                .and_then(Value::as_str)
                .or_else(|| repo_paths.first().map(String::as_str));
            Some(match path {
                Some(p) => format!("/{pattern}/ in {p}"),
                None => format!("/{pattern}/"),
            })
        }
        "find" => arguments
            .get("pattern")
            .and_then(Value::as_str)
            .map(str::to_owned),
        _ => {
            if !repo_paths.is_empty() {
                None
            } else {
                arguments
                    .get("path")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            }
        }
    }
}

fn tool_target_line(arguments: &Value) -> Option<u32> {
    arguments
        .get("offset")
        .or_else(|| arguments.get("line"))
        .and_then(Value::as_u64)
        .map(|n| n.max(1) as u32)
}

fn extract_edit_diff(name: &str, arguments: &Value) -> Option<(String, String)> {
    if !name.eq_ignore_ascii_case("edit") {
        return None;
    }
    let old_text = arguments.get("oldText").and_then(Value::as_str)?;
    let new_text = arguments.get("newText").and_then(Value::as_str)?;
    Some((old_text.to_owned(), new_text.to_owned()))
}

fn split_path_and_line(raw: &str) -> (&str, Option<u32>) {
    if let Some((path, line_str)) = raw.rsplit_once(':')
        && let Ok(line) = line_str.parse::<u32>()
        && !path.is_empty()
    {
        return (path, Some(line));
    }
    (raw, None)
}

fn parse_user_message(text: &str) -> ParsedUserMessage {
    let mut chips = Vec::new();
    let mut remaining = text;

    loop {
        let trimmed = remaining.trim_start();
        if let Some(rest) = trimmed.strip_prefix("[Context File: ")
            && let Some(end) = rest.find(']')
        {
            let path = rest[..end].trim().to_owned();
            chips.push(ParsedUserChip {
                kind: UserChipKind::File,
                label: file_name(std::path::Path::new(&path)).to_owned(),
                path,
                line: None,
            });
            remaining = &rest[end + 1..];
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("[Context Selection: ")
            && let Some(end) = rest.find(']')
        {
            let spec = rest[..end].trim();
            let after_hdr = rest[end + 1..].trim_start();
            if let Some(after_fence) = skip_fenced_block(after_hdr) {
                let (path_part, line) = parse_selection_spec(spec);
                chips.push(ParsedUserChip {
                    kind: UserChipKind::Selection,
                    label: match line {
                        Some(l) => format!("{}:{l}", file_name(std::path::Path::new(path_part))),
                        None => file_name(std::path::Path::new(path_part)).to_owned(),
                    },
                    path: path_part.to_owned(),
                    line,
                });
                remaining = after_fence;
                continue;
            }
        }
        if let Some(rest) = trimmed.strip_prefix("[Context Lean Goal: ")
            && let Some(end) = rest.find(']')
        {
            let spec = rest[..end].trim();
            let after_hdr = rest[end + 1..].trim_start();
            if let Some(after_fence) = skip_fenced_block(after_hdr) {
                let (path_part, line) = split_path_and_line(spec);
                chips.push(ParsedUserChip {
                    kind: UserChipKind::LeanGoal,
                    label: match line {
                        Some(l) => format!(
                            "{} {}:{l}",
                            t!("agent.lean_goal_chip"),
                            file_name(std::path::Path::new(path_part))
                        ),
                        None => t!("agent.lean_goal_chip").into_owned(),
                    },
                    path: path_part.to_owned(),
                    line,
                });
                remaining = after_fence;
                continue;
            }
        }
        break;
    }

    let body = remaining.trim().to_owned();
    for token in body.split_whitespace() {
        let Some(mention) = token.strip_prefix('@') else {
            continue;
        };
        let clean = mention.trim_end_matches([',', '.', ';', ')', ']']);
        if clean.is_empty() {
            continue;
        }
        let (path, line) = split_path_and_line(clean);
        if path.contains('/') || path.contains('.') {
            let label = match line {
                Some(l) => format!("@{}:{l}", file_name(std::path::Path::new(path))),
                None => format!("@{}", file_name(std::path::Path::new(path))),
            };
            let chip = ParsedUserChip {
                kind: UserChipKind::File,
                path: path.to_owned(),
                line,
                label,
            };
            if !chips
                .iter()
                .any(|existing| existing.path == chip.path && existing.line == chip.line)
            {
                chips.push(chip);
            }
        }
    }

    ParsedUserMessage { chips, body }
}

fn parse_selection_spec(spec: &str) -> (&str, Option<u32>) {
    if let Some((path, range)) = spec.rsplit_once(':')
        && let Some((start, _end)) = range.split_once('-')
        && let Ok(line) = start.parse::<u32>()
    {
        return (path, Some(line));
    }
    split_path_and_line(spec)
}

fn skip_fenced_block(input: &str) -> Option<&str> {
    let rest = input.strip_prefix("```")?;
    let after_open = rest.find('\n').map(|idx| &rest[idx + 1..])?;
    let close = after_open.find("\n```")?;
    let after_close = &after_open[close + 4..];
    Some(after_close.strip_prefix('\n').unwrap_or(after_close))
}

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt, h_flex,
    input::{Enter as InputEnter, Escape as InputEscape, Input, MoveDown, MoveUp},
    spinner::Spinner,
    v_flex,
};
use gpui_kit_assets::IconName;
use rust_i18n::t;

use crate::{
    agent::{AgentSessionSummary, ProjectAgentHub, protocol::AgentRunState},
    workspace::{Palette, Workspace, compact_icon_button, icon, pane_scrollbar, quiet_button},
};

impl Workspace {
    fn filtered_agent_sessions(&self, cx: &App) -> Vec<&AgentSessionSummary> {
        let query = self
            .agent_panel
            .session_filter
            .read(cx)
            .value()
            .trim()
            .to_ascii_lowercase();
        self.agent_panel
            .sessions
            .iter()
            .filter(|summary| {
                if query.is_empty() {
                    return true;
                }
                summary.title.to_ascii_lowercase().contains(&query)
                    || summary.id.to_ascii_lowercase().contains(&query)
                    || summary
                        .worktree_name
                        .as_deref()
                        .is_some_and(|name| name.to_ascii_lowercase().contains(&query))
            })
            .collect()
    }

    pub(super) fn render_agent_session_picker(
        &self,
        _window: &Window,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let show_worktree_badge = self.agent_panel.picker_worktree_count > 1;
        let active_session_file = self.agent_panel.snapshot.session_file.as_deref();
        let active_session_id = self.agent_panel.snapshot.session_id.as_deref();
        let active_running = self.agent_panel.is_streaming_or_active();
        let active_attention = self.agent_panel.needs_attention();
        let hub_cwds: Vec<_> = self
            .repository
            .as_ref()
            .map(|repo| {
                self.agent_panel
                    .hub
                    .sessions_for_project(&ProjectAgentHub::project_key(repo))
            })
            .unwrap_or_default();

        let filtered = self.filtered_agent_sessions(cx);
        let selected_idx = self
            .agent_panel
            .session_picker_selected
            .min(filtered.len().saturating_sub(1));

        v_flex()
            .id("agent-session-picker")
            .debug_selector(|| "agent-session-picker".into())
            .w_full()
            .max_h(px(320.))
            .rounded(px(8.))
            .bg(colors.elevated)
            .border_1()
            .border_color(colors.border)
            .shadow_lg()
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                let count = this.filtered_agent_sessions(cx).len();
                if count > 0 {
                    window.prevent_default();
                    cx.stop_propagation();
                    let next = (this.agent_panel.session_picker_selected + 1) % count;
                    this.agent_panel.session_picker_selected = next;
                    this.agent_panel.session_picker_scroll.scroll_to_item(next);
                    cx.notify();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                let count = this.filtered_agent_sessions(cx).len();
                if count > 0 {
                    window.prevent_default();
                    cx.stop_propagation();
                    let next = if this.agent_panel.session_picker_selected == 0 {
                        count - 1
                    } else {
                        this.agent_panel.session_picker_selected - 1
                    };
                    this.agent_panel.session_picker_selected = next;
                    this.agent_panel.session_picker_scroll.scroll_to_item(next);
                    cx.notify();
                }
            }))
            .capture_action(cx.listener(|this, action: &InputEnter, window, cx| {
                if action.secondary || action.shift {
                    return;
                }
                let filtered = this.filtered_agent_sessions(cx);
                let idx = this
                    .agent_panel
                    .session_picker_selected
                    .min(filtered.len().saturating_sub(1));
                if let Some(summary) = filtered.get(idx) {
                    let path = summary.path.clone();
                    window.prevent_default();
                    cx.stop_propagation();
                    this.switch_agent_session(path, window, cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &InputEscape, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                this.agent_panel.session_picker_open = false;
                this.focus_agent_composer(window, cx);
                cx.notify();
            }))
            .child(
                h_flex()
                    .p_2()
                    .gap_1p5()
                    .items_center()
                    .border_b_1()
                    .border_color(colors.border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .debug_selector(|| "agent-session-filter".into())
                            .child(
                                Input::new(&self.agent_panel.session_filter)
                                    .small()
                                    .cleanable(true)
                                    .w_full(),
                            ),
                    )
                    .child(
                        quiet_button("agent-session-picker-new")
                            .debug_selector(|| "agent-session-picker-new".into())
                            .h(px(26.))
                            .px_2()
                            .icon(Icon::new(IconName::Plus).size(px(12.)))
                            .label(t!("agent.new_session"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.start_new_agent_session(window, cx);
                            })),
                    )
                    .child(
                        compact_icon_button(
                            "agent-session-picker-refresh",
                            IconName::RefreshCw,
                            t!("common.retry"),
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.refresh_agent_sessions(window, cx);
                        })),
                    ),
            )
            .child(
                v_flex()
                    .id("agent-session-picker-scroll-wrap")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .max_h(px(260.))
                    .child(
                        v_flex()
                            .id("agent-session-picker-list")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.agent_panel.session_picker_scroll)
                            .p_1()
                            .gap_0p5()
                            .when(
                                self.agent_panel.sessions_loading && filtered.is_empty(),
                                |list| {
                                    list.child(
                                        h_flex()
                                            .px_2()
                                            .py_2()
                                            .gap_2()
                                            .items_center()
                                            .text_xs()
                                            .text_color(colors.muted)
                                            .child(
                                                Spinner::new()
                                                    .with_size(gpui_component::Size::XSmall),
                                            )
                                            .child(t!("agent.loading_sessions")),
                                    )
                                },
                            )
                            .when_some(
                                self.agent_panel
                                    .sessions_error
                                    .as_ref()
                                    .filter(|_| filtered.is_empty()),
                                |list, error| {
                                    list.child(
                                        div()
                                            .px_2()
                                            .py_2()
                                            .text_xs()
                                            .text_color(colors.danger)
                                            .child(error.clone()),
                                    )
                                },
                            )
                            .when(
                                !self.agent_panel.sessions_loading
                                    && self.agent_panel.sessions_error.is_none()
                                    && filtered.is_empty(),
                                |list| {
                                    list.child(
                                        div()
                                            .px_2()
                                            .py_3()
                                            .text_xs()
                                            .text_color(colors.muted)
                                            .child(t!("agent.no_sessions")),
                                    )
                                },
                            )
                            .children(filtered.into_iter().enumerate().map(|(idx, summary)| {
                                let is_current = active_session_file
                                    .is_some_and(|p| p == summary.path.as_path())
                                    || active_session_id.is_some_and(|id| id == summary.id);
                                let is_live_in_hub = !is_current
                                    && hub_cwds.iter().any(|h| h.worktree_root == summary.cwd);
                                let path = summary.path.clone();
                                let session_id = summary.id.clone();
                                let title = summary.title.clone();
                                let worktree_badge = show_worktree_badge.then(|| {
                                    let label = if summary.is_main_worktree {
                                        summary.worktree_name.clone().unwrap_or_else(|| {
                                            t!("agent.main_worktree").into_owned()
                                        })
                                    } else {
                                        summary.worktree_name.clone().unwrap_or_default()
                                    };
                                    (summary.is_main_worktree, label)
                                });
                                let meta_text = if summary.message_count == 1 {
                                    "1 msg".to_owned()
                                } else {
                                    format!("{} msgs", summary.message_count)
                                };

                                let is_selected = idx == selected_idx;
                                h_flex()
                                    .id(SharedString::from(format!("agent-session-row:{idx}")))
                                    .debug_selector(move || {
                                        format!("agent-session-row:{session_id}")
                                    })
                                    .w_full()
                                    .px_2()
                                    .py_1p5()
                                    .gap_2()
                                    .items_center()
                                    .rounded(px(5.))
                                    .cursor_pointer()
                                    .when(is_selected || is_current, |row| row.bg(colors.hover))
                                    .hover(|s| s.bg(colors.hover))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.switch_agent_session(path.clone(), window, cx);
                                    }))
                                    .child(
                                        div()
                                            .w(px(8.))
                                            .flex_shrink_0()
                                            .flex()
                                            .justify_center()
                                            .when(is_current || is_live_in_hub, |dot| {
                                                let color = if is_current && active_attention {
                                                    colors.warning
                                                } else if is_current && active_running {
                                                    colors.accent
                                                } else if is_current {
                                                    cx.theme().success
                                                } else {
                                                    colors.muted
                                                };
                                                dot.child(
                                                    div().size(px(6.)).rounded_full().bg(color),
                                                )
                                            }),
                                    )
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap_0p5()
                                            .child(
                                                h_flex()
                                                    .min_w_0()
                                                    .gap_1p5()
                                                    .items_center()
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .text_xs()
                                                            .font_medium()
                                                            .text_color(colors.ink)
                                                            .truncate()
                                                            .child(title),
                                                    )
                                                    .when_some(
                                                        worktree_badge,
                                                        |row, (is_main, label)| {
                                                            let badge_icon = if is_main {
                                                                IconName::FolderGit2
                                                            } else {
                                                                IconName::GitBranch
                                                            };
                                                            row.child(
                                                                h_flex()
                                                                    .flex_shrink_0()
                                                                    .gap_1()
                                                                    .px_1p5()
                                                                    .py(px(1.))
                                                                    .rounded(px(4.))
                                                                    .bg(colors.soft)
                                                                    .border_1()
                                                                    .border_color(colors.border)
                                                                    .text_size(px(10.))
                                                                    .text_color(colors.muted)
                                                                    .child(icon(
                                                                        badge_icon,
                                                                        colors.muted,
                                                                        10.,
                                                                    ))
                                                                    .when(!label.is_empty(), |b| {
                                                                        b.child(
                                                                            div()
                                                                                .max_w(px(90.))
                                                                                .truncate()
                                                                                .child(label),
                                                                        )
                                                                    }),
                                                            )
                                                        },
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(colors.muted)
                                                    .child(meta_text),
                                            ),
                                    )
                            })),
                    )
                    .child(pane_scrollbar(&self.agent_panel.session_picker_scroll)),
            )
            .into_any_element()
    }
}

pub(super) fn agent_status_label(state: &AgentRunState) -> String {
    match state {
        AgentRunState::Starting => t!("agent.status_starting").into_owned(),
        AgentRunState::Idle => t!("agent.status_idle").into_owned(),
        AgentRunState::Streaming => t!("agent.status_running").into_owned(),
        AgentRunState::Compacting => t!("agent.status_compacting").into_owned(),
        AgentRunState::Retrying {
            attempt,
            max_attempts,
            ..
        } => t!(
            "agent.status_retrying",
            attempt = attempt,
            max = max_attempts
        )
        .into_owned(),
        AgentRunState::Closed => t!("agent.status_idle").into_owned(),
        AgentRunState::Failed(_) => t!("agent.status_error").into_owned(),
    }
}

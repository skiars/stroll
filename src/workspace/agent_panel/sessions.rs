use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, Sizable as _, StyledExt, h_flex,
    input::{Enter as InputEnter, Escape as InputEscape, Input, MoveDown, MoveUp},
    popover::PopoverState,
    spinner::Spinner,
    v_flex,
};
use gpui_kit_assets::IconName;
use rust_i18n::t;

use crate::{
    agent::AgentSessionSummary,
    workspace::{Palette, Workspace, compact_icon_button, git_time, icon, pane_scrollbar},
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
        workspace: WeakEntity<Self>,
        popup: WeakEntity<PopoverState>,
        window: &Window,
        cx: &App,
        colors: Palette,
    ) -> AnyElement {
        let show_worktree_badge = self.agent_panel.picker_worktree_count > 1;
        let active_session_file = self.agent_panel.snapshot.session_file.as_deref();
        let active_session_id = self.agent_panel.snapshot.session_id.as_deref();
        let active_running = self.agent_panel.is_streaming_or_active();
        let active_attention = self.agent_panel.needs_attention();
        let now_secs = git_time::unix_now();
        let body_size = cx.theme().font_size;
        let meta_size = (body_size - px(1.)).max(px(11.));
        let micro_size = (body_size - px(1.5)).max(px(10.5));
        let width = (self.agent_rail_width(window) - px(16.))
            .max(px(240.))
            .min(px(360.))
            .min((window.viewport_size().width - px(24.)).max(px(200.)));

        let filtered = self.filtered_agent_sessions(cx);
        let selected_idx = self
            .agent_panel
            .session_picker_selected
            .min(filtered.len().saturating_sub(1));

        let move_down_ws = workspace.clone();
        let move_up_ws = workspace.clone();
        let enter_ws = workspace.clone();
        let enter_popup = popup.clone();
        let escape_ws = workspace.clone();
        let escape_popup = popup.clone();
        let new_ws = workspace.clone();
        let new_popup = popup.clone();
        let refresh_ws = workspace.clone();

        v_flex()
            .id("agent-session-picker")
            .debug_selector(|| "agent-session-picker".into())
            .w(width)
            .max_h(px(320.))
            .overflow_hidden()
            .capture_action(move |_: &MoveDown, window, cx| {
                _ = move_down_ws.update(cx, |this, cx| {
                    let count = this.filtered_agent_sessions(cx).len();
                    if count > 0 {
                        window.prevent_default();
                        cx.stop_propagation();
                        let next = (this.agent_panel.session_picker_selected + 1) % count;
                        this.agent_panel.session_picker_selected = next;
                        this.agent_panel.session_picker_scroll.scroll_to_item(next);
                        cx.notify();
                    }
                });
            })
            .capture_action(move |_: &MoveUp, window, cx| {
                _ = move_up_ws.update(cx, |this, cx| {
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
                });
            })
            .capture_action(move |action: &InputEnter, window, cx| {
                if action.secondary || action.shift {
                    return;
                }
                let switched = enter_ws
                    .update(cx, |this, cx| {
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
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if switched {
                    _ = enter_popup.update(cx, |state, cx| state.dismiss(window, cx));
                }
            })
            .capture_action(move |_: &InputEscape, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                _ = escape_ws.update(cx, |this, cx| {
                    this.set_agent_session_picker_open(false, window, cx);
                    this.focus_agent_composer(window, cx);
                });
                _ = escape_popup.update(cx, |state, cx| state.dismiss(window, cx));
            })
            .child(
                h_flex()
                    .p_2()
                    .gap_1()
                    .items_center()
                    .border_b_1()
                    .border_color(colors.border.opacity(0.45))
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
                        compact_icon_button(
                            "agent-session-picker-new",
                            IconName::Plus,
                            t!("agent.new_session"),
                        )
                        .debug_selector(|| "agent-session-picker-new".into())
                        .flex_shrink_0()
                        .on_click(move |_, window, cx| {
                            _ = new_ws.update(cx, |this, cx| {
                                this.start_new_agent_session(window, cx);
                            });
                            _ = new_popup.update(cx, |state, cx| state.dismiss(window, cx));
                        }),
                    )
                    .child(
                        compact_icon_button(
                            "agent-session-picker-refresh",
                            IconName::RefreshCw,
                            t!("agent.refresh_sessions"),
                        )
                        .flex_shrink_0()
                        .on_click(move |_, window, cx| {
                            _ = refresh_ws.update(cx, |this, cx| {
                                this.refresh_agent_sessions(window, cx);
                            });
                        }),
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
                                let meta_text = if summary.updated_at_ms > 0 {
                                    let updated_secs = (summary.updated_at_ms / 1000) as i64;
                                    let age =
                                        git_time::relative_age((now_secs - updated_secs).max(0));
                                    if summary.message_count == 0 {
                                        age.into_owned()
                                    } else {
                                        let count_text = if summary.message_count == 1 {
                                            t!("agent.session_messages_one", count = 1).into_owned()
                                        } else {
                                            t!(
                                                "agent.session_messages_other",
                                                count = summary.message_count
                                            )
                                            .into_owned()
                                        };
                                        format!("{age} · {count_text}")
                                    }
                                } else if summary.message_count == 1 {
                                    t!("agent.session_messages_one", count = 1).into_owned()
                                } else {
                                    t!(
                                        "agent.session_messages_other",
                                        count = summary.message_count
                                    )
                                    .into_owned()
                                };

                                let is_selected = idx == selected_idx;
                                let row_ws = workspace.clone();
                                let row_popup = popup.clone();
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
                                    .on_click(move |_, window, cx| {
                                        _ = row_ws.update(cx, |this, cx| {
                                            this.switch_agent_session(path.clone(), window, cx);
                                        });
                                        _ = row_popup
                                            .update(cx, |state, cx| state.dismiss(window, cx));
                                    })
                                    .child(
                                        div()
                                            .w(px(8.))
                                            .flex_shrink_0()
                                            .flex()
                                            .justify_center()
                                            .when(is_current, |dot| {
                                                let color = if active_attention {
                                                    colors.warning
                                                } else if active_running {
                                                    colors.accent
                                                } else {
                                                    cx.theme().success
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
                                                            .text_size(meta_size)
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
                                                                    .rounded(px(5.))
                                                                    .bg(colors.soft)
                                                                    .text_size(micro_size)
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
                                                    .text_size(micro_size)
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

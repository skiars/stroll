use std::{path::PathBuf, time::Instant};

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, MODAL_POPUP_PRIORITY, PopupFrame, Sizable as _, StyledExt,
    button::{ButtonCustomVariant, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Enter as InputEnter, Escape as InputEscape, Input, MoveDown, MoveUp},
    spinner::Spinner,
    text::TextViewState,
    v_flex,
};
use gpui_kit_assets::IconName;
use rust_i18n::t;

use crate::{
    agent::{AgentProtocol, session_index::PreviewRole},
    workspace::{
        Palette, Workspace, action_button, compact_icon_button, icon, pane_scrollbar, quiet_button,
        search_field_background, topbar_segment, topbar_segments,
    },
};

use super::{
    BackgroundSessionIndicator,
    sessions::{
        PartitionedSession, compact_folder_badge, format_session_meta_text, popover_markdown_style,
        render_popover_markdown, session_row_key,
    },
};

impl Workspace {
    pub(super) fn sync_session_manager_selection(&mut self, cx: &App) {
        let query = self
            .agent_panel
            .session_manager_filter
            .read(cx)
            .value()
            .to_string();
        let (mut current_project, other_projects) = self.partitioned_sessions_for_query(&query);
        if self.agent_panel.session_manager_show_all_projects && !other_projects.is_empty() {
            current_project.extend(other_projects);
        }
        let displayed = current_project;
        if displayed.is_empty() {
            self.agent_panel.session_manager_highlighted = None;
            return;
        }
        if let Some(pinned) = &self.agent_panel.session_manager_pinned_key {
            self.agent_panel.session_manager_highlighted = displayed
                .iter()
                .position(|item| session_row_key(&item.summary) == *pinned)
                .or_else(|| {
                    self.agent_panel
                        .session_manager_highlighted
                        .map(|idx| idx.min(displayed.len() - 1))
                });
        } else if query.trim().is_empty() {
            self.agent_panel.session_manager_highlighted =
                self.current_session_index_in(&displayed);
        } else {
            self.agent_panel.session_manager_highlighted = self
                .agent_panel
                .session_manager_highlighted
                .map(|idx| idx.min(displayed.len() - 1))
                .or(Some(0));
        }
    }

    pub(super) fn visible_manager_sessions(&self, cx: &App) -> Vec<PartitionedSession> {
        let query = self
            .agent_panel
            .session_manager_filter
            .read(cx)
            .value()
            .to_string();
        let (mut current_project, other_projects) = self.partitioned_sessions_for_query(&query);
        if self.agent_panel.session_manager_show_all_projects && !other_projects.is_empty() {
            current_project.extend(other_projects);
        }
        current_project
    }

    pub(super) fn visible_manager_session_count(&self, cx: &App) -> usize {
        self.visible_manager_sessions(cx).len()
    }

    fn move_session_manager_selection(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let query = self
            .agent_panel
            .session_manager_filter
            .read(cx)
            .value()
            .to_string();
        let (current_project, other_projects) = self.partitioned_sessions_for_query(&query);
        let current_count = current_project.len();
        let has_other_projects = !other_projects.is_empty();
        let show_all = self.agent_panel.session_manager_show_all_projects && has_other_projects;
        let mut displayed = current_project;
        if show_all {
            displayed.extend(other_projects);
        }
        let count = displayed.len();
        window.prevent_default();
        cx.stop_propagation();
        if count == 0 {
            return;
        }
        let next = match self.agent_panel.session_manager_highlighted {
            None => {
                if delta >= 0 {
                    0
                } else {
                    count - 1
                }
            }
            Some(current) => {
                let current = current.min(count - 1);
                if delta >= 0 {
                    (current + 1) % count
                } else if current == 0 {
                    count - 1
                } else {
                    current - 1
                }
            }
        };
        self.agent_panel.session_manager_pending_scroll_sync = false;
        self.agent_panel.session_manager_highlighted = Some(next);
        self.agent_panel.session_manager_pinned_key = displayed
            .get(next)
            .map(|item| session_row_key(&item.summary));
        let scroll_idx = if show_all && has_other_projects && next >= current_count {
            next + 1
        } else {
            next
        };
        self.agent_panel
            .session_manager_scroll
            .scroll_to_item(scroll_idx);
        self.agent_panel
            .session_manager_preview_scroll
            .set_offset(point(px(0.), px(0.)));
        if delta > 0 && next + 4 >= count && self.agent_panel.sessions_next_cursor.is_some() {
            self.load_more_agent_sessions(cx);
        }
        cx.notify();
    }

    pub(in crate::workspace) fn agent_session_manager_overlay(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let motion = self.agent_panel.session_manager_motion.as_ref()?;
        let (opacity, running) = motion.sample(cx.background_executor().now(), cx.reduce_motion());
        let open = self.agent_panel.session_manager_open;
        if !open && opacity <= 0. {
            self.agent_panel.session_manager_motion = None;
            return None;
        }
        if running {
            window.request_animation_frame();
        }
        let colors = Palette::for_mode(cx.theme().mode);
        let dialog = self.render_agent_session_manager_dialog(window, cx, colors);
        let backdrop_ws = cx.weak_entity();
        Some(
            deferred(PopupFrame::new(
                div()
                    .id("agent-session-manager-backdrop")
                    .absolute()
                    .inset_0()
                    .size_full()
                    .overflow_hidden()
                    .opacity(opacity)
                    .occlude()
                    .tab_group()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p_4()
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        if !window.default_prevented() {
                            _ = backdrop_ws.update(cx, |this, cx| {
                                this.close_agent_session_manager(window, cx);
                            });
                        }
                    })
                    .child(dialog),
                !open,
            ))
            .with_priority(MODAL_POPUP_PRIORITY)
            .into_any_element(),
        )
    }

    fn ensure_session_manager_preview_views(
        &mut self,
        session_key: &str,
        messages: &[crate::agent::session_index::SessionPreviewMessage],
        cx: &mut Context<Self>,
    ) {
        let matches = self
            .agent_panel
            .session_manager_preview_views
            .as_ref()
            .is_some_and(|(key, views)| {
                key == session_key
                    && views.len() == messages.len()
                    && views
                        .iter()
                        .zip(messages.iter())
                        .all(|((cached_text, _), msg)| cached_text == &msg.text)
            });
        if matches {
            return;
        }
        let views = messages
            .iter()
            .map(|msg| {
                let weak = cx.weak_entity();
                let state = cx.new(|cx| {
                    crate::docs::build_panel_text_view(
                        msg.text.clone(),
                        move |cx| {
                            let _ = weak.update(cx, |_, cx| cx.notify());
                        },
                        None,
                        None,
                        cx,
                    )
                    .0
                });
                (msg.text.clone(), state)
            })
            .collect();
        self.agent_panel.session_manager_preview_views = Some((session_key.to_string(), views));
    }

    fn render_agent_session_manager_dialog(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let viewport = window.viewport_size();
        let max_width = (viewport.width - px(32.)).max(px(280.));
        let max_height = (viewport.height - px(32.)).max(px(240.));
        let width = (viewport.width - px(48.))
            .min(px(940.))
            .max(px(560.))
            .min(max_width);
        let height = (viewport.height - px(64.))
            .min(px(640.))
            .max(px(360.))
            .min(max_height);
        let left_width = (width * 0.42).max(px(240.)).min(px(390.)).min(width * 0.5);
        let body_size = cx.theme().font_size;
        let small_size = (body_size - px(1.)).max(px(11.));
        let micro_size = (body_size - px(1.5)).max(px(10.5));

        let active_profile = self.active_agent_profile();
        let is_remote = self.repository.as_ref().is_some_and(|r| r.ssh.is_some());
        let active_running = self.agent_panel.is_streaming_or_active();
        let active_attention = self.agent_panel.needs_attention();
        let show_worktree_badge = self.agent_panel.picker_worktree_count > 1;
        let now_secs = crate::workspace::git_time::unix_now();

        let query = self
            .agent_panel
            .session_manager_filter
            .read(cx)
            .value()
            .to_string();
        let (current_project, other_projects) = self.partitioned_sessions_for_query(&query);
        let current_count = current_project.len();
        let total_count = current_count + other_projects.len();
        let has_other_projects = !other_projects.is_empty();
        let show_all = self.agent_panel.session_manager_show_all_projects && has_other_projects;

        let mut displayed = current_project;
        if show_all {
            displayed.extend(other_projects);
        }

        let highlighted_idx = self
            .agent_panel
            .session_manager_highlighted
            .filter(|_| !displayed.is_empty())
            .map(|idx| idx.min(displayed.len() - 1));

        let supports_delete = (!is_remote && active_profile.protocol == AgentProtocol::PiRpc)
            || self.agent_panel.capabilities.supports_session_delete;

        let row_can_delete = |item: &PartitionedSession| -> bool {
            let s = &item.summary;
            let is_current = self.is_current_session_summary(s);
            let bg_status = (!is_current)
                .then(|| self.background_session_status(&active_profile.id, s))
                .flatten();
            let is_streaming = (is_current && active_running)
                || matches!(bg_status, Some(BackgroundSessionIndicator::Running));
            supports_delete && !is_streaming
        };

        let deletable_visible: Vec<(String, PathBuf)> = displayed
            .iter()
            .filter(|item| row_can_delete(item))
            .map(|item| (item.summary.id.clone(), item.summary.path.clone()))
            .collect();

        let selected_deletable_paths: Vec<PathBuf> = displayed
            .iter()
            .filter(|item| {
                row_can_delete(item)
                    && self
                        .agent_panel
                        .session_manager_selected_ids
                        .contains(&item.summary.id)
            })
            .map(|item| item.summary.path.clone())
            .collect();
        let selected_count = selected_deletable_paths.len();
        let all_visible_selected = !deletable_visible.is_empty()
            && deletable_visible
                .iter()
                .all(|(id, _)| self.agent_panel.session_manager_selected_ids.contains(id));

        let workspace = cx.weak_entity();
        let nav_down_ws = workspace.clone();
        let nav_up_ws = workspace.clone();
        let key_escape_ws = workspace.clone();
        let move_down_ws = workspace.clone();
        let move_up_ws = workspace.clone();
        let enter_ws = workspace.clone();
        let escape_ws = workspace.clone();
        let refresh_ws = workspace.clone();
        let new_ws = workspace.clone();
        let close_ws = workspace.clone();
        let this_proj_ws = workspace.clone();
        let all_proj_ws = workspace.clone();
        let load_more_ws = workspace.clone();
        let select_all_ws = workspace.clone();
        let clear_sel_ws = workspace.clone();
        let batch_del_ws = workspace.clone();
        let batch_confirm_ws = workspace.clone();
        let batch_cancel_ws = workspace.clone();

        let stats = self.agent_panel.session_index_stats;
        let busy_loading = self.agent_panel.sessions_loading
            || self.agent_panel.sessions_loading_more
            || self.agent_panel.sessions_indexing;

        let highlighted_item = highlighted_idx.and_then(|idx| displayed.get(idx));

        let list_scroll_ws = workspace.clone();
        let list_capture_scroll_ws = workspace.clone();
        let list_mouse_ws = workspace.clone();

        // Build left-pane list rows.
        let mut list_rows: Vec<AnyElement> = Vec::with_capacity(displayed.len() + 1);
        let mut inserted_other_divider = false;
        for (idx, item) in displayed.iter().enumerate() {
            if show_all && item.is_other_project && !inserted_other_divider {
                inserted_other_divider = true;
                list_rows.push(
                    div()
                        .flex_shrink_0()
                        .min_w_0()
                        .overflow_hidden()
                        .px_2()
                        .pt_1p5()
                        .pb_0p5()
                        .text_size(micro_size)
                        .font_medium()
                        .text_color(colors.muted)
                        .child(t!("agent.other_projects"))
                        .into_any_element(),
                );
            }

            let summary = &item.summary;
            let row_key = session_row_key(summary);
            let row_key_for_click = row_key.clone();
            let is_starred = self.is_agent_session_starred(summary);
            let star_key = row_key.clone();
            let is_current = self.is_current_session_summary(summary);
            let bg_status = (!is_current)
                .then(|| self.background_session_status(&active_profile.id, summary))
                .flatten();
            let status_dot_color = if is_current {
                Some(if active_attention {
                    colors.warning
                } else if active_running {
                    colors.accent
                } else {
                    cx.theme().success
                })
            } else {
                match bg_status {
                    Some(BackgroundSessionIndicator::Attention) => Some(colors.warning),
                    Some(BackgroundSessionIndicator::Running) => Some(colors.accent),
                    Some(BackgroundSessionIndicator::Unread) => Some(colors.accent.opacity(0.85)),
                    Some(BackgroundSessionIndicator::Idle) => Some(colors.muted.opacity(0.65)),
                    None => None,
                }
            };
            let can_delete = row_can_delete(item);
            let is_checked = self
                .agent_panel
                .session_manager_selected_ids
                .contains(&summary.id);
            let is_highlighted = highlighted_idx == Some(idx);
            let title = self.session_display_title(summary);
            let meta_text = format_session_meta_text(summary, now_secs);
            let worktree_badge = (!item.is_other_project && show_worktree_badge).then(|| {
                let label = if item.is_main_worktree {
                    item.worktree_name
                        .clone()
                        .unwrap_or_else(|| t!("agent.main_worktree").into_owned())
                } else {
                    item.worktree_name.clone().unwrap_or_default()
                };
                (item.is_main_worktree, label)
            });
            let folder_badge = (item.is_other_project && !summary.cwd.as_os_str().is_empty())
                .then(|| compact_folder_badge(&summary.cwd));

            let sid = summary.id.clone();
            let sid_for_selector = sid.clone();
            let sid_for_check = sid.clone();
            let sid_for_check_sel = sid.clone();
            let sid_for_star = sid.clone();
            let sid_for_badge = sid.clone();
            let path_for_open = summary.path.clone();
            let del_path = summary.path.clone();
            let is_confirm_delete = self
                .agent_panel
                .pending_delete_session
                .as_ref()
                .is_some_and(|(p, exp)| *p == del_path && *exp > Instant::now());

            let row_ws = workspace.clone();
            let check_ws = workspace.clone();
            let star_ws = workspace.clone();
            let del_ws = workspace.clone();
            let group_id = SharedString::from(format!("agent-mgr-row-group:{row_key}"));

            list_rows.push(
                h_flex()
                    .id(SharedString::from(format!(
                        "agent-session-manager-row:{row_key}"
                    )))
                    .debug_selector(move || format!("agent-session-manager-row:{sid_for_selector}"))
                    .group(group_id.clone())
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .px_2()
                    .py_1p5()
                    .gap_2()
                    .items_start()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(is_highlighted, |row| row.bg(colors.accent.alpha(0.15)))
                    .when(!is_highlighted && is_current, |row| {
                        row.bg(colors.current_bg())
                    })
                    .when(!is_highlighted, |row| {
                        row.hover(|s| {
                            s.bg(colors.ink.alpha(if colors.is_dark() { 0.08 } else { 0.07 }))
                        })
                    })
                    .on_click(move |event, window, cx| {
                        if event.click_count() >= 2 {
                            _ = row_ws.update(cx, |this, cx| {
                                this.switch_agent_session(path_for_open.clone(), window, cx);
                                this.close_agent_session_manager(window, cx);
                            });
                        } else {
                            _ = row_ws.update(cx, |this, cx| {
                                this.agent_panel.session_manager_pending_scroll_sync = false;
                                this.agent_panel.session_manager_highlighted = Some(idx);
                                this.agent_panel.session_manager_pinned_key =
                                    Some(row_key_for_click.clone());
                                this.agent_panel
                                    .session_manager_preview_scroll
                                    .set_offset(point(px(0.), px(0.)));
                                cx.notify();
                            });
                        }
                    })
                    .child(
                        div()
                            .pt(px(2.))
                            .flex_shrink_0()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(
                                Checkbox::new(SharedString::from(format!(
                                    "agent-session-manager-check:{row_key}"
                                )))
                                    .debug_selector(move || {
                                        format!("agent-session-manager-check:{sid_for_check_sel}")
                                    })
                                    .small()
                                    .checked(is_checked)
                                    .disabled(!can_delete)
                                    .on_change(move |checked: &bool, _, cx| {
                                        cx.stop_propagation();
                                        _ = check_ws.update(cx, |this, cx| {
                                            if *checked {
                                                this.agent_panel
                                                    .session_manager_selected_ids
                                                    .insert(sid_for_check.clone());
                                            } else {
                                                this.agent_panel
                                                    .session_manager_selected_ids
                                                    .remove(&sid_for_check);
                                            }
                                            this.agent_panel.session_manager_last_checked_idx =
                                                Some(idx);
                                            this.agent_panel
                                                .session_manager_confirm_batch_delete = false;
                                            cx.notify();
                                        });
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .w(px(8.))
                            .pt(px(6.))
                            .flex_shrink_0()
                            .flex()
                            .justify_center()
                            .when_some(status_dot_color, |dot, color| {
                                dot.child(div().size(px(6.)).rounded_full().bg(color))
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
                                            .text_size(small_size)
                                            .when(is_highlighted || is_current, |t| t.font_semibold())
                                            .when(!is_highlighted && !is_current, |t| {
                                                t.font_medium()
                                            })
                                            .text_color(colors.ink)
                                            .truncate()
                                            .child(title),
                                    )
                                    .when_some(folder_badge, |row, folder| {
                                        row.child(
                                            h_flex()
                                                .flex_shrink_0()
                                                .h(px(16.))
                                                .items_center()
                                                .gap_1()
                                                .px_1p5()
                                                .rounded(px(4.))
                                                .bg(colors.soft.opacity(0.38))
                                                .text_size(micro_size)
                                                .text_color(colors.muted)
                                                .child(icon(IconName::Folder, colors.muted, 10.))
                                                .child(
                                                    div()
                                                        .max_w(px(90.))
                                                        .line_height(relative(1.0))
                                                        .truncate()
                                                        .child(folder),
                                                ),
                                        )
                                    })
                                    .when_some(worktree_badge, |row, (is_main, label)| {
                                        let badge_icon = if is_main {
                                            IconName::FolderGit2
                                        } else {
                                            IconName::GitBranch
                                        };
                                        row.child(
                                            h_flex()
                                                .debug_selector(move || {
                                                    format!(
                                                        "agent-session-manager-worktree-badge:{sid_for_badge}"
                                                    )
                                                })
                                                .flex_shrink_0()
                                                .h(px(16.))
                                                .items_center()
                                                .gap_1()
                                                .px_1p5()
                                                .rounded(px(4.))
                                                .bg(colors.soft.opacity(0.38))
                                                .text_size(micro_size)
                                                .text_color(colors.muted)
                                                .child(icon(badge_icon, colors.muted, 10.))
                                                .when(!label.is_empty(), |b| {
                                                    b.child(
                                                        div()
                                                            .max_w(px(80.))
                                                            .line_height(relative(1.0))
                                                            .truncate()
                                                            .child(label),
                                                    )
                                                }),
                                        )
                                    }),
                            )
                            .when_some(item.match_snippet.clone(), |col, snippet| {
                                col.child(
                                    div()
                                        .w_full()
                                        .truncate()
                                        .text_size(micro_size)
                                        .text_color(colors.accent)
                                        .child(snippet),
                                )
                            })
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .min_h(px(18.))
                                    .gap_1p5()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(micro_size)
                                            .text_color(colors.muted)
                                            .child(meta_text),
                                    )
                                    .when(!item.content_indexed, |row| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .px_1()
                                                .rounded(px(4.))
                                                .bg(colors.soft.opacity(0.38))
                                                .text_size(micro_size)
                                                .text_color(colors.muted)
                                                .child(t!("agent.title_only_badge")),
                                        )
                                    })
                                    .child({
                                        let star_label = if is_starred {
                                            t!("agent.unstar_session")
                                        } else {
                                            t!("agent.star_session")
                                        };
                                        let star_fg = if is_starred {
                                            colors.warning
                                        } else {
                                            colors.muted
                                        };
                                        compact_icon_button(
                                            SharedString::from(format!("agent-mgr-star:{row_key}")),
                                            IconName::Star,
                                            star_label,
                                        )
                                        .debug_selector(move || {
                                            format!("agent-mgr-star:{sid_for_star}")
                                        })
                                        .size(px(18.))
                                        .flex_shrink_0()
                                        .custom(
                                            ButtonCustomVariant::new(cx)
                                                .foreground(star_fg)
                                                .hover(if is_starred {
                                                    colors.warning.alpha(0.14)
                                                } else {
                                                    colors.hover
                                                })
                                                .active(if is_starred {
                                                    colors.warning.alpha(0.22)
                                                } else {
                                                    colors.soft
                                                }),
                                        )
                                        .when(!is_starred, |b| {
                                            b.opacity(0.0).group_hover(group_id.clone(), |b| {
                                                b.opacity(0.85)
                                            })
                                        })
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation()
                                        })
                                        .on_click(move |_, _, cx| {
                                            cx.stop_propagation();
                                            _ = star_ws.update(cx, |this, cx| {
                                                this.toggle_agent_session_star(
                                                    star_key.clone(),
                                                    cx,
                                                );
                                            });
                                        })
                                    })
                                    .when(can_delete, |row| {
                                        if is_confirm_delete {
                                            row.child(
                                                action_button(SharedString::from(format!(
                                                    "agent-mgr-delete-confirm:{row_key}"
                                                )))
                                                .danger()
                                                .xsmall()
                                                .h(px(18.))
                                                .px_1p5()
                                                .flex_shrink_0()
                                                .label(t!("agent.confirm_delete"))
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation()
                                                })
                                                .on_click(move |_, window, cx| {
                                                    cx.stop_propagation();
                                                    _ = del_ws.update(cx, |this, cx| {
                                                        this.delete_agent_sessions_batch(
                                                            vec![del_path.clone()],
                                                            false,
                                                            window,
                                                            cx,
                                                        );
                                                        this.agent_panel.pending_delete_session =
                                                            None;
                                                    });
                                                }),
                                            )
                                        } else {
                                            row.child(
                                                compact_icon_button(
                                                    SharedString::from(format!(
                                                        "agent-mgr-delete:{row_key}"
                                                    )),
                                                    IconName::Trash,
                                                    t!("agent.delete_session"),
                                                )
                                                .size(px(18.))
                                                .flex_shrink_0()
                                                .custom(
                                                    ButtonCustomVariant::new(cx)
                                                        .foreground(colors.danger)
                                                        .hover(colors.danger.alpha(0.12))
                                                        .active(colors.danger.alpha(0.20)),
                                                )
                                                .opacity(0.45)
                                                .group_hover(group_id, |b| b.opacity(1.0))
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation()
                                                })
                                                .on_click(move |_, window, cx| {
                                                    cx.stop_propagation();
                                                    _ = del_ws.update(cx, |this, cx| {
                                                        this.request_delete_agent_session_from_picker(
                                                            del_path.clone(),
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                            )
                                        }
                                    }),
                            ),
                    )
                    .into_any_element(),
            );
        }

        let highlighted_can_delete = highlighted_item.is_some_and(&row_can_delete);

        // Ensure cached Markdown TextViewStates exist for the highlighted session's preview.
        let preview_key = highlighted_item
            .as_ref()
            .map(|item| format!("{}:{}", item.summary.path.display(), item.summary.id));
        if let (Some(item), Some(key)) = (&highlighted_item, &preview_key) {
            self.ensure_session_manager_preview_views(key, &item.tail_messages, cx);
        } else {
            self.agent_panel.session_manager_preview_views = None;
        }
        let preview_views: Vec<Entity<TextViewState>> = self
            .agent_panel
            .session_manager_preview_views
            .as_ref()
            .map(|(_, views)| views.iter().map(|(_, state)| state.clone()).collect())
            .unwrap_or_default();
        let md_style = popover_markdown_style(small_size, cx);

        // Build right-pane preview panel.
        let right_pane = v_flex()
            .id("agent-session-manager-preview")
            .debug_selector(|| "agent-session-manager-preview".into())
            .flex_1()
            .h_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .when_some(highlighted_item, |pane, item| {
                let summary = &item.summary;
                let title = self.session_display_title(summary);
                let meta_text = format_session_meta_text(summary, now_secs);
                let cwd_display = (!summary.cwd.as_os_str().is_empty())
                    .then(|| crate::paths::display(&summary.cwd));
                let can_delete = highlighted_can_delete;
                let open_path = summary.path.clone();
                let del_path = summary.path.clone();
                let is_confirm_delete = self
                    .agent_panel
                    .pending_delete_session
                    .as_ref()
                    .is_some_and(|(p, exp)| *p == del_path && *exp > Instant::now());
                let open_ws = workspace.clone();
                let open_empty_ws = workspace.clone();
                let del_preview_ws = workspace.clone();
                let open_empty_path = summary.path.clone();

                pane.child(
                    v_flex()
                        .debug_selector(|| "agent-session-manager-preview-header".into())
                        .flex_shrink_0()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .p_3()
                        .gap_2()
                        .border_b_1()
                        .border_color(colors.border.opacity(0.45))
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .gap_2()
                                .items_start()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .w_full()
                                                .text_size(body_size)
                                                .font_semibold()
                                                .line_clamp(2)
                                                .text_ellipsis()
                                                .text_color(colors.ink)
                                                .child(title),
                                        )
                                        .child(
                                            div()
                                                .w_full()
                                                .truncate()
                                                .text_size(micro_size)
                                                .text_color(colors.muted)
                                                .child(meta_text),
                                        )
                                        .when_some(cwd_display, |col, cwd| {
                                            col.child(
                                                h_flex()
                                                    .w_full()
                                                    .gap_1()
                                                    .items_center()
                                                    .text_size(micro_size)
                                                    .text_color(colors.muted)
                                                    .child(icon(
                                                        IconName::Folder,
                                                        colors.muted,
                                                        11.,
                                                    ))
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .truncate()
                                                            .child(cwd),
                                                    ),
                                            )
                                        }),
                                )
                                .child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .gap_1p5()
                                        .items_center()
                                        .child(
                                            action_button("agent-session-manager-open")
                                                .debug_selector(|| {
                                                    "agent-session-manager-open".into()
                                                })
                                                .primary()
                                                .small()
                                                .label(t!("agent.open_session"))
                                                .on_click(move |_, window, cx| {
                                                    _ = open_ws.update(cx, |this, cx| {
                                                        this.switch_agent_session(
                                                            open_path.clone(),
                                                            window,
                                                            cx,
                                                        );
                                                        this.close_agent_session_manager(
                                                            window, cx,
                                                        );
                                                    });
                                                }),
                                        )
                                        .when(can_delete, |actions| {
                                            if is_confirm_delete {
                                                actions.child(
                                                    action_button(
                                                        "agent-session-manager-delete-confirm",
                                                    )
                                                    .debug_selector(|| {
                                                        "agent-session-manager-delete-confirm"
                                                            .into()
                                                    })
                                                    .danger()
                                                    .small()
                                                    .label(t!("agent.confirm_delete"))
                                                    .on_click(move |_, window, cx| {
                                                        _ = del_preview_ws.update(cx, |this, cx| {
                                                            this.delete_agent_sessions_batch(
                                                                vec![del_path.clone()],
                                                                false,
                                                                window,
                                                                cx,
                                                            );
                                                            this.agent_panel.pending_delete_session =
                                                                None;
                                                        });
                                                    }),
                                                )
                                            } else {
                                                actions.child(
                                                    action_button("agent-session-manager-delete")
                                                        .debug_selector(|| {
                                                            "agent-session-manager-delete".into()
                                                        })
                                                        .danger()
                                                        .small()
                                                        .label(t!("agent.delete_session"))
                                                        .on_click(move |_, window, cx| {
                                                            _ = del_preview_ws.update(
                                                                cx,
                                                                |this, cx| {
                                                                    this.request_delete_agent_session_from_picker(
                                                                        del_path.clone(),
                                                                        window,
                                                                        cx,
                                                                    );
                                                                },
                                                            );
                                                        }),
                                                )
                                            }
                                        }),
                                ),
                        ),
                )
                .child(
                    v_flex()
                        .relative()
                        .flex_1()
                        .w_full()
                        .min_w_0()
                        .min_h_0()
                        .overflow_hidden()
                        .child(
                            div()
                                .id("agent-session-manager-preview-scroll")
                                .debug_selector(|| "agent-session-manager-preview-scroll".into())
                                .flex_1()
                                .w_full()
                                .min_w_0()
                                .min_h_0()
                                .overflow_y_scroll()
                                .track_scroll(&self.agent_panel.session_manager_preview_scroll)
                                .child(
                                    v_flex()
                                        .w_full()
                                        .min_w_0()
                                        .p_3()
                                        .pr_4()
                                        .gap_2p5()
                                        .when_some(item.match_snippet.clone(), |body, snippet| {
                                            body.child(
                                                v_flex()
                                                    .w_full()
                                                    .min_w_0()
                                                    .flex_shrink_0()
                                                    .overflow_hidden()
                                                    .p_2()
                                                    .rounded(px(6.))
                                                    .bg(colors.accent.opacity(0.08))
                                                    .border_1()
                                                    .border_color(colors.accent.opacity(0.28))
                                                    .gap_1()
                                                    .child(
                                                        div()
                                                            .text_size(micro_size)
                                                            .font_semibold()
                                                            .text_color(colors.accent)
                                                            .child(t!("agent.match_label")),
                                                    )
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .min_w_0()
                                                            .overflow_hidden()
                                                            .text_size(small_size)
                                                            .line_height(px(17.))
                                                            .text_color(colors.ink)
                                                            .child(snippet),
                                                    ),
                                            )
                                        })
                                        .when(!item.edited_files.is_empty(), |body| {
                                            body.child(
                                                v_flex()
                                                    .w_full()
                                                    .min_w_0()
                                                    .flex_shrink_0()
                                                    .gap_1()
                                                    .child(
                                                        div()
                                                            .text_size(micro_size)
                                                            .font_medium()
                                                            .text_color(colors.muted)
                                                            .child(t!("agent.edited_files_label")),
                                                    )
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .min_w_0()
                                                            .flex()
                                                            .flex_wrap()
                                                            .gap_1()
                                                            .children(item.edited_files.iter().map(
                                                                |path| {
                                                                    h_flex()
                                                                        .max_w_full()
                                                                        .min_w_0()
                                                                        .overflow_hidden()
                                                                        .gap_1()
                                                                        .px_1p5()
                                                                        .py(px(2.))
                                                                        .rounded(px(4.))
                                                                        .bg(colors.soft.opacity(0.36))
                                                                        .border_1()
                                                                        .border_color(
                                                                            colors.border.opacity(0.24),
                                                                        )
                                                                        .text_size(micro_size)
                                                                        .text_color(colors.ink)
                                                                        .child(
                                                                            div()
                                                                                .flex_shrink_0()
                                                                                .child(icon(
                                                                                    IconName::FileText,
                                                                                    colors.muted,
                                                                                    10.,
                                                                                )),
                                                                        )
                                                                        .child(
                                                                            div()
                                                                                .min_w_0()
                                                                                .truncate()
                                                                                .child(path.clone()),
                                                                        )
                                                                },
                                                            )),
                                                    ),
                                            )
                                        })
                                        .when(!item.tail_messages.is_empty(), |body| {
                                            let count = item.tail_messages.len();
                                            body.child(
                                                v_flex()
                                                    .w_full()
                                                    .min_w_0()
                                                    .flex_shrink_0()
                                                    .gap_2()
                                                    .children(item.tail_messages.iter().enumerate().map(
                                                        |(i, msg)| {
                                                            let is_last = i + 1 == count;
                                                            let (role_label, role_color) =
                                                                match msg.role {
                                                                    PreviewRole::User => (
                                                                        t!("agent.preview_role_you"),
                                                                        colors.accent,
                                                                    ),
                                                                    PreviewRole::Assistant => (
                                                                        t!(
                                                                            "agent.preview_role_agent"
                                                                        ),
                                                                        cx.theme().success,
                                                                    ),
                                                                    PreviewRole::Summary => (
                                                                        t!(
                                                                            "agent.preview_role_summary"
                                                                        ),
                                                                        colors.warning,
                                                                    ),
                                                                };
                                                            let preview_state = preview_views.get(i);
                                                            v_flex()
                                                                .debug_selector(move || {
                                                                    format!(
                                                                        "agent-session-manager-preview-msg:{i}"
                                                                    )
                                                                })
                                                                .w_full()
                                                                .min_w_0()
                                                                .flex_shrink_0()
                                                                .overflow_hidden()
                                                                .p_2p5()
                                                                .rounded(px(6.))
                                                                .bg(colors.soft.opacity(if is_last {
                                                                    0.36
                                                                } else {
                                                                    0.20
                                                                }))
                                                                .border_1()
                                                                .border_color(if is_last {
                                                                    colors.border.opacity(0.36)
                                                                } else {
                                                                    colors.border.opacity(0.20)
                                                                })
                                                                .gap_1()
                                                                .child(
                                                                    div()
                                                                        .text_size(micro_size)
                                                                        .font_semibold()
                                                                        .text_color(role_color)
                                                                        .child(role_label),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .w_full()
                                                                        .min_w_0()
                                                                        .overflow_hidden()
                                                                        .text_size(small_size)
                                                                        .text_color(colors.ink)
                                                                        .map(|el| {
                                                                            if let Some(state) = preview_state {
                                                                                el.child(render_popover_markdown(
                                                                                    state,
                                                                                    small_size,
                                                                                    true,
                                                                                    &md_style,
                                                                                    cx,
                                                                                ))
                                                                            } else {
                                                                                el.child(msg.text.clone())
                                                                            }
                                                                        }),
                                                                )
                                                        },
                                                    )),
                                            )
                                        })
                                        .when(item.tail_messages.is_empty(), |body| {
                                            body.child(
                                                v_flex()
                                                    .w_full()
                                                    .min_w_0()
                                                    .flex_shrink_0()
                                                    .p_3()
                                                    .rounded(px(6.))
                                                    .bg(colors.soft.opacity(0.24))
                                                    .border_1()
                                                    .border_color(colors.border.opacity(0.22))
                                                    .gap_2()
                                                    .items_start()
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .min_w_0()
                                                            .text_size(small_size)
                                                            .text_color(colors.muted)
                                                            .child(if item.content_indexed {
                                                                t!("agent.preview_empty")
                                                            } else {
                                                                t!(
                                                                    "agent.session_not_indexed_hint"
                                                                )
                                                            }),
                                                    )
                                                    .when(!item.content_indexed, |box_col| {
                                                        box_col.child(
                                                            action_button(
                                                                "agent-session-manager-open-unindexed",
                                                            )
                                                            .secondary()
                                                            .small()
                                                            .label(t!("agent.open_session"))
                                                            .on_click(move |_, window, cx| {
                                                                _ = open_empty_ws.update(
                                                                    cx,
                                                                    |this, cx| {
                                                                        this.switch_agent_session(
                                                                            open_empty_path.clone(),
                                                                            window,
                                                                            cx,
                                                                        );
                                                                        this.close_agent_session_manager(
                                                                            window, cx,
                                                                        );
                                                                    },
                                                                );
                                                            }),
                                                        )
                                                    }),
                                            )
                                        }),
                                ),
                        )
                        .child(pane_scrollbar(
                            &self.agent_panel.session_manager_preview_scroll,
                        )),
                )
            })
            .when(highlighted_item.is_none(), |pane| {
                pane.items_center()
                    .justify_center()
                    .text_size(small_size)
                    .text_color(colors.muted)
                    .child(t!("agent.no_sessions"))
            });

        let mut manager_context = KeyContext::default();
        manager_context.add("AgentPanel");
        manager_context.add("AgentSessionManager");

        let divider_color = colors.ink.alpha(if colors.is_dark() { 0.10 } else { 0.13 });
        let dialog = v_flex()
            .id("agent-session-manager")
            .debug_selector(|| "agent-session-manager".into())
            .key_context(manager_context)
            .track_focus(&self.agent_panel.session_manager_focus)
            .w(width)
            .h(height)
            .rounded(px(12.))
            .border_1()
            .border_color(colors.surface.alpha(0.55))
            .shadow_lg()
            .text_color(cx.theme().popover_foreground)
            .font_family(cx.theme().font_family.clone())
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .capture_key_down(move |event: &KeyDownEvent, window, cx| {
                let mods = event.keystroke.modifiers;
                let ctrl_only =
                    mods.control && !mods.shift && !mods.alt && !mods.platform && !mods.function;
                if ctrl_only && matches!(event.keystroke.key.as_str(), "n" | "j") {
                    _ = nav_down_ws.update(cx, |this, cx| {
                        this.move_session_manager_selection(1, window, cx);
                    });
                } else if ctrl_only && matches!(event.keystroke.key.as_str(), "p" | "k") {
                    _ = nav_up_ws.update(cx, |this, cx| {
                        this.move_session_manager_selection(-1, window, cx);
                    });
                } else if crate::workspace::vim::is_escape_key(&event.keystroke) {
                    window.prevent_default();
                    cx.stop_propagation();
                    _ = key_escape_ws.update(cx, |this, cx| {
                        this.close_agent_session_manager(window, cx);
                    });
                }
            })
            .capture_action(move |_: &MoveDown, window, cx| {
                _ = move_down_ws.update(cx, |this, cx| {
                    this.move_session_manager_selection(1, window, cx);
                });
            })
            .capture_action(move |_: &MoveUp, window, cx| {
                _ = move_up_ws.update(cx, |this, cx| {
                    this.move_session_manager_selection(-1, window, cx);
                });
            })
            .capture_action(move |action: &InputEnter, window, cx| {
                if action.secondary || action.shift {
                    return;
                }
                let opened = enter_ws
                    .update(cx, |this, cx| {
                        let visible = this.visible_manager_sessions(cx);
                        let item = this
                            .agent_panel
                            .session_manager_highlighted
                            .and_then(|idx| visible.get(idx));
                        if let Some(item) = item {
                            let path = item.summary.path.clone();
                            window.prevent_default();
                            cx.stop_propagation();
                            this.switch_agent_session(path, window, cx);
                            this.close_agent_session_manager(window, cx);
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                let _ = opened;
            })
            .capture_action(move |_: &InputEscape, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                _ = escape_ws.update(cx, |this, cx| {
                    this.close_agent_session_manager(window, cx);
                });
            })
            // Header bar.
            .child(
                h_flex()
                    .debug_selector(|| "agent-session-manager-header".into())
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(divider_color)
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_size(body_size)
                                    .font_semibold()
                                    .text_color(colors.ink)
                                    .child(t!("agent.session_manager_title")),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .px_1p5()
                                    .py(px(1.))
                                    .rounded(px(4.))
                                    .bg(colors.soft.opacity(0.38))
                                    .text_size(micro_size)
                                    .text_color(colors.muted)
                                    .child(active_profile.label.clone()),
                            )
                            .when(stats.total_count > 0, |hdr| {
                                hdr.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(micro_size)
                                        .text_color(colors.muted)
                                        .child(t!(
                                            "agent.index_coverage",
                                            indexed = stats.content_indexed_count,
                                            total = stats.total_count
                                        )),
                                )
                            })
                            .when(busy_loading, |hdr| {
                                hdr.child(
                                    div()
                                        .flex_shrink_0()
                                        .child(Spinner::new().with_size(gpui_component::Size::XSmall)),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap_1()
                            .items_center()
                            .when(has_other_projects || show_all, |hdr| {
                                hdr.child(
                                    topbar_segments(colors)
                                        .flex_shrink_0()
                                        .p(px(2.))
                                        .gap(px(2.))
                                        .rounded(px(7.))
                                        .child(
                                            topbar_segment(
                                                "agent-mgr-this-project",
                                                !show_all,
                                                colors,
                                            )
                                            .flex_shrink_0()
                                            .h(px(22.))
                                            .px_2()
                                            .rounded(px(5.))
                                            .label_size(micro_size)
                                            .toggled(!show_all)
                                            .label(t!("agent.this_project", count = current_count))
                                            .on_click(move |_, _, cx| {
                                                _ = this_proj_ws.update(cx, |this, cx| {
                                                    this.agent_panel
                                                        .session_manager_show_all_projects = false;
                                                    this.agent_panel.session_manager_pinned_key =
                                                        None;
                                                    this.agent_panel
                                                        .session_manager_pending_scroll_sync =
                                                        false;
                                                    this.agent_panel.sessions_auto_load_pages = 0;
                                                    this.agent_panel
                                                        .session_manager_scroll
                                                        .set_offset(point(px(0.), px(0.)));
                                                    this.sync_session_manager_selection(cx);
                                                    this.maybe_auto_load_more_agent_sessions(cx);
                                                    cx.notify();
                                                });
                                            }),
                                        )
                                        .child(
                                            topbar_segment(
                                                "agent-mgr-all-projects",
                                                show_all,
                                                colors,
                                            )
                                            .flex_shrink_0()
                                            .h(px(22.))
                                            .px_2()
                                            .rounded(px(5.))
                                            .label_size(micro_size)
                                            .toggled(show_all)
                                            .label(t!("agent.all_projects", count = total_count))
                                            .on_click(move |_, _, cx| {
                                                _ = all_proj_ws.update(cx, |this, cx| {
                                                    this.agent_panel
                                                        .session_manager_show_all_projects = true;
                                                    this.agent_panel.session_manager_pinned_key =
                                                        None;
                                                    this.agent_panel
                                                        .session_manager_pending_scroll_sync =
                                                        false;
                                                    this.agent_panel.sessions_auto_load_pages = 0;
                                                    this.agent_panel
                                                        .session_manager_scroll
                                                        .set_offset(point(px(0.), px(0.)));
                                                    this.sync_session_manager_selection(cx);
                                                    this.maybe_auto_load_more_agent_sessions(cx);
                                                    this.trigger_local_pi_all_projects_index(cx);
                                                    cx.notify();
                                                });
                                            }),
                                        ),
                                )
                            })
                            .child(
                                compact_icon_button(
                                    "agent-session-manager-new",
                                    IconName::Plus,
                                    t!("agent.new_session"),
                                )
                                .flex_shrink_0()
                                .on_click(move |_, window, cx| {
                                    _ = new_ws.update(cx, |this, cx| {
                                        this.close_agent_session_manager(window, cx);
                                        this.start_new_agent_session(window, cx);
                                    });
                                }),
                            )
                            .child(
                                compact_icon_button(
                                    "agent-session-manager-refresh",
                                    IconName::RefreshCw,
                                    t!("agent.refresh_sessions"),
                                )
                                .flex_shrink_0()
                                .on_click(move |_, window, cx| {
                                    _ = refresh_ws.update(cx, |this, cx| {
                                        this.refresh_agent_sessions(window, cx);
                                    });
                                }),
                            )
                            .child(
                                compact_icon_button(
                                    "agent-session-manager-close",
                                    IconName::X,
                                    t!("common.close"),
                                )
                                .flex_shrink_0()
                                .on_click(move |_, window, cx| {
                                    _ = close_ws.update(cx, |this, cx| {
                                        this.close_agent_session_manager(window, cx);
                                    });
                                }),
                            ),
                    ),
            )
            // Search bar.
            .child(
                h_flex()
                    .debug_selector(|| "agent-session-manager-search".into())
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(divider_color)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .debug_selector(|| "agent-session-manager-filter".into())
                            .child(
                                Input::new(&self.agent_panel.session_manager_filter)
                                    .small()
                                    .bg(search_field_background(cx))
                                    .cleanable(true)
                                    .w_full(),
                            ),
                    )
                    .when(
                        self.agent_panel.sessions_next_cursor.is_some()
                            && !self.agent_panel.sessions_loading_more,
                        |row| {
                            row.child(
                                quiet_button("agent-session-manager-load-more")
                                    .flex_shrink_0()
                                    .h(px(24.))
                                    .px_2()
                                    .label_size(micro_size)
                                    .label(t!("agent.load_more_sessions"))
                                    .on_click(move |_, _, cx| {
                                        _ = load_more_ws.update(cx, |this, cx| {
                                            this.load_more_agent_sessions(cx);
                                        });
                                    }),
                            )
                        },
                    ),
            )
            // Split body.
            .child(
                div()
                    .debug_selector(|| "agent-session-manager-body".into())
                    .flex()
                    .flex_row()
                    .items_stretch()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .w_full()
                    .overflow_hidden()
                    // Left pane: bulk toolbar + list.
                    .child(
                        v_flex()
                            .debug_selector(|| "agent-session-manager-left".into())
                            .w(left_width)
                            .flex_shrink_0()
                            .h_full()
                            .min_h_0()
                            .min_w_0()
                            .overflow_hidden()
                            .border_r_1()
                            .border_color(divider_color)
                            .child(
                                h_flex()
                                    .debug_selector(|| "agent-session-manager-toolbar".into())
                                    .flex_shrink_0()
                                    .w_full()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .px_2p5()
                                    .py_1p5()
                                    .gap_2()
                                    .items_center()
                                    .border_b_1()
                                    .border_color(divider_color)
                                    .child(
                                        div().flex_shrink_0().child(
                                            Checkbox::new("agent-session-manager-select-all")
                                                .debug_selector(|| {
                                                    "agent-session-manager-select-all".into()
                                                })
                                                .small()
                                                .label(t!("agent.select_all").into_owned())
                                                .checked(all_visible_selected)
                                                .disabled(deletable_visible.is_empty())
                                                .on_change(move |checked: &bool, _, cx| {
                                                    _ = select_all_ws.update(cx, |this, cx| {
                                                        let visible =
                                                            this.visible_manager_sessions(cx);
                                                        let active_profile =
                                                            this.active_agent_profile();
                                                        let is_remote = this
                                                            .repository
                                                            .as_ref()
                                                            .is_some_and(|r| r.ssh.is_some());
                                                        let supports_del = (!is_remote
                                                            && active_profile.protocol
                                                                == AgentProtocol::PiRpc)
                                                            || this
                                                                .agent_panel
                                                                .capabilities
                                                                .supports_session_delete;
                                                        if !supports_del {
                                                            return;
                                                        }
                                                        let active_file = this
                                                            .agent_panel
                                                            .snapshot
                                                            .session_file
                                                            .as_deref();
                                                        let active_id = this
                                                            .agent_panel
                                                            .snapshot
                                                            .session_id
                                                            .as_deref();
                                                        let active_run = this
                                                            .agent_panel
                                                            .is_streaming_or_active();
                                                        for item in visible {
                                                            let s = &item.summary;
                                                            let is_curr = active_file.is_some_and(
                                                                |p| p == s.path.as_path(),
                                                            ) || active_id
                                                                .is_some_and(|id| id == s.id);
                                                            let bg_stat = (!is_curr)
                                                                .then(|| {
                                                                    this.background_session_status(
                                                                        &active_profile.id,
                                                                        s,
                                                                    )
                                                                })
                                                                .flatten();
                                                            let streaming = (is_curr && active_run)
                                                                || matches!(
                                                                    bg_stat,
                                                                    Some(
                                                                        BackgroundSessionIndicator::Running
                                                                    )
                                                                );
                                                            if streaming {
                                                                continue;
                                                            }
                                                            if *checked {
                                                                this.agent_panel
                                                                    .session_manager_selected_ids
                                                                    .insert(s.id.clone());
                                                            } else {
                                                                this.agent_panel
                                                                    .session_manager_selected_ids
                                                                    .remove(&s.id);
                                                            }
                                                        }
                                                        this.agent_panel
                                                            .session_manager_confirm_batch_delete =
                                                            false;
                                                        cx.notify();
                                                    });
                                                }),
                                        ),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(micro_size)
                                            .text_color(colors.muted)
                                            .child(
                                                if selected_count > 0
                                                    && !self
                                                        .agent_panel
                                                        .session_manager_confirm_batch_delete
                                                {
                                                    t!(
                                                        "agent.selected_count",
                                                        count = selected_count
                                                    )
                                                    .into_owned()
                                                } else {
                                                    String::new()
                                                },
                                            ),
                                    )
                                    .when(selected_count > 0, |bar| {
                                        if self.agent_panel.session_manager_confirm_batch_delete {
                                            let paths_to_delete = selected_deletable_paths.clone();
                                            bar.child(
                                                action_button(
                                                    "agent-session-manager-batch-delete-confirm",
                                                )
                                                .debug_selector(|| {
                                                    "agent-session-manager-batch-delete-confirm"
                                                        .into()
                                                })
                                                .flex_shrink_0()
                                                .danger()
                                                .xsmall()
                                                .label(t!(
                                                    "agent.confirm_delete_count",
                                                    count = selected_count
                                                ))
                                                .on_click(move |_, window, cx| {
                                                    _ = batch_confirm_ws.update(cx, |this, cx| {
                                                        this.delete_agent_sessions_batch(
                                                            paths_to_delete.clone(),
                                                            false,
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                            )
                                            .child(
                                                quiet_button(
                                                    "agent-session-manager-batch-delete-cancel",
                                                )
                                                .flex_shrink_0()
                                                .h(px(20.))
                                                .px_1p5()
                                                .label_size(micro_size)
                                                .label(t!("common.cancel"))
                                                .on_click(move |_, _, cx| {
                                                    _ = batch_cancel_ws.update(cx, |this, cx| {
                                                        this.agent_panel
                                                            .session_manager_confirm_batch_delete =
                                                            false;
                                                        cx.notify();
                                                    });
                                                }),
                                            )
                                        } else {
                                            bar.child(
                                                quiet_button("agent-session-manager-clear-sel")
                                                    .flex_shrink_0()
                                                    .h(px(20.))
                                                    .px_1p5()
                                                    .label_size(micro_size)
                                                    .label(t!("agent.clear_selection"))
                                                    .on_click(move |_, _, cx| {
                                                        _ = clear_sel_ws.update(cx, |this, cx| {
                                                            this.agent_panel
                                                                .session_manager_selected_ids
                                                                .clear();
                                                            this.agent_panel
                                                                .session_manager_confirm_batch_delete =
                                                                false;
                                                            cx.notify();
                                                        });
                                                    }),
                                            )
                                            .child(
                                                action_button("agent-session-manager-batch-delete")
                                                    .debug_selector(|| {
                                                        "agent-session-manager-batch-delete".into()
                                                    })
                                                    .flex_shrink_0()
                                                    .danger()
                                                    .xsmall()
                                                    .label(t!(
                                                        "agent.delete_selected",
                                                        count = selected_count
                                                    ))
                                                    .on_click(move |_, _, cx| {
                                                        _ = batch_del_ws.update(cx, |this, cx| {
                                                            this.agent_panel
                                                                .session_manager_confirm_batch_delete =
                                                                true;
                                                            cx.notify();
                                                        });
                                                    }),
                                            )
                                        }
                                    }),
                            )
                            .child(
                                v_flex()
                                    .relative()
                                    .flex_1()
                                    .w_full()
                                    .min_w_0()
                                    .min_h_0()
                                    .overflow_hidden()
                                    .capture_any_mouse_down(move |_, _, cx| {
                                        _ = list_mouse_ws.update(cx, |this, _| {
                                            this.agent_panel.session_manager_pending_scroll_sync =
                                                false;
                                        });
                                    })
                                    .child(
                                        v_flex()
                                            .id("agent-session-manager-list")
                                            .debug_selector(|| "agent-session-manager-list".into())
                                            .flex_1()
                                            .w_full()
                                            .min_w_0()
                                            .min_h_0()
                                            .overflow_y_scroll()
                                            .track_scroll(&self.agent_panel.session_manager_scroll)
                                            .capture_scroll(move |_: &ScrollEvent, _, cx| {
                                                _ = list_capture_scroll_ws.update(cx, |this, _| {
                                                    this.agent_panel
                                                        .session_manager_pending_scroll_sync =
                                                        false;
                                                });
                                            })
                                            .p_1p5()
                                            .pr_3()
                                            .gap_0p5()
                                            .on_scroll(move |_, _, cx| {
                                                _ = list_scroll_ws.update(cx, |this, cx| {
                                                    this.agent_panel
                                                        .session_manager_pending_scroll_sync =
                                                        false;
                                                    if this
                                                        .agent_panel
                                                        .sessions_next_cursor
                                                        .is_none()
                                                    {
                                                        return;
                                                    }
                                                    let handle =
                                                        &this.agent_panel.session_manager_scroll;
                                                    let max_y = handle.max_offset().y;
                                                    let remaining = max_y + handle.offset().y;
                                                    if max_y > px(0.) && remaining <= px(48.) {
                                                        this.load_more_agent_sessions(cx);
                                                    }
                                                });
                                            })
                                            .when(list_rows.is_empty() && !busy_loading, |list| {
                                                list.child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .px_2()
                                                        .py_4()
                                                        .text_size(small_size)
                                                        .text_color(colors.muted)
                                                        .child(t!("agent.no_sessions")),
                                                )
                                            })
                                            .children(list_rows),
                                    )
                                    .child(pane_scrollbar(&self.agent_panel.session_manager_scroll)),
                            ),
                    )
                    // Right pane: instant zero-latency tail preview.
                    .child(right_pane),
            );
        gpui_component::popup_material(dialog, cx).into_any_element()
    }
}

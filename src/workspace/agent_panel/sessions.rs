use std::{
    path::{Path, PathBuf},
    time::Instant,
};

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, Sizable as _, StyledExt,
    button::{ButtonCustomVariant, ButtonVariants as _},
    h_flex,
    input::{Enter as InputEnter, Escape as InputEscape, Input, MoveDown, MoveUp},
    popover::PopoverState,
    spinner::Spinner,
    v_flex,
};
use gpui_kit_assets::IconName;
use rust_i18n::t;

use crate::{
    agent::{AgentProtocol, AgentSessionSummary},
    workspace::{
        Palette, Workspace, action_button, compact_icon_button, git_time, icon, pane_scrollbar,
        quiet_button,
    },
};

use super::BackgroundSessionIndicator;

const SESSION_PICKER_LOAD_MORE_THRESHOLD: Pixels = px(48.);

struct PartitionedSession<'a> {
    summary: &'a AgentSessionSummary,
    worktree_name: Option<String>,
    is_main_worktree: bool,
    is_other_project: bool,
}

fn normalize_string_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

fn normalize_session_path(path: &Path, is_remote: bool) -> PathBuf {
    if is_remote {
        let raw = crate::remote::SshTarget::parse(path)
            .ok()
            .flatten()
            .map_or_else(|| path.to_path_buf(), |target| target.path);
        normalize_string_path(&raw)
    } else {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        crate::paths::simplified(&canonical)
    }
}

fn compact_folder_badge(cwd: &Path) -> String {
    let mut parts: Vec<String> = cwd
        .components()
        .filter_map(|comp| match comp {
            std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    if parts.len() > 2 {
        parts.drain(..parts.len() - 2);
    }
    if parts.is_empty() {
        crate::paths::display(cwd)
    } else {
        parts.join("/")
    }
}

impl Workspace {
    fn session_display_title(&self, summary: &AgentSessionSummary) -> String {
        self.session
            .agent_session_titles
            .get(&summary.id)
            .filter(|t| !t.trim().is_empty())
            .or_else(|| {
                summary
                    .path
                    .to_str()
                    .and_then(|p| self.session.agent_session_titles.get(p))
                    .filter(|t| !t.trim().is_empty())
            })
            .cloned()
            .unwrap_or_else(|| summary.title.clone())
    }

    fn partitioned_agent_sessions(
        &self,
        cx: &App,
    ) -> (Vec<PartitionedSession<'_>>, Vec<PartitionedSession<'_>>) {
        let query = self
            .agent_panel
            .session_filter
            .read(cx)
            .value()
            .trim()
            .to_ascii_lowercase();
        let is_remote = self.repository.as_ref().is_some_and(|r| r.ssh.is_some());
        let raw_roots: Vec<(PathBuf, Option<String>, bool)> =
            if !self.agent_panel.picker_worktree_roots.is_empty() {
                self.agent_panel.picker_worktree_roots.clone()
            } else if let Some(repo) = &self.repository {
                vec![(repo.root.clone(), Some(repo.branch.clone()), true)]
            } else {
                Vec::new()
            };
        let norm_roots: Vec<(PathBuf, Option<String>, bool)> = raw_roots
            .into_iter()
            .map(|(root, label, is_main)| {
                (normalize_session_path(&root, is_remote), label, is_main)
            })
            .collect();

        let mut current_project = Vec::new();
        let mut other_projects = Vec::new();

        for summary in &self.agent_panel.sessions {
            if !query.is_empty() {
                let display_title = self.session_display_title(summary);
                let matches_query = display_title.to_ascii_lowercase().contains(&query)
                    || summary.title.to_ascii_lowercase().contains(&query)
                    || summary.id.to_ascii_lowercase().contains(&query)
                    || summary
                        .worktree_name
                        .as_deref()
                        .is_some_and(|name| name.to_ascii_lowercase().contains(&query))
                    || summary
                        .cwd
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .contains(&query);
                if !matches_query {
                    continue;
                }
            }

            let matched_root = if summary.cwd.as_os_str().is_empty() {
                None
            } else {
                let norm_cwd = normalize_session_path(&summary.cwd, is_remote);
                norm_roots
                    .iter()
                    .filter(|(root, _, _)| norm_cwd == *root || norm_cwd.starts_with(root))
                    .max_by_key(|(root, _, _)| root.as_os_str().len())
            };

            if let Some((_, wt_label, is_main)) = matched_root {
                current_project.push(PartitionedSession {
                    summary,
                    worktree_name: summary.worktree_name.clone().or_else(|| wt_label.clone()),
                    is_main_worktree: summary.is_main_worktree || *is_main,
                    is_other_project: false,
                });
            } else {
                other_projects.push(PartitionedSession {
                    summary,
                    worktree_name: summary.worktree_name.clone(),
                    is_main_worktree: summary.is_main_worktree,
                    is_other_project: true,
                });
            }
        }

        (current_project, other_projects)
    }

    fn visible_agent_sessions(&self, cx: &App) -> Vec<PartitionedSession<'_>> {
        let (mut current_project, other_projects) = self.partitioned_agent_sessions(cx);
        if self.agent_panel.sessions_show_all_projects && !other_projects.is_empty() {
            current_project.extend(other_projects);
        }
        current_project
    }

    pub(super) fn visible_agent_session_count(&self, cx: &App) -> usize {
        self.visible_agent_sessions(cx).len()
    }

    fn move_agent_session_picker_selection(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (current_project, other_projects) = self.partitioned_agent_sessions(cx);
        let current_count = current_project.len();
        let has_other_projects = !other_projects.is_empty();
        let show_all = self.agent_panel.sessions_show_all_projects && has_other_projects;
        window.prevent_default();
        cx.stop_propagation();
        let count = if show_all {
            current_count + other_projects.len()
        } else {
            current_count
        };
        if count == 0 {
            return;
        }
        let current = self.agent_panel.session_picker_selected.min(count - 1);
        let next = if delta >= 0 {
            (current + 1) % count
        } else if current == 0 {
            count - 1
        } else {
            current - 1
        };
        self.agent_panel.session_picker_selected = next;
        let scroll_idx = if show_all && has_other_projects && next >= current_count {
            next + 1
        } else {
            next
        };
        self.agent_panel
            .session_picker_scroll
            .scroll_to_item(scroll_idx);
        if delta > 0 && next + 3 >= count && self.agent_panel.sessions_next_cursor.is_some() {
            self.load_more_agent_sessions(cx);
        }
        cx.notify();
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
        let active_profile = self.active_agent_profile();
        let is_remote = self.repository.as_ref().is_some_and(|r| r.ssh.is_some());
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

        let (current_project, other_projects) = self.partitioned_agent_sessions(cx);
        let current_count = current_project.len();
        let total_count = current_count + other_projects.len();
        let has_other_projects = !other_projects.is_empty();
        let show_all = self.agent_panel.sessions_show_all_projects && has_other_projects;

        let mut displayed = current_project;
        if show_all {
            displayed.extend(other_projects);
        }
        let selected_idx = self
            .agent_panel
            .session_picker_selected
            .min(displayed.len().saturating_sub(1));

        let move_down_ws = workspace.clone();
        let move_up_ws = workspace.clone();
        let enter_ws = workspace.clone();
        let enter_popup = popup.clone();
        let escape_ws = workspace.clone();
        let escape_popup = popup.clone();
        let new_ws = workspace.clone();
        let new_popup = popup.clone();
        let refresh_ws = workspace.clone();
        let this_proj_ws = workspace.clone();
        let all_proj_ws = workspace.clone();
        let load_more_ws = workspace.clone();
        let scroll_canvas_ws = workspace.clone();
        let scroll_wheel_ws = workspace.clone();

        let render_row = |idx: usize, item: PartitionedSession<'_>| {
            let summary = item.summary;
            let is_current = active_session_file.is_some_and(|p| p == summary.path.as_path())
                || active_session_id.is_some_and(|id| id == summary.id);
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
            let is_streaming_row = (is_current && active_running)
                || matches!(bg_status, Some(BackgroundSessionIndicator::Running));
            let supports_delete = (!is_remote && active_profile.protocol == AgentProtocol::PiRpc)
                || self.agent_panel.capabilities.supports_session_delete;
            let can_delete = supports_delete && !is_streaming_row;
            let del_path = summary.path.clone();
            let is_confirm_delete = self
                .agent_panel
                .pending_delete_session
                .as_ref()
                .is_some_and(|(p, exp)| *p == del_path && *exp > Instant::now());
            let path = summary.path.clone();
            let session_id = summary.id.clone();
            let title = self.session_display_title(summary);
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
            let meta_text = if summary.updated_at_ms > 0 {
                let updated_secs = (summary.updated_at_ms / 1000) as i64;
                let age = git_time::relative_age((now_secs - updated_secs).max(0));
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
            let group_id = SharedString::from(format!("agent-session-row-group:{idx}"));
            let row_ws = workspace.clone();
            let row_popup = popup.clone();
            h_flex()
                .id(SharedString::from(format!("agent-session-row:{idx}")))
                .debug_selector(move || format!("agent-session-row:{session_id}"))
                .group(group_id.clone())
                .w_full()
                .px_2()
                .py_1p5()
                .gap_2()
                .items_center()
                .rounded(px(5.))
                .cursor_pointer()
                .when(is_selected, |row| row.bg(colors.selection_bg()))
                .when(!is_selected && is_current, |row| {
                    row.bg(colors.current_bg())
                })
                .when(!is_selected, |row| row.hover(|s| s.bg(colors.hover)))
                .on_click(move |_, window, cx| {
                    _ = row_ws.update(cx, |this, cx| {
                        this.switch_agent_session(path.clone(), window, cx);
                    });
                    _ = row_popup.update(cx, |state, cx| state.dismiss(window, cx));
                })
                .child(
                    div()
                        .w(px(8.))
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
                                        .text_size(meta_size)
                                        .when(is_selected || is_current, |t| t.font_semibold())
                                        .when(!is_selected && !is_current, |t| t.font_medium())
                                        .text_color(colors.ink)
                                        .truncate()
                                        .child(title),
                                )
                                .when_some(folder_badge, |row, folder| {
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
                                            .child(icon(IconName::Folder, colors.muted, 10.))
                                            .child(div().max_w(px(100.)).truncate().child(folder)),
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
                                            .flex_shrink_0()
                                            .gap_1()
                                            .px_1p5()
                                            .py(px(1.))
                                            .rounded(px(5.))
                                            .bg(colors.soft)
                                            .text_size(micro_size)
                                            .text_color(colors.muted)
                                            .child(icon(badge_icon, colors.muted, 10.))
                                            .when(!label.is_empty(), |b| {
                                                b.child(
                                                    div().max_w(px(90.)).truncate().child(label),
                                                )
                                            }),
                                    )
                                }),
                        )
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
                                .when(can_delete, |row| {
                                    let del_ws = workspace.clone();
                                    if is_confirm_delete {
                                        row.child(
                                            action_button(SharedString::from(format!(
                                                "agent-session-delete-confirm:{idx}"
                                            )))
                                            .debug_selector(move || {
                                                format!("agent-session-delete-confirm:{idx}")
                                            })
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
                                                    this.request_delete_agent_session_from_picker(
                                                        del_path.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }),
                                        )
                                    } else {
                                        row.child(
                                            compact_icon_button(
                                                SharedString::from(format!(
                                                    "agent-session-delete:{idx}"
                                                )),
                                                IconName::Trash,
                                                t!("agent.delete_session"),
                                            )
                                            .debug_selector(move || {
                                                format!("agent-session-delete:{idx}")
                                            })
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
                                            .on_click(
                                                move |_, window, cx| {
                                                    cx.stop_propagation();
                                                    _ = del_ws.update(cx, |this, cx| {
                                                    this.request_delete_agent_session_from_picker(
                                                        del_path.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                                },
                                            ),
                                        )
                                    }
                                }),
                        ),
                )
        };

        let mut list_children: Vec<AnyElement> = Vec::new();
        let mut inserted_other_divider = false;
        for (idx, item) in displayed.into_iter().enumerate() {
            if show_all && item.is_other_project && !inserted_other_divider {
                inserted_other_divider = true;
                list_children.push(
                    div()
                        .debug_selector(|| "agent-sessions-other-projects".into())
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
            list_children.push(render_row(idx, item).into_any_element());
        }
        let has_rows = !list_children.is_empty();

        let nav_down_ws = workspace.clone();
        let nav_up_ws = workspace.clone();
        let key_escape_ws = workspace.clone();
        let key_escape_popup = popup.clone();
        let mut picker_context = KeyContext::default();
        picker_context.add("AgentPanel");
        picker_context.add("AgentPicker");

        v_flex()
            .id("agent-session-picker")
            .debug_selector(|| "agent-session-picker".into())
            .key_context(picker_context)
            .w(width)
            .max_h(px(280.))
            .overflow_hidden()
            .capture_key_down(move |event: &KeyDownEvent, window, cx| {
                let mods = event.keystroke.modifiers;
                let ctrl_only =
                    mods.control && !mods.shift && !mods.alt && !mods.platform && !mods.function;
                if ctrl_only && matches!(event.keystroke.key.as_str(), "n" | "j") {
                    _ = nav_down_ws.update(cx, |this, cx| {
                        this.move_agent_session_picker_selection(1, window, cx);
                    });
                } else if ctrl_only && matches!(event.keystroke.key.as_str(), "p" | "k") {
                    _ = nav_up_ws.update(cx, |this, cx| {
                        this.move_agent_session_picker_selection(-1, window, cx);
                    });
                } else if crate::workspace::vim::is_escape_key(&event.keystroke) {
                    window.prevent_default();
                    cx.stop_propagation();
                    _ = key_escape_ws.update(cx, |this, cx| {
                        this.set_agent_session_picker_open(false, window, cx);
                        this.focus_open_agent_panel(window, cx);
                    });
                    _ = key_escape_popup.update(cx, |state, cx| state.dismiss(window, cx));
                }
            })
            .capture_action(move |_: &MoveDown, window, cx| {
                _ = move_down_ws.update(cx, |this, cx| {
                    this.move_agent_session_picker_selection(1, window, cx);
                });
            })
            .capture_action(move |_: &MoveUp, window, cx| {
                _ = move_up_ws.update(cx, |this, cx| {
                    this.move_agent_session_picker_selection(-1, window, cx);
                });
            })
            .capture_action(move |action: &InputEnter, window, cx| {
                if action.secondary || action.shift {
                    return;
                }
                let switched = enter_ws
                    .update(cx, |this, cx| {
                        let visible = this.visible_agent_sessions(cx);
                        let idx = this
                            .agent_panel
                            .session_picker_selected
                            .min(visible.len().saturating_sub(1));
                        if let Some(item) = visible.get(idx) {
                            let path = item.summary.path.clone();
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
                    this.focus_open_agent_panel(window, cx);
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
            .when(has_other_projects, |picker| {
                picker.child(
                    h_flex()
                        .px_2()
                        .py_1()
                        .gap_1()
                        .items_center()
                        .border_b_1()
                        .border_color(colors.border.opacity(0.35))
                        .child(
                            quiet_button("agent-sessions-this-project")
                                .debug_selector(|| "agent-sessions-this-project".into())
                                .h(px(20.))
                                .px_1p5()
                                .label_size(micro_size)
                                .toggled(!show_all)
                                .label(t!("agent.this_project", count = current_count))
                                .on_click(move |_, _, cx| {
                                    _ = this_proj_ws.update(cx, |this, cx| {
                                        this.agent_panel.sessions_show_all_projects = false;
                                        this.agent_panel.session_picker_selected = 0;
                                        this.agent_panel.sessions_auto_load_pages = 0;
                                        this.maybe_auto_load_more_agent_sessions(cx);
                                        cx.notify();
                                    });
                                }),
                        )
                        .child(
                            quiet_button("agent-sessions-all-projects")
                                .debug_selector(|| "agent-sessions-all-projects".into())
                                .h(px(20.))
                                .px_1p5()
                                .label_size(micro_size)
                                .toggled(show_all)
                                .label(t!("agent.all_projects", count = total_count))
                                .on_click(move |_, _, cx| {
                                    _ = all_proj_ws.update(cx, |this, cx| {
                                        this.agent_panel.sessions_show_all_projects = true;
                                        this.agent_panel.session_picker_selected = 0;
                                        this.agent_panel.sessions_auto_load_pages = 0;
                                        this.maybe_auto_load_more_agent_sessions(cx);
                                        cx.notify();
                                    });
                                }),
                        ),
                )
            })
            .child(
                v_flex()
                    .id("agent-session-picker-scroll-wrap")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .max_h(px(210.))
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
                            .when(self.agent_panel.sessions_loading && !has_rows, |list| {
                                list.child(
                                    h_flex()
                                        .px_2()
                                        .py_2()
                                        .gap_2()
                                        .items_center()
                                        .text_xs()
                                        .text_color(colors.muted)
                                        .child(
                                            Spinner::new().with_size(gpui_component::Size::XSmall),
                                        )
                                        .child(t!("agent.loading_sessions")),
                                )
                            })
                            .when_some(
                                self.agent_panel
                                    .sessions_error
                                    .as_ref()
                                    .filter(|_| !has_rows),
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
                                    && !self.agent_panel.sessions_loading_more
                                    && self.agent_panel.sessions_error.is_none()
                                    && self.agent_panel.sessions_next_cursor.is_none()
                                    && !has_rows,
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
                            .children(list_children)
                            .when(self.agent_panel.sessions_next_cursor.is_some(), |list| {
                                let loading_more = self.agent_panel.sessions_loading_more;
                                let can_fallback_button = !self.agent_panel.sessions_loading
                                    && (self.agent_panel.session_picker_scroll.max_offset().y
                                        <= px(0.)
                                        || self.agent_panel.sessions_error.is_some());
                                if loading_more {
                                    list.child(
                                        h_flex()
                                            .debug_selector(|| "agent-sessions-loading-more".into())
                                            .pt_1()
                                            .py_1()
                                            .gap_1p5()
                                            .justify_center()
                                            .items_center()
                                            .text_size(micro_size)
                                            .text_color(colors.muted)
                                            .child(
                                                Spinner::new()
                                                    .with_size(gpui_component::Size::XSmall),
                                            )
                                            .child(t!("agent.loading_sessions")),
                                    )
                                } else if can_fallback_button {
                                    list.child(
                                        h_flex().pt_1().justify_center().child(
                                            quiet_button("agent-sessions-load-more")
                                                .debug_selector(|| {
                                                    "agent-sessions-load-more".into()
                                                })
                                                .h(px(22.))
                                                .px_2()
                                                .label_size(micro_size)
                                                .label(t!("agent.load_more_sessions"))
                                                .on_click(move |_, _, cx| {
                                                    _ = load_more_ws.update(cx, |this, cx| {
                                                        this.load_more_agent_sessions(cx);
                                                    });
                                                }),
                                        ),
                                    )
                                } else {
                                    list
                                }
                            }),
                    )
                    .when(self.agent_panel.sessions_next_cursor.is_some(), |wrap| {
                        let scroll_for_canvas = self.agent_panel.session_picker_scroll.clone();
                        let scroll_for_wheel = self.agent_panel.session_picker_scroll.clone();
                        let loading = self.agent_panel.sessions_loading
                            || self.agent_panel.sessions_loading_more;
                        let has_error = self.agent_panel.sessions_error.is_some();
                        wrap.child(
                            canvas(
                                move |_, window, cx| {
                                    if loading || has_error {
                                        return;
                                    }
                                    let offset = scroll_for_canvas.offset();
                                    let max_offset = scroll_for_canvas.max_offset();
                                    if max_offset.y > px(0.)
                                        && (-offset.y + SESSION_PICKER_LOAD_MORE_THRESHOLD)
                                            >= max_offset.y
                                    {
                                        let ws = scroll_canvas_ws.clone();
                                        window.defer(cx, move |_, cx| {
                                            _ = ws.update(cx, |this, cx| {
                                                this.load_more_agent_sessions(cx);
                                            });
                                        });
                                    }
                                },
                                |_, (), _, _| {},
                            )
                            .absolute()
                            .size_0(),
                        )
                        .on_scroll(
                            move |event: &ScrollEvent, _window, cx| {
                                if event.delta.content_delta().y < px(0.)
                                    && scroll_for_wheel.max_offset().y <= px(0.)
                                {
                                    _ = scroll_wheel_ws.update(cx, |this, cx| {
                                        this.load_more_agent_sessions(cx);
                                    });
                                }
                            },
                        )
                    })
                    .child(pane_scrollbar(&self.agent_panel.session_picker_scroll)),
            )
            .into_any_element()
    }
}

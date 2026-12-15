use std::collections::BTreeSet;

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    Disableable as _, Icon, Sizable as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Enter as InputEnter, Escape as InputEscape, IndentInline, MoveDown, MoveUp, Textarea},
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit_assets::IconName;
use rust_i18n::t;

use crate::{
    agent::protocol::{AgentCommand, DeliveryMode},
    workspace::{Palette, Workspace, action_button, compact_icon_button, icon, quiet_button},
};

use super::{AtCompletionState, ContextAttachment};

const MAX_AT_COMPLETIONS: usize = 10;
const MAX_FILE_MENU_ITEMS: usize = 30;

impl Workspace {
    pub(super) fn update_at_completion(&mut self, cx: &mut Context<Self>) {
        let state = self.agent_panel.composer_input.read(cx);
        let text = state.value().to_string();
        let cursor = state.cursor().min(text.len());
        let before = &text[..cursor];

        let Some(at_pos) = before.rfind('@') else {
            self.agent_panel.at_completion = None;
            return;
        };
        if at_pos > 0 {
            let prev = before[..at_pos].chars().next_back();
            if prev.is_some_and(|ch| !ch.is_whitespace()) {
                self.agent_panel.at_completion = None;
                return;
            }
        }
        let query = &before[at_pos + 1..];
        if query.chars().any(char::is_whitespace) {
            self.agent_panel.at_completion = None;
            return;
        }

        let selected_index = self
            .agent_panel
            .at_completion
            .as_ref()
            .filter(|prev| prev.replace_range.start == at_pos)
            .map_or(0, |prev| prev.selected_index);
        self.agent_panel.at_completion = Some(AtCompletionState {
            replace_range: at_pos..cursor,
            query: query.to_owned(),
            selected_index,
        });
    }

    pub(super) fn collect_agent_repo_files(&self, query: &str, limit: usize) -> Vec<String> {
        let mut unique = BTreeSet::new();
        if let Some(repo) = &self.repository {
            for entries in repo.children.values() {
                for entry in entries {
                    if !entry.directory {
                        unique.insert(entry.path.to_string_lossy().into_owned());
                    }
                }
            }
        }
        for path in &self.agent_panel.repo_files_cache {
            unique.insert(path.clone());
        }
        for path in self.files.keys() {
            unique.insert(self.agent_display_path(path));
        }

        let active_path = self.active_file().map(|f| self.agent_display_path(&f.path));
        let query_lower = query.trim().to_ascii_lowercase();
        let mut matches: Vec<String> = unique
            .into_iter()
            .filter(|path| {
                query_lower.is_empty() || path.to_ascii_lowercase().contains(&query_lower)
            })
            .collect();

        matches.sort_by(|a, b| {
            let a_active = active_path.as_deref() == Some(a.as_str());
            let b_active = active_path.as_deref() == Some(b.as_str());
            b_active.cmp(&a_active).then_with(|| {
                let a_prefix =
                    !query_lower.is_empty() && a.to_ascii_lowercase().starts_with(&query_lower);
                let b_prefix =
                    !query_lower.is_empty() && b.to_ascii_lowercase().starts_with(&query_lower);
                b_prefix
                    .cmp(&a_prefix)
                    .then_with(|| a.len().cmp(&b.len()))
                    .then_with(|| a.cmp(b))
            })
        });
        matches.truncate(limit);
        matches
    }

    fn accept_selected_at_completion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let count = self
            .agent_panel
            .at_completion
            .as_ref()
            .map(|s| self.collect_agent_repo_files(&s.query, MAX_AT_COMPLETIONS))
            .unwrap_or_default();
        if let Some(state) = &self.agent_panel.at_completion {
            let idx = state.selected_index.min(count.len().saturating_sub(1));
            if let Some(chosen) = count.get(idx).cloned() {
                self.accept_at_completion(&chosen, window, cx);
                return;
            }
        }
        self.agent_panel.at_completion = None;
        cx.notify();
    }

    fn move_at_completion_selection(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(state) = &self.agent_panel.at_completion else {
            return false;
        };
        let count = self
            .collect_agent_repo_files(&state.query, MAX_AT_COMPLETIONS)
            .len();
        window.prevent_default();
        cx.stop_propagation();
        if count > 0
            && let Some(state) = &mut self.agent_panel.at_completion
        {
            let next = if forward {
                (state.selected_index + 1) % count
            } else if state.selected_index == 0 {
                count - 1
            } else {
                state.selected_index - 1
            };
            state.selected_index = next;
            self.agent_panel.at_completion_scroll.scroll_to_item(next);
            cx.notify();
        }
        true
    }

    fn accept_at_completion(&mut self, chosen: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.agent_panel.at_completion.take() else {
            return;
        };
        let current = self.agent_panel.composer_input.read(cx).value().to_string();
        let start = state.replace_range.start.min(current.len());
        let end = state.replace_range.end.min(current.len());
        let insertion = format!("@{chosen} ");
        let next = format!("{}{insertion}{}", &current[..start], &current[end..]);
        let caret = start + insertion.len();
        self.agent_panel.composer_input.update(cx, |input, cx| {
            input.set_value(next, window, cx);
            input.set_selected_range(caret..caret, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    pub(super) fn render_agent_composer(
        &self,
        _window: &Window,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let streaming = self.agent_panel.is_streaming_or_active();
        let has_selection = self.active_editor_has_selection(cx);
        let at_candidates = self
            .agent_panel
            .at_completion
            .as_ref()
            .map(|state| self.collect_agent_repo_files(&state.query, MAX_AT_COMPLETIONS))
            .unwrap_or_default();
        let at_selected = self
            .agent_panel
            .at_completion
            .as_ref()
            .map_or(0, |state| state.selected_index)
            .min(at_candidates.len().saturating_sub(1));

        let current_model_label = self
            .agent_panel
            .snapshot
            .model
            .as_ref()
            .map(|m| m.name.clone().unwrap_or_else(|| m.id.clone()))
            .unwrap_or_else(|| t!("agent.model").into_owned());
        let current_thinking = self
            .agent_panel
            .snapshot
            .thinking_level
            .clone()
            .unwrap_or_else(|| t!("agent.thinking_level").into_owned());

        let can_select_model = self.agent_panel.capabilities.supports_model_selection
            && !self.agent_panel.models.is_empty();
        let can_select_thinking = self.agent_panel.capabilities.supports_thinking_level
            && !self.agent_panel.thinking_levels.is_empty();
        let workspace = cx.weak_entity();
        let has_queue = !self.agent_panel.steering_queue.is_empty()
            || !self.agent_panel.follow_up_queue.is_empty();

        let at_popup = self.agent_panel.at_completion.as_ref().map(|_| {
            let candidates = at_candidates.clone();
            v_flex()
                .id("agent-at-completion-popup")
                .debug_selector(|| "agent-at-completion-popup".into())
                .absolute()
                .bottom_full()
                .left(px(8.))
                .right(px(8.))
                .mb(px(4.))
                .max_h(px(180.))
                .overflow_y_scroll()
                .track_scroll(&self.agent_panel.at_completion_scroll)
                .p_1()
                .gap_0p5()
                .rounded(px(8.))
                .bg(colors.elevated)
                .border_1()
                .border_color(colors.border)
                .shadow_lg()
                .when(candidates.is_empty(), |list| {
                    list.child(
                        div()
                            .px_2()
                            .py_1()
                            .text_xs()
                            .text_color(colors.muted)
                            .child(t!("agent.no_files_matching")),
                    )
                })
                .children(candidates.into_iter().enumerate().map(|(idx, path)| {
                    let selected = idx == at_selected;
                    let chosen = path.clone();
                    h_flex()
                        .id(SharedString::from(format!("agent-at-item:{idx}")))
                        .debug_selector(move || format!("agent-at-item:{idx}"))
                        .px_2()
                        .py_1()
                        .gap_1p5()
                        .items_center()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .when(selected, |row| row.bg(colors.hover))
                        .hover(|s| s.bg(colors.hover))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.accept_at_completion(&chosen, window, cx);
                        }))
                        .child(icon(IconName::FileText, colors.muted, 12.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(colors.ink)
                                .child(path),
                        )
                }))
                .into_any_element()
        });

        let has_prompt_text = !self
            .agent_panel
            .composer_input
            .read(cx)
            .value()
            .trim()
            .is_empty();
        let can_send = has_prompt_text || !self.agent_panel.attachments.is_empty();
        let can_compact = !streaming
            && self.agent_panel.capabilities.supports_compaction
            && !self.agent_panel.transcript.is_empty();
        let last_fork_entry = (!streaming && self.agent_panel.capabilities.supports_fork)
            .then(|| self.last_fork_entry_id())
            .flatten();
        let usage_pill = self.agent_panel.usage.as_ref().and_then(|u| {
            let total = if u.total_tokens > 0 {
                u.total_tokens
            } else {
                u.input + u.output + u.cache_read + u.cache_write
            };
            if total == 0 {
                return None;
            }
            let total_text = format_token_count(total);
            let label = match self
                .agent_panel
                .snapshot
                .model
                .as_ref()
                .and_then(|m| m.context_window)
                .filter(|w| *w > 0)
            {
                Some(window) => format!("{total_text} / {}", format_token_count(window)),
                None => total_text,
            };
            let detail = if u.cost_total > 0.0 {
                format!(
                    "in {} · out {} · cache {} · ${:.4}",
                    format_token_count(u.input),
                    format_token_count(u.output),
                    format_token_count(u.cache_read),
                    u.cost_total
                )
            } else {
                format!(
                    "in {} · out {} · cache {}",
                    format_token_count(u.input),
                    format_token_count(u.output),
                    format_token_count(u.cache_read)
                )
            };
            Some((label, detail))
        });

        v_flex()
            .id("agent-composer")
            .debug_selector(|| "agent-composer".into())
            .relative()
            .flex_shrink_0()
            .w_full()
            .p_2()
            .gap_1p5()
            .border_t_1()
            .border_color(colors.border)
            .bg(colors.soft.opacity(0.35))
            .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                let key = event.keystroke.key.as_str();
                let mods = event.keystroke.modifiers;

                if this.agent_panel.at_completion.is_some() {
                    match key {
                        "down" if !mods.modified() => {
                            this.move_at_completion_selection(true, window, cx);
                            return;
                        }
                        "up" if !mods.modified() => {
                            this.move_at_completion_selection(false, window, cx);
                            return;
                        }
                        "tab" | "enter" if !mods.modified() => {
                            window.prevent_default();
                            cx.stop_propagation();
                            this.accept_selected_at_completion(window, cx);
                            return;
                        }
                        "escape" if !mods.modified() => {
                            window.prevent_default();
                            cx.stop_propagation();
                            this.agent_panel.at_completion = None;
                            cx.notify();
                            return;
                        }
                        _ => {}
                    }
                }

                if key == "enter" && mods.alt && !mods.shift && !mods.control && !mods.platform {
                    window.prevent_default();
                    cx.stop_propagation();
                    let delivery = if this.agent_panel.is_streaming_or_active() {
                        DeliveryMode::FollowUp
                    } else {
                        DeliveryMode::Normal
                    };
                    this.send_agent_prompt(delivery, window, cx);
                } else if key == "escape" && !mods.modified() {
                    if this.agent_panel.pending_interaction.is_some() {
                        return;
                    }
                    if this.agent_panel.is_streaming_or_active() {
                        window.prevent_default();
                        cx.stop_propagation();
                        this.abort_agent_run(window, cx);
                    }
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                this.move_at_completion_selection(true, window, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                this.move_at_completion_selection(false, window, cx);
            }))
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                if this.agent_panel.at_completion.is_some() {
                    window.prevent_default();
                    cx.stop_propagation();
                    this.accept_selected_at_completion(window, cx);
                }
            }))
            .capture_action(cx.listener(|this, action: &InputEnter, window, cx| {
                if !action.secondary && !action.shift && this.agent_panel.at_completion.is_some() {
                    window.prevent_default();
                    cx.stop_propagation();
                    this.accept_selected_at_completion(window, cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &InputEscape, window, cx| {
                if this.agent_panel.at_completion.is_some() {
                    window.prevent_default();
                    cx.stop_propagation();
                    this.agent_panel.at_completion = None;
                    cx.notify();
                } else if this.agent_panel.is_streaming_or_active() {
                    window.prevent_default();
                    cx.stop_propagation();
                    this.abort_agent_run(window, cx);
                }
            }))
            .when_some(at_popup, |composer, popup| composer.child(popup))
            .when(has_queue, |composer| {
                composer.child(
                    h_flex()
                        .id("agent-queue-pills")
                        .debug_selector(|| "agent-queue-pills".into())
                        .flex_wrap()
                        .gap_1()
                        .children(self.agent_panel.steering_queue.iter().enumerate().map(
                            |(idx, item)| {
                                div()
                                    .id(SharedString::from(format!("agent-steer-pill:{idx}")))
                                    .px_1p5()
                                    .py(px(1.))
                                    .rounded(px(4.))
                                    .bg(colors.accent.opacity(0.14))
                                    .text_size(px(10.5))
                                    .text_color(colors.accent)
                                    .max_w(px(220.))
                                    .truncate()
                                    .child(t!("agent.queued_steer", text = item))
                            },
                        ))
                        .children(self.agent_panel.follow_up_queue.iter().enumerate().map(
                            |(idx, item)| {
                                div()
                                    .id(SharedString::from(format!("agent-followup-pill:{idx}")))
                                    .px_1p5()
                                    .py(px(1.))
                                    .rounded(px(4.))
                                    .bg(colors.soft)
                                    .border_1()
                                    .border_color(colors.border)
                                    .text_size(px(10.5))
                                    .text_color(colors.muted)
                                    .max_w(px(220.))
                                    .truncate()
                                    .child(t!("agent.queued_follow_up", text = item))
                            },
                        )),
                )
            })
            .when(!self.agent_panel.attachments.is_empty(), |composer| {
                composer.child(
                    h_flex()
                        .id("agent-attachment-strip")
                        .debug_selector(|| "agent-attachment-strip".into())
                        .flex_wrap()
                        .gap_1()
                        .items_center()
                        .children(
                            self.agent_panel
                                .attachments
                                .iter()
                                .enumerate()
                                .map(|(idx, att)| {
                                    let icon_name = match att {
                                        ContextAttachment::File { .. } => IconName::FileText,
                                        ContextAttachment::Selection { .. } => IconName::Code,
                                        ContextAttachment::LeanGoal { .. } => IconName::Sparkles,
                                    };
                                    let label = att.chip_label();
                                    let jump_path = att.path().to_owned();
                                    let jump_line = att.line();
                                    h_flex()
                                        .id(SharedString::from(format!("agent-att-chip:{idx}")))
                                        .debug_selector(move || format!("agent-att-chip:{idx}"))
                                        .h(px(22.))
                                        .pl_1p5()
                                        .pr_1()
                                        .gap_1()
                                        .items_center()
                                        .rounded(px(5.))
                                        .bg(colors.bg)
                                        .border_1()
                                        .border_color(colors.accent.opacity(0.45))
                                        .child(
                                            h_flex()
                                                .id(SharedString::from(format!(
                                                    "agent-att-jump:{idx}"
                                                )))
                                                .gap_1()
                                                .items_center()
                                                .cursor_pointer()
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    this.open_agent_repo_path(
                                                        &jump_path, jump_line, window, cx,
                                                    );
                                                }))
                                                .child(icon(icon_name, colors.accent, 11.))
                                                .child(
                                                    div()
                                                        .text_size(px(11.))
                                                        .text_color(colors.ink)
                                                        .child(label),
                                                ),
                                        )
                                        .child(
                                            compact_icon_button(
                                                SharedString::from(format!(
                                                    "agent-att-remove:{idx}"
                                                )),
                                                IconName::X,
                                                t!("common.close"),
                                            )
                                            .size(px(16.))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if idx < this.agent_panel.attachments.len() {
                                                    this.agent_panel.attachments.remove(idx);
                                                    cx.notify();
                                                }
                                            })),
                                        )
                                }),
                        ),
                )
            })
            .child(
                div()
                    .w_full()
                    .rounded(px(8.))
                    .bg(colors.bg)
                    .border_1()
                    .border_color(colors.border)
                    .px_1()
                    .py_1()
                    .child(
                        Textarea::new(&self.agent_panel.composer_input)
                            .appearance(false)
                            .bordered(false)
                            .small()
                            .aria_label(t!("agent.title")),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_1()
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .items_center()
                            .child({
                                let workspace = workspace.clone();
                                compact_icon_button(
                                    "agent-attach-file",
                                    IconName::Plus,
                                    t!("agent.attach_file"),
                                )
                                .debug_selector(|| "agent-attach-file".into())
                                .dropdown_menu_with_anchor(
                                    Anchor::BottomLeft,
                                    move |mut menu, _, cx| {
                                        let repo_files = workspace
                                            .read_with(cx, |this, _| {
                                                this.collect_agent_repo_files("", MAX_FILE_MENU_ITEMS)
                                            })
                                            .unwrap_or_default();
                                        if repo_files.is_empty() {
                                            return menu.item(PopupMenuItem::label(t!(
                                                "agent.no_files_matching"
                                            )));
                                        }
                                        for rel in &repo_files {
                                            let ws = workspace.clone();
                                            let path = rel.clone();
                                            menu = menu.item(
                                                PopupMenuItem::new(rel.clone()).on_click(
                                                    move |_, window, cx| {
                                                        _ = ws.update(cx, |this, cx| {
                                                            let attachment =
                                                                ContextAttachment::File {
                                                                    path: path.clone(),
                                                                };
                                                            if !this
                                                                .agent_panel
                                                                .attachments
                                                                .contains(&attachment)
                                                            {
                                                                this.agent_panel
                                                                    .attachments
                                                                    .push(attachment);
                                                            }
                                                            this.focus_agent_composer(window, cx);
                                                            cx.notify();
                                                        });
                                                    },
                                                ),
                                            );
                                        }
                                        menu
                                    },
                                )
                            })
                            .when(has_selection, |row| {
                                row.child(
                                    compact_icon_button(
                                        "agent-attach-selection",
                                        IconName::Code,
                                        t!("agent.attach_selection"),
                                    )
                                    .debug_selector(|| "agent-attach-selection".into())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.attach_active_selection_to_agent(false, window, cx);
                                    })),
                                )
                            })
                            .when(can_select_model, |row| {
                                let workspace = workspace.clone();
                                row.child(
                                    quiet_button("agent-model-picker")
                                        .debug_selector(|| "agent-model-picker".into())
                                        .h(px(22.))
                                        .px_1p5()
                                        .max_w(px(150.))
                                        .label_size(px(11.))
                                        .label(current_model_label)
                                        .dropdown_menu_with_anchor(
                                            Anchor::BottomLeft,
                                            move |mut menu, _, cx| {
                                                let Some((models, handle, current_id)) = workspace
                                                    .read_with(cx, |this, _| {
                                                        (
                                                            this.agent_panel.models.clone(),
                                                            this.agent_panel.active_handle.clone(),
                                                            this.agent_panel
                                                                .snapshot
                                                                .model
                                                                .as_ref()
                                                                .map(|m| m.id.clone()),
                                                        )
                                                    })
                                                    .ok()
                                                else {
                                                    return menu;
                                                };
                                                for model in &models {
                                                    let handle = handle.clone();
                                                    let provider = model.provider.clone();
                                                    let model_id = model.id.clone();
                                                    let title = model
                                                        .name
                                                        .clone()
                                                        .unwrap_or_else(|| model.id.clone());
                                                    let checked =
                                                        current_id.as_deref() == Some(model.id.as_str());
                                                    menu = menu.item(
                                                        PopupMenuItem::new(title)
                                                            .checked(checked)
                                                            .on_click(move |_, _, _| {
                                                                if let Some(h) = &handle {
                                                                    _ = h.driver.send(
                                                                        AgentCommand::SetModel {
                                                                            provider: provider
                                                                                .clone(),
                                                                            model_id: model_id
                                                                                .clone(),
                                                                        },
                                                                    );
                                                                }
                                                            }),
                                                    );
                                                }
                                                menu
                                            },
                                        ),
                                )
                            })
                            .when(can_select_thinking, |row| {
                                let workspace = workspace.clone();
                                row.child(
                                    quiet_button("agent-thinking-picker")
                                        .debug_selector(|| "agent-thinking-picker".into())
                                        .h(px(22.))
                                        .px_1p5()
                                        .label_size(px(11.))
                                        .label(current_thinking)
                                        .dropdown_menu_with_anchor(
                                            Anchor::BottomLeft,
                                            move |mut menu, _, cx| {
                                                let Some((levels, handle, current_level)) =
                                                    workspace
                                                        .read_with(cx, |this, _| {
                                                            (
                                                                this.agent_panel
                                                                    .thinking_levels
                                                                    .clone(),
                                                                this.agent_panel
                                                                    .active_handle
                                                                    .clone(),
                                                                this.agent_panel
                                                                    .snapshot
                                                                    .thinking_level
                                                                    .clone(),
                                                            )
                                                        })
                                                        .ok()
                                                else {
                                                    return menu;
                                                };
                                                for level in &levels {
                                                    let handle = handle.clone();
                                                    let lvl = level.clone();
                                                    let checked =
                                                        current_level.as_deref() == Some(level.as_str());
                                                    menu = menu.item(
                                                        PopupMenuItem::new(level.clone())
                                                            .checked(checked)
                                                            .on_click(move |_, _, _| {
                                                                if let Some(h) = &handle {
                                                                    _ = h.driver.send(
                                                                        AgentCommand::SetThinkingLevel {
                                                                            level: lvl.clone(),
                                                                        },
                                                                    );
                                                                }
                                                            }),
                                                    );
                                                }
                                                menu
                                            },
                                        ),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap_1()
                            .items_center()
                            .when(streaming, |row| {
                                row.child(
                                    action_button("agent-stop-button")
                                        .debug_selector(|| "agent-stop-button".into())
                                        .danger()
                                        .xsmall()
                                        .icon(Icon::new(IconName::Square).size(px(10.)))
                                        .label(t!("agent.abort"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.abort_agent_run(window, cx);
                                        })),
                                )
                                .when(self.agent_panel.capabilities.supports_follow_up, |r| {
                                    r.child(
                                        action_button("agent-followup-button")
                                            .debug_selector(|| "agent-followup-button".into())
                                            .secondary()
                                            .xsmall()
                                            .disabled(!can_send)
                                            .label(t!("agent.follow_up"))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.send_agent_prompt(
                                                    DeliveryMode::FollowUp,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                })
                                .child(
                                    action_button("agent-steer-button")
                                        .debug_selector(|| "agent-steer-button".into())
                                        .primary()
                                        .xsmall()
                                        .disabled(!can_send)
                                        .label(t!("agent.steer"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.send_agent_prompt(
                                                DeliveryMode::Steer,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                            })
                            .when(!streaming, |row| {
                                row.when_some(usage_pill, |r, (label, detail)| {
                                    r.child(
                                        quiet_button("agent-usage-pill")
                                            .debug_selector(|| "agent-usage-pill".into())
                                            .h(px(20.))
                                            .px_1p5()
                                            .label_size(px(10.5))
                                            .label(label)
                                            .tooltip(detail),
                                    )
                                })
                                .when(can_compact, |r| {
                                    r.child(
                                        compact_icon_button(
                                            "agent-compact-button",
                                            IconName::Minimize2,
                                            t!("agent.compact_context"),
                                        )
                                        .debug_selector(|| "agent-compact-button".into())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.compact_agent_context(window, cx);
                                        })),
                                    )
                                })
                                .when_some(last_fork_entry, |r, entry_id| {
                                    r.child(
                                        compact_icon_button(
                                            "agent-undo-button",
                                            IconName::RotateCcw,
                                            t!("agent.undo_last_turn_tooltip"),
                                        )
                                        .debug_selector(|| "agent-undo-button".into())
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.fork_agent_from_entry(
                                                entry_id.clone(),
                                                window,
                                                cx,
                                            );
                                        })),
                                    )
                                })
                                .child(
                                    action_button("agent-send-button")
                                        .debug_selector(|| "agent-send-button".into())
                                        .primary()
                                        .xsmall()
                                        .disabled(!can_send)
                                        .icon(Icon::new(IconName::Send).size(px(11.)))
                                        .label(t!("agent.send"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.send_agent_prompt(
                                                DeliveryMode::Normal,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }
}

fn format_token_count(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

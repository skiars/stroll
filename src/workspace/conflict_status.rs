use std::path::Path;

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _, WindowExt as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputState},
    popover::Popover,
    scroll::ScrollableElement as _,
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit_assets::IconName;
use rust_i18n::t;

use crate::git::{ConflictOperationAction, ConflictOperationKind, ConflictSession};

use super::{
    Palette, STATUS_BUTTON_HEIGHT, Workspace, action_button, conflict_editor, dialog_action_button,
    file_name, file_type_icon, icon, quiet_button,
};

#[derive(Default)]
pub(super) struct ConflictStatusState {
    pub(super) merge_message: Option<Entity<InputState>>,
    last_merge_message: String,
}

impl ConflictStatusState {
    pub(super) fn sync_merge_message(
        &mut self,
        session: Option<&ConflictSession>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(ConflictOperationKind::Merge { message, .. }) =
            session.and_then(|s| s.operation.as_ref())
        else {
            self.merge_message = None;
            self.last_merge_message.clear();
            return;
        };

        let first_line = message.lines().next().unwrap_or_default().to_owned();
        if let Some(input) = &self.merge_message {
            if self.last_merge_message != first_line {
                self.last_merge_message = first_line.clone();
                input.update(cx, |input, cx| input.set_value(first_line, window, cx));
            }
        } else {
            self.last_merge_message = first_line.clone();
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t!("conflict.merge_message_placeholder"))
                    .default_value(first_line)
            });
            self.merge_message = Some(input);
        }
    }

    pub(super) fn clear(&mut self) {
        self.merge_message = None;
        self.last_merge_message.clear();
    }
}

fn operation_header(session: &ConflictSession) -> (IconName, String, Option<String>) {
    match &session.operation {
        Some(ConflictOperationKind::Merge { incoming, .. }) => (
            IconName::GitMerge,
            t!("conflict.op_merge_plain").into_owned(),
            incoming.clone(),
        ),
        Some(ConflictOperationKind::Rebase {
            step, commit, onto, ..
        }) => {
            let title = match step {
                Some((cur, total)) => {
                    t!("conflict.op_rebase_step", current = cur, total = total).into_owned()
                }
                None => t!("conflict.op_rebase").into_owned(),
            };
            let subtitle = commit
                .as_ref()
                .map(|c| {
                    if c.subject.is_empty() {
                        c.short.clone()
                    } else {
                        format!("{} · {}", c.short, c.subject)
                    }
                })
                .or_else(|| onto.clone());
            (IconName::GitBranch, title, subtitle)
        }
        Some(ConflictOperationKind::CherryPick { step, commit }) => {
            let title = match step {
                Some((cur, total)) => {
                    t!("conflict.op_cherry_pick_step", current = cur, total = total).into_owned()
                }
                None => t!("conflict.op_cherry_pick").into_owned(),
            };
            let subtitle = commit.as_ref().map(|c| {
                if c.subject.is_empty() {
                    c.short.clone()
                } else {
                    format!("{} · {}", c.short, c.subject)
                }
            });
            (IconName::GitCommitHorizontal, title, subtitle)
        }
        Some(ConflictOperationKind::Revert { step, commit }) => {
            let title = match step {
                Some((cur, total)) => {
                    t!("conflict.op_revert_step", current = cur, total = total).into_owned()
                }
                None => t!("conflict.op_revert").into_owned(),
            };
            let subtitle = commit.as_ref().map(|c| {
                if c.subject.is_empty() {
                    c.short.clone()
                } else {
                    format!("{} · {}", c.short, c.subject)
                }
            });
            (IconName::RotateCcw, title, subtitle)
        }
        Some(ConflictOperationKind::Unmerged) | None => (
            IconName::GitMergeConflict,
            t!("conflict.op_unmerged").into_owned(),
            None,
        ),
    }
}

fn confirm_conflict_action(
    workspace: WeakEntity<Workspace>,
    action: ConflictOperationAction,
    op_title: String,
    window: &mut Window,
    cx: &mut App,
) {
    let is_abort = matches!(action, ConflictOperationAction::Abort);
    let title: SharedString = if is_abort {
        t!("conflict.confirm_abort_title", op = &op_title).into()
    } else {
        t!("conflict.confirm_skip_title").into()
    };
    let detail: SharedString = if is_abort {
        t!("conflict.confirm_abort_detail").into()
    } else {
        t!("conflict.confirm_skip_detail").into()
    };
    let confirm_label: SharedString = if is_abort {
        t!("conflict.abort_op").into()
    } else {
        t!("conflict.skip_op").into()
    };

    window.open_dialog(cx, move |dialog, _, _| {
        let workspace = workspace.clone();
        let ok_workspace = workspace.clone();
        let action = action.clone();
        let ok_action = action.clone();
        dialog
            .centered()
            .width(px(440.))
            .title(title.clone())
            .on_ok(move |_, window, cx| {
                _ = ok_workspace.update(cx, |this, cx| {
                    this.run_conflict_operation(ok_action.clone(), window, cx);
                });
                true
            })
            .child(div().text_sm().child(detail.clone()))
            .footer(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(dialog_action_button(
                        action_button("conflict-confirm-cancel")
                            .secondary()
                            .label(t!("common.cancel")),
                        false,
                        |window, cx| window.close_dialog(cx),
                    ))
                    .child(
                        dialog_action_button(
                            action_button("conflict-confirm-accept")
                                .icon(if is_abort {
                                    IconName::OctagonX
                                } else {
                                    IconName::SkipForward
                                })
                                .map(|btn| {
                                    if is_abort {
                                        btn.danger()
                                    } else {
                                        btn.primary()
                                    }
                                })
                                .label(confirm_label.clone()),
                            false,
                            move |window, cx| {
                                window.close_dialog(cx);
                                _ = workspace.update(cx, |this, cx| {
                                    this.run_conflict_operation(action.clone(), window, cx);
                                });
                            },
                        )
                        .initial_focus(true),
                    ),
            )
    });
}

impl Workspace {
    /// Renders the status-bar icon-only conflict trigger and its popover when a conflict session is active.
    pub(super) fn status_conflict_indicator(
        &self,
        colors: Palette,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement> {
        let session = self.conflict_session.as_ref()?;
        let unresolved_count = session.unresolved.len();
        let all_resolved = unresolved_count == 0;
        let op_short = conflict_editor::operation_short_title(session.operation.as_ref());

        let tooltip: String = if all_resolved {
            t!("conflict.status_ready_tooltip", op = &op_short).into_owned()
        } else if unresolved_count == 1 {
            t!("conflict.status_unresolved_tooltip_one", op = &op_short).into_owned()
        } else {
            t!(
                "conflict.status_unresolved_tooltip",
                op = &op_short,
                count = unresolved_count
            )
            .into_owned()
        };

        let (glyph, color) = if all_resolved {
            (IconName::CircleCheck, cx.theme().success)
        } else {
            (IconName::GitMergeConflict, colors.warning)
        };

        let workspace = cx.weak_entity();
        let popover = Popover::new("conflict-status")
            .dropdown_motion()
            .anchor(Anchor::BottomRight)
            .scrollable(false)
            .offset(px(6.))
            .p_3()
            .open(self.conflict_ui.conflict_status_open)
            .on_open_change(cx.listener(|this, &open, _, cx| {
                this.conflict_ui.conflict_status_open = open;
                cx.notify();
            }))
            .trigger(
                quiet_button("conflict-status-trigger")
                    .debug_selector(|| "conflict-status-trigger".into())
                    .with_size(STATUS_BUTTON_HEIGHT)
                    .size(STATUS_BUTTON_HEIGHT)
                    .p_0()
                    .icon_size(px(14.))
                    .accessibility_label(tooltip.clone())
                    .icon(Icon::new(glyph).text_color(color)),
            )
            .content({
                let workspace = workspace.clone();
                move |_, window, cx| {
                    workspace
                        .read_with(cx, |this, cx| {
                            this.conflict_status_panel(
                                workspace.clone(),
                                window.viewport_size(),
                                colors,
                                cx,
                            )
                            .into_any_element()
                        })
                        .unwrap_or_else(|_| div().into_any_element())
                }
            });

        Some(
            h_flex()
                .flex_shrink_0()
                .id("conflict-status-tooltip-trigger")
                .debug_selector(|| "status-conflict-indicator".into())
                .when(!self.conflict_ui.conflict_status_open, |trigger| {
                    let tooltip = tooltip.clone();
                    trigger.managed_tooltip(move |window, cx| {
                        Tooltip::new(tooltip.clone()).build(window, cx)
                    })
                })
                .child(popover),
        )
    }

    fn conflict_status_panel(
        &self,
        workspace: WeakEntity<Self>,
        viewport: Size<Pixels>,
        colors: Palette,
        cx: &App,
    ) -> impl IntoElement {
        let Some(session) = &self.conflict_session else {
            return v_flex().into_any_element();
        };
        let (op_icon, op_title, subtitle) = operation_header(session);
        let unresolved_count = session.unresolved.len();
        let resolved_count = session.resolved.len();
        let all_resolved = unresolved_count == 0;
        let body_height = (viewport.height - px(160.)).max(px(120.)).min(px(320.));

        let mut list = v_flex()
            .id("conflict-status-list")
            .gap_1()
            .max_h(body_height)
            .overflow_y_popup_scrollbar();

        if unresolved_count == 0 && resolved_count == 0 {
            list = list.child(
                div()
                    .py_3()
                    .px_1()
                    .text_color(colors.muted)
                    .child(t!("conflict.popover_empty")),
            );
        }

        if unresolved_count > 0 {
            list = list.child(
                div()
                    .px_1()
                    .pt_1()
                    .text_size(px(11.))
                    .font_semibold()
                    .text_color(colors.muted)
                    .child(t!("conflict.popover_unresolved", count = unresolved_count)),
            );
            for (ix, entry) in session.unresolved.iter().enumerate() {
                let path = Path::new(&entry.path);
                let name = file_name(path).to_owned();
                let dir = path
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned())
                    .filter(|s| !s.is_empty());
                let hunk_count = self
                    .files
                    .get(path)
                    .map(|f| f.conflict.conflict_count())
                    .filter(|&c| c > 0);
                let ws_click = workspace.clone();
                let click_path = entry.path.clone();
                list = list.child(
                    quiet_button(("conflict-popover-unresolved", ix))
                        .w_full()
                        .h_auto()
                        .px_2()
                        .py_1()
                        .justify_between()
                        .on_click(move |_, window, cx| {
                            _ = ws_click.update(cx, |this, cx| {
                                this.open_conflict_in_workspace(Path::new(&click_path), window, cx);
                            });
                        })
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .gap_2()
                                .items_center()
                                .justify_between()
                                .child(
                                    h_flex()
                                        .min_w_0()
                                        .flex_1()
                                        .gap_2()
                                        .items_center()
                                        .child(file_type_icon(
                                            self.repository.as_deref(),
                                            &self.config.file_associations,
                                            path,
                                            self.file_formats.get(path).copied(),
                                            colors,
                                            14.,
                                        ))
                                        .child(
                                            v_flex()
                                                .min_w_0()
                                                .flex_1()
                                                .items_start()
                                                .child(
                                                    div()
                                                        .w_full()
                                                        .truncate()
                                                        .text_size(px(12.))
                                                        .text_color(colors.ink)
                                                        .child(name),
                                                )
                                                .when_some(dir, |col, dir| {
                                                    col.child(
                                                        div()
                                                            .w_full()
                                                            .truncate()
                                                            .text_size(px(10.5))
                                                            .text_color(colors.muted)
                                                            .child(dir),
                                                    )
                                                }),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .gap_1p5()
                                        .items_center()
                                        .when_some(hunk_count, |row, count| {
                                            let label = if count == 1 {
                                                t!("conflict.popover_hunks_one")
                                            } else {
                                                t!("conflict.popover_hunks", count = count)
                                            };
                                            row.child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(colors.muted)
                                                    .child(label),
                                            )
                                        })
                                        .child(
                                            div()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded(px(4.))
                                                .bg(colors.warning.opacity(0.16))
                                                .text_size(px(10.5))
                                                .font_semibold()
                                                .text_color(colors.warning)
                                                .child(entry.kind.code()),
                                        ),
                                ),
                        ),
                );
            }
        }

        if resolved_count > 0 {
            list = list.child(
                div()
                    .px_1()
                    .pt_2()
                    .text_size(px(11.))
                    .font_semibold()
                    .text_color(colors.muted)
                    .child(t!("conflict.popover_resolved", count = resolved_count)),
            );
            for (ix, rel) in session.resolved.iter().enumerate() {
                let path = Path::new(rel);
                let name = file_name(path).to_owned();
                let dir = path
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned())
                    .filter(|s| !s.is_empty());
                let ws_click = workspace.clone();
                let click_path = rel.clone();
                list = list.child(
                    quiet_button(("conflict-popover-resolved", ix))
                        .w_full()
                        .h_auto()
                        .px_2()
                        .py_1()
                        .on_click(move |_, window, cx| {
                            _ = ws_click.update(cx, |this, cx| {
                                this.open_conflict_in_workspace(Path::new(&click_path), window, cx);
                            });
                        })
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .gap_2()
                                .items_center()
                                .child(icon(IconName::CircleCheck, cx.theme().success, 13.))
                                .child(
                                    v_flex()
                                        .min_w_0()
                                        .flex_1()
                                        .items_start()
                                        .child(
                                            div()
                                                .w_full()
                                                .truncate()
                                                .text_size(px(12.))
                                                .text_color(colors.muted)
                                                .child(name),
                                        )
                                        .when_some(dir, |col, dir| {
                                            col.child(
                                                div()
                                                    .w_full()
                                                    .truncate()
                                                    .text_size(px(10.5))
                                                    .text_color(colors.muted.opacity(0.8))
                                                    .child(dir),
                                            )
                                        }),
                                ),
                        ),
                );
            }
        }

        let footer = match &session.operation {
            Some(ConflictOperationKind::Merge { .. }) => {
                let ws_abort = workspace.clone();
                let ws_complete = workspace.clone();
                let op_title_abort = op_title.clone();
                let merge_input = self.conflict_ui.conflict_status.merge_message.clone();
                let merge_input_read = merge_input.clone();
                let merge_empty = merge_input
                    .as_ref()
                    .is_some_and(|input| input.read(cx).value().trim().is_empty());
                Some(
                    v_flex()
                        .pt_2()
                        .mt_1()
                        .border_t_1()
                        .border_color(colors.border)
                        .gap_2()
                        .when_some(merge_input, |col, input| {
                            col.child(Input::new(&input).small().w_full())
                        })
                        .child(
                            h_flex()
                                .justify_between()
                                .gap_2()
                                .child(
                                    action_button("conflict-popover-abort")
                                        .small()
                                        .danger()
                                        .disabled(self.conflict_busy)
                                        .icon(IconName::OctagonX)
                                        .icon_size(px(12.))
                                        .label(t!("conflict.abort_op"))
                                        .on_click(move |_, window, cx| {
                                            _ = ws_abort.update(cx, |this, _| {
                                                this.conflict_ui.conflict_status_open = false;
                                            });
                                            confirm_conflict_action(
                                                ws_abort.clone(),
                                                ConflictOperationAction::Abort,
                                                op_title_abort.clone(),
                                                window,
                                                cx,
                                            );
                                        }),
                                )
                                .child(
                                    action_button("conflict-popover-complete-merge")
                                        .small()
                                        .primary()
                                        .disabled(
                                            !all_resolved || self.conflict_busy || merge_empty,
                                        )
                                        .icon(IconName::GitMerge)
                                        .icon_size(px(12.))
                                        .label(t!("conflict.complete_merge"))
                                        .on_click(move |_, window, cx| {
                                            let msg = merge_input_read
                                                .as_ref()
                                                .map(|input| input.read(cx).value().to_string())
                                                .filter(|m| !m.trim().is_empty());
                                            _ = ws_complete.update(cx, |this, cx| {
                                                this.run_conflict_operation(
                                                    ConflictOperationAction::Continue {
                                                        message: msg,
                                                    },
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }),
                                ),
                        )
                        .into_any_element(),
                )
            }
            Some(
                ConflictOperationKind::Rebase { .. }
                | ConflictOperationKind::CherryPick { .. }
                | ConflictOperationKind::Revert { .. },
            ) => {
                let ws_continue = workspace.clone();
                let ws_skip = workspace.clone();
                let ws_abort = workspace.clone();
                let op_title_skip = op_title.clone();
                let op_title_abort = op_title.clone();
                Some(
                    h_flex()
                        .pt_2()
                        .mt_1()
                        .border_t_1()
                        .border_color(colors.border)
                        .justify_between()
                        .gap_2()
                        .child(
                            h_flex()
                                .gap_1p5()
                                .child(
                                    action_button("conflict-popover-abort")
                                        .small()
                                        .danger()
                                        .disabled(self.conflict_busy)
                                        .icon(IconName::OctagonX)
                                        .icon_size(px(12.))
                                        .label(t!("conflict.abort_op"))
                                        .on_click(move |_, window, cx| {
                                            _ = ws_abort.update(cx, |this, _| {
                                                this.conflict_ui.conflict_status_open = false;
                                            });
                                            confirm_conflict_action(
                                                ws_abort.clone(),
                                                ConflictOperationAction::Abort,
                                                op_title_abort.clone(),
                                                window,
                                                cx,
                                            );
                                        }),
                                )
                                .child(
                                    action_button("conflict-popover-skip")
                                        .small()
                                        .secondary()
                                        .disabled(self.conflict_busy)
                                        .icon(IconName::SkipForward)
                                        .icon_size(px(12.))
                                        .label(t!("conflict.skip_op"))
                                        .on_click(move |_, window, cx| {
                                            _ = ws_skip.update(cx, |this, _| {
                                                this.conflict_ui.conflict_status_open = false;
                                            });
                                            confirm_conflict_action(
                                                ws_skip.clone(),
                                                ConflictOperationAction::Skip,
                                                op_title_skip.clone(),
                                                window,
                                                cx,
                                            );
                                        }),
                                ),
                        )
                        .child(
                            action_button("conflict-popover-continue")
                                .small()
                                .primary()
                                .disabled(!all_resolved || self.conflict_busy)
                                .icon(IconName::Play)
                                .icon_size(px(12.))
                                .label(t!("conflict.continue_op"))
                                .on_click(move |_, window, cx| {
                                    _ = ws_continue.update(cx, |this, cx| {
                                        this.run_conflict_operation(
                                            ConflictOperationAction::Continue { message: None },
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                        )
                        .into_any_element(),
                )
            }
            Some(ConflictOperationKind::Unmerged) | None => None,
        };

        v_flex()
            .debug_selector(|| "conflict-status-panel".into())
            .w(px(340.).min((viewport.width - px(42.)).max(px(0.))))
            .gap_1()
            .text_size(px(12.))
            .child(
                v_flex()
                    .px_1()
                    .pb_1()
                    .border_b_1()
                    .border_color(colors.border)
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(icon(
                                op_icon,
                                if all_resolved {
                                    cx.theme().success
                                } else {
                                    colors.warning
                                },
                                14.,
                            ))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_semibold()
                                    .text_size(px(13.))
                                    .text_color(colors.ink)
                                    .child(op_title),
                            ),
                    )
                    .when_some(subtitle, |col, subtitle| {
                        col.child(
                            div()
                                .w_full()
                                .truncate()
                                .text_size(px(11.))
                                .text_color(colors.muted)
                                .child(subtitle),
                        )
                    }),
            )
            .child(list)
            .children(footer)
            .into_any_element()
    }
}

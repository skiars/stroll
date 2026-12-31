use gpui_component::{
    Icon, WindowExt as _, button::ButtonCustomVariant, checkbox::Checkbox, input::Input,
    notification::NotificationType, window_paddings,
};

use super::*;
use crate::workspace::{pane_scrollbar, ui_code_font};

const STASH_ROW_HEIGHT: Pixels = px(54.);

pub(super) struct StashPanelState {
    pub(super) entries: Vec<git::StashEntry>,
    pub(super) loading: bool,
    pub(super) error: Option<String>,
    pub(super) search_input: Entity<InputState>,
    pub(super) scroll: UniformListScrollHandle,
    pub(super) query: String,
    _search_subscription: Subscription,
}

impl StashPanelState {
    pub(super) fn new(window: &mut Window, cx: &mut Context<GitPanel>) -> Self {
        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("git.search_stashes"))
                .clean_on_escape()
        });
        let subscription = cx.subscribe_in(
            &search_input,
            window,
            |panel, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    panel.stash.query = input.read(cx).value().trim().to_lowercase();
                    App::notify(cx, panel.history_pane.entity_id());
                }
            },
        );
        Self {
            entries: Vec::new(),
            loading: false,
            error: None,
            search_input,
            scroll: UniformListScrollHandle::new(),
            query: String::new(),
            _search_subscription: subscription,
        }
    }
}

struct StashCreateDialog {
    panel: WeakEntity<GitPanel>,
    message: Entity<InputState>,
    include_untracked: bool,
    keep_index: bool,
    pending: bool,
    error: Option<String>,
    _input_events: Subscription,
}

impl StashCreateDialog {
    fn open(window: &mut Window, cx: &mut Context<GitPanel>) {
        let weak_panel = cx.weak_entity();
        let message = cx
            .new(|cx| InputState::new(window, cx).placeholder(t!("git.stash_message_placeholder")));
        let dialog = cx.new(|cx| {
            let input_events =
                cx.subscribe_in(&message, window, |this: &mut Self, _, event, window, cx| {
                    match event {
                        InputEvent::PressEnter { .. } => this.submit(window, cx),
                        InputEvent::Change => {
                            this.error = None;
                            cx.notify();
                        }
                        _ => {}
                    }
                });
            Self {
                panel: weak_panel,
                message,
                include_untracked: false,
                keep_index: false,
                pending: false,
                error: None,
                _input_events: input_events,
            }
        });
        let focus = dialog.read(cx).message.read(cx).focus_handle(cx);
        window.defer(cx, move |window, cx| focus.focus(window, cx));
        window.open_dialog(cx, move |surface, _, _| {
            let cancel_dialog = dialog.clone();
            surface
                .margin_top(px(80.))
                .py(px(16.))
                .width(px(440.))
                .close_button(false)
                .child(dialog.clone())
                .on_cancel(move |_, _, cx| !cancel_dialog.read(cx).pending)
                .on_ok(|_, _, _| false)
        });
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending {
            return;
        }
        let Some(panel) = self.panel.upgrade() else {
            return;
        };
        let raw_message = self.message.read(cx).value().trim().to_owned();
        let request = git::StashSaveRequest {
            message: (!raw_message.is_empty()).then_some(raw_message),
            include_untracked: self.include_untracked,
            keep_index: self.keep_index,
        };
        let dialog_weak = cx.weak_entity();
        let needs_save = panel.read(cx).has_unsaved_worktree_changes(cx);
        if needs_save {
            panel.update(cx, |panel, cx| {
                panel.save_worktree_drafts(window, cx, move |_, window, cx| {
                    window.defer(cx, move |window, cx| {
                        _ = dialog_weak.update(cx, |dialog, cx| dialog.submit(window, cx));
                    });
                });
            });
            return;
        }

        let backend = panel.read(cx).backend.clone();
        if panel.read(cx).writes_busy(cx) {
            self.error = Some(t!("git.git_busy").into_owned());
            cx.notify();
            return;
        }
        self.pending = true;
        self.error = None;
        panel.update(cx, |panel, cx| {
            panel.management_busy = true;
            cx.notify();
        });
        let task = cx.background_spawn(async move { backend.stash_save(request) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            _ = panel.update(cx, |panel, cx| {
                panel.management_busy = false;
                cx.notify();
            });
            _ = this.update_in(cx, |this, window, cx| {
                this.pending = false;
                match result {
                    Ok(()) => {
                        window.close_dialog(cx);
                        _ = panel.update(cx, |panel, cx| {
                            super::super::toast::post(
                                super::super::toast::Message::new(
                                    NotificationType::Success,
                                    t!("git.stash_saved"),
                                ),
                                window,
                                cx,
                            );
                            panel.refresh(window, cx);
                        });
                    }
                    Err(error) => {
                        this.error = Some(error.to_string());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }
}

impl Render for StashCreateDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = Palette::for_mode(cx.theme().mode);
        let viewport_height = window.viewport_size().height;
        let paddings = window_paddings(window);
        let max_h = (viewport_height - paddings.top - paddings.bottom - px(140.)).max(px(120.));
        v_flex()
            .id("git-stash-create-dialog")
            .debug_selector(|| "git-stash-create-dialog".into())
            .gap_3()
            .w_full()
            .max_h(max_h)
            .overflow_y_scroll()
            .child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(div().font_semibold().child(t!("git.stash_save_title")))
                    .child(
                        icon_button("git-stash-create-close", IconName::X, t!("common.close"))
                            .disabled(self.pending)
                            .on_click(cx.listener(|this, _, window, cx| {
                                if !this.pending {
                                    window.close_dialog(cx);
                                }
                            })),
                    ),
            )
            .when_some(self.error.as_ref(), |body, error| {
                body.child(message(error.clone(), colors.danger))
            })
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_size(GIT_TEXT_SIZE)
                            .text_color(colors.muted)
                            .child(t!("git.stash_message_label")),
                    )
                    .child(
                        div()
                            .debug_selector(|| "git-stash-message-input".into())
                            .child(Input::new(&self.message).small().disabled(self.pending)),
                    ),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        Checkbox::new("git-stash-include-untracked")
                            .debug_selector(|| "git-stash-include-untracked".into())
                            .small()
                            .label(t!("git.stash_include_untracked").into_owned())
                            .checked(self.include_untracked)
                            .disabled(self.pending)
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                this.include_untracked = *checked;
                                this.error = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Checkbox::new("git-stash-keep-index")
                            .debug_selector(|| "git-stash-keep-index".into())
                            .small()
                            .label(t!("git.stash_keep_index").into_owned())
                            .checked(self.keep_index)
                            .disabled(self.pending)
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                this.keep_index = *checked;
                                this.error = None;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(crate::workspace::dialog_action_button(
                        action_button("git-stash-create-cancel")
                            .debug_selector(|| "git-stash-create-cancel".into())
                            .secondary()
                            .label(t!("common.cancel")),
                        self.pending,
                        |window, cx| window.close_dialog(cx),
                    ))
                    .child(crate::workspace::dialog_action_button(
                        action_button("git-stash-create-apply")
                            .debug_selector(|| "git-stash-create-apply".into())
                            .primary()
                            .label(if self.pending {
                                t!("git.stash_saving")
                            } else {
                                t!("git.stash_save_action")
                            }),
                        self.pending,
                        {
                            let dialog = cx.entity();
                            move |window, cx| {
                                dialog.update(cx, |this, cx| this.submit(window, cx));
                            }
                        },
                    )),
            )
    }
}

struct StashDropDialog {
    panel: WeakEntity<GitPanel>,
    selector: String,
    oid: String,
    message: String,
    pending: bool,
    error: Option<String>,
}

impl StashDropDialog {
    fn open(
        selector: String,
        oid: String,
        message: String,
        window: &mut Window,
        cx: &mut Context<GitPanel>,
    ) {
        let weak_panel = cx.weak_entity();
        let dialog = cx.new(|_| Self {
            panel: weak_panel,
            selector,
            oid,
            message,
            pending: false,
            error: None,
        });
        window.open_dialog(cx, move |surface, _, _| {
            let cancel_dialog = dialog.clone();
            let confirm_dialog = dialog.clone();
            surface
                .margin_top(px(80.))
                .py(px(16.))
                .width(px(420.))
                .close_button(false)
                .child(dialog.clone())
                .on_cancel(move |_, _, cx| !cancel_dialog.read(cx).pending)
                .on_ok(move |_, window, cx| {
                    confirm_dialog.update(cx, |this, cx| {
                        if !this.pending {
                            this.confirm(window, cx);
                        }
                    });
                    false
                })
        });
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending {
            return;
        }
        let Some(panel) = self.panel.upgrade() else {
            return;
        };
        if panel.read(cx).writes_busy(cx) {
            self.error = Some(t!("git.git_busy").into_owned());
            cx.notify();
            return;
        }
        let backend = panel.read(cx).backend.clone();
        let selector = self.selector.clone();
        let oid = self.oid.clone();
        self.pending = true;
        self.error = None;
        panel.update(cx, |panel, cx| {
            panel.management_busy = true;
            cx.notify();
        });
        let dropped_oid = oid.clone();
        let task = cx.background_spawn(async move { backend.stash_drop(&selector, &oid) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            _ = panel.update(cx, |panel, cx| {
                panel.management_busy = false;
                cx.notify();
            });
            _ = this.update_in(cx, |this, window, cx| {
                this.pending = false;
                match result {
                    Ok(()) => {
                        window.close_dialog(cx);
                        _ = panel.update(cx, |panel, cx| {
                            if matches!(&panel.selection, Some(Selection::Stash(selected)) if selected == &dropped_oid) {
                                panel.load_review(Selection::Worktree(Mode::All), false, window, cx);
                            }
                            super::super::toast::post(
                                super::super::toast::Message::new(
                                    NotificationType::Success,
                                    t!("git.stash_dropped"),
                                ),
                                window,
                                cx,
                            );
                            panel.refresh(window, cx);
                        });
                    }
                    Err(error) => {
                        this.error = Some(error.to_string());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }
}

impl Render for StashDropDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = Palette::for_mode(cx.theme().mode);
        v_flex()
            .id("git-stash-drop-dialog")
            .debug_selector(|| "git-stash-drop-dialog".into())
            .gap_3()
            .w_full()
            .child(div().font_semibold().child(t!("git.stash_drop_title")))
            .when_some(self.error.as_ref(), |body, error| {
                body.child(message(error.clone(), colors.danger))
            })
            .child(
                div()
                    .text_size(GIT_TEXT_SIZE)
                    .text_color(colors.muted)
                    .child(t!(
                        "git.stash_drop_detail",
                        selector = self.selector,
                        message = self.message
                    )),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(crate::workspace::dialog_action_button(
                        action_button("git-stash-drop-cancel")
                            .debug_selector(|| "git-stash-drop-cancel".into())
                            .secondary()
                            .label(t!("common.cancel")),
                        self.pending,
                        |window, cx| window.close_dialog(cx),
                    ))
                    .child(
                        crate::workspace::dialog_action_button(
                            action_button("git-stash-drop-confirm")
                                .debug_selector(|| "git-stash-drop-confirm".into())
                                .danger()
                                .label(t!("git.stash_drop_title")),
                            self.pending,
                            {
                                let dialog = cx.entity();
                                move |window, cx| {
                                    dialog.update(cx, |this, cx| this.confirm(window, cx));
                                }
                            },
                        )
                        .initial_focus(true),
                    ),
            )
    }
}

impl GitPanel {
    pub(super) fn has_stashable_changes(&self) -> bool {
        self.history
            .as_ref()
            .is_some_and(|history| !history.changes.is_empty())
            || self.worktree_counts != (0, 0, 0)
    }

    pub(super) fn open_stash_create_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.writes_busy(cx) || !self.has_stashable_changes() {
            return;
        }
        StashCreateDialog::open(window, cx);
    }

    pub(super) fn confirm_drop_stash(
        &mut self,
        selector: String,
        oid: String,
        message: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.writes_busy(cx) {
            return;
        }
        StashDropDialog::open(selector, oid, message, window, cx);
    }

    pub(super) fn apply_stash(
        &mut self,
        selector: String,
        oid: String,
        pop: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.writes_busy(cx) {
            return;
        }
        if self.has_unsaved_worktree_changes(cx) {
            self.save_worktree_drafts(window, cx, move |panel, window, cx| {
                panel.apply_stash(selector, oid, pop, window, cx);
            });
            return;
        }
        let backend = self.backend.clone();
        self.management_busy = true;
        let apply_oid = oid.clone();
        let task = cx.background_spawn(async move { backend.stash_apply(&selector, &oid, pop) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.management_busy = false;
                match result {
                    Ok(git::StashApplyResult { conflicts: true }) => {
                        super::super::toast::post(
                            super::super::toast::Message::new(
                                NotificationType::Warning,
                                t!("git.stash_apply_conflicts"),
                            ),
                            window,
                            cx,
                        );
                        this.load_review(Selection::Worktree(Mode::All), false, window, cx);
                    }
                    Ok(git::StashApplyResult { conflicts: false }) => {
                        if pop
                            && matches!(&this.selection, Some(Selection::Stash(selected)) if selected == &apply_oid)
                        {
                            this.load_review(Selection::Worktree(Mode::All), false, window, cx);
                        }
                        super::super::toast::post(
                            super::super::toast::Message::new(
                                NotificationType::Success,
                                if pop {
                                    t!("git.stash_popped")
                                } else {
                                    t!("git.stash_applied")
                                },
                            ),
                            window,
                            cx,
                        );
                    }
                    Err(error) => this.report_operation_error(error, window, cx),
                }
                this.refresh(window, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn refresh_stashes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        self.stash.loading = true;
        let task = cx.background_spawn(async move { backend.stash_list() });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            _ = this.update_in(cx, |this, _, cx| {
                this.stash.loading = false;
                match result {
                    Ok(entries) => {
                        this.stash.entries = entries;
                        this.stash.error = None;
                    }
                    Err(error) => {
                        this.stash.error = Some(error.to_string());
                    }
                }
                App::notify(cx, this.history_pane.entity_id());
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_stash_pane_body(
        &self,
        colors: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let busy = self.writes_busy(cx);
        let has_changes = self.has_stashable_changes();
        let can_create = !busy && has_changes && self.backend.supports_tags_and_stash();
        let create_tooltip = if busy {
            t!("git.git_busy")
        } else if !self.backend.supports_tags_and_stash() {
            t!("git.upgrade_management")
        } else if !has_changes {
            t!("git.stash_nothing_to_save")
        } else {
            t!("git.stash_save_title")
        };

        let query = &self.stash.query;
        let filtered: Vec<git::StashEntry> = self
            .stash
            .entries
            .iter()
            .filter(|entry| {
                query.is_empty()
                    || entry.message.to_lowercase().contains(query)
                    || entry.selector.to_lowercase().contains(query)
                    || entry
                        .branch
                        .as_deref()
                        .is_some_and(|branch| branch.to_lowercase().contains(query))
            })
            .cloned()
            .collect();

        let count = filtered.len();
        let selected_oid = match &self.selection {
            Some(Selection::Stash(oid)) => Some(oid.clone()),
            _ => None,
        };
        let weak = cx.weak_entity();
        let mode = cx.theme().mode;
        let main = graph::main_color(mode);
        let selected_color = colors.elevated.blend(main.opacity(0.09));
        let now = git_time::unix_now();
        let code_font = ui_code_font(cx);

        let header = h_flex()
            .px_3()
            .pb_2()
            .gap_2()
            .flex_shrink_0()
            .child(
                action_button("git-stash-create")
                    .debug_selector(|| "git-stash-create".into())
                    .flex_shrink_0()
                    .small()
                    .secondary()
                    .icon(
                        Icon::new(IconName::Plus)
                            .with_size(px(14.))
                            .when(can_create, |glyph| glyph.text_color(colors.accent)),
                    )
                    .label(t!("git.stash_save_button"))
                    .tooltip(create_tooltip)
                    .disabled(!can_create)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_stash_create_dialog(window, cx);
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .debug_selector(|| "git-stash-search".into())
                    .child(search_input(
                        &self.stash.search_input,
                        "git-stash-search",
                        window,
                        cx,
                    )),
            );

        let list = uniform_list("git-stash-list", count, move |range, _, cx| {
            range
                .map(|ix| {
                    let entry = &filtered[ix];
                    let selected = selected_oid.as_deref() == Some(entry.oid.as_str());
                    let age = git_time::relative_age(now.saturating_sub(entry.timestamp));

                    let select_view = weak.clone();
                    let select_oid = entry.oid.clone();

                    let apply_view = weak.clone();
                    let apply_selector = entry.selector.clone();
                    let apply_oid = entry.oid.clone();

                    let pop_view = weak.clone();
                    let pop_selector = entry.selector.clone();
                    let pop_oid = entry.oid.clone();

                    let drop_view = weak.clone();
                    let drop_selector = entry.selector.clone();
                    let drop_oid = entry.oid.clone();
                    let drop_message = entry.message.clone();

                    let menu_view = weak.clone();
                    let menu_entry = entry.clone();

                    v_flex()
                        .id(("git-stash-row", ix))
                        .debug_selector(move || format!("git-stash-row:{ix}"))
                        .h(STASH_ROW_HEIGHT)
                        .w_full()
                        .justify_center()
                        .px(px(12.))
                        .pr(history_rows::right_inset())
                        .gap(px(3.))
                        .cursor_pointer()
                        .aria_selected(selected)
                        .when(selected, |row| row.bg(selected_color))
                        .when(!selected, |row| row.hover(|style| style.bg(colors.hover)))
                        .on_click(move |_, window, cx| {
                            _ = select_view.update(cx, |this, cx| {
                                this.load_review(
                                    Selection::Stash(select_oid.clone()),
                                    false,
                                    window,
                                    cx,
                                );
                            });
                        })
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .gap_1p5()
                                .items_center()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(text_base_size(cx)))
                                        .child(entry.message.clone()),
                                )
                                .child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .gap_0p5()
                                        .child(
                                            compact_icon_button(
                                                ("git-stash-apply", ix),
                                                IconName::Play,
                                                t!("git.stash_apply"),
                                            )
                                            .debug_selector(move || format!("git-stash-apply:{ix}"))
                                            .disabled(busy)
                                            .on_click(
                                                move |_, window, cx| {
                                                    cx.stop_propagation();
                                                    _ = apply_view.update(cx, |this, cx| {
                                                        this.apply_stash(
                                                            apply_selector.clone(),
                                                            apply_oid.clone(),
                                                            false,
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                },
                                            ),
                                        )
                                        .child(
                                            compact_icon_button(
                                                ("git-stash-pop", ix),
                                                IconName::ArrowUpRight,
                                                t!("git.stash_pop"),
                                            )
                                            .debug_selector(move || format!("git-stash-pop:{ix}"))
                                            .disabled(busy)
                                            .on_click(
                                                move |_, window, cx| {
                                                    cx.stop_propagation();
                                                    _ = pop_view.update(cx, |this, cx| {
                                                        this.apply_stash(
                                                            pop_selector.clone(),
                                                            pop_oid.clone(),
                                                            true,
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                },
                                            ),
                                        )
                                        .child(
                                            compact_icon_button(
                                                ("git-stash-drop", ix),
                                                IconName::Trash,
                                                t!("git.stash_drop"),
                                            )
                                            .custom(
                                                ButtonCustomVariant::new(cx)
                                                    .foreground(colors.danger)
                                                    .hover(colors.danger.alpha(0.12))
                                                    .active(colors.danger.alpha(0.20)),
                                            )
                                            .debug_selector(move || format!("git-stash-drop:{ix}"))
                                            .disabled(busy)
                                            .on_click(
                                                move |_, window, cx| {
                                                    cx.stop_propagation();
                                                    _ = drop_view.update(cx, |this, cx| {
                                                        this.confirm_drop_stash(
                                                            drop_selector.clone(),
                                                            drop_oid.clone(),
                                                            drop_message.clone(),
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                },
                                            ),
                                        ),
                                ),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .gap_1p5()
                                .items_center()
                                .text_size(GIT_TEXT_SIZE)
                                .text_color(colors.muted)
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(5.))
                                        .rounded(px(4.))
                                        .bg(colors.soft)
                                        .text_size(GIT_BADGE_SIZE)
                                        .font_family(code_font.clone())
                                        .child(entry.selector.clone()),
                                )
                                .when_some(entry.branch.as_ref(), |row, branch| {
                                    row.child(
                                        h_flex()
                                            .min_w_0()
                                            .gap(px(3.))
                                            .items_center()
                                            .child(icon(IconName::GitBranch, colors.muted, 10.))
                                            .child(
                                                div().min_w_0().truncate().child(branch.clone()),
                                            ),
                                    )
                                })
                                .child(div().flex_shrink_0().child(age)),
                        )
                        .context_menu(move |menu, _, _| {
                            let apply_view = menu_view.clone();
                            let apply_entry = menu_entry.clone();
                            let pop_view = menu_view.clone();
                            let pop_entry = menu_entry.clone();
                            let drop_view = menu_view.clone();
                            let drop_entry = menu_entry.clone();
                            menu.item(
                                PopupMenuItem::new(t!("git.stash_apply"))
                                    .icon(IconName::Play)
                                    .disabled(busy)
                                    .on_click(move |_, window, cx| {
                                        _ = apply_view.update(cx, |this, cx| {
                                            this.apply_stash(
                                                apply_entry.selector.clone(),
                                                apply_entry.oid.clone(),
                                                false,
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new(t!("git.stash_pop"))
                                    .icon(IconName::ArrowUpRight)
                                    .disabled(busy)
                                    .on_click(move |_, window, cx| {
                                        _ = pop_view.update(cx, |this, cx| {
                                            this.apply_stash(
                                                pop_entry.selector.clone(),
                                                pop_entry.oid.clone(),
                                                true,
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                            )
                            .separator()
                            .item(
                                PopupMenuItem::new(t!("git.stash_drop"))
                                    .icon(management::menu_icon(
                                        IconName::Trash,
                                        Some(colors.danger),
                                        !busy,
                                    ))
                                    .disabled(busy)
                                    .on_click(move |_, window, cx| {
                                        _ = drop_view.update(cx, |this, cx| {
                                            this.confirm_drop_stash(
                                                drop_entry.selector.clone(),
                                                drop_entry.oid.clone(),
                                                drop_entry.message.clone(),
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                            )
                        })
                        .into_any_element()
                })
                .collect()
        })
        .track_scroll(&self.stash.scroll)
        .size_full();

        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(header)
            .when_some(self.stash.error.clone(), |panel, error| {
                panel.child(message(error, colors.warning))
            })
            .when(count > 0, |panel| {
                panel.child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .child(list)
                        .child(
                            div().absolute().inset_0().child(
                                pane_scrollbar(&self.stash.scroll)
                                    .id("git-stash-scroll")
                                    .viewport_from_layout(),
                            ),
                        ),
                )
            })
            .when(count == 0 && self.stash.error.is_none(), |panel| {
                panel.child(message(
                    if self.stash.loading && self.stash.entries.is_empty() {
                        t!("git.loading_stashes")
                    } else if !self.stash.query.is_empty() {
                        t!("git.no_matching_stashes")
                    } else {
                        t!("git.no_stashes")
                    },
                    colors.muted,
                ))
            })
    }
}

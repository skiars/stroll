use gpui_component::{Size as ControlSize, StyleSized as _, ThemeMode, menu::PopupMenu};

use super::*;
use crate::workspace::{pane_scrollbar, search_field_background, ui_code_font};

const REFLOG_ROW_HEIGHT: Pixels = px(54.);
const REFLOG_PAGE_THRESHOLD: usize = 20;

pub(super) struct ReflogPanelState {
    pub(super) reference: String,
    pub(super) entries: Vec<git::ReflogEntry>,
    pub(super) more: bool,
    pub(super) loading: bool,
    pub(super) error: Option<String>,
    pub(super) page_error: Option<String>,
    pub(super) search_input: Entity<InputState>,
    pub(super) query: String,
    pub(super) scroll: UniformListScrollHandle,
    generation: u64,
    _search_subscription: Subscription,
}

impl ReflogPanelState {
    pub(super) fn new(window: &mut Window, cx: &mut Context<GitPanel>) -> Self {
        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("git.search_reflog"))
                .clean_on_escape()
        });
        let subscription = cx.subscribe_in(
            &search_input,
            window,
            |panel, input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    panel.reflog.query = input.read(cx).value().trim().to_owned();
                    panel.refresh_reflog(false, window, cx);
                }
            },
        );
        Self {
            reference: "HEAD".to_owned(),
            entries: Vec::new(),
            more: false,
            loading: false,
            error: None,
            page_error: None,
            search_input,
            query: String::new(),
            scroll: UniformListScrollHandle::new(),
            generation: 0,
            _search_subscription: subscription,
        }
    }
}

fn action_color(action: &str, colors: Palette, mode: ThemeMode, cx: &App) -> Hsla {
    let lower = action.to_ascii_lowercase();
    if lower.starts_with("commit") {
        colors.accent
    } else if lower.starts_with("rebase") || lower.starts_with("cherry-pick") {
        rgb(if mode.is_dark() { 0xceb5ff } else { 0x5829b6 }).into()
    } else if lower.starts_with("reset") {
        colors.warning
    } else if lower.starts_with("merge") {
        cx.theme().success
    } else {
        colors.muted
    }
}

fn reflog_summary(entry: &git::ReflogEntry) -> SharedString {
    if !entry.message.is_empty() {
        entry.message.clone().into()
    } else if !entry.subject.is_empty() {
        entry.subject.clone().into()
    } else {
        t!("git.empty_subject").into()
    }
}

impl GitPanel {
    pub(super) fn set_reflog_reference(
        &mut self,
        reference: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.reflog.reference == reference {
            return;
        }
        self.reflog.reference = reference;
        self.reflog.entries.clear();
        self.reflog.more = false;
        self.reflog.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.refresh_reflog(false, window, cx);
    }

    pub(super) fn refresh_reflog(
        &mut self,
        next_page: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if next_page && (self.reflog.loading || !self.reflog.more) {
            return;
        }
        if !self.backend.supports_reflog_and_history_tools() {
            self.reflog.loading = false;
            self.reflog.entries.clear();
            self.reflog.more = false;
            self.reflog.error = Some(t!("git.upgrade_management").into_owned());
            App::notify(cx, self.history_pane.entity_id());
            cx.notify();
            return;
        }
        self.reflog.generation += 1;
        let generation = self.reflog.generation;
        let offset = if next_page {
            self.reflog.entries.len()
        } else {
            0
        };
        let reference = self.reflog.reference.clone();
        let query = self.reflog.query.clone();
        let backend = self.backend.clone();
        self.reflog.loading = true;
        self.reflog.page_error = None;
        if !next_page {
            self.reflog.error = None;
        }
        let task = cx.background_spawn(async move { backend.reflog(&reference, &query, offset) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            _ = this.update_in(cx, |panel, _, cx| {
                if panel.reflog.generation != generation {
                    return;
                }
                panel.reflog.loading = false;
                match result {
                    Ok(page) => {
                        if next_page {
                            panel.reflog.entries.extend(page.entries);
                        } else {
                            panel.reflog.entries = page.entries;
                        }
                        panel.reflog.more = page.more;
                        panel.reflog.error = None;
                        panel.reflog.page_error = None;
                    }
                    Err(error) => {
                        if next_page {
                            panel.reflog.page_error = Some(error.to_string());
                        } else {
                            panel.reflog.entries.clear();
                            panel.reflog.more = false;
                            panel.reflog.error = Some(error.to_string());
                        }
                    }
                }
                App::notify(cx, panel.history_pane.entity_id());
                cx.notify();
            });
        })
        .detach();
        App::notify(cx, self.history_pane.entity_id());
    }

    pub(super) fn render_reflog_pane_body(
        &self,
        colors: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let weak = cx.weak_entity();
        let current_ref = self.reflog.reference.clone();
        let ref_label = if current_ref == "HEAD" {
            SharedString::from("HEAD")
        } else {
            SharedString::from(
                current_ref
                    .strip_prefix("refs/heads/")
                    .unwrap_or(&current_ref)
                    .to_owned(),
            )
        };
        let branches: Vec<(String, String)> = self
            .history
            .as_ref()
            .map(|history| {
                history
                    .branches
                    .iter()
                    .filter(|branch| !branch.remote)
                    .map(|branch| (branch.reference.clone(), branch.label.clone()))
                    .collect()
            })
            .unwrap_or_default();

        let ref_button = quiet_button("git-reflog-ref-trigger")
            .debug_selector(|| "git-reflog-ref-trigger".into())
            .w_full()
            .input_h(ControlSize::default())
            .border_1()
            .border_color(cx.theme().input)
            .bg(search_field_background(cx))
            .px(px(7.))
            .accessibility_label(t!("git.reflog_reference"))
            .child(
                h_flex()
                    .size_full()
                    .gap(px(6.))
                    .text_size(cx.theme().control_font_size)
                    .text_color(colors.ink)
                    .child(icon(IconName::GitBranch, colors.accent, 13.))
                    .child(div().flex_1().min_w_0().truncate().child(ref_label))
                    .child(icon(IconName::ChevronDown, colors.muted, 12.)),
            )
            .dropdown_menu(move |mut menu, _, _| {
                let head_view = weak.clone();
                let selected_head = current_ref == "HEAD";
                menu = menu.min_w(px(180.)).check_side(gpui_component::Side::Right);
                menu = menu.item_with_check(
                    PopupMenuItem::new("HEAD")
                        .icon(IconName::RotateCcwClock)
                        .on_click(move |_, window, cx| {
                            _ = head_view.update(cx, |panel, cx| {
                                panel.set_reflog_reference("HEAD".to_owned(), window, cx);
                            });
                        }),
                    selected_head,
                );
                if !branches.is_empty() {
                    menu = menu.separator();
                    for (reference, label) in &branches {
                        let branch_view = weak.clone();
                        let reference_val = reference.clone();
                        let checked = current_ref == *reference;
                        menu = menu.item_with_check(
                            PopupMenuItem::new(label.clone())
                                .icon(IconName::GitBranch)
                                .on_click(move |_, window, cx| {
                                    _ = branch_view.update(cx, |panel, cx| {
                                        panel.set_reflog_reference(
                                            reference_val.clone(),
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                            checked,
                        );
                    }
                }
                menu
            });

        let header = v_flex()
            .px_3()
            .pb_2()
            .gap_2()
            .flex_shrink_0()
            .child(ref_button)
            .child(
                div()
                    .debug_selector(|| "git-reflog-search".into())
                    .child(search_input(
                        &self.reflog.search_input,
                        "git-reflog-search",
                        window,
                        cx,
                    )),
            );

        let entries = self.reflog.entries.clone();
        let count = entries.len();
        let page_available =
            self.reflog.more && !self.reflog.loading && self.reflog.page_error.is_none();
        let selected_oid = match &self.selection {
            Some(Selection::Commit(oid, _)) => Some(oid.clone()),
            _ => None,
        };
        let weak = cx.weak_entity();
        let mode = cx.theme().mode;
        let main = graph::main_color(mode);
        let selected_color = colors.elevated.blend(main.opacity(0.09));
        let now = git_time::unix_now();
        let code_font = ui_code_font(cx);

        let list = uniform_list("git-reflog-list", count, move |range, _, cx| {
            range
                .map(|ix| {
                    let entry = &entries[ix];
                    let selected = selected_oid.as_deref() == Some(entry.oid.as_str());
                    let summary = reflog_summary(entry);
                    let age = git_time::relative_age(now.saturating_sub(entry.timestamp));
                    let badge_color = action_color(&entry.action, colors, mode, cx);
                    let action_text = if entry.action.is_empty() {
                        t!("git.reflog").into_owned()
                    } else {
                        entry.action.clone()
                    };

                    let select_view = weak.clone();
                    let select_oid = entry.oid.clone();
                    let menu_view = weak.clone();
                    let menu_entry = entry.clone();

                    v_flex()
                        .id(("git-reflog-row", ix))
                        .debug_selector(move || format!("git-reflog-row:{ix}"))
                        .h(REFLOG_ROW_HEIGHT)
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
                                    Selection::Commit(select_oid.clone(), None),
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
                                        .flex_shrink_0()
                                        .px(px(5.))
                                        .rounded(px(4.))
                                        .bg(badge_color.alpha(0.14))
                                        .text_color(badge_color)
                                        .text_size(GIT_BADGE_SIZE)
                                        .child(action_text),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(text_base_size(cx)))
                                        .child(summary),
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
                                        .font_family(code_font.clone())
                                        .child(entry.selector.clone()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .font_family(code_font.clone())
                                        .child(entry.short.clone()),
                                )
                                .child(div().flex_shrink_0().child(age)),
                        )
                        .context_menu(move |menu, window, cx| {
                            let entry = menu_entry.clone();
                            let view = menu_view.clone();
                            let build =
                                move |mut menu: PopupMenu,
                                      cherry_pick: Option<PopupMenuItem>,
                                      window: &mut Window,
                                      cx: &mut Context<PopupMenu>| {
                                    let oid_copy = entry.oid.clone();
                                    let short_copy = entry.short.clone();
                                    let short_label =
                                        t!("git.short_commit_id", id = entry.short.as_str());
                                    let busy = view
                                        .read_with(cx, |panel, cx| panel.writes_busy(cx))
                                        .unwrap_or(true);
                                    let create_color =
                                        management::create_action_color(cx.theme().mode);
                                    let subject_text = reflog_summary(&entry).to_string();
                                    let start = management::StartPoint::Commit {
                                        oid: entry.oid.clone(),
                                        short: entry.short.clone(),
                                        subject: subject_text.clone(),
                                    };
                                    let copy_items = vec![
                                        PopupMenuItem::new(t!("git.commit_id"))
                                            .icon(IconName::Hash)
                                            .on_click(move |_, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    oid_copy.clone(),
                                                ));
                                            }),
                                        PopupMenuItem::new(short_label)
                                            .icon(IconName::Hash)
                                            .on_click(move |_, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    short_copy.clone(),
                                                ));
                                            }),
                                    ];
                                    menu = append_submenu(
                                        menu,
                                        IconName::Copy,
                                        t!("git.copy_commit"),
                                        copy_items,
                                        window,
                                        cx,
                                    );
                                    menu = menu
                                        .separator()
                                        .item({
                                            let branch_view = view.clone();
                                            let start = start.clone();
                                            PopupMenuItem::new(t!("git.branch_create_from"))
                                                .icon(management::menu_icon(
                                                    IconName::Plus,
                                                    Some(create_color),
                                                    !busy,
                                                ))
                                                .disabled(busy)
                                                .on_click(move |_, window, cx| {
                                                    _ = branch_view.update(cx, |panel, cx| {
                                                        panel.open_branch_form(
                                                            start.clone(),
                                                            false,
                                                            String::new(),
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                })
                                        })
                                        .item({
                                            let tree_view = view.clone();
                                            let start = start.clone();
                                            PopupMenuItem::new(t!("git.new_worktree_menu"))
                                                .icon(management::menu_icon(
                                                    IconName::FolderGit2,
                                                    Some(create_color),
                                                    !busy,
                                                ))
                                                .disabled(busy)
                                                .on_click(move |_, window, cx| {
                                                    _ = tree_view.update(cx, |panel, cx| {
                                                        panel.open_worktree_form(
                                                            start.clone(),
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                })
                                        });
                                    if let Some(item) = cherry_pick {
                                        menu = menu.separator().item(item);
                                    }
                                    if let Ok(Some(tip)) = view.read_with(cx, |panel, _| {
                                        panel
                                            .checked_out_history_tip()
                                            .filter(|tip| tip.oid != entry.oid)
                                            .filter(|_| {
                                                panel.backend.supports_reflog_and_history_tools()
                                            })
                                    }) {
                                        let reset_view = view.clone();
                                        let reset_oid = entry.oid.clone();
                                        let reset_subject = SharedString::from(subject_text);
                                        let reset_busy = busy
                                            || view
                                                .read_with(cx, |panel, _| panel.history_preparing)
                                                .unwrap_or(false);
                                        let _ = tip;
                                        menu = menu.separator().item(
                                            PopupMenuItem::new(format!(
                                                "{}…",
                                                t!("git.reset_to_here").trim_end_matches('…')
                                            ))
                                            .icon(management::menu_icon(
                                                IconName::ListRestart,
                                                Some(colors.warning),
                                                !reset_busy,
                                            ))
                                            .disabled(reset_busy)
                                            .on_click(move |_, window, cx| {
                                                _ = reset_view.update(cx, |panel, cx| {
                                                    panel.open_reflog_reset(
                                                        reset_oid.clone(),
                                                        reset_subject.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }),
                                        );
                                    }
                                    menu
                                };
                            let menu = build(menu, None, window, cx);
                            let cp_view = menu_view.clone();
                            let cp_oid = menu_entry.oid.clone();
                            if let Ok(Some((backend, tip))) = menu_view.read_with(cx, |panel, _| {
                                let tip = panel
                                    .checked_out_history_tip()
                                    .filter(|tip| tip.oid != cp_oid)?;
                                Some((panel.backend.clone(), tip))
                            }) {
                                let target = vec![cp_oid.clone()];
                                let task = cx.background_spawn(async move {
                                    backend.can_cherry_pick(&tip, &target).unwrap_or(false)
                                });
                                cx.spawn_in(window, async move |menu, cx| {
                                    if task.await {
                                        _ = menu.update_in(cx, |menu, window, cx| {
                                            menu.rebuild(window, cx, |menu, window, cx| {
                                                let item_view = cp_view.clone();
                                                let item_oid = cp_oid.clone();
                                                let busy = cp_view
                                                    .read_with(cx, |panel, cx| {
                                                        panel.writes_busy(cx)
                                                            || panel.history_preparing
                                                    })
                                                    .unwrap_or(true);
                                                let item = PopupMenuItem::new(t!(
                                                    "git.history_edit_cherry_pick_commit"
                                                ))
                                                .icon(IconName::Cherry)
                                                .disabled(busy)
                                                .on_click(move |_, window, cx| {
                                                    _ = item_view.update(cx, |panel, cx| {
                                                        if let Some(tip) =
                                                            panel.checked_out_history_tip()
                                                        {
                                                            panel.start_history_edit(
                                                                git::HistoryEdit::CherryPick(
                                                                    tip,
                                                                    vec![item_oid.clone()],
                                                                ),
                                                                window,
                                                                cx,
                                                            );
                                                        }
                                                    });
                                                });
                                                build(menu, Some(item), window, cx)
                                            });
                                        });
                                    }
                                })
                                .detach();
                            }
                            menu
                        })
                        .into_any_element()
                })
                .collect()
        })
        .track_scroll(&self.reflog.scroll)
        .size_full();

        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(header)
            .when_some(self.reflog.error.clone(), |panel, error| {
                panel.child(message(error, colors.warning))
            })
            .when(count > 0, |panel| {
                let scroll = self.reflog.scroll.clone();
                let panel_weak = cx.weak_entity();
                panel.child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .child(list)
                        .when(page_available, |viewport| {
                            viewport
                                .child(
                                    canvas(
                                        move |_, window, cx| {
                                            let base = scroll.0.borrow().base_handle.clone();
                                            let offset = base.offset();
                                            let max_offset = base.max_offset();
                                            if offset.y < px(0.)
                                                && max_offset.y > px(0.)
                                                && (-offset.y
                                                    + REFLOG_ROW_HEIGHT
                                                        * REFLOG_PAGE_THRESHOLD as f32)
                                                    >= max_offset.y
                                            {
                                                let panel_weak = panel_weak.clone();
                                                window.defer(cx, move |window, cx| {
                                                    _ = panel_weak.update(cx, |this, cx| {
                                                        this.refresh_reflog(true, window, cx);
                                                    });
                                                });
                                            }
                                        },
                                        |_, (), _, _| {},
                                    )
                                    .absolute()
                                    .size_0(),
                                )
                                .on_scroll(cx.listener(
                                    move |this, event: &ScrollEvent, window, cx| {
                                        if event.delta.content_delta().y < px(0.)
                                            && this
                                                .reflog
                                                .scroll
                                                .0
                                                .borrow()
                                                .base_handle
                                                .max_offset()
                                                .y
                                                == px(0.)
                                        {
                                            this.refresh_reflog(true, window, cx);
                                        }
                                    },
                                ))
                        })
                        .child(
                            div().absolute().inset_0().child(
                                pane_scrollbar(&self.reflog.scroll)
                                    .id("git-reflog-scroll")
                                    .viewport_from_layout(),
                            ),
                        ),
                )
            })
            .when(count == 0 && self.reflog.error.is_none(), |panel| {
                panel.child(message(
                    if self.reflog.loading {
                        t!("git.loading_reflog")
                    } else if !self.reflog.query.is_empty() {
                        t!("git.no_matching_reflog")
                    } else {
                        t!("git.no_reflog")
                    },
                    colors.muted,
                ))
            })
            .when_some(self.reflog.page_error.clone(), |panel, error| {
                panel.child(
                    h_flex()
                        .gap_1()
                        .p_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(message(error, colors.warning)),
                        )
                        .child(
                            quiet_button("git-retry-reflog-page")
                                .small()
                                .label(t!("common.retry"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.refresh_reflog(true, window, cx);
                                })),
                        ),
                )
            })
    }
}

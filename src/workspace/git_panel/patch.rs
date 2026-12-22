use std::{fs, time::Duration};

use gpui_component::{
    Icon, WindowExt as _,
    checkbox::Checkbox,
    input::{InputEvent, Textarea, TextareaState},
    notification::NotificationType,
    window_paddings,
};

use super::*;

const MAX_PATCH_FILE_BYTES: u64 = 4 * 1024 * 1024;
const PREVIEW_DEBOUNCE_MS: u64 = 150;

pub(super) struct ApplyPatchDialog {
    panel: WeakEntity<GitPanel>,
    patch: Entity<TextareaState>,
    three_way: bool,
    preview: Option<git::PatchApplyPreview>,
    preview_error: Option<String>,
    previewing: bool,
    pending: bool,
    apply_error: Option<String>,
    preview_generation: u64,
    preview_task: Task<()>,
    _input_subscription: Subscription,
}

impl ApplyPatchDialog {
    pub(super) fn open(window: &mut Window, cx: &mut Context<GitPanel>) {
        let weak_panel = cx.weak_entity();
        let patch = cx.new(|cx| {
            TextareaState::new(window, cx).placeholder(t!("git.apply_patch_placeholder"))
        });
        let dialog = cx.new(|cx| {
            let input_subscription =
                cx.subscribe_in(&patch, window, |this: &mut Self, _, event, window, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.apply_error = None;
                        this.schedule_preview(window, cx);
                    }
                });
            Self {
                panel: weak_panel,
                patch,
                three_way: false,
                preview: None,
                preview_error: None,
                previewing: false,
                pending: false,
                apply_error: None,
                preview_generation: 0,
                preview_task: Task::ready(()),
                _input_subscription: input_subscription,
            }
        });
        let focus = dialog.read(cx).patch.read(cx).focus_handle(cx);
        window.defer(cx, move |window, cx| focus.focus(window, cx));
        window.open_dialog(cx, move |surface, _, _| {
            let cancel_dialog = dialog.clone();
            surface
                .margin_top(px(64.))
                .py(px(16.))
                .width(px(580.))
                .close_button(false)
                .keyboard(false)
                .child(dialog.clone())
                .on_cancel(move |_, window, cx| {
                    if cancel_dialog.read(cx).pending {
                        return false;
                    }
                    window.close_dialog(cx);
                    true
                })
                .on_ok(|_, _, _| false)
        });
    }

    fn schedule_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.preview_generation += 1;
        let generation = self.preview_generation;
        let text = self.patch.read(cx).value().to_string();
        if text.trim().is_empty() {
            self.preview = None;
            self.preview_error = None;
            self.previewing = false;
            self.preview_task = Task::ready(());
            cx.notify();
            return;
        }
        let Some(panel) = self.panel.upgrade() else {
            return;
        };
        let backend = panel.read(cx).backend.clone();
        let three_way = self.three_way;
        self.previewing = true;
        self.preview_error = None;
        self.preview_task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(PREVIEW_DEBOUNCE_MS))
                .await;
            let result = cx
                .background_spawn(async move { backend.preview_apply_patch(&text, three_way) })
                .await;
            _ = this.update(cx, |this, cx| {
                if this.preview_generation != generation {
                    return;
                }
                this.previewing = false;
                match result {
                    Ok(preview) => {
                        this.preview = Some(preview);
                        this.preview_error = None;
                    }
                    Err(error) => {
                        this.preview = None;
                        this.preview_error = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn set_patch_text(&mut self, value: String, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_error = None;
        self.patch.update(cx, |state, cx| {
            state.set_value(value, window, cx);
        });
        self.schedule_preview(window, cx);
    }

    fn open_patch_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending {
            return;
        }
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t!("git.patch_open_file").into_owned().into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = prompt.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let content = cx
                .background_spawn(async move {
                    let meta = fs::metadata(&path)?;
                    anyhow::ensure!(
                        meta.len() <= MAX_PATCH_FILE_BYTES,
                        t!("git.patch_size_limit")
                    );
                    fs::read_to_string(&path).map_err(anyhow::Error::from)
                })
                .await;
            _ = this.update_in(cx, |this, window, cx| match content {
                Ok(text) => this.set_patch_text(text, window, cx),
                Err(error) => {
                    this.apply_error = Some(error.to_string());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn paste_from_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending {
            return;
        }
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.set_patch_text(text, window, cx);
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending {
            return;
        }
        let text = self.patch.read(cx).value().to_string();
        if text.trim().is_empty() {
            return;
        }
        let Some(panel) = self.panel.upgrade() else {
            return;
        };
        if panel.read(cx).has_unsaved_worktree_changes(cx) {
            let dialog_weak = cx.weak_entity();
            panel.update(cx, |panel, cx| {
                panel.save_worktree_drafts(window, cx, move |_, window, cx| {
                    window.defer(cx, move |window, cx| {
                        _ = dialog_weak.update(cx, |dialog, cx| dialog.submit(window, cx));
                    });
                });
            });
            return;
        }
        if panel.read(cx).writes_busy(cx) {
            self.apply_error = Some(t!("git.git_busy").into_owned());
            cx.notify();
            return;
        }

        let backend = panel.read(cx).backend.clone();
        let three_way = self.three_way;
        self.pending = true;
        self.apply_error = None;
        panel.update(cx, |panel, cx| {
            panel.management_busy = true;
            cx.notify();
        });
        let task = cx.background_spawn(async move { backend.apply_patch(&text, three_way) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            _ = panel.update_in(cx, |panel, window, cx| {
                panel.management_busy = false;
                panel.refresh(window, cx);
                _ = panel.workspace.update(cx, |ws, cx| {
                    ws.refresh_conflict_session(window, cx);
                });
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
                                    t!("git.patch_applied"),
                                ),
                                window,
                                cx,
                            );
                            if !matches!(panel.selection, Some(Selection::Worktree(_))) {
                                panel.load_review(
                                    Selection::Worktree(Mode::All),
                                    false,
                                    window,
                                    cx,
                                );
                            }
                        });
                    }
                    Err(error) => {
                        this.apply_error = Some(error.to_string());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }
}

impl Render for ApplyPatchDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = Palette::for_mode(cx.theme().mode);
        let viewport_height = window.viewport_size().height;
        let paddings = window_paddings(window);
        let max_h = (viewport_height - paddings.top - paddings.bottom - px(120.)).max(px(180.));
        let has_patch = !self.patch.read(cx).value().trim().is_empty();
        let can_apply = has_patch && !self.pending;
        let code_font = super::super::ui_code_font(cx);

        v_flex()
            .id("git-apply-patch-dialog")
            .debug_selector(|| "git-apply-patch-dialog".into())
            .gap_3()
            .w_full()
            .max_h(max_h)
            .overflow_y_scroll()
            .child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(div().font_semibold().child(t!("git.apply_patch_title")))
                    .child(
                        icon_button("git-apply-patch-close", IconName::X, t!("common.close"))
                            .disabled(self.pending)
                            .on_click(cx.listener(|this, _, window, cx| {
                                if !this.pending {
                                    window.close_dialog(cx);
                                }
                            })),
                    ),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .child(
                        action_button("git-apply-patch-open")
                            .debug_selector(|| "git-apply-patch-open".into())
                            .small()
                            .secondary()
                            .icon(IconName::FolderOpen)
                            .label(t!("git.patch_open_file"))
                            .disabled(self.pending)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_patch_file(window, cx);
                            })),
                    )
                    .child(
                        action_button("git-apply-patch-paste")
                            .debug_selector(|| "git-apply-patch-paste".into())
                            .small()
                            .secondary()
                            .icon(IconName::ClipboardPaste)
                            .label(t!("git.patch_paste"))
                            .disabled(self.pending)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.paste_from_clipboard(window, cx);
                            })),
                    )
                    .child(
                        action_button("git-apply-patch-clear")
                            .debug_selector(|| "git-apply-patch-clear".into())
                            .small()
                            .secondary()
                            .icon(IconName::X)
                            .label(t!("git.patch_clear"))
                            .disabled(self.pending || !has_patch)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_patch_text(String::new(), window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .debug_selector(|| "git-apply-patch-editor".into())
                    .child(
                        Textarea::new(&self.patch)
                            .h(px(180.))
                            .text_size(GIT_TEXT_SIZE)
                            .font_family(code_font.clone())
                            .disabled(self.pending),
                    ),
            )
            .when(self.previewing, |body| {
                body.child(
                    div()
                        .text_size(GIT_TEXT_SIZE)
                        .text_color(colors.muted)
                        .child(t!("git.patch_preview_checking")),
                )
            })
            .when_some(self.preview.as_ref(), |body, preview| {
                let status_color = if preview.clean {
                    cx.theme().success
                } else {
                    colors.warning
                };
                let status_icon = if preview.clean {
                    IconName::CircleCheck
                } else {
                    IconName::TriangleAlert
                };
                body.child(
                    v_flex()
                        .gap_1p5()
                        .p_2()
                        .rounded(px(6.))
                        .bg(colors.elevated)
                        .border_1()
                        .border_color(colors.border)
                        .debug_selector(|| "git-apply-patch-preview".into())
                        .child(
                            h_flex()
                                .justify_between()
                                .gap_2()
                                .text_size(GIT_TEXT_SIZE)
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .items_center()
                                        .child(icon(status_icon, status_color, 13.))
                                        .child(div().text_color(status_color).child(
                                            if preview.clean {
                                                t!("git.patch_preview_clean").into_owned()
                                            } else {
                                                preview.error.clone().unwrap_or_else(|| {
                                                    t!("git.patch_check_failed").into_owned()
                                                })
                                            },
                                        )),
                                )
                                .when(!preview.files.is_empty(), |row| {
                                    row.child(div().flex_shrink_0().text_color(colors.muted).child(
                                        t!("git.patch_preview_files", count = preview.files.len()),
                                    ))
                                }),
                        )
                        .when(!preview.files.is_empty(), |box_el| {
                            box_el.child(
                                v_flex()
                                    .id("git-apply-patch-files")
                                    .max_h(px(112.))
                                    .overflow_y_scroll()
                                    .gap_0p5()
                                    .children(preview.files.iter().map(|file| {
                                        h_flex()
                                            .justify_between()
                                            .gap_2()
                                            .text_size(GIT_TEXT_SIZE)
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .font_family(code_font.clone())
                                                    .child(file.path.clone()),
                                            )
                                            .child(if file.binary {
                                                div()
                                                    .text_color(colors.muted)
                                                    .child(t!("git.patch_preview_binary"))
                                                    .into_any_element()
                                            } else {
                                                let counts = super::review::diff_counts(
                                                    (
                                                        file.added.unwrap_or(0),
                                                        file.deleted.unwrap_or(0),
                                                    ),
                                                    GIT_TEXT_SIZE,
                                                    cx,
                                                );
                                                counts.into_any_element()
                                            })
                                    })),
                            )
                        }),
                )
            })
            .when_some(self.preview_error.as_ref(), |body, error| {
                body.child(message(error.clone(), colors.warning))
            })
            .when_some(self.apply_error.as_ref(), |body, error| {
                body.child(message(error.clone(), colors.danger))
            })
            .child(
                Checkbox::new("git-apply-patch-three-way")
                    .debug_selector(|| "git-apply-patch-three-way".into())
                    .small()
                    .label(t!("git.patch_three_way").into_owned())
                    .checked(self.three_way)
                    .disabled(self.pending)
                    .on_change(cx.listener(|this, checked: &bool, window, cx| {
                        this.three_way = *checked;
                        this.apply_error = None;
                        this.schedule_preview(window, cx);
                    })),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(crate::workspace::dialog_action_button(
                        action_button("git-apply-patch-cancel")
                            .debug_selector(|| "git-apply-patch-cancel".into())
                            .secondary()
                            .label(t!("common.cancel")),
                        self.pending,
                        |window, cx| window.close_dialog(cx),
                    ))
                    .child(crate::workspace::dialog_action_button(
                        action_button("git-apply-patch-submit")
                            .debug_selector(|| "git-apply-patch-submit".into())
                            .primary()
                            .icon(Icon::new(IconName::Check).with_size(px(14.)))
                            .label(t!("git.apply_patch_button")),
                        !can_apply,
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

impl GitPanel {
    pub(super) fn copy_patch(
        &mut self,
        source: git::PatchSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.backend.supports_reflog_and_history_tools() {
            self.report_operation_error(anyhow::anyhow!(t!("git.upgrade_management")), window, cx);
            return;
        }
        let backend = self.backend.clone();
        let task = cx.background_spawn(async move { backend.export_patch(source) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            _ = this.update_in(cx, |panel, window, cx| match result {
                Ok(patch) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(patch));
                    super::super::toast::post(
                        super::super::toast::Message::new(
                            NotificationType::Success,
                            t!("git.patch_copied"),
                        ),
                        window,
                        cx,
                    );
                }
                Err(error) => panel.report_operation_error(error, window, cx),
            });
        })
        .detach();
    }

    pub(super) fn export_patch_file(
        &mut self,
        source: git::PatchSource,
        suggested_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.backend.supports_reflog_and_history_tools() {
            self.report_operation_error(anyhow::anyhow!(t!("git.upgrade_management")), window, cx);
            return;
        }
        let backend = self.backend.clone();
        let active_root = self.active_root();
        let initial_dir = if active_root.is_dir() {
            active_root
        } else {
            dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
        };
        let task = cx.background_spawn(async move { backend.export_patch(source) });
        cx.spawn_in(window, async move |this, cx| {
            let patch = match task.await {
                Ok(patch) => patch,
                Err(error) => {
                    _ = this.update_in(cx, |panel, window, cx| {
                        panel.report_operation_error(error, window, cx);
                    });
                    return;
                }
            };
            let Ok(prompt) =
                cx.update(|_, cx| cx.prompt_for_new_path(&initial_dir, Some(&suggested_name)))
            else {
                return;
            };
            let Ok(Ok(Some(dest))) = prompt.await else {
                return;
            };
            let write = cx
                .background_spawn(async move { fs::write(&dest, patch.as_bytes()) })
                .await;
            _ = this.update_in(cx, |panel, window, cx| match write {
                Ok(()) => {
                    super::super::toast::post(
                        super::super::toast::Message::new(
                            NotificationType::Success,
                            t!("git.patch_exported"),
                        ),
                        window,
                        cx,
                    );
                }
                Err(error) => panel.report_operation_error(error.into(), window, cx),
            });
        })
        .detach();
    }

    pub(super) fn open_apply_patch_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.writes_busy(cx) || !self.backend.supports_reflog_and_history_tools() {
            return;
        }
        ApplyPatchDialog::open(window, cx);
    }
}

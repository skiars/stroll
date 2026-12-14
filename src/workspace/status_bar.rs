use super::*;

impl Workspace {
    pub(super) fn status_bar(
        &self,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
    ) -> impl IntoElement {
        let radii = window_corner_radii(window, cx);
        let status_size = text_base_size(cx) - 0.5;
        let file = self.active_file().filter(|_| !self.terminal_maximized());
        let large_view = self
            .active_large_file()
            .filter(|_| !self.terminal_maximized())
            .map(|(_, view)| view.read(cx).status_summary());
        let path = self
            .tabs
            .active()
            .or_else(|| self.loading_file.as_ref().map(|(path, _)| path.as_path()));
        let locked = file.is_some_and(|file| self.file_editor_locked(file))
            || self.active_file_information().is_some()
            || large_view.is_some();
        let (vim_status, vim_min_width) = self.vim_status(file, window, cx, colors, status_size);
        let ex_command = self.active_vim_ex_command(window, cx).map(str::to_owned);
        let left = h_flex()
            .h_full()
            .flex_1()
            .min_w(vim_min_width)
            .relative()
            .overflow_hidden()
            .gap_3()
            .children(self.measure_vim_status(cx, status_size))
            .child(vim_status)
            .map(|bar| {
                if let Some(ex_cmd) = ex_command {
                    let mono = cx.theme().mono_font_family.clone();
                    bar.child(
                        baseline_aligned(
                            cx,
                            status_size,
                            status_size,
                            div().truncate().child(ex_cmd.clone()),
                        )
                        .min_w_0()
                        .flex_1()
                        .font_family(mono)
                        .text_color(colors.ink)
                        .debug_selector(move || format!("status-vim-command: {ex_cmd}")),
                    )
                } else {
                    bar.when_some(path, |bar, path| {
                        let label = if self.standalone_state.standalone && path.is_absolute() {
                            paths::display_from_home(
                                path,
                                self.standalone_state.standalone_home.as_deref(),
                            )
                        } else {
                            self.display_file_path(path)
                        };
                        bar.child(
                            baseline_aligned(
                                cx,
                                status_size,
                                status_size,
                                div().truncate().child(label),
                            )
                            .min_w_0()
                            .debug_selector(|| "status-file-path".into()),
                        )
                    })
                }
            })
            .children(
                file.and_then(|file| self.language_service_progress(file, status_size, colors, cx)),
            );
        let right = h_flex()
            .min_w_0()
            .overflow_hidden()
            .justify_end()
            .gap_3()
            .when_some(
                file.filter(|file| self.is_effective_markdown(&file.path)),
                |bar, file| {
                    bar.child(
                        h_flex()
                            .id("status-file-actions")
                            .debug_selector(|| "status-file-actions".into())
                            .flex_shrink_0()
                            .gap_1()
                            .mr_1()
                            .child(self.document_translation_button(
                                cx.entity(),
                                TranslationView::Editor,
                                &file.path,
                                colors,
                            )),
                    )
                },
            )
            .when_some(
                self.status_conflict_indicator(colors, cx),
                |bar, indicator| bar.child(indicator),
            )
            .when_some(file, |bar, file| {
                let editor = file.editor.read(cx);
                let caret = editor.cursor_position();
                let selections: Vec<_> = editor.selection_endpoints().collect();
                let cursor_count = selections.len();
                let position = if cursor_count <= 1 {
                    format!("Ln {}:{}", caret.line + 1, caret.character + 1)
                } else {
                    let selected_chars: usize = selections
                        .iter()
                        .map(|&(a, b)| {
                            let start = a.min(b);
                            let end = a.max(b);
                            if start == end {
                                0
                            } else {
                                editor.text().slice(start..end).chars().count()
                            }
                        })
                        .sum();
                    if selected_chars > 0 {
                        t!(
                            "status.selections_chars",
                            count = cursor_count,
                            chars = selected_chars
                        )
                        .into_owned()
                    } else {
                        t!("status.cursors", count = cursor_count).into_owned()
                    }
                };
                let invalid_utf8 = !file.committed_invalid_utf8.is_empty();
                bar.children(self.status_diagnostics(file, window, cx, colors))
                    .child(
                        baseline_aligned(
                            cx,
                            status_size,
                            status_size,
                            div()
                                .min_w(px(status_size * 5.5))
                                .text_right()
                                .child(position.clone()),
                        )
                        .debug_selector(|| format!("status-file-position: {position}")),
                    )
                    .child(self.status_language_button(file, status_size, cx, colors))
                    .child(
                        baseline_aligned(cx, status_size, status_size, "UTF-8")
                            .id(if invalid_utf8 {
                                "status-file-encoding-invalid"
                            } else {
                                "status-file-encoding"
                            })
                            .debug_selector(|| "status-file-encoding".into())
                            .when(invalid_utf8, |encoding| {
                                encoding.managed_tooltip(|window, cx| {
                                    Tooltip::element(|_, _| {
                                        div()
                                            .debug_selector(|| {
                                                "status-file-encoding-tooltip".into()
                                            })
                                            .child(t!("file_details.invalid_utf8"))
                                    })
                                    .build(window, cx)
                                })
                            }),
                    )
                    .when(file.large_file, |bar| {
                        bar.child(baseline_aligned(
                            cx,
                            status_size,
                            status_size,
                            div()
                                .id("status-file-large")
                                .debug_selector(|| "status-file-large".into())
                                .text_color(colors.warning)
                                .managed_tooltip(|window, cx| {
                                    Tooltip::new(t!("workspace.large_file_hint").into_owned())
                                        .build(window, cx)
                                })
                                .child(t!("workspace.large_file")),
                        ))
                    })
            })
            .when_some(large_view, |bar, (line, col, size, _, _)| {
                let position = format!("Ln {line}:{col}");
                let size_text = format_binary_size(size);
                bar.child(
                    baseline_aligned(
                        cx,
                        status_size,
                        status_size,
                        div()
                            .min_w(px(status_size * 5.5))
                            .text_right()
                            .child(position.clone()),
                    )
                    .debug_selector(|| format!("status-file-position: {position}")),
                )
                .child(baseline_aligned(cx, status_size, status_size, size_text))
                .child(
                    baseline_aligned(cx, status_size, status_size, "UTF-8")
                        .debug_selector(|| "status-file-encoding".into()),
                )
                .child(baseline_aligned(
                    cx,
                    status_size,
                    status_size,
                    div()
                        .id("status-file-read-only-paged")
                        .debug_selector(|| "status-file-read-only".into())
                        .text_color(colors.warning)
                        .managed_tooltip(|window, cx| {
                            Tooltip::new(t!("large_file.banner").into_owned()).build(window, cx)
                        })
                        .child(t!("large_file.read_only_paged")),
                ))
            })
            .when(self.loading_file.is_some(), |bar| {
                bar.child(baseline_aligned(
                    cx,
                    status_size,
                    status_size,
                    t!("workspace.opening_file"),
                ))
            })
            .when(locked && large_view.is_none(), |bar| {
                bar.child(baseline_aligned(
                    cx,
                    status_size,
                    status_size,
                    div()
                        .text_color(colors.warning)
                        .debug_selector(|| "status-file-read-only".into())
                        .child(t!("workspace.read_only")),
                ))
            })
            .when_some(file, |bar, file| {
                let line_ending = file.document.line_ending_label();
                bar.child(
                    h_flex()
                        .debug_selector(|| "status-file-controls".into())
                        .flex_shrink_0()
                        .gap_3()
                        .child(
                            h_flex()
                                .gap(px(4.))
                                .child(
                                    baseline_aligned(cx, status_size, status_size, line_ending)
                                        .debug_selector(|| {
                                            format!("status-file-line-ending: {line_ending}")
                                        }),
                                )
                                .child(self.status_wrap_button(file, colors, cx)),
                        ),
                )
            })
            .when(
                self.repository.is_some()
                    || !self.lsp.language_servers.is_empty()
                    || self
                        .files
                        .values()
                        .any(|file| file.server_project.is_some()),
                |bar| {
                    bar.child(
                        baseline_aligned(
                            cx,
                            status_size,
                            status_size,
                            self.language_service_status(px(status_size), colors, cx),
                        )
                        .debug_selector(|| "status-language-service".into())
                        .flex_shrink_0(),
                    )
                },
            );
        h_flex()
            .h(px(vim::STATUS_HEIGHT))
            .debug_selector(|| "workspace-status".into())
            .flex_shrink_0()
            .bg(colors.soft)
            .rounded_bl(radii.bottom_left)
            .rounded_br(radii.bottom_right)
            .pr_3()
            .gap_3()
            .text_size(px(status_size))
            .text_color(colors.muted)
            .child(left)
            .child(right)
    }

    pub(super) fn status_wrap_button(
        &self,
        file: &OpenFile,
        colors: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let (icon, label, color) = if file.wrap {
            (
                include_bytes!("icons/wrap-on.svg").as_slice(),
                if file.wrap_may_lag {
                    t!("workspace.wrap_status_on_slow")
                } else {
                    t!("workspace.wrap_status_on")
                },
                if file.wrap_may_lag {
                    colors.warning
                } else {
                    colors.accent
                },
            )
        } else {
            (
                include_bytes!("icons/wrap-off.svg").as_slice(),
                if file.wrap_may_lag {
                    t!("workspace.wrap_status_off_slow")
                } else {
                    t!("workspace.wrap_status_off")
                },
                colors.muted,
            )
        };
        let path = file.path.clone();
        let label = shortcuts::hint(label.as_ref(), "editor.toggle_wrap", cx);
        let wrap = self.session.file_wraps.get(&path).copied();
        let workspace = cx.weak_entity();
        div()
            .id("editor-wrap-context")
            .flex_shrink_0()
            .debug_selector(|| "status-editor-wrap".into())
            .child(
                quiet_button("editor-wrap")
                    .with_size(STATUS_BUTTON_HEIGHT)
                    .size(STATUS_BUTTON_HEIGHT)
                    .p_0()
                    .icon_size(px(14.))
                    .icon(Icon::default().data(icon).text_color(color))
                    .toggled(file.wrap)
                    .accessibility_label(label.clone())
                    .tooltip(label)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_wrap(&ToggleWrap, window, cx);
                    })),
            )
            .context_menu(move |mut menu, _, _| {
                for (choice, label) in [
                    (None, t!("workspace.wrap_follow_global")),
                    (Some(true), t!("workspace.wrap_on")),
                    (Some(false), t!("workspace.wrap_off")),
                ] {
                    let workspace = workspace.clone();
                    let path = path.clone();
                    menu = menu.item(PopupMenuItem::new(label).checked(wrap == choice).on_click(
                        move |_, window, cx| {
                            _ = workspace.update(cx, |this, cx| {
                                this.set_file_wrap(&path, choice, window, cx);
                            });
                        },
                    ));
                }
                menu
            })
    }
}

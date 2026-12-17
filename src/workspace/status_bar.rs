use gpui_component::ElementExt as _;

use super::*;

pub(super) struct StatusBarView(pub(super) WeakEntity<Workspace>);

impl Render for StatusBarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.0
            .update(cx, |workspace, cx| {
                let colors = Palette::for_mode(cx.theme().mode);
                workspace.status_bar(window, cx, colors).into_any_element()
            })
            .unwrap_or_else(|_| Empty.into_any_element())
    }
}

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
        let large_view_entity = self
            .active_large_file()
            .filter(|_| !self.terminal_maximized())
            .map(|(_, view)| view.clone());
        let large_view = large_view_entity
            .as_ref()
            .map(|view| view.read(cx).status_summary());
        let path = self
            .tabs
            .active()
            .or_else(|| self.loading_file.as_ref().map(|(path, _)| path.as_path()));
        let locked = file.is_some_and(|file| self.file_editor_locked(file))
            || self.active_file_information().is_some()
            || large_view.is_some();
        let (vim_status, vim_min_width) = self.vim_status(file, window, cx, colors, status_size);
        let ex_parts = self
            .active_vim_ex_command_parts()
            .map(|(before, after)| (before.to_owned(), after.to_owned()));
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
                if let Some((before, after)) = ex_parts {
                    let full_cmd = format!(":{before}{after}");
                    let code_font = ui_code_font(cx);
                    let scroll = self.vim.ex_cmdline_scroll().cloned();
                    let before_measure = before.clone();
                    let caret_font = code_font.clone();
                    let scroll_measure = scroll.clone();
                    bar.child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .font_family(code_font)
                            .debug_selector(move || format!("status-vim-command: {full_cmd}"))
                            .child(
                                baseline_aligned(
                                    cx,
                                    status_size,
                                    status_size,
                                    div().font_semibold().text_color(colors.accent).child(":"),
                                )
                                .flex_shrink_0(),
                            )
                            .child(
                                h_flex()
                                    .id("status-vim-command-scroll")
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .overflow_x_scroll()
                                    .when_some(scroll.as_ref(), |el, s| el.track_scroll(s))
                                    .on_prepaint(move |bounds, window, _| {
                                        let Some(scroll) = &scroll_measure else {
                                            return;
                                        };
                                        let mut run =
                                            TextStyle::default().to_run(before_measure.len());
                                        run.font.family = caret_font.clone();
                                        let before_w = window
                                            .text_system()
                                            .layout_line(
                                                &before_measure,
                                                px(status_size),
                                                &[run],
                                                None,
                                            )
                                            .width;
                                        let view_w = bounds.size.width;
                                        let cur_offset = -scroll.offset().x;
                                        let caret_pad = px(6.);
                                        let next_offset =
                                            if before_w + caret_pad > cur_offset + view_w {
                                                (before_w + caret_pad - view_w).max(px(0.))
                                            } else if before_w < cur_offset {
                                                before_w.max(px(0.))
                                            } else {
                                                cur_offset
                                            };
                                        if (next_offset - cur_offset).abs() > px(0.5) {
                                            scroll.set_offset(point(-next_offset, px(0.)));
                                            window.on_next_frame(|window, _| window.refresh());
                                        }
                                    })
                                    .when(!before.is_empty(), |el| {
                                        el.child(
                                            baseline_aligned(
                                                cx,
                                                status_size,
                                                status_size,
                                                div()
                                                    .whitespace_nowrap()
                                                    .text_color(colors.ink)
                                                    .child(before),
                                            )
                                            .flex_shrink_0(),
                                        )
                                    })
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .w(px(1.5))
                                            .h(px(status_size + 1.))
                                            .rounded(px(1.))
                                            .bg(colors.accent),
                                    )
                                    .when(!after.is_empty(), |el| {
                                        el.child(
                                            baseline_aligned(
                                                cx,
                                                status_size,
                                                status_size,
                                                div()
                                                    .whitespace_nowrap()
                                                    .text_color(colors.ink)
                                                    .child(after),
                                            )
                                            .flex_shrink_0(),
                                        )
                                    }),
                            ),
                    )
                } else {
                    bar.when_some(path, |bar, path| {
                        bar.child(self.status_file_path(path, file, status_size, colors, cx))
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
                self.status_agent_button(status_size, cx, colors),
                |bar, button| bar.child(button),
            )
            .when_some(
                self.status_lean_infoview_button(path, status_size, cx, colors),
                |bar, button| bar.child(button),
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
                    .child(self.status_position_button(file, position, status_size, colors, cx))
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
                let debug_position = position.clone();
                let target = large_view_entity.clone();
                let tooltip = shortcuts::hint(
                    t!("go_to_line.tooltip").as_ref(),
                    "large_file.go_to_line",
                    cx,
                );
                bar.child(
                    quiet_button("status-large-file-position")
                        .with_size(px(status_size + 4.))
                        .h(STATUS_BUTTON_HEIGHT)
                        .min_w(px(status_size * 5.5))
                        .px(px(4.))
                        .py_0()
                        .font_normal()
                        .text_color(colors.muted)
                        .debug_selector(move || format!("status-file-position: {debug_position}"))
                        .tooltip(tooltip)
                        .on_click(move |_, window, cx| {
                            if let Some(view) = &target {
                                view.update(cx, |view, cx| view.open_goto(window, cx));
                            }
                        })
                        .child(baseline_aligned(
                            cx,
                            status_size,
                            status_size,
                            div().text_right().child(position),
                        )),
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
                                .child(self.status_indentation_button(
                                    file,
                                    status_size,
                                    cx,
                                    colors,
                                ))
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
                    || self.has_any_language_service(cx)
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
            .w_full()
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

    fn status_file_path(
        &self,
        path: &Path,
        file: Option<&OpenFile>,
        status_size: f32,
        colors: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let is_untitled = untitled::is_untitled(path);
        let has_destination = self
            .standalone_state
            .untitled_destinations
            .contains_key(path);
        let is_anonymous = is_untitled && !has_destination;
        let display_label = if is_anonymous {
            self.display_file_name(path)
        } else {
            self.ex_display_path(path)
        };
        let (dir_part, file_name) = if is_anonymous {
            (None, display_label.as_str())
        } else {
            match display_label.rfind(['/', std::path::MAIN_SEPARATOR]) {
                Some(idx) if idx + 1 < display_label.len() => {
                    (Some(&display_label[..idx]), &display_label[idx + 1..])
                }
                _ => (None, display_label.as_str()),
            }
        };

        let icon_path = self.effective_detection_path(path).unwrap_or(path);
        let confirmed = self
            .active_file_information()
            .map(|_| file_icons::KnownFormat::Binary);
        let file_icon = file_icons::file_type_icon(
            self.repository.as_deref(),
            &self.config.file_associations,
            icon_path,
            confirmed,
            colors,
            13.5,
        );

        let copy_relative = (!is_anonymous).then(|| display_label.clone());
        let copy_absolute = if is_anonymous {
            None
        } else if let Some(dest) = self.standalone_state.untitled_destinations.get(path) {
            Some(paths::display(dest))
        } else if path.is_absolute() {
            Some(paths::display(path))
        } else {
            self.repository
                .as_deref()
                .filter(|repo| repo.ssh.is_none())
                .map(|repo| paths::display(&repo.root.join(path)))
        };
        let copy_line = (!is_anonymous).then_some(file).flatten().map(|file| {
            let line = file.editor.read(cx).cursor_position().line as usize + 1;
            let target = self
                .standalone_state
                .untitled_destinations
                .get(path)
                .map_or_else(
                    || path.to_path_buf(),
                    |dest| {
                        if let Some(repo) =
                            self.repository.as_deref().filter(|repo| repo.ssh.is_none())
                        {
                            dest.strip_prefix(&repo.root).unwrap_or(dest).to_path_buf()
                        } else {
                            dest.clone()
                        }
                    },
                );
            CopyPathAndLine::new(&target, line)
        });
        let reveal_path = (self.repository.is_some()
            && !self.standalone_state.standalone
            && !path.is_absolute()
            && !is_untitled)
            .then(|| path.to_path_buf());

        let dir_owned = dir_part.map(str::to_owned);
        let name_owned = file_name.to_owned();
        let click_copy = copy_relative.clone();
        let workspace = cx.weak_entity();
        let has_menu = copy_relative.is_some()
            || copy_absolute.is_some()
            || copy_line.is_some()
            || reveal_path.is_some();
        let standalone = self.standalone_state.standalone;

        h_flex()
            .id("status-file-path")
            .debug_selector(|| "status-file-path".into())
            .min_w_0()
            .h(STATUS_BUTTON_HEIGHT)
            .px(px(6.))
            .gap(px(5.))
            .rounded(px(4.))
            .items_center()
            .when(copy_relative.is_some(), |el| {
                el.cursor_pointer().hover(|s| s.bg(colors.hover))
            })
            .when_some(click_copy, |el, text| {
                el.on_click(move |_, window, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                    toast::info(window, cx, format!("{}: {text}", t!("messages.copied")));
                })
            })
            .child(file_icon)
            .when_some(dir_owned, |row, dir| {
                row.when(!dir.is_empty(), |row| {
                    row.child(
                        baseline_aligned(
                            cx,
                            status_size,
                            status_size,
                            div()
                                .truncate()
                                .text_color(colors.muted.opacity(0.85))
                                .child(dir),
                        )
                        .min_w_0(),
                    )
                })
                .child(
                    baseline_aligned(
                        cx,
                        status_size,
                        status_size,
                        div().text_color(colors.muted.opacity(0.55)).child("/"),
                    )
                    .flex_shrink_0(),
                )
            })
            .child(
                baseline_aligned(
                    cx,
                    status_size,
                    status_size,
                    div().font_medium().text_color(colors.ink).child(name_owned),
                )
                .flex_shrink_0(),
            )
            .map(|el| {
                if has_menu {
                    el.context_menu(move |mut menu, _, _| {
                        if let Some(rel) = copy_relative.clone() {
                            let label = if standalone {
                                t!("docs.copy_path")
                            } else {
                                t!("tabs.copy_relative_path")
                            };
                            menu = menu.item(
                                PopupMenuItem::new(label).icon(IconName::Link2).on_click(
                                    move |_, window, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            rel.clone(),
                                        ));
                                        toast::info(
                                            window,
                                            cx,
                                            format!("{}: {rel}", t!("messages.copied")),
                                        );
                                    },
                                ),
                            );
                        }
                        if let Some(abs) = copy_absolute.clone()
                            && copy_relative.as_deref() != Some(abs.as_str())
                        {
                            menu = menu.item(
                                PopupMenuItem::new(t!("tabs.copy_absolute_path"))
                                    .icon(IconName::Link2)
                                    .on_click(move |_, window, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            abs.clone(),
                                        ));
                                        toast::info(
                                            window,
                                            cx,
                                            format!("{}: {abs}", t!("messages.copied")),
                                        );
                                    }),
                            );
                        }
                        if let Some(line_copy) = copy_line.clone() {
                            menu = menu.item(
                                PopupMenuItem::new(t!("editor.copy_path_and_line"))
                                    .icon(IconName::Link2)
                                    .on_click(move |_, window, cx| {
                                        line_copy.copy_with_feedback(window, cx)
                                    }),
                            );
                        }
                        if let Some(reveal) = reveal_path.clone() {
                            let workspace = workspace.clone();
                            menu = menu.separator().item(
                                PopupMenuItem::new(t!("tabs.reveal_in_tree"))
                                    .icon(IconName::CircleDot)
                                    .on_click(move |_, window, cx| {
                                        _ = workspace.update(cx, |this, cx| {
                                            this.reveal_in_file_tree(
                                                reveal.clone(),
                                                false,
                                                false,
                                                true,
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                            );
                        }
                        menu
                    })
                    .into_any_element()
                } else {
                    el.into_any_element()
                }
            })
    }

    fn status_agent_button(
        &self,
        _status_size: f32,
        cx: &Context<Self>,
        colors: Palette,
    ) -> Option<impl IntoElement> {
        if self.standalone_state.standalone || self.repository.is_none() {
            return None;
        }
        let open = self.agent_panel_open();
        let running = self.agent_panel.any_session_running();
        let attention = self.agent_panel.any_session_needs_attention();
        let tooltip = shortcuts::hint(
            t!("shortcut.command.workspace.toggle_agent").as_ref(),
            "workspace.toggle_agent",
            cx,
        );
        Some(
            div()
                .id("status-agent-wrap")
                .relative()
                .flex_shrink_0()
                .child(
                    quiet_button("status-agent")
                        .debug_selector(|| "status-agent".into())
                        .with_size(STATUS_BUTTON_HEIGHT)
                        .size(STATUS_BUTTON_HEIGHT)
                        .p_0()
                        .icon_size(px(14.))
                        .icon(Icon::new(IconName::Bot).text_color(if open {
                            colors.accent
                        } else {
                            colors.muted
                        }))
                        .toggled(open)
                        .accessibility_label(tooltip.clone())
                        .tooltip(tooltip)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_agent_panel(window, cx);
                        })),
                )
                .when(running || attention, |wrap| {
                    wrap.child(
                        div()
                            .debug_selector(|| "status-agent-indicator".into())
                            .absolute()
                            .top(px(2.))
                            .right(px(2.))
                            .size(px(5.))
                            .rounded_full()
                            .bg(if attention {
                                colors.warning
                            } else {
                                colors.accent
                            }),
                    )
                }),
        )
    }

    fn status_lean_infoview_button(
        &self,
        path: Option<&Path>,
        status_size: f32,
        cx: &Context<Self>,
        colors: Palette,
    ) -> Option<impl IntoElement> {
        let active_is_lean = path.is_some_and(|p| self.is_lean_file(p));
        let pin_count = self.lean_infoview.pins.len();
        if self.tabs.active().is_none() || (!active_is_lean && pin_count == 0) {
            return None;
        }
        let open = path.is_some_and(|p| self.lean_infoview_visible(p, cx));
        let label = shortcuts::hint(
            t!("lean_infoview.title").as_ref(),
            "lean.toggle_infoview",
            cx,
        );
        let text = if pin_count > 0 {
            format!("InfoView ({pin_count})")
        } else {
            "InfoView".to_owned()
        };
        Some(
            status_button("status-lean-infoview")
                .debug_selector(|| "status-lean-infoview".into())
                .label_size(px(status_size))
                .toggled(open)
                .icon(
                    Icon::new(IconName::PanelRight)
                        .size(px(12.))
                        .text_color(if open { colors.accent } else { colors.muted }),
                )
                .label(text)
                .tooltip(label)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toggle_lean_infoview(cx);
                })),
        )
    }

    pub(super) fn status_indentation_button(
        &self,
        file: &OpenFile,
        status_size: f32,
        cx: &Context<Self>,
        colors: Palette,
    ) -> impl IntoElement {
        let tab = file.editor.read(cx).tab_settings();
        let label = if tab.hard_tabs {
            t!("status.indent_tabs", count = tab.tab_size).into_owned()
        } else {
            t!("status.indent_spaces", count = tab.tab_size).into_owned()
        };
        let source_tooltip = match file.indentation_source {
            crate::indentation::IndentationSource::Manual => t!("status.indent_source_manual"),
            crate::indentation::IndentationSource::Detected => t!("status.indent_source_detected"),
            crate::indentation::IndentationSource::LanguageConfig => {
                t!("status.indent_source_language_config")
            }
            crate::indentation::IndentationSource::LanguageDefault => {
                t!("status.indent_source_language_default")
            }
            crate::indentation::IndentationSource::GlobalDefault => {
                t!("status.indent_source_global_default")
            }
        };
        let path = file.path.clone();
        let locked = self.file_editor_locked(file) || !file.editor.read(cx).is_editable();
        let workspace = cx.weak_entity();
        let debug_label = label.clone();

        quiet_button("status-file-indentation")
            .with_size(px(status_size + 4.))
            .h(STATUS_BUTTON_HEIGHT)
            .px(px(4.))
            .py_0()
            .font_normal()
            .text_color(colors.muted)
            .debug_selector(move || format!("status-file-indentation: {debug_label}"))
            .tooltip(source_tooltip)
            .child(baseline_aligned(cx, status_size, status_size, label))
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, _, _| {
                for (hard_tabs, item_label) in [
                    (false, t!("status.indent_using_spaces")),
                    (true, t!("status.indent_using_tabs")),
                ] {
                    let workspace = workspace.clone();
                    let path = path.clone();
                    let next_tab = gpui_component::input::TabSize {
                        tab_size: tab.tab_size,
                        hard_tabs,
                    };
                    menu = menu.item(
                        PopupMenuItem::new(item_label)
                            .checked(tab.hard_tabs == hard_tabs)
                            .on_click(move |_, window, cx| {
                                _ = workspace.update(cx, |this, cx| {
                                    this.set_file_indentation(&path, next_tab, window, cx);
                                });
                            }),
                    );
                }
                menu = menu.separator();
                for width in [2usize, 4, 8] {
                    let workspace = workspace.clone();
                    let path = path.clone();
                    let next_tab = gpui_component::input::TabSize {
                        tab_size: width,
                        hard_tabs: tab.hard_tabs,
                    };
                    menu = menu.item(
                        PopupMenuItem::new(t!("status.indent_width", count = width))
                            .checked(tab.tab_size == width)
                            .on_click(move |_, window, cx| {
                                _ = workspace.update(cx, |this, cx| {
                                    this.set_file_indentation(&path, next_tab, window, cx);
                                });
                            }),
                    );
                }
                menu = menu.separator().item({
                    let workspace = workspace.clone();
                    let path = path.clone();
                    PopupMenuItem::new(t!("status.detect_indentation")).on_click(
                        move |_, window, cx| {
                            _ = workspace.update(cx, |this, cx| {
                                this.reset_file_indentation(&path, window, cx);
                            });
                        },
                    )
                });
                menu = menu.separator();
                for (hard_tabs, item_label) in [
                    (false, t!("status.convert_to_spaces")),
                    (true, t!("status.convert_to_tabs")),
                ] {
                    let workspace = workspace.clone();
                    let path = path.clone();
                    let next_tab = gpui_component::input::TabSize {
                        tab_size: tab.tab_size,
                        hard_tabs,
                    };
                    menu = menu.item(PopupMenuItem::new(item_label).disabled(locked).on_click(
                        move |_, window, cx| {
                            _ = workspace.update(cx, |this, cx| {
                                this.convert_file_indentation(
                                    &path, next_tab, None, false, window, cx,
                                );
                            });
                        },
                    ));
                }
                menu
            })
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
        let lang_id = self.file_language_id(file).to_owned();
        let lang_display = self.effective_language_display(file);
        let lang_wrap = self.config.current().editor.effective_soft_wrap(&lang_id);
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
                    (None, t!("workspace.wrap_follow_default")),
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
                let lang_workspace = workspace.clone();
                menu.separator().item(
                    PopupMenuItem::new(t!(
                        "workspace.wrap_for_language",
                        language = lang_display.as_ref()
                    ))
                    .checked(lang_wrap)
                    .on_click(move |_, window, cx| {
                        _ = lang_workspace.update(cx, |this, cx| {
                            this.toggle_language_wrap(&ToggleLanguageWrap, window, cx);
                        });
                    }),
                )
            })
    }
}

#[cfg(test)]
mod indentation_tests {
    use super::*;
    use crate::{
        config::ConfigFile,
        indentation::IndentationSource,
        repository::{Location, Store},
    };
    use gpui::{TestAppContext, TestDispatcher};
    use gpui_component::Root;
    use std::process::Command;

    #[::core::prelude::v1::test]
    fn status_bar_indentation_indicator_and_menu_actions() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        std::fs::create_dir(&root)?;
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        std::fs::write(root.join("script.py"), "def f():\n  return 1\n")?;
        let config_path = fixture.path().join("config.toml");
        std::fs::write(&config_path, "[lsp]\nenabled = false\n")?;
        let config = ConfigFile::load(Some(config_path));
        let store = Arc::new(Store::new(fixture.path().join("state"))?);

        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(cfg!(target_os = "linux")),
        );
        app.update(gpui_component::init);
        let mut workspace = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(900.), px(600.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: root.clone(),
                        file: Some(PathBuf::from("script.py")),
                    },
                    window,
                    cx,
                );
            });
        });
        let draw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        };
        draw(visual);

        let expected: &'static str = Box::leak(
            format!(
                "status-file-indentation: {}",
                t!("status.indent_spaces", count = 2)
            )
            .into_boxed_str(),
        );
        let button_bounds = visual
            .debug_bounds(expected)
            .expect("status bar indentation button rendered");
        visual.simulate_click(button_bounds.center(), Modifiers::none());
        draw(visual);
        assert!(visual.debug_bounds("popup-menu-surface").is_some());

        // Menu items:
        // 0: Indent Using Spaces
        // 1: Indent Using Tabs
        // (sep)
        // 2: Tab Width: 2
        // 3: Tab Width: 4
        // 4: Tab Width: 8
        // (sep)
        // 5: Detect Indentation from Content
        // (sep)
        // 6: Convert Indentation to Spaces
        // 7: Convert Indentation to Tabs
        // Click "Indent Using Tabs" (second item -> down, down, enter).
        visual.simulate_keystrokes("down down enter");
        draw(visual);
        let expected_tabs: &'static str = Box::leak(
            format!(
                "status-file-indentation: {}",
                t!("status.indent_tabs", count = 2)
            )
            .into_boxed_str(),
        );
        assert!(visual.debug_bounds(expected_tabs).is_some());
        visual.update(|_, cx| {
            let file = workspace.read(cx).active_file().unwrap();
            let tab = file.editor.read(cx).tab_settings();
            assert_eq!((tab.tab_size, tab.hard_tabs), (2, true));
            assert_eq!(file.indentation_source, IndentationSource::Manual);
        });

        // Re-open menu and trigger "Convert Indentation to Tabs" (last item, index 7).
        let button_bounds = visual.debug_bounds(expected_tabs).unwrap();
        visual.simulate_click(button_bounds.center(), Modifiers::none());
        draw(visual);
        visual.simulate_keystrokes("down down down down down down down down enter");
        draw(visual);
        visual.update(|_, cx| {
            let file = workspace.read(cx).active_file().unwrap();
            assert_eq!(
                file.editor.read(cx).text().to_string(),
                "def f():\n\treturn 1\n"
            );
            assert_eq!(
                file.editor
                    .read(cx)
                    .selection_endpoints()
                    .collect::<Vec<_>>(),
                vec![(0, 0)]
            );
        });

        // Re-open menu and trigger "Detect Indentation from Content" (item index 5).
        let button_bounds = visual.debug_bounds(expected_tabs).unwrap();
        visual.simulate_click(button_bounds.center(), Modifiers::none());
        draw(visual);
        visual.simulate_keystrokes("down down down down down down enter");
        draw(visual);
        visual.update(|_, cx| {
            let file = workspace.read(cx).active_file().unwrap();
            assert_eq!(file.indentation_source, IndentationSource::Detected);
            assert!(file.editor.read(cx).tab_settings().hard_tabs);
        });

        Ok(())
    }
}

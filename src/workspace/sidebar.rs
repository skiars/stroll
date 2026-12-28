use super::*;

pub(super) struct SidebarView(pub(super) WeakEntity<Workspace>);

impl Render for SidebarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.0
            .update(cx, |workspace, cx| {
                let mode = cx.theme().mode;
                let colors = Palette::for_mode(mode);
                let viewport_width = window.viewport_size().width;
                let Some(tree_width) = workspace.visible_file_tree_width(viewport_width) else {
                    return Empty.into_any_element();
                };
                let tree_gradient = workspace.tree_pane_gradient(mode, colors);
                let corner = if tree_gradient.is_some() {
                    project_gradient::EDITOR_CORNER
                } else {
                    px(0.)
                };
                let tree_colors = if tree_gradient.is_some() {
                    ProjectGradient::controls(colors, mode)
                } else {
                    colors
                };
                workspace
                    .sidebar(tree_width, window, cx, tree_colors, tree_gradient, corner)
                    .into_any_element()
            })
            .unwrap_or_else(|_| Empty.into_any_element())
    }
}

impl Workspace {
    pub(super) fn sidebar(
        &self,
        width: Pixels,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
        gradient: Option<PaneGradient>,
        corner: Pixels,
    ) -> impl IntoElement {
        let rows = self.rows.clone();
        let in_workspace = self.view == WorkspaceView::Editor;
        let drag_repo = self
            .repository
            .as_ref()
            .filter(|_| self.tree_entry_drag_available())
            .cloned();
        let repository = self.repository.clone();
        let associations = self.config.file_associations.clone();
        let status = self.tree.tree_status.clone();
        let inline = self.tree.tree_edit.as_ref().and_then(|edit| {
            let (index, depth, replace) = edit.row(&rows)?;
            let guides = if replace {
                rows[index].guides
            } else if depth == 0 {
                file_tree::TreeGuides::default()
            } else {
                let has_children = rows.get(index).is_some_and(|row| row.depth == depth);
                file_tree::TreeGuides::new(
                    rows[index - 1].guides.continuing(),
                    depth,
                    !has_children,
                )
            };
            Some((index, depth, replace, guides))
        });
        let row_count = rows.len() + usize::from(inline.is_some_and(|(_, _, replace, _)| !replace));
        let tree_focused = self.tree.tree_focus.is_focused(window);
        let keyboard_info = tree_focused
            .then(|| self.vim.tree_info_card(&self.tree.tree_keyboard_path))
            .flatten();
        let active = if tree_focused {
            Some(self.tree.tree_keyboard_path.clone())
        } else if self.view == WorkspaceView::Docs {
            self.session.document.clone()
        } else {
            self.tabs.active().map(Path::to_owned)
        };
        let has_selection = in_workspace && !self.tree.tree_selection.is_empty();
        let selection = Rc::new(if in_workspace {
            self.tree.tree_selection.clone()
        } else {
            BTreeSet::new()
        });
        let selected_drag_entries: Rc<Vec<tree_transfer::TreeDragEntry>> =
            Rc::new(if has_selection && self.tree.tree_selection.len() > 1 {
                self.top_level_selected_tree_entries()
                    .into_iter()
                    .map(|entry| tree_transfer::TreeDragEntry {
                        path: entry.path,
                        directory: entry.directory,
                    })
                    .collect()
            } else {
                Vec::new()
            });
        let row_selection = selection.clone();
        let cursor_path = self.tree.tree_keyboard_path.clone();
        let weak = cx.entity().downgrade();
        let root_menu = weak.clone();
        let drop_hover: tree_transfer::DropHover = Rc::default();
        let active_drop_target = if in_workspace && cx.has_active_drag() {
            self.tree
                .tree_drop_target
                .as_ref()
                .map(|(dir, _)| dir.clone())
        } else {
            None
        };
        let repo_name = self
            .repository
            .as_ref()
            .map(|repo| repo.name.clone())
            .unwrap_or_default();
        let frame = self.tree_motion.borrow_mut().frame(
            &rows,
            |row| row.entry.path.clone(),
            inline.is_none(),
            window,
            cx,
        );
        self.tree_motion.borrow_mut().apply_collapse_reveal(
            frame.as_deref(),
            row_count,
            &self.tree_scroll,
        );
        // Keep the inline create/rename field clear of the overlay while it has focus.
        let sticky_enabled =
            self.config.current().appearance.file_tree_sticky_scroll && inline.is_none();
        let sticky = sticky_enabled.then(|| {
            tree_sticky_scroll::overlay(tree_sticky_scroll::StickyOverlayInput {
                rows: rows.clone(),
                frame: frame.clone(),
                scroll: self.tree_scroll.0.borrow().base_handle.clone(),
                workspace: weak.clone(),
                active: active.clone(),
                selection: selection.clone(),
                in_workspace,
                drop_hover: drop_hover.clone(),
                drop_target: active_drop_target.clone(),
                colors,
                gradient: gradient.clone(),
            })
        });
        let row_height = tree_motion::row_height(window);
        let reveal_row = self
            .tree_motion
            .borrow_mut()
            .row_to_reveal(&self.tree_scroll, frame.is_some())
            .and_then(|index| {
                let row = match &frame {
                    Some(frame) => frame.row_span(index)?,
                    None => (row_height * index, row_height),
                };
                let content_height = frame
                    .as_ref()
                    .map_or(row_height * row_count, |frame| frame.height());
                Some((row, content_height, rows.get(index)?.depth))
            });
        let reveal_scroll = self.tree_scroll.0.borrow().base_handle.clone();
        let tree_scroll_handle = reveal_scroll.clone();
        let rows = frame.as_ref().map_or(rows, |frame| frame.rows.clone());
        let show_doc_titles =
            self.view == WorkspaceView::Docs && self.session.panels.docs_tree_titles;
        let horizontal =
            self.config.current().appearance.file_tree_horizontal_scroll && inline.is_none();
        let content_width = if horizontal {
            width.max(self.tree_horizontal.content_width(
                &rows,
                show_doc_titles.then_some((
                    self.markdown_titles.cache.as_ref(),
                    self.markdown_titles.version,
                )),
                window,
                cx,
            ))
        } else {
            width
        };
        let scrollbar_height = if content_width > width {
            px(10.)
        } else {
            px(0.)
        };
        let formats = self.file_formats.clone();
        let doc_titles = self.markdown_titles.cache.clone();
        let tree_hover_edge = Rc::new(Cell::new(None));
        let hover_edge = tree_hover_edge.clone();
        let viewport_geometry = canvas(
            move |bounds, _, _| {
                tree_hover_edge.set(Some(bounds));
                if let Some((row, content_height, depth)) = reveal_row {
                    let height = bounds.size.height;
                    let sticky_rows = if sticky_enabled {
                        tree_sticky_scroll::row_limit(height, row_height).min(depth)
                    } else {
                        0
                    };
                    let (top, row_size) = row;
                    let context = row_height * 2.;
                    scroll_row_with_context(
                        &reveal_scroll,
                        top..top + row_size,
                        height,
                        (content_height - height).max(px(0.)),
                        row_height * sticky_rows,
                        (context, context),
                    );
                }
            },
            |_, _, _, _| (),
        )
        .absolute()
        .inset_0();

        let probe_paths = Rc::new(RefCell::new(Vec::new()));
        let probed = self.file_probes.checked.clone();
        let title_probe_paths = Rc::new(RefCell::new(Vec::new()));
        let font_size = px(file_name_font_size(cx));
        let row_drop_hover = drop_hover.clone();
        let row_drop_target = active_drop_target.clone();
        let legacy_ssh_symlinks = repository
            .as_ref()
            .and_then(|repo| repo.ssh.as_ref())
            .is_some_and(|ssh| !ssh.supports_symlink_tree());
        let list = tree_motion::tree_list(
            cx.entity(),
            "file-tree",
            row_count,
            &self.tree_scroll,
            horizontal,
            frame,
            move |index, visual, cx| {
                let mut row_index = index;
                let mut editing = false;
                if let Some((edit_index, depth, replace, guides)) = inline {
                    editing = index == edit_index;
                    if editing && !replace {
                        return weak
                            .read_with(cx, |this, _| {
                                this.tree.tree_edit.as_ref().map(|edit| {
                                    edit.element(
                                        file_tree::tree_row_base(
                                            "workspace-tree-edit".into(),
                                            depth,
                                            guides,
                                            colors.muted,
                                        ),
                                        colors,
                                        font_size,
                                        this.tree_busy,
                                        weak.clone(),
                                    )
                                })
                            })
                            .ok()
                            .flatten();
                    }
                    if index > edit_index && !replace {
                        row_index -= 1;
                    }
                }
                let row = &rows[row_index];
                let entry = row.entry.clone();
                let directory = entry.directory;
                let legacy_symlink = entry.symlink && legacy_ssh_symlinks;
                let openable_file = entry.is_openable_file() && !legacy_symlink;
                if in_workspace
                    && !editing
                    && openable_file
                    && !visual.exiting
                    && !formats.contains_key(&entry.path)
                    && !probed.borrow().contains(&entry.path)
                    && language_for(&entry.path) == "text"
                    && !crate::image_viewer::is_image(&entry.path)
                    && !audio_preview::is_audio(&entry.path)
                    && let Some(repo) = &repository
                {
                    let mut paths = probe_paths.borrow_mut();
                    if paths.is_empty() {
                        let pending = probe_paths.clone();
                        let repo = repo.clone();
                        let weak = weak.clone();
                        cx.defer(move |cx| {
                            let paths = std::mem::take(&mut *pending.borrow_mut());
                            _ = weak.update(cx, |this, cx| {
                                if this
                                    .repository
                                    .as_ref()
                                    .is_some_and(|current| Arc::ptr_eq(current, &repo))
                                {
                                    this.probe_visible_files(paths, cx);
                                }
                            });
                        });
                    }
                    paths.push(entry.path.clone());
                }
                if show_doc_titles
                    && !editing
                    && openable_file
                    && !visual.exiting
                    && docs::is_markdown(&entry.path)
                    && !doc_titles.contains_key(&entry.path)
                    && let Some(repo) = &repository
                {
                    let mut paths = title_probe_paths.borrow_mut();
                    if paths.is_empty() {
                        let pending = title_probe_paths.clone();
                        let repo = repo.clone();
                        let weak = weak.clone();
                        cx.defer(move |cx| {
                            let paths = std::mem::take(&mut *pending.borrow_mut());
                            _ = weak.update(cx, |this, cx| {
                                if this
                                    .repository
                                    .as_ref()
                                    .is_some_and(|current| Arc::ptr_eq(current, &repo))
                                {
                                    this.probe_visible_markdown_titles(paths, cx);
                                }
                            });
                        });
                    }
                    paths.push(entry.path.clone());
                }
                let selected = if has_selection {
                    row_selection.contains(&entry.path)
                } else {
                    active.as_ref() == Some(&entry.path)
                };
                let focused_cursor = has_selection && tree_focused && cursor_path == entry.path;
                let dimmed = (row.dimmed || entry.broken_symlink || legacy_symlink) && !selected;
                let view = weak.clone();
                let clicked = entry.clone();
                let row_id = format!("workspace-tree-row:{}", paths::display(&entry.path));
                let name = if show_doc_titles && openable_file {
                    doc_titles
                        .get(&entry.path)
                        .and_then(|title| title.as_ref())
                        .map(ToString::to_string)
                        .unwrap_or_else(|| file_name(&entry.path).to_owned())
                } else {
                    file_name(&entry.path).to_owned()
                };
                let status_color = in_workspace
                    .then(|| status.decoration_color(&entry, colors, cx))
                    .flatten();
                let directory_color = file_tree::directory_icon_color(row, selected, colors);
                let badge_bg = if selected {
                    colors.bg.blend(colors.accent.opacity(0.15))
                } else {
                    colors.bg
                };
                let badge_color = if selected {
                    colors.accent
                } else {
                    colors.muted
                };
                let entry_icon = if directory && entry.symlink {
                    folder_icons::symlink_folder_icon(
                        row.expanded,
                        directory_color,
                        badge_color,
                        badge_bg,
                    )
                } else if directory {
                    folder_icons::folder_icon(&entry.path, row.expanded, directory_color, colors)
                } else if entry.broken_symlink {
                    icon(
                        IconName::Unlink2,
                        if selected {
                            colors.accent
                        } else {
                            colors.danger.opacity(0.8)
                        },
                        file_tree::TREE_ICON_SIZE,
                    )
                    .into_any_element()
                } else if legacy_symlink {
                    icon(IconName::Link, badge_color, file_tree::TREE_ICON_SIZE).into_any_element()
                } else if entry.symlink {
                    file_icons::symlink_badge(
                        file_type_icon(
                            repository.as_deref(),
                            &associations,
                            &entry.path,
                            formats.get(&entry.path).copied(),
                            colors,
                            file_tree::TREE_ICON_SIZE,
                        )
                        .into_any_element(),
                        badge_color,
                        badge_bg,
                        file_tree::TREE_ICON_SIZE,
                    )
                } else {
                    file_type_icon(
                        repository.as_deref(),
                        &associations,
                        &entry.path,
                        formats.get(&entry.path).copied(),
                        colors,
                        file_tree::TREE_ICON_SIZE,
                    )
                    .into_any_element()
                };
                if editing {
                    return weak
                        .read_with(cx, |this, _| {
                            this.tree.tree_edit.as_ref().map(|edit| {
                                let row = file_tree::tree_row_base(
                                    "workspace-tree-edit".into(),
                                    row.depth,
                                    row.guides,
                                    colors.muted,
                                )
                                .child(entry_icon);
                                edit.element(row, colors, font_size, this.tree_busy, weak.clone())
                            })
                        })
                        .ok()
                        .flatten();
                }
                let element = file_tree::tree_row(row_id, row, selected, colors)
                    .when(focused_cursor, |row| {
                        row.border_1().border_color(colors.accent.opacity(0.45))
                    })
                    .cursor_pointer()
                    .when(
                        in_workspace && openable_file && audio_preview::is_audio(&entry.path),
                        |row| {
                            row.on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.prevent_default()
                            })
                        },
                    )
                    .on_click(move |event, window, cx| {
                        _ = view.update(cx, |this, cx| {
                            this.tree_click(clicked.clone(), event, window, cx)
                        });
                    })
                    .child(entry_icon)
                    .child(
                        div()
                            .min_w_0()
                            .when(horizontal, |name| name.whitespace_nowrap().flex_shrink_0())
                            .when(!horizontal, |name| name.truncate())
                            .text_size(font_size)
                            .when(dimmed, |name| name.text_color(colors.muted))
                            .when_some(status_color, |name, color| name.text_color(color))
                            .child(name),
                    );
                let info = (!directory || entry.symlink).then(|| {
                    hover_info::FileInfo::new(weak.clone(), entry.path.clone())
                        .at_tree_edge(hover_edge.clone())
                });
                let element = if let Some(card) = &keyboard_info {
                    if let Some(info) = info.filter(|_| selected && !visual.exiting) {
                        info.attach_keyboard(element, card.clone())
                    } else {
                        element
                    }
                } else if in_workspace
                    && openable_file
                    && crate::image_viewer::is_image(&entry.path)
                    && let Some(repo) = repository.clone()
                {
                    let path = entry.path.clone();
                    image_preview::hover_image(
                        element,
                        None,
                        move || {
                            let cache = crate::resource_cache::ResourceCache::for_desktop();
                            repo.read_workspace_image(&path, false, cache.as_ref())
                        },
                        entry.path.clone(),
                        info,
                    )
                } else if let Some(info) = info {
                    info.attach(element, Placement::Right)
                } else {
                    element
                };
                Some(if in_workspace {
                    let drop_dir = if entry.directory {
                        entry.path.clone()
                    } else {
                        entry.path.parent().unwrap_or(Path::new("")).to_owned()
                    };
                    let parent_drop_highlight =
                        entry.directory && row_drop_target.as_ref() == Some(&entry.path);
                    let element = element.when(parent_drop_highlight, |row| {
                        row.bg(colors.accent.opacity(0.18))
                    });
                    let element = if !selected_drag_entries.is_empty()
                        && row_selection.contains(&entry.path)
                    {
                        tree_transfer::tree_entries_drag_source(
                            element,
                            (*selected_drag_entries).clone(),
                            drag_repo.as_ref(),
                        )
                    } else {
                        tree_transfer::tree_drag_source(element, &entry, drag_repo.as_ref())
                    };
                    let drop_zone = if entry.directory {
                        tree_transfer::DropZone::Directory
                    } else {
                        tree_transfer::DropZone::File
                    };
                    let element = tree_transfer::tree_drop_target(
                        element,
                        drop_dir,
                        drop_zone,
                        row_drop_hover.clone(),
                        weak.clone(),
                        colors,
                    );
                    file_tree::tree_menu(element, Some(entry), weak.clone())
                } else {
                    let element =
                        tree_transfer::tree_drag_source(element, &entry, drag_repo.as_ref());
                    file_tree::document_tree_menu(element, Some(entry), weak.clone())
                })
            },
        );
        v_flex()
            .id("workspace-file-tree-pane")
            .relative()
            .w(width)
            .h_full()
            .flex_shrink_0()
            .track_focus(&self.tree.tree_focus)
            .key_context(
                match (in_workspace, self.config.current().keyboard.vim_mode) {
                    (true, true) => "FileTree WorkspaceFileTree VimTree",
                    (false, true) => "FileTree VimTree",
                    (true, false) => "FileTree WorkspaceFileTree",
                    (false, false) => "FileTree",
                },
            )
            .on_action(
                cx.listener(|this, action: &file_tree::OpenTreeFile, window, cx| {
                    this.open_tree_file(action.preview, window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, action: &file_tree::NavigateTree, window, cx| {
                    this.navigate_tree(*action, window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &file_tree::CopyTreeRelativePath, window, cx| {
                    this.copy_tree_relative_path(window, cx);
                }),
            )
            .when(in_workspace, |pane| {
                pane.on_action(
                    cx.listener(|this, _: &file_tree::RenameTreeEntry, window, cx| {
                        this.tree_key_action(file_tree::TreeAction::Rename, window, cx);
                    }),
                )
                .on_action(
                    cx.listener(|this, _: &file_tree::DeleteTreeEntry, window, cx| {
                        this.tree_key_action(file_tree::TreeAction::Delete, window, cx);
                    }),
                )
                .on_action(cx.listener(
                    |this, direction: &file_tree::ExtendTreeSelection, window, cx| {
                        this.extend_tree_selection(*direction, window, cx);
                    },
                ))
                .on_action(
                    cx.listener(|this, _: &file_tree::SelectAllTreeEntries, window, cx| {
                        this.select_all_tree_entries(window, cx);
                    }),
                )
                .on_action(
                    cx.listener(|this, _: &file_tree::ClearTreeSelection, window, cx| {
                        this.clear_tree_selection_action(window, cx);
                    }),
                )
                .on_action(cx.listener(|this, _: &file_tree::RefreshTree, window, cx| {
                    this.tree_key_action(file_tree::TreeAction::Refresh, window, cx);
                }))
                .on_drop(|_: &ExternalPaths, _, _| {})
                .on_action(
                    cx.listener(|this, _: &tree_transfer::CopyTreeEntry, window, cx| {
                        this.tree_key_copy(false, window, cx);
                    }),
                )
                .on_action(
                    cx.listener(|this, _: &tree_transfer::CutTreeEntry, window, cx| {
                        this.tree_key_copy(true, window, cx);
                    }),
                )
                .on_action(
                    cx.listener(|this, _: &tree_transfer::PasteTreeEntry, window, cx| {
                        this.tree_key_paste(false, window, cx);
                    }),
                )
                .on_action(cx.listener(
                    |this, _: &tree_transfer::MoveTreeClipboard, window, cx| {
                        this.tree_key_paste(true, window, cx);
                    },
                ))
            })
            .child({
                let header = h_flex()
                    .id("workspace-tree-header")
                    .h(px(40.))
                    .px_3()
                    .child(div().flex_1().font_semibold().text_size(px(12.5)).child(
                        if self.view == WorkspaceView::Docs {
                            t!("common.docs")
                        } else {
                            t!("common.workspace")
                        },
                    ))
                    .when(
                        self.view == WorkspaceView::Docs
                            && self.docs_state.docs_tree_loading
                            && !self.docs_state.docs_tree_complete,
                        |header| {
                            header.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(colors.muted)
                                    .child(t!("docs.loading_tree")),
                            )
                        },
                    )
                    .when(self.view == WorkspaceView::Docs, |header| {
                        header.child(
                            icon_button(
                                "toggle-docs-tree-titles",
                                IconName::Type,
                                if show_doc_titles {
                                    t!("docs.show_file_names")
                                } else {
                                    t!("docs.show_titles")
                                },
                            )
                            .debug_selector(|| "toggle-docs-tree-titles".into())
                            .selected(show_doc_titles)
                            .when(show_doc_titles, |button| {
                                button
                                    .text_color(colors.accent)
                                    .bg(colors.accent.alpha(0.15))
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.session.panels.docs_tree_titles =
                                    !this.session.panels.docs_tree_titles;
                                this.window_session.session_revision += 1;
                                cx.notify();
                            })),
                        )
                    })
                    .child(
                        icon_button(
                            "collapse",
                            IconName::ListCollapse,
                            t!("workspace.collapse_all"),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.tree_motion.get_mut().start();
                            if this.view == WorkspaceView::Docs {
                                this.docs_state.docs_expanded.clear();
                                this.docs_state.docs_tree_reveal = None;
                            } else {
                                this.expanded.clear();
                                this.tree.tree_reveal = None;
                                this.cancel_tree_operation_reveal();
                            }
                            this.rebuild_tree();
                            if this.view == WorkspaceView::Editor {
                                this.prune_tree_selection_to_rows();
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        icon_button(
                            "hide-file-tree",
                            IconName::PanelLeftClose,
                            t!("workspace.hide_file_tree"),
                        )
                        .debug_selector(|| "hide-file-tree".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.set_file_tree_visible(false);
                            cx.notify();
                        })),
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.focus_tree(PathBuf::new(), window, cx);
                    }));
                if in_workspace {
                    let header = tree_transfer::tree_drop_target(
                        header,
                        PathBuf::new(),
                        tree_transfer::DropZone::Directory,
                        drop_hover.clone(),
                        root_menu.clone(),
                        colors,
                    );
                    file_tree::tree_menu(header, None, root_menu.clone())
                } else {
                    file_tree::document_tree_menu(header, None, root_menu.clone())
                }
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .pb(scrollbar_height)
                    .child(
                        div()
                            .relative()
                            .size_full()
                            .child(viewport_geometry)
                            .child(
                                div()
                                    .relative()
                                    .size_full()
                                    .when(
                                        gradient.is_none() && colors.bg.is_opaque(),
                                        |viewport| {
                                            viewport
                                                .partial_scroll(move |_| {
                                                    tree_scroll_handle.offset().y
                                                })
                                                .child(scroll_viewport_background(colors.bg))
                                        },
                                    )
                                    .when(gradient.is_some(), |viewport| viewport.partial_repaint())
                                    .child(
                                        div()
                                            .id("workspace-file-tree-viewport")
                                            .debug_selector(|| "workspace-file-tree-viewport".into())
                                            .size_full()
                                            .when(horizontal, |viewport| {
                                                viewport
                                                    .overflow_x_scroll()
                                                    .restrict_scroll_to_axis()
                                                    .track_scroll(&self.tree_horizontal.handle)
                                            })
                                            .child(
                                                div()
                                                    .relative()
                                                    .w(content_width)
                                                    .h_full()
                                                    .flex_shrink_0()
                                                    // Scale wheel input before it reaches the viewport scroller.
                                                    .when(scrollbar_height > px(0.), |content| {
                                                        content.on_scroll(
                                                            cx.listener(
                                                                Self::scroll_tree_with_wheel,
                                                            ),
                                                        )
                                                    })
                                                    .child(if in_workspace {
                                                        let root_area =
                                                            tree_transfer::tree_drop_target(
                                                                div()
                                                                    .id("workspace-tree-root-menu")
                                                                    .size_full()
                                                                    .when(
                                                                        active_drop_target
                                                                            .as_deref()
                                                                            == Some(Path::new("")),
                                                                        |el| {
                                                                            el.bg(colors
                                                                                .accent
                                                                                .opacity(0.06))
                                                                                .border_1()
                                                                                .border_color(
                                                                                    colors
                                                                                        .accent
                                                                                        .opacity(
                                                                                            0.35,
                                                                                        ),
                                                                                )
                                                                        },
                                                                    )
                                                                    .child(list),
                                                                PathBuf::new(),
                                                                tree_transfer::DropZone::RootContainer,
                                                                drop_hover.clone(),
                                                                root_menu.clone(),
                                                                colors,
                                                            );
                                                        file_tree::tree_menu(
                                                            root_area,
                                                            None,
                                                            root_menu.clone(),
                                                        )
                                                    } else {
                                                        list.into_any_element()
                                                    })
                                                    .children(sticky),
                                            ),
                                    ),
                            )
                            .when(in_workspace, |pane| {
                                pane.child(tree_transfer::drop_indicator_overlay(
                                    drop_hover,
                                    self.tree.tree_drop_target.clone(),
                                    repo_name,
                                    root_menu,
                                    colors,
                                    cx,
                                ))
                            })
                            .child(
                                div().absolute().inset_0().child(
                                    pane_scrollbar(&self.tree_scroll)
                                        .id("workspace-file-tree-scroll")
                                        .viewport_from_layout(),
                                ),
                            ),
                    )
                    .when(scrollbar_height > px(0.), |body| {
                        body.child(
                            div().absolute().inset_0().child(
                                pane_scrollbar(&self.tree_horizontal.handle)
                                    .id("workspace-file-tree-horizontal-scroll")
                                    .axis(ScrollbarAxis::Horizontal)
                                    .mode(ScrollbarMode::Always)
                                    .viewport_from_layout(),
                            ),
                        )
                    }),
            )
            .child(panel_resize(
                "workspace-tree-resize",
                HandleEdge::Trailing,
                FILE_TOOLBAR_HEIGHT,
            ))
            .when(gradient.is_some(), |pane| {
                pane.child(project_gradient::pane_divider(
                    corner,
                    colors.border,
                    cx.theme().mode,
                ))
            })
            .when(gradient.is_none(), |pane| {
                pane.child(pane_edge(
                    HandleEdge::Trailing,
                    FILE_TOOLBAR_HEIGHT,
                    cx.theme().mode,
                ))
            })
    }

    pub(super) fn show_file_tree_button(&self, cx: &Context<Self>) -> Option<Button> {
        let visible = if self.view == WorkspaceView::Docs {
            self.session.panels.docs_tree
        } else {
            self.session.panels.editor_tree
        };
        (!visible && !self.standalone_state.standalone).then(|| {
            icon_button(
                "show-file-tree",
                IconName::PanelLeftOpen,
                t!("workspace.show_file_tree"),
            )
            .debug_selector(|| "show-file-tree".into())
            .on_click(cx.listener(|this, _, window, cx| {
                this.set_file_tree_visible(true);
                this.resume_tree_reveal(window, cx);
                cx.notify();
            }))
        })
    }

    pub(super) fn set_file_tree_visible(&mut self, visible: bool) {
        let state = if self.view == WorkspaceView::Docs {
            &mut self.session.panels.docs_tree
        } else {
            &mut self.session.panels.editor_tree
        };
        if *state != visible {
            *state = visible;
            self.window_session.session_revision += 1;
        }
    }

    pub(super) fn file_tree_width_limit(width: Pixels) -> Pixels {
        (width * 0.42).max(FILE_TREE_MIN_WIDTH)
    }

    pub(super) fn visible_file_tree_width(&self, width: Pixels) -> Option<Pixels> {
        let (visible, tree_width) = match self.view {
            WorkspaceView::Docs => (self.session.panels.docs_tree, self.docs_tree_width),
            WorkspaceView::Editor => (self.session.panels.editor_tree, self.editor_tree_width),
            WorkspaceView::Git => return None,
        };
        (!self.standalone_state.standalone && visible)
            .then(|| tree_width.min(Self::file_tree_width_limit(width)))
    }

    pub(super) fn set_file_tree_width(
        &mut self,
        width: Pixels,
        available: Pixels,
        cx: &mut Context<Self>,
    ) {
        let current = match self.view {
            WorkspaceView::Docs => &mut self.docs_tree_width,
            WorkspaceView::Editor => &mut self.editor_tree_width,
            WorkspaceView::Git => return,
        };
        *current = width.clamp(FILE_TREE_MIN_WIDTH, Self::file_tree_width_limit(available));
        cx.notify();
    }
}

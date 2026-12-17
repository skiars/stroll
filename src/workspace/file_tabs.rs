use rust_i18n::t;

use std::{
    cell::Cell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ElementExt as _, Icon, InteractiveElementExt as _, Placement,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{ContextMenuExt, PopupMenuItem},
    popover::{Popover, PopoverState},
    scroll::{ScrollableMask, Scrollbar, ScrollbarMode, popup_scrollbar},
    v_flex,
};
use gpui_kit_assets::IconName;

use crate::{docs, paths, repository::Repository};

use super::{
    FILE_TOOLBAR_HEIGHT, Palette, TAB_BAR_BUTTON_SIZE, TAB_CLOSE_BUTTON_SIZE, TAB_CLOSE_ICON_SIZE,
    Workspace, file_type_icon, tab_bar_icon_button,
};

const TAB_BAR_GAP: Pixels = px(6.);
const TAB_DRAG_EDGE: Pixels = px(24.);
const TAB_DRAG_SCROLL_STEP: Pixels = px(12.);

#[derive(Clone)]
pub(super) struct TabDrag {
    workspace: WeakEntity<Workspace>,
    repo: Option<Arc<Repository>>,
    path: PathBuf,
    label: SharedString,
}

impl TabDrag {
    fn is_current(&self, workspace: &Workspace) -> bool {
        let same_worktree = match (&self.repo, &workspace.repository) {
            (Some(source), Some(current)) => source.same_worktree(current),
            (None, None) => true,
            _ => false,
        };
        workspace.view == super::WorkspaceView::Editor
            && same_worktree
            && workspace.tabs.index(&self.path).is_some()
    }

    pub(super) fn terminal_source(&self, cx: &App) -> Option<(&Repository, &Path)> {
        if super::untitled::is_untitled(&self.path)
            || !self
                .workspace
                .read_with(cx, |workspace, _| self.is_current(workspace))
                .ok()?
        {
            return None;
        }
        Some((self.repo.as_deref()?, &self.path))
    }

    pub(super) fn agent_source_in(
        &self,
        workspace: &Workspace,
        entity_id: EntityId,
    ) -> Option<(Option<&Repository>, &Path)> {
        if self.workspace.entity_id() != entity_id
            || super::untitled::is_untitled(&self.path)
            || !self.is_current(workspace)
        {
            return None;
        }
        Some((self.repo.as_deref(), &self.path))
    }
}

impl Render for TabDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        super::tree_transfer::path_drag_label(self.label.clone(), cx)
    }
}

fn tab_insertion_slot(scroll: &ScrollHandle, count: usize, x: Pixels) -> Option<(usize, Pixels)> {
    let offset = scroll.offset().x;
    let mut previous_right = None;
    for index in 0..count {
        let bounds = scroll.bounds_for_item(index)?;
        if x < bounds.center().x + offset {
            let boundary =
                previous_right.map_or(bounds.left(), |right| (right + bounds.left()) / 2.);
            return Some((index, boundary + offset));
        }
        previous_right = Some(bounds.right());
    }
    previous_right.map(|right| (count, right + offset))
}

fn scroll_tab_drag_at_edge(scroll: &ScrollHandle, window: &mut Window, cx: &App) {
    let bounds = scroll.bounds();
    let cursor = window.mouse_position();
    if !cx.has_active_drag() || !bounds.contains(&cursor) {
        return;
    }
    let edge = TAB_DRAG_EDGE.min(bounds.size.width / 3.);
    let mut offset = scroll.offset();
    let next = if cursor.x < bounds.left() + edge {
        (offset.x + TAB_DRAG_SCROLL_STEP).min(px(0.))
    } else if cursor.x > bounds.right() - edge {
        (offset.x - TAB_DRAG_SCROLL_STEP).max(-scroll.max_offset().x)
    } else {
        return;
    };
    if next != offset.x {
        offset.x = next;
        scroll.set_offset(offset);
        window.refresh();
    }
}

impl Workspace {
    pub(super) fn tab_bar(
        &self,
        cx: &Context<Self>,
        colors: Palette,
        corner: Pixels,
    ) -> impl IntoElement {
        let labels = self.tab_labels();
        let more = self.tab_bar.tabs_overflow || self.tab_bar.open_files_list;
        h_flex()
            .id("editor-tab-bar")
            .debug_selector(|| "workspace-tab-bar".into())
            .h(FILE_TOOLBAR_HEIGHT)
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .gap(TAB_BAR_GAP)
            .px_2()
            .bg(colors.bg)
            .rounded_tl(corner)
            .children(self.show_file_tree_button(cx))
            .child(self.tab_strip(&labels, more, cx, colors))
            .when(more, |bar| {
                bar.child(self.open_files_popover(labels, cx, colors))
            })
            .children(self.editor_preview_button(cx))
            .child(self.workspace_actions(cx))
    }

    pub(super) fn titlebar_tabs(&self, cx: &Context<Self>, colors: Palette) -> impl IntoElement {
        div()
            .id("standalone-title-tabs")
            .debug_selector(|| "standalone-title-tabs".into())
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            // Measure the strip in the space left by the title bar controls.
            .child(h_flex().absolute().inset_0().child(self.tab_strip(
                &self.tab_labels(),
                false,
                cx,
                colors,
            )))
    }

    fn tab_strip(
        &self,
        labels: &[String],
        overflow_menu_visible: bool,
        cx: &Context<Self>,
        colors: Palette,
    ) -> impl IntoElement {
        let scroll = self.tab_bar.tab_scroll.clone();
        let measure = cx.weak_entity();
        let width = self.tab_bar.tab_viewport_width;
        let was_overflow = self.tab_bar.tabs_overflow;
        let insertion_line = Rc::new(Cell::new(None));
        let strip = h_flex()
            .id("editor-tab-strip")
            .role(Role::TabList)
            .aria_label(t!("tabs.open_files"))
            .h(px(26.))
            .w_full()
            .min_w_0()
            .gap(px(6.))
            .overflow_x_scroll()
            .lock_scroll_axis()
            .track_scroll(&self.tab_bar.tab_scroll)
            .children(
                self.tabs
                    .paths()
                    .iter()
                    .zip(labels)
                    .map(|(path, label)| self.tab_element(path, label, cx, colors)),
            )
            .when(!self.standalone_state.standalone, |strip| {
                let owner = cx.weak_entity();
                let hover_scroll = self.tab_bar.tab_scroll.clone();
                let count = self.tabs.paths().len();
                let insertion_line = insertion_line.clone();
                strip
                    .can_drop(move |value, _, cx| {
                        value.downcast_ref::<TabDrag>().is_some_and(|drag| {
                            drag.workspace == owner
                                && owner
                                    .read_with(cx, |this, _| drag.is_current(this))
                                    .unwrap_or(false)
                        })
                    })
                    .drag_over::<TabDrag>(move |style, _, window, _| {
                        let x = window.mouse_position().x;
                        insertion_line.set(
                            tab_insertion_slot(&hover_scroll, count, x)
                                .map(|(_, boundary)| boundary),
                        );
                        style
                    })
                    .on_drop(cx.listener(|this, drag: &TabDrag, window, cx| {
                        let x = window.mouse_position().x;
                        if let Some((slot, _)) =
                            tab_insertion_slot(&this.tab_bar.tab_scroll, this.tabs.paths().len(), x)
                            && this.tabs.move_to_slot(&drag.path, slot)
                        {
                            this.reveal_active_tab();
                            cx.notify();
                        }
                    }))
            });

        // Observe the wrapper so the measurement canvas is outside the
        // scroll handle's indexed tab children.
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .child(strip)
            .on_prepaint(move |bounds, window, _| {
                // Measure against the space available without the trigger so
                // it can disappear again when the tabs fit.
                let full_width = bounds.size.width
                    + if overflow_menu_visible {
                        TAB_BAR_BUTTON_SIZE + TAB_BAR_GAP
                    } else {
                        px(0.)
                    };
                let content_width = bounds.size.width + scroll.max_offset().x;
                let overflow = content_width > full_width + px(1.);
                let resized = bounds.size.width != width;
                if resized || overflow != was_overflow {
                    window.on_next_frame(move |_, cx| {
                        _ = measure.update(cx, |this, cx| {
                            this.tab_bar.tab_viewport_width = bounds.size.width;
                            this.tab_bar.tabs_overflow = overflow;
                            if resized {
                                this.reveal_active_tab();
                            }
                            cx.notify();
                        });
                    });
                }
            })
            .child(ScrollableMask::vertical_wheel(&self.tab_bar.tab_scroll))
            .when(self.tab_bar.tabs_overflow, |this| {
                this.child(tab_overflow_indicator(&self.tab_bar.tab_scroll, colors))
            })
            .when(!self.standalone_state.standalone, |this| {
                let scroll = self.tab_bar.tab_scroll.clone();
                this.child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, (), window, _| {
                            if let Some(x) = insertion_line.take()
                                && bounds.size.width > px(2.)
                            {
                                let x = x.clamp(bounds.left() + px(1.), bounds.right() - px(1.));
                                let line = Bounds::new(
                                    point(x - px(1.), bounds.top() + px(5.)),
                                    size(px(2.), bounds.size.height - px(10.)),
                                );
                                window.paint_quad(fill(line, colors.accent));
                                if scroll.max_offset().x > px(0.) {
                                    window.on_next_frame(move |window, cx| {
                                        scroll_tab_drag_at_edge(&scroll, window, cx)
                                    });
                                }
                            }
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
            })
    }

    fn tab_element(
        &self,
        path: &Path,
        label: &str,
        cx: &Context<Self>,
        colors: Palette,
    ) -> impl IntoElement {
        let active = self.tabs.active() == Some(path);
        let select = path.to_owned();
        let debug_select = format!("select-tab:{}", paths::display(path));
        let tooltip = if super::untitled::is_untitled(path) {
            label.to_owned()
        } else if path.is_absolute() {
            format!("{} · {}", t!("tabs.local_file"), paths::display(path))
        } else {
            paths::display(path)
        };
        let info = super::hover_info::FileInfo::new(cx.weak_entity(), path.to_owned());
        let tab_group = SharedString::from(format!("editor-tab:{tooltip}"));
        let tab = h_flex()
            .id(SharedString::from(tooltip.clone()))
            .group(tab_group.clone())
            .h(px(26.))
            .min_w(px(108.))
            .max_w(px(240.))
            .flex_shrink_0()
            .pl(px(6.))
            .pr(px(2.))
            .gap(px(2.))
            .rounded(px(8.))
            .border_1()
            .border_color(transparent_black())
            .text_color(colors.muted)
            .when(self.standalone_state.standalone, |tab| {
                tab.when(cfg!(target_os = "windows"), |tab| tab.occlude())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| cx.stop_propagation())
            })
            .when(active, |tab| {
                tab.bg(colors.elevated)
                    .border_color(colors.surface)
                    .text_color(colors.ink)
            })
            .when(!active, |tab| {
                tab.bg(colors.soft)
                    .hover(|style| style.bg(colors.hover).text_color(colors.ink))
            })
            .child(
                info.attach(
                    h_flex()
                        .id("select-tab")
                        .debug_selector(move || debug_select)
                        .role(Role::Tab)
                        .aria_selected(active)
                        .aria_label(tooltip.clone())
                        .tab_index(0)
                        .tab_stop(active)
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .cursor_pointer()
                        .text_size(px(12.))
                        .on_mouse_down(MouseButton::Left, {
                            let select = select.clone();
                            cx.listener(move |this, _, window, cx| {
                                this.activate_tab(&select, window, cx);
                            })
                        })
                        // Only a double click pins the preview tab; activation already
                        // happened on mouse down.
                        .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                            if event.click_count() > 1 {
                                this.keep_tab(&select, cx);
                            }
                        }))
                        .when(!self.standalone_state.standalone, |label_element| {
                            label_element.on_drag(
                                TabDrag {
                                    workspace: cx.weak_entity(),
                                    repo: self.repository.clone(),
                                    path: path.to_owned(),
                                    label: label.to_owned().into(),
                                },
                                |drag, _, _, cx| cx.new(|_| drag.clone()),
                            )
                        })
                        .child(div().flex_shrink_0().mr_1().child(file_type_icon(
                            self.repository.as_deref(),
                            &self.config.file_associations,
                            path,
                            self.file_formats.get(path).copied(),
                            colors,
                            12.,
                        )))
                        .child(
                            div()
                                .truncate()
                                .min_w_0()
                                .when(self.tabs.is_preview(path), Styled::italic)
                                .child(label.to_owned()),
                        ),
                    Placement::Bottom,
                )
                .when(
                    self.tab_is_dirty(path) || self.tab_needs_attention(path),
                    |tab| tab.child(dirty_mark(colors, self.tab_needs_attention(path))),
                ),
            )
            .child(tab_close_button(
                path,
                cx.weak_entity(),
                active,
                colors,
                tab_group,
            ));
        self.tab_context_menu(tab, path, cx)
    }

    fn open_files_popover(
        &self,
        labels: Vec<String>,
        cx: &Context<Self>,
        colors: Palette,
    ) -> impl IntoElement {
        let workspace = cx.weak_entity();
        let scroll = self.tab_bar.open_files_scroll.clone();
        Popover::new("all-open-files")
            .dropdown_motion()
            .scrollable(false)
            .anchor(Anchor::TopRight)
            .offset(px(6.))
            .p_2()
            .open(self.tab_bar.open_files_list)
            .on_open_change(cx.listener(move |this, &open, _, cx| {
                this.tab_bar.open_files_list = open;
                if open
                    && let Some(index) = this.tabs.active().and_then(|path| this.tabs.index(path))
                {
                    this.tab_bar
                        .open_files_scroll
                        .scroll_to_item(index, ScrollStrategy::Center);
                }
                cx.notify();
            }))
            .trigger(
                tab_bar_icon_button(
                    "open-files-trigger",
                    IconName::Maximize2,
                    t!("tabs.open_files"),
                )
                .debug_selector(|| "open-files-trigger".into())
                .tooltip_placement(Placement::Bottom),
            )
            .content(move |_, window, cx| {
                let popup = cx.weak_entity();
                let width = px(440.).min(window.viewport_size().width - px(32.));
                let rows = workspace
                    .read_with(cx, |this, _| this.tabs.paths().len())
                    .unwrap_or_default();
                let height = (px(46.) * rows as f32)
                    .min(px(400.))
                    .min(window.viewport_size().height * 0.55);
                let workspace = workspace.clone();
                let labels = labels.clone();
                let list = uniform_list("open-files-list", rows, move |range, _, cx| {
                    workspace
                        .update(cx, |this, cx| {
                            range
                                .filter_map(|index| {
                                    let path = this.tabs.paths().get(index)?;
                                    let label = labels.get(index)?;
                                    Some(this.open_file_row(path, label, popup.clone(), cx, colors))
                                })
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default()
                })
                .w(width)
                .h(height)
                .track_scroll(&scroll);
                div()
                    .relative()
                    .w(width)
                    .h(height)
                    .child(list)
                    .child(div().absolute().inset_0().child(popup_scrollbar(&scroll)))
            })
    }

    fn open_file_row(
        &self,
        path: &Path,
        label: &str,
        popup: WeakEntity<PopoverState>,
        cx: &Context<Self>,
        colors: Palette,
    ) -> impl IntoElement + use<> {
        let active = self.tabs.active() == Some(path);
        let preview = self.tabs.is_preview(path);
        let untitled = super::untitled::is_untitled(path);
        let select = path.to_owned();
        let path_text = self.display_file_path(path);
        let row_group = SharedString::from(format!("open-file-row:{path_text}"));
        let row = h_flex()
            .id(SharedString::from(path_text.clone()))
            .group(row_group.clone())
            .w_full()
            .h(px(46.))
            .px_2()
            .rounded(px(6.))
            .hover(|style| style.bg(colors.hover))
            .when(active, |row| row.bg(colors.accent.opacity(0.15)))
            .child(
                v_flex()
                    .id("select-open-file")
                    .role(Role::Button)
                    .aria_label(path_text.clone())
                    .tab_index(0)
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, {
                        let workspace = cx.weak_entity();
                        move |_, window, cx| {
                            _ = popup.update(cx, |popup, cx| popup.dismiss(window, cx));
                            _ = workspace
                                .update(cx, |this, cx| this.activate_tab(&select, window, cx));
                        }
                    })
                    .child(
                        h_flex()
                            .min_w_0()
                            .text_size(px(13.))
                            .gap(px(3.))
                            .child(file_type_icon(
                                self.repository.as_deref(),
                                &self.config.file_associations,
                                path,
                                self.file_formats.get(path).copied(),
                                colors,
                                14.,
                            ))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .when(preview, Styled::italic)
                                    .child(label.to_owned()),
                            )
                            .when(
                                self.tab_is_dirty(path) || self.tab_needs_attention(path),
                                |row| row.child(dirty_mark(colors, self.tab_needs_attention(path))),
                            )
                            .when(!untitled && path.is_absolute(), |row| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_color(colors.muted)
                                        .child(t!("tabs.local_file")),
                                )
                            })
                            .when(preview, |row| {
                                row.child(div().flex_shrink_0().italic().child(t!("tabs.preview")))
                            }),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(colors.muted)
                            .child(path_text),
                    ),
            )
            .child(tab_close_button(
                path,
                cx.weak_entity(),
                active,
                colors,
                row_group,
            ));
        self.tab_context_menu(row, path, cx)
    }

    fn tab_reveal_menu_item(&self, path: &Path) -> Option<PopupMenuItem> {
        if super::untitled::is_untitled(path) {
            return None;
        }
        let target = if path.is_absolute() {
            Some(path.to_owned())
        } else {
            self.repository
                .as_ref()
                .filter(|repo| repo.ssh.is_none())
                .filter(|_| crate::remote::RepoPath::from_local(path).is_ok())
                .map(|repo| repo.root.join(path))
        }?;
        let reveal = target.exists().then_some(target);
        Some(self.system_files.reveal_menu_item(reveal, false))
    }

    fn tab_context_menu(
        &self,
        element: Stateful<Div>,
        path: &Path,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let path = path.to_owned();
        let workspace = cx.weak_entity();
        let focus = self.focus.clone();
        element
            .context_menu(move |mut menu, _, cx| {
                menu = menu.action_context(focus.clone());
                let (has_others, has_right, has_saved) = workspace
                    .update(cx, |this, _| {
                        let paths = this.tabs.paths();
                        (
                            paths.len() > 1,
                            this.tabs
                                .index(&path)
                                .is_some_and(|index| index + 1 < paths.len()),
                            paths.iter().any(|path| !this.tab_is_dirty(path)),
                        )
                    })
                    .unwrap_or_default();
                for (action, label, enabled) in [
                    (TabClose::This, t!("common.close"), true),
                    (TabClose::Others, t!("tabs.close_others"), has_others),
                    (TabClose::Right, t!("tabs.close_right"), has_right),
                    (TabClose::Saved, t!("tabs.close_saved"), has_saved),
                ] {
                    let path = path.clone();
                    let workspace = workspace.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .when(matches!(action, TabClose::This), |item| {
                                item.icon(IconName::X).action(Box::new(super::CloseTab))
                            })
                            .disabled(!enabled)
                            .on_click(move |_, window, cx| {
                                _ = workspace.update(cx, |this, cx| {
                                    let paths = this.tabs.paths();
                                    let Some(index) = this.tabs.index(&path) else {
                                        return;
                                    };
                                    let closing = paths
                                        .iter()
                                        .enumerate()
                                        .filter(|(i, candidate)| match action {
                                            TabClose::This => *i == index,
                                            TabClose::Others => *i != index,
                                            TabClose::Right => *i > index,
                                            TabClose::Saved => !this.tab_is_dirty(candidate),
                                        })
                                        .map(|(_, path)| path.clone())
                                        .collect();
                                    this.close_tabs(closing, window, cx);
                                });
                            }),
                    );
                }
                let (is_untitled, can_reveal_in_tree, reveal_in_manager, effective_markdown) =
                    workspace
                        .read_with(cx, |this, _| {
                            let is_untitled = super::untitled::is_untitled(&path);
                            let can_reveal_in_tree = !this.standalone_state.standalone
                                && !is_untitled
                                && !path.is_absolute();
                            (
                                is_untitled,
                                can_reveal_in_tree,
                                this.tab_reveal_menu_item(&path),
                                this.is_effective_markdown(&path),
                            )
                        })
                        .unwrap_or((false, false, None, docs::is_markdown(&path)));
                let can_add_to_agent = !is_untitled
                    && workspace
                        .read_with(cx, |this, _| {
                            !this.standalone_state.standalone && this.repository.is_some()
                        })
                        .unwrap_or(false);
                if can_add_to_agent {
                    let target = path.clone();
                    let workspace = workspace.clone();
                    menu = menu.separator().item(
                        PopupMenuItem::new(t!("agent.add_to_agent"))
                            .icon(IconName::Bot)
                            .on_click(move |_, window, cx| {
                                _ = workspace.update(cx, |this, cx| {
                                    this.attach_path_to_agent(&target, true, window, cx);
                                });
                            }),
                    );
                }
                if effective_markdown
                    || can_reveal_in_tree
                    || reveal_in_manager.is_some()
                    || !is_untitled
                {
                    menu = menu.separator();
                }
                if effective_markdown {
                    let target = path.clone();
                    let workspace = workspace.clone();
                    menu = menu.item(
                        PopupMenuItem::new(t!("tabs.open_in_docs"))
                            .icon(IconName::BookOpen)
                            .on_click(move |_, window, cx| {
                                _ = workspace.update(cx, |this, cx| {
                                    this.open_markdown_in_docs(target.clone(), window, cx)
                                });
                            }),
                    );
                }
                if can_reveal_in_tree {
                    let target = path.clone();
                    let workspace = workspace.clone();
                    menu = menu.item(
                        PopupMenuItem::new(t!("tabs.reveal_in_tree"))
                            .icon(IconName::CircleDot)
                            .on_click(move |_, window, cx| {
                                _ = workspace.update(cx, |this, cx| {
                                    this.reveal_in_file_tree(
                                        target.clone(),
                                        false,
                                        false,
                                        true,
                                        window,
                                        cx,
                                    )
                                });
                            }),
                    );
                }
                if let Some(item) = reveal_in_manager {
                    menu = menu.item(item);
                }
                if !is_untitled {
                    for (label, absolute) in [
                        (t!("tabs.copy_relative_path"), false),
                        (t!("tabs.copy_absolute_path"), true),
                    ] {
                        if path.is_absolute() && !absolute {
                            continue;
                        }
                        let path = path.clone();
                        let workspace = workspace.clone();
                        menu = menu.item(PopupMenuItem::new(label).icon(IconName::Link2).on_click(
                            move |_, _, cx| {
                                let path = if absolute && !path.is_absolute() {
                                    workspace
                                        .read_with(cx, |this, _| {
                                            this.repository
                                                .as_ref()
                                                .map(|repo| repo.root.join(&path))
                                        })
                                        .ok()
                                        .flatten()
                                } else {
                                    Some(path.clone())
                                };
                                if let Some(path) = path {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        paths::display(&path),
                                    ));
                                }
                            },
                        ));
                    }
                }
                menu
            })
            .shared_layer()
    }
}

#[derive(Clone, Copy)]
enum TabClose {
    This,
    Others,
    Right,
    Saved,
}

fn dirty_mark(colors: Palette, conflicted: bool) -> Div {
    div()
        .ml(px(3.))
        .flex_shrink_0()
        .size(px(6.))
        .rounded_full()
        .bg(if conflicted {
            colors.warning
        } else {
            colors.accent
        })
}

/// Read-only overflow indicator for the editor tab strip.
///
/// It lives in the 5 px gutter below the 26 px tabs, so its thumb never
/// crosses tab text. The indicator uses scrolling mode, so it fades out once
/// the strip is idle instead of staying visible all the time. A transparent
/// cover keeps the thumb out of hit testing: a press in the gutter cannot
/// start a drag or jump the strip, while wheel and trackpad scrolling still
/// pass through to the strip underneath.
fn tab_overflow_indicator(scroll: &ScrollHandle, colors: Palette) -> impl IntoElement + use<> {
    let handle = scroll.clone();
    div()
        .id("editor-tab-scrollbar")
        .debug_selector(|| "editor-tab-scrollbar".into())
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        .h(px(5.))
        .child(
            Scrollbar::horizontal(&handle)
                .viewport_from_layout()
                .mode(ScrollbarMode::Scrolling)
                .styles(|styles| {
                    styles
                        .track(|track| {
                            track
                                .width(px(5.))
                                .bg(transparent_black())
                                .border_color(transparent_black())
                        })
                        .thumb(|thumb| {
                            thumb
                                .width(px(3.))
                                .inset(px(1.))
                                .min_length(px(28.))
                                .radius(px(4.))
                                .bg(colors.muted.opacity(0.14))
                        })
                }),
        )
        .child(
            div()
                .id("editor-tab-scrollbar-cover")
                .absolute()
                .inset_0()
                .block_mouse_except_scroll(),
        )
}

fn tab_close_button(
    path: &Path,
    workspace: WeakEntity<Workspace>,
    active: bool,
    colors: Palette,
    tab_group: SharedString,
) -> impl IntoElement + use<> {
    let close = path.to_owned();
    let path_text = paths::display(path);
    let label = t!("tabs.close_file", path = path_text).into_owned();
    let close_group = SharedString::from(format!("close-tab:{path_text}"));
    let slot_id = SharedString::from(format!("close-tab-slot:{path_text}"));
    let button_id = SharedString::from(format!("close-tab:{path_text}"));
    let icon_id = SharedString::from(format!("close-tab-icon:{path_text}"));
    let icon_focus_id = SharedString::from(format!("close-tab-icon-hover:{path_text}"));

    div()
        .id(slot_id)
        .debug_selector(move || format!("close-tab-slot:{path_text}"))
        .group(close_group.clone())
        .flex_shrink_0()
        .size(TAB_CLOSE_BUTTON_SIZE)
        .rounded(px(6.))
        .cursor_pointer()
        .hover(|style| style.bg(colors.danger.opacity(0.12)))
        .child(
            Button::new(button_id)
                .text()
                .size(TAB_CLOSE_BUTTON_SIZE)
                .p_0()
                .accessibility_label(label.clone())
                .tooltip(label)
                .tooltip_placement(Placement::Bottom)
                .tooltip_restart_delay()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    _ = workspace.update(cx, |this, cx| {
                        this.close_tabs(vec![close.clone()], window, cx)
                    });
                })
                .child(
                    div()
                        .id(icon_id)
                        .text_color(if active { colors.ink } else { colors.muted })
                        .when(!active, |this| {
                            this.group_hover(tab_group, |style| style.text_color(colors.ink))
                        })
                        .child(
                            div()
                                .id(icon_focus_id)
                                .group_hover(close_group, |style| style.text_color(colors.danger))
                                .child(Icon::new(IconName::X).size(TAB_CLOSE_ICON_SIZE)),
                        ),
                ),
        )
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use std::{fs, path::PathBuf, process::Command, sync::Arc, time::Duration};

    use gpui::{
        Modifiers, MouseButton, ScrollDelta, ScrollEvent, TestAppContext, TestDispatcher,
        VisualTestContext, point, px, size,
    };
    use gpui_component::{ActiveTheme as _, Root, ThemeMode};

    use super::*;
    use crate::{
        config::ConfigFile,
        repository::{Repository, Store},
        session::{WorkspaceView, WorktreeSession},
    };

    struct TabStripProbe {
        scroll: ScrollHandle,
    }

    impl Render for TabStripProbe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let colors = Palette::for_mode(ThemeMode::Light);
            div().w(px(320.)).h(px(36.)).child(
                div()
                    .relative()
                    .w_full()
                    .h_full()
                    .flex()
                    .items_center()
                    .child(
                        h_flex()
                            .id("probe-tab-strip")
                            .w_full()
                            .h(px(26.))
                            .overflow_x_scroll()
                            .lock_scroll_axis()
                            .track_scroll(&self.scroll)
                            .child(
                                h_flex()
                                    .id("probe-tab-text")
                                    .debug_selector(|| "probe-tab-text".into())
                                    .w(px(900.))
                                    .h_full()
                                    .flex_shrink_0(),
                            ),
                    )
                    .child(ScrollableMask::vertical_wheel(&self.scroll))
                    .child(tab_overflow_indicator(&self.scroll, colors)),
            )
        }
    }

    fn draw(visual: &mut VisualTestContext) {
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        visual.run_until_parked();
    }

    fn advance(visual: &mut VisualTestContext) {
        visual.executor().advance_clock(Duration::from_millis(16));
        draw(visual);
    }

    #[::core::prelude::v1::test]
    fn workspace_tab_drag_reorders_on_drop_and_scrolls_at_the_edge() -> anyhow::Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        anyhow::ensure!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        let paths = (0..10)
            .map(|index| PathBuf::from(format!("tab-{index}.txt")))
            .collect::<Vec<_>>();
        let mut session = WorktreeSession {
            view: Some(WorkspaceView::Editor),
            ..Default::default()
        };
        for (index, path) in paths.iter().enumerate() {
            fs::write(root.join(path), "file\n")?;
            session.tabs.open(path.clone(), index == 1);
        }
        session.tabs.open(paths[0].clone(), false);
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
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
        visual.simulate_resize(size(px(900.), px(520.)));
        let repo = Repository::open(&root)?;
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.apply_repository(repo, session, None, None, window, cx)
            });
        });
        for _ in 0..100 {
            advance(visual);
            if visual.read(|cx| workspace.read(cx).active_file().is_some()) {
                break;
            }
        }
        let begin_drag = |visual: &mut VisualTestContext| {
            let start = visual
                .debug_bounds("select-tab:tab-1.txt")
                .unwrap()
                .center();
            visual.simulate_mouse_move(start, None, Modifiers::none());
            visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
            draw(visual);
            visual.simulate_mouse_move(
                start + point(px(20.), px(0.)),
                MouseButton::Left,
                Modifiers::none(),
            );
            draw(visual);
            assert!(visual.read(App::has_active_drag));
        };
        let first = visual.debug_bounds("select-tab:tab-0.txt").unwrap();
        let destination = point(first.left() + px(10.), first.center().y);
        begin_drag(visual);
        visual.simulate_mouse_move(destination, MouseButton::Left, Modifiers::none());
        draw(visual);
        visual.update(|window, cx| {
            let accent = Palette::for_mode(cx.theme().mode).accent;
            assert!(window.painted_quads().iter().any(|quad| {
                quad.bounds.size.width == px(2.).scale(window.scale_factor())
                    && quad.background.as_solid() == Some(accent)
                    && quad.bounds.origin.y < destination.y.scale(window.scale_factor())
            }));
            assert_eq!(workspace.read(cx).tabs.paths(), paths);
        });
        visual.simulate_mouse_up(destination, MouseButton::Left, Modifiers::none());
        draw(visual);
        visual.read(|cx| assert_eq!(workspace.read(cx).tabs.paths()[0], paths[1]));

        begin_drag(visual);
        let scroll = visual.read(|cx| workspace.read(cx).tab_bar.tab_scroll.clone());
        let strip = scroll.bounds();
        let destination = point(strip.right() - px(4.), strip.center().y);
        visual.simulate_mouse_move(destination, MouseButton::Left, Modifiers::none());
        for _ in 0..100 {
            advance(visual);
            if scroll.offset().x == -scroll.max_offset().x {
                break;
            }
        }
        assert!(scroll.offset().x < px(0.));
        assert_eq!(scroll.offset().x, -scroll.max_offset().x);
        visual.simulate_mouse_up(destination, MouseButton::Left, Modifiers::none());
        draw(visual);
        visual.update(|_, cx| {
            workspace.update(cx, |this, cx| {
                let mut expected = paths.clone();
                let moved = expected.remove(1);
                expected.push(moved);
                assert_eq!(this.tabs.paths(), expected);
                assert_eq!(this.tabs.active(), Some(paths[1].as_path()));
                assert!(this.tabs.is_preview(&paths[1]));
                this.capture_session(cx);
                assert_eq!(this.session.tabs.paths(), expected);
            });
        });
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn choosing_an_open_local_file_reveals_its_overflowed_tab() -> anyhow::Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        anyhow::ensure!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        let target = PathBuf::from("editor-interactions.ts");
        fs::write(
            root.join(&target),
            include_str!("../../tests/fixtures/editor-interactions.ts"),
        )?;
        let mut session = WorktreeSession {
            view: Some(WorkspaceView::Editor),
            ..Default::default()
        };
        for index in 1..=20 {
            let path = PathBuf::from(format!("buffer-{index:02}.ts"));
            fs::write(root.join(&path), "// overflow fixture\n")?;
            session.tabs.open(path, false);
        }
        session.tabs.open(target.clone(), false);
        session.tabs.open("buffer-01.ts".into(), false);
        let repo = Repository::open(&root)?;
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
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
        visual.simulate_resize(size(px(960.), px(520.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.apply_repository(repo, session, None, None, window, cx);
            });
        });
        for _ in 0..100 {
            advance(visual);
            if visual.update(|_, cx| workspace.read(cx).active_file().is_some()) {
                break;
            }
        }
        draw(visual);
        let trigger = visual
            .debug_bounds("open-files-trigger")
            .expect("overflow shows the open files trigger");
        assert_eq!(trigger.size, size(px(22.), px(22.)));
        let scroll = visual.update(|_, cx| workspace.read(cx).tab_bar.tab_scroll.clone());
        let viewport = scroll.bounds();
        let select = visual
            .debug_bounds("select-tab:editor-interactions.ts")
            .expect("the target tab is laid out");
        assert!(select.left() >= viewport.right());

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.choose_local_file(window, cx));
        });
        assert!(visual.did_prompt_for_paths());
        visual.simulate_path_prompt_response(|_| Some(vec![root.join(&target)]));
        for _ in 0..100 {
            advance(visual);
            if visual.update(|_, cx| workspace.read(cx).files.contains_key(&target)) {
                break;
            }
        }
        draw(visual);
        visual.update(|_, cx| {
            let view = workspace.read(cx);
            assert!(view.files.contains_key(&target));
            assert_eq!(view.tabs.active(), Some(target.as_path()));
            assert_eq!(view.tabs.paths().len(), 21);
        });
        let viewport = scroll.bounds();
        let select = visual
            .debug_bounds("select-tab:editor-interactions.ts")
            .expect("the active tab is laid out");
        let close = visual
            .debug_bounds("close-tab-slot:editor-interactions.ts")
            .expect("the active tab has a close button");
        assert!(select.left() >= viewport.left());
        assert!(close.right() <= viewport.right());

        scroll.set_offset(point(px(0.), px(0.)));
        draw(visual);
        assert!(
            visual
                .debug_bounds("select-tab:editor-interactions.ts")
                .unwrap()
                .left()
                >= scroll.bounds().right()
        );
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_chosen_local_file(root.join(&target), window, cx);
            });
        });
        draw(visual);
        assert!(
            visual
                .debug_bounds("close-tab-slot:editor-interactions.ts")
                .unwrap()
                .right()
                <= scroll.bounds().right()
        );
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn overflow_indicator_below_tabs_is_read_only_but_keeps_wheel_scrolling() -> anyhow::Result<()>
    {
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(cfg!(target_os = "linux")),
        );
        cx.update(gpui_component::init);
        let scroll = ScrollHandle::new();
        let handle = scroll.clone();
        let (_, mut visual) = cx.add_window_view(|window, cx| {
            Root::new(cx.new(|_| TabStripProbe { scroll: handle }), window, cx)
        });
        visual.simulate_resize(size(px(320.), px(80.)));
        draw(&mut visual);
        draw(&mut visual);

        let tabs = visual
            .debug_bounds("probe-tab-text")
            .expect("the tab strip lays out its tabs");
        let indicator = visual
            .debug_bounds("editor-tab-scrollbar")
            .expect("overflow renders the indicator");
        assert!(
            indicator.top() >= tabs.bottom(),
            "the indicator must sit below the tab text: {indicator:?} vs {tabs:?}"
        );
        assert_eq!(indicator.size.height, px(5.));
        assert!(scroll.max_offset().x > px(0.));

        // A press in the gutter must not jump or drag the strip.
        let before = scroll.offset();
        let center = indicator.center();
        visual.simulate_mouse_down(center, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(
            center + point(px(-80.), px(0.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.simulate_mouse_up(
            center + point(px(-80.), px(0.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        draw(&mut visual);
        assert_eq!(scroll.offset(), before);

        // The wheel still reaches the strip through the read-only cover.
        visual.simulate_event(ScrollEvent {
            position: center,
            delta: ScrollDelta::Lines(point(0., -3.)),
            ..Default::default()
        });
        for _ in 0..20 {
            advance(&mut visual);
        }
        assert!(scroll.offset().x < before.x);
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn close_hover_uses_the_web_danger_tint() -> anyhow::Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir(&root)?;
        fs::write(root.join("alpha.rs"), "fn main() {}\n")?;
        fs::write(root.join("beta.rs"), "fn main() {}\n")?;
        let git = |args: &[&str]| -> anyhow::Result<()> {
            let out = Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(args)
                .output()?;
            anyhow::ensure!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            Ok(())
        };
        git(&["init", "-q"])?;
        git(&["add", "."])?;
        git(&[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@e",
            "commit",
            "-qm",
            "init",
        ])?;

        let repo = Repository::open(&root)?;
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(cfg!(target_os = "linux")),
        );
        cx.update(gpui_component::init);
        let mut workspace = None;
        let (_, mut visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1000.), px(420.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.apply_repository(repo, Default::default(), None, None, window, cx);
            });
        });
        visual.run_until_parked();
        draw(&mut visual);
        for (index, name) in ["alpha.rs", "beta.rs"].into_iter().enumerate() {
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.open_file(PathBuf::from(name), false, window, cx);
                    this.open_file(PathBuf::from(name), true, window, cx);
                });
            });
            for _ in 0..100 {
                visual.run_until_parked();
                draw(&mut visual);
                if visual.update(|_, cx| workspace.read(cx).tabs.paths().len()) > index {
                    break;
                }
            }
        }
        draw(&mut visual);

        let slot = visual
            .debug_bounds("close-tab-slot:alpha.rs")
            .expect("the inactive tab lays out its close control");

        visual.simulate_mouse_move(slot.center(), None, Modifiers::default());
        draw(&mut visual);

        let danger = Palette::for_mode(ThemeMode::Light).danger.opacity(0.12);
        let expected: gpui::Background = danger.into();
        let painted = visual.update(|window, _| {
            window
                .painted_quads()
                .iter()
                .any(|quad| quad.background == expected)
        });
        assert!(
            painted,
            "hovering a close control must paint the web danger tint"
        );
        Ok(())
    }

    /// Tabs switch on press so the editor follows the mouse down, not the
    /// release.
    #[::core::prelude::v1::test]
    fn tab_switches_on_mouse_down() -> anyhow::Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir(&root)?;
        fs::write(root.join("alpha.rs"), "fn main() {}\n")?;
        fs::write(root.join("beta.rs"), "fn main() {}\n")?;
        let git = |args: &[&str]| -> anyhow::Result<()> {
            let out = Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(args)
                .output()?;
            anyhow::ensure!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            Ok(())
        };
        git(&["init", "-q"])?;
        git(&["add", "."])?;
        git(&[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@e",
            "commit",
            "-qm",
            "init",
        ])?;

        let repo = Repository::open(&root)?;
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(cfg!(target_os = "linux")),
        );
        cx.update(gpui_component::init);
        let mut workspace = None;
        let (_, mut visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1000.), px(420.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.apply_repository(repo, Default::default(), None, None, window, cx);
            });
        });
        visual.run_until_parked();
        draw(&mut visual);
        for (index, name) in ["alpha.rs", "beta.rs"].into_iter().enumerate() {
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.open_file(PathBuf::from(name), false, window, cx);
                });
            });
            for _ in 0..100 {
                visual.run_until_parked();
                draw(&mut visual);
                if visual.update(|_, cx| workspace.read(cx).tabs.paths().len()) > index {
                    break;
                }
            }
        }
        draw(&mut visual);
        let active = visual.update(|_, cx| workspace.read(cx).tabs.active().map(Path::to_owned));
        assert_eq!(active, Some(PathBuf::from("beta.rs")));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let beta = Path::new("beta.rs");
                assert!(!this.tabs.is_preview(beta));
                let alpha = Path::new("alpha.rs");
                let editor = this.files[alpha].editor.clone();
                this.open_chosen_local_file(root.join(alpha), window, cx);
                this.open_chosen_local_file(root.join(alpha), window, cx);
                assert_eq!(this.active_file().unwrap().editor, editor);
                assert_eq!(this.tabs.paths().len(), 2);
                this.activate_tab(beta, window, cx);
            });
        });
        draw(&mut visual);

        let select = visual
            .debug_bounds("select-tab:alpha.rs")
            .expect("the inactive tab lays out its select area");
        visual.simulate_mouse_down(select.center(), MouseButton::Left, Modifiers::default());
        let active = visual.update(|_, cx| workspace.read(cx).tabs.active().map(Path::to_owned));
        assert_eq!(
            active,
            Some(PathBuf::from("alpha.rs")),
            "the tab must activate on press, before the button is released"
        );
        Ok(())
    }

    /// The ellipsis menu, not an icon of its own, carries the save entry that
    /// used to sit next to it.
    #[::core::prelude::v1::test]
    fn tab_bar_actions_menu_shows_bound_keys_and_saves_the_open_draft() -> anyhow::Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir(&root)?;
        let file = root.join("alpha.rs");
        fs::write(&file, "fn main() {}\n")?;
        let git = |args: &[&str]| -> anyhow::Result<()> {
            let out = Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(args)
                .output()?;
            anyhow::ensure!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            Ok(())
        };
        git(&["init", "-q"])?;
        git(&["add", "."])?;
        git(&[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@e",
            "commit",
            "-qm",
            "init",
        ])?;

        let repo = Repository::open(&root)?;
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let path = fixture.path().join("config.toml");
        fs::write(
            &path,
            r#"
[keyboard.shortcuts]
"file.save" = ["f9", "f6"]
"terminal.toggle" = ["f10"]
"editor.find" = ["f7"]
"#,
        )?;
        let config = ConfigFile::load(Some(path));
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(cfg!(target_os = "linux")),
        );
        cx.update(gpui_component::init);
        let mut workspace = None;
        let (_, mut visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1000.), px(420.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.apply_repository(repo, Default::default(), None, None, window, cx);
            });
        });
        visual.run_until_parked();
        draw(&mut visual);
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_file(PathBuf::from("alpha.rs"), false, window, cx);
            });
        });
        for _ in 0..100 {
            visual.run_until_parked();
            draw(&mut visual);
            if visual.update(|_, cx| workspace.read(cx).active_file().is_some()) {
                break;
            }
        }
        let trigger = visual
            .debug_bounds("workspace-actions-trigger")
            .expect("the tab bar lays out the actions trigger");

        // The first entry saves the open draft.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let file = this.active_file().expect("open file");
                file.editor
                    .clone()
                    .update(cx, |editor, cx| editor.select_all(window, cx));
            });
        });
        visual.simulate_input("rewritten\n");
        // The editor's search binding is resolved even if the file tree had focus.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.focus_tree(PathBuf::new(), window, cx));
        });
        draw(&mut visual);
        visual.simulate_click(trigger.center(), Default::default());
        draw(&mut visual);
        let keys = ["kbd:f9", "kbd:f7", "kbd:f10"].map(|id| {
            visual
                .debug_bounds(id)
                .expect("menu shows the active shortcut")
        });
        assert!(visual.debug_bounds("kbd:f6").is_none());
        assert!(keys[0].top() < keys[1].top() && keys[1].top() < keys[2].top());
        visual.simulate_keystrokes("down enter");
        for _ in 0..100 {
            visual.run_until_parked();
            draw(&mut visual);
            if fs::read_to_string(&file)? == "rewritten\n" {
                break;
            }
        }
        assert_eq!(
            fs::read_to_string(&file)?,
            "rewritten\n",
            "the menu's Save entry must write the draft"
        );
        Ok(())
    }

    #[::core::prelude::v1::test]
    fn tab_context_menu_includes_file_manager_item_for_local_tabs() -> anyhow::Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir(&root)?;
        let file = root.join("alpha.rs");
        fs::write(&file, "fn main() {}\n")?;
        let outside = fixture.path().join("outside.txt");
        fs::write(&outside, "outside\n")?;
        let git = |args: &[&str]| -> anyhow::Result<()> {
            let out = Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(args)
                .output()?;
            anyhow::ensure!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            Ok(())
        };
        git(&["init", "-q"])?;
        git(&["add", "."])?;
        git(&[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@e",
            "commit",
            "-qm",
            "init",
        ])?;

        let canonical_file = file.canonicalize()?;
        let repo = Repository::open(&root)?;
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(cfg!(target_os = "linux")),
        );
        cx.update(gpui_component::init);
        let mut workspace = None;
        let (_, mut visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1000.), px(420.)));
        visual.update(|window, cx| {
            window.activate_window();
            workspace.update(cx, |this, cx| {
                this.apply_repository(repo, Default::default(), None, None, window, cx);
                this.open_file(PathBuf::from("alpha.rs"), false, window, cx);
            });
        });
        for _ in 0..100 {
            visual.run_until_parked();
            draw(&mut visual);
            if visual.update(|_, cx| workspace.read(cx).active_file().is_some()) {
                break;
            }
        }

        visual.update(|_, cx| {
            let this = workspace.read(cx);
            let expected_label = this.system_files.manager_label(false);
            let expected_disabled = !this.system_files.can_reveal();

            match this.tab_reveal_menu_item(Path::new("alpha.rs")) {
                Some(PopupMenuItem::Item {
                    label, disabled, ..
                }) => {
                    assert_eq!(label, expected_label);
                    assert_eq!(disabled, expected_disabled);
                }
                other => panic!(
                    "expected file manager menu item for repo tab, got {}",
                    other.is_some()
                ),
            }

            assert!(
                this.tab_reveal_menu_item(&super::super::untitled::next_untitled_path())
                    .is_none()
            );

            match this.tab_reveal_menu_item(Path::new("missing.rs")) {
                Some(PopupMenuItem::Item { disabled, .. }) => assert!(disabled),
                other => panic!(
                    "expected disabled item for missing repo tab, got {}",
                    other.is_some()
                ),
            }

            match this.tab_reveal_menu_item(&outside) {
                Some(PopupMenuItem::Item {
                    label, disabled, ..
                }) => {
                    assert_eq!(label, expected_label);
                    assert_eq!(disabled, expected_disabled);
                }
                other => panic!(
                    "expected file manager menu item for external tab, got {}",
                    other.is_some()
                ),
            }
        });

        fs::remove_file(&outside)?;
        visual.update(
            |_, cx| match workspace.read(cx).tab_reveal_menu_item(&outside) {
                Some(PopupMenuItem::Item { disabled, .. }) => assert!(disabled),
                other => panic!(
                    "expected disabled item after external file removal, got {}",
                    other.is_some()
                ),
            },
        );

        let tab = visual
            .debug_bounds("select-tab:alpha.rs")
            .expect("the open tab renders in the tab bar")
            .center();
        visual.simulate_mouse_down(tab, MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(tab, MouseButton::Right, Modifiers::default());
        draw(&mut visual);
        visual.simulate_keystrokes("up enter");
        draw(&mut visual);
        assert_eq!(
            visual
                .read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some(paths::display(&canonical_file).as_str()),
        );

        visual.simulate_mouse_down(tab, MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(tab, MouseButton::Right, Modifiers::default());
        draw(&mut visual);
        visual.simulate_keystrokes("up up enter");
        draw(&mut visual);
        assert_eq!(
            visual
                .read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some("alpha.rs"),
        );

        if visual.update(|_, cx| !workspace.read(cx).system_files.can_reveal()) {
            visual.simulate_mouse_down(tab, MouseButton::Right, Modifiers::default());
            visual.simulate_mouse_up(tab, MouseButton::Right, Modifiers::default());
            draw(&mut visual);
            visual.simulate_keystrokes("up up up enter");
            draw(&mut visual);
            visual.update(|window, cx| {
                let this = workspace.read(cx);
                assert!(this.tree.tree_focus.is_focused(window));
                assert_eq!(this.tree.tree_keyboard_path, Path::new("alpha.rs"));
            });
        }
        Ok(())
    }

    fn with_preview_tab_workspace(
        files: &[(&str, &str)],
        run: impl FnOnce(
            &tempfile::TempDir,
            &Entity<Workspace>,
            &mut VisualTestContext,
        ) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir(&root)?;
        for (rel, contents) in files {
            let full = root.join(rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(full, contents)?;
        }
        let git = |args: &[&str]| -> anyhow::Result<()> {
            let out = Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(args)
                .output()?;
            anyhow::ensure!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            Ok(())
        };
        git(&["init", "-q"])?;
        git(&["add", "."])?;
        git(&[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@e",
            "commit",
            "-qm",
            "init",
        ])?;

        let repo = Repository::open(&root)?;
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(cfg!(target_os = "linux")),
        );
        cx.update(gpui_component::init);
        let mut workspace = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1000.), px(420.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.apply_repository(repo, Default::default(), None, None, window, cx);
            });
        });
        visual.run_until_parked();
        draw(visual);
        run(&fixture, &workspace, visual)
    }

    fn wait_for_loaded_file(
        visual: &mut VisualTestContext,
        workspace: &Entity<Workspace>,
        path: &Path,
    ) {
        for _ in 0..100 {
            visual.run_until_parked();
            draw(visual);
            if visual.update(|_, cx| workspace.read(cx).files.contains_key(path)) {
                return;
            }
        }
        panic!("timed out waiting for {} to load", path.display());
    }

    #[::core::prelude::v1::test]
    fn agent_repo_links_open_as_preview_tabs_and_reuse_preview_slot() -> anyhow::Result<()> {
        with_preview_tab_workspace(
            &[
                ("alpha.rs", "fn alpha() {}\n"),
                ("beta.rs", "fn beta() {}\n"),
            ],
            |_, workspace, visual| {
                let alpha = PathBuf::from("alpha.rs");
                let beta = PathBuf::from("beta.rs");

                visual.update(|window, cx| {
                    workspace.update(cx, |this, cx| {
                        this.open_agent_repo_path("alpha.rs", Some(1), window, cx);
                    });
                });
                wait_for_loaded_file(visual, workspace, &alpha);
                visual.update(|_, cx| {
                    let view = workspace.read(cx);
                    assert_eq!(view.tabs.paths(), std::slice::from_ref(&alpha));
                    assert_eq!(view.tabs.active(), Some(alpha.as_path()));
                    assert!(view.tabs.is_preview(&alpha));
                });

                visual.update(|window, cx| {
                    workspace.update(cx, |this, cx| {
                        this.open_agent_repo_path("beta.rs", Some(1), window, cx);
                    });
                });
                wait_for_loaded_file(visual, workspace, &beta);
                visual.update(|_, cx| {
                    let view = workspace.read(cx);
                    assert_eq!(view.tabs.paths(), std::slice::from_ref(&beta));
                    assert_eq!(view.tabs.active(), Some(beta.as_path()));
                    assert!(view.tabs.is_preview(&beta));
                    assert!(!view.files.contains_key(&alpha));
                });
                Ok(())
            },
        )
    }

    #[::core::prelude::v1::test]
    fn external_absolute_files_in_repo_open_as_preview_tabs_and_reuse_preview_slot()
    -> anyhow::Result<()> {
        with_preview_tab_workspace(
            &[("repo.rs", "fn repo() {}\n")],
            |fixture, workspace, visual| {
                let outside_a = fixture.path().join("outside-a.rs");
                let outside_b = fixture.path().join("outside-b.rs");
                fs::write(&outside_a, "fn outside_a() {}\n")?;
                fs::write(&outside_b, "fn outside_b() {}\n")?;

                visual.update(|window, cx| {
                    workspace.update(cx, |this, cx| {
                        this.open_file(outside_a.clone(), true, window, cx);
                    });
                });
                wait_for_loaded_file(visual, workspace, &outside_a);
                visual.update(|_, cx| {
                    let view = workspace.read(cx);
                    assert_eq!(view.tabs.paths(), std::slice::from_ref(&outside_a));
                    assert_eq!(view.tabs.active(), Some(outside_a.as_path()));
                    assert!(view.tabs.is_preview(&outside_a));
                });

                visual.update(|window, cx| {
                    workspace.update(cx, |this, cx| {
                        this.open_file(outside_b.clone(), true, window, cx);
                    });
                });
                wait_for_loaded_file(visual, workspace, &outside_b);
                visual.update(|_, cx| {
                    let view = workspace.read(cx);
                    assert_eq!(view.tabs.paths(), std::slice::from_ref(&outside_b));
                    assert_eq!(view.tabs.active(), Some(outside_b.as_path()));
                    assert!(view.tabs.is_preview(&outside_b));
                    assert!(!view.files.contains_key(&outside_a));
                });
                Ok(())
            },
        )
    }

    #[::core::prelude::v1::test]
    fn file_open_locate_opens_as_preview_and_replaces_existing_preview() -> anyhow::Result<()> {
        with_preview_tab_workspace(
            &[
                ("alpha.rs", "fn alpha() {}\n"),
                ("beta.rs", "fn beta() {}\n"),
            ],
            |_, workspace, visual| {
                let alpha = PathBuf::from("alpha.rs");
                let beta = PathBuf::from("beta.rs");

                visual.update(|window, cx| {
                    workspace.update(cx, |this, cx| {
                        this.open_file(alpha.clone(), true, window, cx);
                    });
                });
                wait_for_loaded_file(visual, workspace, &alpha);
                visual.update(|_, cx| {
                    let view = workspace.read(cx);
                    assert!(view.tabs.is_preview(&alpha));
                });

                visual.update(|window, cx| {
                    workspace.update(cx, |this, cx| {
                        this.request_file(
                            beta.clone(),
                            crate::workspace::file_open::FileOpen::Locate {
                                position: None,
                                paged_line: None,
                                from: None,
                            },
                            window,
                            cx,
                        );
                    });
                });
                wait_for_loaded_file(visual, workspace, &beta);
                visual.update(|_, cx| {
                    let view = workspace.read(cx);
                    assert_eq!(view.tabs.paths(), std::slice::from_ref(&beta));
                    assert_eq!(view.tabs.active(), Some(beta.as_path()));
                    assert!(view.tabs.is_preview(&beta));
                    assert!(!view.files.contains_key(&alpha));
                });
                Ok(())
            },
        )
    }
}

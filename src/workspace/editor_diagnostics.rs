use std::rc::Rc;

use gpui::{prelude::FluentBuilder as _, *};
use gpui_base::input::{DiagnosticEntry, DiagnosticSeverity, RopeExt as _};
use gpui_component::{
    Placement, WindowExt as _, h_flex,
    popover::Popover,
    scroll::popup_scrollbar,
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit_assets::IconName;
use rust_i18n::t;

use super::{
    EditorState, OpenFile, Palette, Workspace, file_name, flash_editor_range, icon,
    reveal_editor_range, status_button,
};

actions!(workspace, [NextDiagnostic, PreviousDiagnostic]);

const ROW_HEIGHT: Pixels = px(28.);
const LIST_WIDTH: Pixels = px(428.);
const LIST_HEIGHT: Pixels = px(252.);

pub(super) struct EditorDiagnostics {
    open_for: Option<EntityId>,
    selected: usize,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
}

impl EditorDiagnostics {
    pub(super) fn new(cx: &App) -> Self {
        Self {
            open_for: None,
            selected: 0,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
        }
    }
}

fn severity_index(severity: DiagnosticSeverity) -> usize {
    match severity {
        DiagnosticSeverity::Error => 0,
        DiagnosticSeverity::Warning => 1,
        DiagnosticSeverity::Info | DiagnosticSeverity::Hint => 2,
    }
}

fn severity_icon(index: usize, colors: Palette) -> gpui_component::Icon {
    let (name, color) = [
        (IconName::CircleX, colors.danger),
        (IconName::TriangleAlert, colors.warning),
        (IconName::Info, colors.accent),
    ][index];
    icon(name, color, 13.)
}

fn ordered_diagnostics(editor: &EditorState) -> Vec<DiagnosticEntry> {
    let mut entries: Vec<_> = editor
        .diagnostics()
        .into_iter()
        .flat_map(|set| set.iter().cloned())
        .collect();
    entries.sort_by_key(|entry| (entry.range.start, severity_index(entry.severity)));
    entries
}

fn adjacent_key(entry: &DiagnosticEntry, caret: usize, forward: bool) -> (bool, usize, usize) {
    let start = entry.range.start;
    let severity = severity_index(entry.severity);
    // Entries on the far side of the caret are used only when the search wraps.
    if forward {
        (start <= caret, start, severity)
    } else {
        (start >= caret, usize::MAX - start, severity)
    }
}

impl Workspace {
    pub(super) fn next_diagnostic(
        &mut self,
        _: &NextDiagnostic,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_diagnostic(true, window, cx);
    }

    pub(super) fn previous_diagnostic(
        &mut self,
        _: &PreviousDiagnostic,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_diagnostic(false, window, cx);
    }

    pub(super) fn sync_diagnostic_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor_diagnostics.open_for.is_some()
            && self.editor_diagnostics.open_for != self.visible_editor
        {
            self.editor_diagnostics.open_for = None;
            if self.editor_diagnostics.focus.is_focused(window) {
                self.focus_workspace_content(None, window, cx);
            }
        }
    }

    pub(super) fn open_diagnostic_list(&mut self, source: EntityId, cx: &mut Context<Self>) {
        let Some(file) = self.active_file().filter(|file| {
            file.editor.entity_id() == source && self.visible_editor == Some(source)
        }) else {
            return;
        };
        let editor = file.editor.clone();
        let state = editor.read(cx);
        let caret = state.cursor();
        let position = state.cursor_position();
        let index = ordered_diagnostics(state)
            .iter()
            .enumerate()
            .min_by_key(|(_, entry)| {
                let start = entry.diagnostic.range.start;
                (
                    !entry.range.contains(&caret),
                    start.line.abs_diff(position.line),
                    start.character.abs_diff(position.character),
                )
            })
            .map_or(0, |(index, _)| index);
        self.editor_diagnostics.open_for = Some(source);
        self.select_diagnostic_row(index, cx);
        editor.update(cx, |editor, cx| editor.dismiss_lsp_overlays(cx));
    }

    fn step_diagnostic(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self
            .active_file()
            .filter(|file| Some(file.editor.entity_id()) == self.visible_editor)
        else {
            return;
        };
        let editor = file.editor.read(cx);
        let Some(set) = editor.diagnostics() else {
            return;
        };
        let caret = editor.cursor();
        let entry = set
            .iter()
            .min_by_key(|entry| adjacent_key(entry, caret, forward));
        if let Some(entry) = entry.cloned() {
            self.reveal_diagnostic(file.editor.entity_id(), &entry, window, cx);
        }
    }

    fn reveal_diagnostic(
        &self,
        source: EntityId,
        entry: &DiagnosticEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.locator.open
            || self.repository_overlay_open()
            || window.has_active_dialog(cx)
            || window.has_active_prompt()
        {
            return false;
        }
        let Some(file) = self.active_file().filter(|file| {
            file.editor.entity_id() == source && self.visible_editor == Some(source)
        }) else {
            return false;
        };
        let editor = file.editor.clone();
        let state = editor.read(cx);
        if state.is_composing()
            || !state
                .diagnostics()
                .is_some_and(|set| set.iter().any(|current| current == entry))
        {
            return false;
        }
        let range = entry.range.clone();
        editor.update(cx, |editor, cx| {
            editor.dismiss_lsp_overlays(cx);
            editor.unfold_at(editor.text().offset_to_position(range.end), cx);
            reveal_editor_range(editor, range.start..range.start, None, true, None, cx);
            if !range.is_empty() {
                flash_editor_range(editor, range, cx);
            }
        });
        true
    }

    pub(super) fn status_diagnostics(
        &self,
        file: &OpenFile,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
    ) -> Option<impl IntoElement> {
        let source = file.editor.entity_id();
        if self.visible_editor != Some(source) {
            return None;
        }
        let mut counts = [0usize; 3];
        if let Some(set) = file.editor.read(cx).diagnostics() {
            for entry in set.iter() {
                counts[severity_index(entry.severity)] += 1;
            }
        }
        let empty = counts == [0; 3];
        let title = t!("diagnostics.title");
        let summary = if empty {
            t!("diagnostics.empty")
        } else {
            t!(
                "diagnostics.counts",
                errors = counts[0],
                warnings = counts[1],
                hints = counts[2]
            )
        };
        let indicator = h_flex()
            .gap_2()
            .when(empty, |group| group.child(summary.clone()))
            .when(!empty, |group| {
                group.children(counts.into_iter().enumerate().map(|(index, count)| {
                    h_flex()
                        .gap(px(3.))
                        .child(severity_icon(index, colors))
                        .child(count.to_string())
                }))
            });
        let trigger = status_button("status-diagnostics-trigger")
            .debug_selector(move || {
                format!(
                    "status-diagnostics-trigger:{}:{}:{}",
                    counts[0], counts[1], counts[2]
                )
            })
            .label_size(px(super::text_base_size(cx) - 0.5))
            .accessibility_label(summary.clone())
            .tooltip(summary)
            .child(indicator);
        let workspace = cx.weak_entity();
        let focus = self.editor_diagnostics.focus.clone();
        let popover = Popover::new("status-diagnostics")
            .dropdown_motion()
            .anchor(Anchor::BottomRight)
            .offset(px(6.))
            .scrollable(false)
            .p_1()
            .w(LIST_WIDTH.min((window.viewport_size().width - px(24.)).max(px(0.))))
            .track_focus(&focus)
            .open(self.editor_diagnostics.open_for == Some(source))
            .on_open_change(cx.listener(move |this, &open, _, cx| {
                if open {
                    this.open_diagnostic_list(source, cx);
                } else if this.editor_diagnostics.open_for == Some(source) {
                    this.editor_diagnostics.open_for = None;
                    cx.notify();
                }
            }))
            .trigger(trigger)
            .content(move |_, window, cx| {
                let Some(workspace) = workspace.upgrade() else {
                    return div().into_any_element();
                };
                workspace.read(cx).diagnostic_list(
                    &workspace,
                    source,
                    title.clone(),
                    colors,
                    window,
                    cx,
                )
            });
        Some(h_flex().flex_shrink_0().child(popover))
    }

    fn diagnostic_list(
        &self,
        workspace: &Entity<Self>,
        source: EntityId,
        title: impl Into<SharedString>,
        colors: Palette,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let Some(file) = self
            .active_file()
            .filter(|file| file.editor.entity_id() == source)
        else {
            return div().into_any_element();
        };
        let rows: Rc<[_]> = ordered_diagnostics(file.editor.read(cx)).into();
        let len = rows.len();
        let selected = self.editor_diagnostics.selected.min(len.saturating_sub(1));
        let secondary_text = colors.ink.blend(colors.muted.opacity(0.5));
        let key_rows = rows.clone();
        let scroll = self.editor_diagnostics.scroll.clone();
        let key_listener =
            window.listener_for(workspace, move |this, event: &KeyDownEvent, window, cx| {
                if this.editor_diagnostics.open_for != Some(source) {
                    return;
                }
                let key = &event.keystroke;
                let next = super::shortcuts::matches("editor.next_diagnostic", key, cx);
                let previous = super::shortcuts::matches("editor.previous_diagnostic", key, cx);
                let index = if next || previous {
                    let Some(file) = this.active_file() else {
                        return;
                    };
                    let caret = file.editor.read(cx).cursor();
                    key_rows
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, entry)| adjacent_key(entry, caret, next))
                        .map(|(index, _)| index)
                } else if key.modifiers != Modifiers::none() {
                    return;
                } else {
                    let current = this.editor_diagnostics.selected.min(len.saturating_sub(1));
                    match key.key.as_str() {
                        "down" | "j" if len > 0 => Some((current + 1) % len),
                        "up" | "k" if len > 0 => Some((current + len - 1) % len),
                        "enter" => {
                            this.editor_diagnostics.open_for = None;
                            cx.notify();
                            None
                        }
                        _ => return,
                    }
                };
                if let Some(index) = index
                    && this.reveal_diagnostic(source, &key_rows[index], window, cx)
                {
                    this.select_diagnostic_row(index, cx);
                }
                window.prevent_default();
                cx.stop_propagation();
            });
        let body = if rows.is_empty() {
            div()
                .px_2()
                .py_2()
                .text_color(secondary_text)
                .child(t!("diagnostics.empty"))
                .into_any_element()
        } else {
            let height = (ROW_HEIGHT * len as f32)
                .min(LIST_HEIGHT)
                .min((window.viewport_size().height - px(88.)).max(ROW_HEIGHT));
            let workspace = workspace.downgrade();
            let body = uniform_list("diagnostics-list", len, move |range, _, _| {
                range
                    .map(|index| {
                        let entry = rows[index].clone();
                        let position = entry.diagnostic.range.start;
                        let location = format!("{}:{}", position.line + 1, position.character + 1);
                        let severity = severity_index(entry.severity);
                        let label = match severity {
                            0 => t!("diagnostics.error"),
                            1 => t!("diagnostics.warning"),
                            _ => t!("diagnostics.hint"),
                        };
                        let workspace = workspace.clone();
                        let message = entry.message.lines().next().unwrap_or_default().to_owned();
                        status_button(("diagnostics-row", index))
                            .debug_selector(move || format!("diagnostics-row:{index}"))
                            .w_full()
                            .h(ROW_HEIGHT)
                            .tab_stop(false)
                            .when(index == selected, |button| button.bg(colors.hover))
                            .accessibility_label(format!("{label}, {location}, {}", entry.message))
                            .tooltip(entry.message.clone())
                            .on_click(move |_, window, cx| {
                                _ = workspace.update(cx, |this, cx| {
                                    if this.editor_diagnostics.open_for == Some(source)
                                        && this.reveal_diagnostic(source, &entry, window, cx)
                                    {
                                        this.select_diagnostic_row(index, cx);
                                    }
                                });
                            })
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .gap_2()
                                    .text_color(colors.ink)
                                    .child(severity_icon(severity, colors))
                                    .child(div().flex_1().min_w_0().truncate().child(message))
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_color(secondary_text)
                                            .child(location),
                                    ),
                            )
                    })
                    .collect::<Vec<_>>()
            })
            .h(height)
            .w_full()
            .track_scroll(&scroll);
            div()
                .relative()
                .w_full()
                .h(height)
                .child(body)
                .child(div().absolute().inset_0().child(popup_scrollbar(&scroll)))
                .into_any_element()
        };
        let shortcut_hint: SharedString = [
            super::shortcuts::display("editor.next_diagnostic", cx)
                .map(|key| t!("shortcut.next_diagnostic_hint", key = key).into_owned()),
            super::shortcuts::display("editor.previous_diagnostic", cx)
                .map(|key| t!("shortcut.previous_diagnostic_hint", key = key).into_owned()),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ")
        .into();
        v_flex()
            .id("diagnostics-list-content")
            .key_context("DiagnosticList")
            .debug_selector(|| "diagnostics-list-content".into())
            .track_focus(&self.editor_diagnostics.focus)
            .capture_key_down(key_listener)
            .text_size(px(super::text_base_size(cx)))
            .text_color(colors.ink)
            .child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(file_name(&file.path).to_owned()),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap_1()
                            .text_color(secondary_text)
                            .child(title.into())
                            .when(!shortcut_hint.is_empty(), |heading| {
                                heading.child(
                                    h_flex()
                                        .id("diagnostics-shortcut-help")
                                        .debug_selector(|| "diagnostics-shortcut-help".into())
                                        .size(px(18.))
                                        .justify_center()
                                        .role(Role::Image)
                                        .aria_label(shortcut_hint.clone())
                                        .child(icon(
                                            IconName::CircleQuestionMark,
                                            secondary_text,
                                            13.,
                                        ))
                                        .managed_tooltip_at(Placement::Top, move |window, cx| {
                                            let hint = shortcut_hint.clone();
                                            Tooltip::element(move |_, _| {
                                                div()
                                                    .debug_selector(|| {
                                                        "diagnostics-shortcut-tooltip".into()
                                                    })
                                                    .child(hint.clone())
                                            })
                                            .build(window, cx)
                                        }),
                                )
                            }),
                    ),
            )
            .child(body)
            .into_any_element()
    }

    fn select_diagnostic_row(&mut self, index: usize, cx: &mut Context<Self>) {
        self.editor_diagnostics.selected = index;
        self.editor_diagnostics
            .scroll
            .scroll_to_item(index, ScrollStrategy::Center);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf, process::Command, sync::Arc};

    use gpui_base::input::{Diagnostic, Position};
    use gpui_component::Root;

    use super::*;
    use crate::{
        config::ConfigFile,
        repository::{Location, Store},
        workspace::WorkspaceView,
    };

    #[::core::prelude::v1::test]
    fn diagnostics_status_lists_and_cycles_current_file_entries() -> anyhow::Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().canonicalize()?.join("repo");
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        let source = PathBuf::from("source.txt");
        let other = PathBuf::from("other.txt");
        fs::write(root.join(&source), "line of text\n".repeat(48))?;
        fs::write(root.join(&other), "other file\n")?;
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
        visual.simulate_resize(size(px(740.), px(450.)));

        let draw = |visual: &mut VisualTestContext| {
            visual
                .executor()
                .advance_clock(std::time::Duration::from_millis(160));
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        };
        let click = |visual: &mut VisualTestContext, selector| {
            let bounds = visual
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector} should be visible"));
            visual.simulate_click(bounds.center(), Modifiers::none());
            draw(visual);
        };
        let key = |visual: &mut VisualTestContext, key| {
            visual.simulate_keystrokes(key);
            draw(visual);
        };
        let assert_caret = |visual: &mut VisualTestContext, line, character| {
            visual.update(|window, cx| {
                let view = workspace.read(cx);
                let editor = view.active_file().unwrap().editor.read(cx);
                assert_eq!(editor.cursor_position(), Position::new(line, character));
                assert!(editor.focus_handle(cx).is_focused(window));
                assert!(view.editor_diagnostics.open_for.is_none());
            });
        };
        let assert_preview = |visual: &mut VisualTestContext, index, line, character| {
            visual.update(|window, cx| {
                let view = workspace.read(cx);
                let editor = &view.active_file().unwrap().editor;
                assert_eq!(view.editor_diagnostics.open_for, Some(editor.entity_id()));
                assert_eq!(view.editor_diagnostics.selected, index);
                assert!(view.editor_diagnostics.focus.is_focused(window));
                assert_eq!(
                    editor.read(cx).cursor_position(),
                    Position::new(line, character)
                );
            });
        };
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root,
                        file: Some(source.clone()),
                    },
                    window,
                    cx,
                );
            });
        });
        draw(visual);
        assert!(
            visual
                .debug_bounds("status-diagnostics-trigger:0:0:0")
                .is_some()
        );
        let editor = visual.update(|window, cx| {
            let editor = workspace.read(cx).active_file().unwrap().editor.clone();
            editor.update(cx, |editor, cx| {
                let set = editor.diagnostics_mut().unwrap();
                for (line, col, severity, message) in [
                    (3, 2, DiagnosticSeverity::Error, "First error"),
                    (16, 4, DiagnosticSeverity::Warning, "First warning"),
                    (16, 4, DiagnosticSeverity::Warning, "Second warning"),
                    (38, 8, DiagnosticSeverity::Hint, "Last note"),
                ] {
                    set.push(
                        Diagnostic::new(
                            Position::new(line, col)..Position::new(line, col + 2),
                            message,
                        )
                        .with_severity(severity),
                    );
                }
                editor.set_cursor_position(Position::new(0, 0), window, cx);
            });
            editor
        });
        draw(visual);
        assert!(
            visual
                .debug_bounds("status-diagnostics-trigger:1:2:1")
                .is_some()
        );
        key(visual, "f8");
        assert_caret(visual, 3, 2);
        key(visual, "shift-f8");
        assert_caret(visual, 38, 8);
        key(visual, "f8");
        key(visual, "f8");
        assert_caret(visual, 16, 4);
        assert!(visual.debug_bounds("status-diagnostics-next").is_none());
        assert!(visual.debug_bounds("status-diagnostics-prev").is_none());

        visual.update(|window, cx| {
            editor.update(cx, |editor, cx| {
                editor.set_cursor_position(Position::new(17, 1), window, cx);
            });
        });
        draw(visual);
        click(visual, "status-diagnostics-trigger:1:2:1");
        let help = visual
            .debug_bounds("diagnostics-shortcut-help")
            .expect("shortcut help in the diagnostics header");
        visual.simulate_mouse_move(help.center(), None, Modifiers::none());
        visual
            .executor()
            .advance_clock(std::time::Duration::from_secs(1));
        draw(visual);
        assert!(
            visual
                .debug_bounds("diagnostics-shortcut-tooltip")
                .is_some()
        );
        assert_preview(visual, 1, 17, 1);
        assert!(visual.debug_bounds("diagnostics-row:2").is_some());
        key(visual, "down");
        assert_preview(visual, 2, 16, 4);
        key(visual, "j");
        assert_preview(visual, 3, 38, 8);
        key(visual, "down");
        assert_preview(visual, 0, 3, 2);
        key(visual, "k");
        assert_preview(visual, 3, 38, 8);
        key(visual, "up");
        assert_preview(visual, 2, 16, 4);
        click(visual, "diagnostics-row:0");
        assert_preview(visual, 0, 3, 2);
        key(visual, "shift-f8");
        assert_preview(visual, 3, 38, 8);
        key(visual, "enter");
        assert_caret(visual, 38, 8);
        click(visual, "status-diagnostics-trigger:1:2:1");
        assert_preview(visual, 3, 38, 8);
        click(visual, "status-diagnostics-trigger:1:2:1");
        assert_caret(visual, 38, 8);
        click(visual, "status-diagnostics-trigger:1:2:1");
        key(visual, "down");
        assert_preview(visual, 0, 3, 2);
        key(visual, "escape");
        assert_caret(visual, 3, 2);

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.toggle_vim_mode(window, cx));
            editor.update(cx, |editor, cx| {
                editor.set_cursor_position(Position::new(17, 1), window, cx);
            });
        });
        draw(visual);
        key(visual, "space c");
        visual
            .executor()
            .advance_clock(std::time::Duration::from_millis(350));
        draw(visual);
        assert!(visual.debug_bounds("vim-leader-key-d").is_some());
        key(visual, "d");
        assert!(visual.debug_bounds("vim-leader-key-d").is_none());
        assert_preview(visual, 1, 17, 1);
        key(visual, "k");
        assert_preview(visual, 0, 3, 2);
        key(visual, "escape");
        assert_caret(visual, 3, 2);

        click(visual, "status-diagnostics-trigger:1:2:1");
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_file(other.clone(), false, window, cx)
            });
        });
        draw(visual);
        visual.update(|_, cx| {
            let workspace = workspace.read(cx);
            assert_eq!(workspace.tabs.active(), Some(other.as_path()));
            assert!(workspace.editor_diagnostics.open_for.is_none());
        });
        key(visual, "space c d");
        assert!(visual.debug_bounds("diagnostics-list-content").is_some());
        assert!(visual.debug_bounds("diagnostics-row:0").is_none());
        key(visual, "enter");
        assert_caret(visual, 0, 0);
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.open_file(source, false, window, cx));
        });
        draw(visual);
        click(visual, "status-diagnostics-trigger:1:2:1");
        visual.update(|_, cx| {
            editor.update(cx, |editor, cx| {
                editor.diagnostics_mut().unwrap().clear();
                cx.notify();
            })
        });
        draw(visual);
        assert!(
            visual
                .debug_bounds("status-diagnostics-trigger:0:0:0")
                .is_some()
        );
        assert!(visual.debug_bounds("diagnostics-list-content").is_some());
        assert!(visual.debug_bounds("diagnostics-row:0").is_none());
        key(visual, "enter");
        assert_caret(visual, 3, 2);
        Ok(())
    }
}

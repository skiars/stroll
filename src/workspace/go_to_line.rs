use rust_i18n::t;

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    Disableable as _, Sizable as _, StyledExt as _, WindowExt as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputEvent, InputState, Position, RopeExt as _},
    popover::Popover,
    v_flex,
};

use super::{
    GoToLine, OpenFile, Palette, STATUS_BUTTON_HEIGHT, Workspace, WorkspaceView, action_button,
    baseline_aligned, quiet_button, shortcuts, text_base_size,
};

const POPOVER_WIDTH: Pixels = px(250.);

pub(super) fn parse_go_to_line(raw: &str) -> Option<(usize, Option<usize>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let sep = if trimmed.contains(':') {
        ':'
    } else if trimmed.contains(',') {
        ','
    } else {
        let line = trimmed.parse::<usize>().ok().filter(|&n| n >= 1)?;
        return Some((line, None));
    };
    let mut parts = trimmed.split(sep);
    let line_part = parts.next()?.trim();
    let col_part = parts.next()?.trim();
    if parts.next().is_some() {
        return None;
    }
    let line = line_part.parse::<usize>().ok().filter(|&n| n >= 1)?;
    let col = if col_part.is_empty() {
        None
    } else {
        Some(col_part.parse::<usize>().ok().filter(|&n| n >= 1)?)
    };
    Some((line, col))
}

pub(super) struct GoToLinePicker {
    pub(super) open: bool,
    pub(super) invalid: bool,
    input: Option<Entity<InputState>>,
    _input_events: Option<Subscription>,
    trigger_focus: FocusHandle,
    previous_focus: Option<FocusHandle>,
}

impl GoToLinePicker {
    pub(super) fn new(cx: &mut Context<Workspace>) -> Self {
        Self {
            open: false,
            invalid: false,
            input: None,
            _input_events: None,
            trigger_focus: cx.focus_handle(),
            previous_focus: None,
        }
    }

    fn ensure_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<InputState> {
        if let Some(input) = &self.input {
            return input.clone();
        }
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("go_to_line.placeholder")));
        let subscription =
            cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                InputEvent::Change => {
                    if this.go_to_line.invalid {
                        this.go_to_line.invalid = false;
                        cx.notify();
                    }
                }
                InputEvent::PressEnter { .. } => {
                    this.confirm_go_to_line(window, cx);
                }
                _ => {}
            });
        self.input = Some(input.clone());
        self._input_events = Some(subscription);
        input
    }
}

impl Workspace {
    pub(super) fn open_go_to_line(
        &mut self,
        _: &GoToLine,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view != WorkspaceView::Editor
            || self.repository_ui.picker_open
            || self.repository_ui.opening.is_some()
            || self.tab_bar.confirming_close
            || self.locator.open
            || window.has_active_dialog(cx)
        {
            return;
        }
        if let Some((_, view)) = self.active_large_file() {
            let view = view.clone();
            view.update(cx, |view, cx| view.open_goto(window, cx));
            return;
        }
        if self.active_file().is_none() {
            return;
        }
        let open = !self.go_to_line.open;
        self.apply_go_to_line_open(open, true, true, window, cx);
    }

    pub(super) fn set_go_to_line_open(
        &mut self,
        open: bool,
        restore_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_go_to_line_open(open, restore_focus, true, window, cx);
    }

    fn apply_go_to_line_open(
        &mut self,
        open: bool,
        restore_focus: bool,
        capture_previous_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.go_to_line.open == open {
            return;
        }
        self.go_to_line.open = open;
        self.go_to_line.invalid = false;
        if open {
            self.set_language_picker_open(false, window, cx);
            self.go_to_line.previous_focus =
                capture_previous_focus.then(|| window.focused(cx)).flatten();
            let input = self.go_to_line.ensure_input(window, cx);
            input.update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.focus(window, cx);
            });
        } else if restore_focus {
            if let Some(focus) = self.go_to_line.previous_focus.take() {
                focus.focus(window, cx);
            } else {
                let focused = window.focused(cx);
                let input_focus = self
                    .go_to_line
                    .input
                    .as_ref()
                    .map(|input| input.read(cx).focus_handle(cx));
                let lost_to_trigger = focused.is_none()
                    || focused.as_ref() == Some(&self.go_to_line.trigger_focus)
                    || input_focus
                        .as_ref()
                        .is_some_and(|handle| focused.as_ref() == Some(handle));
                if lost_to_trigger {
                    self.focus_workspace_content(None, window, cx);
                }
            }
        } else {
            self.go_to_line.previous_focus = None;
        }
        cx.notify();
    }

    pub(super) fn confirm_go_to_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(raw) = self
            .go_to_line
            .input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
        else {
            return;
        };
        let Some((line, col)) = parse_go_to_line(&raw) else {
            self.go_to_line.invalid = true;
            cx.notify();
            return;
        };
        let Some(file) = self.active_file() else {
            self.set_go_to_line_open(false, false, window, cx);
            return;
        };
        let editor = file.editor.clone();
        let total_lines = editor.read(cx).text().lines_len().max(1);
        let target_line = line.min(total_lines) - 1;
        let target_col = col.map_or(0, |c| c - 1);
        let pos = Position::new(target_line as u32, target_col as u32);
        let previous = self.source_location(cx);

        self.go_to_line.open = false;
        self.go_to_line.invalid = false;
        self.go_to_line.previous_focus = None;

        editor.update(cx, |editor, cx| {
            editor.unfold_at(pos, cx);
            editor.set_cursor_position(pos, window, cx);
        });
        self.focus_workspace_content(None, window, cx);
        if let Some(previous) = previous
            && let Some(target) = self.source_location(cx)
            && !previous.same_destination(&target)
        {
            let revision = editor.read(cx).document_revision();
            self.source_caret = Some((revision, target));
            if self.repository.is_some() {
                self.record_source_navigation(Some(previous), cx);
            }
        }
        cx.notify();
    }

    pub(super) fn status_position_button(
        &self,
        file: &OpenFile,
        position: String,
        status_size: f32,
        colors: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let total_lines = file.editor.read(cx).text().lines_len().max(1);
        let workspace = cx.weak_entity();
        let debug_position = position.clone();
        let input_focus = self
            .go_to_line
            .input
            .as_ref()
            .map(|input| input.read(cx).focus_handle(cx));
        let tooltip = shortcuts::hint(t!("go_to_line.tooltip").as_ref(), "editor.go_to_line", cx);
        let trigger = quiet_button("status-file-position")
            .with_size(px(status_size + 4.))
            .h(STATUS_BUTTON_HEIGHT)
            .min_w(px(status_size * 5.5))
            .px(px(4.))
            .py_0()
            .font_normal()
            .text_color(colors.muted)
            .debug_selector(move || format!("status-file-position: {debug_position}"))
            .track_focus(&self.go_to_line.trigger_focus)
            .when(!self.go_to_line.open, |btn| btn.tooltip(tooltip))
            .child(baseline_aligned(
                cx,
                status_size,
                status_size,
                div().text_right().child(position),
            ));

        Popover::new("status-go-to-line")
            .dropdown_motion()
            .anchor(Anchor::BottomRight)
            .scrollable(false)
            .offset(px(6.))
            .p_2()
            .w(POPOVER_WIDTH)
            .open(self.go_to_line.open)
            .when_some(input_focus, |popover, handle| popover.track_focus(&handle))
            .on_open_change(cx.listener(|this, &open, window, cx| {
                this.apply_go_to_line_open(open, true, false, window, cx);
            }))
            .trigger(trigger)
            .content(move |_, _, cx| {
                let popup = cx.weak_entity();
                let (input, invalid) = workspace
                    .read_with(cx, |this, _| {
                        (this.go_to_line.input.clone(), this.go_to_line.invalid)
                    })
                    .unwrap_or((None, false));
                let ui_size = px(text_base_size(cx));
                let can_submit = input
                    .as_ref()
                    .and_then(|input| parse_go_to_line(&input.read(cx).value()))
                    .is_some();

                v_flex()
                    .debug_selector(|| "go-to-line-popover".into())
                    .w_full()
                    .gap_1p5()
                    .on_key_down({
                        let workspace = workspace.clone();
                        let popup = popup.clone();
                        move |event: &KeyDownEvent, window, cx| {
                            if event.keystroke.key.as_str() == "escape" {
                                _ = popup.update(cx, |popup, cx| popup.dismiss(window, cx));
                                _ = workspace.update(cx, |this, cx| {
                                    this.set_go_to_line_open(false, true, window, cx);
                                });
                                cx.stop_propagation();
                            }
                        }
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1p5()
                            .items_center()
                            .when_some(input, |row, input| {
                                row.child(
                                    div().flex_1().min_w_0().child(
                                        Input::new(&input)
                                            .small()
                                            .aria_label(t!("go_to_line.title")),
                                    ),
                                )
                            })
                            .child(
                                action_button("go-to-line-submit")
                                    .debug_selector(|| "go-to-line-submit".into())
                                    .small()
                                    .primary()
                                    .disabled(!can_submit)
                                    .label(t!("large_file.goto_submit"))
                                    .on_click({
                                        let workspace = workspace.clone();
                                        let popup = popup.clone();
                                        move |_, window, cx| {
                                            _ = popup
                                                .update(cx, |popup, cx| popup.dismiss(window, cx));
                                            _ = workspace.update(cx, |this, cx| {
                                                this.confirm_go_to_line(window, cx);
                                            });
                                        }
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .px(px(2.))
                            .text_size(ui_size - px(1.5))
                            .text_color(if invalid { colors.danger } else { colors.muted })
                            .child(if invalid {
                                t!("go_to_line.invalid").into_owned()
                            } else {
                                t!("go_to_line.hint", total = total_lines).into_owned()
                            }),
                    )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::ConfigFile,
        repository::{Location, Store},
    };
    use gpui::{TestAppContext, TestDispatcher};
    use gpui_component::Root;
    use std::{path::PathBuf, process::Command, sync::Arc};

    #[::core::prelude::v1::test]
    fn parse_go_to_line_handles_lines_columns_and_invalid_inputs() {
        assert_eq!(parse_go_to_line("1"), Some((1, None)));
        assert_eq!(parse_go_to_line(" 42 "), Some((42, None)));
        assert_eq!(parse_go_to_line("12:5"), Some((12, Some(5))));
        assert_eq!(parse_go_to_line("12, 5"), Some((12, Some(5))));
        assert_eq!(parse_go_to_line("12:"), Some((12, None)));
        assert_eq!(parse_go_to_line(""), None);
        assert_eq!(parse_go_to_line("0"), None);
        assert_eq!(parse_go_to_line("10:0"), None);
        assert_eq!(parse_go_to_line("abc"), None);
        assert_eq!(parse_go_to_line("1:2:3"), None);
    }

    #[::core::prelude::v1::test]
    fn go_to_line_jumps_from_shortcut_and_status_bar_with_clamping_and_escape() -> anyhow::Result<()>
    {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        std::fs::create_dir(&root)?;
        anyhow::ensure!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        let content: String = (1..=40).map(|i| format!("line_{i}_abcdef\n")).collect();
        std::fs::write(root.join("sample.rs"), &content)?;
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
                        file: Some(PathBuf::from("sample.rs")),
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

        // Open via Ctrl+G and jump to 25:6.
        visual.simulate_keystrokes("ctrl-g");
        draw(visual);
        assert!(visual.debug_bounds("go-to-line-popover").is_some());
        visual.simulate_input("25:6");
        visual.simulate_keystrokes("enter");
        draw(visual);
        visual.update(|window, cx| {
            let ws = workspace.read(cx);
            assert!(!ws.go_to_line.open);
            let file = ws.active_file().unwrap();
            assert!(file.editor.read(cx).focus_handle(cx).is_focused(window));
            let pos = file.editor.read(cx).cursor_position();
            assert_eq!((pos.line, pos.character), (24, 5));
        });

        // Click status bar Ln 25:6 -> opens popover, Escape closes and restores editor focus.
        let pos_bounds = visual
            .debug_bounds("status-file-position: Ln 25:6")
            .expect("status position button");
        visual.simulate_click(pos_bounds.center(), Modifiers::none());
        draw(visual);
        assert!(visual.debug_bounds("go-to-line-popover").is_some());
        visual.simulate_keystrokes("escape");
        draw(visual);
        visual.update(|window, cx| {
            let ws = workspace.read(cx);
            assert!(!ws.go_to_line.open);
            let file = ws.active_file().unwrap();
            assert!(file.editor.read(cx).focus_handle(cx).is_focused(window));
        });

        // Out-of-range line clamps to the final line of the file.
        visual.simulate_keystrokes("ctrl-g");
        draw(visual);
        visual.simulate_input("9999");
        visual.simulate_keystrokes("enter");
        draw(visual);
        visual.update(|_, cx| {
            let file = workspace.read(cx).active_file().unwrap();
            let editor = file.editor.read(cx);
            let last_line = editor.text().lines_len().saturating_sub(1) as u32;
            assert_eq!(editor.cursor_position().line, last_line);
        });
        Ok(())
    }
}

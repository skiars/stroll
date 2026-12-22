use rust_i18n::t;

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    Sizable as _, StyledExt as _, h_flex,
    highlighter::LanguageRegistry,
    input::{Input, InputEvent, InputState},
    popover::Popover,
    scroll::popup_scrollbar,
    v_flex,
};
use gpui_kit_assets::IconName;

use super::{
    OpenFile, Palette, STATUS_BUTTON_HEIGHT, SelectLanguage, Workspace, WorkspaceView,
    baseline_aligned, icon, quiet_button, search_field_background, text_base_size,
};
use crate::language::resources::LanguageOption;

const PICKER_WIDTH: Pixels = px(260.);
const ROW_HEIGHT: Pixels = px(28.);
const MAX_LIST_HEIGHT: Pixels = px(280.);

#[derive(Clone)]
enum PickerRow {
    Auto {
        label: SharedString,
        active: bool,
    },
    Language {
        option: LanguageOption,
        active: bool,
    },
}

fn language_search_rank(
    option: &LanguageOption,
    query: &str,
    alias_target: Option<&str>,
) -> Option<u8> {
    if query.is_empty() {
        return Some(3);
    }
    let id = option.id.to_lowercase();
    let label = option.label.to_lowercase();
    if id == query || label == query {
        return Some(0);
    }
    let aliases = || {
        option
            .aliases
            .iter()
            .map(|alias| alias.trim().to_lowercase())
    };
    if alias_target == Some(option.id.as_str()) || aliases().any(|alias| alias == query) {
        return Some(1);
    }
    (id.contains(query) || label.contains(query) || aliases().any(|alias| alias.contains(query)))
        .then_some(3)
}

pub(super) struct LanguagePicker {
    pub(super) open: bool,
    query: Option<Entity<InputState>>,
    _query_events: Option<Subscription>,
    selected_index: usize,
    scroll: UniformListScrollHandle,
    trigger_focus: FocusHandle,
    focus: FocusHandle,
    previous_focus: Option<FocusHandle>,
}

impl LanguagePicker {
    pub(super) fn new(cx: &mut Context<Workspace>) -> Self {
        Self {
            open: false,
            query: None,
            _query_events: None,
            selected_index: 0,
            scroll: UniformListScrollHandle::new(),
            trigger_focus: cx.focus_handle(),
            focus: cx.focus_handle(),
            previous_focus: None,
        }
    }

    fn ensure_query(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<InputState> {
        if let Some(query) = &self.query {
            return query.clone();
        }
        let query =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("language_picker.search")));
        let subscription =
            cx.subscribe_in(&query, window, |this, _, event, window, cx| match event {
                InputEvent::Change => {
                    this.language_picker.selected_index = 0;
                    this.language_picker
                        .scroll
                        .scroll_to_item(0, ScrollStrategy::Top);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    this.confirm_language_picker(window, cx);
                }
                _ => {}
            });
        self.query = Some(query.clone());
        self._query_events = Some(subscription);
        query
    }
}

impl Workspace {
    pub(super) fn toggle_language_picker(
        &mut self,
        _: &SelectLanguage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view != WorkspaceView::Editor || self.active_file().is_none() {
            return;
        }
        let open = !self.language_picker.open;
        self.set_language_picker_open(open, window, cx);
    }

    pub(super) fn set_language_picker_open(
        &mut self,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.language_picker.open == open {
            return;
        }
        self.language_picker.open = open;
        if open {
            self.language_picker.previous_focus = window.focused(cx);
            self.language_picker.selected_index = 0;
            let query = self.language_picker.ensure_query(window, cx);
            query.update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.focus(window, cx);
            });
            self.language_picker
                .scroll
                .scroll_to_item(0, ScrollStrategy::Top);
        } else if let Some(focus) = self.language_picker.previous_focus.take() {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    fn language_picker_rows(&self, cx: &App) -> Vec<PickerRow> {
        let Some(file) = self.active_file() else {
            return Vec::new();
        };
        let query = self
            .language_picker
            .query
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_lowercase())
            .unwrap_or_default();
        let resources = self.source_resources(&file.path);
        let detected_id = self.auto_detected_language_id(&file.path, file.editor.read(cx).text());
        let detected_label =
            self.auto_detected_language_display(&file.path, file.editor.read(cx).text());
        let mut rows = Vec::new();

        let auto_label: SharedString = t!(
            "language_picker.auto_detect",
            language = detected_label.as_ref()
        )
        .into_owned()
        .into();
        if query.is_empty()
            || auto_label.to_lowercase().contains(&query)
            || detected_id.to_lowercase().contains(&query)
        {
            rows.push((
                2,
                PickerRow::Auto {
                    label: auto_label,
                    active: file.language_override.is_none(),
                },
            ));
        }

        let alias_target = LanguageRegistry::singleton()
            .language(&query)
            .map(|grammar| grammar.name);
        for option in resources.available_languages() {
            if let Some(rank) = language_search_rank(&option, &query, alias_target.as_deref()) {
                let active = file.language_override.as_deref() == Some(option.id.as_str());
                rows.push((rank, PickerRow::Language { option, active }));
            }
        }
        rows.sort_by_key(|(rank, _)| *rank);
        rows.into_iter().map(|(_, row)| row).collect()
    }

    fn apply_language_picker_row(
        &mut self,
        row: &PickerRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.tabs.active().map(std::path::Path::to_path_buf) else {
            return;
        };
        let next = match row {
            PickerRow::Auto { .. } => None,
            PickerRow::Language { option, .. } => Some(option.id.clone()),
        };
        self.set_file_language(&path, next, window, cx);
        self.set_language_picker_open(false, window, cx);
        self.focus_workspace_content(None, window, cx);
    }

    fn confirm_language_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.language_picker_rows(cx);
        let index = self
            .language_picker
            .selected_index
            .min(rows.len().saturating_sub(1));
        if let Some(row) = rows.get(index) {
            self.apply_language_picker_row(row, window, cx);
        }
    }

    pub(super) fn status_language_button(
        &self,
        file: &OpenFile,
        status_size: f32,
        cx: &Context<Self>,
        colors: Palette,
    ) -> impl IntoElement {
        let display = self.effective_language_display(file);
        let workspace = cx.weak_entity();
        let scroll = self.language_picker.scroll.clone();
        let trigger = quiet_button("status-file-language")
            .with_size(px(status_size + 4.))
            .h(STATUS_BUTTON_HEIGHT)
            .px(px(4.))
            .py_0()
            .font_normal()
            .text_color(colors.muted)
            .debug_selector(|| "status-file-language".into())
            .track_focus(&self.language_picker.trigger_focus)
            .child(baseline_aligned(cx, status_size, status_size, display));

        Popover::new("status-language-picker")
            .dropdown_motion()
            .anchor(Anchor::BottomRight)
            .scrollable(false)
            .offset(px(6.))
            .p_2()
            .w(PICKER_WIDTH)
            .open(self.language_picker.open)
            .track_focus(&self.language_picker.focus)
            .on_open_change(cx.listener(|this, &open, window, cx| {
                this.set_language_picker_open(open, window, cx);
            }))
            .trigger(trigger)
            .content(move |_, _, cx| {
                let popup = cx.weak_entity();
                let query_input = workspace
                    .read_with(cx, |this, _| this.language_picker.query.clone())
                    .ok()
                    .flatten();
                let rows = workspace
                    .read_with(cx, |this, cx| this.language_picker_rows(cx))
                    .unwrap_or_default();
                let selected_index = workspace
                    .read_with(cx, |this, _| {
                        this.language_picker
                            .selected_index
                            .min(rows.len().saturating_sub(1))
                    })
                    .unwrap_or(0);
                let row_count = rows.len();
                let list_height = (ROW_HEIGHT * row_count as f32).min(MAX_LIST_HEIGHT);
                let ui_size = px(text_base_size(cx));

                v_flex()
                    .w_full()
                    .gap_1p5()
                    .on_key_down({
                        let workspace = workspace.clone();
                        let popup = popup.clone();
                        move |event: &KeyDownEvent, window, cx| match event.keystroke.key.as_str() {
                            "down" if row_count > 0 => {
                                _ = workspace.update(cx, |this, cx| {
                                    let next =
                                        (this.language_picker.selected_index + 1) % row_count;
                                    this.language_picker.selected_index = next;
                                    this.language_picker
                                        .scroll
                                        .scroll_to_item(next, ScrollStrategy::Center);
                                    cx.notify();
                                });
                                cx.stop_propagation();
                            }
                            "up" if row_count > 0 => {
                                _ = workspace.update(cx, |this, cx| {
                                    let next = (this.language_picker.selected_index + row_count
                                        - 1)
                                        % row_count;
                                    this.language_picker.selected_index = next;
                                    this.language_picker
                                        .scroll
                                        .scroll_to_item(next, ScrollStrategy::Center);
                                    cx.notify();
                                });
                                cx.stop_propagation();
                            }
                            "escape" => {
                                _ = popup.update(cx, |popup, cx| popup.dismiss(window, cx));
                                _ = workspace.update(cx, |this, cx| {
                                    this.set_language_picker_open(false, window, cx);
                                });
                                cx.stop_propagation();
                            }
                            _ => {}
                        }
                    })
                    .when_some(query_input, |panel, input| {
                        panel.child(
                            Input::new(&input)
                                .small()
                                .bg(search_field_background(cx))
                                .aria_label(t!("language_picker.title")),
                        )
                    })
                    .child(if row_count == 0 {
                        div()
                            .px_2()
                            .py_2()
                            .text_size(ui_size)
                            .text_color(colors.muted)
                            .child(t!("language_picker.empty"))
                            .into_any_element()
                    } else {
                        let list = uniform_list("language-picker-list", row_count, {
                            let rows = rows.clone();
                            let workspace = workspace.clone();
                            let popup = popup.clone();
                            move |range, _, _cx| {
                                range
                                    .filter_map(|index| {
                                        let row = rows.get(index)?.clone();
                                        let selected = index == selected_index;
                                        let (label, active) = match &row {
                                            PickerRow::Auto { label, active } => {
                                                (label.clone(), *active)
                                            }
                                            PickerRow::Language { option, active } => {
                                                (option.label.clone(), *active)
                                            }
                                        };
                                        let id_suffix = match &row {
                                            PickerRow::Auto { .. } => "auto".to_owned(),
                                            PickerRow::Language { option, .. } => option.id.clone(),
                                        };
                                        let workspace = workspace.clone();
                                        let popup = popup.clone();
                                        Some(
                                            h_flex()
                                                .id(SharedString::from(format!(
                                                    "language-option:{id_suffix}"
                                                )))
                                                .debug_selector(move || {
                                                    format!("language-option:{id_suffix}")
                                                })
                                                .w_full()
                                                .h(ROW_HEIGHT)
                                                .px_2()
                                                .gap_2()
                                                .rounded(px(6.))
                                                .cursor_pointer()
                                                .text_size(ui_size)
                                                .text_color(if active {
                                                    colors.accent
                                                } else {
                                                    colors.ink
                                                })
                                                .when(selected || active, |el| el.font_semibold())
                                                .when(selected, |el| el.bg(colors.selection_bg()))
                                                .when(!selected && active, |el| {
                                                    el.bg(colors.current_bg())
                                                })
                                                .when(!selected, |el| {
                                                    el.hover(|style| style.bg(colors.hover))
                                                })
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    move |_, window, cx| {
                                                        _ = popup.update(cx, |popup, cx| {
                                                            popup.dismiss(window, cx)
                                                        });
                                                        _ = workspace.update(cx, |this, cx| {
                                                            this.apply_language_picker_row(
                                                                &row, window, cx,
                                                            );
                                                        });
                                                    },
                                                )
                                                .child(div().w(px(14.)).flex_shrink_0().when(
                                                    active,
                                                    |slot| {
                                                        slot.child(icon(
                                                            IconName::Check,
                                                            colors.accent,
                                                            13.,
                                                        ))
                                                    },
                                                ))
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .truncate()
                                                        .child(label),
                                                ),
                                        )
                                    })
                                    .collect::<Vec<_>>()
                            }
                        })
                        .w_full()
                        .h(list_height)
                        .track_scroll(&scroll);
                        div()
                            .relative()
                            .w_full()
                            .h(list_height)
                            .child(list)
                            .child(div().absolute().inset_0().child(popup_scrollbar(&scroll)))
                            .into_any_element()
                    })
            })
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf, process::Command, sync::Arc};

    use anyhow::Result;
    use gpui::{
        AppContext as _, Focusable as _, Modifiers, TestAppContext, TestDispatcher,
        VisualTestContext,
    };
    use gpui_component::Root;

    use crate::{
        config::ConfigFile,
        repository::{Location, Store},
        session::EditorPreviewMode,
        workspace::{
            Workspace, WorkspaceView, app_coordinator::AppCoordinator, app_menu,
            editor_preview::PreviewKind,
        },
    };

    #[test]
    fn status_bar_language_picker_works_across_repository_standalone_and_untitled() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().canonicalize()?;
        let repo = root.join("repo");
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&repo)
                .status()?
                .success()
        );
        fs::write(repo.join("notes.txt"), "# Heading\n")?;
        let extension =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/textmate");
        fs::write(
            repo.join(".stroll.json"),
            serde_json::json!({"languageExtensionPaths": [extension]}).to_string(),
        )?;
        let scratch = root.join("scratch.txt");
        fs::write(&scratch, "# Scratch Heading\n")?;

        let store = Arc::new(Store::new(root.join("state"))?);
        let config = ConfigFile::load(Some(root.join("config.toml")));
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(|cx| {
            gpui_component::init(cx);
            AppCoordinator::init(store.clone(), config.clone(), cx);
            app_menu::init(cx);
        });

        let draw = |app: &mut TestAppContext, handle: gpui::AnyWindowHandle| {
            app.run_until_parked();
            _ = app.update_window(handle, |_, window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        };
        let workspace_entity = |app: &mut TestAppContext, handle: gpui::AnyWindowHandle| {
            app.update_window(handle, |root_view, _, cx| {
                root_view
                    .downcast::<Root>()
                    .unwrap()
                    .read(cx)
                    .view()
                    .clone()
                    .downcast::<Workspace>()
                    .unwrap()
            })
            .unwrap()
        };

        // Repository file: select Markdown with the mouse, then Auto Detect with Enter.
        let repo_handle = app.update(|cx| {
            AppCoordinator::open_repository_window(
                Some(Location {
                    root: repo.clone(),
                    file: Some(PathBuf::from("notes.txt")),
                }),
                Some(WorkspaceView::Editor),
                false,
                false,
                cx,
            )
        })?;
        draw(&mut app, repo_handle);
        let repo_ws = workspace_entity(&mut app, repo_handle);
        app.update(|cx| {
            let ws = repo_ws.read(cx);
            let file = ws.active_file().unwrap();
            assert_eq!(ws.effective_language_display(file), "Plain Text");
            assert!(!ws.is_effective_markdown(&file.path));
        });
        let mut repo_visual = VisualTestContext::from_window(repo_handle, &app);
        let click = |visual: &mut VisualTestContext, selector| {
            let bounds = visual
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector} should render"));
            visual.simulate_click(bounds.center(), Modifiers::none());
        };
        click(&mut repo_visual, "status-file-language");
        draw(&mut app, repo_handle);
        app.update(|cx| assert!(repo_ws.read(cx).language_picker.open));
        repo_visual.simulate_input("MD");
        draw(&mut app, repo_handle);
        click(&mut repo_visual, "language-option:markdown");
        draw(&mut app, repo_handle);
        repo_visual.update(|window, cx| {
            let ws = repo_ws.read(cx);
            let file = ws.active_file().unwrap();
            assert_eq!(ws.effective_language_display(file), "markdown");
            assert!(ws.is_effective_markdown(&file.path));
            assert_eq!(ws.preview_kind_for(&file.path), Some(PreviewKind::Markdown));
            assert!(!ws.language_picker.open);
            assert!(
                file.editor.read(cx).focus_handle(cx).is_focused(window),
                "mouse selection should focus the editor"
            );
        });
        repo_visual.update(|_, cx| {
            repo_ws.update(cx, |this, cx| {
                this.set_editor_preview_mode(
                    std::path::Path::new("notes.txt"),
                    EditorPreviewMode::Full,
                );
                cx.notify();
            });
        });
        draw(&mut app, repo_handle);
        assert!(repo_visual.debug_bounds("editor-preview-full").is_some());
        click(&mut repo_visual, "status-file-language");
        draw(&mut app, repo_handle);
        repo_visual.simulate_keystrokes("enter");
        draw(&mut app, repo_handle);
        repo_visual.update(|window, cx| {
            let ws = repo_ws.read(cx);
            let file = ws.active_file().unwrap();
            assert_eq!(ws.effective_language_display(file), "Plain Text");
            assert!(!ws.is_effective_markdown(&file.path));
            assert!(!ws.language_picker.open);
            assert!(
                file.editor.read(cx).focus_handle(cx).is_focused(window),
                "keyboard selection should focus the editor"
            );
        });
        repo_visual.simulate_input("Typed after selection");
        app.update(|cx| {
            let file = repo_ws.read(cx).active_file().unwrap();
            assert!(
                file.editor
                    .read(cx)
                    .text()
                    .to_string()
                    .contains("Typed after selection")
            );
        });
        click(&mut repo_visual, "status-file-language");
        draw(&mut app, repo_handle);
        repo_visual.simulate_input("SECONDARY ALIAS");
        draw(&mut app, repo_handle);
        repo_visual.simulate_keystrokes("enter");
        draw(&mut app, repo_handle);
        app.update(|cx| {
            let ws = repo_ws.read(cx);
            let file = ws.active_file().unwrap();
            assert_eq!(file.language_override.as_deref(), Some("example"));
            assert_eq!(ws.effective_language_display(file), "Example Language");
        });

        // 2. Shared standalone file & 3. Untitled file
        let standalone_handles = app.update(|cx| {
            AppCoordinator::open_local_files(
                vec![scratch.clone()],
                None,
                true,
                Some(WorkspaceView::Editor),
                None,
                false,
                cx,
            )
        })?;
        let standalone_handle = standalone_handles[0];
        let untitled_handle = app.update(|cx| AppCoordinator::open_new_file(false, cx))?;
        assert_eq!(standalone_handle, untitled_handle);
        draw(&mut app, standalone_handle);
        let standalone_ws = workspace_entity(&mut app, standalone_handle);
        let untitled_path =
            app.update(|cx| standalone_ws.read(cx).tabs.active().unwrap().to_path_buf());

        for path in [scratch, untitled_path] {
            app.update_window(standalone_handle, |_, window, cx| {
                standalone_ws.update(cx, |this, cx| {
                    this.activate_tab(&path, window, cx);
                    this.set_file_language(&path, Some("markdown".into()), window, cx);
                    let file = this.files.get(&path).unwrap();
                    assert_eq!(this.effective_language_display(file), "markdown");
                    assert!(this.is_effective_markdown(&path));
                    assert_eq!(this.preview_kind_for(&path), Some(PreviewKind::Markdown));

                    this.set_file_language(&path, None, window, cx);
                    let file = this.files.get(&path).unwrap();
                    assert_eq!(this.effective_language_display(file), "Plain Text");
                    assert!(!this.is_effective_markdown(&path));
                });
            })?;
        }
        Ok(())
    }
}

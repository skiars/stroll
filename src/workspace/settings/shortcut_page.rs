use super::*;
use crate::workspace::search_input;
use gpui_component::group_box::GroupBoxVariant;

pub(super) struct Recording {
    command: &'static str,
    focus: FocusHandle,
    controls_focus: FocusHandle,
    candidate: Option<(String, shortcuts::Overrides)>,
    error: Option<String>,
    _input: Subscription,
    _focus_out: Subscription,
}

impl SettingsPage {
    pub(super) fn shortcuts_page(&self, page: WeakEntity<Self>, cx: &App) -> SettingPage {
        let ids = shortcuts::command_ids(cx);
        let query = self.shortcut_filter.read(cx).value().trim().to_lowercase();
        let overrides = &self.draft.read(cx).keyboard.shortcuts;
        let active_overrides = &self.base.keyboard.shortcuts;
        let dirty = overrides != active_overrides;
        let unknown: Vec<_> = overrides
            .keys()
            .filter(|id| !ids.contains(&id.as_str()))
            .cloned()
            .collect();
        let has_overrides = ids.iter().any(|id| overrides.contains_key(*id));
        let mut groups = Vec::new();
        for (title, prefixes) in [
            (
                t!("shortcut.scope.app"),
                &["app.", "workspace.", "view.", "window.", "file."][..],
            ),
            (t!("shortcut.scope.editor"), &["editor.", "lean."]),
            (t!("shortcut.scope.tree"), &["tree.", "locator."]),
            (t!("shortcut.group.preview"), &["large_file.", "image."]),
            (t!("shortcut.scope.git"), &["git."]),
            (t!("shortcut.scope.terminal"), &["terminal."]),
        ] {
            let items: Vec<_> = ids
                .iter()
                .copied()
                .filter(|id| prefixes.iter().any(|prefix| id.starts_with(prefix)))
                .filter_map(|id| {
                    let mut keywords: Vec<SharedString> =
                        vec![id.into(), shortcuts::label(id).into(), title.clone().into()];
                    for key in self.shortcut_keys(id, cx) {
                        keywords.push(shortcuts::format_key(&key, cx).into());
                        keywords.push(key.into());
                    }
                    if !query.is_empty()
                        && !keywords
                            .iter()
                            .any(|keyword| keyword.to_lowercase().contains(&query))
                    {
                        return None;
                    }
                    let page = page.clone();
                    Some(
                        SettingItem::render(move |options, window, cx| {
                            let Some(entity) = page.upgrade() else {
                                return div().into_any_element();
                            };
                            entity
                                .read(cx)
                                .shortcut_row(
                                    id,
                                    &entity,
                                    options.font_size(),
                                    options.layout().is_vertical(),
                                    window,
                                    cx,
                                )
                                .into_any_element()
                        })
                        .keywords(keywords),
                    )
                })
                .collect();
            if !items.is_empty() {
                groups.push(
                    SettingGroup::new()
                        .variant(GroupBoxVariant::Normal)
                        .gap_0()
                        .py_2()
                        .title(title)
                        .items(items),
                );
            }
        }
        let no_matches = !query.is_empty() && groups.is_empty();
        let actions = page.clone();
        let header = SettingGroup::new()
            .gap_0()
            .py_0()
            .variant(GroupBoxVariant::Normal)
            .item(
                SettingItem::render(move |options, _, cx| {
                    let error = shortcuts::error(cx).map(str::to_owned);
                    let edit_error = actions
                        .upgrade()
                        .and_then(|page| page.read(cx).shortcut_error.clone());
                    let notices = v_flex()
                        .children(error.into_iter().chain(edit_error).map(|message| {
                            div()
                                .px_2()
                                .pb_2()
                                .text_sm()
                                .text_color(cx.theme().danger)
                                .child(message)
                        }))
                        .when(!unknown.is_empty(), |view| {
                            view.child(
                                div()
                                    .px_2()
                                    .pb_2()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!(
                                        "shortcut.unknown_commands",
                                        commands = unknown.join(", ")
                                    )),
                            )
                        });
                    notices
                        .when(no_matches, |notices| {
                            notices.child(
                                div()
                                    .debug_selector(|| "shortcut-no-matches".into())
                                    .px_2()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("shortcut.no_matches")),
                            )
                        })
                        .when(!no_matches && !options.layout().is_vertical(), |notices| {
                            notices.child(
                                shortcut_columns(
                                    false,
                                    div().child(t!("shortcut.command_heading")),
                                    div().child(t!("shortcut.binding_heading")),
                                    div().w(px(28.)),
                                )
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .border_b_1()
                                .border_color(cx.theme().border)
                                .pb_2(),
                            )
                        })
                })
                .keywords([t!("shortcut.page")]),
            );

        let filter = self.shortcut_filter.clone();
        SettingPage::new(t!("shortcut.page"))
            .resettable(false)
            .title_suffix(move |window, cx| {
                let label = t!("shortcut.filter");
                if filter.read(cx).presentation().placeholder() != label.as_ref() {
                    filter.update(cx, |input, cx| {
                        input.set_placeholder(label.clone(), window, cx);
                    });
                }
                let reset = page.clone();
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .justify_end()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(110.))
                            .max_w(px(220.))
                            .debug_selector(|| "shortcut-filter".into())
                            .child(
                                search_input(&filter, "shortcut-filter", window, cx)
                                    .aria_label(label),
                            ),
                    )
                    .when(dirty, |header| {
                        header.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(t!("shortcut.pending")),
                        )
                    })
                    .child(
                        action_button("shortcut-reset-all")
                            .small()
                            .ghost()
                            .label(t!("shortcut.reset_all"))
                            .disabled(!has_overrides)
                            .on_click(move |_, window, cx| {
                                _ = reset.update(cx, |page, cx| {
                                    page.confirm_reset_shortcuts(window, cx)
                                });
                            }),
                    )
            })
            .group(header)
            .groups(groups)
    }

    fn shortcut_row(
        &self,
        id: &'static str,
        page: &Entity<Self>,
        font_size: Pixels,
        compact: bool,
        window: &mut Window,
        cx: &App,
    ) -> impl IntoElement {
        let keys = self.shortcut_keys(id, cx);
        let modified = self.draft.read(cx).keyboard.shortcuts.contains_key(id);
        let state = self
            .shortcut_recording
            .as_ref()
            .filter(|recording| recording.command == id);
        let name = shortcuts::label(id);
        let command = h_flex()
            .min_w_0()
            .gap_2()
            .child(label_with_overflow_tooltip(name.clone()).text_size(font_size))
            .when(modified, |command| {
                command.child(
                    div()
                        .id("shortcut-customized")
                        .size(px(5.))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(cx.theme().primary)
                        .role(Role::Image)
                        .aria_label(t!("shortcut.customized")),
                )
            });
        let bindings = if let Some(state) = state {
            self.shortcut_recorder(state, page, window, cx)
                .into_any_element()
        } else {
            h_flex()
                .min_w_0()
                .flex_wrap()
                .gap(px(4.))
                .when(keys.is_empty(), |row| {
                    row.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("shortcut.unbound")),
                    )
                })
                .children(
                    keys.iter()
                        .enumerate()
                        .map(|(index, key)| {
                            let binding = shortcuts::format_key(key, cx);
                            action_button(("shortcut-change", index))
                                .debug_selector(move || format!("shortcut-change-{id}-{index}"))
                                .small()
                                .outline()
                                .h(px(23.))
                                .label_size(px(12.))
                                .label_tooltip_on_overflow()
                                .max_w_full()
                                .label(binding.clone())
                                .accessibility_label(
                                    t!("shortcut.change_binding", command = &name, key = &binding)
                                        .into_owned(),
                                )
                                .on_click(window.listener_for(page, move |page, _, window, cx| {
                                    page.record_shortcut(id, Some(index), window, cx);
                                }))
                        })
                        .collect::<Vec<_>>(),
                )
                .into_any_element()
        };
        let menu = self.shortcut_menu(id, name, &keys, modified, page, cx);
        v_flex()
            .id(id)
            .border_b_1()
            .border_color(cx.theme().border)
            .hover(|row| row.bg(cx.theme().muted.opacity(0.55)))
            .when(state.is_some(), |row| row.bg(cx.theme().muted))
            .child(
                shortcut_columns(compact, command, bindings, menu)
                    .min_h(px(36.))
                    .py(px(4.))
                    .when_some(state, |row, state| row.track_focus(&state.controls_focus)),
            )
            .when_some(state.and_then(|state| state.error.clone()), |row, error| {
                row.child(
                    div()
                        .id("shortcut-conflict")
                        .px_2()
                        .pb_2()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .role(Role::Alert)
                        .child(error),
                )
            })
    }

    fn shortcut_recorder(
        &self,
        state: &Recording,
        page: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement {
        h_flex()
            .gap_1()
            .flex_wrap()
            .child(
                action_button("shortcut-record")
                    .debug_selector(|| "shortcut-record".into())
                    .track_focus(&state.focus)
                    .small()
                    .outline()
                    .max_w_full()
                    .label_tooltip_on_overflow()
                    .label(state.candidate.as_ref().map_or_else(
                        || t!("shortcut.press_key").into_owned(),
                        |(key, _)| shortcuts::format_key(key, cx),
                    )),
            )
            .child(
                action_button("shortcut-confirm")
                    .small()
                    .ghost()
                    .icon(IconName::Check)
                    .accessibility_label(t!("common.ok"))
                    .tooltip(t!("common.ok"))
                    .disabled(state.candidate.is_none())
                    .on_click(
                        window.listener_for(page, |page, _, _, cx| page.confirm_shortcut(cx)),
                    ),
            )
            .child(
                action_button("shortcut-cancel")
                    .small()
                    .ghost()
                    .icon(IconName::X)
                    .accessibility_label(t!("common.cancel"))
                    .tooltip(t!("common.cancel"))
                    .on_click(window.listener_for(page, |page, _, _, cx| {
                        page.shortcut_recording = None;
                        cx.notify();
                    })),
            )
    }

    fn shortcut_menu(
        &self,
        id: &'static str,
        name: String,
        keys: &[String],
        modified: bool,
        page: &Entity<Self>,
        cx: &App,
    ) -> impl IntoElement {
        let page = page.downgrade();
        let bindings: Vec<_> = keys
            .iter()
            .map(|key| (key.clone(), shortcuts::format_key(key, cx)))
            .collect();
        let label = t!("shortcut.row_actions", command = name).into_owned();
        action_button("shortcut-actions")
            .debug_selector(move || format!("shortcut-actions-{id}"))
            .ghost()
            .small()
            .w(px(28.))
            .icon(IconName::Ellipsis)
            .accessibility_label(label.clone())
            .tooltip(label)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, cx| {
                let danger = crate::workspace::Palette::for_mode(cx.theme().mode).danger;
                let target = page.clone();
                let mut menu = menu.item(
                    PopupMenuItem::new(t!("shortcut.add"))
                        .icon(IconName::Plus)
                        .on_click(move |_, window, cx| {
                            let target = target.clone();
                            window.defer(cx, move |window, cx| {
                                _ = target.update(cx, |page, cx| {
                                    page.record_shortcut(id, None, window, cx)
                                });
                            });
                        }),
                );
                for (key, label) in &bindings {
                    let target = page.clone();
                    let key = key.clone();
                    menu = menu.item(
                        PopupMenuItem::new(t!("shortcut.remove_binding", key = label))
                            .icon(Icon::new(IconName::Trash).text_color(danger))
                            .on_click(move |_, _, cx| {
                                _ = target.update(cx, |page, cx| {
                                    let mut keys = page.shortcut_keys(id, cx);
                                    if let Some(index) =
                                        keys.iter().position(|binding| *binding == key)
                                    {
                                        keys.remove(index);
                                        page.set_shortcut_keys(id, Some(keys), cx);
                                    }
                                });
                            }),
                    );
                }
                let disable_target = page.clone();
                let reset_target = page.clone();
                menu.separator()
                    .item(
                        PopupMenuItem::new(t!("shortcut.disable"))
                            .icon(IconName::Ban)
                            .disabled(bindings.is_empty())
                            .on_click(move |_, _, cx| {
                                _ = disable_target.update(cx, |page, cx| {
                                    page.set_shortcut_keys(id, Some(Vec::new()), cx)
                                });
                            }),
                    )
                    .item(
                        PopupMenuItem::new(t!("shortcut.reset"))
                            .icon(IconName::RotateCcw)
                            .disabled(!modified)
                            .on_click(move |_, _, cx| {
                                _ = reset_target
                                    .update(cx, |page, cx| page.set_shortcut_keys(id, None, cx));
                            }),
                    )
            })
    }

    fn set_shortcut_keys(&mut self, id: &str, keys: Option<Vec<String>>, cx: &mut Context<Self>) {
        let mut next = self.draft.read(cx).keyboard.shortcuts.clone();
        if let Some(keys) = keys {
            next.insert(id.to_owned(), keys);
        } else {
            next.remove(id);
        }
        self.change_shortcuts(next, cx);
    }

    fn confirm_shortcut(&mut self, cx: &mut Context<Self>) {
        if let Some((_, next)) = self
            .shortcut_recording
            .take()
            .and_then(|state| state.candidate)
        {
            self.change_shortcuts(next, cx);
        }
    }

    fn shortcut_keys(&self, id: &str, cx: &App) -> Vec<String> {
        self.draft
            .read(cx)
            .keyboard
            .shortcuts
            .get(id)
            .cloned()
            .unwrap_or_else(|| {
                shortcuts::configured_keys(id, cx)
                    .into_iter()
                    .map(|(key, _)| key)
                    .collect()
            })
    }

    fn record_shortcut(
        &mut self,
        command: &'static str,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = cx.focus_handle();
        let controls_focus = cx.focus_handle().tab_stop(false);
        let focus_out = cx.on_focus_out(&controls_focus, window, |page, _, _, cx| {
            page.shortcut_recording = None;
            cx.notify();
        });
        let target = window.window_handle().window_id();
        let capture_focus = focus.clone();
        let group = controls_focus.clone();
        let page = cx.weak_entity();
        let input = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle().window_id() != target {
                return;
            }
            let key = &event.keystroke;
            let escape = key.key == "escape" && !key.modifiers.modified();
            let recording = capture_focus.is_focused(window);
            if !(recording || escape && group.contains_focused(window, cx))
                || key.key == "tab" && !key.modifiers.modified()
            {
                return;
            }
            window.prevent_default();
            cx.stop_propagation();
            let _ = page.update(cx, |page, cx| {
                if escape {
                    page.shortcut_recording = None;
                } else if key.key == "enter"
                    && !key.modifiers.modified()
                    && page
                        .shortcut_recording
                        .as_ref()
                        .is_some_and(|state| state.candidate.is_some())
                {
                    page.confirm_shortcut(cx);
                } else if matches!(event.input_preference, InputPreference::KeyBindings) {
                    let proposal = page.propose_shortcut(command, index, key, cx);
                    if let Some(recording) = &mut page.shortcut_recording {
                        match proposal {
                            Ok(candidate) => {
                                recording.candidate = Some(candidate);
                                recording.error = None;
                            }
                            Err(error) => {
                                recording.candidate = None;
                                recording.error = Some(error.to_string());
                            }
                        }
                    }
                }
                cx.notify();
            });
        });
        self.shortcut_error = None;
        self.shortcut_recording = Some(Recording {
            command,
            focus: focus.clone(),
            controls_focus,
            candidate: None,
            error: None,
            _input: input,
            _focus_out: focus_out,
        });
        focus.focus(window, cx);
        cx.notify();
    }

    fn propose_shortcut(
        &self,
        command: &'static str,
        index: Option<usize>,
        stroke: &Keystroke,
        cx: &App,
    ) -> anyhow::Result<(String, shortcuts::Overrides)> {
        let key = shortcuts::capture(stroke, cx)
            .ok_or_else(|| anyhow::anyhow!(t!("shortcut.invalid_key", key = stroke.key)))?;
        let mut keys = self.shortcut_keys(command, cx);
        if let Some(existing) = index.and_then(|index| keys.get_mut(index)) {
            existing.clone_from(&key);
        } else {
            keys.push(key.clone());
        }
        let mut next = self.draft.read(cx).keyboard.shortcuts.clone();
        next.insert(command.to_owned(), keys);
        shortcuts::validate(&next, cx)?;
        Ok((key, next))
    }

    fn change_shortcuts(&mut self, next: shortcuts::Overrides, cx: &mut Context<Self>) {
        if let Err(error) = shortcuts::validate(&next, cx) {
            self.shortcut_error = Some(error.to_string());
            cx.notify();
            return;
        }
        self.shortcut_recording = None;
        self.shortcut_error = None;
        self.draft.update(cx, |draft, cx| {
            draft.keyboard.shortcuts = next;
            cx.notify();
        });
    }

    fn confirm_reset_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answer = window.prompt(
            PromptLevel::Warning,
            t!("shortcut.reset_all").as_ref(),
            Some(t!("shortcut.reset_all_detail").as_ref()),
            &[t!("shortcut.reset").as_ref(), t!("common.cancel").as_ref()],
            cx,
        );
        cx.spawn_in(window, async move |page, cx| {
            if answer.await == Ok(0) {
                _ = page.update(cx, |page, cx| {
                    let ids = shortcuts::command_ids(cx);
                    let mut next = page.draft.read(cx).keyboard.shortcuts.clone();
                    next.retain(|key, _| !ids.contains(&key.as_str()));
                    page.change_shortcuts(next, cx);
                });
            }
        })
        .detach();
    }
}

fn shortcut_columns(
    compact: bool,
    command: impl IntoElement,
    bindings: impl IntoElement,
    actions: impl IntoElement,
) -> Div {
    h_flex()
        .w_full()
        .px_2()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .map(|columns| {
                    if compact {
                        columns.v_flex().gap_1()
                    } else {
                        columns.h_flex()
                    }
                })
                .child(
                    div()
                        .min_w_0()
                        .when(!compact, |label| {
                            label.w(relative(0.55)).flex_shrink_0().pr_2()
                        })
                        .child(command),
                )
                .child(
                    div()
                        .min_w_0()
                        .when(!compact, |keys| keys.flex_1())
                        .debug_selector(|| "shortcut-bindings-column".into())
                        .child(bindings),
                ),
        )
        .child(div().flex_shrink_0().child(actions))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::Store;
    use std::sync::Arc;

    struct ShortcutPageView(Entity<SettingsPage>);

    impl Render for ShortcutPageView {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            Settings::new("test-shortcuts")
                .sidebar_width(px(152.))
                .sidebar_size_range(px(120.)..px(220.))
                .sidebar_footer(
                    div()
                        .w_full()
                        .h(px(16.))
                        .debug_selector(|| "shortcut-test-sidebar-footer".into()),
                )
                .page(self.0.read(cx).shortcuts_page(self.0.downgrade(), cx))
                .pages((0..20).map(|index| {
                    SettingPage::new(format!("Settings {index}"))
                        .group(SettingGroup::new().item(SettingItem::render(|_, _, _| div())))
                }))
        }
    }

    #[::core::prelude::v1::test]
    fn shortcut_settings_records_validates_and_saves() -> anyhow::Result<()> {
        let fixture = tempfile::tempdir()?;
        let path = fixture.path().join("config.toml");
        let store = Arc::new(Store::new(fixture.path().join("state"))?);
        let config = ConfigFile::load(Some(path.clone()));
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(cfg!(target_os = "linux")),
        );
        app.update(gpui_component::init);
        let mut page = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let draft = cx.new(|_| config.current().clone());
            let settings = cx.new(|cx| {
                SettingsPage::new_global(
                    store,
                    config,
                    WeakEntity::new_invalid(),
                    None,
                    draft,
                    window,
                    cx,
                )
            });
            page = Some(settings.clone());
            let view = cx.new(|cx| {
                cx.observe(&settings, |_, _, cx| cx.notify()).detach();
                ShortcutPageView(settings)
            });
            Root::new(view, window, cx)
        });
        let page = page.unwrap();
        visual.simulate_resize(size(px(720.), px(520.)));
        let draw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        };
        draw(visual);
        let viewport = visual
            .debug_bounds("settings-sidebar-scroll-viewport")
            .expect("settings navigation viewport");
        let footer = visual
            .debug_bounds("shortcut-test-sidebar-footer")
            .expect("fixed sidebar footer");
        assert!(
            (viewport.right() - footer.right() - px(12.)).abs() <= px(1.)
                && viewport.bottom() <= footer.top(),
            "viewport {viewport:?}, fixed inset footer {footer:?}",
        );
        visual.simulate_event(ScrollEvent {
            position: viewport.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-85.))),
            ..Default::default()
        });
        visual.executor().advance_clock(Duration::from_millis(180));
        draw(visual);
        let thumb = |visual: &mut VisualTestContext| {
            visual.update(|window, _| {
                window.painted_quads().iter().find_map(|quad| {
                    let bounds = quad
                        .bounds
                        .map(|value| px(value.as_f32() / window.scale_factor()));
                    (bounds.size.width >= px(3.)
                        && bounds.size.width <= px(8.)
                        && bounds.size.height > px(20.)
                        && (viewport.right() - bounds.right()).abs() <= px(5.)
                        && viewport.contains(&bounds.center()))
                    .then_some(bounds)
                })
            })
        };
        let before = thumb(visual).expect("sidebar thumb paints in the gutter");
        let from = before.center();
        let to = from + point(px(0.), px(70.));
        visual.simulate_mouse_move(from, None, Modifiers::none());
        visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
        visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        draw(visual);
        assert!(thumb(visual).unwrap().top() > before.top() + px(20.));

        let filter = visual.debug_bounds("shortcut-filter").unwrap();
        let icon = visual.debug_bounds("shortcut-filter-icon").unwrap();
        assert!(filter.contains(&icon.center()));
        visual.update(|window, cx| {
            let bounds = filter.scale(window.scale_factor());
            let fill = crate::workspace::search_field_background(cx);
            assert_eq!(fill.a, 0.48);
            assert!(
                window.painted_quads().iter().any(|quad| {
                    quad.bounds == bounds && quad.background.as_solid() == Some(fill)
                })
            );
        });
        visual.simulate_click(filter.center(), Modifiers::none());
        visual.simulate_input("no such shortcut");
        draw(visual);
        assert!(visual.debug_bounds("shortcut-no-matches").is_some());
        visual.simulate_keystrokes("ctrl-a");
        visual.simulate_input("  OPEN SETTINGS  ");
        draw(visual);
        assert!(visual.debug_bounds("shortcut-no-matches").is_none());
        assert!(visual.debug_bounds("shortcut-actions-app.quit").is_none());

        let change = visual
            .debug_bounds("shortcut-change-app.settings-0")
            .expect("shortcut page shows the Settings command");
        let actions = visual
            .debug_bounds("shortcut-actions-app.settings")
            .unwrap();
        assert!(change.left() > (viewport.right() + actions.left()) / 2.);
        visual.simulate_click(change.center(), Modifiers::none());
        draw(visual);
        let recorder = visual.debug_bounds("shortcut-record").unwrap();
        assert_eq!(recorder.left(), change.left());

        visual.simulate_keystrokes("f11");
        visual.update(|_, cx| {
            let state = page.read(cx).shortcut_recording.as_ref().unwrap();
            assert!(state.candidate.is_none());
            assert!(state.error.is_some());
        });
        visual.simulate_keystrokes("f9 enter");
        visual.update(|_, cx| {
            page.update(cx, |page, cx| assert!(page.save_now(cx)));
            assert_eq!(
                shortcuts::display("app.settings", cx).as_deref(),
                Some("F9")
            );
        });
        assert_eq!(
            ConfigFile::load(Some(path.clone()))
                .current()
                .keyboard
                .shortcuts["app.settings"],
            ["f9"],
        );

        draw(visual);
        let filter = visual.debug_bounds("shortcut-filter").unwrap();
        visual.simulate_click(filter.center(), Modifiers::none());
        visual.simulate_keystrokes("ctrl-a");
        visual.simulate_input("f9");
        draw(visual);
        assert!(visual.debug_bounds("shortcut-no-matches").is_none());
        let actions = visual
            .debug_bounds("shortcut-actions-app.settings")
            .unwrap();
        visual.simulate_click(actions.center(), Modifiers::none());
        draw(visual);
        assert!(visual.debug_bounds("popup-menu-surface").is_some());
        visual.simulate_keystrokes("down enter");
        draw(visual);
        assert!(visual.debug_bounds("shortcut-record").is_some());
        visual.simulate_keystrokes("f6 enter");
        visual.update(|_, cx| {
            page.update(cx, |page, cx| assert!(page.save_now(cx)));
        });
        assert_eq!(
            ConfigFile::load(Some(path)).current().keyboard.shortcuts["app.settings"],
            ["f9", "f6"],
        );

        draw(visual);
        let filter = visual.debug_bounds("shortcut-filter").unwrap();
        visual.simulate_click(filter.center(), Modifiers::none());
        visual.simulate_keystrokes("ctrl-a backspace");
        draw(visual);
        assert!(visual.debug_bounds("shortcut-actions-app.quit").is_some());

        visual.simulate_resize(size(px(560.), px(400.)));
        visual.update(|window, cx| window.set_ui_scale(1.25, cx));
        draw(visual);
        let key = visual
            .debug_bounds("shortcut-change-app.settings-0")
            .unwrap();
        let menu = visual
            .debug_bounds("shortcut-actions-app.settings")
            .unwrap();
        assert!(
            key.right() < menu.left(),
            "compact rows reserve the action slot"
        );
        Ok(())
    }
}

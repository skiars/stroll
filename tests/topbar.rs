#![cfg(target_os = "linux")]

use std::{fs, path::PathBuf, process::Command, sync::Arc};

use gpui::{
    App, AppContext as _, Background, Bounds, Context, HeadlessAppContext, Hsla, IntoElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, Point,
    Render, ScaledPixels, Window, WindowBounds, WindowDecorations, point, px, rgb, size,
};
use gpui_component::{ActiveTheme as _, Root, ThemeMode, TitleBar};
use stroll::{
    config::ConfigFile,
    repository::{Location, Store},
    workspace::{SwitchWorkspaceView, ToggleTerminal, Workspace, WorkspaceView, apply_theme},
};

fn move_pointer(window: &mut Window, cx: &mut App, position: Point<Pixels>) {
    window.dispatch_event(
        PlatformInput::MouseMove(MouseMoveEvent {
            position,
            ..Default::default()
        }),
        cx,
    );
    window.draw(cx).clear(cx);
}

fn contrast_ratio(first: Hsla, second: Hsla) -> f32 {
    let luminance = |color: Hsla| {
        let linear = |channel: f32| {
            if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        };
        let rgb = color.to_rgb();
        0.2126 * linear(rgb.r) + 0.7152 * linear(rgb.g) + 0.0722 * linear(rgb.b)
    };
    let (first, second) = (luminance(first), luminance(second));
    (first.max(second) + 0.05) / (first.min(second) + 0.05)
}

#[test]
fn titlebar_ignores_pointer_reentry_after_a_missing_mouse_up() -> anyhow::Result<()> {
    struct EmptyTitleBar;

    impl Render for EmptyTitleBar {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            TitleBar::new()
        }
    }

    let mut cx = HeadlessAppContext::new(gpui_platform::current_platform(true).text_system());
    cx.update(gpui_component::init);
    let handle = cx.open_window(size(px(400.), px(300.)), |_, cx| cx.new(|_| EmptyTitleBar))?;
    cx.run_until_parked();

    cx.update_window(handle.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        let position = point(px(120.), px(2.));
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position,
                click_count: 1,
                ..Default::default()
            }),
            cx,
        );

        // A compositor that takes the resize grab can return pointer focus without a mouse-up.
        // The test platform rejects native window moves.
        move_pointer(window, cx, position);
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(125.), px(2.)),
                pressed_button: Some(MouseButton::Left),
                ..Default::default()
            }),
            cx,
        );
    })?;
    Ok(())
}

fn assert_repository_trigger_backgrounds(
    window: &mut Window,
    cx: &mut App,
    bar: Bounds<ScaledPixels>,
    hover: Hsla,
    open: Hsla,
) {
    let scale = window.scale_factor();
    let position = point(px(bar.left().0 / scale + 24.), px(bar.center().y.0 / scale));
    let sample = position.map(|coordinate| coordinate.scale(scale));
    let backgrounds = |window: &Window| {
        window
            .painted_quads()
            .into_iter()
            .filter(|quad| {
                quad.bounds.size.height < bar.size.height
                    && quad.bounds.contains(&sample)
                    && quad.content_mask.bounds.contains(&sample)
            })
            .filter_map(|quad| quad.background.as_solid().filter(|color| color.a > 0.))
            .collect::<Vec<_>>()
    };
    let press = || {
        PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position,
            click_count: 1,
            ..Default::default()
        })
    };
    let release = || {
        PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position,
            click_count: 1,
            ..Default::default()
        })
    };
    let away = point(position.x, px(bar.top().0 / scale + 1.));
    move_pointer(window, cx, position);
    assert_eq!(backgrounds(window), [hover], "closed trigger on hover");

    window.dispatch_event(press(), cx);
    window.dispatch_event(release(), cx);
    move_pointer(window, cx, away);
    assert_eq!(backgrounds(window), [open], "open trigger off hover");
    move_pointer(window, cx, position);
    assert_eq!(backgrounds(window), [open], "open trigger on hover");

    window.dispatch_event(press(), cx);
    window.draw(cx).clear(cx);
    assert_eq!(
        backgrounds(window),
        [hover],
        "trigger while pressing to close"
    );
    window.dispatch_event(release(), cx);
    window.draw(cx).clear(cx);
    assert_eq!(
        backgrounds(window),
        [hover],
        "trigger after releasing to close"
    );
    move_pointer(window, cx, away);
    assert!(backgrounds(window).is_empty(), "closed trigger off hover");

    // Finish the popup's exit before the caller samples other parts of the window.
    let reduce_motion = cx.reduce_motion();
    cx.set_reduce_motion(true);
    window.refresh();
    window.draw(cx).clear(cx);
    cx.set_reduce_motion(reduce_motion);
}

#[test]
fn compact_topbar_highlights_and_clicks_from_the_outer_hit_area() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("example");
    fs::create_dir(&repo)?;
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&repo)
            .status()?
            .success()
    );
    let store = Arc::new(Store::new(temp.path().join("state"))?);
    let config = ConfigFile::load(Some(temp.path().join("config.toml")));
    let screenshots = std::env::var_os("STROLL_TOPBAR_SCREENSHOTS").map(PathBuf::from);
    let capture = screenshots.is_some();
    let mut cx = HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(gpui_kit_assets::AllAssets),
        move || {
            if capture {
                Ok(Some(Box::new(gpui_wgpu::WgpuHeadlessRenderer::new()?)))
            } else {
                Ok(None)
            }
        },
    );
    let handle = cx.update(|cx| {
        gpui_component::init(cx);
        cx.open_window(
            gpui::WindowOptions {
                window_decorations: Some(WindowDecorations::Client),
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(940.), px(480.)),
                ))),
                focus: false,
                show: false,
                ..TitleBar::window_options()
            },
            |window, cx| {
                let workspace = cx.new(|cx| {
                    Workspace::with_config(store, config, WorkspaceView::Editor, window, cx)
                });
                workspace.update(cx, |workspace, cx| {
                    workspace.open_repository(
                        Location {
                            root: repo,
                            file: None,
                        },
                        window,
                        cx,
                    );
                });
                cx.new(|cx| Root::new(workspace, window, cx))
            },
        )
    })?;
    cx.run_until_parked();

    let mut close_position = None;
    for (mode, theme, bar_color) in [
        (ThemeMode::Light, "light", 0xf5f6f9),
        (ThemeMode::Dark, "dark", 0x1c1d22),
    ] {
        let bar = cx.update_window(handle.into(), |_, window, cx| {
            apply_theme(mode, cx);
            window.refresh();
            window.draw(cx).clear(cx);
            window
                .painted_quads()
                .into_iter()
                .find(|quad| {
                    quad.bounds.size.width.0 > 1600.
                        && quad.background == Background::from(rgb(bar_color))
                })
                .expect("workspace topbar")
                .bounds
        })?;
        assert_eq!(bar.size.height, ScaledPixels(72.));
        cx.update_window(handle.into(), |_, window, cx| {
            let (hover, open) = (cx.theme().secondary_hover, cx.theme().secondary_active);
            assert_repository_trigger_backgrounds(window, cx, bar, hover, open);
        })?;

        for (index, name) in ["minimize", "maximize", "close"].into_iter().enumerate() {
            let center = point(
                px(bar.right().0 / 2. - 85. + index as f32 * 34.),
                px(bar.center().y.0 / 2.),
            );
            // The point is inside the original hit area but above the colored circle.
            let position = point(center.x, px(bar.top().0 / 2. + 2.));
            cx.update_window(handle.into(), |_, window, cx| {
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position,
                        ..Default::default()
                    }),
                    cx,
                );
                window.draw(cx).clear(cx);
                let quad = window
                    .painted_quads()
                    .into_iter()
                    .find(|quad| {
                        quad.bounds.center() == point(center.x.scale(2.), center.y.scale(2.))
                    })
                    .unwrap_or_else(|| panic!("{theme} {name} hover is missing"));
                assert_eq!(quad.bounds.size, size(ScaledPixels(44.), ScaledPixels(44.)));
                assert!(quad.corner_radii.top_left >= ScaledPixels(22.));
                let color = quad.background.as_solid().expect("solid highlight");
                if name == "close" {
                    assert_eq!(color, cx.theme().danger);
                } else {
                    assert!(contrast_ratio(color, rgb(bar_color).into()) >= 1.5);
                    assert!(contrast_ratio(color, cx.theme().foreground) >= 4.5);
                }
            })?;
            if let Some(output) = &screenshots {
                fs::create_dir_all(output)?;
                let screenshot = cx.capture_screenshot(handle.into())?;
                image::imageops::crop_imm(
                    &screenshot,
                    bar.left().0 as u32,
                    bar.top().0 as u32,
                    bar.size.width.0 as u32,
                    88,
                )
                .to_image()
                .save(output.join(format!("topbar-{theme}-{name}.png")))?;
            }
            if name == "close" {
                close_position = Some(position);
            }
        }
    }

    let position = close_position.unwrap();
    cx.update_window(handle.into(), |_, window, cx| {
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position,
                click_count: 1,
                ..Default::default()
            }),
            cx,
        );
        window.draw(cx).clear(cx);
        assert!(window.painted_quads().iter().any(|quad| {
            quad.bounds.size == size(ScaledPixels(44.), ScaledPixels(44.))
                && quad.background == Background::from(cx.theme().danger_active)
        }));
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position,
                click_count: 1,
                ..Default::default()
            }),
            cx,
        );
    })?;
    cx.run_until_parked();
    assert!(cx.update(|cx| cx.windows().is_empty()));
    Ok(())
}

#[test]
fn standalone_window_controls_center_glyphs_and_show_dark_interaction_states() -> anyhow::Result<()>
{
    let temp = tempfile::tempdir()?;
    let file = temp.path().join("example.txt");
    fs::write(&file, "Standalone file\n")?;
    let mut cx = HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(gpui_kit_assets::AllAssets),
        || Ok(Some(Box::new(gpui_wgpu::WgpuHeadlessRenderer::new()?))),
    );
    let handle = cx.update(|cx| {
        gpui_component::init(cx);
        Workspace::open_standalone_files(
            Arc::new(Store::new(temp.path().join("state"))?),
            ConfigFile::load(Some(temp.path().join("config.toml"))),
            vec![file],
            None,
            Some(WorkspaceView::Editor),
            true,
            cx,
        )
    })?;
    cx.run_until_parked();

    let bar_color = Hsla::from(rgb(0x141518));
    cx.update(|cx| apply_theme(ThemeMode::Dark, cx));
    let title_bar = |window: &Window| {
        let scale = window.scale_factor();
        window
            .painted_quads()
            .into_iter()
            .find(|quad| {
                (quad.bounds.size.height - px(36.).scale(scale)).0.abs() <= 1.
                    && quad.bounds.size.width > px(400.).scale(scale)
                    && quad.background.as_solid() == Some(bar_color)
            })
            .expect("standalone title bar")
            .bounds
    };
    for percent in [100, 125, 150, 175, 200] {
        cx.simulate_scale_factor_change(handle, percent as f32 / 100.)?;
        cx.run_until_parked();
        let (bar, scale) = cx.update_window(handle, |_, window, cx| {
            move_pointer(window, cx, point(px(100.), px(120.)));
            (title_bar(window), window.scale_factor())
        })?;
        let idle = cx.capture_screenshot(handle)?;
        for (name, inset) in [("minimize", 85.), ("maximize", 51.), ("close", 17.)] {
            let circle = cx.update_window(handle, |_, window, cx| {
                let button = point(bar.right() - px(inset).scale(scale), bar.center().y);
                move_pointer(
                    window,
                    cx,
                    button.map(|coordinate| px(coordinate.0 / scale)),
                );
                window
                    .painted_quads()
                    .into_iter()
                    .find(|quad| {
                        let offset = quad.bounds.center() - button;
                        let width = quad.bounds.size.width - px(22.).scale(scale);
                        let height = quad.bounds.size.height - px(22.).scale(scale);
                        offset.x.0.abs() <= 1.
                            && offset.y.0.abs() <= 1.
                            && width.0.abs() <= 1.
                            && height.0.abs() <= 1.
                    })
                    .unwrap_or_else(|| panic!("{name} hover is missing at {percent}%"))
                    .bounds
            })?;
            let x = circle.left().0 as u32;
            let y = circle.top().0 as u32;
            let background = f32::from(idle.get_pixel(x, y)[0]);
            let center = circle.center();
            // Weight each pixel by its coverage, including the anti-aliased edges.
            let mut ink = 0.;
            let mut moment = point(0., 0.);
            for row in y..circle.bottom().0 as u32 {
                for column in x..circle.right().0 as u32 {
                    let coverage = (f32::from(idle.get_pixel(column, row)[0]) - background).max(0.);
                    ink += coverage;
                    moment.x += (column as f32 + 0.5 - center.x.0) * coverage;
                    moment.y += (row as f32 + 0.5 - center.y.0) * coverage;
                }
            }
            assert!(ink > 0., "{name} glyph must be visible at {percent}%");
            let offset = moment.map(|coordinate| coordinate / ink);
            let tolerance = if percent == 100 { 0.1 } else { 0.3 };
            assert!(
                offset.x.abs() <= tolerance && offset.y.abs() <= tolerance,
                "{name} at {percent}% is off-center by {offset:?} device pixels"
            );
        }
    }

    let (bar, scale) = cx.update_window(handle, |_, window, _| {
        (title_bar(window), window.scale_factor())
    })?;
    let center = |inset| point(bar.right() - px(inset).scale(scale), bar.center().y);
    for (name, center) in [("minimize", center(85.)), ("maximize", center(51.))] {
        cx.update_window(handle, |_, window, cx| {
            let position = center.map(|coordinate| px(coordinate.0 / scale));
            let highlight = |window: &Window| {
                let side = px(22.).scale(scale);
                window
                    .painted_quads()
                    .into_iter()
                    .find(|quad| {
                        quad.bounds.center() == center && quad.bounds.size == size(side, side)
                    })
                    .and_then(|quad| quad.background.as_solid())
                    .unwrap_or_else(|| panic!("{name} highlight is missing"))
            };
            move_pointer(window, cx, position);
            let hover = highlight(window);
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position,
                    click_count: 1,
                    ..Default::default()
                }),
                cx,
            );
            window.draw(cx).clear(cx);
            let pressed = highlight(window);
            for (state, color) in [("hover", hover), ("pressed", pressed)] {
                assert!(
                    contrast_ratio(color, bar_color) >= 1.5,
                    "{name} {state} against title bar"
                );
                assert!(
                    contrast_ratio(color, cx.theme().foreground) >= 4.5,
                    "{name} glyph on {state}"
                );
            }
            assert!(
                contrast_ratio(hover, pressed) >= 1.15,
                "{name} press feedback"
            );

            // Release away from the control to avoid a native window action on the test platform.
            let away = point(position.x, position.y + px(30.));
            move_pointer(window, cx, away);
            window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: away,
                    click_count: 1,
                    ..Default::default()
                }),
                cx,
            );
        })?;
    }
    Ok(())
}

#[test]
fn project_gradient_joins_the_file_tree_at_the_editor_corner() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("example");
    fs::create_dir(&repo)?;
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&repo)
            .status()?
            .success()
    );
    fs::write(repo.join("main.rs"), "fn main() {}\n")?;
    fs::write(repo.join("README.md"), "# Example\n")?;
    let git = |args: &[&str]| -> anyhow::Result<()> {
        assert!(
            Command::new("git")
                .current_dir(&repo)
                .args(args)
                .status()?
                .success()
        );
        Ok(())
    };
    git(&["add", "."])?;
    git(&[
        "-c",
        "user.name=Example",
        "-c",
        "user.email=example@example.com",
        "commit",
        "-qm",
        "Add example files",
    ])?;
    fs::write(
        repo.join("main.rs"),
        "fn main() {\n    println!(\"Hello, workspace!\");\n}\n",
    )?;
    let config_path = temp.path().join("config.toml");
    fs::write(
        &config_path,
        "[appearance]\ngradient_title_bar = true\n\n[terminal]\nshell = '/bin/sh'\n",
    )?;
    let config = ConfigFile::load(Some(config_path));
    let store = Arc::new(Store::new(temp.path().join("state"))?);
    let screenshots = std::env::var_os("STROLL_TOPBAR_SCREENSHOTS").map(PathBuf::from);
    let capture = screenshots.is_some();
    let mut cx = HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(gpui_kit_assets::AllAssets),
        move || {
            if capture {
                Ok(Some(Box::new(gpui_wgpu::WgpuHeadlessRenderer::new()?)))
            } else {
                Ok(None)
            }
        },
    );
    cx.update(gpui_component::init);
    let open = |cx: &mut gpui::App, viewport| {
        cx.open_window(
            gpui::WindowOptions {
                window_decorations: Some(WindowDecorations::Client),
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    viewport,
                ))),
                focus: false,
                show: false,
                ..TitleBar::window_options()
            },
            |window, cx| {
                let workspace = cx.new(|cx| {
                    Workspace::with_config(
                        store.clone(),
                        config.clone(),
                        WorkspaceView::Editor,
                        window,
                        cx,
                    )
                });
                workspace.update(cx, |workspace, cx| {
                    workspace.open_repository(
                        Location {
                            file: Some(PathBuf::from("main.rs")),
                            root: repo.clone(),
                        },
                        window,
                        cx,
                    );
                });
                cx.new(|cx| Root::new(workspace, window, cx))
            },
        )
    };
    let handle = cx.update(|cx| open(cx, size(px(940.), px(480.))))?;
    cx.run_until_parked();

    for (mode, theme, base) in [
        (ThemeMode::Light, "light", [255, 255, 255, 255]),
        (ThemeMode::Dark, "dark", [20, 21, 24, 255]),
    ] {
        let (edge, top, nav, right, bar) = cx.update_window(handle.into(), |_, window, cx| {
            apply_theme(mode, cx);
            window.refresh();
            window.draw(cx).clear(cx);
            let quads = window.painted_quads();
            let bar = quads
                .iter()
                .find(|quad| {
                    quad.bounds.size.height == ScaledPixels(72.)
                        && quad.bounds.size.width > ScaledPixels(500.)
                        && quad.background.as_solid().is_none()
                })
                .expect("title bar gradient");
            let bar_end = quads
                .iter()
                .find(|quad| {
                    quad.bounds.left() == bar.bounds.right()
                        && quad.bounds.top() == bar.bounds.top()
                        && quad.bounds.size.height == bar.bounds.size.height
                        && quad.background.as_solid().is_none()
                })
                .expect("title bar gradient at the right edge");
            let navigation = quads
                .iter()
                .find(|quad| {
                    quad.bounds.center().y == bar.bounds.center().y
                        && quad.bounds.size.height == ScaledPixels(60.)
                        && quad.corner_radii.top_left == ScaledPixels(16.)
                })
                .expect("view switcher track");
            let titlebar_center = (bar.bounds.left() + bar_end.bounds.right()) * 0.5;
            assert!((navigation.bounds.center().x - titlebar_center).0.abs() <= 1.);
            let white = gpui::Hsla::white();
            let ink = gpui::Hsla::from(rgb(0x303540));
            let (track, selected_color) = if mode.is_dark() {
                (rgb(0x15161a).into(), rgb(0x383838).into())
            } else {
                (ink.opacity(0.06), white)
            };
            assert_eq!(navigation.background.as_solid(), Some(track));
            let selected = quads
                .iter()
                .find(|quad| {
                    quad.bounds.center().y == navigation.bounds.center().y
                        && quad.bounds.left() > navigation.bounds.left()
                        && quad.bounds.right() < navigation.bounds.right()
                        && quad.bounds.size.height == ScaledPixels(48.)
                        && quad.background.as_solid() == Some(selected_color)
                })
                .expect("selected view switcher button");
            assert!(!quads.iter().any(|quad| {
                (quad.bounds == navigation.bounds || quad.bounds == selected.bounds)
                    && quad.border_widths != Default::default()
            }));
            let fade = quads
                .iter()
                .find(|quad| {
                    quad.bounds.top() == bar.bounds.bottom()
                        && quad.bounds.size.height == ScaledPixels(240.)
                        && quad.content_mask.bounds.size.width == ScaledPixels(480.)
                        && quad.background.as_solid().is_none()
                })
                .expect("120 px gradient clipped to the file tree");
            assert_eq!(bar.background, fade.background);
            let edge = fade.content_mask.bounds.right();
            assert!(!quads.iter().any(|quad| {
                quad.bounds.bottom() == bar.bounds.bottom()
                    && quad.bounds.size.height == ScaledPixels(2.)
                    && quad.bounds.size.width > ScaledPixels(500.)
                    && quad.background.as_solid().is_none()
            }));
            let corner = quads
                .iter()
                .find(|quad| {
                    quad.corner_radii.top_left == ScaledPixels(24.)
                        && quad.bounds.left() == edge
                        && quad.bounds.top() == bar.bounds.bottom()
                })
                .expect("rounded editor surface");
            assert_eq!(corner.corner_radii.top_right, ScaledPixels(0.));
            assert_eq!(corner.bounds.size.height, ScaledPixels(72.));
            let base_color = gpui::rgba(u32::from_be_bytes(base));
            assert_eq!(corner.background, base_color.into());
            assert!(quads.iter().any(|quad| {
                quad.bounds.right() == edge
                    && quad.bounds.top() == corner.bounds.top() + ScaledPixels(24.)
                    && quad.bounds.size.width == ScaledPixels(2.)
                    && quad.background.as_solid().is_none()
            }));
            let (width, inset, background) = if mode.is_dark() {
                (2., 0., Background::from(rgb(0x3d4048)))
            } else {
                let black = gpui::Hsla::black();
                (
                    8.,
                    2.,
                    gpui::linear_gradient(
                        90.,
                        gpui::linear_color_stop(black.opacity(0.), 0.),
                        gpui::linear_color_stop(black.opacity(0.09), 1.),
                    ),
                )
            };
            assert!(quads.iter().any(|quad| {
                quad.bounds.right() == edge - ScaledPixels(inset)
                    && quad.bounds.top() == fade.bounds.bottom()
                    && quad.bounds.size.width == ScaledPixels(width)
                    && quad.background == background
            }));
            (
                edge.0 as u32,
                corner.bounds.top().0 as u32,
                navigation.bounds,
                bar_end.bounds.right().0 as u32,
                bar.bounds,
            )
        })?;
        if let Some(output) = &screenshots {
            fs::create_dir_all(output)?;
            let screenshot = cx.capture_screenshot(handle.into())?;
            assert_ne!(screenshot.get_pixel(edge + 1, top + 1).0, base);
            assert_eq!(screenshot.get_pixel(edge + 9, top + 20).0, base);
            assert_eq!(screenshot.get_pixel(edge - 12, top + 246).0, base);
            if mode == ThemeMode::Light {
                let bar_x = right - 24;
                let tint = screenshot.get_pixel(bar_x, top - 1).0;
                let content = screenshot.get_pixel(bar_x, top + 1).0;
                assert_eq!(screenshot.get_pixel(bar_x, top - 8).0, tint);
                assert_eq!(content, base);
                assert!(tint[0] + 14 < content[0]);
                assert_eq!(
                    screenshot.get_pixel(edge - 24, top - 1),
                    screenshot.get_pixel(edge - 24, top - 3),
                );
            }
            screenshot.save(output.join(format!("project-gradient-{theme}.png")))?;
        }
        cx.update_window(handle.into(), |_, window, cx| {
            let (hover, open) = if mode.is_dark() {
                (0.10, 0.16)
            } else {
                (0.30, 0.48)
            };
            let white = Hsla::white();
            move_pointer(
                window,
                cx,
                point(px(nav.left().0 / 2. + 8.), px(nav.center().y.0 / 2.)),
            );
            assert!(window.painted_quads().iter().any(|quad| {
                quad.bounds.left() == nav.left() + ScaledPixels(6.)
                    && quad.bounds.center().y == nav.center().y
                    && quad.background.as_solid() == Some(white.opacity(hover))
            }));
            assert_repository_trigger_backgrounds(
                window,
                cx,
                bar,
                white.opacity(hover),
                white.opacity(open),
            );
        })?;

        if capture {
            let center = point(px(right as f32 / 2. - 85.), px(bar.center().y.0 / 2.));
            let (x, y) = (
                center.x.scale(2.).0 as u32 - 17,
                center.y.scale(2.).0 as u32,
            );
            let before = cx.capture_screenshot(handle.into())?;
            cx.update_window(handle.into(), |_, window, cx| {
                move_pointer(window, cx, center)
            })?;
            let after = cx.capture_screenshot(handle.into())?;
            let color = |pixel: &image::Rgba<u8>| gpui::rgba(u32::from_be_bytes(pixel.0)).into();
            let contrast =
                contrast_ratio(color(before.get_pixel(x, y)), color(after.get_pixel(x, y)));
            assert!(
                contrast >= 1.5,
                "{theme} gradient title bar hover contrast: {contrast}"
            );
        }
    }

    let click = |window: &mut gpui::Window, cx: &mut gpui::App, position| {
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position,
                click_count: 1,
                ..Default::default()
            }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position,
                click_count: 1,
                ..Default::default()
            }),
            cx,
        );
    };
    cx.update_window(handle.into(), |_, window, cx| {
        window.dispatch_action(Box::new(ToggleTerminal), cx);
    })?;
    cx.run_until_parked();
    let terminal_background = Background::from(rgb(0x17191f));
    let maximize = cx.update_window(handle.into(), |_, window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        let panel = window
            .painted_quads()
            .into_iter()
            .find(|quad| {
                quad.background == terminal_background
                    && quad.bounds.size.width > ScaledPixels(800.)
                    && quad.bounds.size.height > ScaledPixels(200.)
            })
            .expect("docked terminal panel");
        point(
            px(panel.bounds.right().0 / 2. - 39.),
            px(panel.bounds.top().0 / 2. + 14.),
        )
    })?;
    cx.update_window(handle.into(), |_, window, cx| click(window, cx, maximize))?;
    cx.run_until_parked();
    let terminal = cx.update_window(handle.into(), |_, window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        let quads = window.painted_quads();
        let panel = quads
            .iter()
            .find(|quad| {
                quad.background == terminal_background
                    && quad.corner_radii.top_left == ScaledPixels(24.)
            })
            .expect("rounded maximized terminal");
        assert!(quads.iter().any(|quad| {
            quad.background.as_solid().is_none()
                && quad.content_mask.bounds.origin == panel.bounds.origin
                && quad.content_mask.bounds.size == size(ScaledPixels(24.), ScaledPixels(24.))
        }));
        panel.bounds
    })?;
    if let Some(output) = &screenshots {
        let screenshot = cx.capture_screenshot(handle.into())?;
        let (x, y) = (terminal.left().0 as u32, terminal.top().0 as u32);
        assert_ne!(screenshot.get_pixel(x + 1, y + 1).0, [23, 25, 31, 255]);
        assert_eq!(screenshot.get_pixel(x + 26, y + 4).0, [23, 25, 31, 255]);
        screenshot.save(output.join("project-gradient-maximized-terminal.png"))?;
    }

    let mut history_toggle = None;
    for (view, name, width, background) in [
        (WorkspaceView::Docs, "docs", 480., 0x141518),
        (WorkspaceView::Git, "git", 600., 0x1c1d22),
    ] {
        cx.update_window(handle.into(), |_, window, cx| {
            window.dispatch_action(Box::new(SwitchWorkspaceView(view)), cx);
        })?;
        cx.run_until_parked();
        let corner = cx.update_window(handle.into(), |_, window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            let quads = window.painted_quads();
            let bar = quads
                .iter()
                .find(|quad| {
                    quad.bounds.size.height == ScaledPixels(72.)
                        && quad.corner_radii.top_left > ScaledPixels(0.)
                        && quad.background.as_solid().is_none()
                })
                .expect("title bar gradient");
            let fade = quads
                .iter()
                .find(|quad| {
                    quad.bounds.size.height == ScaledPixels(240.)
                        && quad.content_mask.bounds.size.width == ScaledPixels(width)
                        && quad.background == bar.background
                })
                .unwrap_or_else(|| panic!("project gradient in the {name} sidebar"));
            let content = quads
                .iter()
                .find(|quad| {
                    quad.bounds.left() == fade.content_mask.bounds.right()
                        && quad.bounds.top() == fade.bounds.top()
                        && quad.corner_radii.top_left == ScaledPixels(24.)
                        && quad.background == Background::from(rgb(background))
                })
                .unwrap_or_else(|| panic!("rounded {name} content"));
            if view == WorkspaceView::Docs {
                let radius = gpui_component::window_corner_radii(window, cx).bottom_right;
                assert!(radius > px(0.));
                assert_eq!(
                    content.corner_radii.bottom_right,
                    radius.scale(window.scale_factor())
                );
            }
            content.bounds
        })?;
        if view == WorkspaceView::Git {
            history_toggle = Some(point(
                px(corner.left().0 / 2. + 22.),
                px(corner.center().y.0 / 2.),
            ));
        }
        if let Some(output) = &screenshots {
            cx.run_until_parked();
            cx.update_window(handle.into(), |_, window, cx| window.draw(cx).clear(cx))?;
            let screenshot = cx.capture_screenshot(handle.into())?;
            if view == WorkspaceView::Docs {
                let x = corner.right().0 as u32 - 1;
                let y = corner.bottom().0 as u32 - 1;
                assert_eq!(screenshot.get_pixel(x, y).0, [0, 0, 0, 255]);
            }
            screenshot.save(output.join(format!("project-gradient-{name}.png")))?;
        }
    }

    if let Some(output) = &screenshots {
        let wide = cx.update(|cx| open(cx, size(px(1440.), px(720.))))?;
        cx.run_until_parked();
        cx.update_window(wide.into(), |_, window, cx| {
            window.dispatch_action(Box::new(SwitchWorkspaceView(WorkspaceView::Git)), cx);
        })?;
        for _ in 0..4 {
            cx.run_until_parked();
            cx.update_window(wide.into(), |_, window, cx| window.draw(cx).clear(cx))?;
        }
        cx.capture_screenshot(wide.into())?
            .save(output.join("project-gradient-git-wide.png"))?;
    }

    let position = history_toggle.unwrap();
    cx.update_window(handle.into(), |_, window, cx| {
        click(window, cx, position);
    })?;
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        let quads = window.painted_quads();
        assert!(quads.iter().any(|quad| {
            quad.bounds.size.height == ScaledPixels(72.)
                && quad.bounds.size.width > ScaledPixels(500.)
                && quad.background.as_solid().is_none()
        }));
        assert!(!quads.iter().any(|quad| {
            quad.bounds.size.height == ScaledPixels(240.)
                && quad.content_mask.bounds.size.width == ScaledPixels(600.)
                && quad.background.as_solid().is_none()
        }));
    })?;
    Ok(())
}

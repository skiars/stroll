use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

use gpui_component::Root;

use crate::{config::ConfigFile, repository::Store};

use super::*;

fn draw(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.simulate_next_frame(cx);
        window.draw(cx).clear(cx);
    });
}

fn with_vim_workspace(
    contents: &str,
    test: impl FnOnce(&mut VisualTestContext, &Entity<Workspace>),
) -> anyhow::Result<()> {
    with_vim_repository(
        "a-long-file-name-for-vim-status-checks.txt",
        contents,
        &[],
        test,
    )
}

fn with_vim_repository(
    name: &str,
    contents: &str,
    files: &[(&str, &str)],
    test: impl FnOnce(&mut VisualTestContext, &Entity<Workspace>),
) -> anyhow::Result<()> {
    let fixture = tempfile::tempdir()?;
    let repository = fixture.path().join("repo");
    let config = fixture.path().join("config.toml");
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&repository)
            .status()?
            .success()
    );
    for (path, contents) in std::iter::once((name, contents)).chain(files.iter().copied()) {
        let path = repository.join(path);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, contents)?;
    }
    fs::write(
        &config,
        "[keyboard]\nvim_mode = true\n[lsp]\nenabled = false\n",
    )?;
    let store = Arc::new(Store::new(fixture.path().join("state"))?);
    let config = ConfigFile::load(Some(config));
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    app.update(gpui_component::init);
    let mut workspace = None;
    let (_, visual) = app.add_window_view(|window, cx| {
        let view =
            cx.new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
        workspace = Some(view.clone());
        Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_repository(
                super::super::Location {
                    root: repository,
                    file: Some(PathBuf::from(name)),
                },
                window,
                cx,
            )
        });
    });
    draw(visual);
    test(visual, &workspace);
    Ok(())
}

#[::core::prelude::v1::test]
fn vim_k_requests_hover_at_the_caret_and_escape_preserves_visual_mode() -> anyhow::Result<()> {
    use gpui::Task;
    use gpui_component::input::{HoverDocumentation, HoverProvider, Rope};
    use lsp_types::{Hover, HoverContents, MarkedString};
    use std::{cell::RefCell, rc::Rc};

    struct Documentation(Rc<RefCell<Vec<usize>>>);

    impl HoverProvider for Documentation {
        fn hover(
            &self,
            _: &Rope,
            offset: usize,
            _: &mut Window,
            cx: &mut App,
        ) -> Task<anyhow::Result<Option<Hover>>> {
            self.0.borrow_mut().push(offset);
            let timer =
                (offset == 11).then(|| cx.background_executor().timer(Duration::from_millis(500)));
            cx.background_spawn(async move {
                if let Some(timer) = timer {
                    timer.await;
                }
                Ok((offset != 6).then(|| Hover {
                    contents: HoverContents::Scalar(MarkedString::String("Symbol docs".into())),
                    range: None,
                }))
            })
        }

        fn enrich_hover(
            &self,
            _: &Hover,
            _: usize,
            _: &mut Window,
            cx: &mut App,
        ) -> Task<Option<HoverDocumentation>> {
            let timer = cx.background_executor().timer(Duration::from_millis(500));
            cx.background_spawn(async move {
                timer.await;
                Some(HoverDocumentation {
                    plaintext: Some("Translated documentation".into()),
                    ..Default::default()
                })
            })
        }
    }

    with_vim_workspace("alpha beta slow\n", |visual, workspace| {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let editor = visual.update(|_, cx| {
            cx.set_reduce_motion(true);
            let editor = workspace.read(cx).active_file().unwrap().editor.clone();
            editor.update(cx, |editor, _| {
                editor.lsp_mut().hover_provider = Some(Rc::new(Documentation(calls.clone())));
            });
            editor
        });
        let hover = |visual: &mut VisualTestContext| {
            visual.update(|_, cx| {
                editor
                    .read(cx)
                    .hover_popover()
                    .map(|hover| hover.symbol_range.clone())
            })
        };

        visual.simulate_keystrokes("shift-k");
        draw(visual);
        assert_eq!(hover(visual), Some(0..5));
        assert!(visual.debug_bounds("hover-markdown").is_some());
        visual.update(|window, cx| {
            assert_eq!(editor.read(cx).cursor(), 0);
            assert!(editor.read(cx).focus_handle(cx).is_focused(window));
        });

        visual.simulate_mouse_move(point(px(2.), px(2.)), None, Modifiers::default());
        visual.simulate_keystrokes("shift-k");
        draw(visual);
        assert_eq!(hover(visual), Some(0..5));
        assert_eq!(*calls.borrow(), [0]);

        visual.simulate_keystrokes("l");
        draw(visual);
        assert!(hover(visual).is_none());
        visual.simulate_keystrokes("4 l shift-k");
        draw(visual);
        assert!(hover(visual).is_none(), "whitespace should have no popup");
        assert_eq!(*calls.borrow(), [0]);

        visual.simulate_keystrokes("w shift-k");
        draw(visual);
        assert!(
            hover(visual).is_none(),
            "an empty response should have no popup"
        );
        visual.simulate_keystrokes("w shift-k");
        draw(visual);
        assert_eq!(*calls.borrow(), [0, 6, 11]);
        visual.simulate_keystrokes("escape");
        visual.executor().advance_clock(Duration::from_secs(1));
        draw(visual);
        assert!(hover(visual).is_none());

        visual.simulate_keystrokes("0 shift-k");
        draw(visual);
        assert_eq!(hover(visual), Some(0..5));
        visual.simulate_keystrokes("v");
        draw(visual);
        assert!(visual.debug_bounds("status-vim-mode: VISUAL").is_some());
        let selection = visual.update(|_, cx| editor.read(cx).selected_range());
        visual.simulate_keystrokes("escape");
        visual.executor().advance_clock(Duration::from_secs(1));
        draw(visual);
        assert!(hover(visual).is_none());
        assert!(visual.debug_bounds("status-vim-mode: VISUAL").is_some());
        assert_eq!(
            visual.update(|_, cx| editor.read(cx).selected_range()),
            selection
        );
        visual.simulate_keystrokes("escape");
        draw(visual);
        assert!(visual.debug_bounds("status-vim-mode: NORMAL").is_some());
    })
}

#[::core::prelude::v1::test]
fn vim_k_shows_diagnostics_without_hover_documentation() -> anyhow::Result<()> {
    use gpui_base::input::{Diagnostic, HoverProvider, Position, Rope};

    struct EmptyHover;

    impl HoverProvider for EmptyHover {
        fn hover(
            &self,
            _: &Rope,
            _: usize,
            _: &mut Window,
            cx: &mut App,
        ) -> Task<anyhow::Result<Option<lsp_types::Hover>>> {
            let delay = cx.background_executor().timer(Duration::from_millis(500));
            cx.background_spawn(async move {
                delay.await;
                Ok(None)
            })
        }
    }

    with_vim_workspace("error token\n", |visual, workspace| {
        let editor = visual.update(|_, cx| {
            cx.set_reduce_motion(true);
            let editor = workspace.read(cx).active_file().unwrap().editor.clone();
            editor.update(cx, |editor, cx| {
                let diagnostics = editor.diagnostics_mut().unwrap();
                diagnostics.push(Diagnostic::new(
                    Position::new(0, 0)..Position::new(0, 6),
                    "First error",
                ));
                diagnostics.push(Diagnostic::new(
                    Position::new(0, 6)..Position::new(0, 11),
                    "Second error",
                ));
                cx.notify();
            });
            editor
        });
        draw(visual);
        let assert_diagnostic = |visual: &mut VisualTestContext, offset, message| {
            assert!(visual.debug_bounds("hover-popover-content").is_some());
            visual.update(|window, cx| {
                let editor = editor.read(cx);
                assert_eq!(editor.cursor(), offset);
                assert!(editor.focus_handle(cx).is_focused(window));
                assert!(editor.hover_popover().unwrap().is_keyboard_triggered());
                assert_eq!(editor.diagnostic_popover().unwrap().message, message);
            });
        };

        visual.simulate_keystrokes("shift-k");
        draw(visual);
        assert_diagnostic(visual, 0, "First error");
        visual.simulate_keystrokes("escape");
        draw(visual);
        assert!(visual.update(|_, cx| editor.read(cx).hover_popover().is_none()));

        visual.update(|_, cx| {
            editor.update(cx, |editor, _| {
                editor.lsp_mut().hover_provider = Some(Rc::new(EmptyHover));
            });
        });
        visual.simulate_keystrokes("w shift-k");
        draw(visual);
        assert_diagnostic(visual, 6, "Second error");
        visual.executor().advance_clock(Duration::from_secs(1));
        draw(visual);
        assert_diagnostic(visual, 6, "Second error");

        visual.simulate_keystrokes("escape h shift-k");
        draw(visual);
        assert_diagnostic(visual, 5, "First error");
    })
}

#[::core::prelude::v1::test]
fn vim_insert_escape_closes_hover_and_returns_to_normal() -> anyhow::Result<()> {
    use lsp_types::{CompletionItem, Hover, HoverContents, MarkedString};

    with_vim_workspace("symbol next\n", |visual, workspace| {
        visual.simulate_keystrokes("a");
        draw(visual);
        let editor =
            visual.update(|_, cx| workspace.read(cx).active_file().unwrap().editor.clone());
        visual.update(|_, cx| {
            editor.update(cx, |editor, cx| {
                editor.present_hover(
                    0..6,
                    Hover {
                        contents: HoverContents::Scalar(MarkedString::String("Symbol docs".into())),
                        range: None,
                    },
                    cx,
                );
                editor.present_completion_items(
                    0,
                    "s",
                    vec![CompletionItem::new_simple("symbol".into(), "Item".into())],
                    cx,
                );
            });
        });
        draw(visual);
        assert!(visual.debug_bounds("status-vim-mode: INSERT").is_some());
        visual.update(|_, cx| {
            assert!(editor.read(cx).has_language_hover());
            assert!(editor.read(cx).completion_menu_state().open);
        });

        visual.simulate_keystrokes("ctrl-e");
        draw(visual);
        assert!(visual.debug_bounds("status-vim-mode: INSERT").is_some());
        visual.update(|_, cx| {
            assert!(editor.read(cx).has_language_hover());
            assert!(!editor.read(cx).completion_menu_state().open);
        });

        visual.update(|_, cx| {
            editor.update(cx, |editor, cx| {
                editor.present_completion_items(
                    0,
                    "s",
                    vec![CompletionItem::new_simple("symbol".into(), "Item".into())],
                    cx,
                );
            });
        });
        draw(visual);
        visual.update(|_, cx| {
            assert!(editor.read(cx).completion_menu_state().open);
        });

        visual.simulate_keystrokes("escape");
        draw(visual);
        assert!(visual.debug_bounds("status-vim-mode: NORMAL").is_some());
        visual.update(|_, cx| {
            assert!(!editor.read(cx).has_language_hover());
            assert!(!editor.read(cx).completion_menu_state().open);
        });

        visual.simulate_keystrokes("l");
        visual.update(|_, cx| {
            let editor = editor.read(cx);
            assert_eq!(editor.text().to_string(), "symbol next\n");
            assert_eq!(editor.cursor(), 1);
        });
    })
}

#[::core::prelude::v1::test]
fn vim_status_toggle_renders_open_corners_and_a_short_disabled_slash() -> anyhow::Result<()> {
    let renderer = SvgRenderer::new(Arc::new(()));
    let side = (STATUS_ICON_SIZE.as_f32() * 2.) as usize;
    let extent = DevicePixels(side as i32);
    let render = |art: &[u8]| -> anyhow::Result<_> {
        let svg = renderer.parse_svg(art)?;
        let image = renderer.render_parsed(&svg, SvgSize::ExactSize(size(extent, extent)))?;
        Ok(image.as_bytes(0).unwrap().to_vec())
    };
    let enabled = render(include_bytes!("../icons/vim-on.svg"))?;
    let disabled = render(include_bytes!("../icons/vim-off.svg"))?;
    let alpha = |image: &[u8], x, y| image[(y * side + x) * 4 + 3];
    for (x, y) in [(17, 3), (31, 17), (17, 31), (3, 17)] {
        assert!(alpha(&enabled, x, y) > 128);
        assert!(alpha(&disabled, x, y) > 128);
    }
    for (x, y) in [(6, 9), (28, 8), (26, 26), (9, 25), (17, 10)] {
        assert!(alpha(&enabled, x, y) < 16, "expected clearance at {x}, {y}");
    }
    for (x, y) in [(10, 11), (26, 11), (17, 26)] {
        assert!(alpha(&enabled, x, y) > 200, "expected V ink at {x}, {y}");
    }
    assert!(alpha(&enabled, 19, 28) < 128);
    for index in [4, 30] {
        assert_eq!(alpha(&enabled, index, index), 0);
        assert!(alpha(&disabled, index, index) > 128);
    }
    for index in [1, 33] {
        assert_eq!(alpha(&disabled, index, index), 0);
    }
    Ok(())
}

#[::core::prelude::v1::test]
fn vim_status_keeps_geometry_and_leader_does_not_take_focus() -> anyhow::Result<()> {
    with_vim_workspace(
        "one two three four five six seven eight\n",
        |visual, workspace| {
            let focus = visual.update(|window, cx| window.focused(cx).unwrap());
            for width in [500., 1080.] {
                visual.simulate_resize(size(px(width), px(480.)));
                draw(visual);
                let stable = |visual: &mut VisualTestContext| {
                    [
                        "status-file-path",
                        "status-file-position: Ln 1:1",
                        "status-file-controls",
                    ]
                    .map(|selector| visual.debug_bounds(selector).unwrap())
                };
                let geometry = stable(visual);
                let status = visual.debug_bounds("workspace-status").unwrap();
                let normal = visual.debug_bounds("status-vim-mode: NORMAL").unwrap();
                let icon = visual.debug_bounds("status-vim-icon-on").unwrap();
                assert_eq!(normal.left(), status.left());
                assert_eq!(normal.size.height, MODE_HEIGHT);
                assert_eq!(normal.center().y, status.center().y);
                assert_eq!(icon.left() - normal.right(), STATUS_ITEM_GAP);
                assert_eq!(icon.center().y, status.center().y);
                visual.update(|_, cx| assert_eq!(workspace.read(cx).vim.wide_status, width > 500.));
                for (keys, selector) in [
                    ("i", "status-vim-mode: INSERT"),
                    ("v", "status-vim-mode: VISUAL"),
                    ("shift-v", "status-vim-mode: V-LINE"),
                    ("ctrl-v", "status-vim-mode: V-BLOCK"),
                ] {
                    visual.simulate_keystrokes(keys);
                    draw(visual);
                    let mode = visual.debug_bounds(selector).unwrap();
                    assert_eq!(mode.left(), normal.left());
                    assert_eq!(mode.size.height, normal.size.height);
                    assert_eq!(
                        mode.size.width > normal.size.width,
                        selector == "status-vim-mode: V-BLOCK"
                    );
                    assert_eq!(stable(visual), geometry);
                    visual.simulate_keystrokes("escape");
                    draw(visual);
                }
                for key in ["2", "d", "3", "escape"] {
                    visual.simulate_keystrokes(key);
                    draw(visual);
                    assert_eq!(stable(visual), geometry, "after {key} at {width}");
                }
                visual.simulate_keystrokes("space");
                visual.simulate_event(KeyDownEvent {
                    keystroke: Keystroke::parse("space").unwrap(),
                    is_held: true,
                    prefer_character_input: false,
                });
                draw(visual);
                assert_eq!(stable(visual), geometry);
                assert!(visual.debug_bounds("status-vim-pending: ␣").is_some());
                assert!(visual.debug_bounds("vim-leader").is_none());
                visual.executor().advance_clock(HINT_DELAY);
                draw(visual);
                let leader = visual.debug_bounds("vim-leader").unwrap();
                assert_eq!(status.right() - leader.right(), px(12.));
                assert_eq!(status.top() - leader.bottom(), px(8.));
                visual.simulate_keystrokes("g");
                draw(visual);
                assert!(visual.debug_bounds("status-vim-pending: ␣ g").is_some());
                assert!(visual.debug_bounds("vim-leader").is_some());
                visual.simulate_keystrokes("escape");
                draw(visual);
                assert!(visual.debug_bounds("vim-leader").is_none());
                visual.update(|window, _| assert!(focus.is_focused(window)));
            }
            visual.simulate_keystrokes("space space");
            draw(visual);
            visual.update(|_, cx| assert!(workspace.read(cx).locator.open));
            assert!(visual.debug_bounds("vim-leader").is_none());
            visual.update(|_, cx| assert!(workspace.read(cx).vim.hint.is_none()));
            visual.simulate_keystrokes("escape v l");
            draw(visual);
            let selected = visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .active_file()
                    .unwrap()
                    .editor
                    .read(cx)
                    .selected_range()
            });
            assert_eq!(selected, 0..2);
            visual.simulate_keystrokes("space escape");
            draw(visual);
            visual.update(|_, cx| {
                let file = workspace.read(cx).active_file().unwrap();
                assert_eq!(file.editor.read(cx).selected_range(), selected);
                assert!(file.vim.mode() == source::Mode::Visual);
            });
            let mode = visual.debug_bounds("status-vim-mode: VISUAL").unwrap();
            visual.update(|window, cx| workspace.read(cx).focus.clone().focus(window, cx));
            draw(visual);
            assert_eq!(visual.debug_bounds("status-vim-mode: VISUAL"), Some(mode));
            visual.update(|window, cx| focus.focus(window, cx));
            draw(visual);
            visual.simulate_keystrokes("escape c i w");
            visual.simulate_input("new");
            visual.simulate_keystrokes("escape");
            draw(visual);
            visual.update(|_, cx| {
                let file = workspace.read(cx).active_file().unwrap();
                assert_eq!(
                    file.editor.read(cx).value(),
                    "new two three four five six seven eight\n"
                );
            });
            visual.simulate_keystrokes("u");
            draw(visual);
            visual.update(|_, cx| {
                let file = workspace.read(cx).active_file().unwrap();
                assert_eq!(
                    file.editor.read(cx).value(),
                    "one two three four five six seven eight\n"
                );
            });
        },
    )
}
fn reset_editor(visual: &mut VisualTestContext, workspace: &Entity<Workspace>, value: &str) {
    visual.update(|window, cx| {
        let editor = workspace.read(cx).active_file().unwrap().editor.clone();
        workspace.update(cx, |workspace, cx| {
            let path = workspace.tabs.active().unwrap().to_path_buf();
            workspace.files.get_mut(&path).unwrap().vim = source::Source::default();
            cx.notify();
        });
        editor.update(cx, |editor, cx| {
            editor.set_value(value.to_owned(), window, cx);
            editor.set_modal_editing(true, cx);
        });
    });
    draw(visual);
}

fn assert_source(
    visual: &mut VisualTestContext,
    workspace: &Entity<Workspace>,
    keys: &str,
    selected_text: &[&str],
    cursor: (u32, u32),
    contents: &str,
) {
    visual.simulate_keystrokes(keys);
    draw(visual);
    visual.update(|_, cx| {
        let editor = workspace.read(cx).active_file().unwrap().editor.read(cx);
        let mut ranges = editor
            .selection_endpoints()
            .filter_map(|(a, b)| (a != b).then_some(a.min(b)..a.max(b)))
            .collect::<Vec<_>>();
        ranges.sort_unstable_by_key(|range| range.start);
        let actual = ranges
            .into_iter()
            .map(|range| editor.text().slice(range).to_string())
            .collect::<Vec<_>>();
        assert_eq!(actual, selected_text, "{keys} selection");
        let position = editor.cursor_position();
        assert_eq!((position.line, position.character), cursor, "{keys} caret");
        assert_eq!(editor.value().as_str(), contents, "{keys} edit");
    });
}

#[::core::prelude::v1::test]
fn vim_markdown_open_line_continues_markup_and_repeats_at_the_target() -> anyhow::Result<()> {
    let source = "1. alpha\n\n9. beta";
    with_vim_repository("list.md", source, &[], |visual, workspace| {
        for (before, keys, position, after) in [
            ("- alpha\n", "o", (1, 2), "- alpha\n- \n"),
            ("+ alpha", "o x escape", (1, 2), "+ alpha\n+ x"),
            (
                "> - [X] done",
                "o x escape",
                (1, 8),
                "> - [X] done\n> - [ ] x",
            ),
            ("> quote", "o x escape", (1, 2), "> quote\n> x"),
            ("- ", "o x escape", (1, 0), "- \nx"),
            (
                "paragraph",
                "3 o - space x escape",
                (3, 2),
                "paragraph\n- x\n- x\n- x",
            ),
            ("- alpha", "shift-o x escape", (0, 0), "x\n- alpha"),
            (
                "009. first\n011. existing",
                "3 o x escape",
                (3, 5),
                "009. first\n010. x\n011. x\n012. x\n011. existing",
            ),
            (
                "9. alpha",
                "3 o escape",
                (3, 3),
                "9. alpha\n10. \n11. \n12. ",
            ),
            ("9. alpha", "3 o x escape u", (0, 0), "9. alpha"),
            (
                "```\n- code\n```",
                "j o x escape",
                (2, 0),
                "```\n- code\nx\n```",
            ),
            (
                source,
                "o x escape shift-g .",
                (4, 4),
                "1. alpha\n2. x\n\n9. beta\n10. x",
            ),
            (
                source,
                "q a o x escape q shift-g @ a",
                (4, 4),
                "1. alpha\n2. x\n\n9. beta\n10. x",
            ),
        ] {
            reset_editor(visual, workspace, before);
            assert_source(visual, workspace, keys, &[], position, after);
        }
    })
}

#[::core::prelude::v1::test]
fn vim_insert_newline_replays_the_markdown_action() -> anyhow::Result<()> {
    let numbered = "1. alpha\n\n9. beta";
    let empty_items = "- \n\n- ";
    with_vim_repository("list.md", numbered, &[], |visual, workspace| {
        for (before, keys, position, after) in [
            (
                numbered,
                "shift-a y enter x escape shift-g .",
                (4, 4),
                "1. alphay\n2. x\n\n9. betay\n10. x",
            ),
            (
                numbered,
                "q a shift-a enter x escape q shift-g @ a",
                (4, 4),
                "1. alpha\n2. x\n\n9. beta\n10. x",
            ),
            (
                empty_items,
                "shift-a enter x escape shift-g .",
                (2, 0),
                "x\n\nx",
            ),
            (
                empty_items,
                "q a shift-a enter x escape q shift-g @ a",
                (2, 0),
                "x\n\nx",
            ),
            (
                numbered,
                "shift-a shift-enter x escape shift-g .",
                (4, 0),
                "1. alpha\nx\n\n9. beta\nx",
            ),
            (
                "alpha X\n\nbeta Y",
                "shift-a shift-left enter z escape shift-g .",
                (4, 0),
                "alpha \nz\n\nbeta \nz",
            ),
        ] {
            reset_editor(visual, workspace, before);
            assert_source(visual, workspace, keys, &[], position, after);
        }
    })
}

#[::core::prelude::v1::test]
fn vim_code_open_line_uses_the_indentation_of_the_new_line() -> anyhow::Result<()> {
    let code = "function f() {\n\n}\n";
    with_vim_repository("main.ts", code, &[], |visual, workspace| {
        let width = visual.update(|_, cx| {
            workspace
                .read(cx)
                .active_file()
                .unwrap()
                .editor
                .read(cx)
                .tab_width()
        });
        let indent = " ".repeat(width);
        for (keys, row, output) in [
            (
                "o x escape",
                1,
                format!("function f() {{\n{indent}x\n\n}}\n"),
            ),
            (
                "2 j shift-o x escape",
                2,
                format!("function f() {{\n\n{indent}x\n}}\n"),
            ),
        ] {
            reset_editor(visual, workspace, code);
            assert_source(visual, workspace, keys, &[], (row, width as u32), &output);
        }
    })
}

#[::core::prelude::v1::test]
fn vim_cold_end_jump_with_held_k() -> anyhow::Result<()> {
    let wide_line = format!("    int wide_line = {}b;\n", "a + ".repeat(60));
    let mut text = wide_line.repeat(8_000);
    text.push_str(&"    int short_line = a + b;\n    int another_line = b;\n".repeat(100));
    with_vim_repository("source.c", &text, &[], |visual, workspace| {
        visual.simulate_resize(size(px(920.), px(660.)));
        draw(visual);
        let editor = visual.update(|_, cx| {
            cx.set_smooth_scrolling(true);
            cx.set_reduce_motion(false);
            workspace.read(cx).active_file().unwrap().editor.clone()
        });
        let executor = visual.executor();
        let clock = executor.dispatcher().as_test().unwrap().scheduler().clock();
        let mut previous = visual.update(|window, cx| {
            // Reset the wrap map immediately before the jump, without draining
            // background work between the reset and the key event.
            editor.update(cx, |state, cx| {
                state.set_soft_wrap(false, window, cx);
                state.set_soft_wrap(true, window, cx);
            });
            window.dispatch_keystroke(Keystroke::parse("shift-g").unwrap(), cx);
            window.draw(cx).clear(cx);
            let state = editor.read(cx);
            assert_eq!(state.cursor(), text.len());
            assert!(state.is_scroll_navigating());
            (state.viewport_anchor().unwrap(), state.scroll_offset().y)
        });
        let held_key = Keystroke::parse("k").unwrap();
        let mut reflowed_while_scrolling = false;
        for frame in 0..155 {
            // Let a few wrap tasks run per frame without completing the entire
            // file before the held key crosses the viewport edge.
            clock.advance(Duration::from_millis(16));
            for _ in 0..4 {
                executor.tick();
            }
            previous = visual.update(|window, cx| {
                if frame <= 140 && frame % 2 == 1 {
                    window.dispatch_event(
                        PlatformInput::KeyDown(KeyDownEvent {
                            keystroke: held_key.clone(),
                            is_held: frame > 1,
                            prefer_character_input: false,
                        }),
                        cx,
                    );
                }
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
                let state = editor.read(cx);
                let (position, inset) = state.viewport_anchor().unwrap();
                let y = state.scroll_offset().y;
                if (86..139).contains(&frame) {
                    let ((last_position, last_inset), last_y) = previous;
                    assert_eq!(position.character, 0);
                    let rows = i64::from(last_position.line) - i64::from(position.line);
                    let height = state.line_height().unwrap();
                    let movement = height * rows as f32 + last_inset - inset;
                    // One row per two frames, even as earlier lines acquire wraps.
                    assert!(
                        (movement - height / 2.).abs() <= px(1.),
                        "frame {frame}: {movement:?}"
                    );
                    reflowed_while_scrolling |= y < last_y;
                }
                ((position, inset), y)
            });
        }
        assert!(reflowed_while_scrolling);
        visual.update(|_, cx| {
            let state = editor.read(cx);
            assert_eq!(state.cursor_position().line, 8_130);
            assert!(!state.is_scroll_navigating());
        });
    })
}

#[::core::prelude::v1::test]
fn vim_go_hint_uses_the_leader_layout_and_preserves_modal_commands() -> anyhow::Result<()> {
    let text = "one\n two\nthree\nfour\n";
    with_vim_repository(
        "source.rs",
        text,
        &[("other.rs", "other\n")],
        |visual, workspace| {
            let focus = visual.update(|window, cx| window.focused(cx).unwrap());
            visual.simulate_keystrokes("G g g");
            draw(visual);
            assert!(visual.debug_bounds("vim-go").is_none());
            visual.update(|_, cx| {
                assert_eq!(
                    workspace
                        .read(cx)
                        .active_file()
                        .unwrap()
                        .editor
                        .read(cx)
                        .cursor(),
                    0
                )
            });

            visual.simulate_keystrokes("v l g");
            visual.simulate_event(KeyDownEvent {
                keystroke: Keystroke::parse("g").unwrap(),
                is_held: true,
                prefer_character_input: false,
            });
            draw(visual);
            assert!(visual.debug_bounds("vim-go").is_none());
            visual.executor().advance_clock(HINT_DELAY);
            draw(visual);
            let menu = visual.debug_bounds("vim-go").unwrap();
            let status = visual.debug_bounds("workspace-status").unwrap();
            assert_eq!(status.right() - menu.right(), px(12.));
            assert_eq!(status.top() - menu.bottom(), px(8.));
            assert!(visual.debug_bounds("vim-go-key-g").is_some());
            assert!(visual.debug_bounds("vim-go-key-d").is_none());
            assert!(visual.debug_bounds("vim-go-key-r").is_none());
            assert!(visual.debug_bounds("vim-go-key-t").is_none());
            visual.update(|window, _| assert!(focus.is_focused(window)));
            visual.simulate_keystrokes("escape");
            draw(visual);
            assert!(visual.debug_bounds("vim-go").is_none());
            visual.update(|_, cx| {
                let this = workspace.read(cx);
                let file = this.active_file().unwrap();
                assert!(this.vim.hint.is_none());
                assert!(file.vim.mode() == source::Mode::Visual);
                assert_eq!(file.editor.read(cx).selected_range(), 0..2);
            });

            visual.simulate_keystrokes("escape g");
            visual.executor().advance_clock(HINT_DELAY);
            draw(visual);
            visual.simulate_keystrokes("c");
            draw(visual);
            assert!(visual.debug_bounds("vim-go-key-c").is_some());
            assert!(visual.debug_bounds("vim-go-key-g").is_none());
            assert!(visual.debug_bounds("status-vim-pending: g c").is_some());
            visual.simulate_keystrokes("c");
            draw(visual);
            assert!(visual.debug_bounds("vim-go").is_none());
            visual.update(|_, cx| {
                assert_eq!(
                    workspace
                        .read(cx)
                        .active_file()
                        .unwrap()
                        .editor
                        .read(cx)
                        .text(),
                    "// one\n two\nthree\nfour\n"
                );
            });

            visual.simulate_keystrokes("u 3 g g d g g");
            draw(visual);
            visual.update(|_, cx| {
                assert_eq!(
                    workspace
                        .read(cx)
                        .active_file()
                        .unwrap()
                        .editor
                        .read(cx)
                        .text(),
                    "four\n"
                );
            });
            visual.simulate_keystrokes("i g");
            visual.executor().advance_clock(HINT_DELAY);
            draw(visual);
            assert!(visual.debug_bounds("vim-go").is_none());
            visual.update(|_, cx| {
                assert_eq!(
                    workspace
                        .read(cx)
                        .active_file()
                        .unwrap()
                        .editor
                        .read(cx)
                        .text(),
                    "gfour\n"
                );
            });

            visual.simulate_keystrokes("escape g");
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.open_file("other.rs".into(), false, window, cx);
                });
            });
            visual.executor().advance_clock(HINT_DELAY);
            draw(visual);
            assert!(visual.debug_bounds("vim-go").is_none());
            for (keys, path) in [("g t", "source.rs"), ("g shift-t", "other.rs")] {
                visual.simulate_keystrokes(keys);
                draw(visual);
                visual.update(|_, cx| {
                    assert_eq!(
                        workspace.read(cx).tabs.active(),
                        Some(std::path::Path::new(path))
                    );
                });
            }
        },
    )
}

fn wait_for_preview_key_state(
    visual: &mut VisualTestContext,
    mut ready: impl FnMut(&mut Window, &mut App) -> bool,
) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        draw(visual);
        if visual.update(|window, cx| ready(window, cx)) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "Preview keyboard state did not settle"
        );
        visual.executor().advance_clock(Duration::from_millis(25));
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn click_preview_control(visual: &mut VisualTestContext, selector: &'static str) {
    let button = visual.debug_bounds(selector).unwrap();
    visual.simulate_click(button.center(), Modifiers::none());
    draw(visual);
}

#[::core::prelude::v1::test]
fn editor_preview_tab_commands_follow_focus_and_preserve_find_input() -> anyhow::Result<()> {
    use crate::session::EditorPreviewMode;

    let document = format!(
        "# First hit\n\n{}## Last hit\n",
        "Read this.\n\n".repeat(50)
    );
    with_vim_repository(
        "guide.md",
        &document,
        &[("other.txt", "Other")],
        |visual, workspace| {
            visual.simulate_resize(size(px(1050.), px(550.)));
            visual.update(|window, cx| {
                cx.set_reduce_motion(true);
                workspace.update(cx, |this, cx| {
                    this.keep_tab(std::path::Path::new("guide.md"), cx);
                    this.open_file("other.txt".into(), false, window, cx);
                });
            });
            let on_tab = |visual: &mut VisualTestContext, name: &str| {
                wait_for_preview_key_state(visual, |_, cx| {
                    workspace.read(cx).tabs.active() == Some(std::path::Path::new(name))
                });
            };
            on_tab(visual, "other.txt");
            visual.simulate_keystrokes("shift-h");
            on_tab(visual, "guide.md");

            click_preview_control(visual, "editor-preview-icon-source");
            wait_for_preview_key_state(visual, |window, cx| {
                let this = workspace.read(cx);
                this.active_editor_preview_mode() == EditorPreviewMode::Full
                    && this.vim_reader(window, cx).is_some()
            });
            for (keys, name) in [
                ("shift-l", "other.txt"),
                ("shift-h", "guide.md"),
                ("g t", "other.txt"),
                ("g shift-t", "guide.md"),
            ] {
                visual.simulate_keystrokes(keys);
                on_tab(visual, name);
            }

            visual.simulate_keystrokes("/");
            draw(visual);
            assert!(visual.debug_bounds("find-query-field").is_some());
            visual.simulate_keystrokes("shift-h shift-l");
            draw(visual);
            assert!(visual.debug_bounds("find-query-field").is_some());
            on_tab(visual, "guide.md");
            visual.simulate_keystrokes("escape /");
            visual.simulate_input("hit");
            visual.simulate_keystrokes("enter");
            wait_for_preview_key_state(visual, |window, cx| {
                workspace
                    .read(cx)
                    .vim_reader(window, cx)
                    .is_some_and(|reader| reader.read(cx).session_position(cx).is_some())
            });
            let top = visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .active_markdown_preview()
                    .unwrap()
                    .read(cx)
                    .session_position(cx)
                    .unwrap()
                    .block
            });
            visual.simulate_keystrokes("f3");
            wait_for_preview_key_state(visual, |_, cx| {
                workspace
                    .read(cx)
                    .active_markdown_preview()
                    .unwrap()
                    .read(cx)
                    .session_position(cx)
                    .is_some_and(|position| position.block > top)
            });
            visual.simulate_keystrokes("shift-f3");
            wait_for_preview_key_state(visual, |_, cx| {
                workspace
                    .read(cx)
                    .active_markdown_preview()
                    .unwrap()
                    .read(cx)
                    .session_position(cx)
                    .is_some_and(|position| position.block == top)
            });
            visual.simulate_keystrokes("escape");

            click_preview_control(visual, "editor-preview-icon-full");
            visual.update(|window, cx| {
                let this = workspace.read(cx);
                assert!(this.vim_source(window, cx).is_some());
            });
            let divider = |visual: &mut VisualTestContext| {
                visual
                    .debug_bounds("editor-preview-divider-anchor")
                    .unwrap()
                    .left()
            };
            let initial = divider(visual);
            visual.simulate_keystrokes("i ctrl-right escape");
            draw(visual);
            assert_eq!(divider(visual), initial);
            visual.simulate_keystrokes("ctrl-right");
            draw(visual);
            assert!((divider(visual) - initial - PANE_RESIZE_STEP).abs() < px(1.));
            visual.simulate_keystrokes("ctrl-l ctrl-left");
            draw(visual);
            assert!((divider(visual) - initial).abs() < px(1.));
            visual.update(|window, cx| {
                assert!(workspace.read(cx).vim_reader(window, cx).is_some());
            });
            click_preview_control(visual, "editor-preview-pane");
            visual.simulate_keystrokes("shift-l");
            on_tab(visual, "other.txt");
            visual.simulate_keystrokes("g shift-t");
            on_tab(visual, "guide.md");
            click_preview_control(visual, "editor-preview-pane");
            visual.simulate_keystrokes(": escape shift-x");
            on_tab(visual, "other.txt");
            visual.update(|_, cx| {
                assert!(
                    workspace
                        .read(cx)
                        .tabs
                        .index(std::path::Path::new("guide.md"))
                        .is_none()
                );
            });
        },
    )
}

#[::core::prelude::v1::test]
fn editor_preview_history_restores_full_reading_and_replays_source() -> anyhow::Result<()> {
    use crate::session::EditorPreviewMode;

    let document = (0..45)
        .map(|section| format!("## Section {section}\n\nParagraph {section}.\n\n"))
        .collect::<String>();
    with_vim_repository("guide.md", &document, &[], |visual, workspace| {
        visual.simulate_resize(size(px(1050.), px(500.)));
        visual.update(|_, cx| cx.set_reduce_motion(true));
        click_preview_control(visual, "editor-preview-icon-source");
        wait_for_preview_key_state(visual, |window, cx| {
            workspace.read(cx).vim_reader(window, cx).is_some()
        });
        visual.simulate_keystrokes("shift-g");
        wait_for_preview_key_state(visual, |window, cx| {
            workspace
                .read(cx)
                .editor_preview_history_location(window, cx)
                .and_then(|location| location.editor_preview)
                .and_then(|preview| preview.document.position)
                .is_some_and(|position| position.block > 5)
        });
        let position = visual.update(|window, cx| {
            workspace
                .read(cx)
                .editor_preview_history_location(window, cx)
                .unwrap()
                .editor_preview
                .unwrap()
                .document
                .position
                .unwrap()
        });

        visual.simulate_keystrokes("g f");
        draw(visual);
        let caret = visual.update(|window, cx| {
            let this = workspace.read(cx);
            assert_eq!(this.active_editor_preview_mode(), EditorPreviewMode::Split);
            let caret = this
                .vim_source(window, cx)
                .unwrap()
                .editor
                .read(cx)
                .cursor();
            assert!(caret > 0);
            caret
        });
        visual.simulate_keystrokes("ctrl-o");
        wait_for_preview_key_state(visual, |window, cx| {
            let this = workspace.read(cx);
            this.active_editor_preview_mode() == EditorPreviewMode::Full
                && this
                    .editor_preview_history_location(window, cx)
                    .and_then(|location| location.editor_preview)
                    .and_then(|preview| preview.document.position)
                    .is_some_and(|restored| restored.line == position.line)
        });
        visual.simulate_keystrokes("ctrl-i");
        draw(visual);
        visual.update(|window, cx| {
            let this = workspace.read(cx);
            assert_eq!(this.active_editor_preview_mode(), EditorPreviewMode::Split);
            assert_eq!(
                this.vim_source(window, cx)
                    .unwrap()
                    .editor
                    .read(cx)
                    .cursor(),
                caret
            );
        });
    })
}

#[::core::prelude::v1::test]
fn editor_preview_file_commands_reuse_save_and_close_paths() -> anyhow::Result<()> {
    with_vim_repository(
        "guide.md",
        "# Guide\n",
        &[("other.txt", "Other")],
        |visual, workspace| {
            let path = visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .repository
                    .as_ref()
                    .unwrap()
                    .root
                    .join("guide.md")
            });
            visual.simulate_keystrokes("0 i");
            visual.simulate_input("Draft ");
            visual.simulate_keystrokes("escape");
            click_preview_control(visual, "editor-preview-icon-source");
            wait_for_preview_key_state(visual, |window, cx| {
                workspace.read(cx).vim_reader(window, cx).is_some()
            });
            visual.simulate_keystrokes(": q enter");
            draw(visual);
            visual.update(|_, cx| assert!(workspace.read(cx).tab_bar.confirming_close));
            assert_eq!(fs::read_to_string(&path).unwrap(), "# Guide\n");
            visual.simulate_keystrokes("escape");
            wait_for_preview_key_state(visual, |window, cx| {
                !workspace.read(cx).tab_bar.confirming_close
                    && workspace.read(cx).vim_reader(window, cx).is_some()
            });
            visual.simulate_keystrokes(": w enter");
            wait_for_preview_key_state(visual, |_, cx| {
                !workspace
                    .read(cx)
                    .saving
                    .contains(std::path::Path::new("guide.md"))
                    && fs::read_to_string(&path).is_ok_and(|text| text == "Draft # Guide\n")
            });

            visual.simulate_keystrokes(": w q enter");
            wait_for_preview_key_state(visual, |_, cx| workspace.read(cx).tabs.active().is_none());
            assert_eq!(fs::read_to_string(path).unwrap(), "Draft # Guide\n");
        },
    )
}

#[::core::prelude::v1::test]
fn image_preview_has_tab_navigation_and_the_close_leader() -> anyhow::Result<()> {
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48"><rect width="48" height="48" fill="teal"/></svg>"#;
    with_vim_repository(
        "picture.svg",
        svg,
        &[("other.txt", "Other")],
        |visual, workspace| {
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.keep_tab(std::path::Path::new("picture.svg"), cx);
                    this.open_file("other.txt".into(), false, window, cx);
                });
            });
            wait_for_preview_key_state(visual, |_, cx| {
                workspace.read(cx).tabs.active() == Some(std::path::Path::new("other.txt"))
            });
            visual.simulate_keystrokes("shift-h");
            draw(visual);
            click_preview_control(visual, "editor-preview-icon-source");
            wait_for_preview_key_state(visual, |window, cx| {
                workspace.read(cx).vim_image_focused(window)
            });
            visual.simulate_keystrokes("g t");
            draw(visual);
            visual.update(|_, cx| {
                assert_eq!(
                    workspace.read(cx).tabs.active(),
                    Some(std::path::Path::new("other.txt"))
                );
            });
            visual.simulate_keystrokes("shift-h");
            draw(visual);
            visual.simulate_keystrokes("space b d");
            draw(visual);
            visual.update(|_, cx| {
                assert!(
                    workspace
                        .read(cx)
                        .tabs
                        .index(std::path::Path::new("picture.svg"))
                        .is_none()
                );
            });
        },
    )
}

#[::core::prelude::v1::test]
fn file_information_uses_preview_vim_commands_and_keeps_the_status_bar() -> anyhow::Result<()> {
    use std::path::Path;

    with_vim_repository(
        "program",
        "\0binary",
        &[("other.txt", "Other")],
        |visual, workspace| {
            let binary = Path::new("program");
            let other = Path::new("other.txt");
            let wait_for_binary = |visual: &mut VisualTestContext| {
                wait_for_preview_key_state(visual, |window, cx| {
                    let this = workspace.read(cx);
                    this.active_file_information()
                        .is_some_and(|(path, _)| path == binary)
                        && this.file_information_focus.is_focused(window)
                });
            };
            wait_for_binary(visual);
            visual.simulate_resize(size(px(300.), px(220.)));
            draw(visual);
            let status = visual.debug_bounds("workspace-status").unwrap();
            let information = visual.debug_bounds("editor-file-information").unwrap();
            assert_eq!(status.size.height, px(STATUS_HEIGHT));
            assert_eq!(status.top(), information.bottom());
            assert!(visual.debug_bounds("status-file-path").is_some());
            assert!(visual.debug_bounds("status-file-read-only").is_some());
            assert!(visual.debug_bounds("status-file-encoding").is_none());
            assert!(visual.debug_bounds("status-editor-wrap").is_none());
            click_preview_control(visual, "status-vim-toggle");
            assert!(visual.debug_bounds("status-vim-icon-off").is_some());
            click_preview_control(visual, "status-vim-toggle");
            assert!(visual.debug_bounds("status-vim-icon-on").is_some());

            visual.simulate_resize(size(px(850.), px(420.)));
            draw(visual);
            visual.simulate_keystrokes("ctrl-h");
            draw(visual);
            visual.update(|window, cx| {
                assert!(workspace.read(cx).tree.tree_focus.is_focused(window))
            });
            visual.simulate_keystrokes("ctrl-l");
            wait_for_binary(visual);
            visual.simulate_keystrokes("ctrl-h");
            draw(visual);
            click_preview_control(visual, "editor-file-information");
            visual.update(|window, cx| {
                assert!(workspace.read(cx).file_information_focus.is_focused(window))
            });
            visual.simulate_keystrokes("space");
            visual.executor().advance_clock(HINT_DELAY);
            draw(visual);
            let status = visual.debug_bounds("workspace-status").unwrap();
            let leader = visual.debug_bounds("vim-leader").unwrap();
            assert_eq!(status.top() - leader.bottom(), px(8.));
            assert!(visual.debug_bounds("status-vim-pending: ␣").is_some());
            visual.simulate_keystrokes("escape");

            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.keep_tab(binary, cx);
                    this.open_file(other.to_owned(), false, window, cx);
                });
            });
            wait_for_preview_key_state(visual, |_, cx| {
                workspace.read(cx).tabs.active() == Some(other)
            });
            visual.simulate_resize(size(px(300.), px(220.)));
            draw(visual);
            click_preview_control(visual, "status-vim-toggle");
            assert!(visual.debug_bounds("status-vim-icon-off").is_some());
            click_preview_control(visual, "status-vim-toggle");
            assert!(visual.debug_bounds("status-vim-icon-on").is_some());

            visual.simulate_keystrokes("shift-h");
            wait_for_binary(visual);
            visual.simulate_keystrokes("g t");
            wait_for_preview_key_state(visual, |_, cx| {
                workspace.read(cx).tabs.active() == Some(other)
            });
            visual.simulate_keystrokes("shift-h");
            wait_for_binary(visual);
            visual.simulate_keystrokes(": w q enter");
            wait_for_binary(visual);
            visual.simulate_keystrokes(": q enter");
            wait_for_preview_key_state(visual, |_, cx| {
                let this = workspace.read(cx);
                this.tabs.index(binary).is_none() && this.tabs.active() == Some(other)
            });
            visual.simulate_keystrokes("space b d");
            wait_for_preview_key_state(visual, |_, cx| workspace.read(cx).tabs.active().is_none());
            assert!(visual.debug_bounds("workspace-status").is_some());
            assert!(visual.debug_bounds("status-vim-toggle").is_some());
            assert!(visual.debug_bounds("status-file-path").is_none());
        },
    )
}

#[::core::prelude::v1::test]
fn vim_go_from_docs_opens_source_at_the_reading_position() -> anyhow::Result<()> {
    use gpui_component::input::RopeExt as _;

    let document = (0..45)
        .map(|section| format!("## Section {section}\n\nParagraph {section}.\n\n"))
        .collect::<String>();
    with_vim_repository("guide.md", &document, &[], |visual, workspace| {
        visual.simulate_resize(size(px(1000.), px(460.)));
        visual.update(|_, cx| cx.set_reduce_motion(true));
        visual.simulate_keystrokes("space 1");
        draw(visual);
        visual.simulate_keystrokes("G g");
        visual.executor().advance_clock(HINT_DELAY);
        draw(visual);
        assert!(visual.debug_bounds("vim-go-key-g").is_some());
        assert!(visual.debug_bounds("vim-go-key-f").is_some());
        assert!(visual.debug_bounds("vim-go-key-r").is_none());
        let (origin, row) = visual.update(|_, cx| {
            let this = workspace.read(cx);
            let reader = this.doc.as_ref().unwrap().read(cx);
            let position = reader.session_position(cx).unwrap();
            let offset = position
                .line
                .map(|line| line.source_offset)
                .or(position.source_offset)
                .unwrap();
            let row = document.as_bytes()[..offset]
                .iter()
                .filter(|&&byte| byte == b'\n')
                .count();
            assert!(row > 0);
            (this.document_history_location(cx), row as u32)
        });
        visual.simulate_keystrokes("f");
        draw(visual);
        visual.update(|window, cx| {
            let this = workspace.read(cx);
            let file = this.vim_source(window, cx).unwrap();
            let editor = file.editor.read(cx);
            assert!(file.vim.mode() == source::Mode::Normal);
            assert_eq!(editor.text().offset_to_position(editor.cursor()).line, row);
        });
        visual.simulate_keystrokes("ctrl-o");
        draw(visual);
        visual.update(|window, cx| {
            let this = workspace.read(cx);
            assert!(this.vim_reader(window, cx).is_some());
            assert_eq!(this.document_history_location(cx), origin);
        });
        visual.simulate_keystrokes("ctrl-i");
        draw(visual);
        visual.update(|window, cx| {
            let file = workspace.read(cx).vim_source(window, cx).unwrap();
            let editor = file.editor.read(cx);
            assert_eq!(editor.text().offset_to_position(editor.cursor()).line, row);
        });
    })
}

#[::core::prelude::v1::test]
fn vim_find_keeps_match_count_visible_and_returns_focus() -> anyhow::Result<()> {
    with_vim_workspace("first hit\nsecond hit\nthird hit\n", |visual, workspace| {
        let editor =
            visual.update(|_, cx| workspace.read(cx).active_file().unwrap().editor.clone());
        let assert_match = |visual: &mut VisualTestContext, label, row| {
            draw(visual);
            assert!(visual.debug_bounds("find-query-field").is_some());
            visual.update(|window, cx| {
                let state = editor.read(cx);
                assert!(state.focus_handle(cx).is_focused(window));
                assert!(state.selected_range().is_empty());
                assert!(state.search_session().open);
                assert_eq!(state.search_session().matcher.label(), label);
                assert_eq!(state.cursor_position().line, row);
                assert!(
                    workspace.read(cx).active_file().unwrap().vim.mode() == source::Mode::Normal
                );
            });
        };
        visual.update(|window, _| window.activate_window());
        draw(visual);
        visual.update(|window, cx| {
            assert!(window.is_window_active());
            window.dispatch_keystroke(Keystroke::parse("/").unwrap(), cx);
        });
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let field = visual.debug_bounds("find-query-field").unwrap();
        visual.update(|window, cx| {
            let field = field.scale(window.scale_factor());
            assert!(
                window.painted_quads().iter().any(|quad| {
                    field.contains(&quad.bounds.center())
                        && quad.content_mask.bounds.contains(&quad.bounds.center())
                        && quad.bounds.size.width == px(2.).scale(window.scale_factor())
                        && quad.background.as_solid() == Some(cx.theme().caret)
                }),
                "the first frame of Vim Find paints the input caret"
            );
        });
        visual.simulate_input("hit");
        visual.simulate_keystrokes("enter");
        assert_match(visual, "1/3", 0);
        visual.simulate_keystrokes("2 n");
        assert_match(visual, "3/3", 2);
        visual.simulate_keystrokes("n");
        assert_match(visual, "1/3", 0);
        visual.simulate_keystrokes("shift-n");
        assert_match(visual, "3/3", 2);
        visual.simulate_keystrokes("?");
        draw(visual);
        visual.simulate_keystrokes("enter");
        assert_match(visual, "2/3", 1);
        visual.simulate_keystrokes("/");
        draw(visual);
        visual.simulate_input("missing");
        visual.simulate_keystrokes("escape");
        draw(visual);
        assert!(visual.debug_bounds("find-query-field").is_none());
        visual.update(|window, cx| {
            let state = editor.read(cx);
            assert!(state.focus_handle(cx).is_focused(window));
            assert_eq!(state.search_session().query, "hit");
            assert_eq!(state.cursor_position().line, 1);
        });
        visual.simulate_keystrokes("/");
        draw(visual);
        visual.simulate_keystrokes("enter escape");
        draw(visual);
        assert!(visual.debug_bounds("find-query-field").is_none());
        visual.update(|_, cx| assert_eq!(editor.read(cx).cursor_position().line, 2));
    })
}

#[::core::prelude::v1::test]
fn vim_word_search_uses_whole_words_and_the_source_history() -> anyhow::Result<()> {
    with_vim_workspace(
        "alpha_beta xalpha_beta
ALPHA_BETA alpha_beta2
alpha_beta
name $item
name $item
",
        |visual, workspace| {
            let check = |visual: &mut VisualTestContext, keys, row, col, query, label| {
                visual.simulate_keystrokes(keys);
                draw(visual);
                visual.update(|window, cx| {
                    let workspace = workspace.read(cx);
                    assert!(!workspace.repository_overlay_open());
                    let file = workspace.active_file().unwrap();
                    let editor = file.editor.read(cx);
                    assert!(editor.focus_handle(cx).is_focused(window));
                    assert!(file.vim.mode() == source::Mode::Normal);
                    assert!(editor.selected_range().is_empty());
                    let position = editor.cursor_position();
                    assert_eq!((position.line, position.character), (row, col));
                    assert_eq!(editor.search_session().query, query);
                    assert_eq!(editor.search_session().matcher.label(), label);
                });
            };
            check(visual, "l l #", 2, 0, "alpha_beta", "3/3");
            check(visual, "ctrl-o", 0, 2, "alpha_beta", "3/3");
            check(visual, "ctrl-i", 2, 0, "alpha_beta", "3/3");
            check(visual, "* n", 1, 0, "alpha_beta", "2/3");
            check(visual, "2 #", 2, 0, "ALPHA_BETA", "3/3");
            check(visual, "4 g g 6 l *", 4, 5, "$item", "2/2");
        },
    )
}

#[::core::prelude::v1::test]
fn vim_document_find_returns_focus_without_dismissing() -> anyhow::Result<()> {
    let document = (0..40)
        .map(|index| {
            if index == 12 || index == 28 {
                "target\n\n".to_owned()
            } else {
                format!("Paragraph {index}.\n\n")
            }
        })
        .collect::<String>();
    with_vim_repository("README.md", &document, &[], |visual, workspace| {
        visual.simulate_keystrokes("space 1");
        draw(visual);
        for _ in 0..40 {
            if visual.update(|_, cx| workspace.read(cx).doc.is_some()) {
                break;
            }
            visual.executor().advance_clock(Duration::from_millis(25));
            draw(visual);
        }
        let reader = visual.update(|_, cx| workspace.read(cx).doc.as_ref().unwrap().clone());
        visual.simulate_keystrokes("/");
        draw(visual);
        visual.simulate_input("target");
        visual.simulate_keystrokes("enter");
        draw(visual);
        assert!(visual.debug_bounds("find-query-field").is_some());
        visual.update(|window, cx| assert!(reader.read(cx).content_focused(window, cx)));
        crate::workspace::finish_scroll_navigation(visual);
        let first = visual.update(|_, cx| reader.read(cx).session_position(cx).unwrap());
        visual.simulate_keystrokes("n");
        crate::workspace::finish_scroll_navigation(visual);
        let next = visual.update(|_, cx| reader.read(cx).session_position(cx).unwrap());
        assert!(next.block > first.block);
        visual.simulate_keystrokes("/");
        draw(visual);
        visual.simulate_input("Paragraph 2.");
        visual.simulate_keystrokes("escape");
        draw(visual);
        assert!(visual.debug_bounds("find-query-field").is_none());
        visual.update(|window, cx| {
            assert!(reader.read(cx).content_focused(window, cx));
            assert_eq!(
                reader.read(cx).session_position(cx).unwrap().block,
                next.block
            );
        });
    })
}

#[::core::prelude::v1::test]
fn vim_copies_the_visual_head_line_and_shows_only_window_feedback() -> anyhow::Result<()> {
    with_vim_repository(
        "src/example.txt",
        "one\ntwo\nthree\nfour\n",
        &[],
        |visual, workspace| {
            visual.simulate_keystrokes("shift-v j");
            draw(visual);
            let selection = visual.read(|cx| {
                workspace
                    .read(cx)
                    .active_file()
                    .unwrap()
                    .editor
                    .read(cx)
                    .selected_range()
            });
            visual.simulate_keystrokes("space c");
            visual.executor().advance_clock(Duration::from_millis(300));
            draw(visual);
            assert!(visual.debug_bounds("vim-leader-key-y").is_some());
            visual.simulate_keystrokes("y");
            draw(visual);
            assert_eq!(
                visual
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("src/example.txt:2"),
            );
            visual.update(|window, cx| {
                let file = workspace.read(cx).active_file().unwrap();
                let editor = file.editor.read(cx);
                assert!(editor.focus_handle(cx).is_focused(window));
                assert_eq!(editor.selected_range(), selection);
                assert!(file.vim.mode().visual());
                assert_eq!(window.notifications(cx).len(), 1);
            });
            visual.simulate_keystrokes("o space c y");
            draw(visual);
            assert_eq!(
                visual
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("src/example.txt:1"),
            );
            visual.update(|window, cx| assert_eq!(window.notifications(cx).len(), 1));
            assert!(visual.debug_bounds("messages-unread-dot").is_none());
            let messages = visual.debug_bounds("open-messages").unwrap().center();
            visual.simulate_click(messages, Modifiers::none());
            draw(visual);
            assert!(visual.debug_bounds("messages-panel").is_some());
            assert!(visual.debug_bounds("message-row").is_none());
        },
    )
}

#[::core::prelude::v1::test]
fn code_screenshot_menu_and_vim_copy_png_with_transient_feedback() -> anyhow::Result<()> {
    use gpui::{ClipboardEntry, ImageFormat, MouseButton};

    with_vim_repository(
        "src/example.rs",
        "fn example() {\n\tlet label = \"中文\";\n}\n",
        &[],
        |visual, workspace| {
            let image = |visual: &VisualTestContext| {
                let item = visual.read_from_clipboard().expect("clipboard data");
                let [ClipboardEntry::Image(image)] = item.entries() else {
                    panic!("Expected a clipboard image");
                };
                assert_eq!(image.format, ImageFormat::Png);
                image::load_from_memory_with_format(image.bytes(), image::ImageFormat::Png)
                    .unwrap()
                    .to_rgba8()
            };
            visual.simulate_scale_factor_change(1.);
            visual.update(|_, cx| cx.set_reduce_motion(true));
            visual.simulate_keystrokes("shift-v j");
            draw(visual);
            let (point, selection) = visual.read(|cx| {
                let editor = workspace.read(cx).active_file().unwrap().editor.read(cx);
                (
                    editor.range_to_bounds(&(3..7)).unwrap().center(),
                    editor.selected_range(),
                )
            });
            let open_menu = |visual: &mut VisualTestContext| {
                visual.simulate_mouse_down(point, MouseButton::Right, Modifiers::none());
                visual.simulate_mouse_up(point, MouseButton::Right, Modifiers::none());
                draw(visual);
                assert!(visual.debug_bounds("popup-menu-surface").is_some());
            };
            open_menu(visual);
            visual.simulate_keystrokes("up up enter");
            draw(visual);
            assert_eq!(
                visual
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("src/example.rs:1"),
            );
            open_menu(visual);
            visual.simulate_keystrokes("up enter");
            draw(visual);
            let menu_image = image(visual);
            assert!(
                menu_image
                    .pixels()
                    .any(|pixel| pixel != menu_image.get_pixel(0, 0))
            );

            visual.simulate_keystrokes("space c");
            visual.executor().advance_clock(Duration::from_millis(300));
            draw(visual);
            assert!(visual.debug_bounds("vim-leader-key-s").is_some());
            visual.simulate_keystrokes("s");
            assert_eq!(menu_image, image(visual));
            visual.update(|window, cx| {
                let file = workspace.read(cx).active_file().unwrap();
                let editor = file.editor.read(cx);
                assert!(editor.focus_handle(cx).is_focused(window));
                assert_eq!(editor.selected_range(), selection);
                assert_eq!(file.vim.mode(), source::Mode::VisualLine);
                assert_eq!(window.notifications(cx).len(), 1);
            });

            visual.simulate_scale_factor_change(1.5);
            visual.update(|window, cx| window.set_ui_scale(1.25, cx));
            draw(visual);
            visual.simulate_keystrokes("space c s");
            let scaled = image(visual);
            for (small, large) in [
                (menu_image.width(), scaled.width()),
                (menu_image.height(), scaled.height()),
            ] {
                assert!((large as f32 - small as f32 * 1.875).abs() < 2.);
            }
            if let Some(path) = std::env::var_os("STROLL_CODE_SCREENSHOT_TEST_OUTPUT") {
                scaled.save(path).unwrap();
            }

            visual.simulate_keystrokes("escape space c s");
            assert_eq!(scaled, image(visual));
            visual.simulate_scale_factor_change(1.);
            visual.update(|window, cx| window.set_ui_scale(1., cx));
            draw(visual);
            open_menu(visual);
            visual.simulate_keystrokes("up enter");
            draw(visual);
            assert_eq!(
                visual
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("src/example.rs:1"),
            );
            assert!(visual.debug_bounds("messages-unread-dot").is_none());
            let messages = visual.debug_bounds("open-messages").unwrap().center();
            visual.simulate_click(messages, Modifiers::none());
            draw(visual);
            assert!(visual.debug_bounds("messages-panel").is_some());
            assert!(visual.debug_bounds("message-row").is_none());
        },
    )
}

#[::core::prelude::v1::test]
fn vim_yank_highlights_the_copied_range_until_its_own_timer_expires() -> anyhow::Result<()> {
    with_vim_workspace(
        "one
two
three
",
        |visual, workspace| {
            let ranges = |visual: &mut VisualTestContext| {
                visual.update(|_, cx| {
                    workspace
                        .read(cx)
                        .active_file()
                        .unwrap()
                        .vim
                        .yank_highlight_ranges(cx)
                })
            };
            visual.simulate_keystrokes("y");
            draw(visual);
            assert!(ranges(visual).is_empty());
            visual.simulate_keystrokes("y");
            draw(visual);
            assert_eq!(ranges(visual), vec![0..4]);

            visual.executor().advance_clock(Duration::from_millis(100));
            visual.simulate_keystrokes("j 2 y y");
            draw(visual);
            assert_eq!(ranges(visual), vec![4..14]);
            visual.executor().advance_clock(Duration::from_millis(100));
            draw(visual);
            assert_eq!(ranges(visual), vec![4..14]);
            visual.executor().advance_clock(Duration::from_millis(90));
            draw(visual);
            assert!(ranges(visual).is_empty());

            visual.simulate_keystrokes("v l y");
            draw(visual);
            assert_eq!(ranges(visual), vec![4..6]);
        },
    )
}

#[::core::prelude::v1::test]
fn vim_indent_supports_operators_visual_blocks_and_undo() -> anyhow::Result<()> {
    let text = "a\n b\nc\n\nd\n";
    with_vim_workspace(text, |visual, workspace| {
        let width = visual.update(|_, cx| {
            workspace
                .read(cx)
                .active_file()
                .unwrap()
                .editor
                .read(cx)
                .tab_width()
        });
        let indent = " ".repeat(width);
        let shifted = format!("{indent}a\n{indent} b\nc\n\nd\n");
        assert_source(visual, workspace, "2 > >", &[], (0, width as u32), &shifted);
        assert_source(visual, workspace, "u", &[], (0, 0), text);
        assert_source(visual, workspace, "> j", &[], (0, width as u32), &shifted);
        assert_source(
            visual,
            workspace,
            "< <",
            &[],
            (0, 0),
            &format!("a\n{indent} b\nc\n\nd\n"),
        );
        assert_source(visual, workspace, "j .", &[], (1, 1), text);
        assert_source(
            visual,
            workspace,
            "g g shift-v 2 j 2 >",
            &[],
            (0, (2 * width) as u32),
            &format!("{indent}{indent}a\n{indent}{indent} b\n{indent}{indent}c\n\nd\n"),
        );
        visual.simulate_keystrokes("u");
        draw(visual);
        visual.update(|_, cx| {
            assert_eq!(
                workspace
                    .read(cx)
                    .active_file()
                    .unwrap()
                    .editor
                    .read(cx)
                    .value(),
                text
            );
        });
        reset_editor(visual, workspace, "abcd\nab cd\na\n  ab\n");
        let shifted = format!("ab{indent}cd\nab{indent} cd\na\n  {indent}ab\n");
        assert_source(
            visual,
            workspace,
            "g g 0 2 l ctrl-v 3 j >",
            &[],
            (0, 2),
            &shifted,
        );
        assert_source(
            visual,
            workspace,
            "ctrl-v 3 j <",
            &[],
            (0, 2),
            "abcd\nab cd\na\n  ab\n",
        );
    })
}

#[::core::prelude::v1::test]
fn vim_visual_head_and_repeated_edits_follow_inclusive_ranges() -> anyhow::Result<()> {
    let text = "one two three four\n";
    with_vim_workspace(text, |visual, workspace| {
        assert_source(visual, workspace, "v e", &["one"], (0, 2), text);
        assert_source(visual, workspace, "o", &["one"], (0, 0), text);
        assert_source(visual, workspace, "x", &[], (0, 0), " two three four\n");
        assert_source(visual, workspace, "u", &[], (0, 0), text);
        assert_source(visual, workspace, "0 v w", &["one t"], (0, 4), text);
        assert!(
            visual
                .debug_bounds("status-file-position: Ln 1:5")
                .is_some()
        );
        assert_source(
            visual,
            workspace,
            "escape 0 shift-v",
            &["one two three four\n"],
            (0, 0),
            text,
        );
        visual.simulate_keystrokes("escape");
        visual
            .update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("PASTE".into())));
        assert_source(
            visual,
            workspace,
            "0 v e p",
            &[],
            (0, 4),
            "PASTE two three four\n",
        );
        reset_editor(visual, workspace, text);
        assert_source(
            visual,
            workspace,
            "v e d w .",
            &[],
            (0, 1),
            "  three four\n",
        );
        reset_editor(visual, workspace, text);
        assert_source(
            visual,
            workspace,
            "2 d i w",
            &[],
            (0, 0),
            "two three four\n",
        );
        reset_editor(visual, workspace, "one\ntwo\n");
        assert_source(visual, workspace, "d w", &[], (0, 0), "\ntwo\n");
        reset_editor(visual, workspace, text);
        visual.simulate_keystrokes("l l c w");
        visual.simulate_input("a");
        assert_source(
            visual,
            workspace,
            "escape",
            &[],
            (0, 2),
            "ona two three four\n",
        );
        reset_editor(visual, workspace, "  one\n  two\nthree\n");
        visual.simulate_keystrokes("c c");
        visual.simulate_input("a");
        assert_source(
            visual,
            workspace,
            "escape j .",
            &[],
            (1, 2),
            "  a\n  a\nthree\n",
        );
        reset_editor(visual, workspace, text);
        visual.simulate_keystrokes("2 i");
        visual.simulate_input("x");
        assert_source(
            visual,
            workspace,
            "escape",
            &[],
            (0, 1),
            "xxone two three four\n",
        );
        reset_editor(visual, workspace, text);
        visual.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("P".into())));
        assert_source(
            visual,
            workspace,
            "2 p",
            &[],
            (0, 2),
            "oPPne two three four\n",
        );
        reset_editor(visual, workspace, "123456\nx\n123456\n");
        assert_source(
            visual,
            workspace,
            "4 l 1 j 1 j",
            &[],
            (2, 4),
            "123456\nx\n123456\n",
        );
        reset_editor(visual, workspace, "a:x:y:z\n");
        assert_source(visual, workspace, "t : ;", &[], (0, 2), "a:x:y:z\n");
    })
}

#[::core::prelude::v1::test]
fn vim_shift_insert_pastes_from_the_system_clipboard() -> anyhow::Result<()> {
    let text = "one two\n";
    with_vim_workspace(text, |visual, workspace| {
        visual.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("XYZ".into())));
        assert_source(
            visual,
            workspace,
            "l shift-insert",
            &[],
            (0, 3),
            "oXYZne two\n",
        );
        assert!(visual.debug_bounds("status-vim-mode: NORMAL").is_some());

        reset_editor(visual, workspace, text);
        assert_source(
            visual,
            workspace,
            "l i shift-insert",
            &[],
            (0, 4),
            "oXYZne two\n",
        );
        assert!(visual.debug_bounds("status-vim-mode: INSERT").is_some());
        assert_source(visual, workspace, "escape u", &[], (0, 1), text);

        assert_source(
            visual,
            workspace,
            "0 v e shift-insert",
            &[],
            (0, 2),
            "XYZ two\n",
        );
        assert!(visual.debug_bounds("status-vim-mode: NORMAL").is_some());
    })
}

#[::core::prelude::v1::test]
fn vim_escape_after_editing_across_unicode_boundaries_in_a_standalone_file() -> anyhow::Result<()> {
    let fixture = tempfile::tempdir()?;
    let path = fixture.path().join("standalone.txt");
    let config = fixture.path().join("config.toml");
    fs::write(&path, "az\n")?;
    fs::write(
        &config,
        "[keyboard]\nvim_mode = true\n[lsp]\nenabled = false\n",
    )?;
    let store = Arc::new(Store::new(fixture.path().join("state"))?);
    let config = ConfigFile::load(Some(config));
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    app.update(gpui_component::init);
    let handle = app.update(|cx| {
        Workspace::open_standalone_files(store, config, vec![path], None, None, true, cx)
    })?;
    let workspace = app.update_window(handle, |root, _, cx| {
        root.downcast::<Root>()
            .unwrap()
            .read(cx)
            .view()
            .clone()
            .downcast::<Workspace>()
            .unwrap()
    })?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    draw(&mut visual);

    for glyph in ["é", "中", "🙂", "👩‍💻"] {
        visual.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(glyph.into())));
        for (original, keys, expected, cursor) in [
            (
                "az\n".to_owned(),
                "i delete shift-insert",
                format!("{glyph}z\n"),
                0,
            ),
            (
                format!("a{glyph}z\n"),
                "a backspace right x",
                format!("{glyph}xz\n"),
                glyph.len(),
            ),
        ] {
            reset_editor(&mut visual, &workspace, &original);
            visual.simulate_keystrokes(keys);
            visual.update(|_, cx| {
                let file = workspace.read(cx).active_file().unwrap();
                assert!(file.vim.mode() == source::Mode::Insert, "{keys}");
                assert_eq!(file.editor.read(cx).value().as_str(), expected, "{keys}");
            });
            visual.simulate_keystrokes("escape escape");
            draw(&mut visual);
            visual.update(|_, cx| {
                let file = workspace.read(cx).active_file().unwrap();
                let editor = file.editor.read(cx);
                assert!(file.vim.mode() == source::Mode::Normal, "{keys}");
                assert_eq!(editor.value().as_str(), expected, "{keys}");
                assert_eq!(editor.cursor(), cursor, "{keys}");
            });
        }
    }
    Ok(())
}

#[::core::prelude::v1::test]
fn vim_ctrl_v_selects_and_edits_rectangles() -> anyhow::Result<()> {
    let text = "abcd\nxy\n1234\nlonger\n";
    with_vim_workspace(text, |visual, workspace| {
        visual
            .update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("PASTE".into())));
        assert_source(
            visual,
            workspace,
            "l ctrl-v l j j",
            &["bc", "y", "23"],
            (2, 2),
            text,
        );
        assert!(visual.debug_bounds("status-vim-mode: V-BLOCK").is_some());
        assert_source(visual, workspace, "o", &["bc", "y", "23"], (0, 1), text);
        assert_source(visual, workspace, "d", &[], (0, 1), "ad\nx\n14\nlonger\n");
        assert_source(
            visual,
            workspace,
            "p",
            &[],
            (0, 2),
            "adbc\nx y\n1423\nlonger\n",
        );

        reset_editor(visual, workspace, text);
        visual.simulate_keystrokes("l ctrl-v l 2 j shift-i");
        visual.simulate_input("!");
        assert_source(
            visual,
            workspace,
            "escape",
            &[],
            (0, 1),
            "a!bcd\nx!y\n1!234\nlonger\n",
        );
        assert_source(visual, workspace, "u", &[], (0, 1), text);
        reset_editor(visual, workspace, text);
        visual.simulate_keystrokes("l ctrl-v l 2 j shift-a");
        visual.simulate_input("!");
        assert_source(
            visual,
            workspace,
            "escape",
            &[],
            (0, 1),
            "abc!d\nxy !\n123!4\nlonger\n",
        );
        reset_editor(visual, workspace, text);
        visual.simulate_keystrokes("l ctrl-v $ 2 j shift-a");
        visual.simulate_input("!");
        assert_source(
            visual,
            workspace,
            "escape",
            &[],
            (0, 1),
            "abcd!\nxy!\n1234!\nlonger\n",
        );
        reset_editor(visual, workspace, text);
        visual.simulate_keystrokes("l ctrl-v l 2 j c");
        visual.simulate_input("!");
        assert_source(
            visual,
            workspace,
            "escape",
            &[],
            (0, 1),
            "a!d\nx!\n1!4\nlonger\n",
        );
        assert_source(visual, workspace, "u", &[], (0, 1), text);

        reset_editor(visual, workspace, "abcd\nx\n1234\n");
        assert_source(
            visual,
            workspace,
            "2 l ctrl-v l 2 j shift-a escape",
            &[],
            (0, 2),
            "abcd\nx\n1234\n",
        );
        visual.simulate_keystrokes("ctrl-v l 2 j shift-i");
        visual.simulate_input("!");
        assert_source(
            visual,
            workspace,
            "escape",
            &[],
            (0, 2),
            "ab!cd\nx\n12!34\n",
        );
        reset_editor(visual, workspace, text);
        visual.simulate_keystrokes("l ctrl-v l 2 j y");
        assert_source(
            visual,
            workspace,
            "4 shift-g p",
            &[],
            (3, 1),
            "abcd\nxy\n1234\nlbconger\n y\n 23\n",
        );

        let display_columns = "abcd\n\tX\n界ab\n";
        reset_editor(visual, workspace, display_columns);
        visual.update(|_, cx| {
            let editor = workspace.read(cx).active_file().unwrap().editor.clone();
            editor.update(cx, |editor, cx| {
                editor.set_tab_size(
                    gpui_base::input::TabSize {
                        tab_size: 4,
                        hard_tabs: true,
                    },
                    cx,
                )
            });
        });
        assert_source(
            visual,
            workspace,
            "l ctrl-v l 2 j",
            &["bc", "\t", "界a"],
            (2, 1),
            display_columns,
        );
        assert_source(visual, workspace, "y", &[], (0, 1), display_columns);
        visual.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().unwrap(),
                "bc\n  \n a"
            )
        });
        assert_source(
            visual,
            workspace,
            "l ctrl-v h 2 j d",
            &[],
            (0, 1),
            "ad\n  X\n b\n",
        );

        reset_editor(visual, workspace, text);
        visual.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("!".into())));
        assert_source(
            visual,
            workspace,
            "l ctrl-v l 2 j p",
            &[],
            (0, 1),
            "a!d\nx!\n1!4\nlonger\n",
        );
        reset_editor(visual, workspace, "a\n\n");
        visual.simulate_keystrokes("i");
        visual.simulate_keystrokes("ctrl-v");
        draw(visual);
        visual.update(|_, cx| {
            assert!(workspace.read(cx).active_file().unwrap().vim.mode() == source::Mode::Insert);
        });
    })
}

#[::core::prelude::v1::test]
fn vim_substitute_uses_change_ranges_and_history() -> anyhow::Result<()> {
    let text = "one two\n  three\nfour\n";
    with_vim_workspace(text, |visual, workspace| {
        visual.simulate_keystrokes("3 s");
        visual.simulate_input("X");
        assert_source(
            visual,
            workspace,
            "escape",
            &[],
            (0, 0),
            "X two\n  three\nfour\n",
        );
        assert_source(
            visual,
            workspace,
            "w .",
            &[],
            (0, 2),
            "X X\n  three\nfour\n",
        );
        assert_source(visual, workspace, "u u 0", &[], (0, 0), text);

        visual.simulate_keystrokes("v e s");
        visual.simulate_input("Y");
        assert_source(
            visual,
            workspace,
            "escape",
            &[],
            (0, 0),
            "Y two\n  three\nfour\n",
        );

        reset_editor(visual, workspace, "  one\n  two\n  three\n  four\n");
        visual.simulate_keystrokes("2 shift-s");
        visual.simulate_input("Z");
        assert_source(
            visual,
            workspace,
            "escape",
            &[],
            (0, 2),
            "  Z\n  three\n  four\n",
        );
        assert_source(visual, workspace, "j .", &[], (1, 2), "  Z\n  Z\n");
        assert_source(
            visual,
            workspace,
            "u u 0",
            &[],
            (0, 0),
            "  one\n  two\n  three\n  four\n",
        );
    })
}

#[::core::prelude::v1::test]
fn vim_toggle_case_uses_grapheme_counts_and_repeats_at_the_caret() -> anyhow::Result<()> {
    let text = "aB--cd\né\u{301}ßz\n";
    let toggled = "Ab--cd\né\u{301}ßz\n";
    with_vim_workspace(text, |visual, workspace| {
        assert_source(visual, workspace, "2 ~", &[], (0, 2), toggled);
        assert_source(visual, workspace, ".", &[], (0, 4), toggled);
        assert_source(visual, workspace, ".", &[], (0, 5), "Ab--CD\né\u{301}ßz\n");
        assert_source(visual, workspace, "u 0", &[], (0, 0), toggled);
        assert_source(
            visual,
            workspace,
            "j 0 9 ~",
            &[],
            (1, 4),
            "Ab--cd\nÉ\u{301}SSZ\n",
        );
        assert_source(visual, workspace, "u 0", &[], (1, 0), toggled);

        reset_editor(visual, workspace, "a-bcd\n");
        assert_source(visual, workspace, "x ~ .", &[], (0, 2), "-Bcd\n");
    })
}

#[::core::prelude::v1::test]
fn vim_surround_join_replace_and_match_integrate_with_undo_and_repeat() -> anyhow::Result<()> {
    let text = "one two\n  three\nfour\n";
    with_vim_workspace(text, |visual, workspace| {
        assert_source(
            visual,
            workspace,
            "y s i w )",
            &[],
            (0, 0),
            "(one) two\n  three\nfour\n",
        );
        assert_source(
            visual,
            workspace,
            "3 w .",
            &[],
            (0, 6),
            "(one) (two)\n  three\nfour\n",
        );
        assert_source(
            visual,
            workspace,
            "c s ) ]",
            &[],
            (0, 6),
            "(one) [two]\n  three\nfour\n",
        );
        assert_source(
            visual,
            workspace,
            "d s ]",
            &[],
            (0, 6),
            "(one) two\n  three\nfour\n",
        );
        assert_source(
            visual,
            workspace,
            "u",
            &[],
            (0, 6),
            "(one) [two]\n  three\nfour\n",
        );
        reset_editor(visual, workspace, text);
        assert_source(
            visual,
            workspace,
            "j y s s (",
            &[],
            (1, 2),
            "one two\n  ( three )\nfour\n",
        );
        reset_editor(visual, workspace, text);
        assert_source(
            visual,
            workspace,
            "v e shift-s \"",
            &[],
            (0, 0),
            "\"one\" two\n  three\nfour\n",
        );
        reset_editor(visual, workspace, text);
        assert_source(
            visual,
            workspace,
            "shift-j",
            &[],
            (0, 7),
            "one two three\nfour\n",
        );
        assert_source(visual, workspace, "u", &[], (0, 0), text);
        assert_source(
            visual,
            workspace,
            "g shift-j",
            &[],
            (0, 7),
            "one two  three\nfour\n",
        );
        reset_editor(visual, workspace, text);
        assert_source(
            visual,
            workspace,
            "shift-v j shift-j",
            &[],
            (0, 7),
            "one two three\nfour\n",
        );
        reset_editor(visual, workspace, text);
        assert_source(
            visual,
            workspace,
            "2 r x",
            &[],
            (0, 1),
            "xxe two\n  three\nfour\n",
        );
        reset_editor(visual, workspace, "(one [two])\n");
        assert_source(visual, workspace, "%", &[], (0, 10), "(one [two])\n");
        assert_source(visual, workspace, "%", &[], (0, 0), "(one [two])\n");
        assert_source(visual, workspace, "d %", &[], (0, 0), "\n");
    })
}

#[::core::prelude::v1::test]
fn vim_multiline_surround_delete_lands_on_the_surviving_body() -> anyhow::Result<()> {
    with_vim_workspace("", |visual, workspace| {
        for newline in ["\n", "\r\n"] {
            let original = ["  {", "    alpha beta", "  }", "  after"].join(newline);
            for (key, body) in [("{", "alpha beta"), ("}", "    alpha beta")] {
                let edited = [body, "  after"].join(newline);
                reset_editor(visual, workspace, &original);
                assert_source(visual, workspace, "j f b", &[], (1, 10), &original);
                assert_source(
                    visual,
                    workspace,
                    &format!("d s {key}"),
                    &[],
                    (0, 0),
                    &edited,
                );
                assert_source(visual, workspace, "u", &[], (1, 10), &original);
                assert_source(visual, workspace, "ctrl-r", &[], (0, 0), &edited);
            }
        }

        reset_editor(visual, workspace, "{\n alpha\n}\n\n{\n beta\n}");
        assert_source(
            visual,
            workspace,
            "j d s {",
            &[],
            (0, 0),
            "alpha\n\n{\n beta\n}",
        );
        assert_source(
            visual,
            workspace,
            "shift-g k ^ .",
            &[],
            (2, 0),
            "alpha\n\nbeta",
        );
        reset_editor(visual, workspace, "{\n   \n}\nnext");
        assert_source(visual, workspace, "j d s {", &[], (0, 0), "\nnext");
    })
}

#[::core::prelude::v1::test]
fn vim_redo_restores_the_completed_command_caret() -> anyhow::Result<()> {
    with_vim_workspace("", |visual, workspace| {
        for (original, start, before, keys, after, edited) in [
            ("abcde", "0", (0, 0), "2 r shift-x", (0, 1), "XXcde"),
            (
                "abc def\nnext",
                "w",
                (0, 4),
                "shift-d",
                (0, 3),
                "abc \nnext",
            ),
            (
                "first\n  a\n  b\n",
                "j ^",
                (1, 2),
                "d d",
                (1, 2),
                "first\n  b\n",
            ),
            (
                "pre alpha beta",
                "w l",
                (0, 5),
                "c i w x y escape",
                (0, 5),
                "pre xy beta",
            ),
            ("abcde", "0", (0, 0), "y l p", (0, 1), "aabcde"),
            (
                "abc\n  def\nxyz",
                "0",
                (0, 0),
                "shift-j",
                (0, 3),
                "abc def\nxyz",
            ),
            (
                "pre { alpha beta } end",
                "f b",
                (0, 12),
                "d s {",
                (0, 4),
                "pre alpha beta end",
            ),
            (
                "pre (alpha beta) end",
                "f b",
                (0, 11),
                "c s ) ]",
                (0, 4),
                "pre [alpha beta] end",
            ),
            (
                "pre alpha beta",
                "w l",
                (0, 5),
                "y s i w ]",
                (0, 4),
                "pre [alpha] beta",
            ),
        ] {
            reset_editor(visual, workspace, original);
            assert_source(visual, workspace, start, &[], before, original);
            assert_source(visual, workspace, keys, &[], after, edited);
            assert_source(visual, workspace, "u", &[], before, original);
            assert_source(visual, workspace, "ctrl-r", &[], after, edited);
        }

        reset_editor(visual, workspace, "abcde");
        assert_source(
            visual,
            workspace,
            "2 r shift-x u ctrl-r x",
            &[],
            (0, 1),
            "Xcde",
        );
    })
}

#[::core::prelude::v1::test]
fn vim_text_only_history_restores_the_caret_to_the_first_edit() -> anyhow::Result<()> {
    let original = "prefix abc suffix";
    let edited = "prefix XXc suffix";
    with_vim_workspace(original, |visual, workspace| {
        assert_source(visual, workspace, "w 2 r shift-x", &[], (0, 8), edited);
        let (editor, snapshot) = visual.update(|_, cx| {
            let editor = workspace.read(cx).active_file().unwrap().editor.clone();
            let snapshot = editor.read(cx).edit_history_snapshot().unwrap().unwrap();
            (editor, snapshot)
        });
        reset_editor(visual, workspace, edited);
        visual.update(|_, cx| {
            editor.update(cx, |editor, _| {
                editor.restore_edit_history(&snapshot).unwrap()
            });
        });
        assert_source(visual, workspace, "u", &[], (0, 7), original);
        assert_source(visual, workspace, "ctrl-r", &[], (0, 7), edited);
    })
}

#[::core::prelude::v1::test]
fn vim_marks_follow_surviving_text_through_edits_and_history() -> anyhow::Result<()> {
    with_vim_workspace("abc def ghi", |visual, workspace| {
        assert_source(visual, workspace, "f g m a 0 d w", &[], (0, 0), "def ghi");
        assert_source(visual, workspace, "` a", &[], (0, 4), "def ghi");
        assert_source(visual, workspace, "u ` a", &[], (0, 8), "abc def ghi");
        assert_source(visual, workspace, "ctrl-r ` a", &[], (0, 4), "def ghi");

        reset_editor(visual, workspace, "aaaaa");
        assert_source(visual, workspace, "$ m a 0 x ` a", &[], (0, 3), "aaaa");
        assert_source(visual, workspace, "u ` a", &[], (0, 4), "aaaaa");

        reset_editor(visual, workspace, "pre {  alpha beta  } post");
        assert_source(
            visual,
            workspace,
            "f b m a d s { ` a",
            &[],
            (0, 10),
            "pre alpha beta post",
        );
        assert_source(
            visual,
            workspace,
            "u ` a",
            &[],
            (0, 13),
            "pre {  alpha beta  } post",
        );
        assert_source(
            visual,
            workspace,
            "ctrl-r ` a",
            &[],
            (0, 10),
            "pre alpha beta post",
        );

        reset_editor(visual, workspace, "alpha beta");
        assert_source(
            visual,
            workspace,
            "2 l m a y s i w ( ` a",
            &[],
            (0, 4),
            "( alpha ) beta",
        );
        assert_source(
            visual,
            workspace,
            "c s ( ] ` a",
            &[],
            (0, 3),
            "[alpha] beta",
        );
        assert_source(visual, workspace, "u ` a", &[], (0, 4), "( alpha ) beta");
    })
}

#[::core::prelude::v1::test]
fn vim_gv_reselects_the_edited_range_with_its_original_direction() -> anyhow::Result<()> {
    with_vim_workspace("one two three", |visual, workspace| {
        assert_source(
            visual,
            workspace,
            "w v e shift-s ) g v",
            &["(two)"],
            (0, 8),
            "one (two) three",
        );
        assert_source(
            visual,
            workspace,
            "escape u g v",
            &["two"],
            (0, 6),
            "one two three",
        );
        assert_source(
            visual,
            workspace,
            "escape ctrl-r g v",
            &["(two)"],
            (0, 8),
            "one (two) three",
        );

        reset_editor(visual, workspace, "one two three");
        assert_source(
            visual,
            workspace,
            "w e v b shift-s ) g v",
            &["(two)"],
            (0, 4),
            "one (two) three",
        );
        assert_source(
            visual,
            workspace,
            "o",
            &["(two)"],
            (0, 8),
            "one (two) three",
        );

        reset_editor(visual, workspace, "aßz tail");
        assert_source(
            visual,
            workspace,
            "v e shift-u g v",
            &["ASSZ"],
            (0, 3),
            "ASSZ tail",
        );

        reset_editor(visual, workspace, "one\ntwo\nend");
        let indent = visual.update(|_, cx| {
            " ".repeat(
                workspace
                    .read(cx)
                    .active_file()
                    .unwrap()
                    .editor
                    .read(cx)
                    .tab_width(),
            )
        });
        let wrapped_selection = format!("(\n{indent}one\n{indent}two\n)\n");
        let wrapped_buffer = format!("{wrapped_selection}end");
        assert_source(
            visual,
            workspace,
            "shift-v j shift-s ) g v",
            &[&wrapped_selection],
            (3, 0),
            &wrapped_buffer,
        );
    })
}

#[::core::prelude::v1::test]
fn vim_navigation_reaches_the_final_empty_line() -> anyhow::Result<()> {
    with_vim_workspace("abc\n", |visual, workspace| {
        for wrap in [true, false] {
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    let file = this.files.get_mut(this.tabs.active().unwrap()).unwrap();
                    file.apply_wrap(wrap, window, cx);
                });
            });
            let text = "abc\n";
            reset_editor(visual, workspace, text);
            assert_source(visual, workspace, "l l j", &[], (1, 0), text);
            assert_source(visual, workspace, "j", &[], (1, 0), text);
            assert_source(visual, workspace, "k 0", &[], (0, 0), text);
            assert_source(visual, workspace, "g g shift-g", &[], (1, 0), text);
            assert_source(visual, workspace, "d j", &[], (1, 0), text);
            assert_source(visual, workspace, "k d j", &[], (0, 0), text);

            let text = "abc\n\n";
            reset_editor(visual, workspace, text);
            assert_source(visual, workspace, "j", &[], (1, 0), text);
            assert_source(visual, workspace, "j", &[], (2, 0), text);
            assert_source(visual, workspace, "g g 2 j", &[], (2, 0), text);
            assert_source(visual, workspace, "g g 3 shift-g", &[], (2, 0), text);
            assert_source(visual, workspace, "g g v shift-g", &[text], (2, 0), text);
            assert_source(visual, workspace, "escape", &[], (2, 0), text);

            let text = "abc\n  def";
            reset_editor(visual, workspace, text);
            assert_source(visual, workspace, "2 j", &[], (1, 0), text);
            assert_source(visual, workspace, "g g shift-g", &[], (1, 2), text);
        }
    })
}

#[::core::prelude::v1::test]
fn vim_line_navigation_uses_the_editor_scroll_animation() -> anyhow::Result<()> {
    let text = (0..180)
        .map(|row| format!("line {row:03}\n"))
        .collect::<String>();
    with_vim_workspace(&text, |visual, workspace| {
        visual.simulate_resize(size(px(900.), px(420.)));
        visual.update(|_, cx| {
            cx.set_smooth_scrolling(true);
            cx.set_reduce_motion(false);
        });
        draw(visual);
        let read = |visual: &mut VisualTestContext| {
            visual.update(|_, cx| {
                let editor = workspace.read(cx).active_file().unwrap().editor.read(cx);
                (
                    editor.cursor_position().line,
                    editor.scroll_offset().y,
                    editor.is_scroll_navigating(),
                )
            })
        };
        let settle = |visual: &mut VisualTestContext| {
            for _ in 0..35 {
                visual.executor().advance_clock(Duration::from_millis(16));
                draw(visual);
            }
        };
        for (keys, down) in [
            ("ctrl-d", true),
            ("ctrl-u", false),
            ("ctrl-f", true),
            ("ctrl-b", false),
            ("8 0 g g", true),
            ("g g", false),
            ("shift-g", true),
            ("g g", false),
            ("5 0 j", true),
            ("pageup", false),
        ] {
            let before = read(visual);
            visual.simulate_keystrokes(keys);
            draw(visual);
            let queued = read(visual);
            if matches!(keys, "ctrl-d" | "ctrl-u" | "ctrl-f" | "ctrl-b" | "pageup") {
                assert_eq!(queued.1, before.1, "{keys} starts from the current offset");
            }
            assert!(if down {
                queued.1 <= before.1
            } else {
                queued.1 >= before.1
            });
            assert!(queued.2, "{keys} scheduled animation");
            assert_eq!(queued.0 > before.0, down, "{keys} caret moves first");
            settle(visual);
            let end = read(visual);
            assert_eq!(end.0, queued.0, "{keys} caret remains at the target");
            assert_eq!(end.1 < before.1, down, "{keys} viewport reached the target");
            assert_ne!(end.1, before.1, "{keys} moved viewport");
            assert_ne!(end.1, queued.1, "{keys} animated the arrival");
            assert!(!end.2, "{keys} animation settled");
        }
        visual.update(|_, cx| cx.set_reduce_motion(true));
        visual.simulate_keystrokes("shift-g");
        draw(visual);
        let end = read(visual);
        assert!(!end.2);
        settle(visual);
        assert_eq!(read(visual), end);
    })
}

#[::core::prelude::v1::test]
fn vim_first_vertical_move_reveals_the_caret_after_workspace_restore() -> anyhow::Result<()> {
    use crate::{
        repository::Repository,
        session::{FilePosition, WorktreeSession},
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&root)
            .status()?
            .success()
    );
    let path = PathBuf::from("source.txt");
    let text = (0..160)
        .map(|row| format!("line {row:03}\n"))
        .collect::<String>();
    fs::write(root.join(&path), text)?;
    let config_path = fixture.path().join("config.toml");
    fs::write(
        &config_path,
        "[keyboard]\nvim_mode = true\n[editor]\nsoft_wrap = true\n[lsp]\nenabled = false\n",
    )?;
    let store = Arc::new(Store::new(fixture.path().join("state"))?);
    let mut repo = Repository::open(&root)?;
    store.bind_worktree(&mut repo)?;
    store.remember_repository(&repo)?;

    for (key, saved_row, top_row, target_row) in [("j", 34, 62, 35), ("k", 95, 62, 94)] {
        let mut session = WorktreeSession {
            view: Some(WorkspaceView::Editor),
            ..WorktreeSession::default()
        };
        session.tabs.open(path.clone(), false);
        session.files.insert(
            path.clone(),
            FilePosition {
                selection_start: (saved_row, 0),
                selection_end: (saved_row, 0),
                reversed: false,
                top: (top_row, 0),
                inset: 0.,
                horizontal: 0.,
            },
        );
        store.save_session(&repo, &session)?;

        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(true),
        );
        app.update(gpui_component::init);
        let mut workspace = None;
        let config = ConfigFile::load(Some(config_path.clone()));
        let (_, visual) = app.add_window_view(|window, cx| {
            let view =
                cx.new(|cx| Workspace::with_startup_view(store.clone(), config, None, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(900.), px(420.)));
        visual.update(|window, cx| {
            cx.set_smooth_scrolling(true);
            cx.set_reduce_motion(false);
            workspace.update(cx, |this, cx| this.restore_repository(window, cx));
        });
        for _ in 0..100 {
            draw(visual);
            if visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .active_file()
                    .is_some_and(|file| file.restore_position.is_none())
            }) {
                break;
            }
            visual.executor().advance_clock(Duration::from_millis(16));
        }
        let (editor, focus) = visual.update(|window, cx| {
            let workspace = workspace.read(cx);
            let file = workspace
                .active_file()
                .expect("workspace restored the source tab");
            assert!(file.wrap);
            let editor = file.editor.read(cx);
            let focus = editor.focus_handle(cx);
            assert!(focus.is_focused(window));
            assert_eq!(editor.cursor_position().line, saved_row);
            assert_eq!(editor.viewport_anchor().unwrap().0.line, top_row);
            assert!(
                !editor
                    .visible_row_range()
                    .unwrap()
                    .contains(&(saved_row as usize))
            );
            (file.editor.clone(), focus)
        });

        visual.simulate_keystrokes(key);
        draw(visual);
        let first_offset = visual.update(|window, cx| {
            let editor = editor.read(cx);
            assert!(focus.is_focused(window));
            assert_eq!(editor.cursor_position().line, target_row);
            assert!(
                editor.is_scroll_navigating(),
                "{key} should animate the reveal"
            );
            editor.scroll_offset().y
        });
        for _ in 0..35 {
            visual.executor().advance_clock(Duration::from_millis(16));
            draw(visual);
        }
        visual.update(|window, cx| {
            let editor = editor.read(cx);
            assert!(focus.is_focused(window));
            assert_eq!(editor.cursor_position().line, target_row);
            assert!(!editor.is_scroll_navigating());
            let offset = editor.scroll_offset().y;
            assert_ne!(offset, first_offset);
            let caret = editor.cursor_layout().unwrap().0;
            let viewport = editor.input_bounds();
            assert!(caret.top() + offset >= viewport.top());
            assert!(caret.bottom() + offset <= viewport.bottom());
        });
    }
    Ok(())
}

#[::core::prelude::v1::test]
fn vim_mouse_places_the_caret_on_source_glyphs_around_inlay_hints() -> anyhow::Result<()> {
    use gpui_component::input::InlayHint;

    let text = "ABe\u{301}\n\nQ界Z\n";
    with_vim_workspace(text, |visual, workspace| {
        visual.simulate_resize(size(px(740.), px(620.)));
        let editor = visual.update(|window, cx| {
            cx.set_reduce_motion(true);
            let state = workspace.update(cx, |this, cx| {
                let file = this.files.get_mut(this.tabs.active().unwrap()).unwrap();
                file.apply_wrap(false, window, cx);
                file.editor.clone()
            });
            state.update(cx, |state, cx| {
                state.set_inlay_hints(
                    [(1, "middle hint"), (5, "end hint"), (6, "empty row hint")]
                        .map(|(offset, label)| InlayHint {
                            offset,
                            label: label.into(),
                        })
                        .to_vec(),
                    cx,
                );
            });
            state
        });
        let caret_at = |visual: &mut VisualTestContext, offset| {
            visual.update(|_, cx| {
                editor.update(cx, |state, cx| {
                    state.set_modal_selection(&[(offset, offset)], offset, cx);
                })
            });
            draw(visual);
            visual.update(|_, cx| editor.read(cx).cursor_layout().unwrap().0)
        };
        let check_click = |visual: &mut VisualTestContext, position, offset, caret, status| {
            visual.simulate_click(position, Modifiers::default());
            draw(visual);
            visual.update(|_, cx| {
                let state = editor.read(cx);
                assert_eq!(state.cursor(), offset);
                assert_eq!(state.selected_range(), offset..offset);
                assert_eq!(state.cursor_layout().unwrap().0, caret);
            });
            assert!(visual.debug_bounds(status).is_some());
        };

        let a = caret_at(visual, 0);
        let b = caret_at(visual, 1);
        let end = caret_at(visual, 2);
        let empty = caret_at(visual, 6);
        assert!(b.left() > a.right() + a.size.width);
        check_click(
            visual,
            point(a.right() - px(1.), a.center().y),
            0,
            a,
            "status-file-position: Ln 1:1",
        );
        check_click(
            visual,
            point((a.right() + b.left()) / 2., b.center().y),
            1,
            b,
            "status-file-position: Ln 1:2",
        );
        check_click(
            visual,
            point(end.right() + px(10.), end.center().y),
            2,
            end,
            "status-file-position: Ln 1:3",
        );
        check_click(
            visual,
            point(end.right() + px(170.), end.center().y),
            2,
            end,
            "status-file-position: Ln 1:3",
        );
        check_click(
            visual,
            point(empty.right() + px(8.), empty.center().y),
            6,
            empty,
            "status-file-position: Ln 2:1",
        );
        check_click(
            visual,
            point(end.right() - px(1.), end.center().y),
            2,
            end,
            "status-file-position: Ln 1:3",
        );

        visual.simulate_keystrokes("i");
        draw(visual);
        visual.simulate_click(
            point(end.right() + px(170.), end.center().y),
            Modifiers::default(),
        );
        visual.update(|_, cx| {
            assert_eq!(
                editor.read(cx).cursor(),
                5,
                "Insert clicks use the insertion boundary"
            )
        });
        visual.simulate_keystrokes("escape");
        assert_source(visual, workspace, "x", &[], (0, 1), "AB\n\nQ界Z\n");

        reset_editor(visual, workspace, text);
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let file = this.files.get_mut(this.tabs.active().unwrap()).unwrap();
                file.apply_wrap(true, window, cx);
            });
            editor.update(cx, |state, cx| {
                state.set_inlay_hints(
                    vec![InlayHint {
                        offset: 8,
                        label: "type ".repeat(40).into(),
                    }],
                    cx,
                );
            })
        });
        let q = caret_at(visual, 7);
        let wide = caret_at(visual, 8);
        let inset = visual.update(|_, cx| editor.read(cx).input_bounds().right() - px(26.));
        assert!(
            wide.top() > q.top(),
            "the long inlay wraps before the source glyph"
        );
        check_click(
            visual,
            point(inset, q.center().y),
            7,
            q,
            "status-file-position: Ln 3:1",
        );
        assert_source(visual, workspace, "j", &[], (2, 1), text);
        visual.update(|_, cx| assert_eq!(editor.read(cx).cursor_layout().unwrap().0, wide));
        assert_source(visual, workspace, "k", &[], (2, 0), text);
        visual.update(|_, cx| assert_eq!(editor.read(cx).cursor_layout().unwrap().0, q));
        check_click(
            visual,
            wide.center(),
            8,
            wide,
            "status-file-position: Ln 3:2",
        );
        assert_source(visual, workspace, "x", &[], (2, 1), "ABe\u{301}\n\nQZ\n");
    })
}

#[::core::prelude::v1::test]
fn vim_panes_keep_document_focus_and_reveal_the_active_buffer() -> anyhow::Result<()> {
    let document = (0..48)
        .map(|section| format!("# Section {section}\n\nParagraph {section}.\n\n"))
        .collect::<String>();
    let target = "guide/nested/current.md";
    with_vim_repository(
        target,
        &document,
        &[("a.txt", "first"), ("guide/nested/other.md", "# Other")],
        |visual, workspace| {
            visual.simulate_resize(size(px(1000.), px(460.)));
            visual.update(|_, cx| cx.set_reduce_motion(true));
            let wait = |visual: &mut VisualTestContext,
                        ready: &dyn Fn(&Workspace, &App) -> bool| {
                for _ in 0..100 {
                    draw(visual);
                    if visual.update(|_, cx| ready(workspace.read(cx), cx)) {
                        return;
                    }
                    visual.executor().advance_clock(Duration::from_millis(25));
                }
                panic!("workspace did not settle");
            };

            wait(visual, &|this, _| this.active_file().is_some());
            let assert_tree = |visual: &mut VisualTestContext, path: &str| {
                draw(visual);
                visual.update(|window, cx| {
                    let this = workspace.read(cx);
                    assert!(this.tree.tree_focus.is_focused(window));
                    assert_eq!(this.tree.tree_keyboard_path, PathBuf::from(path));
                });
            };
            let assert_editor = |visual: &mut VisualTestContext, step| {
                draw(visual);
                visual.update(|window, cx| {
                    let this = workspace.read(cx);
                    assert!(
                        this.vim_source(window, cx).is_some(),
                        "{step}: source should have focus, tree focus = {}",
                        this.tree.tree_focus.is_focused(window),
                    );
                });
            };
            let assert_doc = |visual: &mut VisualTestContext| {
                draw(visual);
                assert!(visual.debug_bounds("workspace-status").is_none());
                assert!(visual.debug_bounds("status-vim-toggle").is_none());
                visual.update(|window, cx| {
                    let this = workspace.read(cx);
                    assert_eq!(this.view, WorkspaceView::Docs);
                    assert!(
                        this.doc
                            .as_ref()
                            .unwrap()
                            .read(cx)
                            .content_focused(window, cx)
                    );
                });
            };
            let hide_tree = |visual: &mut VisualTestContext| {
                visual.update(|_, cx| {
                    workspace.update(cx, |this, cx| {
                        this.set_file_tree_visible(false);
                        this.tree.tree_keyboard_path = "a.txt".into();
                        cx.notify();
                    });
                });
                draw(visual);
            };
            let toggle = |visual: &mut VisualTestContext, enabled: bool| {
                let bounds = visual.debug_bounds("status-vim-toggle").unwrap();
                visual.simulate_click(bounds.center(), Modifiers::default());
                draw(visual);
                assert_eq!(
                    visual.debug_bounds("status-vim-mode: NORMAL").is_some(),
                    enabled
                );
                assert_eq!(visual.debug_bounds("status-vim-icon-on").is_some(), enabled);
                assert_eq!(
                    visual.debug_bounds("status-vim-icon-off").is_some(),
                    !enabled
                );
                if !enabled {
                    let icon = visual.debug_bounds("status-vim-icon-off").unwrap();
                    let status = visual.debug_bounds("workspace-status").unwrap();
                    assert_eq!(icon.left() - status.left(), STATUS_ITEM_GAP);
                }
                visual.update(|_, cx| {
                    let this = workspace.read(cx);
                    assert_eq!(this.config.current().keyboard.vim_mode, enabled);
                    let saved = ConfigFile::load(Some(this.config.path().unwrap().to_owned()));
                    assert_eq!(saved.current().keyboard.vim_mode, enabled);
                    assert!(!saved.current().lsp.enabled);
                });
            };
            let switch = |visual: &mut VisualTestContext, view| {
                visual.update(|window, cx| {
                    workspace.update(cx, |this, cx| {
                        this.switch_view_from_topbar(view, window, cx)
                    });
                });
                draw(visual);
            };

            assert_editor(visual, "startup");
            hide_tree(visual);
            visual.simulate_keystrokes("space e");
            assert_tree(visual, target);
            wait(visual, &|this, _| {
                this.rows
                    .iter()
                    .any(|row| row.entry.path == PathBuf::from(target))
            });
            visual.simulate_keystrokes("j");
            assert_tree(visual, "guide/nested/other.md");
            visual.simulate_keystrokes("i");
            assert_tree(visual, "guide/nested/other.md");
            assert!(visual.debug_bounds("hover-info").is_some());
            visual.simulate_keystrokes("escape");
            assert_tree(visual, "guide/nested/other.md");
            assert!(visual.debug_bounds("hover-info").is_none());
            visual.simulate_keystrokes("i k");
            assert_tree(visual, target);
            assert!(visual.debug_bounds("hover-info").is_none());
            visual.simulate_keystrokes("space e");
            assert_editor(visual, "Space e return");

            visual.simulate_keystrokes("ctrl-h");
            assert_tree(visual, target);
            visual.simulate_keystrokes("-");
            assert_tree(visual, "guide/nested");
            visual.simulate_keystrokes("l");
            assert_tree(visual, target);
            visual.simulate_keystrokes("h");
            assert_tree(visual, "guide/nested");
            visual.read(|cx| {
                let this = workspace.read(cx);
                assert!(!this.expanded.contains(Path::new("guide/nested")));
                assert_eq!(this.tabs.active(), Some(Path::new(target)));
            });
            visual.simulate_keystrokes("h");
            assert_tree(visual, "guide");
            assert!(!visual.read(|cx| workspace.read(cx).expanded.contains(Path::new("guide"))));
            visual.simulate_keystrokes("h -");
            assert_tree(visual, "guide");
            visual.simulate_keystrokes("l l l l");
            assert_tree(visual, target);
            let editor_tree_width = visual.read(|cx| workspace.read(cx).editor_tree_width);
            visual.simulate_keystrokes("ctrl-right");
            assert_tree(visual, target);
            assert_eq!(
                visual.read(|cx| workspace.read(cx).editor_tree_width),
                editor_tree_width + PANE_RESIZE_STEP,
            );
            visual.simulate_keystrokes("ctrl-l");
            assert_editor(visual, "Ctrl+l return");

            toggle(visual, false);
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.focus_tree(target.into(), window, cx);
                })
            });
            visual.simulate_keystrokes("ctrl-right j k l h -");
            assert_tree(visual, target);
            assert_eq!(
                visual.read(|cx| workspace.read(cx).editor_tree_width),
                editor_tree_width + PANE_RESIZE_STEP,
            );
            visual.simulate_keystrokes("down");
            assert_tree(visual, "guide/nested/other.md");

            switch(visual, WorkspaceView::Docs);
            wait(visual, &|this, _| {
                this.doc.is_some() && this.docs_state.docs_tree_complete
            });
            assert_doc(visual);
            visual.simulate_keystrokes("j j j");
            wait(visual, &|this, cx| {
                this.doc
                    .as_ref()
                    .unwrap()
                    .read(cx)
                    .session_position(cx)
                    .is_some_and(|position| position.block > 0 || position.inset > 0.)
            });
            let reader = visual.read(|cx| workspace.read(cx).doc.clone().unwrap());
            let scroll = |visual: &VisualTestContext| {
                visual.read(|cx| {
                    let reader = reader.read(cx);
                    (
                        reader.editor_scroll_pixels(cx),
                        reader.editor_scroll_is_navigating(cx),
                    )
                })
            };
            visual.update(|_, cx| {
                cx.set_smooth_scrolling(true);
                cx.set_reduce_motion(false);
            });
            let before = scroll(visual).0;
            visual.simulate_keystrokes("shift-g");
            draw(visual);
            let (down, moving) = scroll(visual);
            assert!(moving && down >= before);
            crate::workspace::finish_scroll_navigation(visual);
            let (end, moving) = scroll(visual);
            assert!(!moving && end > down);

            visual.simulate_keystrokes("g g");
            draw(visual);
            let (up, moving) = scroll(visual);
            assert!(moving && up > px(0.) && up < end);
            crate::workspace::finish_scroll_navigation(visual);
            assert_eq!(scroll(visual), (px(0.), false));

            visual.update(|_, cx| cx.set_reduce_motion(true));
            visual.simulate_keystrokes("shift-g");
            draw(visual);
            assert_eq!(scroll(visual), (end, false));
            visual.simulate_keystrokes("g g");
            draw(visual);
            assert_eq!(scroll(visual), (px(0.), false));

            let doc_path = visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .doc
                    .as_ref()
                    .unwrap()
                    .read(cx)
                    .path
                    .clone()
            });
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.focus_tree(doc_path.clone(), window, cx);
                })
            });
            visual.simulate_keystrokes("j k h l");
            assert_tree(visual, doc_path.to_str().unwrap());

            switch(visual, WorkspaceView::Editor);
            assert_editor(visual, "switching to Editor");
            toggle(visual, true);
            visual.simulate_keystrokes("space 1");
            assert_doc(visual);
            visual.simulate_keystrokes("space 3");
            draw(visual);
            visual.update(|window, cx| {
                let this = workspace.read(cx);
                assert_eq!(this.view, WorkspaceView::Git);
                assert!(this.git.as_ref().unwrap().read(cx).vim_focused(window, cx));
            });
            visual.simulate_keystrokes("space 2");
            assert_editor(visual, "Space 2");
            visual.simulate_keystrokes("space 1");
            assert_doc(visual);
            hide_tree(visual);
            visual.simulate_keystrokes("ctrl-h");
            assert_tree(visual, doc_path.to_str().unwrap());
            visual.simulate_keystrokes("-");
            assert_tree(visual, "guide/nested");
            visual.simulate_keystrokes("l");
            assert_tree(visual, doc_path.to_str().unwrap());
            visual.simulate_keystrokes("h");
            assert_tree(visual, "guide/nested");
            visual.read(|cx| {
                let this = workspace.read(cx);
                assert!(
                    !this
                        .docs_state
                        .docs_expanded
                        .contains(Path::new("guide/nested"))
                );
                assert_eq!(this.doc.as_ref().unwrap().read(cx).path, doc_path);
            });
            visual.simulate_keystrokes("ctrl-l");
            assert_doc(visual);
            let doc_widths = |visual: &VisualTestContext| {
                visual.read(|cx| {
                    let this = workspace.read(cx);
                    (this.docs_tree_width, this.outline_width)
                })
            };
            let (tree, outline) = doc_widths(visual);
            visual.simulate_keystrokes("ctrl-left ctrl-right");
            assert_doc(visual);
            assert_eq!(
                doc_widths(visual),
                (tree - PANE_RESIZE_STEP, outline - PANE_RESIZE_STEP),
            );
            visual.simulate_keystrokes("space e");
            assert_tree(visual, doc_path.to_str().unwrap());
            let other = "guide/nested/other.md";
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| this.focus_tree(other.into(), window, cx));
            });
            visual.simulate_keystrokes("o");
            wait(visual, &|this, cx| {
                this.doc
                    .as_ref()
                    .is_some_and(|doc| doc.read(cx).path == PathBuf::from(other))
            });

            visual.simulate_keystrokes("space 2 ctrl-h j o");
            wait(visual, &|this, _| {
                this.tabs.active() == Some(std::path::Path::new(other))
            });
            visual.update(|_, cx| {
                let tabs = &workspace.read(cx).tabs;
                assert!(!tabs.is_preview(std::path::Path::new(other)));
            });
        },
    )
}

#[::core::prelude::v1::test]
fn vim_insert_escape_closes_signature_and_completion_in_one_press() -> anyhow::Result<()> {
    use gpui_component::input::CodeActionItem;
    use lsp_types::{
        CodeAction, CompletionItem, Hover, HoverContents, MarkedString, ParameterInformation,
        ParameterLabel, SignatureHelp, SignatureInformation,
    };

    let sample_signature = || SignatureHelp {
        signatures: vec![SignatureInformation {
            label: "set(value: bool)".into(),
            documentation: None,
            parameters: Some(vec![ParameterInformation {
                label: ParameterLabel::Simple("value: bool".into()),
                documentation: None,
            }]),
            active_parameter: Some(0),
        }],
        active_signature: Some(0),
        active_parameter: Some(0),
    };

    with_vim_workspace("let _ <- prompt_open.set(true);\n", |visual, workspace| {
        let editor =
            visual.update(|_, cx| workspace.read(cx).active_file().unwrap().editor.clone());

        // Move inside `(true)` and run `ci(`.
        visual.simulate_keystrokes("f t c i (");
        draw(visual);
        assert!(visual.debug_bounds("status-vim-mode: INSERT").is_some());
        let expected_caret = "let _ <- prompt_open.set(".len();
        visual.update(|_, cx| {
            let ed = editor.read(cx);
            assert_eq!(ed.text().to_string(), "let _ <- prompt_open.set();\n");
            assert_eq!(ed.cursor(), expected_caret);
        });

        // In-flight signature request (signature_active = true, signature = None) must not swallow Escape.
        visual.update(|_, cx| {
            workspace.update(cx, |this, cx| {
                this.files
                    .get_mut(this.tabs.active().unwrap())
                    .unwrap()
                    .caret_hints
                    .set_test_signature(None);
                cx.notify();
            });
        });
        draw(visual);
        visual.simulate_keystrokes("escape");
        draw(visual);
        assert!(visual.debug_bounds("status-vim-mode: NORMAL").is_some());
        visual.update(|_, cx| {
            assert_eq!(
                workspace
                    .read(cx)
                    .active_file()
                    .unwrap()
                    .caret_hints
                    .signature_state(),
                (false, false)
            );
        });

        // Re-enter Insert (`a` after `(`); Ctrl+e dismisses visible signature help without leaving Insert.
        visual.simulate_keystrokes("a");
        draw(visual);
        assert!(visual.debug_bounds("status-vim-mode: INSERT").is_some());
        visual.update(|_, cx| {
            workspace.update(cx, |this, cx| {
                this.files
                    .get_mut(this.tabs.active().unwrap())
                    .unwrap()
                    .caret_hints
                    .set_test_signature(Some(sample_signature()));
                cx.notify();
            });
        });
        draw(visual);
        assert!(visual.debug_bounds("editor-signature-help").is_some());
        visual.simulate_keystrokes("ctrl-e");
        draw(visual);
        assert!(visual.debug_bounds("status-vim-mode: INSERT").is_some());
        assert!(visual.debug_bounds("editor-signature-help").is_none());

        // With completion + signature help open in Insert, 1 Escape closes both and exits to Normal.
        visual.update(|_, cx| {
            editor.update(cx, |editor, cx| {
                editor.present_completion_items(
                    expected_caret,
                    "",
                    vec![CompletionItem::new_simple("true".into(), "bool".into())],
                    cx,
                );
            });
            workspace.update(cx, |this, cx| {
                this.files
                    .get_mut(this.tabs.active().unwrap())
                    .unwrap()
                    .caret_hints
                    .set_test_signature(Some(sample_signature()));
                cx.notify();
            });
        });
        draw(visual);
        visual.update(|_, cx| assert!(editor.read(cx).completion_menu_state().open));
        visual.simulate_keystrokes("escape");
        draw(visual);
        assert!(visual.debug_bounds("status-vim-mode: NORMAL").is_some());
        visual.update(|_, cx| {
            assert!(!editor.read(cx).completion_menu_state().open);
            assert_eq!(
                workspace
                    .read(cx)
                    .active_file()
                    .unwrap()
                    .caret_hints
                    .signature_state(),
                (false, false)
            );
        });

        // `Ctrl+[` behaves identically: 1 press closes completion + signature + hover and exits Insert.
        visual.simulate_keystrokes("a");
        draw(visual);
        visual.update(|_, cx| {
            editor.update(cx, |editor, cx| {
                editor.present_hover(
                    0..3,
                    Hover {
                        contents: HoverContents::Scalar(MarkedString::String("Docs".into())),
                        range: None,
                    },
                    cx,
                );
                editor.present_completion_items(
                    expected_caret,
                    "",
                    vec![CompletionItem::new_simple("false".into(), "bool".into())],
                    cx,
                );
            });
            workspace.update(cx, |this, cx| {
                this.files
                    .get_mut(this.tabs.active().unwrap())
                    .unwrap()
                    .caret_hints
                    .set_test_signature(Some(sample_signature()));
                cx.notify();
            });
        });
        draw(visual);
        visual.simulate_keystrokes("ctrl-[");
        draw(visual);
        assert!(visual.debug_bounds("status-vim-mode: NORMAL").is_some());
        visual.update(|_, cx| {
            let ed = editor.read(cx);
            assert!(!ed.completion_menu_state().open);
            assert!(!ed.has_language_hover());
            assert_eq!(
                workspace
                    .read(cx)
                    .active_file()
                    .unwrap()
                    .caret_hints
                    .signature_state(),
                (false, false)
            );
        });

        // Explicit Code Actions menu stays modal: first Escape closes menu, second returns to Normal.
        struct DummyCodeActions;

        impl gpui_component::input::CodeActionProvider for DummyCodeActions {
            fn id(&self) -> SharedString {
                "test".into()
            }

            fn code_actions(
                &self,
                _: Entity<gpui_component::input::EditorState>,
                _: std::ops::Range<usize>,
                _: &mut Window,
                _: &mut App,
            ) -> gpui::Task<anyhow::Result<Vec<CodeAction>>> {
                gpui::Task::ready(Ok(vec![CodeAction {
                    title: "Fix".into(),
                    ..Default::default()
                }]))
            }

            fn perform_code_action(
                &self,
                _: Entity<gpui_component::input::EditorState>,
                _: CodeAction,
                _: bool,
                _: &mut Window,
                _: &mut App,
            ) -> gpui::Task<anyhow::Result<()>> {
                gpui::Task::ready(Ok(()))
            }
        }

        visual.simulate_keystrokes("a");
        draw(visual);
        visual.update(|_, cx| {
            editor.update(cx, |editor, cx| {
                editor
                    .lsp_mut()
                    .code_action_providers
                    .push(std::rc::Rc::new(DummyCodeActions));
                editor.present_code_actions(
                    vec![CodeActionItem {
                        provider_id: "test".into(),
                        action: CodeAction {
                            title: "Fix".into(),
                            ..Default::default()
                        },
                    }],
                    cx,
                );
            });
        });
        draw(visual);
        visual.update(|_, cx| assert!(editor.read(cx).code_action_menu_state().open));
        visual.simulate_keystrokes("escape");
        draw(visual);
        assert!(visual.debug_bounds("status-vim-mode: INSERT").is_some());
        visual.update(|_, cx| assert!(!editor.read(cx).code_action_menu_state().open));
        visual.simulate_keystrokes("escape");
        draw(visual);
        assert!(visual.debug_bounds("status-vim-mode: NORMAL").is_some());

        // Normal mode keeps layered Escape for visible popups (closes signature help before clearing state).
        visual.update(|_, cx| {
            workspace.update(cx, |this, cx| {
                this.files
                    .get_mut(this.tabs.active().unwrap())
                    .unwrap()
                    .caret_hints
                    .set_test_signature(Some(sample_signature()));
                cx.notify();
            });
        });
        draw(visual);
        assert!(visual.debug_bounds("editor-signature-help").is_some());
        visual.simulate_keystrokes("escape");
        draw(visual);
        assert!(visual.debug_bounds("editor-signature-help").is_none());
        assert!(visual.debug_bounds("status-vim-mode: NORMAL").is_some());
    })
}

#[::core::prelude::v1::test]
fn vim_replace_ctrl_bracket_and_escape_dismiss_overlays_in_one_press() -> anyhow::Result<()> {
    use lsp_types::{CompletionItem, Hover, HoverContents, MarkedString};

    with_vim_workspace("symbol next\n", |visual, workspace| {
        let editor =
            visual.update(|_, cx| workspace.read(cx).active_file().unwrap().editor.clone());
        visual.simulate_keystrokes("R");
        draw(visual);
        assert!(visual.debug_bounds("status-vim-mode: REPLACE").is_some());
        visual.update(|_, cx| {
            editor.update(cx, |editor, cx| {
                editor.present_hover(
                    0..6,
                    Hover {
                        contents: HoverContents::Scalar(MarkedString::String("Symbol docs".into())),
                        range: None,
                    },
                    cx,
                );
                editor.present_completion_items(
                    0,
                    "s",
                    vec![CompletionItem::new_simple("symbol".into(), "Item".into())],
                    cx,
                );
            });
        });
        draw(visual);
        visual.simulate_keystrokes("ctrl-[");
        draw(visual);
        assert!(visual.debug_bounds("status-vim-mode: NORMAL").is_some());
        visual.update(|_, cx| {
            let ed = editor.read(cx);
            assert!(!ed.has_language_hover());
            assert!(!ed.completion_menu_state().open);
        });
    })
}

fn latest_toast(
    visual: &mut VisualTestContext,
    workspace: &Entity<Workspace>,
) -> Option<(gpui_component::notification::NotificationType, String)> {
    visual.update(|_, cx| {
        workspace
            .read(cx)
            .messages
            .read(cx)
            .latest_posted()
            .map(|(kind, text)| (kind, text.to_owned()))
    })
}

fn run_ex(visual: &mut VisualTestContext, command: &str) {
    visual.simulate_input(command);
    draw(visual);
    visual.simulate_keystrokes("enter");
    draw(visual);
}

#[::core::prelude::v1::test]
fn vim_ex_file_info_ctrl_g_status_command_and_unknown_error() -> anyhow::Result<()> {
    use gpui_component::notification::NotificationType;

    with_vim_repository(
        "notes.txt",
        "alpha\nbeta\ngamma\n",
        &[],
        |visual, workspace| {
            // Ex command-line replaces status-file-path with status-vim-command while typing.
            assert!(visual.debug_bounds("status-file-path").is_some());
            visual.simulate_input(":f");
            draw(visual);
            assert!(visual.debug_bounds("status-file-path").is_none());
            assert!(visual.debug_bounds("status-vim-command: :f").is_some());
            assert!(visual.debug_bounds("status-vim-pending: ").is_some());

            // Enter executes :f -> info toast and restores status-file-path.
            visual.simulate_keystrokes("enter");
            draw(visual);
            assert!(visual.debug_bounds("status-file-path").is_some());
            assert!(visual.debug_bounds("status-vim-command: :f").is_none());
            let (kind, msg) = latest_toast(visual, workspace).unwrap();
            assert!(matches!(kind, NotificationType::Info));
            assert!(msg.contains("\"notes.txt\""), "msg={msg}");
            assert!(msg.contains("4 lines"), "msg={msg}");
            assert!(msg.contains("Ln 1, Col 1"), "msg={msg}");

            // Move down and press Ctrl+g in Normal mode.
            visual.simulate_keystrokes("j l ctrl-g");
            draw(visual);
            let (kind, msg) = latest_toast(visual, workspace).unwrap();
            assert!(matches!(kind, NotificationType::Info));
            assert!(msg.contains("Ln 2, Col 2"), "msg={msg}");

            // Unknown Ex command produces E492 error toast.
            run_ex(visual, ":boguscmd");
            let (kind, msg) = latest_toast(visual, workspace).unwrap();
            assert!(matches!(kind, NotificationType::Error));
            assert!(
                msg.contains("E492: Not an editor command: boguscmd"),
                "msg={msg}"
            );
        },
    )
}

#[::core::prelude::v1::test]
fn vim_ex_rename_untitled_and_saved_files_without_touching_original() -> anyhow::Result<()> {
    with_vim_repository("orig.txt", "original body\n", &[], |visual, workspace| {
        let root =
            visual.update(|_, cx| workspace.read(cx).repository.as_ref().unwrap().root.clone());

        // :f new_copy.txt keeps orig.txt open and opens a new dirty untitled tab bound to new_copy.txt.
        run_ex(visual, ":f new_copy.txt");
        assert_eq!(
            fs::read_to_string(root.join("orig.txt")).unwrap(),
            "original body\n"
        );
        assert!(!root.join("new_copy.txt").exists());
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            assert!(ws.tabs.index(Path::new("orig.txt")).is_some());
            assert_eq!(ws.tabs.paths().len(), 2);
            let active = ws.tabs.active().unwrap();
            assert!(crate::workspace::untitled::is_untitled(active));
            assert!(ws.tab_is_dirty(active));
            assert_eq!(
                ws.standalone_state.untitled_destinations.get(active),
                Some(&root.join("new_copy.txt"))
            );
            assert_eq!(
                ws.files[active].editor.read(cx).text().to_string(),
                "original body\n"
            );
        });

        // :w writes new_copy.txt and binds the new tab to it, while orig.txt stays open.
        run_ex(visual, ":w");
        assert_eq!(
            fs::read_to_string(root.join("new_copy.txt")).unwrap(),
            "original body\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("orig.txt")).unwrap(),
            "original body\n"
        );
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            assert!(ws.tabs.index(Path::new("orig.txt")).is_some());
            assert_eq!(ws.tabs.active(), Some(Path::new("new_copy.txt")));
            assert!(!ws.tab_is_dirty(Path::new("new_copy.txt")));
        });

        // :f orig.txt switches to the already-open orig.txt tab.
        run_ex(visual, ":f orig.txt");
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            assert_eq!(ws.tabs.active(), Some(Path::new("orig.txt")));
            assert_eq!(ws.tabs.paths().len(), 2);
        });

        // :enew creates an untitled tab; :f renamed_draft.txt binds it in-place, and :wq saves and closes it.
        run_ex(visual, ":enew");
        visual.simulate_input("i");
        visual.simulate_input("draft line");
        visual.simulate_keystrokes("escape");
        draw(visual);
        run_ex(visual, ":f renamed_draft.txt");
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            assert_eq!(ws.tabs.paths().len(), 3);
            let active = ws.tabs.active().unwrap();
            assert!(crate::workspace::untitled::is_untitled(active));
            assert_eq!(
                ws.standalone_state.untitled_destinations.get(active),
                Some(&root.join("renamed_draft.txt"))
            );
        });
        run_ex(visual, ":wq");
        assert_eq!(
            fs::read_to_string(root.join("renamed_draft.txt")).unwrap(),
            "draft line"
        );
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            assert!(ws.tabs.index(Path::new("renamed_draft.txt")).is_none());
        });
    })
}

#[::core::prelude::v1::test]
fn vim_ex_write_copy_saveas_edit_and_close_commands() -> anyhow::Result<()> {
    use gpui_component::notification::NotificationType;

    with_vim_repository(
        "main.txt",
        "initial\n",
        &[("other.txt", "other\n")],
        |visual, workspace| {
            let root =
                visual.update(|_, cx| workspace.read(cx).repository.as_ref().unwrap().root.clone());

            // :w copy.txt writes to disk without switching the active tab.
            run_ex(visual, ":w copy.txt");
            assert_eq!(
                fs::read_to_string(root.join("copy.txt")).unwrap(),
                "initial\n"
            );
            visual.update(|_, cx| {
                assert_eq!(
                    workspace.read(cx).tabs.active(),
                    Some(Path::new("main.txt"))
                );
            });

            // :w copy.txt without ! refuses with E13.
            run_ex(visual, ":w copy.txt");
            let (kind, msg) = latest_toast(visual, workspace).unwrap();
            assert!(matches!(kind, NotificationType::Error));
            assert!(msg.contains("E13:"), "msg={msg}");

            // :sav saved_as.txt writes and opens the new tab.
            run_ex(visual, ":sav saved_as.txt");
            assert_eq!(
                fs::read_to_string(root.join("saved_as.txt")).unwrap(),
                "initial\n"
            );
            visual.update(|_, cx| {
                assert_eq!(
                    workspace.read(cx).tabs.active(),
                    Some(Path::new("saved_as.txt"))
                );
            });

            // Make buffer dirty, :e fails with E37, :e! reloads from disk.
            visual.simulate_input("i");
            visual.simulate_input("dirty ");
            visual.simulate_keystrokes("escape");
            draw(visual);
            run_ex(visual, ":e");
            let (kind, msg) = latest_toast(visual, workspace).unwrap();
            assert!(matches!(kind, NotificationType::Error));
            assert!(msg.contains("E37:"), "msg={msg}");

            run_ex(visual, ":e!");
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                let text = ws.active_file().unwrap().editor.read(cx).text().to_string();
                assert_eq!(text, "initial\n");
            });

            // :e existing.txt opens other.txt; :e missing.txt opens named draft with [New] toast.
            run_ex(visual, ":e other.txt");
            visual.update(|_, cx| {
                assert_eq!(
                    workspace.read(cx).tabs.active(),
                    Some(Path::new("other.txt"))
                );
            });
            run_ex(visual, ":e missing.txt");
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                let active = ws.tabs.active().unwrap();
                assert!(crate::workspace::untitled::is_untitled(active));
                assert_eq!(
                    ws.standalone_state.untitled_destinations.get(active),
                    Some(&root.join("missing.txt"))
                );
            });
            let (kind, msg) = latest_toast(visual, workspace).unwrap();
            assert!(matches!(kind, NotificationType::Info));
            assert!(msg.contains("[New]"), "msg={msg}");

            // :bd! force-closes active dirty draft without dialog.
            visual.simulate_input("i");
            visual.simulate_input("x");
            visual.simulate_keystrokes("escape");
            draw(visual);
            let before_count = visual.update(|_, cx| workspace.read(cx).tabs.paths().len());
            run_ex(visual, ":bd!");
            visual.update(|window, cx| {
                assert!(!window.has_active_dialog(cx));
                assert_eq!(workspace.read(cx).tabs.paths().len(), before_count - 1);
            });

            // :qa! closes all open tabs (even dirty ones) without dialog.
            visual.simulate_input("i");
            visual.simulate_input("dirty ");
            visual.simulate_keystrokes("escape");
            draw(visual);
            run_ex(visual, ":qa!");
            visual.update(|window, cx| {
                assert!(!window.has_active_dialog(cx));
                assert!(workspace.read(cx).tabs.paths().is_empty());
            });
        },
    )
}

#[::core::prelude::v1::test]
fn vim_ex_set_and_setf_options() -> anyhow::Result<()> {
    use gpui_component::notification::NotificationType;

    with_vim_repository("plain.txt", "hello\n", &[], |visual, workspace| {
        // :set ft? initially text
        run_ex(visual, ":set ft?");
        let (kind, msg) = latest_toast(visual, workspace).unwrap();
        assert!(matches!(kind, NotificationType::Info));
        assert_eq!(msg, "  filetype=text");

        // :setf python sets filetype because effective is "text"
        run_ex(visual, ":setf python");
        visual.update(|_, cx| {
            let file = workspace.read(cx).active_file().unwrap();
            assert_eq!(file.language_override.as_deref(), Some("python"));
        });

        // :setf rust (without !) is a no-op because effective is already python
        run_ex(visual, ":setf rust");
        visual.update(|_, cx| {
            let file = workspace.read(cx).active_file().unwrap();
            assert_eq!(file.language_override.as_deref(), Some("python"));
        });

        // :setf! rust overrides existing filetype
        run_ex(visual, ":setf! rust");
        run_ex(visual, ":set ft?");
        let (_, msg) = latest_toast(visual, workspace).unwrap();
        assert_eq!(msg, "  filetype=rust");

        // :set ft= resets to auto-detect (text for .txt)
        run_ex(visual, ":set ft=");
        visual.update(|_, cx| {
            let file = workspace.read(cx).active_file().unwrap();
            assert_eq!(file.language_override, None);
        });
        run_ex(visual, ":set ft?");
        let (_, msg) = latest_toast(visual, workspace).unwrap();
        assert_eq!(msg, "  filetype=text");

        // :set wrap / nowrap / wrap! / wrap?
        run_ex(visual, ":set nowrap");
        run_ex(visual, ":set wrap?");
        assert_eq!(latest_toast(visual, workspace).unwrap().1, "nowrap");
        run_ex(visual, ":set wrap!");
        run_ex(visual, ":set wrap?");
        assert_eq!(latest_toast(visual, workspace).unwrap().1, "  wrap");
        run_ex(visual, ":set nowrap");
        run_ex(visual, ":set wrap");
        visual.update(|_, cx| {
            assert!(workspace.read(cx).active_file().unwrap().wrap);
        });

        // :set nu / nonu / nu! / nu?
        run_ex(visual, ":set nonu");
        run_ex(visual, ":set nu?");
        assert_eq!(latest_toast(visual, workspace).unwrap().1, "nonumber");
        run_ex(visual, ":set nu!");
        run_ex(visual, ":set nu?");
        assert_eq!(latest_toast(visual, workspace).unwrap().1, "  number");
        run_ex(visual, ":set nonumber");
        visual.update(|_, cx| {
            assert!(!workspace.read(cx).active_file().unwrap().line_numbers);
        });
        run_ex(visual, ":set number");
        visual.update(|_, cx| {
            assert!(workspace.read(cx).active_file().unwrap().line_numbers);
        });

        // Unknown option -> E518 error
        run_ex(visual, ":set nopeopt");
        let (kind, msg) = latest_toast(visual, workspace).unwrap();
        assert!(matches!(kind, NotificationType::Error));
        assert!(msg.contains("E518: Unknown option: nopeopt"), "msg={msg}");
    })
}

#[::core::prelude::v1::test]
fn vim_ex_preview_commands_and_force_overwrite() -> anyhow::Result<()> {
    use gpui_component::notification::NotificationType;

    with_vim_repository(
        "program",
        "\0binary",
        &[("target.txt", "old target\n"), ("src.txt", "new content\n")],
        |visual, workspace| {
            let root =
                visual.update(|_, cx| workspace.read(cx).repository.as_ref().unwrap().root.clone());
            let binary = Path::new("program");
            wait_for_preview_key_state(visual, |window, cx| {
                let this = workspace.read(cx);
                this.active_file_information()
                    .is_some_and(|(path, _)| path == binary)
                    && this.file_information_focus.is_focused(window)
            });

            // Preview pane Ex command renders status-vim-command and runs :f -> [readonly].
            visual.simulate_keystrokes(": f");
            draw(visual);
            assert!(visual.debug_bounds("status-vim-command: :f").is_some());
            visual.simulate_keystrokes("enter");
            draw(visual);
            let (kind, msg) = latest_toast(visual, workspace).unwrap();
            assert!(matches!(kind, NotificationType::Info));
            assert!(msg.contains("\"program\" [readonly]"), "msg={msg}");

            // Unknown command from preview pane shows E492.
            visual.simulate_keystrokes(": n o t a c o m m a n d enter");
            draw(visual);
            let (kind, msg) = latest_toast(visual, workspace).unwrap();
            assert!(matches!(kind, NotificationType::Error));
            assert!(
                msg.contains("E492: Not an editor command: notacommand"),
                "msg={msg}"
            );

            // :enew from preview pane opens a new untitled editor tab.
            visual.simulate_keystrokes(": e n e w enter");
            draw(visual);
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                assert!(crate::workspace::untitled::is_untitled(
                    ws.tabs.active().unwrap()
                ));
            });

            // :e src.txt -> :f target.txt -> :w! overwrites target.txt on disk and binds tab.
            run_ex(visual, ":e src.txt");
            run_ex(visual, ":f target.txt");
            run_ex(visual, ":w!");
            assert_eq!(
                fs::read_to_string(root.join("target.txt")).unwrap(),
                "new content\n"
            );
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                assert_eq!(ws.tabs.active(), Some(Path::new("target.txt")));
                assert!(!ws.tab_is_dirty(Path::new("target.txt")));
            });

            // Return to preview pane and :q! closes it.
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.open_file(binary.to_owned(), false, window, cx);
                });
            });
            wait_for_preview_key_state(visual, |window, cx| {
                let this = workspace.read(cx);
                this.active_file_information()
                    .is_some_and(|(path, _)| path == binary)
                    && this.file_information_focus.is_focused(window)
            });
            visual.simulate_keystrokes(": q ! enter");
            draw(visual);
            visual.update(|_, cx| {
                assert!(workspace.read(cx).tabs.index(binary).is_none());
            });
        },
    )
}

#[::core::prelude::v1::test]
fn shebang_dynamic_switching_integrates_with_vim_ex_commands() -> anyhow::Result<()> {
    use gpui_component::notification::NotificationType;

    with_vim_repository("seed.txt", "seed\n", &[], |visual, workspace| {
        let root =
            visual.update(|_, cx| workspace.read(cx).repository.as_ref().unwrap().root.clone());

        // 1. Open an untitled buffer with :enew and type a Python shebang.
        run_ex(visual, ":enew");
        visual.simulate_keystrokes("i");
        visual.simulate_input("#!/usr/bin/env python3\nprint('hi')\n");
        visual.simulate_keystrokes("escape");
        draw(visual);
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            let file = ws.active_file().unwrap();
            assert!(crate::workspace::untitled::is_untitled(&file.path));
            assert_eq!(file.detected_language.as_ref(), "python");
            assert_eq!(ws.effective_language_display(file), "python");
            assert_eq!(file.editor.read(cx).language_name(), "python");
        });

        // 2. :f reports [No Name] [Modified] [New] with line info.
        run_ex(visual, ":f");
        let (kind, msg) = latest_toast(visual, workspace).unwrap();
        assert!(matches!(kind, NotificationType::Info));
        assert!(msg.contains("\"[No Name]\""), "msg={msg}");
        assert!(msg.contains("[Modified]"), "msg={msg}");
        assert!(msg.contains("[New]"), "msg={msg}");

        // 3. :set ft=bash overrides to bash; editing the shebang does not override manual choice.
        run_ex(visual, ":set ft=bash");
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            let file = ws.active_file().unwrap();
            assert_eq!(file.language_override.as_deref(), Some("bash"));
            assert_eq!(ws.effective_language_display(file), "bash");
            assert_eq!(file.editor.read(cx).language_name(), "bash");
        });
        visual.simulate_keystrokes("g g 0 c $");
        visual.simulate_input("#!/usr/bin/env node");
        visual.simulate_keystrokes("escape");
        draw(visual);
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            let file = ws.active_file().unwrap();
            assert_eq!(file.language_override.as_deref(), Some("bash"));
            assert_eq!(ws.effective_language_display(file), "bash");
        });

        // Change shebang back to python3 and reset with :set ft= to restore shebang detection.
        visual.simulate_keystrokes("g g 0 c $");
        visual.simulate_input("#!/usr/bin/env python3");
        visual.simulate_keystrokes("escape");
        draw(visual);
        run_ex(visual, ":set ft=");
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            let file = ws.active_file().unwrap();
            assert_eq!(file.language_override, None);
            assert_eq!(file.detected_language.as_ref(), "python");
            assert_eq!(ws.effective_language_display(file), "python");
            assert_eq!(file.editor.read(cx).language_name(), "python");
        });

        // 4. :f tool.rs rebinds destination and switches detected language to rust.
        run_ex(visual, ":f tool.rs");
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            let file = ws.active_file().unwrap();
            assert_eq!(file.detected_language.as_ref(), "rust");
            assert_eq!(ws.effective_language_display(file), "rust");
            assert_eq!(file.editor.read(cx).language_name(), "rust");
        });
        assert!(!root.join("tool.rs").exists());

        // 5. :w writes tool.rs to disk.
        run_ex(visual, ":w");
        assert!(root.join("tool.rs").is_file());
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            assert_eq!(ws.tabs.active(), Some(Path::new("tool.rs")));
            assert!(!ws.tab_is_dirty(Path::new("tool.rs")));
        });
    })
}

#[::core::prelude::v1::test]
fn vim_ex_saveas_tabedit_and_filetype_commands() -> anyhow::Result<()> {
    use gpui_component::notification::NotificationType;

    with_vim_repository(
        "main.txt",
        "seed body\n",
        &[("sub/extra.rs", "fn main() {}\n")],
        |visual, workspace| {
            let root =
                visual.update(|_, cx| workspace.read(cx).repository.as_ref().unwrap().root.clone());

            // :f named_draft.txt opens a new draft tab; :sav saved_from_draft.txt keeps the draft tab and opens the saved file in a new tab.
            run_ex(visual, ":f named_draft.txt");
            let draft_key =
                visual.update(|_, cx| workspace.read(cx).tabs.active().unwrap().to_path_buf());
            assert!(crate::workspace::untitled::is_untitled(&draft_key));
            run_ex(visual, ":sav saved_from_draft.txt");
            wait_for_preview_key_state(visual, |_, cx| {
                workspace.read(cx).tabs.active() == Some(Path::new("saved_from_draft.txt"))
            });
            assert_eq!(
                fs::read_to_string(root.join("saved_from_draft.txt")).unwrap(),
                "seed body\n"
            );
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                assert!(ws.tabs.index(Path::new("main.txt")).is_some());
                assert!(ws.tabs.index(&draft_key).is_some());
                assert_eq!(ws.tabs.active(), Some(Path::new("saved_from_draft.txt")));
            });

            // :tabe sub/extra.rs opens extra.rs in a new tab; :tabnew opens an untitled tab.
            run_ex(visual, ":tabe sub/extra.rs");
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                assert_eq!(ws.tabs.active(), Some(Path::new("sub/extra.rs")));
                assert!(ws.tabs.index(Path::new("saved_from_draft.txt")).is_some());
            });
            run_ex(visual, ":tabnew");
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                assert!(crate::workspace::untitled::is_untitled(
                    ws.tabs.active().unwrap()
                ));
            });

            // :filetype / :ft query, set override, and reset.
            run_ex(visual, ":e main.txt");
            run_ex(visual, ":filetype");
            let (kind, msg) = latest_toast(visual, workspace).unwrap();
            assert!(matches!(kind, NotificationType::Info));
            assert_eq!(msg, "  filetype=text");

            run_ex(visual, ":filetype python");
            visual.update(|_, cx| {
                let file = workspace.read(cx).active_file().unwrap();
                assert_eq!(file.language_override.as_deref(), Some("python"));
                assert_eq!(file.editor.read(cx).language_name(), "python");
            });

            run_ex(visual, ":ft=rust");
            run_ex(visual, ":ft?");
            assert_eq!(
                latest_toast(visual, workspace).unwrap().1,
                "  filetype=rust"
            );

            run_ex(visual, ":filetype reset");
            visual.update(|_, cx| {
                let file = workspace.read(cx).active_file().unwrap();
                assert_eq!(file.language_override, None);
                assert_eq!(file.detected_language.as_ref(), "text");
            });
        },
    )
}

#[::core::prelude::v1::test]
fn vim_ex_command_completion_history_and_editing() -> anyhow::Result<()> {
    with_vim_repository(
        "notes.txt",
        "hello\n",
        &[
            ("src/alpha.rs", "pub fn a() {}\n"),
            ("src/beta.rs", "pub fn b() {}\n"),
        ],
        |visual, workspace| {
            // 1. Bare : does not auto-open completion; Up/Down recalls history after running a command.
            run_ex(visual, ":filetype python");
            visual.simulate_input(":");
            draw(visual);
            assert!(visual.debug_bounds("vim-ex-completion").is_none());
            visual.simulate_keystrokes("up");
            draw(visual);
            assert!(
                visual
                    .debug_bounds("status-vim-command: :filetype python")
                    .is_some()
            );
            visual.simulate_keystrokes("ctrl-u");
            draw(visual);
            assert!(visual.debug_bounds("status-vim-command: :").is_some());

            // 2. Tab on bare : opens command completion; Ctrl+e dismisses it.
            visual.simulate_keystrokes("tab");
            draw(visual);
            assert!(visual.debug_bounds("vim-ex-completion").is_some());
            visual.simulate_keystrokes("ctrl-e");
            draw(visual);
            assert!(visual.debug_bounds("vim-ex-completion").is_none());
            visual.simulate_keystrokes("escape");
            draw(visual);

            // 3. Command completion: :filet -> Tab completes to :filetype  and shows filetype candidates.
            visual.simulate_input(":filet");
            draw(visual);
            assert!(visual.debug_bounds("vim-ex-completion").is_some());
            visual.simulate_keystrokes("tab");
            draw(visual);
            assert!(
                visual
                    .debug_bounds("status-vim-command: :filetype ")
                    .is_some()
            );
            assert!(visual.debug_bounds("vim-ex-completion").is_some());

            // Complete "rust" and execute with Enter.
            visual.simulate_input("rus");
            draw(visual);
            visual.simulate_keystrokes("down enter");
            draw(visual);
            visual.update(|_, cx| {
                assert_eq!(
                    workspace
                        .read(cx)
                        .active_file()
                        .unwrap()
                        .language_override
                        .as_deref(),
                    Some("rust")
                );
            });

            // 4. Path completion: :e src/ lists src children, selecting alpha.rs opens it in a new tab.
            visual.simulate_input(":e src");
            draw(visual);
            assert!(visual.debug_bounds("vim-ex-completion").is_some());
            visual.simulate_keystrokes("down enter");
            draw(visual);
            assert!(visual.debug_bounds("status-vim-command: :e src/").is_some());
            assert!(visual.debug_bounds("vim-ex-completion").is_some());
            visual.simulate_input("al");
            draw(visual);
            visual.simulate_keystrokes("down enter");
            draw(visual);
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                assert_eq!(ws.tabs.active(), Some(Path::new("src/alpha.rs")));
                assert!(ws.tabs.index(Path::new("notes.txt")).is_some());
            });

            // 5. Ctrl+w deletes path segment back, clipboard paste inserts text.
            visual.simulate_input(":e src/beta.rs");
            draw(visual);
            visual.simulate_keystrokes("ctrl-w");
            draw(visual);
            assert!(visual.debug_bounds("status-vim-command: :e src/").is_some());
            visual.simulate_keystrokes("escape");
            draw(visual);

            visual.write_to_clipboard(gpui::ClipboardItem::new_string("e src/beta.rs".into()));
            visual.simulate_input(":");
            #[cfg(target_os = "macos")]
            visual.simulate_keystrokes("cmd-v");
            #[cfg(not(target_os = "macos"))]
            visual.simulate_keystrokes("ctrl-v");
            draw(visual);
            assert!(
                visual
                    .debug_bounds("status-vim-command: :e src/beta.rs")
                    .is_some()
            );
            visual.simulate_keystrokes("enter");
            draw(visual);
            visual.update(|_, cx| {
                assert_eq!(
                    workspace.read(cx).tabs.active(),
                    Some(Path::new("src/beta.rs"))
                );
            });

            // 6. Close all tabs and verify : works from empty Editor view.
            run_ex(visual, ":qa!");
            visual.update(|_, cx| assert!(workspace.read(cx).tabs.active().is_none()));
            run_ex(visual, ":e notes.txt");
            visual.update(|_, cx| {
                assert_eq!(
                    workspace.read(cx).tabs.active(),
                    Some(Path::new("notes.txt"))
                );
            });
        },
    )
}

#[::core::prelude::v1::test]
fn status_bar_file_path_interactions_and_leader_overlay() -> anyhow::Result<()> {
    use gpui_component::{ThemeMode, notification::NotificationType};

    with_vim_repository("src/app.rs", "fn main() {}\n", &[], |visual, workspace| {
        // Left-click copies relative path and triggers toast.
        let path_bounds = visual.debug_bounds("status-file-path").unwrap();
        visual.simulate_click(path_bounds.center(), Modifiers::none());
        draw(visual);
        assert_eq!(
            visual.read_from_clipboard().and_then(|item| item.text()),
            Some("src/app.rs".into())
        );
        let (kind, msg) = latest_toast(visual, workspace).unwrap();
        assert!(matches!(kind, NotificationType::Info));
        assert!(msg.contains("src/app.rs"), "msg={msg}");

        // :f src/copy.rs creates named draft; status-file-path stays interactive and copies repo-relative path.
        run_ex(visual, ":f src/copy.rs");
        let draft_bounds = visual.debug_bounds("status-file-path").unwrap();
        visual.simulate_click(draft_bounds.center(), Modifiers::none());
        draw(visual);
        assert_eq!(
            visual.read_from_clipboard().and_then(|item| item.text()),
            Some("src/copy.rs".into())
        );

        // Right-click opens context menu on status-file-path.
        visual.simulate_mouse_down(draft_bounds.center(), MouseButton::Right, Modifiers::none());
        visual.simulate_mouse_up(draft_bounds.center(), MouseButton::Right, Modifiers::none());
        draw(visual);
        assert!(visual.debug_bounds("popup-menu-surface").is_some());
        visual.simulate_keystrokes("escape");
        draw(visual);

        // Space leader & g overlay render in both Light and Dark themes with expected bounds & keys.
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            visual.update(|_, cx| crate::workspace::apply_theme(mode, cx));
            draw(visual);
            let status = visual.debug_bounds("workspace-status").unwrap();
            visual.simulate_keystrokes("space");
            visual.executor().advance_clock(HINT_DELAY);
            draw(visual);
            let leader = visual.debug_bounds("vim-leader").unwrap();
            assert_eq!(leader.size.width, px(320.));
            assert_eq!(status.top() - leader.bottom(), px(8.));
            assert!(visual.debug_bounds("vim-leader-key-g").is_some());
            assert!(visual.debug_bounds("vim-leader-key-Space").is_some());
            let key_1 = visual.debug_bounds("vim-leader-key-1").unwrap();
            let key_2 = visual.debug_bounds("vim-leader-key-2").unwrap();
            let key_3 = visual.debug_bounds("vim-leader-key-3").unwrap();
            let key_space = visual.debug_bounds("vim-leader-key-Space").unwrap();
            assert!(key_1.top() < key_2.top());
            assert!(key_2.top() < key_3.top());
            assert!(key_3.top() < key_space.top());
            let space_code = visual.debug_bounds("vim-leader-key-code-Space").unwrap();
            let g_code = visual.debug_bounds("vim-leader-key-code-g").unwrap();
            let space_label = visual.debug_bounds("vim-leader-key-label-Space").unwrap();
            let g_label = visual.debug_bounds("vim-leader-key-label-g").unwrap();
            assert!(space_code.size.width > g_code.size.width);
            assert!(g_code.left() > space_code.left());
            assert!((space_code.right() - g_code.right()).abs() <= px(1.));
            assert!((space_label.left() - space_code.right() - px(16.)).abs() <= px(1.));
            assert!((g_label.left() - g_code.right() - px(16.)).abs() <= px(1.));
            visual.simulate_keystrokes("g");
            draw(visual);
            let submenu = visual.debug_bounds("vim-leader").unwrap();
            assert_eq!(submenu.size.width, px(320.));
            assert!(visual.debug_bounds("vim-leader-key-s").is_some());
            let row = visual.debug_bounds("vim-leader-key-s").unwrap();
            let g_code = visual.debug_bounds("vim-leader-key-code-g").unwrap();
            let s_code = visual.debug_bounds("vim-leader-key-code-s").unwrap();
            let s_label = visual.debug_bounds("vim-leader-key-label-s").unwrap();
            assert!((g_code.right() - s_code.right()).abs() <= px(1.));
            assert!((s_code.left() - row.left()).abs() <= px(2.));
            assert!((s_label.left() - s_code.right() - px(16.)).abs() <= px(1.));
            visual.simulate_keystrokes("escape");
            draw(visual);
        }
    })
}

#[::core::prelude::v1::test]
fn vim_ex_indentation_options_retab_completions_and_soft_tab_delete() -> anyhow::Result<()> {
    use gpui_component::notification::NotificationType;

    with_vim_repository(
        "main.rs",
        "\ta\tb\n\tc\td\n    e\tf\n",
        &[],
        |visual, workspace| {
            let tab_settings = |visual: &mut VisualTestContext| {
                visual.update(|_, cx| {
                    workspace
                        .read(cx)
                        .active_file()
                        .unwrap()
                        .editor
                        .read(cx)
                        .tab_settings()
                })
            };
            let buffer_text = |visual: &mut VisualTestContext| {
                visual.update(|_, cx| {
                    workspace
                        .read(cx)
                        .active_file()
                        .unwrap()
                        .editor
                        .read(cx)
                        .text()
                        .to_string()
                })
            };

            // 1. :set ts=4 / sw=2 / noet / et! / queries / invalid values
            run_ex(visual, ":set ts=4");
            assert_eq!(tab_settings(visual).tab_size, 4);
            run_ex(visual, ":set ts?");
            let (kind, msg) = latest_toast(visual, workspace).unwrap();
            assert!(matches!(kind, NotificationType::Info));
            assert_eq!(msg, "  tabstop=4");

            run_ex(visual, ":set sw=2");
            assert_eq!(tab_settings(visual).tab_size, 2);
            run_ex(visual, ":set sw?");
            assert_eq!(latest_toast(visual, workspace).unwrap().1, "  shiftwidth=2");

            run_ex(visual, ":set noet");
            assert!(tab_settings(visual).hard_tabs);
            run_ex(visual, ":set et?");
            assert_eq!(latest_toast(visual, workspace).unwrap().1, "noexpandtab");

            run_ex(visual, ":set et!");
            assert!(!tab_settings(visual).hard_tabs);
            run_ex(visual, ":set et?");
            assert_eq!(latest_toast(visual, workspace).unwrap().1, "  expandtab");

            run_ex(visual, ":setlocal ts=4");
            assert_eq!(tab_settings(visual).tab_size, 4);

            for bad in [":set ts=0", ":set ts=no", ":retab 99"] {
                run_ex(visual, bad);
                let (kind, _) = latest_toast(visual, workspace).unwrap();
                assert!(matches!(kind, NotificationType::Error), "{bad}");
            }

            // 2. :retab (leading tabs only) and undo atomicity
            run_ex(visual, ":retab");
            assert_eq!(buffer_text(visual), "    a\tb\n    c\td\n    e\tf\n");
            visual.update(|_, cx| {
                let file = workspace.read(cx).active_file().unwrap();
                assert_eq!(file.editor.read(cx).selection_endpoints().count(), 1);
            });
            assert_source(
                visual,
                workspace,
                "u",
                &[],
                (0, 0),
                "\ta\tb\n\tc\td\n    e\tf\n",
            );

            // 3. :retab! converts inline tabs too, and :set noet + :retab! converts spaces back to tabs
            run_ex(visual, ":retab!");
            assert_eq!(buffer_text(visual), "    a   b\n    c   d\n    e   f\n");
            run_ex(visual, ":set noet");
            run_ex(visual, ":retab!");
            assert_eq!(buffer_text(visual), "\ta\tb\n\tc\td\n\te\tf\n");
            visual.update(|_, cx| {
                let file = workspace.read(cx).active_file().unwrap();
                assert_eq!(file.editor.read(cx).selection_endpoints().count(), 1);
            });

            // Undo :retab! atomically
            visual.simulate_keystrokes("u");
            draw(visual);
            assert_eq!(buffer_text(visual), "    a   b\n    c   d\n    e   f\n");

            // 4. Visual range :'<,'>retab and line range :1,2retab 2
            run_ex(visual, ":set et ts=4");
            reset_editor(visual, workspace, "\ta\n\tb\n\tc\n");
            visual.simulate_keystrokes("g g shift-v j escape");
            draw(visual);
            run_ex(visual, ":'<,'>retab");
            assert_eq!(buffer_text(visual), "    a\n    b\n\tc\n");
            visual.simulate_keystrokes("u");
            draw(visual);
            assert_eq!(buffer_text(visual), "\ta\n\tb\n\tc\n");

            run_ex(visual, ":1,2retab 2");
            assert_eq!(buffer_text(visual), "    a\n    b\n\tc\n");
            assert_eq!(tab_settings(visual).tab_size, 2);

            // Re-indenting from 2-column tabs after :set ts=2 expands \t to 2 spaces
            run_ex(visual, ":3retab");
            assert_eq!(buffer_text(visual), "    a\n    b\n  c\n");

            // 5. Ex completions for :retab and :set ts/sw/et/noet
            visual.simulate_input(":ret");
            draw(visual);
            assert!(visual.debug_bounds("vim-ex-completion").is_some());
            visual.simulate_keystrokes("tab");
            draw(visual);
            assert!(visual.debug_bounds("status-vim-command: :retab").is_some());
            visual.simulate_keystrokes("escape");
            draw(visual);

            for (typed, expected_selector) in [
                (":set ts", "status-vim-command: :set ts="),
                (":set sw", "status-vim-command: :set sw="),
                (":set et", "status-vim-command: :set et"),
                (":set noet", "status-vim-command: :set noet"),
            ] {
                visual.simulate_input(typed);
                draw(visual);
                assert!(
                    visual.debug_bounds("vim-ex-completion").is_some(),
                    "{typed}"
                );
                visual.simulate_keystrokes("tab");
                draw(visual);
                assert!(
                    visual.debug_bounds(expected_selector).is_some(),
                    "typed={typed}, expected={expected_selector}"
                );
                visual.simulate_keystrokes("escape");
                draw(visual);
            }

            // 6. Insert Backspace soft-tab delete in repository mode
            run_ex(visual, ":set et ts=4");
            reset_editor(visual, workspace, "        fn main() {}\n");
            visual.simulate_keystrokes("0 8 l i backspace");
            draw(visual);
            assert_eq!(buffer_text(visual), "    fn main() {}\n");
            visual.simulate_keystrokes("backspace");
            draw(visual);
            assert_eq!(buffer_text(visual), "fn main() {}\n");
            visual.simulate_keystrokes("escape u");
            draw(visual);
            assert_eq!(buffer_text(visual), "        fn main() {}\n");
        },
    )?;

    // 7. Insert Ctrl-H and Backspace soft-tab delete in standalone code file
    let fixture = tempfile::tempdir()?;
    let path = fixture.path().join("standalone.rs");
    let config = fixture.path().join("config.toml");
    fs::write(&path, "        fn main() {}\n")?;
    fs::write(
        &config,
        "[keyboard]\nvim_mode = true\n[lsp]\nenabled = false\n",
    )?;
    let store = Arc::new(Store::new(fixture.path().join("state"))?);
    let config = ConfigFile::load(Some(config));
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    app.update(gpui_component::init);
    let handle = app.update(|cx| {
        Workspace::open_standalone_files(store, config, vec![path], None, None, true, cx)
    })?;
    let workspace = app.update_window(handle, |root, _, cx| {
        root.downcast::<Root>()
            .unwrap()
            .read(cx)
            .view()
            .clone()
            .downcast::<Workspace>()
            .unwrap()
    })?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    draw(&mut visual);
    let standalone_text = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .active_file()
                .unwrap()
                .editor
                .read(cx)
                .text()
                .to_string()
        })
    };
    run_ex(&mut visual, ":set et ts=4");
    visual.simulate_keystrokes("0 8 l i ctrl-h");
    draw(&mut visual);
    assert_eq!(standalone_text(&mut visual), "    fn main() {}\n");
    visual.simulate_keystrokes("ctrl-h");
    draw(&mut visual);
    assert_eq!(standalone_text(&mut visual), "fn main() {}\n");
    visual.simulate_keystrokes("escape u");
    draw(&mut visual);
    assert_eq!(standalone_text(&mut visual), "        fn main() {}\n");
    Ok(())
}

#[::core::prelude::v1::test]
fn vim_git_single_file_navigation_does_not_reenter_workspace() -> anyhow::Result<()> {
    let fixture = tempfile::tempdir()?;
    let repository = fixture.path().join("repo");
    let config = fixture.path().join("config.toml");
    fs::create_dir(&repository)?;
    let git = |args: &[&str]| -> anyhow::Result<()> {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&repository)
                .args(args)
                .status()?
                .success()
        );
        Ok(())
    };
    git(&["init", "-q"])?;
    git(&["config", "user.name", "Tester"])?;
    git(&["config", "user.email", "tester@example.invalid"])?;
    git(&["config", "commit.gpgsign", "false"])?;
    fs::write(repository.join("a.rs"), "fn a() {}\n")?;
    fs::write(repository.join("b.rs"), "fn b() {}\n")?;
    git(&["add", "a.rs", "b.rs"])?;
    git(&["commit", "-qm", "Initial"])?;
    fs::write(repository.join("a.rs"), "fn a() { let x = 1; }\n")?;
    fs::write(repository.join("b.rs"), "fn b() { let y = 2; }\n")?;
    fs::write(
        &config,
        "[keyboard]\nvim_mode = true\n[lsp]\nenabled = false\n",
    )?;
    let store = Arc::new(Store::new(fixture.path().join("state"))?);
    let config = ConfigFile::load(Some(config));
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    app.update(gpui_component::init);
    let mut workspace = None;
    let (_, visual) = app.add_window_view(|window, cx| {
        let view =
            cx.new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
        workspace = Some(view.clone());
        Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();
    visual.simulate_resize(size(px(1200.), px(760.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_repository(
                super::super::Location {
                    root: repository.clone(),
                    file: Some(PathBuf::from("a.rs")),
                },
                window,
                cx,
            );
        });
    });
    draw(visual);

    visual.simulate_keystrokes("space g s");
    let wait_ready =
        |visual: &mut VisualTestContext,
         ready: &dyn Fn(&super::super::git_panel::GitPanel, &App) -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                visual
                    .executor()
                    .advance_clock(std::time::Duration::from_millis(50));
                draw(visual);
                let done = visual.update(|_, cx| {
                    workspace
                        .read(cx)
                        .git
                        .as_ref()
                        .is_some_and(|panel| ready(panel.read(cx), cx))
                });
                if done {
                    return;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "Timed out waiting for GitPanel"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
    wait_ready(visual, &|panel, cx| {
        panel.review_ready() && panel.active_diff_paths(cx).len() == 2
    });

    let panel = visual.update(|_, cx| workspace.read(cx).git.clone().unwrap());
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.toggle_single_file_for_test(cx);
            panel.focus_vim_tree_for_test(window, cx);
        });
    });
    draw(visual);
    assert_eq!(
        visual.update(|_, cx| panel.read(cx).active_diff_paths(cx)),
        vec!["a.rs".to_string()]
    );

    visual.simulate_keystrokes("j");
    draw(visual);
    assert_eq!(
        visual.update(|_, cx| panel.read(cx).active_diff_paths(cx)),
        vec!["b.rs".to_string()]
    );

    visual.simulate_keystrokes("k");
    draw(visual);
    assert_eq!(
        visual.update(|_, cx| panel.read(cx).active_diff_paths(cx)),
        vec!["a.rs".to_string()]
    );

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.switch_view(WorkspaceView::Editor, window, cx);
            this.open_file(PathBuf::from("b.rs"), false, window, cx);
        });
    });
    draw(visual);

    visual.simulate_keystrokes("space g d");
    draw(visual);
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert_eq!(ws.view, WorkspaceView::Git);
        assert_eq!(
            panel.read(cx).active_diff_paths(cx),
            vec!["b.rs".to_string()]
        );
    });

    Ok(())
}

#[::core::prelude::v1::test]
fn vim_leader_file_operations_and_tree_creation() -> anyhow::Result<()> {
    with_vim_repository(
        "src/main.rs",
        "fn main() {}\n",
        &[("src/lib.rs", "pub fn lib() {}\n")],
        |visual, workspace| {
            let root =
                visual.update(|_, cx| workspace.read(cx).repository.as_ref().unwrap().root.clone());
            let wait_for = |visual: &mut VisualTestContext,
                            cond: &dyn Fn(&Workspace, &App) -> bool,
                            what: &str| {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                loop {
                    visual
                        .executor()
                        .advance_clock(std::time::Duration::from_millis(50));
                    draw(visual);
                    if visual.update(|_, cx| cond(workspace.read(cx), cx)) {
                        return;
                    }
                    assert!(
                        std::time::Instant::now() < deadline,
                        "Timed out waiting for {what}"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            };

            // Wait for initial repository tree rows to load.
            wait_for(visual, &|ws, _| !ws.rows.is_empty(), "initial tree rows");

            // Space f n creates a new untitled draft tab.
            let initial_tabs = visual.update(|_, cx| workspace.read(cx).tabs.paths().len());
            visual.simulate_keystrokes("space f n");
            draw(visual);
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                assert_eq!(ws.tabs.paths().len(), initial_tabs + 1);
                assert!(super::super::untitled::is_untitled(
                    ws.tabs.active().unwrap()
                ));
            });

            // Close draft, edit src/main.rs and src/lib.rs, then save via Space f s and Space f W.
            visual.simulate_keystrokes("space b d");
            draw(visual);
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.open_file(PathBuf::from("src/main.rs"), false, window, cx);
                });
            });
            draw(visual);
            visual.simulate_keystrokes("o a escape");
            draw(visual);
            assert!(
                visual.update(|_, cx| workspace.read(cx).tab_is_dirty(Path::new("src/main.rs")))
            );
            visual.simulate_keystrokes("space f s");
            wait_for(
                visual,
                &|ws, _| !ws.tab_is_dirty(Path::new("src/main.rs")),
                "Space f s save",
            );

            // Dirty both files and save all with Space f W.
            visual.simulate_keystrokes("o b escape");
            draw(visual);
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.open_file(PathBuf::from("src/lib.rs"), false, window, cx);
                });
            });
            draw(visual);
            visual.simulate_keystrokes("o c escape");
            draw(visual);
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                assert!(ws.tab_is_dirty(Path::new("src/main.rs")));
                assert!(ws.tab_is_dirty(Path::new("src/lib.rs")));
            });
            visual.simulate_keystrokes("space f shift-w");
            wait_for(
                visual,
                &|ws, _| {
                    !ws.tab_is_dirty(Path::new("src/main.rs"))
                        && !ws.tab_is_dirty(Path::new("src/lib.rs"))
                },
                "Space f W save all",
            );

            // Hide sidebar, then Space f a from src/lib.rs opens inline file creation inside src/.
            visual.update(|_, cx| {
                workspace.update(cx, |this, _| this.set_file_tree_visible(false));
            });
            draw(visual);
            visual.simulate_keystrokes("space f a");
            draw(visual);
            assert!(visual.debug_bounds("workspace-tree-edit").is_some());
            visual.simulate_keystrokes("n e s t e d / d i r / n e w . r s enter");
            wait_for(
                visual,
                &|ws, _| !ws.tree_busy && root.join("src/nested/dir/new.rs").is_file(),
                "nested file creation via Space f a",
            );

            // Space f d from src/nested/dir/new.rs creates nested directory inside src/nested/dir/.
            visual.simulate_keystrokes("space f d");
            draw(visual);
            assert!(visual.debug_bounds("workspace-tree-edit").is_some());
            visual.simulate_keystrokes("s u b / f o l d e r enter");
            wait_for(
                visual,
                &|ws, _| !ws.tree_busy && root.join("src/nested/dir/sub/folder").is_dir(),
                "nested dir creation via Space f d",
            );

            // Focus file tree on src/main.rs and press `a` to create a sibling file.
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.focus_tree(PathBuf::from("src/main.rs"), window, cx);
                });
            });
            draw(visual);
            visual.simulate_keystrokes("a");
            draw(visual);
            assert!(visual.debug_bounds("workspace-tree-edit").is_some());
            visual.simulate_keystrokes("s i b l i n g . r s enter");
            wait_for(
                visual,
                &|ws, _| !ws.tree_busy && root.join("src/sibling.rs").is_file(),
                "sibling file creation via tree `a`",
            );

            // Trailing slash with `a` creates a directory.
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.focus_tree(PathBuf::from("src/main.rs"), window, cx);
                });
            });
            draw(visual);
            visual.simulate_keystrokes("a");
            draw(visual);
            visual.simulate_keystrokes("t r a i l i n g / enter");
            wait_for(
                visual,
                &|ws, _| !ws.tree_busy && root.join("src/trailing").is_dir(),
                "directory creation via trailing slash",
            );

            // Tree `A` creates a directory.
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.focus_tree(PathBuf::from("src/main.rs"), window, cx);
                });
            });
            draw(visual);
            visual.simulate_keystrokes("shift-a");
            draw(visual);
            visual.simulate_keystrokes("c r e a t e d enter");
            wait_for(
                visual,
                &|ws, _| !ws.tree_busy && root.join("src/created").is_dir(),
                "directory creation via tree `A`",
            );
        },
    )
}

#[::core::prelude::v1::test]
fn vim_leader_tab_and_ui_commands() -> anyhow::Result<()> {
    with_vim_repository(
        "notes.md",
        "# Hello\n\nBody text.\n",
        &[
            ("a.rs", "fn a() {}\n"),
            ("b.rs", "fn b() {}\n"),
            ("c.rs", "fn c() {}\n"),
            ("proof.lean", "theorem t : True := trivial\n"),
        ],
        |visual, workspace| {
            // Open multiple tabs in order: notes.md, a.rs, b.rs, c.rs.
            for path in ["a.rs", "b.rs", "c.rs"] {
                visual.update(|window, cx| {
                    workspace.update(cx, |this, cx| {
                        this.open_file(PathBuf::from(path), false, window, cx);
                    });
                });
                draw(visual);
            }
            // Space b b switches between c.rs and b.rs.
            visual.simulate_keystrokes("space b b");
            draw(visual);
            assert_eq!(
                visual.update(|_, cx| workspace.read(cx).tabs.active().map(Path::to_path_buf)),
                Some(PathBuf::from("b.rs"))
            );
            visual.simulate_keystrokes("space b b");
            draw(visual);
            assert_eq!(
                visual.update(|_, cx| workspace.read(cx).tabs.active().map(Path::to_path_buf)),
                Some(PathBuf::from("c.rs"))
            );

            // Switch back to b.rs and close tabs to the right (c.rs).
            visual.simulate_keystrokes("space b b space b r");
            draw(visual);
            assert_eq!(
                visual.update(|_, cx| workspace.read(cx).tabs.paths().to_vec()),
                vec![
                    PathBuf::from("notes.md"),
                    PathBuf::from("a.rs"),
                    PathBuf::from("b.rs")
                ]
            );

            // Dirty b.rs and run Space b s (close saved tabs) -> only b.rs remains.
            visual.simulate_keystrokes("o / / d i r t y escape");
            draw(visual);
            visual.simulate_keystrokes("space b s");
            draw(visual);
            assert_eq!(
                visual.update(|_, cx| workspace.read(cx).tabs.paths().to_vec()),
                vec![PathBuf::from("b.rs")]
            );

            // Save b.rs, open notes.md and a.rs, then Space b o closes others leaving only a.rs.
            visual.simulate_keystrokes("space f s");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                visual
                    .executor()
                    .advance_clock(std::time::Duration::from_millis(50));
                draw(visual);
                if !visual.update(|_, cx| workspace.read(cx).tab_is_dirty(Path::new("b.rs"))) {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "Timed out saving b.rs"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.open_file(PathBuf::from("notes.md"), false, window, cx);
                    this.open_file(PathBuf::from("a.rs"), false, window, cx);
                });
            });
            draw(visual);
            visual.simulate_keystrokes("space b o");
            draw(visual);
            assert_eq!(
                visual.update(|_, cx| workspace.read(cx).tabs.paths().to_vec()),
                vec![PathBuf::from("a.rs")]
            );

            // Space b a closes all tabs (a.rs is clean).
            visual.simulate_keystrokes("space b a");
            draw(visual);
            assert!(visual.update(|_, cx| workspace.read(cx).tabs.paths().is_empty()));

            // Re-open notes.md to test UI toggles, preview cycle, language picker, and Lean group.
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.open_file(PathBuf::from("notes.md"), false, window, cx);
                });
            });
            draw(visual);

            // Space u e hides and shows sidebar, restoring focus when hidden from tree.
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.set_file_tree_visible(true);
                    this.tree.tree_focus.focus(window, cx);
                });
            });
            draw(visual);
            visual.simulate_keystrokes("space u e");
            draw(visual);
            visual.update(|window, cx| {
                let ws = workspace.read(cx);
                assert!(!ws.session.panels.editor_tree);
                assert!(!ws.tree.tree_focus.is_focused(window));
            });
            visual.simulate_keystrokes("space u e");
            draw(visual);
            assert!(visual.update(|_, cx| workspace.read(cx).session.panels.editor_tree));

            // Space u p cycles markdown preview mode.
            let mode_before =
                visual.update(|_, cx| workspace.read(cx).active_editor_preview_mode());
            visual.simulate_keystrokes("space u p");
            draw(visual);
            let mode_after = visual.update(|_, cx| workspace.read(cx).active_editor_preview_mode());
            let expected_after = match mode_before {
                crate::session::EditorPreviewMode::Full => crate::session::EditorPreviewMode::Split,
                crate::session::EditorPreviewMode::Split => {
                    crate::session::EditorPreviewMode::Source
                }
                crate::session::EditorPreviewMode::Source => {
                    crate::session::EditorPreviewMode::Full
                }
            };
            assert_eq!(mode_after, expected_after);
            // Return to source mode for editor toggles.
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.set_editor_preview_mode(
                        Path::new("notes.md"),
                        crate::session::EditorPreviewMode::Source,
                    );
                    this.focus_workspace_content(None, window, cx);
                });
            });
            draw(visual);

            // Space u w / u h / u n / u W toggle editor settings.
            let before = visual.update(|_, cx| {
                let ws = workspace.read(cx);
                let cfg = ws.config.current();
                (
                    ws.active_file().unwrap().wrap,
                    cfg.editor.inlay_hints,
                    cfg.editor.line_numbers,
                    cfg.editor.render_whitespace,
                )
            });
            visual.simulate_keystrokes("space u w");
            visual.simulate_keystrokes("space u h");
            visual.simulate_keystrokes("space u n");
            visual.simulate_keystrokes("space u shift-w");
            draw(visual);
            let after = visual.update(|_, cx| {
                let ws = workspace.read(cx);
                let cfg = ws.config.current();
                (
                    ws.active_file().unwrap().wrap,
                    cfg.editor.inlay_hints,
                    cfg.editor.line_numbers,
                    cfg.editor.render_whitespace,
                )
            });
            assert_ne!(after.0, before.0);
            assert_ne!(after.1, before.1);
            assert_ne!(after.2, before.2);
            assert_ne!(after.3, before.3);

            // Space u t cycles theme.
            let theme_before =
                visual.update(|_, cx| workspace.read(cx).config.current().appearance.theme);
            visual.simulate_keystrokes("space u t");
            draw(visual);
            let theme_after =
                visual.update(|_, cx| workspace.read(cx).config.current().appearance.theme);
            assert_eq!(theme_after, theme_before.next());

            // Space c l opens the language picker.
            visual.simulate_keystrokes("space c l");
            draw(visual);
            assert!(visual.update(|_, cx| workspace.read(cx).language_picker.open));
            visual.simulate_keystrokes("escape");
            draw(visual);

            // Lean group is hidden for notes.md and visible for proof.lean.
            visual.simulate_keystrokes("space");
            visual.executor().advance_clock(HINT_DELAY);
            draw(visual);
            assert!(visual.debug_bounds("vim-leader-key-l").is_none());
            visual.simulate_keystrokes("escape");
            draw(visual);

            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.open_file(PathBuf::from("proof.lean"), false, window, cx);
                });
            });
            draw(visual);
            visual.simulate_keystrokes("space");
            visual.executor().advance_clock(HINT_DELAY);
            draw(visual);
            assert!(visual.debug_bounds("vim-leader-key-l").is_some());
            visual.simulate_keystrokes("l");
            draw(visual);
            assert!(visual.debug_bounds("vim-leader-key-i").is_some());
            assert!(visual.debug_bounds("vim-leader-key-r").is_some());
            visual.simulate_keystrokes("escape");
            draw(visual);

            // Space f t opens terminal, Space u T maximizes it.
            visual.simulate_keystrokes("space f t");
            draw(visual);
            assert!(visual.update(|_, cx| workspace.read(cx).terminal_open()));
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.focus_workspace_content(None, window, cx);
                });
            });
            draw(visual);
            visual.simulate_keystrokes("space u shift-t");
            draw(visual);
            assert!(visual.update(|_, cx| workspace.read(cx).terminal_maximized()));
        },
    )
}

#[::core::prelude::v1::test]
fn vim_leader_git_file_history_and_hunk_preview() -> anyhow::Result<()> {
    let fixture = tempfile::tempdir()?;
    let repository = fixture.path().join("repo");
    let config = fixture.path().join("config.toml");
    let git = |args: &[&str]| -> anyhow::Result<()> {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&repository)
                .args(args)
                .status()?
                .success()
        );
        Ok(())
    };
    fs::create_dir(&repository)?;
    git(&["init", "-q"])?;
    git(&["config", "user.name", "Tester"])?;
    git(&["config", "user.email", "tester@example.invalid"])?;
    git(&["config", "commit.gpgsign", "false"])?;
    fs::write(repository.join("a.rs"), "line 1\nline 2\nline 3\n")?;
    git(&["add", "a.rs"])?;
    git(&["commit", "-qm", "Initial"])?;
    fs::write(repository.join("a.rs"), "line 1\nline 2 modified\nline 3\n")?;
    fs::write(
        &config,
        "[keyboard]\nvim_mode = true\n[lsp]\nenabled = false\n",
    )?;
    let store = Arc::new(Store::new(fixture.path().join("state"))?);
    let config = ConfigFile::load(Some(config));
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    app.update(gpui_component::init);
    let mut workspace = None;
    let (_, visual) = app.add_window_view(|window, cx| {
        let view =
            cx.new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
        workspace = Some(view.clone());
        Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();
    visual.simulate_resize(size(px(1200.), px(760.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_repository(
                super::super::Location {
                    root: repository.clone(),
                    file: Some(PathBuf::from("a.rs")),
                },
                window,
                cx,
            );
        });
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        visual
            .executor()
            .advance_clock(std::time::Duration::from_millis(50));
        draw(visual);
        let ready = visual.update(|_, cx| {
            workspace
                .read(cx)
                .active_file()
                .and_then(|file| file.git.changes_for_test())
                .is_some()
        });
        if ready {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "Timed out waiting for editor git changes"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    // Move to the modified line (line 2) and toggle inline hunk preview with Space g p.
    visual.simulate_keystrokes("j space g p");
    draw(visual);
    assert!(visual.update(|_, cx| {
        workspace
            .read(cx)
            .active_file()
            .is_some_and(|file| file.git.selected_for_test().is_some())
    }));
    visual.simulate_keystrokes("space g p");
    draw(visual);
    assert!(visual.update(|_, cx| {
        workspace
            .read(cx)
            .active_file()
            .is_some_and(|file| file.git.selected_for_test().is_none())
    }));

    // Space g f opens file Git history in Git view.
    visual.simulate_keystrokes("space g f");
    draw(visual);
    assert_eq!(
        visual.update(|_, cx| workspace.read(cx).view),
        WorkspaceView::Git
    );

    Ok(())
}

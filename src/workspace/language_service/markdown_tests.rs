use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::Result;
use gpui::{Entity, Modifiers, Pixels, Point, VisualTestContext, point, px};
use gpui_component::{ActiveTheme as _, input::EditorState};

use super::{
    Workspace,
    completion_tests::{frame, labels, wait, with_workspace_editor},
};
use crate::{docs::DocReader, session::EditorPreviewMode, workspace::WorkspaceView};

fn reader_link_point(
    visual: &mut VisualTestContext,
    reader: &Entity<DocReader>,
    row: usize,
) -> Point<Pixels> {
    visual.update(|window, cx| {
        let block = reader.read(cx).block_bounds(row, cx);
        let underline = window
            .painted_underlines()
            .into_iter()
            .map(|line| line.bounds.map(|value| px(value.0 / window.scale_factor())))
            .find(|bounds| block.contains(&bounds.center()))
            .expect("rendered link underline");
        point(underline.center().x, block.center().y)
    })
}

fn jump(
    visual: &mut VisualTestContext,
    workspace: &Entity<Workspace>,
    source_offset: usize,
    target: &str,
    target_offset: usize,
) -> Result<()> {
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            let source = Path::new("working.md");
            workspace.open_file(source.to_owned(), false, window, cx);
            workspace.files[source].editor.update(cx, |editor, cx| {
                editor.focus(window, cx);
                editor.set_selected_range(source_offset..source_offset, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("f12");
    wait(visual, target, |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).active_file().is_some_and(|file| {
                file.path == Path::new(target)
                    && file.editor.read(cx).selected_range() == (target_offset..target_offset)
            })
        })
    })
}

#[test]
fn workspace_markdown_links_without_lsp() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let docs = fixture.path().join("repository/docs");
    fs::create_dir_all(&docs)?;
    let guide = "# Guide\n\n## 标题\n\n## 标题\n";
    fs::write(docs.join("guide space.md"), guide)?;
    let code = "first\nsecond\nthird\nfourth\n";
    fs::write(docs.join("example.txt"), code)?;
    let source = concat!(
        "# Overview\n\n",
        "😀 [local](#overview)\n",
        "[other](docs/guide%20space.md#%E6%A0%87%E9%A2%98-1)\n",
        "[file](docs/example.txt)\n",
        "[line](docs/example.txt#L2)\n",
        "[range](docs/example.txt#L3-4)\n",
        "[range with prefix](docs/example.txt#L2-L4)\n",
    );
    with_workspace_editor(
        fixture.path(),
        "working.md",
        "[lsp]\nenabled = false\n",
        source,
        0,
        |visual, workspace, _| {
            jump(
                visual,
                workspace,
                source.find("#overview").unwrap(),
                "working.md",
                0,
            )?;
            jump(
                visual,
                workspace,
                source.find("[other]").unwrap() + 1,
                "docs/guide space.md",
                guide.rfind("## 标题").unwrap(),
            )?;
            jump(
                visual,
                workspace,
                source.find("[file]").unwrap() + 1,
                "docs/example.txt",
                0,
            )?;
            jump(
                visual,
                workspace,
                source.find("[line]").unwrap() + 1,
                "docs/example.txt",
                code.find("second").unwrap(),
            )?;
            jump(
                visual,
                workspace,
                source.find("[range]").unwrap() + 1,
                "docs/example.txt",
                code.find("third").unwrap(),
            )?;
            jump(
                visual,
                workspace,
                source.find("[range with prefix]").unwrap() + 1,
                "docs/example.txt",
                code.find("second").unwrap(),
            )
        },
    )
}

#[test]
fn workspace_markdown_image_hover_without_lsp() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repository");
    fs::create_dir_all(root.join("docs"))?;
    fs::create_dir_all(root.join("assets"))?;
    image::RgbaImage::from_pixel(400, 200, image::Rgba([110, 45, 180, 255]))
        .save(root.join("assets/diagram space.png"))?;
    let source = concat!(
        "# Overview\n\n",
        "![diagram](../assets/diagram%20space.png)\n\n",
        "[open image](../assets/diagram%20space.png)\n\n",
        "![reference][pic]\n\n",
        "[pic]: ../assets/diagram%20space.png\n\n",
        "`![literal](../assets/diagram%20space.png)`\n\n",
        "![missing](../assets/missing.png)\n",
    );
    with_workspace_editor(
        fixture.path(),
        "docs/working.md",
        "[lsp]\nenabled = false\n",
        source,
        0,
        |visual, workspace, editor| {
            visual.update(|_, cx| {
                assert!(
                    workspace
                        .read(cx)
                        .active_file()
                        .unwrap()
                        .language_server
                        .is_none()
                )
            });
            let hover = |visual: &mut VisualTestContext, token: &str| {
                let offset = source.find(token).unwrap() + 1;
                let point = visual.update(|_, cx| {
                    editor
                        .read(cx)
                        .visible_text_range_bounds(&(offset..offset + 1))
                        .unwrap()
                        .center()
                });
                visual.simulate_mouse_move(point, None, Modifiers::default());
            };
            for token in ["diagram]", "open image", "reference]"] {
                hover(visual, token);
                wait(visual, "rendered image thumbnail", |visual| {
                    visual.debug_bounds("editor-hover-image").is_some()
                })?;
                visual.update(|_, cx| {
                    let editor = editor.read(cx);
                    let (range, _) = editor.hover_popover().unwrap().preview.as_ref().unwrap();
                    let offset = source.find(token).unwrap() + 1;
                    assert!(range.contains(&offset));
                });
                let image = visual.debug_bounds("editor-hover-image").unwrap();
                assert!(image.size.width <= px(321.));
                assert!((image.size.width - image.size.height * 2.).abs() <= px(1.));
                if token == "diagram]" {
                    hover(visual, "../assets/");
                    frame(visual);
                    assert!(visual.debug_bounds("editor-hover-image").is_some());
                }
                visual.simulate_keystrokes("escape");
                wait(visual, "dismissed image thumbnail", |visual| {
                    visual.debug_bounds("editor-hover-image").is_none()
                })?;
            }
            for token in ["literal]", "missing]"] {
                hover(visual, token);
                for _ in 0..16 {
                    frame(visual);
                }
                assert!(visual.debug_bounds("editor-hover-image").is_none());
            }
            Ok(())
        },
    )
}

#[test]
#[ignore = "requires a Marksman entry in STROLL_LSP_CONFIG"]
fn workspace_markdown_with_marksman() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repository");
    fs::create_dir_all(root.join("docs"))?;
    let guide = "# Guide\n\n## Target heading\n";
    fs::write(root.join("guide.md"), guide)?;
    fs::write(root.join("docs/nested.md"), "# Nested\n")?;
    let source = "😀 [label][chapter]\n\n[chapter]: guide.md#target-heading\n\n[[guide#target-heading]]\n\n[open](./gu)\n\n[nested]\n";
    let caret = source.find("./gu").unwrap() + "./gu".len();
    with_workspace_editor(
        fixture.path(),
        "working.md",
        "",
        source,
        caret,
        |visual, workspace, editor| {
            visual.simulate_keystrokes("ctrl-space");
            wait(visual, "Marksman file completion", |visual| {
                labels(visual, editor) == ["guide.md"]
            })?;
            visual.simulate_keystrokes("enter");
            wait(visual, "Marksman completion insertion", |visual| {
                visual.update(|_, cx| {
                    editor.read(cx).text().to_string() == source.replace("./gu", "/guide.md")
                })
            })?;
            visual.update(|_, cx| {
                editor.update(cx, |editor, cx| {
                    let end =
                        editor.text().to_string().find("[nested]").unwrap() + "[nested]".len();
                    editor.set_selected_range(end..end, cx);
                });
            });
            visual.simulate_keystrokes("(");
            wait(visual, "Marksman automatic link completion", |visual| {
                labels(visual, editor)
                    .iter()
                    .any(|label| label == "docs/nested.md")
            })?;
            for key in ["d", "o", "c", "s", "/", "n", "e"] {
                visual.simulate_keystrokes(key);
                frame(visual);
            }
            wait(
                visual,
                "Marksman completion after a path separator",
                |visual| labels(visual, editor) == ["docs/nested.md"],
            )?;
            visual.simulate_keystrokes("enter");
            wait(visual, "Marksman nested path insertion", |visual| {
                visual.update(|_, cx| {
                    editor
                        .read(cx)
                        .text()
                        .to_string()
                        .contains("[nested](/docs/nested.md)")
                })
            })?;
            jump(
                visual,
                workspace,
                source.find("[chapter]").unwrap() + 1,
                "working.md",
                source.find("[chapter]:").unwrap(),
            )?;
            jump(
                visual,
                workspace,
                source.find("[[guide#target-heading]]").unwrap() + "[[guide#tar".len(),
                "guide.md",
                guide.find("## Target heading").unwrap(),
            )
        },
    )
}

#[test]
fn workspace_markdown_enter_continues_markup_and_undoes_it_as_one_edit() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    with_workspace_editor(
        fixture.path(),
        "working.MD",
        "[lsp]\nenabled = false\n",
        "",
        0,
        |visual, _, editor| {
            for (input, key, output) in [
                ("- 内容|", "enter", "- 内容\n- |"),
                ("+ item|\n+ later", "enter", "+ item\n+ |\n+ later"),
                ("009) item|", "enter", "009) item\n010) |"),
                ("- [X] done|", "enter", "- [X] done\n- [ ] |"),
                ("- [ ] |\nnext", "enter", "|\nnext"),
                (
                    "- parent\n  - child|",
                    "enter",
                    "- parent\n  - child\n  - |",
                ),
                ("- parent\n  - |", "enter", "- parent\n  |"),
                ("> - parent\n>   - |", "enter", "> - parent\n>   |"),
                (">\t-\titem|", "enter", ">\t-\titem\n>\t-\t|"),
                (
                    "> > first\n> > second|",
                    "enter",
                    "> > first\n> > second\n> > |",
                ),
                ("> > first\n> > |", "enter", "> > first\n> |"),
                ("- > quoted|", "enter", "- > quoted\n  > |"),
                ("- - child|", "enter", "- - child\n  - |"),
                ("> first\nlazy|", "enter", "> first\nlazy\n|"),
                ("- item| here", "enter", "- item\n| here"),
                ("- item|", "shift-enter", "- item\n|"),
                (
                    "- parent\n  \x60\x60\x60\n  - code|\n  \x60\x60\x60",
                    "enter",
                    "- parent\n  \x60\x60\x60\n  - code\n  |\n  \x60\x60\x60",
                ),
                ("    - code|", "enter", "    - code\n    |"),
                ("---|", "enter", "---\n|"),
            ] {
                let split_caret = |text: &str| {
                    let offset = text.find('|').unwrap();
                    (text.replace('|', ""), offset)
                };
                let (before, before_cursor) = split_caret(input);
                let (after, after_cursor) = split_caret(output);
                visual.update(|window, cx| {
                    editor.update(cx, |state, cx| {
                        state.set_value(before.as_str(), window, cx);
                        state.set_selected_range(before_cursor..before_cursor, cx);
                        state.focus(window, cx);
                    });
                    window.draw(cx).clear(cx);
                });
                frame(visual);
                visual.simulate_keystrokes(key);
                let check = |state: &EditorState, value: &str, cursor| {
                    assert_eq!(state.text().to_string(), value, "{input:?} via {key}");
                    assert_eq!(
                        state.selected_range(),
                        cursor..cursor,
                        "{input:?} via {key}"
                    );
                };
                visual.update(|window, cx| {
                    editor.update(cx, |state, cx| {
                        check(state, &after, after_cursor);
                        state.replay_text_history(true, window, cx);
                        check(state, &before, before_cursor);
                        state.replay_text_history(false, window, cx);
                        check(state, &after, after_cursor);
                    });
                });
            }
            Ok(())
        },
    )
}

#[test]
fn workspace_markdown_link_previews_in_source_and_reader_without_lsp() -> Result<()> {
    use gpui::{ScrollDelta, ScrollEvent, size};

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repository");
    fs::create_dir_all(root.join("docs/assets"))?;
    image::RgbaImage::from_pixel(480, 240, image::Rgba([110, 45, 180, 255]))
        .save(root.join("docs/assets/diagram.png"))?;
    let preview_code = format!(
        "// first line\npub fn preview() {{\n    let value = \"{}\";\n}}\n",
        "wide".repeat(360)
    );
    fs::write(root.join("sample.rs"), &preview_code)?;
    let section = format!(
        "## Selected\n\n{}\n\n![Relative diagram][picture]\n\n```mermaid\nflowchart LR\n  A[{}] --> B[{}]\n```",
        "A paragraph that needs wrapping in the hover. ".repeat(24),
        "Wide diagram node ".repeat(12),
        "Another wide diagram node ".repeat(12),
    );
    let guide = format!(
        "# Guide\n\n{section}\n\n## Next section\n\nUnrelated\n\n[picture]: assets/diagram.png\n"
    );
    fs::write(root.join("docs/guide.md"), guide)?;
    let source = "[Guide](docs/guide.md#selected)\n\n[Source][code]\n\n[Image](docs/assets/diagram.png)\n\n![Inline image](docs/assets/diagram.png)\n\n[code]: sample.rs#L2-L4\n";

    with_workspace_editor(
        fixture.path(),
        "working.md",
        "[lsp]\nenabled = false\n",
        source,
        0,
        |visual, workspace, editor| {
            visual.update(|_, cx| cx.set_reduce_motion(true));
            visual.simulate_resize(size(px(560.), px(580.)));
            frame(visual);
            let source_point = |visual: &mut VisualTestContext, label: &str| {
                let offset = source.find(label).unwrap() + 1;
                visual.update(|_, cx| {
                    editor
                        .read(cx)
                        .visible_text_range_bounds(&(offset..offset + 1))
                        .unwrap()
                        .center()
                })
            };
            for (label, expected) in [
                ("Guide", section.as_str()),
                ("Source", preview_code.as_str()),
            ] {
                let position = source_point(visual, label);
                visual.simulate_mouse_move(position, None, Modifiers::default());
                wait(visual, label, |visual| {
                    visual.update(|_, cx| {
                        editor
                            .read(cx)
                            .hover_popover()
                            .and_then(|hover| hover.preview.as_ref())
                            .is_some_and(|(_, preview)| preview.copy.as_deref() == Some(expected))
                    })
                })?;
                assert!(visual.debug_bounds("hover-copy-documentation").is_some());
                visual.simulate_keystrokes("escape");
                wait(visual, "closed source hover", |visual| {
                    visual.debug_bounds("hover-copy-documentation").is_none()
                })?;
            }
            visual.update(|_, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace
                        .set_editor_preview_mode(Path::new("working.md"), EditorPreviewMode::Full);
                    cx.notify();
                })
            });
            wait(visual, "rendered Markdown preview", |visual| {
                visual.update(|_, cx| workspace.read(cx).active_markdown_preview().is_some())
            })?;
            frame(visual);
            let reader = visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .active_markdown_preview()
                    .unwrap()
                    .clone()
            });
            let copy_from_reader =
                |visual: &mut VisualTestContext, row, expected: &str| -> Result<()> {
                    let position = reader_link_point(visual, &reader, row);
                    visual.simulate_mouse_move(position, None, Modifiers::default());
                    wait(visual, "interactive link hover", |visual| {
                        visual.debug_bounds("hover-copy-documentation").is_some()
                    })?;
                    let before = visual.debug_bounds("hover-copy-documentation").unwrap();
                    let body = visual.debug_bounds("hover-documentation").unwrap();
                    let path = visual.debug_bounds("document-link-hover-path").unwrap();
                    assert!(body.contains(&path.center()));
                    let reader_before =
                        visual.update(|_, cx| reader.read(cx).block_bounds(row, cx));
                    if row == 1 {
                        wait(visual, "target line highlight", |visual| {
                            visual.update(|window, cx| {
                                window.painted_quads().iter().any(|quad| {
                                    quad.background.as_solid() == Some(cx.theme().selection)
                                        && body.contains(
                                            &quad
                                                .bounds
                                                .map(|value| px(value.0 / window.scale_factor()))
                                                .origin,
                                        )
                                })
                            })
                        })?;
                    }
                    visual.simulate_mouse_move(body.center(), None, Modifiers::default());
                    frame(visual);
                    let content = visual.debug_bounds("hover-markdown").unwrap();
                    assert!(path.bottom() <= content.top());
                    visual.simulate_event(ScrollEvent {
                        position: body.center(),
                        delta: ScrollDelta::Pixels(point(px(-95.), px(0.))),
                        ..Default::default()
                    });
                    frame(visual);
                    assert_eq!(visual.debug_bounds("hover-markdown"), Some(content));
                    visual.simulate_event(ScrollEvent {
                        position: body.center(),
                        delta: ScrollDelta::Pixels(point(px(0.), px(-100.))),
                        ..Default::default()
                    });
                    frame(visual);
                    assert!(visual.debug_bounds("hover-markdown").unwrap().top() < content.top());
                    assert_eq!(
                        visual.debug_bounds("hover-copy-documentation"),
                        Some(before)
                    );
                    let scrolled_path = visual.debug_bounds("document-link-hover-path").unwrap();
                    assert!(scrolled_path.top() < path.top());
                    assert_eq!(
                        path.top() - scrolled_path.top(),
                        content.top() - visual.debug_bounds("hover-markdown").unwrap().top()
                    );
                    assert_eq!(
                        visual.update(|_, cx| reader.read(cx).block_bounds(row, cx)),
                        reader_before
                    );
                    if row == 0 {
                        visual.simulate_event(ScrollEvent {
                            position: body.center(),
                            delta: ScrollDelta::Pixels(point(px(0.), px(-1200.))),
                            ..Default::default()
                        });
                        wait(visual, "fitted Mermaid preview", |visual| {
                            visual
                                .debug_bounds("document-mermaid-image")
                                .is_some_and(|diagram| {
                                    diagram.size.width > px(10.)
                                        && diagram.left() >= body.left() + px(12.)
                                        && diagram.right() <= body.right() - px(11.)
                                })
                        })?;
                        assert_eq!(
                            visual.debug_bounds("hover-copy-documentation"),
                            Some(before)
                        );
                    }
                    visual.simulate_mouse_move(before.center(), None, Modifiers::default());
                    visual.simulate_click(before.center(), Modifiers::default());
                    assert_eq!(
                        visual
                            .read_from_clipboard()
                            .and_then(|item| item.text())
                            .as_deref(),
                        Some(expected)
                    );
                    visual.simulate_mouse_move(point(px(3.), px(5.)), None, Modifiers::default());
                    wait(visual, "closed reading hover", |visual| {
                        visual.debug_bounds("hover-copy-documentation").is_none()
                    })
                };
            copy_from_reader(visual, 0, &section)?;
            copy_from_reader(visual, 1, &preview_code)?;

            let image = reader_link_point(visual, &reader, 2);
            visual.simulate_mouse_move(image, None, Modifiers::default());
            wait(visual, "image link preview", |visual| {
                visual.debug_bounds("editor-hover-image").is_some()
            })?;
            let bounds = visual.debug_bounds("editor-hover-image").unwrap();
            assert!((bounds.size.width - bounds.size.height * 2.).abs() <= px(1.));
            assert!(visual.debug_bounds("image-hover-preview").is_none());

            visual.simulate_mouse_move(point(px(3.), px(5.)), None, Modifiers::default());
            wait(visual, "closed image link hover", |visual| {
                visual.debug_bounds("editor-hover-image").is_none()
            })?;
            let inline_image = visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .active_markdown_preview()
                    .unwrap()
                    .read(cx)
                    .block_bounds(3, cx)
                    .center()
            });
            visual.simulate_mouse_move(inline_image, None, Modifiers::default());
            wait(visual, "rendered image hover", |visual| {
                visual.debug_bounds("editor-hover-image").is_some()
            })?;
            Ok(())
        },
    )
}

#[test]
fn workspace_markdown_hover_cards_work_in_docs_full_and_split() -> Result<()> {
    const GUIDE: &str = "# Guide\n\nStart here.\n\n## Setup\n\nRead before installing.\n";
    const CODE: &str = "fn main() {\n    return;\n}\n";
    const SOURCE: &str = concat!(
        "[Guide](guide.md#setup)\n\n",
        "[Code](example.rs#L2-3)\n\n",
        "[Image](picture.png)\n\n",
        "[Missing file](a-very-long-directory-name-for-the-markdown-hover/",
        "averylongunbrokenfilenameforcheckinglinewrappinginthepreviewwithouttruncation.md)\n\n",
        "[Missing section](guide.md#missing)\n\n",
        "[Missing line](example.rs#L99)\n\n",
        "[Website](https://example.invalid/guide)\n",
    );
    for (name, mode) in [
        ("Docs", None),
        ("full", Some(EditorPreviewMode::Full)),
        ("split", Some(EditorPreviewMode::Split)),
    ] {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repository");
        fs::create_dir_all(&root)?;
        fs::write(root.join("guide.md"), GUIDE)?;
        fs::write(root.join("example.rs"), CODE)?;
        image::RgbaImage::from_pixel(120, 60, image::Rgba([110, 45, 180, 255]))
            .save(root.join("picture.png"))?;
        with_workspace_editor(
            fixture.path(),
            "working.md",
            "[lsp]\nenabled = false\n",
            SOURCE,
            0,
            |visual, workspace, editor| {
                visual.simulate_resize(gpui::size(px(1020.), px(720.)));
                visual.update(|window, cx| {
                    cx.set_reduce_motion(true);
                    cx.set_smooth_scrolling(false);
                    workspace.update(cx, |workspace, cx| {
                        let path = Path::new("working.md");
                        if let Some(mode) = mode {
                            workspace.set_editor_preview_mode(path, mode);
                            cx.notify();
                        } else {
                            workspace.switch_view(WorkspaceView::Docs, window, cx);
                            workspace.navigate_document(path.into(), None, window, cx);
                        }
                    })
                });
                let read = |workspace: &Workspace| {
                    if mode.is_some() {
                        workspace.active_markdown_preview().cloned()
                    } else {
                        workspace.doc.clone()
                    }
                };
                wait(visual, name, |visual| {
                    visual.update(|_, cx| {
                        read(workspace.read(cx))
                            .is_some_and(|reader| reader.read(cx).path == Path::new("working.md"))
                    })
                })?;
                let reader = visual.update(|window, cx| {
                    if mode == Some(EditorPreviewMode::Split) {
                        editor.update(cx, |editor, cx| editor.focus(window, cx));
                    }
                    read(workspace.read(cx)).unwrap()
                });
                frame(visual);

                let first = reader_link_point(visual, &reader, 1);
                visual.simulate_mouse_move(first, None, Modifiers::default());
                frame(visual);
                assert!(visual.debug_bounds("document-link-hover-path").is_none());

                for (row, expected) in [
                    (0, "hover-copy-documentation"),
                    (1, "hover-copy-documentation"),
                    (2, "editor-hover-image"),
                    (3, "document-link-hover-file-missing"),
                    (4, "document-link-hover-fragment-missing"),
                    (5, "document-link-hover-fragment-missing"),
                    (6, "document-link-hover-address"),
                ] {
                    let position = reader_link_point(visual, &reader, row);
                    visual.simulate_mouse_move(position, None, Modifiers::default());
                    wait(visual, expected, |visual| {
                        visual.debug_bounds(expected).is_some()
                    })?;
                    if row == 6 {
                        assert!(visual.debug_bounds("document-link-hover-path").is_none());
                        visual.simulate_mouse_move(
                            point(px(2.), px(2.)),
                            None,
                            Modifiers::default(),
                        );
                    } else {
                        let body = visual.debug_bounds("hover-documentation").unwrap();
                        let path = visual.debug_bounds("document-link-hover-path").unwrap();
                        assert!(body.contains(&path.center()));
                        if row == 3 {
                            assert!(path.size.height > px(36.), "{name} long path should wrap");
                        }
                        let excerpt = match row {
                            0 => Some(GUIDE[GUIDE.find("## Setup").unwrap()..].trim_end()),
                            1 => Some(CODE),
                            _ => None,
                        };
                        if let Some(excerpt) = excerpt {
                            let copy = visual.debug_bounds(expected).unwrap().center();
                            visual.simulate_mouse_move(copy, None, Modifiers::default());
                            visual.simulate_click(copy, Modifiers::default());
                            assert_eq!(
                                visual
                                    .read_from_clipboard()
                                    .and_then(|item| item.text())
                                    .as_deref(),
                                Some(excerpt),
                                "{name} row {row}"
                            );
                        }
                        if row == 2 {
                            let image = visual.debug_bounds(expected).unwrap();
                            assert!((image.size.width - image.size.height * 2.).abs() <= px(1.));
                        }
                        visual.simulate_mouse_move(body.center(), None, Modifiers::default());
                        frame(visual);
                        assert!(visual.debug_bounds(expected).is_some(), "{name} row {row}");
                        visual.simulate_keystrokes("escape");
                    }
                    wait(visual, "dismissed link hover", |visual| {
                        visual.debug_bounds(expected).is_none()
                    })?;
                    assert_eq!(
                        visual.update(|_, cx| read(workspace.read(cx))),
                        Some(reader.clone())
                    );
                }

                let position = reader_link_point(visual, &reader, 0);
                visual.simulate_mouse_move(position, None, Modifiers::default());
                wait(visual, "guide preview", |visual| {
                    visual.debug_bounds("hover-copy-documentation").is_some()
                })?;
                visual.simulate_click(position, Modifiers::default());
                wait(visual, "opened guide section", |visual| {
                    visual.update(|_, cx| {
                        let workspace = workspace.read(cx);
                        if mode.is_some() {
                            workspace.active_file().is_some_and(|file| {
                                file.path == Path::new("guide.md")
                                    && file.editor.read(cx).cursor()
                                        == GUIDE.find("## Setup").unwrap()
                            })
                        } else {
                            workspace.doc.as_ref().is_some_and(|doc| {
                                let doc = doc.read(cx);
                                doc.path == Path::new("guide.md")
                                    && doc.history_location(cx).fragment.as_deref() == Some("setup")
                            })
                        }
                    })
                })?;
                let escape = std::rc::Rc::new(std::cell::Cell::new(false));
                let observer = escape.clone();
                let _subscription = visual.update(|_, cx| {
                    cx.observe_keystrokes(move |event, _, _| {
                        if event.keystroke.key == "escape" {
                            observer.set(true);
                        }
                    })
                });
                visual.simulate_keystrokes("escape");
                assert!(
                    escape.get(),
                    "the previous reader intercepted Escape in {name}"
                );

                visual.update(|window, cx| {
                    workspace.update(cx, |workspace, cx| {
                        let path = Path::new("working.md").to_owned();
                        if let Some(mode) = mode {
                            workspace.open_file(path.clone(), false, window, cx);
                            workspace.set_editor_preview_mode(&path, mode);
                            cx.notify();
                        } else {
                            workspace.navigate_document(path, None, window, cx);
                        }
                    });
                });
                wait(visual, "returned to the source document", |visual| {
                    visual.update(|_, cx| {
                        read(workspace.read(cx)).is_some_and(|reader| {
                            let reader = reader.read(cx);
                            reader.path == Path::new("working.md") && reader.document_parsed(cx)
                        })
                    })
                })?;
                let reader = visual.update(|_, cx| read(workspace.read(cx)).unwrap());
                let position = reader_link_point(visual, &reader, 1);
                visual.simulate_click(position, Modifiers::default());
                let start = CODE.find("    return;").unwrap();
                wait(visual, "opened the start of the code range", |visual| {
                    visual.update(|_, cx| {
                        workspace.read(cx).active_file().is_some_and(|file| {
                            file.path == Path::new("example.rs")
                                && file.editor.read(cx).selected_range() == (start..start)
                        })
                    })
                })?;
                Ok(())
            },
        )
        .map_err(|error| anyhow::anyhow!("{name}: {error:#}"))?;
    }
    Ok(())
}

#[test]
fn workspace_markdown_file_url_links_open_in_repo_and_outside_files() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repository");
    let outside_dir = fixture.path().join("outside");
    fs::create_dir_all(root.join("docs"))?;
    fs::create_dir_all(&outside_dir)?;
    let root_canon = root.canonicalize()?;
    let outside_canon = outside_dir.canonicalize()?;

    let repo_guide_text = "# Guide\n\nSecond line\nThird line\n";
    let outside_notes_text = "# Outside\n\nSecond outside\n\n## Section\n\nBody\n";
    let outside_code_text = "fn a() {}\nfn b() {}\n";

    let repo_guide_disk = root_canon.join("docs/guide.md");
    let outside_notes = outside_canon.join("notes.md");
    let outside_code = outside_canon.join("code.rs");
    fs::write(&repo_guide_disk, repo_guide_text)?;
    fs::write(&outside_notes, outside_notes_text)?;
    fs::write(&outside_code, outside_code_text)?;

    let repo_guide_url = url::Url::from_file_path(&repo_guide_disk).unwrap();
    let outside_notes_url = url::Url::from_file_path(&outside_notes).unwrap();
    let outside_code_url = url::Url::from_file_path(&outside_code).unwrap();

    let source = format!(
        "[repo guide]({repo_guide_url}#L3-L4)\n\n[outside section]({outside_notes_url}#section)\n\n[outside lines]({outside_notes_url}#L3-L4)\n\n[outside code]({outside_code_url}#L2)\n"
    );

    with_workspace_editor(
        fixture.path(),
        "working.md",
        "[lsp]\nenabled = false\n",
        &source,
        0,
        |visual, workspace, _| {
            visual.simulate_resize(gpui::size(px(1020.), px(720.)));
            visual.update(|_, cx| {
                cx.set_reduce_motion(true);
                cx.set_smooth_scrolling(false);
            });

            // 1. Source editor Go-to-Definition (F12) for in-repo and outside file:// links.
            jump(
                visual,
                workspace,
                source.find("[repo guide]").unwrap() + 1,
                "docs/guide.md",
                repo_guide_text.find("Second line").unwrap(),
            )?;
            jump(
                visual,
                workspace,
                source.find("[outside section]").unwrap() + 1,
                outside_notes.to_str().unwrap(),
                outside_notes_text.find("## Section").unwrap(),
            )?;
            jump(
                visual,
                workspace,
                source.find("[outside lines]").unwrap() + 1,
                outside_notes.to_str().unwrap(),
                outside_notes_text.find("Second outside").unwrap(),
            )?;
            jump(
                visual,
                workspace,
                source.find("[outside code]").unwrap() + 1,
                outside_code.to_str().unwrap(),
                outside_code_text.find("fn b()").unwrap(),
            )?;

            // 2. Editor Full Preview hover + click for outside file:// links and .md#L ranges.
            visual.update(|window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.open_file(PathBuf::from("working.md"), false, window, cx);
                    workspace
                        .set_editor_preview_mode(Path::new("working.md"), EditorPreviewMode::Full);
                    cx.notify();
                });
            });
            wait(visual, "full preview active", |visual| {
                visual.update(|_, cx| workspace.read(cx).active_markdown_preview().is_some())
            })?;
            let preview_reader = visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .active_markdown_preview()
                    .unwrap()
                    .clone()
            });
            frame(visual);

            let outside_hover_pt = reader_link_point(visual, &preview_reader, 1);
            visual.simulate_mouse_move(outside_hover_pt, None, Modifiers::default());
            wait(visual, "outside section hover preview", |visual| {
                visual.debug_bounds("hover-copy-documentation").is_some()
            })?;
            visual.simulate_keystrokes("escape");
            wait(visual, "hover dismissed", |visual| {
                visual.debug_bounds("hover-copy-documentation").is_none()
            })?;

            let outside_lines_pt = reader_link_point(visual, &preview_reader, 2);
            visual.simulate_mouse_move(outside_lines_pt, None, Modifiers::default());
            wait(visual, "outside markdown line excerpt hover", |visual| {
                visual.debug_bounds("hover-copy-documentation").is_some()
            })?;
            visual.simulate_click(outside_lines_pt, Modifiers::default());
            let notes_line_offset = outside_notes_text.find("Second outside").unwrap();
            wait(
                visual,
                "preview click opens outside markdown at line 3",
                |visual| {
                    visual.update(|_, cx| {
                        workspace.read(cx).active_file().is_some_and(|file| {
                            file.path == outside_notes
                                && file.editor.read(cx).selected_range()
                                    == (notes_line_offset..notes_line_offset)
                        })
                    })
                },
            )?;

            // 3. Docs view: outside file:// markdown opens in Docs, and .md#L3-L4 opens in Editor at line 3.
            visual.update(|window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.switch_view(WorkspaceView::Docs, window, cx);
                    workspace.navigate_document(PathBuf::from("working.md"), None, window, cx);
                });
            });
            wait(visual, "docs view showing working.md", |visual| {
                visual.update(|_, cx| {
                    workspace.read(cx).doc.as_ref().is_some_and(|doc| {
                        let doc = doc.read(cx);
                        doc.path == Path::new("working.md") && doc.document_parsed(cx)
                    })
                })
            })?;
            let doc_reader = visual.update(|_, cx| workspace.read(cx).doc.clone().unwrap());
            frame(visual);

            let outside_doc_pt = reader_link_point(visual, &doc_reader, 1);
            visual.simulate_click(outside_doc_pt, Modifiers::default());
            wait(visual, "docs view opened outside markdown", |visual| {
                visual.update(|_, cx| {
                    workspace.read(cx).view == WorkspaceView::Docs
                        && workspace.read(cx).doc.as_ref().is_some_and(|doc| {
                            let doc = doc.read(cx);
                            doc.path == outside_notes
                                && doc.history_location(cx).fragment.as_deref() == Some("section")
                        })
                })
            })?;

            visual.update(|window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.navigate_document(PathBuf::from("working.md"), None, window, cx);
                });
            });
            wait(visual, "returned to working.md in docs", |visual| {
                visual.update(|_, cx| {
                    workspace.read(cx).doc.as_ref().is_some_and(|doc| {
                        let doc = doc.read(cx);
                        doc.path == Path::new("working.md") && doc.document_parsed(cx)
                    })
                })
            })?;
            let doc_reader = visual.update(|_, cx| workspace.read(cx).doc.clone().unwrap());
            frame(visual);

            let repo_line_pt = reader_link_point(visual, &doc_reader, 0);
            visual.simulate_click(repo_line_pt, Modifiers::default());
            let repo_line_offset = repo_guide_text.find("Second line").unwrap();
            wait(
                visual,
                "docs click on .md#L3-L4 opens editor at line 3",
                |visual| {
                    visual.update(|_, cx| {
                        workspace.read(cx).view == WorkspaceView::Editor
                            && workspace.read(cx).active_file().is_some_and(|file| {
                                file.path == Path::new("docs/guide.md")
                                    && file.editor.read(cx).selected_range()
                                        == (repo_line_offset..repo_line_offset)
                            })
                    })
                },
            )?;
            Ok(())
        },
    )
}

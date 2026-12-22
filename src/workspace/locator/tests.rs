use std::{fs, process::Command, time::Instant};

use anyhow::Context as _;
use gpui_component::Root;

use super::*;
use crate::{config::ConfigFile, repository::Store, workspace::FindReferences};

fn wait_for(
    visual: &mut VisualTestContext,
    step: &str,
    mut ready: impl FnMut(&mut VisualTestContext) -> bool,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        visual.executor().advance_clock(Duration::from_millis(20));
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        if ready(visual) {
            return Ok(());
        }
        anyhow::ensure!(Instant::now() < deadline, "Timed out waiting for {step}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[::core::prelude::v1::test]
fn locator_text_scroll_reveals_a_selection_after_multiple_search_batches() -> Result<()> {
    const MATCHES: usize = 2_500;
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("repo");
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&root)
            .status()?
            .success()
    );
    fs::write(root.join("matches.txt"), "needle\n".repeat(MATCHES))?;
    let repository = Arc::new(Repository::open(&root)?);
    let store = Arc::new(Store::new(temp.path().join("state"))?);
    let config = ConfigFile::load(Some(temp.path().join("config.toml")));
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(cfg!(target_os = "linux")),
    );
    app.update(gpui_component::init);
    let mut workspace = None;
    let (_, visual) = app.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut this = Workspace::with_config(store, config, WorkspaceView::Editor, window, cx);
            this.repository = Some(repository);
            this
        });
        workspace = Some(view.clone());
        Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();
    visual.simulate_resize(size(px(960.), px(620.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.open_text_locator(window, cx));
        window.draw(cx).clear(cx);
    });
    visual.simulate_input("needle");
    wait_for(visual, "all text result batches", |visual| {
        visual.update(|_, cx| {
            let locator = &workspace.read(cx).locator;
            !locator.streaming && locator.items.len() == MATCHES && locator.preview.is_some()
        })
    })?;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.locator_choose(MATCHES - 1, true, window, cx)
        });
    });
    wait_for(visual, "last text result and its preview", |visual| {
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            this.locator_tab().selected == MATCHES - 1 && this.locator.pending.is_none()
        })
    })?;
    visual.update(|_, cx| {
        let this = workspace.read(cx);
        let list_state = &this.locator_tab().list_state;
        let row = this.locator.entry_rows[MATCHES - 1];
        let bounds = list_state.bounds_for_item(row).unwrap();
        assert!(list_state.scroll_px_offset_for_scrollbar().y < px(0.));
        assert!(bounds.bottom() <= list_state.viewport_bounds().bottom() + px(0.5));
    });
    visual.simulate_keystrokes("up");
    wait_for(
        visual,
        "previous text result reached by keyboard",
        |visual| visual.update(|_, cx| workspace.read(cx).locator_tab().selected == MATCHES - 2),
    )?;
    Ok(())
}

#[::core::prelude::v1::test]
fn locator_text_search_keeps_matches_and_preview_while_typing() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("repo");
    fs::create_dir(&root)?;
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&root)
            .status()?
            .success()
    );
    fs::write(root.join("first.txt"), "needle\n")?;
    for index in 0..256 {
        fs::write(root.join(format!("middle-{index:03}.txt")), "unrelated\n")?;
    }
    fs::write(root.join("target.txt"), "needlenewer\n")?;
    let repository = Arc::new(Repository::open(&root)?);
    let store = Arc::new(Store::new(temp.path().join("state"))?);
    let config = ConfigFile::load(Some(temp.path().join("config.toml")));
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(cfg!(target_os = "linux")),
    );
    app.update(gpui_component::init);
    let mut workspace = None;
    let (_, visual) = app.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut this = Workspace::with_config(store, config, WorkspaceView::Editor, window, cx);
            this.repository = Some(repository);
            this
        });
        workspace = Some(view.clone());
        Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();
    visual.simulate_resize(size(px(1050.), px(650.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.open_text_locator(window, cx));
        window.draw(cx).clear(cx);
    });
    visual.simulate_input("needle");
    wait_for(visual, "initial text search preview", |visual| {
        visual.update(|_, cx| {
            let locator = &workspace.read(cx).locator;
            !locator.streaming && locator.items.len() == 2 && locator.preview.is_some()
        })
    })?;
    let panel = visual.debug_bounds("locator-panel").unwrap();
    let footer = visual.debug_bounds("locator-footer").unwrap();
    let dispatch_key = |visual: &mut VisualTestContext, key| {
        visual.update(|window, cx| {
            let key = Keystroke::parse_with_os(key, cx.platform_info().os).unwrap();
            window.dispatch_keystroke(key, cx);
        });
    };
    let assert_continuous_frame = |visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            window.draw(cx).clear(cx);
            let workspace = workspace.read(cx);
            let locator = &workspace.locator;
            assert!(locator.open);
            let Some(Preview::File(preview)) = &locator.preview else {
                panic!("preview disappeared between queries");
            };
            assert_eq!(
                preview.entry.path,
                locator.items[workspace.locator_tab().selected].path
            );
            assert!(
                !locator.items.is_empty(),
                "matches disappeared between queries"
            );
        });
        assert_eq!(visual.debug_bounds("locator-panel"), Some(panel));
        assert_eq!(visual.debug_bounds("locator-footer"), Some(footer));
    };

    let executor = visual.executor();
    for key in ["n", "e", "w"] {
        dispatch_key(visual, key);
        while executor.tick() {}
        assert_continuous_frame(visual);
    }
    visual.update(|_, cx| {
        let workspace = workspace.read(cx);
        assert!(workspace.locator.busy);
        assert_eq!(
            workspace.locator_status_text(),
            t!("locator.matches_other", count = 2)
        );
    });
    dispatch_key(visual, "enter");
    assert_continuous_frame(visual);

    executor.advance_clock(Duration::from_millis(180));
    while executor.tick() {
        assert_continuous_frame(visual);
    }
    wait_for(visual, "replacement text search preview", |visual| {
        visual.update(|_, cx| {
            let locator = &workspace.read(cx).locator;
            matches!(&locator.preview, Some(Preview::File(preview)) if preview.entry.path == Path::new("target.txt"))
                && !locator.streaming
        })
    })?;
    visual.update(|_, cx| {
        let workspace = workspace.read(cx);
        assert_eq!(workspace.locator.items.len(), 1);
        assert_eq!(workspace.locator_status_text(), t!("locator.matches_one"));
    });
    let preview_editor = visual.update(|_, cx| {
        let Some(Preview::File(preview)) = &workspace.read(cx).locator.preview else {
            panic!("expected a file preview");
        };
        preview.editor.entity_id()
    });
    visual.simulate_input("er");
    wait_for(visual, "same file with a new match range", |visual| {
        visual.update(|_, cx| {
            let locator = &workspace.read(cx).locator;
            locator.results_current && !locator.streaming
                && matches!(&locator.preview, Some(Preview::File(preview)) if preview.range == Some(0..11))
        })
    })?;
    visual.update(|_, cx| {
        let Some(Preview::File(preview)) = &workspace.read(cx).locator.preview else {
            panic!("expected a file preview");
        };
        assert_eq!(preview.editor.entity_id(), preview_editor);
    });
    visual.simulate_input("x");
    wait_for(visual, "no matches for the latest query", |visual| {
        visual.update(|_, cx| {
            let locator = &workspace.read(cx).locator;
            locator.results_current && !locator.streaming
        })
    })?;
    visual.update(|_, cx| {
        let locator = &workspace.read(cx).locator;
        assert!(locator.open);
        assert!(locator.items.is_empty() && locator.preview.is_none());
    });
    Ok(())
}

#[::core::prelude::v1::test]
fn locator_previews_and_opens_a_match_beyond_the_editable_file_limit() -> Result<()> {
    use std::io::Write as _;

    let temp = tempfile::tempdir()?;
    let root = temp.path().join("repo");
    fs::create_dir(&root)?;
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&root)
            .status()?
            .success()
    );
    let large = Path::new("a-large.log");
    let regular = Path::new("z-regular.log");
    fs::write(root.join(regular), "needle\n")?;
    let tail_line = crate::repository::MAX_EDITABLE_LOCAL_FILE_BYTES / 4096 + 1;
    {
        let mut file = fs::File::create(root.join(large))?;
        let line = format!("{}\n", "x".repeat(4095));
        let block = line.repeat(256);
        for _ in 0..(tail_line - 1) / 256 {
            file.write_all(block.as_bytes())?;
        }
        writeln!(file, "tail needle")?;
    }
    let repository = Arc::new(Repository::open(&root)?);
    let store = Arc::new(Store::new(temp.path().join("state"))?);
    let config = ConfigFile::load(Some(temp.path().join("config.toml")));
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(cfg!(target_os = "linux")),
    );
    app.update(gpui_component::init);
    let mut workspace = None;
    let (_, visual) = app.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut this = Workspace::with_config(store, config, WorkspaceView::Editor, window, cx);
            this.repository = Some(repository);
            this
        });
        workspace = Some(view.clone());
        Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();
    visual.simulate_resize(size(px(1050.), px(650.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.open_text_locator(window, cx));
        window.draw(cx).clear(cx);
    });
    visual.simulate_input("needle");
    wait_for(visual, "regular and deferred text results", |visual| {
        visual.update(|_, cx| {
            let locator = &workspace.read(cx).locator;
            locator.results_current && !locator.streaming && locator.items.len() == 2
        })
    })?;
    visual.update(|_, cx| {
        let locator = &workspace.read(cx).locator;
        assert_eq!(locator.items[0].path, regular);
        assert_eq!(locator.items[1].path, large);
    });
    visual.simulate_keystrokes("down");
    wait_for(visual, "large match snippet preview", |visual| {
        visual.update(|_, cx| {
            let locator = &workspace.read(cx).locator;
            matches!(&locator.preview, Some(Preview::File(preview))
                if preview.entry.path == large && preview.snippet_only && preview.range == Some(5..11))
        })
    })?;
    visual.simulate_keystrokes("enter");
    wait_for(visual, "paged file caret at the match", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .active_large_file()
                .is_some_and(|(path, view)| {
                    path == large && view.read(cx).status_summary().0 == tail_line
                })
        })
    })?;
    Ok(())
}

fn workflow(authority: Option<String>, vim: bool) -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?.join("repository");
    let main = PathBuf::from("main.cpp");
    let usage = PathBuf::from("使用 #.cpp");
    let declaration = PathBuf::from("symbol.cpp");
    fs::create_dir(&root)?;
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&root)
            .status()?
            .success()
    );
    fs::write(root.join(&main), "word();\n")?;
    fs::write(root.join(&usage), "😀 word();\n")?;
    fs::write(root.join(&declaration), "int word();\nint wor();\n")?;
    if vim {
        let readme = (0..40)
            .map(|row| {
                if row == 28 {
                    "unique_reader_term\n\n".to_owned()
                } else {
                    format!("Paragraph {row} in the reader.\n\n")
                }
            })
            .collect::<String>();
        fs::write(root.join("README.md"), &readme)?;
        fs::write(root.join(".gitignore"), "ignored/\n")?;
        fs::create_dir(root.join("ignored"))?;
        fs::write(
            root.join("ignored/guide.MDX"),
            readme.replace("unique_reader_term", "ignored_reader_term")
                + &"ignored_reader_term\n".repeat(500),
        )?;
        for index in 0..260 {
            fs::write(
                root.join(format!("ignored/before-{index:03}.md")),
                "# Other guide\n",
            )?;
        }
        fs::write(
            root.join("guide.MDX.cpp"),
            "unique_reader_term ignored_reader_term\n",
        )?;
    }
    let script = fixture.path().join("server.py");
    fs::write(
        &script,
        include_str!("../../../tests/fixtures/lsp_references.py"),
    )?;
    let config_path = fixture.path().join("config.toml");
    fs::write(
        &config_path,
        format!(
            "[keyboard]\nvim_mode = {vim}\n[lsp.clangd]\ncommand = 'python3 -u {}'\n",
            script.display()
        ),
    )?;
    let config = ConfigFile::load(Some(config_path));
    let store = Arc::new(Store::new(fixture.path().join("state"))?);
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(cfg!(target_os = "linux")),
    );
    app.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
        cx.bind_keys([KeyBinding::new(
            "shift-f12",
            FindReferences,
            Some("WorkspaceEditor > (Input && mode == editor && !Locator)"),
        )]);
    });
    let mut workspace = None;
    let (_, visual) = app.add_window_view(|window, cx| {
        let view =
            cx.new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
        workspace = Some(view.clone());
        Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();
    visual.simulate_resize(size(px(1050.), px(650.)));
    let location = authority.map_or_else(
        || root.clone(),
        |authority| PathBuf::from(format!("ssh://{authority}{}", root.display())),
    );
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_repository(
                crate::repository::Location {
                    root: location,
                    file: Some(main.clone()),
                },
                window,
                cx,
            );
        });
    });
    wait_for(visual, "reference capability", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .active_file()
                .and_then(|file| file.language_server.as_ref())
                .is_some_and(|server| server.document.supports_references())
        })
    })?;
    if vim {
        let accept = |visual: &mut VisualTestContext, keys, mode, query| -> Result<()> {
            visual.simulate_keystrokes(keys);
            wait_for(visual, "Locator mode", |visual| {
                visual.update(|_, cx| {
                    let locator = &workspace.read(cx).locator;
                    locator.open && locator.mode == mode
                })
            })?;
            if let Some(query) = query {
                visual.simulate_input(query);
            }
            wait_for(visual, "Locator match preview", |visual| {
                visual.update(|_, cx| {
                    let locator = &workspace.read(cx).locator;
                    let ready = !locator.busy
                        && !locator.streaming
                        && locator.pending.is_none()
                        && locator.preview.is_some();
                    if ready && mode == Mode::Symbols {
                        let paths: Vec<_> = locator.items.iter().map(|item| &item.path).collect();
                        if query.is_none() {
                            assert_eq!(paths, [&main]);
                        } else {
                            assert_eq!(paths, [&main, &declaration]);
                        }
                    }
                    if ready && query == Some("ignored_reader_term") {
                        assert_eq!(locator.items.len(), 501);
                        assert_eq!(locator.rows.len(), 502);
                    }
                    if ready && workspace.read(cx).view == WorkspaceView::Docs {
                        assert!(
                            locator
                                .items
                                .iter()
                                .all(|item| item.directory || docs::is_markdown(&item.path))
                        );
                    }
                    ready
                })
            })?;
            if mode == Mode::Symbols && query == Some("word") {
                visual.simulate_keystrokes("down");
            }
            visual.simulate_keystrokes("enter");
            Ok(())
        };
        let check_editor = |visual: &mut VisualTestContext, step, path: &Path, offset| {
            wait_for(visual, step, |visual| {
                visual.update(|window, cx| {
                    let workspace = workspace.read(cx);
                    if workspace.view != WorkspaceView::Editor
                        || workspace.locator.open
                        || workspace.tabs.active() != Some(path)
                    {
                        return false;
                    }
                    let file = workspace.active_file().unwrap();
                    let editor = file.editor.read(cx);
                    file.vim.mode() == crate::workspace::vim::source::Mode::Normal
                        && editor.focus_handle(cx).is_focused(window)
                        && editor.selected_range() == (offset..offset)
                        && editor.cursor() == offset
                })
            })
        };
        let round_trip =
            |visual: &mut VisualTestContext, keys, mode, query, path: &Path, offset, origin| {
                accept(visual, keys, mode, query)?;
                check_editor(visual, "Normal-mode jump", path, offset)?;
                visual.simulate_keystrokes("ctrl-o");
                check_editor(visual, "jump back to the originating caret", &main, origin)?;
                visual.simulate_keystrokes("ctrl-i");
                check_editor(visual, "jump forward to the accepted result", path, offset)?;
                visual.simulate_keystrokes("ctrl-o");
                check_editor(visual, "jump back before the next query", &main, origin)
            };
        visual.simulate_keystrokes("l l");
        round_trip(visual, "space s s", Mode::Symbols, None, &main, 0, 2)?;
        visual.simulate_keystrokes("space s s");
        visual.simulate_input("wor");
        wait_for(
            visual,
            "current-file symbols before workspace results",
            |visual| {
                visual.update(|_, cx| {
                    let locator = &workspace.read(cx).locator;
                    locator.mode == Mode::Symbols
                        && !locator.busy
                        && locator.streaming
                        && locator.preview.is_some()
                        && locator.items.len() == 1
                        && locator.items[0].path == main
                })
            },
        )?;
        visual.simulate_keystrokes("up");
        fs::write(root.join("release-symbols"), "")?;
        wait_for(visual, "merged symbols and preserved selection", |visual| {
            visual.update(|_, cx| {
                let this = workspace.read(cx);
                let locator = &this.locator;
                if locator.busy || locator.streaming || locator.pending.is_some() {
                    return false;
                }
                assert_eq!(locator.items.len(), 2);
                assert_eq!(locator.items[0].path, declaration);
                assert_eq!(locator.items[1].path, main);
                assert_eq!(this.locator_tab().selected, 1);
                assert!(matches!(
                    locator.preview.as_ref(),
                    Some(Preview::File(preview)) if preview.entry.path == main
                ));
                true
            })
        })?;
        visual.simulate_keystrokes("enter");
        check_editor(visual, "jump to the preserved selection", &main, 0)?;
        visual.simulate_keystrokes("ctrl-o");
        check_editor(visual, "return to the originating caret", &main, 2)?;
        round_trip(
            visual,
            "space s s",
            Mode::Symbols,
            Some("word"),
            &declaration,
            4,
            2,
        )?;
        round_trip(
            visual,
            "space s g",
            Mode::Text,
            Some("int word"),
            &declaration,
            0,
            2,
        )?;
        round_trip(
            visual,
            "g r",
            Mode::References,
            None,
            &usage,
            "😀 ".len(),
            2,
        )?;

        visual.simulate_keystrokes("space 1");
        let check_reader = |visual: &mut VisualTestContext, step, at_top| {
            wait_for(visual, step, |visual| {
                visual.update(|window, cx| {
                    let this = workspace.read(cx);
                    this.view == WorkspaceView::Docs
                        && this.doc.as_ref().is_some_and(|reader| {
                            let reader = reader.read(cx);
                            reader.content_focused(window, cx)
                                && reader.session_position(cx).is_some_and(|position| {
                                    if at_top {
                                        position.block == 0
                                    } else {
                                        position.block > 0
                                    }
                                })
                        })
                })
            })
            .with_context(|| {
                visual.update(|window, cx| {
                    let this = workspace.read(cx);
                    let reader = this.doc.as_ref().map(|reader| reader.read(cx));
                    format!(
                        "View: {:?}, reader focus: {}, position: {:?}",
                        this.view,
                        reader.is_some_and(|reader| reader.content_focused(window, cx)),
                        reader.and_then(|reader| reader.session_position(cx)),
                    )
                })
            })
        };
        check_reader(visual, "reading position before Locator", true)?;
        accept(visual, "space s g", Mode::Text, Some("unique_reader_term"))?;
        check_reader(visual, "text result in the reader", false)?;
        let reader_position = |visual: &mut VisualTestContext| {
            visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .doc
                    .as_ref()
                    .unwrap()
                    .read(cx)
                    .session_position(cx)
            })
        };
        let destination = reader_position(visual);
        visual.simulate_keystrokes("ctrl-o");
        check_reader(visual, "return to the original reading position", true)?;
        visual.simulate_keystrokes("ctrl-i");
        check_reader(visual, "return to the text result in the reader", false)?;
        assert_eq!(reader_position(visual), destination);
        visual.simulate_keystrokes("ctrl-o");
        check_reader(
            visual,
            "restore reader before opening the ignored document",
            true,
        )?;
        let check_ignored = |visual: &mut VisualTestContext| {
            wait_for(visual, "ignored document in the reader", |visual| {
                visual.update(|_, cx| {
                    let this = workspace.read(cx);
                    this.view == WorkspaceView::Docs
                        && this
                            .doc
                            .as_ref()
                            .is_some_and(|doc| doc.read(cx).path == Path::new("ignored/guide.MDX"))
                })
            })
        };
        accept(visual, "space f f", Mode::Files, Some("guide.MDX"))?;
        check_ignored(visual)?;
        check_reader(visual, "ignored document opened at the top", true)?;
        visual.simulate_keystrokes("ctrl-o");
        check_reader(visual, "restore reader before ignored text jump", true)?;
        accept(visual, "space s g", Mode::Text, Some("ignored_reader_term"))?;
        check_ignored(visual)?;
        check_reader(visual, "ignored text result in the reader", false)?;

        visual.simulate_keystrokes("space 3");
        let check_git = |visual: &mut VisualTestContext| {
            wait_for(visual, "focused Git view", |visual| {
                visual.update(|window, cx| {
                    let this = workspace.read(cx);
                    this.view == WorkspaceView::Git
                        && this
                            .git
                            .as_ref()
                            .is_some_and(|panel| panel.read(cx).vim_focused(window, cx))
                })
            })
        };
        check_git(visual)?;
        accept(visual, "space s g", Mode::Text, None)?;
        check_editor(visual, "source result from Git", &declaration, 0)?;
        visual.simulate_keystrokes("ctrl-o");
        check_git(visual)?;
        visual.simulate_keystrokes("ctrl-i");
        check_editor(visual, "redo the jump from Git", &declaration, 0)?;
        return Ok(());
    }
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.request_file(
                usage.clone(),
                FileOpen::Select {
                    preview: false,
                    position: None,
                },
                window,
                cx,
            );
        });
    });
    wait_for(visual, "target file", |visual| {
        visual.update(|_, cx| workspace.read(cx).tabs.active() == Some(&usage))
    })?;
    let draft = "// draft\n😀 word();\n";
    let symbol_offset = "😀 ".len();
    let source = visual.update(|window, cx| {
        let target = workspace.read(cx).files[&usage].editor.clone();
        target.update(cx, |editor, cx| editor.replace_all(draft, window, cx));
        workspace.update(cx, |workspace, cx| {
            workspace.request_file(
                main.clone(),
                FileOpen::Select {
                    preview: false,
                    position: None,
                },
                window,
                cx,
            );
        });
        let source = workspace.read(cx).files[&main].editor.clone();
        source.update(cx, |editor, cx| {
            editor.replace_all("😀 word();\n", window, cx);
            editor.set_selected_range(symbol_offset..symbol_offset, cx);
            editor.focus(window, cx);
        });
        source
    });
    visual.simulate_keystrokes("shift-f12");
    let wait_for_results = |visual: &mut VisualTestContext, count, step| {
        wait_for(visual, step, |visual| {
            visual.update(|_, cx| {
                let locator = &workspace.read(cx).locator;
                locator.open
                    && !locator.busy
                    && locator.pending.is_none()
                    && locator.items.len() == count
            })
        })
        .with_context(|| {
            visual.update(|_, cx| {
                let locator = &workspace.read(cx).locator;
                format!(
                    "Expected {count} results, got {} (open: {}, search: {:?}, preview: {:?})",
                    locator.items.len(),
                    locator.open,
                    locator.error,
                    locator.preview_error
                )
            })
        })
    };
    wait_for_results(visual, 1, "shortcut results")?;
    visual.update(|_, cx| {
        let locator = &workspace.read(cx).locator;
        assert!(!locator.references.as_ref().unwrap().include_declaration);
        assert_eq!(locator.skipped, 1);
        let Some(Preview::File(preview)) = locator.preview.as_ref() else {
            panic!("expected file preview");
        };
        assert_eq!(preview.entry.path, usage);
        assert_eq!(preview.text, draft);
        let offset = "// draft\n😀 ".len();
        assert_eq!(preview.range, Some(offset..offset + 4));
    });

    let checkbox = visual.debug_bounds("checkbox-indicator").unwrap();
    visual.simulate_click(checkbox.center(), Modifiers::default());
    wait_for_results(visual, 2, "results including the declaration")?;
    visual.update(|_, cx| {
        let locator = &workspace.read(cx).locator;
        assert!(locator.references.as_ref().unwrap().include_declaration);
        assert_eq!(locator.items[0].path, declaration);
        let Some(Preview::File(preview)) = locator.preview.as_ref() else {
            panic!("expected file preview");
        };
        assert_eq!(preview.entry.path, usage);
    });
    visual.simulate_keystrokes("escape");
    visual.update(|window, cx| {
        assert!(source.read(cx).focus_handle(cx).is_focused(window));
        source.update(cx, |editor, cx| editor.set_selected_range(0..0, cx));
    });
    visual.simulate_keystrokes("shift-f12");
    wait_for_results(visual, 0, "empty results")?;
    visual.update(|_, cx| assert!(workspace.read(cx).locator.error.is_none()));
    visual.simulate_keystrokes("escape");
    wait_for(visual, "locator dismissal", |visual| {
        visual.update(|_, cx| workspace.read(cx).locator.motion.is_none())
    })?;

    let hit = visual.update(|_, cx| {
        source
            .read(cx)
            .range_to_bounds(&(symbol_offset..symbol_offset + 4))
            .unwrap()
    });
    let open_menu = |visual: &mut VisualTestContext| {
        visual.simulate_mouse_down(hit.center(), MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(hit.center(), MouseButton::Right, Modifiers::default());
        wait_for(visual, "editor context menu focus", |visual| {
            visual.update(|window, cx| !source.read(cx).focus_handle(cx).is_focused(window))
        })
    };
    open_menu(visual)?;
    // Whole-line clipboard support enables Cut and Copy ahead of Paste.
    visual.simulate_keystrokes("down down down down enter");
    wait_for(visual, "built-in Select All menu action", |visual| {
        visual.update(|_, cx| source.read(cx).selected_range() == (0.."😀 word();\n".len()))
    })?;
    visual.update(|_, cx| source.update(cx, |editor, cx| editor.set_selected_range(0..0, cx)));
    open_menu(visual)?;
    visual.simulate_keystrokes("up up up up enter");
    wait_for_results(visual, 1, "context menu results")?;
    visual.simulate_keystrokes("enter");
    wait_for(visual, "reference jump", |visual| {
        visual.update(|_, cx| {
            let workspace = workspace.read(cx);
            workspace.tabs.active() == Some(&usage) && !workspace.locator.open
        })
    })?;
    visual.update(|_, cx| {
        let editor = workspace.read(cx).files[&usage].editor.read(cx);
        assert_eq!(editor.text(), draft);
        let offset = "// draft\n😀 ".len();
        assert_eq!(editor.selected_range(), offset..offset + 4);
    });
    assert_eq!(fs::read_to_string(root.join(main))?, "word();\n");
    assert_eq!(fs::read_to_string(root.join(usage))?, "😀 word();\n");
    Ok(())
}

#[::core::prelude::v1::test]
fn find_references_previews_drafts_and_jumps() -> Result<()> {
    workflow(None, false)
}

#[::core::prelude::v1::test]
fn vim_locator_symbols_and_text_jump_in_normal_mode() -> Result<()> {
    workflow(None, true)
}

#[::core::prelude::v1::test]
#[ignore = "requires a disposable SSH host with a fixture clangd command"]
fn find_references_over_ssh() -> Result<()> {
    workflow(Some(std::env::var("STROLL_TEST_LSP_SSH_AUTHORITY")?), false)
}

#[::core::prelude::v1::test]
fn locator_matches_markdown_titles_in_docs_and_editor() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?.join("repository");
    fs::create_dir_all(root.join("docs"))?;
    fs::create_dir_all(root.join("src"))?;
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&root)
            .status()?
            .success()
    );
    fs::write(
        root.join("docs/2026-11-30-x9z.md"),
        "# 用户鉴权与会话设计方案\n\n详细设计。\n",
    )?;
    fs::write(
        root.join("docs/2026-11-30-y2w.md"),
        "---\ntitle: Deployment Runbook\n---\n\n# Steps\n",
    )?;
    fs::write(root.join("src/main.rs"), "fn main() {}\n")?;

    let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
    let store = Arc::new(Store::new(fixture.path().join("state"))?);
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(cfg!(target_os = "linux")),
    );
    app.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
    });
    let mut workspace = None;
    let (_, visual) = app.add_window_view(|window, cx| {
        let view =
            cx.new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
        workspace = Some(view.clone());
        Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();
    visual.simulate_resize(size(px(1050.), px(650.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_repository(
                crate::workspace::Location {
                    root: root.clone(),
                    file: None,
                },
                window,
                cx,
            );
        });
    });
    wait_for(visual, "editor repository ready", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .rows
                .iter()
                .any(|row| row.entry.path == Path::new("docs"))
        })
    })?;

    // Search by Chinese markdown title in Editor view.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.open_locator(window, cx));
    });
    wait_for(visual, "editor locator open", |visual| {
        visual.update(|_, cx| workspace.read(cx).locator.open)
    })?;
    visual.simulate_input("鉴权方案");
    wait_for(visual, "editor locator title match", |visual| {
        visual.update(|_, cx| {
            let locator = &workspace.read(cx).locator;
            !locator.busy
                && !locator.streaming
                && locator.items.iter().any(|item| {
                    item.path == Path::new("docs/2026-11-30-x9z.md")
                        && item.title.as_deref() == Some("用户鉴权与会话设计方案")
                })
        })
    })?;
    visual.simulate_keystrokes("escape");
    wait_for(visual, "editor locator closed", |visual| {
        visual.update(|_, cx| !workspace.read(cx).locator.open)
    })?;

    // Switch to Docs view, search by frontmatter title, and open with Enter.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.switch_view(WorkspaceView::Docs, window, cx);
        });
    });
    wait_for(visual, "docs tree ready", |visual| {
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            this.view == WorkspaceView::Docs && this.docs_state.docs_tree_complete
        })
    })?;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.open_locator(window, cx));
    });
    wait_for(visual, "docs locator open", |visual| {
        visual.update(|_, cx| workspace.read(cx).locator.open)
    })?;
    visual.simulate_input("runbook");
    wait_for(visual, "docs locator frontmatter match", |visual| {
        visual.update(|_, cx| {
            let locator = &workspace.read(cx).locator;
            !locator.busy
                && !locator.streaming
                && locator.items.first().is_some_and(|item| {
                    item.path == Path::new("docs/2026-11-30-y2w.md")
                        && item.title.as_deref() == Some("Deployment Runbook")
                })
        })
    })?;
    visual.simulate_keystrokes("enter");
    wait_for(visual, "docs locator opens matched document", |visual| {
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            !this.locator.open
                && this.session.document.as_deref() == Some(Path::new("docs/2026-11-30-y2w.md"))
        })
    })?;
    Ok(())
}

#[::core::prelude::v1::test]
fn locator_directory_search_preview_and_tree_reveal() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?.join("repo");
    fs::create_dir_all(root.join("docs/api"))?;
    fs::create_dir_all(root.join("empty_dir"))?;
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("docs/api/readme.md"), "# API\n")?;
    fs::write(root.join("src/main.rs"), "fn main() {}\n")?;
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&root)
            .status()?
            .success()
    );
    assert!(
        Command::new("git")
            .current_dir(&root)
            .args(["add", "docs/api/readme.md", "src/main.rs"])
            .status()?
            .success()
    );

    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    cx.update(gpui_component::init);
    let store = Arc::new(Store::new(fixture.path().join("state"))?);
    let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
    let mut workspace = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view =
            cx.new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
        workspace = Some(view.clone());
        Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();
    visual.simulate_resize(size(px(960.), px(640.)));
    visual.update(|window, cx| {
        window.activate_window();
        workspace.update(cx, |this, cx| {
            this.open_repository(crate::repository::Location { root, file: None }, window, cx);
        });
    });
    wait_for(visual, "workspace ready", |visual| {
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            this.repository.is_some() && !this.rows.is_empty()
        })
    })?;

    // 1. Search with trailing '/' matches directories and shows directory preview; Enter reveals & expands.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.open_locator(window, cx));
    });
    wait_for(visual, "locator open", |visual| {
        visual.update(|_, cx| workspace.read(cx).locator.open)
    })?;
    visual.simulate_input("docs/api/");
    wait_for(visual, "directory result + preview", |visual| {
        visual.update(|_, cx| {
            let locator = &workspace.read(cx).locator;
            !locator.busy
                && locator.pending.is_none()
                && locator
                    .items
                    .first()
                    .is_some_and(|item| item.directory && item.path == Path::new("docs/api"))
                && matches!(
                    locator.preview.as_ref(),
                    Some(Preview::Directory(dir)) if dir.path == Path::new("docs/api")
                )
        })
    })?;
    assert!(visual.debug_bounds("locator-directory-preview").is_some());
    visual.simulate_keystrokes("enter");
    wait_for(visual, "directory revealed and expanded", |visual| {
        visual.update(|window, cx| {
            let this = workspace.read(cx);
            !this.locator.open
                && this.tabs.paths().is_empty()
                && this.expanded.contains(Path::new("docs"))
                && this.expanded.contains(Path::new("docs/api"))
                && this.tree.tree_keyboard_path == Path::new("docs/api")
                && this.tree.tree_focus.is_focused(window)
        })
    })?;

    // 2. Empty directory is searchable and previews cleanly.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.open_locator(window, cx));
    });
    wait_for(visual, "locator reopen", |visual| {
        visual.update(|_, cx| workspace.read(cx).locator.open)
    })?;
    visual.simulate_input("empty_dir/");
    wait_for(visual, "empty dir preview", |visual| {
        visual.update(|_, cx| {
            let locator = &workspace.read(cx).locator;
            !locator.busy
                && locator.pending.is_none()
                && matches!(
                    locator.preview.as_ref(),
                    Some(Preview::Directory(dir)) if dir.path == Path::new("empty_dir") && dir.entries.is_empty()
                )
        })
    })?;
    visual.simulate_keystrokes("escape");
    wait_for(visual, "locator closed after empty dir", |visual| {
        visual.update(|_, cx| !workspace.read(cx).locator.open)
    })?;

    // 3. Alt+Enter on a file reveals it in the file tree without opening a tab.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.open_locator(window, cx));
    });
    wait_for(visual, "locator open for alt-enter", |visual| {
        visual.update(|_, cx| workspace.read(cx).locator.open)
    })?;
    visual.simulate_input("main.rs");
    wait_for(visual, "main.rs match", |visual| {
        visual.update(|_, cx| {
            let locator = &workspace.read(cx).locator;
            !locator.busy
                && locator
                    .items
                    .first()
                    .is_some_and(|item| !item.directory && item.path == Path::new("src/main.rs"))
        })
    })?;
    visual.simulate_keystrokes("alt-enter");
    wait_for(
        visual,
        "src/main.rs revealed without opening tab",
        |visual| {
            visual.update(|window, cx| {
                let this = workspace.read(cx);
                !this.locator.open
                    && this.tabs.paths().is_empty()
                    && this.expanded.contains(Path::new("src"))
                    && this.tree.tree_keyboard_path == Path::new("src/main.rs")
                    && this.tree.tree_focus.is_focused(window)
            })
        },
    )?;

    // 4. Inline reveal button clicks through to tree without opening a tab.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.open_locator(window, cx));
    });
    wait_for(visual, "locator open for reveal button", |visual| {
        visual.update(|_, cx| workspace.read(cx).locator.open)
    })?;
    visual.simulate_input("readme.md");
    wait_for(visual, "readme.md match", |visual| {
        visual.update(|_, cx| {
            let locator = &workspace.read(cx).locator;
            !locator.busy
                && locator
                    .items
                    .first()
                    .is_some_and(|item| item.path == Path::new("docs/api/readme.md"))
        })
    })?;
    let reveal_btn = visual.debug_bounds("locator-result-reveal:0").unwrap();
    visual.simulate_click(reveal_btn.center(), Modifiers::default());
    wait_for(
        visual,
        "readme.md revealed via button without opening tab",
        |visual| {
            visual.update(|_, cx| {
                let this = workspace.read(cx);
                !this.locator.open
                    && this.tabs.paths().is_empty()
                    && this.tree.tree_keyboard_path == Path::new("docs/api/readme.md")
            })
        },
    )?;
    Ok(())
}

#[::core::prelude::v1::test]
fn global_budget_evicts_cold_tier2_before_tier1_and_protects_active_repo() -> Result<()> {
    let make_repo = |ignored_count: usize| -> Result<(tempfile::TempDir, Repository)> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(root)
                .status()?
                .success()
        );
        fs::write(root.join(".gitignore"), "ignored/\n")?;
        fs::create_dir_all(root.join("src"))?;
        fs::create_dir_all(root.join("ignored"))?;
        fs::write(root.join("src/main.rs"), "fn main() {}\n")?;
        for i in 0..ignored_count {
            fs::write(root.join(format!("ignored/item_{i:02}.log")), "ignored")?;
        }
        assert!(
            Command::new("git")
                .current_dir(root)
                .args(["add", ".gitignore", "src/main.rs"])
                .status()?
                .success()
        );
        let repo = Repository::open(root)?;
        Ok((dir, repo))
    };

    let (_d1, r1) = make_repo(20)?;
    let (_d2, r2) = make_repo(20)?;
    let (_d3, r3) = make_repo(20)?;

    let mut locator = Locator::new();
    let now = Instant::now();
    for (idx, (key, repo)) in [
        (b"cold".to_vec(), &r1),
        (b"warm".to_vec(), &r2),
        (b"active".to_vec(), &r3),
    ]
    .into_iter()
    .enumerate()
    {
        let mut session = Session::default();
        session.last_used = now + Duration::from_secs(idx as u64);
        session.paths.ensure_tier1(repo, 1, &|| false)?;
        session.paths.build_tier2(repo, 1, &|| false)?;
        session.titles.seed_known(
            PathBuf::from("docs/guide.md"),
            Some(format!("Title {idx}")),
            1,
        );
        locator.sessions.insert(key, session);
    }

    let cold_tier1_bytes = {
        let probe = PathCache::default();
        probe.ensure_tier1(&r1, 1, &|| false)?;
        probe.estimated_bytes()
    };
    let active_bytes = locator.sessions[b"active".as_slice()]
        .paths
        .estimated_bytes();
    let warm_bytes = locator.sessions[b"warm".as_slice()].paths.estimated_bytes();

    // Budget allows active + warm + cold's Tier 1, but not cold's Tier 2.
    let budget = active_bytes + warm_bytes + cold_tier1_bytes + 64;
    locator.trim_caches_with_budgets(Some(b"active"), budget, 1);

    // Coldest non-active repo loses Tier 2 first, keeping Tier 1 warm.
    assert!(!locator.sessions[b"cold".as_slice()].paths.has_tier2());
    assert!(
        locator.sessions[b"cold".as_slice()]
            .paths
            .has_warm_catalog()
    );
    // Warm and active repos remain untouched for paths; active repo's titles are protected.
    assert!(locator.sessions[b"warm".as_slice()].paths.has_tier2());
    assert!(locator.sessions[b"active".as_slice()].paths.has_tier2());
    assert!(
        locator.sessions[b"active".as_slice()]
            .titles
            .estimated_bytes()
            > 0
    );

    // Tighter budget forces coldest repo's Tier 1 to clear while still protecting active repo.
    locator.trim_caches_with_budgets(Some(b"active"), active_bytes, 1);
    assert!(
        !locator.sessions[b"cold".as_slice()]
            .paths
            .has_warm_catalog()
    );
    assert!(locator.sessions[b"active".as_slice()].paths.has_tier2());
    Ok(())
}

#[::core::prelude::v1::test]
fn locator_fast_probe_non_blank_typing_and_docs_tree_search() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?.join("repo");
    fs::create_dir_all(root.join("temp"))?;
    fs::create_dir_all(root.join("docs"))?;
    fs::create_dir_all(root.join("ignored_docs"))?;
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join(".gitignore"), "temp/\nignored_docs/\n")?;
    fs::write(root.join("temp/profile.log"), "profile log\n")?;
    fs::write(root.join("src/main.rs"), "fn main() {}\n")?;
    fs::write(root.join("docs/guide.md"), "# Architecture Guide\n")?;
    fs::write(root.join("ignored_docs/secret.md"), "# Secret Notes\n")?;
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&root)
            .status()?
            .success()
    );
    assert!(
        Command::new("git")
            .current_dir(&root)
            .args(["add", ".gitignore", "src/main.rs", "docs/guide.md"])
            .status()?
            .success()
    );

    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    cx.update(gpui_component::init);
    let store = Arc::new(Store::new(fixture.path().join("state"))?);
    let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
    let mut workspace = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view =
            cx.new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
        workspace = Some(view.clone());
        Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();
    visual.simulate_resize(size(px(960.), px(640.)));
    visual.update(|window, cx| {
        window.activate_window();
        workspace.update(cx, |this, cx| {
            this.open_repository(crate::workspace::Location { root, file: None }, window, cx);
        });
    });
    wait_for(visual, "workspace ready", |visual| {
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            this.repository.is_some() && !this.rows.is_empty()
        })
    })?;

    // Open Locator in Editor view and search exact ignored path (`temp/prof`).
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.open_locator(window, cx));
    });
    wait_for(visual, "locator open", |visual| {
        visual.update(|_, cx| workspace.read(cx).locator.open)
    })?;
    visual.simulate_input("temp/prof");
    wait_for(visual, "temp/prof match", |visual| {
        visual.update(|_, cx| {
            let locator = &workspace.read(cx).locator;
            !locator.busy
                && !locator.streaming
                && locator
                    .items
                    .first()
                    .is_some_and(|item| item.path == Path::new("temp/profile.log"))
        })
    })?;

    // Typing additional query characters in Mode::Files must not blank items synchronously.
    visual.simulate_input("i");
    visual.update(|_, cx| {
        assert!(!workspace.read(cx).locator.items.is_empty());
    });
    wait_for(visual, "temp/profi match", |visual| {
        visual.update(|_, cx| {
            let locator = &workspace.read(cx).locator;
            !locator.busy
                && locator
                    .items
                    .first()
                    .is_some_and(|item| item.path == Path::new("temp/profile.log"))
        })
    })?;

    // Fuzzy segment query (`tmp/prof`) also resolves `temp/profile.log`.
    visual.simulate_keystrokes("ctrl-a");
    visual.simulate_input("tmp/prof");
    wait_for(visual, "tmp/prof fuzzy match", |visual| {
        visual.update(|_, cx| {
            let locator = &workspace.read(cx).locator;
            !locator.busy
                && !locator.streaming
                && locator
                    .items
                    .iter()
                    .any(|item| item.path == Path::new("temp/profile.log"))
        })
    })?;
    visual.simulate_keystrokes("escape");
    wait_for(visual, "locator closed", |visual| {
        visual.update(|_, cx| !workspace.read(cx).locator.open)
    })?;

    // Switch to Docs view and verify Locator searches via docs_tree (including ignored docs).
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.switch_view(WorkspaceView::Docs, window, cx);
        });
    });
    wait_for(visual, "docs tree complete", |visual| {
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            this.view == WorkspaceView::Docs && this.docs_state.docs_tree_complete
        })
    })?;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.open_locator(window, cx));
    });
    wait_for(visual, "docs locator open", |visual| {
        visual.update(|_, cx| workspace.read(cx).locator.open)
    })?;
    visual.simulate_input("secret");
    wait_for(visual, "ignored doc found via docs_tree", |visual| {
        visual.update(|_, cx| {
            let locator = &workspace.read(cx).locator;
            !locator.busy
                && !locator.streaming
                && locator
                    .items
                    .iter()
                    .any(|item| item.path == Path::new("ignored_docs/secret.md"))
        })
    })?;
    Ok(())
}

#[::core::prelude::v1::test]
fn locator_files_prioritizes_open_tabs_including_external_and_untitled() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?.join("repo");
    let outside = fixture.path().canonicalize()?.join("outside");
    fs::create_dir_all(root.join("src"))?;
    fs::create_dir_all(root.join("bin"))?;
    fs::create_dir_all(&outside)?;
    fs::write(root.join(".gitignore"), "ignored.log\n")?;
    fs::write(root.join("src/main.rs"), "fn main() {}\n")?;
    fs::write(root.join("bin/main.rs"), "fn bin_main() {}\n")?;
    fs::write(root.join("src/lib.rs"), "pub fn lib() {}\n")?;
    fs::write(root.join("domain_notes.rs"), "// domain notes\n")?;
    fs::write(root.join("ignored.log"), "secret log line\n")?;
    let external = outside.join("external_note.txt");
    fs::write(&external, "outside content\n")?;
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&root)
            .status()?
            .success()
    );
    assert!(
        Command::new("git")
            .current_dir(&root)
            .args([
                "add",
                ".gitignore",
                "src/main.rs",
                "bin/main.rs",
                "src/lib.rs",
                "domain_notes.rs",
            ])
            .status()?
            .success()
    );

    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    cx.update(gpui_component::init);
    let store = Arc::new(Store::new(fixture.path().join("state"))?);
    let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
    let mut workspace = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view =
            cx.new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
        workspace = Some(view.clone());
        Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();
    visual.simulate_resize(size(px(960.), px(640.)));
    visual.update(|window, cx| {
        window.activate_window();
        workspace.update(cx, |this, cx| {
            this.open_repository(crate::workspace::Location { root, file: None }, window, cx);
        });
    });
    wait_for(visual, "workspace ready", |visual| {
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            this.repository.is_some() && !this.rows.is_empty()
        })
    })?;

    let open_and_wait = |visual: &mut VisualTestContext, path: PathBuf| -> Result<()> {
        let expected = path.clone();
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_file(path, false, window, cx);
            });
        });
        wait_for(visual, "tab opened", |visual| {
            visual.update(|_, cx| {
                let this = workspace.read(cx);
                this.tabs.active() == Some(expected.as_path()) && this.files.contains_key(&expected)
            })
        })
    };

    // Open ignored, external, untitled (with unsaved text), domain_notes.rs, and bin/main.rs.
    let ignored = PathBuf::from("ignored.log");
    let domain_notes = PathBuf::from("domain_notes.rs");
    let bin_main = PathBuf::from("bin/main.rs");
    open_and_wait(visual, ignored.clone())?;
    open_and_wait(visual, external.clone())?;
    let untitled_path = visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let path = this.create_untitled_tab(window, cx);
            this.files[&path].editor.update(cx, |editor, cx| {
                editor.replace_text_in_range(None, "unsaved draft text", window, cx);
            });
            path
        })
    });
    open_and_wait(visual, domain_notes.clone())?;
    open_and_wait(visual, bin_main.clone())?;

    // Re-activate external so MRU order after active is: bin_main, domain_notes, untitled, ignored.
    open_and_wait(visual, external.clone())?;
    // Activate untitled so active=untitled, then MRU: external, bin_main, domain_notes, ignored.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_file(untitled_path.clone(), false, window, cx);
        });
    });
    wait_for(visual, "untitled active", |visual| {
        visual.update(|_, cx| workspace.read(cx).tabs.active() == Some(untitled_path.as_path()))
    })?;

    // Open Quick Locate with empty query.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.open_file_locator(window, cx));
    });
    wait_for(visual, "locator empty query ready", |visual| {
        visual.update(|_, cx| {
            let locator = &workspace.read(cx).locator;
            locator.open
                && !locator.busy
                && !locator.streaming
                && locator.pending.is_none()
                && locator.preview.is_some()
                && locator.items.len() >= 5
        })
    })?;
    visual.run_until_parked();
    visual.update(|window, _| window.refresh());

    visual.update(|_, cx| {
        let this = workspace.read(cx);
        let items = &this.locator.items;
        assert_eq!(
            items
                .iter()
                .take(5)
                .map(|entry| entry.path.as_path())
                .collect::<Vec<_>>(),
            vec![
                untitled_path.as_path(),
                external.as_path(),
                bin_main.as_path(),
                domain_notes.as_path(),
                ignored.as_path(),
            ]
        );
        // Closed repo files come after all open tabs.
        assert!(items.len() > 5);

        // Untitled preview shows unsaved text and display path never leaks stroll-untitled:.
        match this.locator.preview.as_ref() {
            Some(Preview::File(preview)) => {
                assert_eq!(preview.text.to_string(), "unsaved draft text");
                assert!(
                    !this
                        .locator_display_path(&preview.entry.path)
                        .contains("stroll-untitled:")
                );
            }
            _ => panic!("expected file preview for untitled tab"),
        }
    });
    // Selected untitled row has no reveal button.
    assert!(visual.debug_bounds("locator-result-reveal:0").is_none());

    // External row (index 1) also has no reveal button when selected.
    visual.simulate_keystrokes("down");
    wait_for(visual, "external row selected", |visual| {
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            this.locator_tab().selected == 1 && this.locator.pending.is_none()
        })
    })?;
    visual.run_until_parked();
    visual.update(|window, _| window.refresh());
    assert!(visual.debug_bounds("locator-result-reveal:1").is_none());

    // Move back up to active tab (index 0) and press Enter: idempotent.
    visual.simulate_keystrokes("up");
    wait_for(visual, "untitled row re-selected", |visual| {
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            this.locator_tab().selected == 0 && this.locator.pending.is_none()
        })
    })?;
    visual.simulate_keystrokes("enter");
    wait_for(visual, "idempotent enter keeps untitled active", |visual| {
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            !this.locator.open && this.tabs.active() == Some(untitled_path.as_path())
        })
    })?;

    // Query external filename and activate it.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.open_file_locator(window, cx));
    });
    wait_for(visual, "locator reopened", |visual| {
        visual.update(|_, cx| workspace.read(cx).locator.open)
    })?;
    visual.simulate_keystrokes("ctrl-a");
    visual.simulate_input("external_note");
    wait_for(visual, "external query matched", |visual| {
        visual.update(|_, cx| {
            let locator = &workspace.read(cx).locator;
            !locator.busy
                && !locator.streaming
                && locator.pending.is_none()
                && locator
                    .items
                    .first()
                    .is_some_and(|item| item.path == external)
        })
    })?;
    visual.simulate_keystrokes("enter");
    wait_for(visual, "external tab activated", |visual| {
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            !this.locator.open && this.tabs.active() == Some(external.as_path())
        })
    })?;

    // Quality ranking: query "main.rs" -> open bin/main.rs (quality 5) beats closed src/main.rs (quality 5),
    // and both beat open domain_notes.rs (subsequence quality 1).
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.open_file_locator(window, cx));
    });
    wait_for(visual, "locator reopened for ranking", |visual| {
        visual.update(|_, cx| workspace.read(cx).locator.open)
    })?;
    visual.simulate_keystrokes("ctrl-a");
    visual.simulate_input("main.rs");
    wait_for(visual, "main.rs ranking ready", |visual| {
        visual.update(|_, cx| {
            let locator = &workspace.read(cx).locator;
            !locator.busy
                && !locator.streaming
                && locator.pending.is_none()
                && locator.items.len() >= 2
        })
    })?;
    visual.update(|_, cx| {
        let items = &workspace.read(cx).locator.items;
        assert_eq!(items[0].path, bin_main);
        assert_eq!(items[1].path, Path::new("src/main.rs"));
        if let Some(domain_pos) = items.iter().position(|item| item.path == domain_notes) {
            assert!(domain_pos > 1);
        }
    });

    // Query "untitled" matches the untitled tab at index 0 and activates it.
    visual.simulate_keystrokes("ctrl-a");
    visual.simulate_input("untitled");
    wait_for(visual, "untitled query matched", |visual| {
        visual.update(|_, cx| {
            let locator = &workspace.read(cx).locator;
            !locator.busy
                && !locator.streaming
                && locator.pending.is_none()
                && locator
                    .items
                    .first()
                    .is_some_and(|item| item.path == untitled_path)
        })
    })?;
    visual.simulate_keystrokes("enter");
    wait_for(visual, "untitled activated from search", |visual| {
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            !this.locator.open && this.tabs.active() == Some(untitled_path.as_path())
        })
    })?;
    Ok(())
}

#[::core::prelude::v1::test]
fn locator_docs_prioritizes_open_documents_including_external() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?.join("repo");
    let outside = fixture.path().canonicalize()?.join("outside");
    fs::create_dir_all(root.join("docs"))?;
    fs::create_dir_all(root.join("src"))?;
    fs::create_dir_all(&outside)?;
    fs::write(root.join("src/code.rs"), "fn main() {}\n")?;
    fs::write(root.join("docs/alpha.md"), "# Alpha\n")?;
    fs::write(root.join("docs/beta.md"), "# Beta\n")?;
    fs::write(root.join("docs/gamma.md"), "# Gamma\n")?;
    let ext_doc = outside.join("ext_doc.md");
    fs::write(&ext_doc, "# External Doc\n")?;
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&root)
            .status()?
            .success()
    );
    assert!(
        Command::new("git")
            .current_dir(&root)
            .args([
                "add",
                "src/code.rs",
                "docs/alpha.md",
                "docs/beta.md",
                "docs/gamma.md",
            ])
            .status()?
            .success()
    );

    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    cx.update(gpui_component::init);
    let store = Arc::new(Store::new(fixture.path().join("state"))?);
    let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
    let mut workspace = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view =
            cx.new(|cx| Workspace::with_config(store, config, WorkspaceView::Docs, window, cx));
        workspace = Some(view.clone());
        Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();
    visual.simulate_resize(size(px(960.), px(640.)));
    visual.update(|window, cx| {
        window.activate_window();
        workspace.update(cx, |this, cx| {
            this.open_repository(crate::workspace::Location { root, file: None }, window, cx);
        });
    });
    wait_for(visual, "docs workspace ready", |visual| {
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            this.repository.is_some()
                && this.view == WorkspaceView::Docs
                && this.docs_state.docs_tree_complete
        })
    })?;

    let open_doc_and_wait = |visual: &mut VisualTestContext, path: PathBuf| -> Result<()> {
        let expected = path.clone();
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_doc(path, None, window, cx);
            });
        });
        wait_for(visual, "doc opened", |visual| {
            visual.update(|_, cx| {
                let this = workspace.read(cx);
                this.session.document.as_deref() == Some(expected.as_path())
                    && this.doc.is_some()
                    && this.docs_state.doc_loading.is_none()
            })
        })
    };

    let alpha = PathBuf::from("docs/alpha.md");
    let beta = PathBuf::from("docs/beta.md");
    let gamma = PathBuf::from("docs/gamma.md");
    open_doc_and_wait(visual, beta.clone())?;
    open_doc_and_wait(visual, ext_doc.clone())?;
    open_doc_and_wait(visual, alpha.clone())?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.open_file_locator(window, cx));
    });
    wait_for(visual, "docs locator ready", |visual| {
        visual.update(|_, cx| {
            let locator = &workspace.read(cx).locator;
            locator.open
                && !locator.busy
                && !locator.streaming
                && locator.pending.is_none()
                && locator.preview.is_some()
                && locator.items.len() >= 4
        })
    })?;

    visual.update(|_, cx| {
        let items = &workspace.read(cx).locator.items;
        assert_eq!(
            items
                .iter()
                .take(3)
                .map(|entry| entry.path.as_path())
                .collect::<Vec<_>>(),
            vec![alpha.as_path(), ext_doc.as_path(), beta.as_path()]
        );
        assert!(items.iter().any(|entry| entry.path == gamma));
        assert!(
            items
                .iter()
                .all(|entry| entry.directory || docs::is_markdown(&entry.path))
        );
    });

    // Selecting the external document switches to it cleanly.
    visual.simulate_keystrokes("down");
    wait_for(visual, "external doc selected", |visual| {
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            this.locator_tab().selected == 1 && this.locator.pending.is_none()
        })
    })?;
    visual.simulate_keystrokes("enter");
    wait_for(visual, "external doc activated", |visual| {
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            !this.locator.open && this.session.document.as_deref() == Some(ext_doc.as_path())
        })
    })?;
    Ok(())
}

#[::core::prelude::v1::test]
fn locator_drag_updates_origin_dynamically_and_snaps_pixels() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("repo");
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&root)
            .status()?
            .success()
    );
    fs::write(root.join("main.rs"), "fn main() {}\n")?;
    let repository = Arc::new(Repository::open(&root)?);
    let store = Arc::new(Store::new(temp.path().join("state"))?);
    let config = ConfigFile::load(Some(temp.path().join("config.toml")));
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(cfg!(target_os = "linux")),
    );
    app.update(gpui_component::init);
    let mut workspace = None;
    let (_, visual) = app.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut this = Workspace::with_config(store, config, WorkspaceView::Editor, window, cx);
            this.repository = Some(repository);
            this
        });
        workspace = Some(view.clone());
        Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_text_locator(window, cx);
            this.locator_seed_text_results_for_bench(20, window, cx);
            this.locator_show_file_preview_for_bench(
                PathBuf::from("main.rs"),
                "fn main() {}\n".to_owned(),
                window,
                cx,
            );
        });
    });
    for _ in 0..4 {
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
    }

    let (before_bounds, scale) = visual.update(|window, cx| {
        let this = workspace.read(cx);
        (
            this.locator_geometry_for_bench(window.viewport_size()).0,
            window.scale_factor(),
        )
    });
    let start_pt = point(
        before_bounds.right() - px(80.),
        before_bounds.top() + px(18.),
    );
    let dx = if before_bounds.left() > px(120.) {
        -2.5
    } else {
        2.5
    };
    let dy = if before_bounds.top() > px(120.) {
        -1.5
    } else {
        1.5
    };

    let drag_once = |visual: &mut VisualTestContext, start: Point<Pixels>| {
        visual.update(|window, cx| {
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    position: start,
                    modifiers: Modifiers::none(),
                    button: MouseButton::Left,
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            window.draw(cx).clear(cx);
        });

        let mut final_pt = start;
        for step in 1..=5 {
            final_pt = point(
                start.x + px(dx * step as f32),
                start.y + px(dy * step as f32),
            );
            visual.update(|window, cx| {
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: final_pt,
                        pressed_button: Some(MouseButton::Left),
                        modifiers: Modifiers::none(),
                    }),
                    cx,
                );
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        }
        visual.update(|window, cx| {
            window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    position: final_pt,
                    modifiers: Modifiers::none(),
                    button: MouseButton::Left,
                    click_count: 1,
                }),
                cx,
            );
            window.draw(cx).clear(cx);
        });
    };

    drag_once(visual, start_pt);
    let mid_bounds = visual.update(|window, cx| {
        workspace
            .read(cx)
            .locator_geometry_for_bench(window.viewport_size())
            .0
    });
    assert_ne!(
        before_bounds.origin, mid_bounds.origin,
        "dragging locator must update its origin"
    );
    assert_eq!(
        (f32::from(mid_bounds.origin.x) * scale).fract(),
        0.,
        "locator dragged x position must snap to device pixels"
    );
    assert_eq!(
        (f32::from(mid_bounds.origin.y) * scale).fract(),
        0.,
        "locator dragged y position must snap to device pixels"
    );

    // Second drag must compute origin dynamically from the updated bounds instead of jumping back.
    let second_start = point(mid_bounds.right() - px(80.), mid_bounds.top() + px(18.));
    drag_once(visual, second_start);
    let after_bounds = visual.update(|window, cx| {
        workspace
            .read(cx)
            .locator_geometry_for_bench(window.viewport_size())
            .0
    });
    let first_delta = mid_bounds.origin - before_bounds.origin;
    let second_delta = after_bounds.origin - mid_bounds.origin;
    assert_eq!(
        second_delta, first_delta,
        "second drag must advance relative to the updated origin"
    );
    Ok(())
}

#[cfg(target_os = "linux")]
#[::core::prelude::v1::test]
fn projects_locator_typing_has_no_flicker_or_partial_repaint_mismatch() -> Result<()> {
    use gpui::{HeadlessAppContext, PartialFrame, PlatformHeadlessRenderer};
    use gpui_wgpu::WgpuHeadlessRenderer;
    use std::cell::RefCell;
    use std::rc::Rc;

    struct SharedRenderer {
        inner: Rc<RefCell<WgpuHeadlessRenderer>>,
    }

    impl PlatformHeadlessRenderer for SharedRenderer {
        fn render_scene_to_image(
            &mut self,
            scene: &gpui::Scene,
            size: Size<gpui::DevicePixels>,
        ) -> anyhow::Result<image::RgbaImage> {
            self.inner.borrow_mut().render_scene_to_image(scene, size)
        }

        fn render_scene(
            &mut self,
            scene: &gpui::Scene,
            size: Size<gpui::DevicePixels>,
        ) -> anyhow::Result<()> {
            self.inner.borrow_mut().render_scene(scene, size)
        }

        fn sprite_atlas(&self) -> Arc<dyn gpui::PlatformAtlas> {
            self.inner.borrow().sprite_atlas()
        }
    }

    #[derive(Clone, Copy, Debug)]
    struct Scenario {
        name: &'static str,
        gradient_title_bar: bool,
        open_file: bool,
        sidebar_visible: bool,
        trigger_sidebar_update: bool,
        agent_open: bool,
        move_worktree: bool,
    }

    let scenarios = [
        Scenario {
            name: "A_default_open_file",
            gradient_title_bar: false,
            open_file: true,
            sidebar_visible: true,
            trigger_sidebar_update: false,
            agent_open: false,
            move_worktree: false,
        },
        Scenario {
            name: "B_gradient_sidebar_update",
            gradient_title_bar: true,
            open_file: true,
            sidebar_visible: true,
            trigger_sidebar_update: true,
            agent_open: false,
            move_worktree: false,
        },
        Scenario {
            name: "C_no_file_no_sidebar",
            gradient_title_bar: false,
            open_file: false,
            sidebar_visible: false,
            trigger_sidebar_update: false,
            agent_open: false,
            move_worktree: false,
        },
        Scenario {
            name: "D_gradient_sidebar_no_file",
            gradient_title_bar: true,
            open_file: false,
            sidebar_visible: true,
            trigger_sidebar_update: true,
            agent_open: false,
            move_worktree: true,
        },
        Scenario {
            name: "E_with_agent_panel_open",
            gradient_title_bar: false,
            open_file: true,
            sidebar_visible: true,
            trigger_sidebar_update: false,
            agent_open: true,
            move_worktree: false,
        },
    ];

    let pixel_diff = |a: &image::RgbaImage,
                      b: &image::RgbaImage,
                      clip: Bounds<Pixels>,
                      scale: f32|
     -> (
        usize,
        u8,
        Option<[u32; 4]>,
        Vec<(u32, u32, [u8; 4], [u8; 4])>,
    ) {
        let (w, h) = a.dimensions();
        let x0 = ((f32::from(clip.left()) * scale).floor().max(0.) as u32).min(w);
        let y0 = ((f32::from(clip.top()) * scale).floor().max(0.) as u32).min(h);
        let x1 = ((f32::from(clip.right()) * scale).ceil().max(0.) as u32).min(w);
        let y1 = ((f32::from(clip.bottom()) * scale).ceil().max(0.) as u32).min(h);
        let mut count = 0usize;
        let mut max_delta = 0u8;
        let mut bbox: Option<[u32; 4]> = None;
        let mut samples = Vec::new();
        for y in y0..y1 {
            for x in x0..x1 {
                let pa = a.get_pixel(x, y).0;
                let pb = b.get_pixel(x, y).0;
                if pa != pb {
                    count += 1;
                    for c in 0..4 {
                        max_delta = max_delta.max(pa[c].abs_diff(pb[c]));
                    }
                    bbox = Some(match bbox {
                        None => [x, y, x, y],
                        Some([mx0, my0, mx1, my1]) => {
                            [mx0.min(x), my0.min(y), mx1.max(x), my1.max(y)]
                        }
                    });
                    if samples.len() < 6 {
                        samples.push((x, y, pa, pb));
                    }
                }
            }
        }
        (count, max_delta, bbox, samples)
    };

    let mut failures = Vec::new();

    for scenario in scenarios {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("repo");
        fs::create_dir_all(root.join("src"))?;
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        fs::write(
            root.join("src/main.rs"),
            (0..80)
                .map(|i| format!("fn line_{i}() {{ let value = {i}; println!(\"{{value}}\"); }}\n"))
                .collect::<String>(),
        )?;
        let config_path = temp.path().join("config.toml");
        fs::write(
            &config_path,
            format!(
                "[appearance]\ngradient_title_bar = {}\n[lsp]\nenabled = false\n",
                scenario.gradient_title_bar
            ),
        )?;
        let store = Arc::new(Store::new(temp.path().join("state"))?);
        let config = ConfigFile::load(Some(config_path));

        let renderer_handle = Rc::new(RefCell::new(WgpuHeadlessRenderer::new()?));
        let renderer_for_app = renderer_handle.clone();
        let mut app = HeadlessAppContext::with_platform(
            crate::test_support::text_system(true),
            Arc::new(gpui_kit_assets::AllAssets),
            move || {
                Ok(Some(Box::new(SharedRenderer {
                    inner: renderer_for_app.clone(),
                })))
            },
        );
        app.update(|cx| {
            gpui_component::init(cx);
            cx.set_reduce_motion(true);
        });

        let viewport = size(px(1100.), px(720.));
        let mut workspace = None;
        let window: AnyWindowHandle = app
            .open_window(viewport, |window, cx| {
                let view = cx.new(|cx| {
                    Workspace::with_config(store, config, WorkspaceView::Editor, window, cx)
                });
                workspace = Some(view.clone());
                cx.new(|cx| Root::new(view, window, cx))
            })?
            .into();
        let workspace = workspace.unwrap();

        let recents_root = temp.path().to_path_buf();
        app.update_window(window, |_, window, cx| {
            window.set_scale_factor(1.);
            window.activate_window();
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    crate::repository::Location {
                        root: root.clone(),
                        file: scenario.open_file.then(|| PathBuf::from("src/main.rs")),
                    },
                    window,
                    cx,
                );
                this.set_file_tree_visible(scenario.sidebar_visible);
                if scenario.agent_open {
                    this.session.agent_open = Some(true);
                }
                let mut recents = Vec::new();
                for i in 0..24 {
                    let name = match i {
                        0 => "alpha-repo",
                        1 => "beta-project",
                        2 => "repo-reader",
                        3 => "report-tool",
                        4 => "repro-app",
                        _ => "sample-item",
                    };
                    let r = recents_root.join(format!("{name}-{i:02}"));
                    let c = r.join(".git");
                    let entry: crate::repository::RecentRepository =
                        serde_json::from_value(serde_json::json!({
                            "root": r,
                            "common_dir": c,
                        }))
                        .unwrap();
                    recents.push(entry);
                }
                this.set_recents_for_bench(recents);
                cx.notify();
            });
        })?;
        for _ in 0..4 {
            app.run_until_parked();
            app.update_window(window, |_, window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            })?;
        }

        // Open Projects locator (Space + P).
        app.update_window(window, |_, window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_project_locator(window, cx);
                let trees: Vec<crate::repository::Worktree> = (0..10)
                    .map(|i| {
                        serde_json::from_value(serde_json::json!({
                            "root": root.join(format!("wt-{i:02}")),
                            "reference": format!("refs/heads/feat-{i:02}"),
                            "main": i == 0,
                            "available": true,
                            "locked": false,
                            "branch": format!("feat-{i:02}"),
                        }))
                        .unwrap()
                    })
                    .collect();
                this.cache_current_project_worktrees(&trees);
                this.refresh_project_locator(cx);
            });
        })?;
        for _ in 0..4 {
            app.run_until_parked();
            app.update_window(window, |_, window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            })?;
        }

        let (popup_bounds, scale) = app.update_window(window, |_, window, cx| {
            (
                workspace
                    .read(cx)
                    .locator_geometry_for_bench(window.viewport_size())
                    .0,
                window.scale_factor(),
            )
        })?;
        let full_vp = Bounds::new(point(px(0.), px(0.)), viewport);
        let device_vp = viewport.to_device_pixels(scale);

        let mut prev_partial = PartialFrame::default();
        let mut step_idx = 0usize;

        let actions: Vec<(&str, &str)> = vec![
            ("settle_0", ""),
            ("settle_1", ""),
            ("type_r", "r"),
            ("idle_r_1", ""),
            ("idle_r_2", ""),
            ("type_e", "e"),
            ("idle_e_1", ""),
            ("type_p", "p"),
            ("idle_p_1", ""),
            ("type_z", "z"),
            ("idle_z_1", ""),
            ("bksp_z", "\x08"),
            ("idle_after_bksp_1", ""),
            ("idle_after_bksp_2", ""),
            ("type_a", "a"),
            ("idle_a_1", ""),
            ("clear_and_retype", "\x03"),
            ("move_worktree", "\x0e"),
        ];

        let mut last_idle_img: Option<(String, image::RgbaImage)> = None;
        let mut prev_query = String::new();

        for (label, text) in actions {
            step_idx += 1;
            app.update_window(window, |_, window, cx| {
                workspace.update(cx, |this, cx| {
                    if text == "\x08" {
                        let q = this.locator.inputs().query.clone();
                        q.update(cx, |input, cx| {
                            let val = input.value().to_string();
                            let mut chars = val.chars();
                            chars.next_back();
                            let next = chars.as_str().to_owned();
                            input.set_value(next, window, cx);
                        });
                        this.locator_changed(window, cx);
                    } else if text == "\x03" {
                        let q = this.locator.inputs().query.clone();
                        q.update(cx, |input, cx| {
                            input.set_value("", window, cx);
                        });
                        this.locator_changed(window, cx);
                    } else if text == "\x0e" {
                        if scenario.move_worktree {
                            this.move_project_worktree(false, cx);
                        }
                    } else if !text.is_empty() {
                        let q = this.locator.inputs().query.clone();
                        q.update(cx, |input, cx| {
                            let next = format!("{}{text}", input.value());
                            input.set_value(next, window, cx);
                        });
                        this.locator_changed(window, cx);
                    }
                    if scenario.trigger_sidebar_update && label.starts_with("idle_") {
                        App::notify(cx, this.cached_views.sidebar.entity_id());
                    }
                    // Force a frame even on idle ticks so live -> cached chunk replay runs.
                    if label.starts_with("idle_") || label.starts_with("settle_") {
                        cx.notify();
                    }
                });
            })?;
            app.run_until_parked();
            app.update_window(window, |_, window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            })?;

            let (query_now, pf_info, blurs_info, post_blur_leaks, pre_blur_overflows) = app
                .update_window(window, |_, window, cx| {
                    let query_now = workspace.read(cx).locator_tab().query.query.clone();
                    let scene = window.rendered_scene();
                    let mut curr = PartialFrame::default();
                    let pf = scene.partial_frame_with_previous(Some(&prev_partial), &mut curr);
                    let pf_info = pf.map(|(b, cap, ov)| {
                        (b, cap, ov, curr.overlay_only(), curr.outside_reused())
                    });
                    if curr.outside_reused() {
                        curr.restore_reused_outside(&mut prev_partial);
                    }
                    prev_partial = curr;
                    let blurs: Vec<u32> = scene.backdrop_blurs.iter().map(|b| b.order).collect();
                    let first_blur = blurs.first().copied();
                    let post_blur_leaks = first_blur.map_or(0, |bo| {
                        // Primitives in popup_bounds whose order <= blur order (wait: popup bg is after blur).
                        scene.quads.iter().filter(|q| q.order >= bo).count()
                    });
                    let overflow_quads: Vec<_> = first_blur.map_or_else(Vec::new, |bo| {
                        let pbounds = Bounds::new(
                            point(
                                gpui::ScaledPixels(f32::from(popup_bounds.left()) * scale),
                                gpui::ScaledPixels(f32::from(popup_bounds.top()) * scale),
                            ),
                            size(
                                gpui::ScaledPixels(f32::from(popup_bounds.size.width) * scale),
                                gpui::ScaledPixels(f32::from(popup_bounds.size.height) * scale),
                            ),
                        );
                        scene
                            .quads
                            .iter()
                            .filter(|q| q.order >= bo && !q.bounds.intersects(&pbounds))
                            .map(|q| (q.order, q.bounds, q.background))
                            .collect()
                    });
                    let pre_blur_overflows = overflow_quads.len();
                    (
                        query_now,
                        pf_info,
                        blurs,
                        post_blur_leaks,
                        pre_blur_overflows,
                    )
                })?;

            // Capture from the persistent renderer first.
            let partial_img = app.capture_screenshot(window)?;

            // Check idle-to-idle oscillation (identical query, same view state).
            if query_now == prev_query
                && label.starts_with("idle_")
                && !scenario.trigger_sidebar_update
                && let Some((prev_label, prev_img)) = &last_idle_img
            {
                let (cnt, max_d, bbox, samples) =
                    pixel_diff(&partial_img, prev_img, popup_bounds, scale);
                if cnt > 0 && max_d > 0 {
                    failures.push(format!(
                        "[{}] step {step_idx} ({label} vs {prev_label}) OSCILLATION inside popup: query={query_now:?} diff={cnt} max_delta={max_d} bbox={bbox:?} pf={pf_info:?} blurs={blurs_info:?} post_blur_quads={post_blur_leaks} outside_blur_quads={pre_blur_overflows} samples={samples:?}",
                        scenario.name
                    ));
                }
            }
            last_idle_img = Some((label.to_owned(), partial_img.clone()));
            prev_query = query_now.clone();

            // Check critical scene invariants directly.
            if let Some((_, _, ov, ov_only, _)) = pf_info {
                if !blurs_info.is_empty() && ov.is_none() {
                    failures.push(format!(
                        "[{}] step {step_idx} ({label}) INVARIANT: blurs={blurs_info:?} but overlay=None! pf={pf_info:?} query={query_now:?}",
                        scenario.name
                    ));
                }
                if ov_only && pre_blur_overflows > 0 {
                    failures.push(format!(
                        "[{}] step {step_idx} ({label}) INVARIANT: {pre_blur_overflows} quads outside popup have order >= blur ({blurs_info:?})! pf={pf_info:?}",
                        scenario.name
                    ));
                }
            }

            // On the final frame of each interesting phase, compare persistent partial render
            // against a fresh full repaint on the exact same Scene (same WgpuAtlas).
            if matches!(
                label,
                "settle_1"
                    | "type_r"
                    | "idle_r_2"
                    | "type_p"
                    | "idle_p_1"
                    | "idle_after_bksp_2"
                    | "move_worktree"
            ) {
                let full_img = app.update_window(window, |_, window, _| {
                    let mut r = renderer_handle.borrow_mut();
                    // Force `retained = None` via an empty scene with no partial regions or blurs.
                    r.render_scene(&gpui::Scene::default(), device_vp)?;
                    r.render_scene_to_image(window.rendered_scene(), device_vp)
                })??;
                let (cnt, max_d, bbox, samples) =
                    pixel_diff(&partial_img, &full_img, full_vp, scale);
                if cnt > 0 {
                    let (pcnt, pmax_d, pbbox, _) =
                        pixel_diff(&partial_img, &full_img, popup_bounds, scale);
                    failures.push(format!(
                        "[{}] step {step_idx} ({label}) PARTIAL_VS_FULL mismatch: full_diff={cnt} max_delta={max_d} bbox={bbox:?} popup_diff={pcnt} popup_max_delta={pmax_d} popup_bbox={pbbox:?} pf={pf_info:?} blurs={blurs_info:?} outside_blur_quads={pre_blur_overflows} samples={samples:?}",
                        scenario.name
                    ));
                }
            }
        }
    }

    assert!(
        failures.is_empty(),
        "Projects locator flicker/mismatch detected ({} issues):\n{}",
        failures.len(),
        failures.join("\n")
    );
    Ok(())
}

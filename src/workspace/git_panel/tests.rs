use std::{fs, path::Path, process::Command};

use super::*;
use crate::repository::{Location, Store};
use crate::workspace::WorkspaceView;

mod ai_commit_tests;
mod collapse_render_tests;
#[cfg(target_os = "linux")]
mod diff_scroll_benchmark;
mod history_render_tests;
mod inlay_hints_tests;
mod management_tools_tests;
mod navigation_render_tests;
mod reflog_and_history_tools_tests;
mod subrepo_tests;
mod tags_and_stash_tests;

fn git(root: &Path, args: &[&str]) {
    let result = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn color_bytes(color: gpui::Hsla) -> [u8; 4] {
    let rgba: gpui::Rgba = color.into();
    [
        (rgba.r * 255.).round() as u8,
        (rgba.g * 255.).round() as u8,
        (rgba.b * 255.).round() as u8,
        (rgba.a * 255.).round() as u8,
    ]
}

#[::core::prelude::v1::test]
fn git_tree_follows_the_review_and_respects_manual_browsing() {
    fn draw(visual: &mut VisualTestContext) {
        for _ in 0..8 {
            visual.run_until_parked();
            visual.executor().advance_clock(Duration::from_millis(32));
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        }
    }

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("folder")).unwrap();
    git(&root, &["init", "-qb", "main"]);
    git(&root, &["config", "user.name", "Reviewer"]);
    git(&root, &["config", "user.email", "reviewer@example.invalid"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    let paths = (0..36)
        .map(|ix| format!("folder/{ix:02}.txt"))
        .chain(["outside.txt".into()])
        .collect::<Vec<_>>();
    for path in &paths {
        fs::write(root.join(path), "original\n").unwrap();
    }
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "initial"]);
    for path in &paths {
        fs::write(root.join(path), "changed\n").unwrap();
    }
    let store = Arc::new(Store::new(fixture.path().join("state")).unwrap());
    let config = crate::config::ConfigFile::load(Some(fixture.path().join("config.toml")));
    let platform = gpui_platform::current_platform(true);
    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        platform.text_system(),
    );
    cx.update(gpui_component::init);
    let (workspace, visual) = cx.add_window_view(|window, cx| {
        Workspace::with_config(store, config, WorkspaceView::Git, window, cx)
    });
    visual.simulate_resize(size(px(1280.), px(470.)));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_repository(Location { root, file: None }, window, cx);
        });
    });
    draw(visual);
    let panel = visual.update(|_, cx| workspace.read(cx).git.clone().unwrap());
    let active = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| {
            let panel = panel.read(cx);
            panel
                .active_file(cx)
                .map(|ix| panel.review.as_ref().unwrap().detail.files[ix].path.clone())
        })
    };
    let tree = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| panel.read(cx).tree_scroll.0.borrow().base_handle.clone())
    };
    let row = |visual: &mut VisualTestContext, index: usize| {
        visual.update(|_, cx| {
            let state = panel.read(cx).tree_scroll.0.borrow();
            let viewport = state.base_handle.bounds();
            let height = state.last_item_size.unwrap().contents.height / (paths.len() + 1) as f32;
            Bounds::new(
                point(
                    viewport.left(),
                    viewport.top() + state.base_handle.offset().y + height * index as f32,
                ),
                size(viewport.size.width, height),
            )
        })
    };
    let show_tree = |visual: &mut VisualTestContext, show| {
        visual.update(|_, cx| {
            panel.update(cx, |panel, cx| {
                panel.layout.show_tree = show;
                cx.notify();
            });
        });
        draw(visual);
    };
    let target = "folder/28.txt";
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.layout.show_history = false;
            panel.layout.split = false;
            panel.load_review(Selection::Worktree(Mode::All), false, window, cx);
            cx.notify();
        });
    });
    draw(visual);
    assert_eq!(tree(visual).offset().y, px(0.));
    let follow = |visual: &mut VisualTestContext, path| {
        visual.update(|_, cx| {
            panel.read(cx).diff.clone().update(cx, |diff, cx| {
                diff.scroll_to_file(path, cx);
            });
        });
        crate::workspace::finish_scroll_navigation(visual);
        assert_eq!(active(visual).as_deref(), Some(path));
    };
    let assert_context = |visual: &mut VisualTestContext, index| {
        let viewport = tree(visual).bounds();
        let target_row = row(visual, index);
        let context = target_row.size.height * 2. - px(1.);
        assert!(
            target_row.top() - viewport.top() >= context
                && viewport.bottom() - target_row.bottom() >= context,
            "row {index} at {target_row:?} needs two rows of context in {viewport:?}"
        );
    };
    follow(visual, target);
    assert!(tree(visual).offset().y < px(0.));
    assert_context(visual, 29);
    let lower_offset = tree(visual).offset().y;
    follow(visual, "folder/12.txt");
    assert!(tree(visual).offset().y > lower_offset);
    assert_context(visual, 13);
    follow(visual, target);

    let scroll_tree_to_top = |visual: &mut VisualTestContext| {
        let position = tree(visual).bounds().center();
        visual.simulate_event(ScrollEvent {
            position,
            delta: ScrollDelta::Pixels(point(px(0.), px(1600.))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Pointer,
        });
        draw(visual);
        assert_eq!(tree(visual).offset().y, px(0.));
        assert_eq!(active(visual).as_deref(), Some(target));
    };
    scroll_tree_to_top(visual);
    show_tree(visual, false);
    show_tree(visual, true);
    assert!(tree(visual).offset().y < px(0.));
    scroll_tree_to_top(visual);

    let folder = row(visual, 0).center();
    visual.simulate_click(folder, Modifiers::default());
    draw(visual);
    visual.update(|_, cx| {
        let panel = panel.read(cx);
        assert!(
            panel
                .review
                .as_ref()
                .unwrap()
                .directories
                .contains("folder")
        );
        assert_eq!(
            panel
                .tree_followed_row
                .as_ref()
                .map(|(directory, path)| (*directory, path.as_str())),
            Some((true, "folder"))
        );
    });
    assert_eq!(active(visual).as_deref(), Some(target));
    visual.simulate_click(folder, Modifiers::default());
    draw(visual);
    assert!(tree(visual).offset().y < px(0.));

    let set_filter = |visual: &mut VisualTestContext, value| {
        visual.update(|window, cx| {
            panel.read(cx).filter_input.clone().update(cx, |input, cx| {
                input.replace_all(value, window, cx);
            });
        });
        draw(visual);
    };
    set_filter(visual, "outside");
    assert_eq!(active(visual).as_deref(), Some(target));
    assert_eq!(tree(visual).offset().y, px(0.));
    visual.update(|_, cx| assert!(panel.read(cx).tree_followed_row.is_none()));
    set_filter(visual, "");
    assert!(tree(visual).offset().y < px(0.));

    scroll_tree_to_top(visual);
    let first_file = row(visual, 1).center();
    visual.simulate_click(first_file, Modifiers::default());
    draw(visual);
    assert_eq!(active(visual).as_deref(), Some("folder/00.txt"));
    visual.update(|_, cx| {
        assert_eq!(
            panel
                .read(cx)
                .diff
                .read(cx)
                .top_file()
                .map(SharedString::as_str),
            Some("folder/00.txt")
        );
    });

    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| workspace.toggle_vim_mode(window, cx));
        panel.update(cx, |panel, cx| panel.focus_vim_file_tree(window, cx));
    });
    draw(visual);
    let keyboard_path =
        |visual: &mut VisualTestContext| visual.update(|_, cx| panel.read(cx).vim.path.clone());
    visual.simulate_keystrokes(&["j"; 27].join(" "));
    draw(visual);
    assert_eq!(keyboard_path(visual).as_deref(), Some("folder/27.txt"));
    assert_context(visual, 28);
    visual.simulate_keystrokes(&["k"; 15].join(" "));
    draw(visual);
    assert_eq!(keyboard_path(visual).as_deref(), Some("folder/12.txt"));
    assert_context(visual, 13);

    visual.simulate_keystrokes("-");
    draw(visual);
    assert_eq!(keyboard_path(visual).as_deref(), Some("folder"));
    assert_eq!(active(visual).as_deref(), Some("folder/12.txt"));
    let folder = visual.debug_bounds("git-tree-row:folder:folder").unwrap();
    visual.update(|window, cx| {
        let sample = folder
            .center()
            .map(|value| value.scale(window.scale_factor()));
        let accent = Palette::for_mode(cx.theme().mode).accent.opacity(0.13);
        assert!(window.painted_quads().iter().any(|quad| {
            quad.bounds.contains(&sample)
                && quad.content_mask.bounds.contains(&sample)
                && quad.background.as_solid() == Some(accent)
        }));
    });
    visual.simulate_keystrokes("l");
    draw(visual);
    assert_eq!(keyboard_path(visual).as_deref(), Some("folder/00.txt"));
    visual.simulate_keystrokes("h");
    draw(visual);
    assert_eq!(keyboard_path(visual).as_deref(), Some("folder"));
    assert_eq!(active(visual).as_deref(), Some("folder/00.txt"));
    visual.read(|cx| {
        assert!(
            panel
                .read(cx)
                .review
                .as_ref()
                .unwrap()
                .directories
                .contains("folder")
        )
    });
    assert!(
        visual
            .debug_bounds("git-tree-row:file:folder/00.txt")
            .is_none()
    );
    visual.simulate_keystrokes("h -");
    draw(visual);
    assert_eq!(keyboard_path(visual).as_deref(), Some("folder"));
    visual.simulate_keystrokes("l");
    draw(visual);
    assert_eq!(keyboard_path(visual).as_deref(), Some("folder"));
    assert!(
        visual
            .debug_bounds("git-tree-row:file:folder/00.txt")
            .is_some()
    );
    visual.update(|window, cx| assert!(panel.read(cx).vim.focus.is_focused(window)));

    visual.simulate_keystrokes("shift-g");
    draw(visual);
    assert_eq!(keyboard_path(visual).as_deref(), Some("outside.txt"));
    let scroll = tree(visual);
    assert_eq!(scroll.offset().y, -scroll.max_offset().y);
    visual.simulate_keystrokes(&["ctrl-u"; 8].join(" "));
    draw(visual);
    assert_eq!(keyboard_path(visual).as_deref(), Some("folder"));
    assert_eq!(tree(visual).offset().y, px(0.));
}

// The staging slot extends past the indicator. Hover and clicks stay in
// the staging control while the rest of the row keeps its own behavior.
#[::core::prelude::v1::test]
fn stage_slot_covers_the_cell_and_hands_clicks_to_staging() {
    use crate::config::ConfigFile;

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("folder")).unwrap();
    fs::write(root.join("folder/visible.txt"), "original\n").unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "user.name", "Reviewer"]);
    git(&root, &["config", "user.email", "reviewer@example.invalid"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "initial"]);
    fs::write(root.join("folder/visible.txt"), "changed\n").unwrap();

    let store = Arc::new(Store::new(fixture.path().join("state")).unwrap());
    let platform = gpui_platform::current_platform(true);
    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        platform.text_system(),
    );
    cx.update(gpui_component::init);
    let (workspace, visual) = cx.add_window_view(|window, cx| {
        Workspace::with_config(
            store,
            ConfigFile::load(None),
            WorkspaceView::Git,
            window,
            cx,
        )
    });
    visual.simulate_resize(size(px(1280.), px(850.)));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_repository(
                Location {
                    root: root.clone(),
                    file: None,
                },
                window,
                cx,
            );
        });
    });
    visual.run_until_parked();
    let panel = visual.update(|_, cx| workspace.read(cx).git.clone().unwrap());
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.load_review(Selection::Worktree(Mode::All), false, window, cx);
            panel.layout.show_history = false;
            cx.notify();
        });
    });
    visual.update(|_, cx| crate::workspace::apply_theme(gpui_component::ThemeMode::Dark, cx));
    for _ in 0..3 {
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
    }

    let slot = visual
        .debug_bounds("git-tree-stage:folder/visible.txt")
        .unwrap();
    let row = visual
        .debug_bounds("git-tree-row:file:folder/visible.txt")
        .unwrap();
    assert!(
        slot.size.width >= px(24.) && slot.size.height >= px(24.),
        "The staging slot should be at least 24×24: {slot:?}"
    );

    let colors = Palette::for_mode(gpui_component::ThemeMode::Dark);
    let target = gpui::point(slot.left() + px(2.), slot.center().y);
    let indicator = visual.update(|window, cx| {
        let scale = window.scale_factor();
        let expected = crate::workspace::file_name_font_size(cx);
        let indicator = window
            .painted_quads()
            .into_iter()
            .find(|quad| {
                slot.scale(scale).contains(&quad.bounds.center())
                    && (quad.bounds.size.width.as_f32() / scale - expected).abs() <= 1.
                    && color_bytes(quad.border_color) == color_bytes(colors.control)
            })
            .expect("the checkbox is the same size as its filename and uses the control color");
        let inset = slot.right().as_f32() - indicator.bounds.right().as_f32() / scale;
        assert!(
            (inset - 6.).abs() <= 0.5,
            "staging indicator right inset: {inset}"
        );
        let row_inset = row.right().as_f32() - indicator.bounds.right().as_f32() / scale;
        assert!(
            (row_inset - 16.).abs() <= 0.5,
            "the checkbox must share the historical count's right edge: {row_inset}"
        );
        indicator
    });
    visual.simulate_mouse_move(target, None, gpui::Modifiers::default());
    visual.update(|window, cx| {
        window.simulate_next_frame(cx);
        window.draw(cx).clear(cx);
        let quads = window.painted_quads();
        let scale = window.scale_factor();
        let slot_quads: Vec<_> = quads
            .iter()
            .filter(|quad| slot.scale(scale).contains(&quad.bounds.center()))
            .map(|quad| (quad.bounds, quad.border_color, quad.background))
            .collect();
        assert!(
            quads.iter().any(|quad| {
                quad.bounds == indicator.bounds
                    && quad.border_color != indicator.border_color
                    && quad.background.is_transparent()
            }),
            "hover changes the indicator border from {indicator:?} at {target:?}: {slot_quads:?}"
        );
        assert!(
            quads.iter().any(|quad| {
                quad.bounds == indicator.bounds.dilate(px(2.).scale(scale))
                    && color_bytes(quad.border_color) == color_bytes(colors.accent.opacity(0.72))
                    && quad.background.is_transparent()
            }),
            "hover draws a thin outer outline around the indicator: {slot_quads:?}"
        );
        assert!(
            !quads.iter().any(|quad| {
                quad.bounds.contains(&target.scale(scale))
                    && quad.background == Background::from(colors.hover)
            }),
            "the staging hit area does not highlight the row or paint a background block"
        );
    });

    visual.simulate_click(target, gpui::Modifiers::default());
    visual.run_until_parked();
    visual.update(|_, cx| {
        let panel = panel.read(cx);
        let review = panel.review.as_ref().unwrap();
        assert!(
            review.active.is_none(),
            "Clicking the staging slot should leave the file closed: {:?}",
            review.active
        );
        let statuses = review.detail.status.as_ref().unwrap();
        let status = &statuses["folder/visible.txt"];
        assert!(
            status.staged,
            "Clicking the empty area of the slot should stage the file"
        );
        assert!(!status.unstaged, "{status:?}");
    });
}

#[::core::prelude::v1::test]
fn restores_worktree_session_across_windows() {
    use crate::{config::ConfigFile, repository::Repository};
    use gpui_component::input::{Position, RopeExt as _};

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("repo");
    let other = fixture.path().join("other");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "user.name", "Reviewer"]);
    git(&root, &["config", "user.email", "reviewer@example.invalid"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    let source = PathBuf::from("code.txt");
    let document = PathBuf::from("guide.md");
    fs::write(root.join(&source), "line with text\n".repeat(160)).unwrap();
    fs::write(
        root.join(&document),
        "# Guide\n\n".to_owned() + &"A paragraph.\n\n".repeat(100),
    )
    .unwrap();
    fs::write(root.join("README.md"), "# Default document\n").unwrap();
    git(&root, &["add", "."]);
    for index in 0..76 {
        git(
            &root,
            &["commit", "--allow-empty", "-qm", &format!("Commit {index}")],
        );
    }
    git(
        &root,
        &["worktree", "add", "-qb", "other", other.to_str().unwrap()],
    );
    let repo = Repository::open(&root).unwrap();
    let other_repo = Repository::open(&other).unwrap();
    fs::write(root.join("pending.txt"), "Uncommitted change\n").unwrap();
    let store = Arc::new(Store::new(fixture.path().join("state")).unwrap());
    let platform = gpui_platform::current_platform(true);
    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        platform.text_system(),
    );
    cx.update(gpui_component::init);

    let (workspace, visual) = cx.add_window_view(|window, cx| {
        Workspace::with_startup_view(store.clone(), ConfigFile::load(None), None, window, cx)
    });
    visual.simulate_resize(size(px(1280.), px(850.)));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_repository(
                Location {
                    root: root.clone(),
                    file: Some(source.clone()),
                },
                window,
                cx,
            );
        })
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        let editor = workspace.read(cx).files[&source].editor.clone();
        editor.update(cx, |editor, cx| {
            let offset = editor.text().position_to_offset(&Position::new(50, 2));
            editor.set_selected_range(offset..offset + 4, cx);
            editor.set_scroll_offset(point(px(0.), px(-920.)), cx);
        });
        window.draw(cx).clear(cx);
    });
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.switch_view(WorkspaceView::Docs, window, cx);
            workspace.open_doc(document.clone(), None, window, cx);
        })
    });
    for _ in 0..4 {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    visual.update(|_, cx| {
        workspace.update(cx, |workspace, cx| {
            let doc = workspace.doc.as_ref().unwrap();
            let mut position = doc.read(cx).session_position(cx).unwrap();
            position.block = 60;
            position.source_offset = None;
            position.inset = 7.;
            position.line = None;
            doc.update(cx, |doc, cx| {
                doc.restore_position(Some(position));
                cx.notify();
            });
            cx.notify();
        })
    });
    for _ in 0..3 {
        visual.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.simulate_next_frame(cx);
        });
        visual.run_until_parked();
    }
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.switch_view(WorkspaceView::Git, window, cx);
        })
    });
    visual.run_until_parked();
    let panel = visual.update(|window, cx| {
        let panel = workspace.read(cx).git.clone().unwrap();
        assert_eq!(
            panel.read(cx).selection,
            Some(Selection::Worktree(Mode::All))
        );
        panel.update(cx, |panel, cx| panel.load_commits(true, window, cx));
        panel
    });
    visual.run_until_parked();
    let selection = visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        panel.update(cx, |panel, cx| {
            panel.set_files_collapsed(true, cx);
            assert!(panel.diff.read(cx).is_file_collapsed("pending.txt"));
            let selection = Selection::Commit(panel.commits[66].oid.to_string(), None);
            panel.load_review(selection.clone(), false, window, cx);
            panel.history_scroll.scroll_to(ListOffset {
                item_ix: 64,
                offset_in_item: px(6.),
            });
            selection
        })
    });
    visual.run_until_parked();
    let executor = visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        cx.background_executor().clone()
    });
    executor.advance_clock(Duration::from_millis(750));
    visual.run_until_parked();
    assert_eq!(store.session(&repo).unwrap().view, Some(WorkspaceView::Git));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_repository(
                Location {
                    root: other.clone(),
                    file: None,
                },
                window,
                cx,
            );
        });
    });
    visual.run_until_parked();
    let saved = store.session(&repo).unwrap();
    assert_eq!(saved.view, Some(WorkspaceView::Git));
    assert_eq!(saved.tabs.active(), Some(source.as_path()));
    assert_eq!(saved.files[&source].selection_start, (50, 2));
    assert!(saved.files[&source].top.0 > 20);
    assert_eq!(saved.document.as_ref(), Some(&document));
    assert_eq!(saved.documents[&document].block, 60);
    let git_state = saved.git.unwrap();
    assert_eq!(git_state.selection.as_ref(), Some(&selection));
    assert!(git_state.worktree_collapsed_files.contains("pending.txt"));
    let history = git_state.history.unwrap();
    assert!(history.oid.is_some());
    assert_eq!(store.session(&other_repo).unwrap().tabs, Default::default());

    let (restored, visual) = cx.add_window_view(|window, cx| {
        Workspace::with_startup_view(store.clone(), ConfigFile::load(None), None, window, cx)
    });
    visual.simulate_resize(size(px(1280.), px(850.)));
    visual.update(|window, cx| {
        restored.update(cx, |workspace, cx| {
            workspace.open_repository(Location { root, file: None }, window, cx);
        })
    });
    for _ in 0..3 {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    visual.update(|window, cx| {
        restored.update(cx, |workspace, cx| {
            assert_eq!(workspace.view, WorkspaceView::Git);
            let panel = workspace.git.as_ref().unwrap().read(cx);
            assert_eq!(panel.selection, Some(selection));
            assert_eq!(panel.session(cx).unwrap().history, Some(history));
            let panel = workspace.git.as_ref().unwrap().clone();
            panel.update(cx, |panel, cx| {
                panel.load_review(Selection::Worktree(Mode::All), false, window, cx);
            });
        })
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        restored.update(cx, |workspace, cx| {
            let panel = workspace.git.as_ref().unwrap().read(cx);
            assert!(panel.diff.read(cx).is_file_collapsed("pending.txt"));
            workspace.switch_view(WorkspaceView::Editor, window, cx);
        })
    });
    for _ in 0..3 {
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.simulate_next_frame(cx);
        });
    }
    visual.update(|window, cx| {
        restored.update(cx, |workspace, cx| {
            let file = &workspace.files[&source];
            assert!(file.restore_position.is_none());
            let editor = file.editor.read(cx);
            let (top, inset) = editor.viewport_anchor().unwrap();
            assert_eq!((top.line, top.character), saved.files[&source].top);
            assert_eq!(f32::from(inset), saved.files[&source].inset);
            let selection = editor.selected_range();
            let start = editor.text().offset_to_position(selection.start);
            let end = editor.text().offset_to_position(selection.end);
            assert_eq!(
                (start.line, start.character),
                saved.files[&source].selection_start
            );
            assert_eq!(
                (end.line, end.character),
                saved.files[&source].selection_end
            );
            workspace.switch_view(WorkspaceView::Docs, window, cx);
        })
    });
    for _ in 0..4 {
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.simulate_next_frame(cx);
        });
    }
    visual.update(|_, cx| {
        let doc = restored.read(cx).doc.as_ref().unwrap().read(cx);
        assert_eq!(doc.path, document);
        assert_eq!(
            doc.session_position(cx).unwrap(),
            saved.documents[&document]
        );
    });
}

#[::core::prelude::v1::test]
fn reviewing_a_worktree_loads_patches_and_updates_the_index() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("repo");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    let store = Arc::new(Store::new(fixture.path().join("state")).unwrap());
    fs::write(root.join("review.txt"), "searchable change\n").unwrap();
    let platform = gpui_platform::current_platform(true);
    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        platform.text_system(),
    );
    cx.update(gpui_component::init);
    let (workspace, visual) = cx.add_window_view(|window, cx| {
        Workspace::with_config(
            store,
            crate::config::ConfigFile::load(None),
            WorkspaceView::Git,
            window,
            cx,
        )
    });
    visual.simulate_resize(size(px(1280.), px(850.)));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_repository(
                Location {
                    root: root.clone(),
                    file: None,
                },
                window,
                cx,
            );
        });
    });
    visual.run_until_parked();
    let panel = visual.update(|_, cx| workspace.read(cx).git.clone().unwrap());
    for _ in 0..4 {
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
    }
    let toolbar = visual.debug_bounds("git-toolbar").unwrap();
    assert_eq!(toolbar.size.height, crate::workspace::FILE_TOOLBAR_HEIGHT);
    for selector in ["git-history-toolbar", "git-tree-toolbar"] {
        let bounds = visual.debug_bounds(selector).unwrap();
        assert_eq!(bounds.top(), toolbar.top());
        assert_eq!(bounds.bottom(), toolbar.bottom());
    }
    let disclosure = visual.debug_bounds("git-editor-disclosure").unwrap();
    assert_eq!(disclosure.size, size(px(20.), px(20.)));
    visual.simulate_click(disclosure.center(), Modifiers::default());
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.update(|_, cx| {
        assert!(panel.read(cx).diff.read(cx).is_file_collapsed("review.txt"));
    });
    let disclosure = visual.debug_bounds("git-editor-disclosure").unwrap();
    visual.simulate_click(disclosure.center(), Modifiers::default());
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.update(|_, cx| {
        assert!(!panel.read(cx).diff.read(cx).is_file_collapsed("review.txt"));
    });
    visual.update(|_, cx| {
        let panel = panel.read(cx);
        let review = panel.review.as_ref().unwrap();
        assert_eq!(review.detail.files[0].path, "review.txt");
        assert!(matches!(review.patches[0], PatchState::Ready));
        assert_eq!(review.counts[&0], (1, 0));
    });

    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.find(window, cx);
            panel
                .editor
                .focused_column(window, cx)
                .update(cx, |editor, cx| {
                    editor.set_search_query("searchable", true, cx);
                    assert!(editor.next_search_match(cx).is_some());
                    editor.close_search(cx);
                });
            panel.set_files_collapsed(true, cx);
            panel.stage_files(vec!["review.txt".into()], true, window, cx);
        });
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            assert!(panel.stage_error.is_none(), "{:?}", panel.stage_error);
            let review = panel.review.as_ref().unwrap();
            assert!(review.detail.status.as_ref().unwrap()["review.txt"].staged);
            panel.load_review(Selection::Worktree(Mode::Staged), false, window, cx);
        });
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            assert_eq!(panel.review.as_ref().unwrap().detail.files[0].code, 'A');
            assert!(panel.diff.read(cx).is_file_collapsed("review.txt"));
            panel.stage_files(vec!["review.txt".into()], false, window, cx);
        });
    });
    visual.run_until_parked();
    visual.update(|_, cx| {
        let panel = panel.read(cx);
        assert!(panel.stage_error.is_none(), "{:?}", panel.stage_error);
        assert!(panel.review.as_ref().unwrap().detail.files.is_empty());
    });
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.load_review(Selection::Worktree(Mode::Unstaged), false, window, cx);
        });
    });
    visual.run_until_parked();
    visual.update(|_, cx| {
        assert!(panel.read(cx).diff.read(cx).is_file_collapsed("review.txt"));
    });
    assert_eq!(
        fs::read_to_string(root.join("review.txt")).unwrap(),
        "searchable change\n"
    );
}
#[::core::prelude::v1::test]
fn git_tree_checkbox_stages_all_descendants_even_when_filtered() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("folder/nested")).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "user.name", "Reviewer"]);
    git(&root, &["config", "user.email", "reviewer@example.invalid"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    let visible_path = "folder/visible.txt";
    let hidden_path = "folder/nested/hidden.txt";
    fs::write(root.join(visible_path), "original\n").unwrap();
    fs::write(root.join(hidden_path), "original\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "initial"]);
    fs::write(root.join(visible_path), "staged\n").unwrap();
    git(&root, &["add", visible_path]);
    fs::write(root.join(visible_path), "fully staged after click\n").unwrap();
    fs::write(root.join(hidden_path), "hidden change\n").unwrap();
    let store = Arc::new(Store::new(fixture.path().join("state")).unwrap());
    let platform = gpui_platform::current_platform(true);
    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        platform.text_system(),
    );
    cx.update(gpui_component::init);
    let (workspace, visual) = cx.add_window_view(|window, cx| {
        Workspace::with_config(
            store,
            crate::config::ConfigFile::load(None),
            WorkspaceView::Git,
            window,
            cx,
        )
    });
    visual.simulate_resize(size(px(1280.), px(850.)));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_repository(
                Location {
                    root: root.clone(),
                    file: None,
                },
                window,
                cx,
            );
        });
    });
    visual.run_until_parked();
    let panel = visual.update(|_, cx| workspace.read(cx).git.clone().unwrap());
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.load_review(Selection::Worktree(Mode::All), false, window, cx);
            panel.layout.show_history = false;
            panel.filter = "visible".into();
            cx.notify();
        });
    });
    visual.run_until_parked();
    for expected_staged in [true, false] {
        for _ in 0..3 {
            visual.update(|window, cx| window.draw(cx).clear(cx));
            visual.run_until_parked();
        }
        let folder = visual.debug_bounds("git-tree-stage:folder").unwrap();
        let file = visual
            .debug_bounds("git-tree-stage:folder/visible.txt")
            .unwrap();
        assert_eq!(folder.right(), file.right());
        let checkbox = point(folder.right() - px(7.), folder.center().y);
        visual.simulate_mouse_move(checkbox, None, Modifiers::default());
        visual.simulate_click(checkbox, Modifiers::default());
        visual.run_until_parked();
        visual.update(|_, cx| {
            let panel = panel.read(cx);
            let review = panel.review.as_ref().unwrap();
            assert!(panel.stage_error.is_none(), "{:?}", panel.stage_error);
            assert!(!review.directories.contains("folder"));
            let statuses = review.detail.status.as_ref().unwrap();
            for path in [visible_path, hidden_path] {
                assert_eq!(statuses[path].staged, expected_staged, "{path}");
                assert_ne!(statuses[path].unstaged, expected_staged, "{path}");
            }
        });
    }
}

#[::core::prelude::v1::test]
fn vim_diff_uses_modal_carets_and_edits_only_live_source() {
    use gpui_component::{Root, input::RopeExt as _};

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("repo");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "user.name", "Reviewer"]);
    git(&root, &["config", "user.email", "reviewer@example.invalid"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    let path = PathBuf::from("review.txt");
    let original = "old alpha beta\n".repeat(85);
    let modified = "new alpha beta\n".repeat(85);
    fs::write(root.join(&path), &original).unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "initial"]);
    fs::write(root.join(&path), &modified).unwrap();
    let config_path = fixture.path().join("config.toml");
    fs::write(
        &config_path,
        "[keyboard]\nvim_mode = true\n[lsp]\nenabled = false\n",
    )
    .unwrap();
    let store = Arc::new(Store::new(fixture.path().join("state")).unwrap());
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    app.update(gpui_component::init);
    let mut workspace = None;
    let (_, visual) = app.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            Workspace::with_config(
                store,
                crate::config::ConfigFile::load(Some(config_path)),
                WorkspaceView::Git,
                window,
                cx,
            )
        });
        workspace = Some(view.clone());
        Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();
    visual.simulate_resize(size(px(1280.), px(560.)));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_repository(Location { root, file: None }, window, cx);
        });
        cx.set_smooth_scrolling(true);
        cx.set_reduce_motion(false);
    });
    let draw = |visual: &mut VisualTestContext| {
        for _ in 0..3 {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
    };
    draw(visual);
    let panel = visual.update(|window, cx| {
        let panel = workspace.read(cx).git.clone().unwrap();
        panel.update(cx, |panel, cx| {
            panel.layout.show_history = false;
            panel.layout.show_tree = false;
            panel.layout.split = true;
            panel.load_review(Selection::Worktree(Mode::All), false, window, cx);
        });
        panel
    });
    draw(visual);

    visual.update(|window, cx| {
        let panel = panel.read(cx);
        assert_eq!(panel.diff.read(cx).mode(), DiffMode::Split);
        assert!(
            panel
                .editor
                .modified_state()
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        );
    });
    let (history_focus, original_focus, modified_focus, tree_focus) = visual.update(|_, cx| {
        let panel = panel.read(cx);
        (
            panel.history_focus.clone(),
            panel.editor.original_state().read(cx).focus_handle(cx),
            panel.editor.modified_state().read(cx).focus_handle(cx),
            panel.vim.focus.clone(),
        )
    });
    let move_focus = |visual: &mut VisualTestContext, key, target: &FocusHandle| {
        visual.simulate_keystrokes(key);
        draw(visual);
        visual.update(|window, _| assert!(target.is_focused(window), "{key}"));
    };
    for (key, target) in [
        ("ctrl-h", &original_focus),
        ("ctrl-h", &history_focus),
        ("ctrl-l", &original_focus),
        ("ctrl-l", &modified_focus),
        ("ctrl-l", &tree_focus),
        ("ctrl-h", &modified_focus),
    ] {
        move_focus(visual, key, target);
    }
    let widths = |visual: &VisualTestContext| {
        visual.read(|cx| {
            let panel = panel.read(cx);
            (panel.layout.history_width, panel.layout.tree_width)
        })
    };
    let (history, tree) = widths(visual);
    move_focus(visual, "ctrl-left ctrl-right", &modified_focus);
    assert_eq!(widths(visual), (history - px(10.), tree - px(10.)));
    move_focus(visual, "ctrl-l ctrl-left", &tree_focus);
    assert_eq!(widths(visual), (history - px(10.), tree));
    move_focus(visual, "ctrl-h", &modified_focus);
    visual.simulate_resize(size(px(820.), px(560.)));
    draw(visual);
    visual.update(|_, cx| {
        let panel = panel.read(cx);
        assert!(panel.layout.split);
        assert_eq!(panel.diff.read(cx).mode(), DiffMode::Unified);
    });
    for (key, target) in [
        ("ctrl-h", &history_focus),
        ("ctrl-l", &modified_focus),
        ("ctrl-l", &tree_focus),
        ("ctrl-h", &modified_focus),
    ] {
        move_focus(visual, key, target);
    }
    visual.simulate_resize(size(px(1280.), px(560.)));
    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.layout.show_history = false;
            panel.layout.show_tree = false;
            cx.notify();
        });
    });
    draw(visual);
    let place = |visual: &mut VisualTestContext, side, word: &str| {
        visual.update(|window, cx| {
            let panel = panel.read(cx);
            let editor = match side {
                DiffSide::Original => panel.editor.original_state(),
                DiffSide::Modified => panel.editor.modified_state(),
            }
            .clone();
            let start = editor.read(cx).text().to_string().find(word).unwrap();
            editor.update(cx, |editor, cx| {
                editor.set_selected_range(start..start, cx);
                editor.focus(window, cx);
            });
            (editor, start)
        })
    };
    let (left, start) = place(visual, DiffSide::Original, "old alpha beta");
    draw(visual);
    let before = visual.update(|_, cx| left.read(cx).text().clone());
    visual.simulate_keystrokes("w v e");
    draw(visual);
    assert!(visual.debug_bounds("workspace-status").is_none());
    assert!(visual.debug_bounds("status-vim-toggle").is_none());
    visual.update(|_, cx| {
        let editor = left.read(cx);
        assert_eq!(editor.cursor(), start + 8);
        assert_eq!(
            editor.text().slice(editor.selected_range()).to_string(),
            "alpha"
        );
    });
    visual.simulate_keystrokes("d");
    visual.update(|_, cx| {
        assert_eq!(left.read(cx).text(), &before);
        assert_eq!(left.read(cx).selected_range(), start + 4..start + 9);
    });
    visual.simulate_keystrokes("y i");
    draw(visual);
    visual.update(|_, cx| {
        assert_eq!(left.read(cx).text(), &before);
        assert_eq!(
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some("alpha")
        );
    });
    visual.simulate_keystrokes("ctrl-d");
    visual.update(|_, cx| {
        assert!(left.read(cx).cursor() > start + 9);
        assert!(left.read(cx).is_scroll_navigating());
    });
    visual.simulate_keystrokes("g g");
    assert_eq!(visual.update(|_, cx| left.read(cx).cursor()), 0);
    visual.simulate_keystrokes("] c");
    draw(visual);
    assert_eq!(visual.update(|_, cx| left.read(cx).cursor()), start);
    let matches = str::matches(&before.to_string(), "alpha").count();
    visual.simulate_keystrokes("/");
    draw(visual);
    visual.simulate_input("alpha");
    visual.simulate_keystrokes("enter");
    draw(visual);
    visual.update(|window, cx| {
        let editor = left.read(cx);
        assert!(editor.focus_handle(cx).is_focused(window));
        assert!(editor.search_session().open);
        assert_eq!(
            editor.search_session().matcher.label(),
            format!("1/{matches}")
        );
        assert_eq!(editor.cursor(), start + 4);
    });
    visual.simulate_keystrokes("n");
    visual.update(|_, cx| {
        let editor = left.read(cx);
        assert_eq!(
            editor.search_session().matcher.label(),
            format!("2/{matches}")
        );
        assert_eq!(editor.cursor(), start + 4 + "old alpha beta\n".len());
    });
    visual.simulate_keystrokes("escape");
    draw(visual);
    visual.update(|_, cx| assert!(!left.read(cx).search_session().open));

    let (right, start) = place(visual, DiffSide::Modified, "new alpha beta");
    draw(visual);
    visual.simulate_keystrokes("w v e");
    draw(visual);
    visual.update(|_, cx| {
        assert_eq!(right.read(cx).cursor(), start + 8);
        assert_eq!(right.read(cx).selected_range(), start + 4..start + 9);
    });
    visual.simulate_keystrokes("c");
    draw(visual);
    visual.update(|window, cx| {
        assert!(!panel.read(cx).vim_diff_command_mode(window, cx));
    });
    visual.simulate_input("omega");
    visual.simulate_keystrokes("escape");
    draw(visual);
    assert!(visual.debug_bounds("workspace-status").is_none());
    visual.update(|window, cx| {
        assert!(panel.read(cx).vim_diff_command_mode(window, cx));
    });
    visual.update(|_, cx| {
        let editor = right.read(cx);
        let first = editor.text().offset_to_point(start).row;
        assert_eq!(
            editor.text().slice_line(first).to_string(),
            "new omega beta"
        );
        assert_eq!(editor.cursor(), start + 8);
        let file = &workspace.read(cx).files[&path];
        assert_eq!(
            file.editor.read(cx).value(),
            modified.replacen("alpha", "omega", 1)
        );
        assert_eq!(left.read(cx).text(), &before);
    });
    visual.simulate_keystrokes("u");
    draw(visual);
    visual.update(|_, cx| {
        let file = &workspace.read(cx).files[&path];
        assert_eq!(file.editor.read(cx).value(), modified);
    });

    // Diff editor Insert mode: Ctrl+e dismisses completion staying in Insert;
    // Escape / Ctrl+[ closes completion + hover and returns to command mode in one press.
    visual.simulate_keystrokes("i");
    draw(visual);
    visual.update(|window, cx| {
        assert!(!panel.read(cx).vim_diff_command_mode(window, cx));
        right.update(cx, |editor, cx| {
            editor.present_hover(
                0..3,
                lsp_types::Hover {
                    contents: lsp_types::HoverContents::Scalar(lsp_types::MarkedString::String(
                        "Diff hover".into(),
                    )),
                    range: None,
                },
                cx,
            );
            editor.present_completion_items(
                0,
                "",
                vec![lsp_types::CompletionItem::new_simple(
                    "new".into(),
                    "Word".into(),
                )],
                cx,
            );
        });
    });
    draw(visual);
    visual.simulate_keystrokes("ctrl-e");
    draw(visual);
    visual.update(|window, cx| {
        assert!(!panel.read(cx).vim_diff_command_mode(window, cx));
        assert!(!right.read(cx).completion_menu_state().open);
        assert!(right.read(cx).has_language_hover());
        right.update(cx, |editor, cx| {
            editor.present_completion_items(
                0,
                "",
                vec![lsp_types::CompletionItem::new_simple(
                    "new".into(),
                    "Word".into(),
                )],
                cx,
            );
        });
    });
    draw(visual);
    visual.simulate_keystrokes("escape");
    draw(visual);
    visual.update(|window, cx| {
        assert!(panel.read(cx).vim_diff_command_mode(window, cx));
        assert!(!right.read(cx).completion_menu_state().open);
        assert!(!right.read(cx).has_language_hover());
    });
    visual.simulate_keystrokes("i");
    draw(visual);
    visual.update(|_, cx| {
        right.update(cx, |editor, cx| {
            editor.present_completion_items(
                0,
                "",
                vec![lsp_types::CompletionItem::new_simple(
                    "new".into(),
                    "Word".into(),
                )],
                cx,
            );
        });
    });
    draw(visual);
    visual.simulate_keystrokes("ctrl-[");
    draw(visual);
    visual.update(|window, cx| {
        assert!(panel.read(cx).vim_diff_command_mode(window, cx));
        assert!(!right.read(cx).completion_menu_state().open);
    });

    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            let commit = panel.commits.first().unwrap().oid.to_string();
            panel.layout.split = false;
            panel.load_review(Selection::Commit(commit, None), false, window, cx);
        });
    });
    draw(visual);
    visual.update(|_, cx| assert_eq!(panel.read(cx).diff.read(cx).mode(), DiffMode::Unified));
    let (history, start) = place(visual, DiffSide::Modified, "old alpha beta");
    draw(visual);
    let before = visual.update(|_, cx| history.read(cx).text().clone());
    visual.simulate_keystrokes("w v e c");
    draw(visual);
    assert!(visual.debug_bounds("workspace-status").is_none());
    visual.update(|_, cx| {
        let editor = history.read(cx);
        assert_eq!(editor.cursor(), start + 8);
        assert_eq!(editor.selected_range(), start + 4..start + 9);
        assert_eq!(editor.text(), &before);
        assert_eq!(
            workspace.read(cx).files[&path].editor.read(cx).value(),
            modified
        );
    });
}

#[::core::prelude::v1::test]
fn diff_hunk_toolbar_stages_and_unstages_in_both_layouts() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("repo");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "user.name", "Reviewer"]);
    git(&root, &["config", "user.email", "reviewer@example.invalid"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    let path = "review.txt";
    fs::write(root.join(path), "before\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "initial"]);
    let changed = format!("{}\n", "long added line ".repeat(150));
    fs::write(root.join(path), &changed).unwrap();
    let store = Arc::new(Store::new(fixture.path().join("state")).unwrap());
    let config_path = fixture.path().join("config.toml");
    fs::write(&config_path, "[editor]\nfont_size = 20\n").unwrap();
    let platform = gpui_platform::current_platform(true);
    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        platform.text_system(),
    );
    cx.update(gpui_component::init);
    let (workspace, visual) = cx.add_window_view(|window, cx| {
        Workspace::with_config(
            store,
            crate::config::ConfigFile::load(Some(config_path)),
            WorkspaceView::Git,
            window,
            cx,
        )
    });
    visual.simulate_resize(size(px(1280.), px(850.)));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_repository(
                Location {
                    root: root.clone(),
                    file: None,
                },
                window,
                cx,
            );
        });
    });
    visual.run_until_parked();
    let panel = visual.update(|_, cx| workspace.read(cx).git.clone().unwrap());
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.layout.show_history = false;
            panel.layout.wrap = false;
            panel.load_review(Selection::Worktree(Mode::All), false, window, cx);
        });
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.layout.split = false;
            cx.notify();
        });
        window.draw(cx).clear(cx);
    });
    for _ in 0..4 {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    visual.update(|window, cx| {
        let editor = panel.read(cx).editor.focused_column(window, cx).clone();
        assert_eq!(editor.read(cx).line_height(), Some(px(30.)));
        workspace.update(cx, |workspace, cx| {
            let mut config = workspace.config.current().clone();
            config.editor.line_height = 2.2;
            workspace.commit_settings(config, window, cx).unwrap();
        });
        window.draw(cx).clear(cx);
        assert_eq!(editor.read(cx).line_height(), Some(px(44.)));
    });
    let line = DiffLinePosition::new(path, gpui_component::diff::DiffSide::Modified, 1);
    let edit_point = visual.update(|_, cx| {
        let row = panel.read(cx).review_source_bounds(&line, cx).unwrap();
        point(row.left() + px(200.), row.center().y)
    });
    visual.simulate_mouse_move(edit_point, None, Modifiers::default());
    visual.simulate_click(edit_point, Modifiers::default());
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("git-diff-editor").is_some());
    visual.simulate_input("edited before ");
    visual.run_until_parked();
    let source = PathBuf::from(path);
    visual.update(|window, cx| {
        let editor = panel.read(cx).editor.focused_column(window, cx).clone();
        editor.update(cx, |editor, cx| {
            editor.set_search_query("edited", true, cx);
            assert!(editor.next_search_match(cx).is_some());
            editor.set_search_query("before", true, cx);
            let deleted = editor.text().to_string().find("before").unwrap();
            if editor.next_search_match(cx).unwrap().start != deleted {
                assert_eq!(editor.next_search_match(cx).unwrap().start, deleted);
            }
            assert!(!editor.replace_current_search_match("blocked", window, cx));
            editor.close_search(cx);
        });
    });
    visual.update(|_, cx| {
        let file = &workspace.read(cx).files[&source];
        assert!(file.editor.read(cx).text().to_string().contains("edited "));
        assert!(file.is_dirty());
    });
    visual.update(|window, cx| {
        let editor = panel.read(cx).editor.focused_column(window, cx).clone();
        editor.update(cx, |editor, cx| {
            editor.set_search_query("before", true, cx);
            assert_eq!(editor.replace_all_search_matches("after", window, cx), 1);
            assert!(editor.text().to_string().contains("\nbefore\n"));
            assert!(editor.text().to_string().contains("edited after "));
            editor.close_search(cx);
        });
    });
    visual.run_until_parked();
    visual.update(|_, cx| {
        assert!(
            workspace.read(cx).files[&source]
                .committed
                .to_string()
                .contains("edited after ")
        );
    });
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_document_source(source.clone(), window, cx);
        });
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        let file = &workspace.read(cx).files[&source];
        assert_eq!(file.editor.read(cx).line_height(), Some(px(44.)));
        for _ in 0..2 {
            window.dispatch_action(Box::new(gpui_component::input::Undo), cx);
        }
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        assert_eq!(
            workspace.read(cx).files[&source]
                .editor
                .read(cx)
                .text()
                .to_string(),
            changed
        );
        workspace.update(cx, |workspace, cx| {
            workspace.switch_view(WorkspaceView::Git, window, cx)
        });
    });
    visual.run_until_parked();
    for (mode, selector, expected_staged) in [
        (DiffMode::Unified, "git-hunk-action:0", true),
        (DiffMode::Split, "git-hunk-action:1", false),
    ] {
        visual.update(|_, cx| {
            panel.update(cx, |panel, cx| {
                panel.layout.split = mode == DiffMode::Split;
                cx.notify();
            });
        });
        for _ in 0..4 {
            visual.update(|window, cx| window.draw(cx).clear(cx));
            visual.run_until_parked();
        }
        visual.update(|window, cx| {
            let diff = panel.read(cx).diff.clone();
            diff.update(cx, |diff, cx| {
                diff.scroll_to_line(
                    DiffLinePosition::new(path, gpui_component::diff::DiffSide::Modified, 1),
                    cx,
                );
            });
            diff.focus_handle(cx).focus(window, cx);
            window.draw(cx).clear(cx);
        });
        visual.simulate_mouse_move(point(px(2.), px(2.)), None, Modifiers::default());
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(visual.debug_bounds(selector).is_none());
        if mode == DiffMode::Split {
            visual.update(|window, cx| {
                let editor = &panel.read(cx).editor;
                assert_eq!(
                    editor.focused_column(window, cx).read(cx).line_height(),
                    Some(px(44.))
                );
                assert_eq!(
                    editor.original_state().read(cx).line_height(),
                    Some(px(44.))
                );
            });
            let old_position =
                DiffLinePosition::new(path, gpui_component::diff::DiffSide::Original, 1);
            let old = visual.update(|_, cx| {
                panel
                    .read(cx)
                    .review_source_bounds(&old_position, cx)
                    .unwrap()
            });
            let click = point(old.left() + px(58.), old.center().y);
            visual.simulate_mouse_move(click, None, Modifiers::default());
            visual.simulate_click(click, Modifiers::default());
            visual.simulate_keystrokes("home shift-right");
            visual.update(|window, cx| {
                let editor = panel.read(cx).editor.original_state().read(cx);
                assert!(editor.focus_handle(cx).is_focused(window));
                assert!(!editor.selected_range().is_empty());
                assert!(editor.cursor_layout().is_some());
            });
            visual.simulate_input("x");
            visual.update(|_, cx| {
                assert_eq!(
                    workspace.read(cx).files[&source]
                        .editor
                        .read(cx)
                        .text()
                        .to_string(),
                    changed
                );
            });
            for _ in 0..5 {
                visual.update(|window, cx| {
                    panel.update(cx, |panel, cx| {
                        panel.layout.wrap = true;
                        cx.notify();
                    });
                    window.draw(cx).clear(cx);
                });
                visual.run_until_parked();
            }
            let (left, right) = visual.update(|_, cx| {
                let panel = panel.read(cx);
                (
                    panel.review_source_bounds(&old_position, cx).unwrap(),
                    panel.review_source_bounds(&line, cx).unwrap(),
                )
            });
            assert_eq!(left.top(), right.top());
            assert_eq!(left.size.height, right.size.height);
            visual.update(|_, cx| {
                let editor = panel.read(cx).editor.original_state().read(cx);
                assert!(
                    right.size.height > editor.line_height().unwrap(),
                    "the long right line wraps"
                );
            });
            visual.update(|_, cx| {
                panel.update(cx, |panel, cx| {
                    panel.layout.wrap = false;
                    cx.notify();
                });
            });
            for _ in 0..3 {
                visual.update(|window, cx| window.draw(cx).clear(cx));
                visual.run_until_parked();
            }
        }
        let hover = visual.update(|_, cx| {
            let row = panel
                .read(cx)
                .review_source_bounds(
                    &DiffLinePosition::new(path, gpui_component::diff::DiffSide::Modified, 1),
                    cx,
                )
                .unwrap();
            point(row.left() + px(40.), row.center().y)
        });
        visual.simulate_mouse_move(hover, None, Modifiers::default());
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let before_scroll = visual.debug_bounds(selector).unwrap();
        let first_row = visual.update(|_, cx| {
            let position = DiffLinePosition::new(path, gpui_component::diff::DiffSide::Original, 1);
            panel.read(cx).review_source_bounds(&position, cx).unwrap()
        });
        let label = visual.debug_bounds("editor-git-hunk-controls").unwrap();
        assert_eq!(
            label.size.height,
            gpui_component::input::HUNK_TOOLBAR_HEIGHT
        );
        assert!((label.top() - first_row.top()).abs() < px(1.));
        let viewport = visual.debug_bounds("git-diff-editor").unwrap();
        assert!(label.right() < viewport.right() - Scrollbar::width());
        visual.simulate_keystrokes("right right right");
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let after_scroll = visual.debug_bounds(selector).unwrap();
        assert_eq!(before_scroll.right(), after_scroll.right());
        let action = after_scroll.center();
        visual.simulate_mouse_move(action, None, Modifiers::default());
        visual.simulate_click(action, Modifiers::default());
        visual.run_until_parked();
        visual.update(|_, cx| {
            let panel = panel.read(cx);
            let status = &panel
                .review
                .as_ref()
                .unwrap()
                .detail
                .status
                .as_ref()
                .unwrap()[path];
            assert!(panel.stage_error.is_none(), "{:?}", panel.stage_error);
            assert_eq!(status.staged, expected_staged);
            assert_ne!(status.unstaged, expected_staged);
        });
        assert_eq!(fs::read_to_string(root.join(path)).unwrap(), changed);
    }
    assert!(
        !root.join(".git/stroll/edit-operations.json").exists(),
        "staging and unstaging hunks must not create operation history"
    );
    for _ in 0..4 {
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
    }
    let hover = visual.update(|_, cx| {
        let row = panel.read(cx).review_source_bounds(&line, cx).unwrap();
        point(row.right() - px(60.), row.center().y)
    });
    visual.simulate_mouse_move(hover, None, Modifiers::default());
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let restore = visual.debug_bounds("git-hunk-action:2").unwrap();
    visual.simulate_mouse_move(restore.center(), None, Modifiers::default());
    visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        let bounds = restore.scale(window.scale_factor());
        let quads = window.painted_quads();
        let hover = quads
            .iter()
            .find(|quad| {
                quad.bounds == bounds
                    && quad.background.as_solid().is_some_and(|color| color.a > 0.)
            })
            .expect("the restore button paints a hover background");
        assert_eq!(hover.corner_radii.bottom_right.as_f32(), 0.);
    });
    visual.simulate_click(restore.center(), Modifiers::default());
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(fs::read_to_string(root.join(path)).unwrap(), "before\n");
    visual.update(|_, cx| {
        assert_eq!(
            workspace.read(cx).files[&source]
                .editor
                .read(cx)
                .text()
                .to_string(),
            "before\n"
        );
        assert!(!workspace.read(cx).files[&source].is_dirty());
    });
    let (undo, redo) = if cfg!(target_os = "macos") {
        ("cmd-z", "cmd-shift-z")
    } else {
        ("ctrl-z", "ctrl-shift-z")
    };
    // The restored file disappeared from the diff, so the review keeps worktree focus.
    visual.simulate_keystrokes(undo);
    visual.run_until_parked();
    assert_eq!(fs::read_to_string(root.join(path)).unwrap(), "before\n");
    visual.update(|_, cx| {
        assert_eq!(
            workspace.read(cx).files[&source]
                .editor
                .read(cx)
                .text()
                .to_string(),
            changed
        );
        assert!(workspace.read(cx).files[&source].is_dirty());
    });
    visual.simulate_keystrokes(redo);
    visual.run_until_parked();
    assert_eq!(fs::read_to_string(root.join(path)).unwrap(), "before\n");

    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_document_source(source.clone(), window, cx)
        });
    });
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.simulate_input("X");
    visual.run_until_parked();
    visual.update(|_, cx| assert!(workspace.read(cx).files[&source].is_dirty()));
    visual.simulate_keystrokes(undo);
    visual.run_until_parked();
    assert_eq!(fs::read_to_string(root.join(path)).unwrap(), "before\n");
    visual.update(|_, cx| {
        let file = &workspace.read(cx).files[&source];
        assert_eq!(file.committed, file.saved);
    });
    visual.simulate_keystrokes(undo);
    visual.run_until_parked();
    assert_eq!(fs::read_to_string(root.join(path)).unwrap(), "before\n");
    visual.simulate_keystrokes(undo);
    visual.run_until_parked();
    let staged = visual.update(|_, cx| {
        panel
            .read(cx)
            .backend
            .file_version(path)
            .unwrap()
            .status
            .is_some_and(|status| status.staged)
    });
    assert!(!staged, "index edits must not be replayed by editor undo");
    visual.update(|_, cx| {
        let file = &workspace.read(cx).files[&source];
        assert_eq!(file.committed.to_string(), changed);
    });
    assert_eq!(fs::read_to_string(root.join(path)).unwrap(), "before\n");
}

#[::core::prelude::v1::test]
fn worktree_row_and_review_summary_scroll_with_their_content() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("repo");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "user.name", "Reviewer"]);
    git(&root, &["config", "user.email", "reviewer@example.invalid"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    fs::write(root.join("review.txt"), "before\n").unwrap();
    git(&root, &["add", "."]);
    for ix in 0..16 {
        git(
            &root,
            &["commit", "--allow-empty", "-qm", &format!("Commit {ix}")],
        );
    }
    fs::write(root.join("review.txt"), "after\n".repeat(140)).unwrap();
    fs::write(root.join("second.txt"), "another change\n".repeat(140)).unwrap();
    let store = Arc::new(Store::new(fixture.path().join("state")).unwrap());
    let platform = gpui_platform::current_platform(true);
    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        platform.text_system(),
    );
    cx.update(gpui_component::init);
    let (workspace, visual) = cx.add_window_view(|window, cx| {
        Workspace::with_config(
            store,
            crate::config::ConfigFile::load(None),
            WorkspaceView::Git,
            window,
            cx,
        )
    });
    visual.simulate_resize(size(px(1280.), px(850.)));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_repository(
                Location {
                    root: root.clone(),
                    file: None,
                },
                window,
                cx,
            );
        });
    });
    visual.run_until_parked();
    let panel = visual.update(|window, cx| {
        let panel = workspace.read(cx).git.clone().unwrap();
        panel.update(cx, |panel, cx| panel.select_worktree(window, cx));
        gpui_component::Theme::set_scrollbar_mode(
            gpui_component::scroll::ScrollbarMode::Always,
            cx,
        );
        cx.set_reduce_motion(true);
        panel
    });
    for _ in 0..4 {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    let scroll = |position, distance| ScrollEvent {
        position,
        delta: ScrollDelta::Pixels(point(px(0.), px(distance))),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    };
    let (history, diff) = visual.update(|_, cx| {
        let panel = panel.read(cx);
        assert_eq!(panel.history_scroll.item_count(), panel.commits.len() + 1);
        assert_eq!(panel.history_scroll.logical_scroll_top().item_ix, 0);
        let content_height = panel.history_scroll.max_offset_for_scrollbar().y
            + panel.history_scroll.viewport_bounds().size.height;
        assert!((content_height - px(54. + 66. + 15. * 54.)).abs() <= px(1.));
        assert!(panel.diff.read(cx).top_file().is_none());
        let history = panel.history_scroll.viewport_bounds().center();
        (history, point(px(600.), history.y))
    });
    visual.simulate_event(scroll(history, -240.));
    visual.simulate_event(scroll(diff, -240.));
    visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        let panel = panel.read(cx);
        assert!(panel.history_scroll.logical_scroll_top().item_ix > 0);
        assert_eq!(
            panel.diff.read(cx).top_file().map(SharedString::as_str),
            Some("review.txt")
        );
    });
    #[cfg(debug_assertions)]
    {
        // Keep the pointer inside the same change across fractional scroll
        // offsets. The label sticks below the current file header.
        let editor_bounds = visual.debug_bounds("git-diff-editor").unwrap();
        let hover = point(editor_bounds.center().x, editor_bounds.top() + px(120.));
        visual.simulate_mouse_move(hover, None, Modifiers::default());
        let mut previous = None;
        for distance in [-67.5, -16.25, -21.5] {
            visual.simulate_event(scroll(hover, distance));
            let row = visual.update(|window, cx| {
                window.draw(cx).clear(cx);
                let row = panel
                    .read(cx)
                    .review_source_bounds(
                        &DiffLinePosition::new(
                            "review.txt",
                            gpui_component::diff::DiffSide::Modified,
                            23,
                        ),
                        cx,
                    )
                    .unwrap();
                let color = Background::from(
                    crate::workspace::code_theme::HunkPalette::for_mode(cx.theme().mode).added_row,
                );
                let scale = window.scale_factor();
                let device_pixel = px(1. / scale);
                assert!(window.painted_quads().iter().any(|quad| {
                    quad.background == color
                        && (px(quad.bounds.top().0 / scale) - row.top()).abs() <= device_pixel
                        && (px(quad.bounds.size.height.0 / scale) - row.size.height).abs()
                            <= device_pixel
                }));
                row
            });
            if let Some((last_row, last_label)) = previous {
                assert!(row.top() < last_row);
                assert_eq!(
                    visual
                        .debug_bounds("editor-git-hunk-controls")
                        .unwrap()
                        .top(),
                    last_label
                );
            }
            previous = Some((
                row.top(),
                visual
                    .debug_bounds("editor-git-hunk-controls")
                    .unwrap()
                    .top(),
            ));
        }
        visual.simulate_mouse_move(point(px(2.), px(2.)), None, Modifiers::default());
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(visual.debug_bounds("editor-git-hunk-controls").is_none());
    }
    visual.simulate_event(scroll(diff, 500.));
    visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        assert!(panel.read(cx).diff.read(cx).top_file().is_none());
    });

    let diff_state = visual.update(|_, cx| panel.read(cx).diff.clone());
    for _ in 0..3 {
        visual.update(|window, cx| {
            diff_state.update(cx, |state, cx| state.scroll_to_file("second.txt", cx));
            window.draw(cx).clear(cx);
        });
        visual.run_until_parked();
    }
    #[cfg(debug_assertions)]
    {
        // The last file's header has no next header to push it away, so it
        // must stay pinned at the viewport top as soon as its row starts
        // scrolling out, instead of jumping in after the row is gone.
        let editor_top = visual.debug_bounds("git-diff-editor").unwrap().top();
        for _ in 0..2 {
            visual.simulate_event(scroll(diff, -12.));
            visual.update(|window, cx| window.draw(cx).clear(cx));
            let header = visual
                .debug_bounds("git-editor-file-header:second.txt")
                .expect("the sticky file header stays visible while its row scrolls out");
            assert_eq!(header.top(), editor_top);
            assert_eq!(header.size.height, px(32.));
        }
    }
    visual.simulate_event(scroll(diff, 12.));
    visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        assert!(
            panel
                .read(cx)
                .review_source_bounds(
                    &DiffLinePosition::new(
                        "second.txt",
                        gpui_component::diff::DiffSide::Modified,
                        1
                    ),
                    cx,
                )
                .is_some()
        );
        diff_state.update(cx, |state, cx| state.scroll_to_file("review.txt", cx));
        window.draw(cx).clear(cx);
    });

    visual.simulate_event(scroll(diff, -240.));
    visual.update(|window, cx| window.draw(cx).clear(cx));
    #[cfg(debug_assertions)]
    {
        let editor_button = visual
            .debug_bounds("git-open-file-in-editor:review.txt")
            .unwrap()
            .center();
        visual.simulate_mouse_move(editor_button, None, Modifiers::default());
        let git_session = visual.update(|_, cx| panel.read(cx).session(cx).unwrap());
        visual.simulate_click(editor_button, Modifiers::default());
        visual.run_until_parked();
        visual.update(|_, cx| {
            let workspace = workspace.read(cx);
            assert!(workspace.view == WorkspaceView::Editor);
            assert_eq!(workspace.tabs.active(), Some(Path::new("review.txt")));
            assert_eq!(workspace.session.git.as_ref(), Some(&git_session));
        });
    }
}
#[::core::prelude::v1::test]
#[cfg(debug_assertions)]
fn diff_scrollbar_paints_above_the_header_overlay() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("repo");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "user.name", "Reviewer"]);
    git(&root, &["config", "user.email", "reviewer@example.invalid"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    fs::write(root.join("review.txt"), "before\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "base"]);
    fs::write(root.join("review.txt"), "after\n".repeat(140)).unwrap();
    fs::write(root.join("second.txt"), "another change\n".repeat(140)).unwrap();
    let store = Arc::new(Store::new(fixture.path().join("state")).unwrap());
    let platform = gpui_platform::current_platform(true);
    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        platform.text_system(),
    );
    cx.update(gpui_component::init);
    let (workspace, visual) = cx.add_window_view(|window, cx| {
        Workspace::with_config(
            store,
            crate::config::ConfigFile::load(None),
            WorkspaceView::Git,
            window,
            cx,
        )
    });
    visual.simulate_resize(size(px(1280.), px(850.)));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_repository(
                Location {
                    root: root.clone(),
                    file: None,
                },
                window,
                cx,
            );
        });
    });
    visual.run_until_parked();
    let panel = visual.update(|window, cx| {
        let panel = workspace.read(cx).git.clone().unwrap();
        panel.update(cx, |panel, cx| panel.select_worktree(window, cx));
        // Diff content keeps its scrollbar visible without a theme-wide
        // override. Reduced motion keeps the frame deterministic.
        cx.set_reduce_motion(true);
        panel
    });
    for _ in 0..6 {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    let diff = visual.update(|_, cx| panel.read(cx).diff.clone());
    for _ in 0..3 {
        visual.update(|window, cx| {
            diff.update(cx, |state, cx| state.scroll_to_file("review.txt", cx));
            window.draw(cx).clear(cx);
        });
        visual.run_until_parked();
    }
    let scroll = |distance: f32| ScrollEvent {
        position: point(px(600.), px(400.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(distance))),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    };
    let thumb = |window: &Window, viewport: Bounds<Pixels>| {
        let scale = window.scale_factor();
        let quads = window.painted_quads();
        let index = quads
            .iter()
            .position(|quad| {
                let bounds = quad.bounds;
                let width = bounds.size.width.as_f32() / scale;
                let height = bounds.size.height.as_f32() / scale;
                let right = bounds.right().as_f32() / scale;
                (4. ..=20.).contains(&width)
                    && (20. ..=400.).contains(&height)
                    && right <= viewport.right().as_f32() + 0.5
                    && right > viewport.right().as_f32() - 12.
                    && quad
                        .background
                        .as_solid()
                        .is_some_and(|color| color.a > 0.5)
            })
            .expect("a recent scroll reveals the vertical scrollbar thumb");
        (index, quads[index].bounds, quads)
    };

    // The review summary and every visible file header are painted in an
    // overlay canvas above the editor. At the top of the diff that overlay
    // covers the scrollbar's column, so the thumb must still paint last.
    visual.simulate_event(scroll(4000.));
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let viewport = visual.debug_bounds("git-diff-editor").unwrap();
    let (thumb_index, thumb_bounds, quads) = visual.update(|window, _| thumb(window, viewport));
    assert!(
        thumb_bounds.top().as_f32() / visual.update(|window, _| window.scale_factor())
            < viewport.top().as_f32() + 40.,
        "the thumb sits in the overlay band at the top of the diff"
    );
    let mut covered = false;
    for (index, quad) in quads.iter().enumerate() {
        if index == thumb_index
            || !quad.bounds.intersects(&thumb_bounds)
            || !quad
                .background
                .as_solid()
                .is_some_and(|color| color.a > 0.5)
        {
            continue;
        }
        assert!(
            index < thumb_index,
            "quad {index} paints over the scrollbar thumb"
        );
        covered = true;
    }
    assert!(covered, "the overlay should cross the thumb's column");

    // A pinned file header comes from that same overlay. Once it is stuck
    // at the viewport top the scrollbar has to paint above it as well.
    for _ in 0..3 {
        visual.update(|window, cx| {
            diff.update(cx, |state, cx| state.scroll_to_file("second.txt", cx));
            window.draw(cx).clear(cx);
        });
        visual.run_until_parked();
    }
    visual.simulate_event(scroll(-12.));
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let header = visual
        .debug_bounds("git-editor-file-header:second.txt")
        .expect("the last file header stays pinned");
    let scale = visual.update(|window, _| window.scale_factor());
    let header_bounds = Bounds {
        origin: header.origin.scale(scale),
        size: header.size.scale(scale),
    };
    let (thumb_index, _, quads) = visual.update(|window, _| thumb(window, viewport));
    let header_index = quads
        .iter()
        .position(|quad| {
            quad.bounds == header_bounds
                && quad
                    .background
                    .as_solid()
                    .is_some_and(|color| color.a > 0.5)
        })
        .expect("the pinned file header paints an opaque row");
    assert!(
        header_index < thumb_index,
        "the scrollbar must paint above the pinned file header"
    );
}

#[::core::prelude::v1::test]
fn review_image_hover_preserves_diff_layout() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("repo");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-qb", "main"]);
    let picture = root.join("image.png");
    let text = root.join("source.txt");
    image::RgbImage::from_pixel(96, 96, image::Rgb([32, 160, 144]))
        .save(&picture)
        .unwrap();
    fs::write(&text, "before\n").unwrap();
    git(&root, &["add", "."]);
    git(
        &root,
        &[
            "-c",
            "user.name=Reviewer",
            "-c",
            "user.email=reviewer@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "Initial",
        ],
    );
    image::RgbImage::from_pixel(1920, 1080, image::Rgb([224, 120, 62]))
        .save(&picture)
        .unwrap();
    fs::write(&text, "after\n").unwrap();

    let store = Arc::new(Store::new(fixture.path().join("state")).unwrap());
    let config = crate::config::ConfigFile::load(Some(fixture.path().join("config.toml")));
    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    cx.update(gpui_component::init);
    let mut workspace = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view =
            cx.new(|cx| Workspace::with_config(store, config, WorkspaceView::Git, window, cx));
        workspace = Some(view.clone());
        gpui_component::Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();
    visual.simulate_resize(size(px(1180.), px(780.)));
    visual.update(|window, cx| {
        window.activate_window();
        workspace.update(cx, |this, cx| {
            this.open_repository(Location { root, file: None }, window, cx)
        });
    });
    visual.run_until_parked();
    let panel = visual.update(|window, cx| {
        let panel = workspace.read(cx).git.clone().unwrap();
        panel.update(cx, |panel, cx| {
            panel.layout.split = true;
            panel.layout.show_history = false;
            panel.layout.show_tree = false;
            panel.select_worktree(window, cx);
            cx.notify();
        });
        panel
    });
    let frame = |visual: &mut VisualTestContext| {
        for _ in 0..8 {
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        }
    };
    frame(visual);
    visual.update(|window, cx| {
        let panel = panel.read(cx);
        let review = panel.review.as_ref().unwrap();
        let sides = &review.images[&review.by_path["image.png"]];
        let [
            review::DiffImage::Ready(before),
            review::DiffImage::Ready(after),
        ] = sides
        else {
            panic!("both images should decode");
        };
        assert_eq!(before.image.size(0).width, before.image.size(0).height);
        let thumbnail = after.image.size(0);
        let scale = window.scale_factor();
        assert!(thumbnail.width > thumbnail.height);
        assert!(thumbnail.width.0 <= (160. * scale).ceil() as i32);
        assert!(thumbnail.height.0 <= (112. * scale).ceil() as i32);
    });
    let layout = |visual: &mut VisualTestContext| {
        [
            visual
                .debug_bounds("git-image-thumbnail:before:image.png")
                .unwrap(),
            visual
                .debug_bounds("git-image-thumbnail:after:image.png")
                .unwrap(),
            visual
                .debug_bounds("git-editor-file-header:source.txt")
                .unwrap(),
        ]
    };
    let viewport = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| panel.read(cx).diff.read(cx).editor_viewport_position())
    };
    let initial_viewport = viewport(visual);
    let before = layout(visual);
    let image_row = visual.debug_bounds("git-image-diff:image.png").unwrap();
    assert!((image_row.bottom() - before[2].top()).abs() < px(0.01));
    let arrow = visual.debug_bounds("git-image-arrow:image.png").unwrap();
    assert!(before[0].right() < arrow.left() && arrow.right() < before[1].left());
    let delay =
        visual.update(|_, cx| gpui_component::tooltip::TooltipDefaults::global(cx).show_delay());
    visual.simulate_mouse_move(before[1].center(), None, Modifiers::default());
    visual
        .executor()
        .advance_clock(delay + Duration::from_millis(32));
    frame(visual);
    let popup = visual
        .debug_bounds("image-hover-preview")
        .expect("image diff hover");
    assert!((px(250.)..=px(320.)).contains(&popup.size.width));
    assert!(popup.size.height < px(200.));
    let surface = visual.debug_bounds("image-hover-surface").unwrap();
    visual.update(|window, cx| {
        let scale = window.scale_factor();
        let expected = cx.theme().popover.alpha(0.5);
        assert!(window.painted_quads().iter().any(|quad| {
            quad.bounds.size == surface.size.scale(scale)
                && (quad.bounds.left() - surface.left().scale(scale))
                    .as_f32()
                    .abs()
                    <= scale
                && (quad.bounds.top() - surface.top().scale(scale))
                    .as_f32()
                    .abs()
                    <= scale
                && quad.background.as_solid().is_some_and(|color| {
                    color.a > 0. && color.a <= 0.5 && color.alpha(0.5) == expected
                })
        }));
    });
    assert!(visual.debug_bounds("image-hover-loaded").is_some());
    frame(visual);
    assert!(visual.debug_bounds("image-hover-loaded").is_some());
    assert_eq!(layout(visual), before);
    assert_eq!(viewport(visual), initial_viewport);
    visual.simulate_mouse_move(point(px(2.), px(2.)), None, Modifiers::default());
    std::thread::sleep(
        gpui_base::PopupMotionKind::Hover.duration(false) + Duration::from_millis(16),
    );
    frame(visual);
    assert!(visual.debug_bounds("image-hover-preview").is_none());
    assert_eq!(layout(visual), before);
    assert_eq!(viewport(visual), initial_viewport);

    visual.simulate_mouse_move(before[0].center(), None, Modifiers::default());
    visual
        .executor()
        .advance_clock(delay + Duration::from_millis(32));
    frame(visual);
    assert!(visual.debug_bounds("image-hover-loaded").is_some());
    visual.simulate_event(ScrollEvent {
        position: before[0].center(),
        delta: ScrollDelta::Lines(point(0., -2.)),
        source: ScrollSource::Pointer,
        touch_phase: TouchPhase::Moved,
        modifiers: Modifiers::default(),
    });
    frame(visual);
    assert!(visual.debug_bounds("image-hover-preview").is_none());
}

#[cfg(debug_assertions)]
#[::core::prelude::v1::test]
fn review_block_heights_follow_content_and_keep_split_code_aligned() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("repo");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    fs::write(root.join("code.txt"), "before\nunchanged\n").unwrap();
    fs::write(root.join("binary.bin"), b"\0before").unwrap();
    git(&root, &["add", "."]);
    git(
        &root,
        &[
            "-c",
            "user.name=Reviewer",
            "-c",
            "user.email=reviewer@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "Initial",
        ],
    );
    let head = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    git(
        &root,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000",
            String::from_utf8_lossy(&head.stdout).trim(),
            "b-submodule",
        ],
    );
    fs::create_dir(root.join("b-submodule")).unwrap();
    fs::write(root.join("binary.bin"), b"\0after").unwrap();
    fs::write(root.join("bb-empty"), "").unwrap();
    fs::write(root.join("code.txt"), "after\nunchanged\n").unwrap();
    let store = Arc::new(Store::new(fixture.path().join("state")).unwrap());
    let platform = gpui_platform::current_platform(true);
    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        platform.text_system(),
    );
    cx.update(gpui_component::init);
    let config_path = fixture.path().join("config.toml");
    fs::write(&config_path, "[editor]\nfont_size = 24\n").unwrap();
    let config = crate::config::ConfigFile::load(Some(config_path));
    let (workspace, visual) = cx.add_window_view(|window, cx| {
        Workspace::with_config(store, config, WorkspaceView::Git, window, cx)
    });
    visual.simulate_resize(size(px(1400.), px(850.)));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_repository(Location { root, file: None }, window, cx);
        });
    });
    visual.run_until_parked();
    let panel = visual.update(|window, cx| {
        let panel = workspace.read(cx).git.clone().unwrap();
        panel.update(cx, |panel, cx| {
            panel.layout.split = true;
            panel.layout.wrap = true;
            panel.layout.show_history = false;
            panel.layout.show_tree = false;
            panel.select_worktree(window, cx);
            cx.notify();
        });
        panel
    });
    let settle = |visual: &mut VisualTestContext| {
        for _ in 0..4 {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
    };
    settle(visual);
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            let review = panel.review.as_mut().unwrap();
            let sub = &review.detail.files[review.by_path["b-submodule"]];
            assert!(sub.submodule(), "{sub:?}");
            let ix = review.by_path["bb-empty"];
            let code = review.by_path["code.txt"];
            // The same notice renderer also handles backend diagnostics.
            review.patches[ix] = PatchState::Failed;
            review.patch_display[ix] = PatchDisplay {
                truncated: None,
                content: None,
                error: Some("Unable to read the requested revision. ".repeat(14)),
            };
            panel.editor.invalidate();
            panel.request_patch(code, window, cx);
            App::notify(cx, panel.review_pane.entity_id());
        });
    });
    settle(visual);

    let check_layout = |visual: &mut VisualTestContext| {
        let mut bounds = |selector| {
            visual
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("missing {selector}"))
        };
        for (header, notice) in [
            (
                "git-editor-file-header:b-submodule",
                "git-editor-notice:b-submodule",
            ),
            (
                "git-editor-file-header:binary.bin",
                "git-editor-notice:binary.bin",
            ),
            (
                "git-editor-file-header:bb-empty",
                "git-editor-notice:bb-empty",
            ),
        ] {
            let header = bounds(header);
            let notice = bounds(notice);
            assert_eq!(header.size.height, px(32.));
            assert!((notice.top() - header.bottom()).abs() < px(0.01));
        }
        let binary = bounds("git-editor-notice:binary.bin");
        let code = bounds("git-editor-file-header:code.txt");
        assert!((binary.bottom() - code.top()).abs() < px(0.01));
        let diagnostic_height = bounds("git-editor-notice:bb-empty").size.height;

        visual.update(|_, cx| {
            let panel = panel.read(cx);
            assert_eq!(panel.diff.read(cx).mode(), DiffMode::Split);
            let row = |side| {
                panel
                    .review_source_bounds(&DiffLinePosition::new("code.txt", side, 2), cx)
                    .unwrap()
            };
            let left = row(DiffSide::Original);
            let right = row(DiffSide::Modified);
            assert_eq!(left.top(), right.top());
            assert_eq!(left.size.height, px(36.));
            assert_eq!(right.size.height, left.size.height);
        });
        diagnostic_height
    };
    let wide = check_layout(visual);
    visual.simulate_resize(size(px(720.), px(850.)));
    settle(visual);
    assert!(
        check_layout(visual) > wide,
        "the diagnostic wraps at a narrower width"
    );
}

#[::core::prelude::v1::test]
#[ignore = "manual release-mode Git scroll CPU benchmark"]
fn git_scroll_cpu_budget() {
    use std::time::Instant;

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("repo");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "user.name", "Reviewer"]);
    git(&root, &["config", "user.email", "reviewer@example.invalid"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    for ix in 0..60 {
        git(
            &root,
            &["commit", "--allow-empty", "-qm", &format!("Commit {ix}")],
        );
    }
    // Directories sort before root files. Put the large file ahead of the cold range.
    fs::create_dir(root.join("large")).unwrap();
    fs::write(
        root.join("large/00-large.rs"),
        "let some_value = function_call(with_a_long_argument, and_another_argument);\n"
            .repeat(2600),
    )
    .unwrap();
    for dir in 0..30 {
        let dir = root.join(format!("src-{dir:02}")).join("nested");
        fs::create_dir_all(&dir).unwrap();
        for file in 0..20 {
            fs::write(dir.join(format!("{file:02}.rs")), "fn changed() {}\n").unwrap();
        }
    }

    let platform = gpui_platform::current_platform(true);
    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        platform.text_system(),
    );
    cx.update(gpui_component::init);
    let store = Arc::new(Store::new(fixture.path().join("state")).unwrap());
    let (workspace, visual) = cx.add_window_view(|window, cx| {
        Workspace::with_config(
            store,
            crate::config::ConfigFile::load(None),
            WorkspaceView::Git,
            window,
            cx,
        )
    });
    visual.simulate_resize(size(px(1280.), px(850.)));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_repository(Location { root, file: None }, window, cx);
        });
    });
    visual.run_until_parked();
    let panel = visual.update(|window, cx| {
        let panel = workspace.read(cx).git.clone().unwrap();
        panel.update(cx, |panel, cx| {
            panel.select_worktree(window, cx);
            panel.request_patch(0, window, cx);
        });
        panel
    });
    for _ in 0..6 {
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        visual.run_until_parked();
    }
    let (history, diff, diff_state) = visual.update(|_, cx| {
        let panel = panel.read(cx);
        let history = panel.history_scroll.viewport_bounds().center();
        assert_eq!(panel.review.as_ref().unwrap().detail.files.len(), 601);
        (history, point(px(600.), history.y), panel.diff.clone())
    });
    for (label, position, distance) in [
        ("history", history, -30.),
        ("warm diff", diff, -45.),
        ("cold diff", diff, -420.),
    ] {
        if label == "cold diff" {
            visual.update(|_, cx| {
                diff_state.update(cx, |state, cx| {
                    state.scroll_to_file("src-00/nested/00.rs", cx)
                });
            });
            for _ in 0..3 {
                visual.update(|window, cx| window.draw(cx).clear(cx));
                visual.run_until_parked();
            }
            visual.update(|_, cx| {
                let diff = diff_state.read(cx);
                assert_eq!(
                    diff.top_file().map(SharedString::as_str),
                    Some("src-00/nested/00.rs")
                );
            });
        }
        let mut frames = Vec::new();
        let mut interactions = Vec::new();
        let mut cold_top = 0;
        for _ in 0..100 {
            let event = ScrollEvent {
                position,
                delta: ScrollDelta::Pixels(point(px(0.), px(distance))),
                modifiers: Modifiers::default(),
                touch_phase: TouchPhase::Moved,
                source: ScrollSource::Pointer,
            };
            let start = Instant::now();
            visual.update(|window, cx| {
                window.dispatch_event(PlatformInput::Scroll(event), cx);
            });
            let dispatch_ms = start.elapsed().as_secs_f64() * 1000.;
            visual.executor().advance_clock(Duration::from_millis(17));
            let draw_ms = visual.update(|window, cx| {
                let draw = Instant::now();
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
                draw.elapsed().as_secs_f64() * 1000.
            });
            frames.push(draw_ms);
            interactions.push(dispatch_ms + draw_ms);
            visual.run_until_parked();
            if label == "cold diff" {
                visual.update(|_, cx| {
                    let panel = panel.read(cx);
                    let diff = panel.diff.read(cx);
                    let top = diff.top_file().unwrap();
                    let ix = panel.review.as_ref().unwrap().by_path[top.as_str()];
                    assert!(ix >= cold_top, "cold scroll moved backward at {top}");
                    cold_top = ix;
                });
            }
        }
        frames.sort_by(f64::total_cmp);
        interactions.sort_by(f64::total_cmp);
        let over_budget = frames.iter().filter(|&&ms| ms > 16.67).count();
        eprintln!(
            "{label}: draw p50={:.2} ms p95={:.2} ms >16.67ms={over_budget}/100, interaction p95={:.2} ms",
            frames[50], frames[95], interactions[95]
        );
    }
    visual.update(|_, cx| {
        let panel = panel.read(cx);
        assert!(panel.history_scroll.logical_scroll_top().item_ix > 30);
        let top = panel.diff.read(cx).top_file().unwrap();
        assert!(
            top.as_str().starts_with("src-") && top.as_str() != "src-00/nested/00.rs",
            "cold scroll never advanced past its starting file: {top}"
        );
        assert!(
            panel
                .review
                .as_ref()
                .unwrap()
                .patches
                .iter()
                .filter(|state| matches!(state, PatchState::Ready))
                .count()
                > 12
        );
    });
}

#[::core::prelude::v1::test]
fn git_panel_conflict_tree_grouping_inplace_editor_and_merge_banner() {
    fn draw(visual: &mut VisualTestContext) {
        for _ in 0..8 {
            visual.run_until_parked();
            visual.executor().advance_clock(Duration::from_millis(32));
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        }
    }

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("dir")).unwrap();
    git(&root, &["init", "-qb", "main"]);
    git(&root, &["config", "user.name", "Reviewer"]);
    git(&root, &["config", "user.email", "reviewer@example.invalid"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    fs::write(root.join("dir/uu.txt"), "base\n").unwrap();
    fs::write(root.join("du.txt"), "base\n").unwrap();
    fs::write(root.join("clean.txt"), "base\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "base"]);

    git(&root, &["switch", "-qc", "topic"]);
    fs::write(root.join("dir/uu.txt"), "theirs\n").unwrap();
    fs::write(root.join("du.txt"), "modified on topic\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "topic"]);

    git(&root, &["switch", "-q", "main"]);
    fs::write(root.join("dir/uu.txt"), "ours\n").unwrap();
    git(&root, &["add", "dir/uu.txt"]);
    git(&root, &["rm", "-q", "du.txt"]);
    git(&root, &["commit", "-qm", "main"]);

    // External CLI-initiated merge with UU and DU conflicts + an unstaged edit.
    let merge_out = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["merge", "topic"])
        .output()
        .unwrap();
    assert!(!merge_out.status.success());
    fs::write(root.join("clean.txt"), "local edit\n").unwrap();

    let store = Arc::new(Store::new(fixture.path().join("state")).unwrap());
    let config = crate::config::ConfigFile::load(Some(fixture.path().join("config.toml")));
    let platform = gpui_platform::current_platform(true);
    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        platform.text_system(),
    );
    cx.update(gpui_component::init);
    let mut workspace_entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view =
            cx.new(|cx| Workspace::with_config(store, config, WorkspaceView::Git, window, cx));
        workspace_entity = Some(view.clone());
        gpui_component::Root::new(view, window, cx)
    });
    let workspace = workspace_entity.unwrap();
    visual.simulate_resize(size(px(1280.), px(820.)));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_repository(
                Location {
                    root: root.clone(),
                    file: None,
                },
                window,
                cx,
            );
        });
    });
    draw(visual);
    let panel = visual.update(|_, cx| workspace.read(cx).git.clone().unwrap());

    // Operation banner and grouped conflict sections appear.
    assert!(visual.debug_bounds("git-history-edit-progress").is_some());
    assert!(visual.debug_bounds("git-history-continue").is_some());
    assert!(visual.debug_bounds("git-history-abort").is_some());
    let conflicts_sec = visual
        .debug_bounds("git-tree-section:__conflicts__")
        .unwrap();
    let changes_sec = visual.debug_bounds("git-tree-section:__changes__").unwrap();
    let uu_row = visual.debug_bounds("git-tree-row:file:dir/uu.txt").unwrap();
    let du_row = visual.debug_bounds("git-tree-row:file:du.txt").unwrap();
    let clean_row = visual.debug_bounds("git-tree-row:file:clean.txt").unwrap();
    assert!(conflicts_sec.top() < uu_row.top());
    assert!(uu_row.top() < changes_sec.top());
    assert!(du_row.top() < changes_sec.top());
    assert!(changes_sec.top() < clean_row.top());
    assert!(visual.debug_bounds("git-tree-stage:dir/uu.txt").is_none());

    // Clicking conflicted file opens in-place conflict editor without leaving Git view.
    visual.simulate_click(uu_row.center(), Modifiers::default());
    draw(visual);
    let uu_row_after = visual.debug_bounds("git-tree-row:file:dir/uu.txt").unwrap();
    let uu_hunks = visual
        .debug_bounds("git-tree-conflict-hunks:dir/uu.txt")
        .expect("conflict hunk badge in file tree");
    assert!(
        (uu_row_after.right() - uu_hunks.right() - px(16.)).abs() < px(0.5),
        "conflict row must align hunk badge to standard 16px right padding without a reserved checkbox slot: row={uu_row_after:?}, hunks={uu_hunks:?}"
    );
    visual.update(|window, cx| {
        assert_eq!(workspace.read(cx).view, WorkspaceView::Git);
        let panel = panel.read(cx);
        assert_eq!(panel.conflict.file.as_deref(), Some("dir/uu.txt"));
        let editor = panel.conflict.editor.as_ref().unwrap();
        let ws_editor = &workspace.read(cx).files[Path::new("dir/uu.txt")].editor;
        assert_eq!(editor, ws_editor);
        assert!(editor.read(cx).focus_handle(cx).is_focused(window));
    });
    assert!(visual.debug_bounds("git-conflict-view").is_some());
    assert!(visual.debug_bounds("conflict-toolbar").is_some());
    assert!(visual.debug_bounds("git-conflict-editor").is_some());
    for selector in [
        "conflict-toolbar-back",
        "conflict-prev",
        "conflict-next",
        "conflict-magic-wand-all",
        "conflict-more-actions",
        "conflict-open-in-editor",
    ] {
        let bounds = visual
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing Git conflict toolbar button {selector}"));
        assert_eq!(bounds.size.width, px(24.), "{selector} width");
        assert_eq!(bounds.size.height, px(24.), "{selector} height");
    }
    for selector in ["conflict-toggle-base-all", "conflict-mark-resolved"] {
        let bounds = visual
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing Git conflict toolbar button {selector}"));
        assert_eq!(bounds.size.height, px(24.), "{selector} height");
    }

    // Resolve text conflict markers directly in the shared buffer, then mark resolved via action.
    visual.update(|window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.resolve_all_conflicts_with_choice(
                Path::new("dir/uu.txt"),
                git::ConflictChoice::Ours,
                window,
                cx,
            );
        });
    });
    draw(visual);
    visual.update(|window, cx| {
        window.dispatch_action(
            Box::new(crate::workspace::conflict_editor::MarkConflictResolved),
            cx,
        );
    });
    draw(visual);

    // Auto-advances to special conflict du.txt.
    visual.update(|_, cx| {
        assert_eq!(panel.read(cx).conflict.file.as_deref(), Some("du.txt"));
    });
    assert!(visual.debug_bounds("special-conflict-view").is_some());

    // Returning to worktree diff clears conflict_file and shows diff stream with [Resolve] button.
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.select_worktree(window, cx);
        });
    });
    draw(visual);
    visual.update(|_, cx| {
        assert!(panel.read(cx).conflict.file.is_none());
    });
    let resolve_bounds = visual.debug_bounds("git-resolve-conflict:du.txt").unwrap();
    let open_bounds = visual
        .debug_bounds("git-open-file-in-editor:du.txt")
        .unwrap();
    assert_eq!(
        resolve_bounds.size.height, open_bounds.size.height,
        "Resolve button height must match peer diff header buttons"
    );
    assert_eq!(resolve_bounds.size.height, px(24.));
    let resolve_btn = resolve_bounds.center();
    visual.simulate_click(resolve_btn, Modifiers::default());
    draw(visual);
    assert!(visual.debug_bounds("special-conflict-view").is_some());

    // Resolve DU by deleting file; clears conflict_file when last conflict finishes.
    visual.update(|window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.resolve_special_conflict(
                Path::new("du.txt"),
                git::ConflictFileResolution::DeleteAndStage,
                Some(Box::new({
                    let panel = panel.downgrade();
                    move |_, next, window, cx| {
                        _ = panel.update(cx, |panel, cx| {
                            if let Some(next) = next {
                                panel.open_conflict_file(&next, window, cx);
                            } else {
                                panel.clear_conflict_file();
                                panel.refresh_after_edit(window, cx);
                            }
                        });
                    }
                })),
                window,
                cx,
            );
        });
    });
    draw(visual);
    visual.update(|_, cx| {
        assert!(panel.read(cx).conflict.file.is_none());
        assert!(
            workspace
                .read(cx)
                .conflict_session
                .as_ref()
                .is_some_and(|s| s.unresolved.is_empty())
        );
    });

    // Complete merge via unified banner Continue button.
    let complete_btn = visual
        .debug_bounds("git-history-continue")
        .unwrap()
        .center();
    visual.simulate_click(complete_btn, Modifiers::default());
    draw(visual);
    assert!(visual.debug_bounds("git-history-edit-progress").is_none());
    assert_eq!(
        git::commit(&root, &git::head(&root).unwrap().unwrap())
            .unwrap()
            .parents
            .len(),
        2
    );
}

#[::core::prelude::v1::test]
fn git_panel_multi_step_rebase_auto_advance_and_skip_dialog() {
    fn draw(visual: &mut VisualTestContext) {
        for _ in 0..8 {
            visual.run_until_parked();
            visual.executor().advance_clock(Duration::from_millis(32));
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        }
    }

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("repo");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-qb", "main"]);
    git(&root, &["config", "user.name", "Reviewer"]);
    git(&root, &["config", "user.email", "reviewer@example.invalid"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    fs::write(root.join("step1.txt"), "base\n").unwrap();
    fs::write(root.join("step2.txt"), "base\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "base"]);

    git(&root, &["switch", "-qc", "feature"]);
    fs::write(root.join("step1.txt"), "feature1\n").unwrap();
    git(&root, &["commit", "-qam", "Feature step 1"]);
    fs::write(root.join("step2.txt"), "feature2\n").unwrap();
    git(&root, &["commit", "-qam", "Feature step 2"]);

    git(&root, &["switch", "-q", "main"]);
    fs::write(root.join("step1.txt"), "main1\n").unwrap();
    fs::write(root.join("step2.txt"), "main2\n").unwrap();
    git(&root, &["commit", "-qam", "Main diverged"]);

    git(&root, &["switch", "-q", "feature"]);
    let rebase_out = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["rebase", "main"])
        .output()
        .unwrap();
    assert!(!rebase_out.status.success());

    let store = Arc::new(Store::new(fixture.path().join("state")).unwrap());
    let config = crate::config::ConfigFile::load(Some(fixture.path().join("config.toml")));
    let platform = gpui_platform::current_platform(true);
    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        platform.text_system(),
    );
    cx.update(gpui_component::init);
    let mut workspace_entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view =
            cx.new(|cx| Workspace::with_config(store, config, WorkspaceView::Git, window, cx));
        workspace_entity = Some(view.clone());
        gpui_component::Root::new(view, window, cx)
    });
    let workspace = workspace_entity.unwrap();
    visual.simulate_resize(size(px(1280.), px(820.)));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_repository(
                Location {
                    root: root.clone(),
                    file: None,
                },
                window,
                cx,
            );
        });
    });
    draw(visual);
    let panel = visual.update(|_, cx| workspace.read(cx).git.clone().unwrap());

    assert!(visual.debug_bounds("git-history-edit-progress").is_some());
    assert!(visual.debug_bounds("git-history-skip").is_some());

    // Open step1.txt in panel, resolve it, mark resolved.
    let row1 = visual
        .debug_bounds("git-tree-row:file:step1.txt")
        .unwrap()
        .center();
    visual.simulate_click(row1, Modifiers::default());
    draw(visual);
    visual.update(|window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.resolve_all_conflicts_with_choice(
                Path::new("step1.txt"),
                git::ConflictChoice::Ours,
                window,
                cx,
            );
        });
    });
    draw(visual);
    visual.update(|window, cx| {
        window.dispatch_action(
            Box::new(crate::workspace::conflict_editor::MarkConflictResolved),
            cx,
        );
    });
    draw(visual);

    // Continue step 1 -> step 2 hits conflict on step2.txt and auto-advances conflict_file.
    let continue_btn = visual
        .debug_bounds("git-history-continue")
        .unwrap()
        .center();
    visual.simulate_click(continue_btn, Modifiers::default());
    draw(visual);
    visual.update(|_, cx| {
        assert_eq!(panel.read(cx).conflict.file.as_deref(), Some("step2.txt"));
    });

    // Skip step 2 with confirmation dialog -> rebase finishes and clears conflict_file.
    let skip_btn = visual.debug_bounds("git-history-skip").unwrap().center();
    visual.simulate_click(skip_btn, Modifiers::default());
    draw(visual);
    let apply = visual
        .debug_bounds("git-history-edit-apply")
        .unwrap()
        .center();
    visual.simulate_click(apply, Modifiers::default());
    draw(visual);
    visual.update(|_, cx| {
        assert!(panel.read(cx).conflict.file.is_none());
        assert!(workspace.read(cx).conflict_session.is_none());
    });
    assert!(visual.debug_bounds("git-history-edit-progress").is_none());
}

#[::core::prelude::v1::test]
fn git_panel_vim_conflict_editor_and_tree_navigation() {
    fn draw(visual: &mut VisualTestContext) {
        for _ in 0..8 {
            visual.run_until_parked();
            visual.executor().advance_clock(Duration::from_millis(32));
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        }
    }

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("repo");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-qb", "main"]);
    git(&root, &["config", "user.name", "Reviewer"]);
    git(&root, &["config", "user.email", "reviewer@example.invalid"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    fs::write(root.join("a.txt"), "base\n").unwrap();
    fs::write(root.join("b.txt"), "base\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "base"]);

    git(&root, &["switch", "-qc", "topic"]);
    fs::write(root.join("a.txt"), "theirs\n").unwrap();
    git(&root, &["commit", "-qam", "topic"]);
    git(&root, &["switch", "-q", "main"]);
    fs::write(root.join("a.txt"), "ours\n").unwrap();
    git(&root, &["commit", "-qam", "main"]);
    let _ = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["merge", "topic"])
        .output()
        .unwrap();
    fs::write(root.join("b.txt"), "unstaged\n").unwrap();

    let store = Arc::new(Store::new(fixture.path().join("state")).unwrap());
    let config = crate::config::ConfigFile::load(Some(fixture.path().join("config.toml")));
    let platform = gpui_platform::current_platform(true);
    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        platform.text_system(),
    );
    cx.update(gpui_component::init);
    let mut workspace_entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view =
            cx.new(|cx| Workspace::with_config(store, config, WorkspaceView::Git, window, cx));
        workspace_entity = Some(view.clone());
        gpui_component::Root::new(view, window, cx)
    });
    let workspace = workspace_entity.unwrap();
    visual.simulate_resize(size(px(1280.), px(820.)));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.toggle_vim_mode(window, cx);
            workspace.open_repository(
                Location {
                    root: root.clone(),
                    file: None,
                },
                window,
                cx,
            );
        });
    });
    draw(visual);
    let panel = visual.update(|_, cx| workspace.read(cx).git.clone().unwrap());

    // Focus Vim file tree and step across section headers without losing tree focus.
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| panel.focus_vim_file_tree(window, cx));
    });
    draw(visual);
    visual.simulate_keystrokes("g g");
    draw(visual);
    visual.update(|window, cx| {
        let panel = panel.read(cx);
        assert!(panel.vim.focus.is_focused(window));
        assert_eq!(panel.vim.path.as_deref(), Some("a.txt"));
        assert_eq!(panel.conflict.file.as_deref(), Some("a.txt"));
    });
    // Moving down skips the Changes section header directly to b.txt and exits conflict_file.
    visual.simulate_keystrokes("j");
    draw(visual);
    visual.update(|window, cx| {
        let panel = panel.read(cx);
        assert!(panel.vim.focus.is_focused(window));
        assert_eq!(panel.vim.path.as_deref(), Some("b.txt"));
        assert!(panel.conflict.file.is_none());
    });

    // Clicking a.txt focuses conflict editor in Normal mode; `i` enters Insert mode & edits.
    let row_a = visual
        .debug_bounds("git-tree-row:file:a.txt")
        .unwrap()
        .center();
    visual.simulate_click(row_a, Modifiers::default());
    draw(visual);
    visual.update(|window, cx| {
        assert!(panel.read(cx).vim_diff_command_mode(window, cx));
    });
    visual.simulate_keystrokes("i X");
    draw(visual);
    visual.update(|window, cx| {
        assert!(!panel.read(cx).vim_diff_command_mode(window, cx));
        let text = workspace.read(cx).files[Path::new("a.txt")]
            .editor
            .read(cx)
            .text()
            .to_string();
        assert!(text.starts_with('X'));
    });
    visual.simulate_keystrokes("escape");
    draw(visual);
    visual.update(|window, cx| {
        assert!(panel.read(cx).vim_diff_command_mode(window, cx));
    });
}

#[::core::prelude::v1::test]
fn git_review_projects_rainbow_brackets_and_cursor_matching() {
    use gpui_component::RopeExt as _;

    fn draw(visual: &mut VisualTestContext) {
        for _ in 0..10 {
            visual.run_until_parked();
            visual.executor().advance_clock(Duration::from_millis(32));
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        }
    }

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-qb", "main"]);
    git(&root, &["config", "user.name", "Reviewer"]);
    git(&root, &["config", "user.email", "reviewer@example.invalid"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    fs::write(root.join("lib.rs"), "fn f() {\n}\n").unwrap();
    fs::write(root.join("notes.md"), "plain\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "initial"]);
    fs::write(root.join("lib.rs"), "fn f() {\n    let v = [a(b)];\n}\n").unwrap();
    fs::write(root.join("notes.md"), "plain (prose)\n").unwrap();

    let config_path = fixture.path().join("config.toml");
    fs::write(&config_path, "[editor]\nrainbow_brackets = true\n").unwrap();
    let store = Arc::new(Store::new(fixture.path().join("state")).unwrap());
    let config = crate::config::ConfigFile::load(Some(config_path));
    assert!(config.current().editor.rainbow_brackets);

    let platform = gpui_platform::current_platform(true);
    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        platform.text_system(),
    );
    cx.update(gpui_component::init);
    let (workspace, visual) = cx.add_window_view(|window, cx| {
        Workspace::with_config(store, config, WorkspaceView::Git, window, cx)
    });
    visual.simulate_resize(size(px(1200.), px(720.)));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_repository(Location { root, file: None }, window, cx);
        });
    });
    draw(visual);

    let panel = visual.update(|_, cx| workspace.read(cx).git.clone().unwrap());
    visual.update(|window, cx| {
        let theme = &cx.theme().highlight_theme;
        assert!(theme.style("bracket.depth0").is_some());
        assert!(theme.style("bracket.depth1").is_some());
        assert!(theme.style("bracket.depth2").is_some());

        let editor = panel.read(cx).editor.modified_state().clone();
        let text = editor.read(cx).text().to_string();
        let rs_open = text.find("[a(b)]").unwrap() + 2; // `(` in `[a(b)]`
        let rs_close = rs_open + 2; // `)` in `[a(b)]`
        let md_open = text.find("(prose)").unwrap();

        // Check projected rainbow bracket styles via file_highlight_styles on snapshot/projected editor:
        // Move cursor onto `(` in `lib.rs` diff hunk -> matches both `(` and `)`.
        editor.update(cx, |state, cx| {
            state.focus(window, cx);
            state.set_cursor_position(
                gpui_component::input::Position::new(
                    state.text().offset_to_point(rs_open).row as u32,
                    state.text().offset_to_point(rs_open).column as u32,
                ),
                window,
                cx,
            );
        });
        let matched = editor.read(cx).matching_bracket_ranges(cx);
        assert_eq!(matched, vec![rs_open..rs_open + 1, rs_close..rs_close + 1]);

        // Move cursor onto `(` in `notes.md` diff hunk -> Markdown is excluded, must return empty.
        editor.update(cx, |state, cx| {
            let point = state.text().offset_to_point(md_open);
            state.set_cursor_position(
                gpui_component::input::Position::new(point.row as u32, point.column as u32),
                window,
                cx,
            );
        });
        assert!(editor.read(cx).matching_bracket_ranges(cx).is_empty());

        // Toggling rainbow_brackets off clears bracket theme captures live.
        workspace.update(cx, |this, cx| {
            let previous = this.config.clone();
            let mut updated = previous.current().clone();
            updated.editor.rainbow_brackets = false;
            this.config.save(updated).unwrap();
            this.apply_config(&previous, window, cx);
        });
        assert!(cx.theme().highlight_theme.style("bracket.depth0").is_none());
    });
}

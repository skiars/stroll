use super::*;
use crate::repository::{Location, Store};
use crate::workspace::WorkspaceView;
use gpui::{
    PlatformInput, ScrollDelta, ScrollEvent, ScrollSource, TestAppContext, TestDispatcher,
    TouchPhase, VisualTestContext,
};
use std::{fs, path::Path, process::Command, time::Instant};

#[path = "edit_model_tests.rs"]
mod edit_model_tests;

fn command(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{:?}: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

fn setup(root: &Path) {
    command(root, &["init", "-qb", "main"]);
    command(root, &["config", "user.name", "Reviewer"]);
    command(root, &["config", "user.email", "reviewer@example.invalid"]);
    command(root, &["config", "commit.gpgsign", "false"]);
}

fn test_context() -> TestAppContext {
    let platform = gpui_platform::current_platform(true);
    let cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        platform.text_system(),
    );
    cx.update(gpui_component::init);
    cx
}

#[::core::prelude::v1::test]
fn commit_message_preview_preserves_the_unclamped_text_and_line_positions() {
    let mut app = test_context();
    let visual = app.add_empty_window();
    let opening = "The opening paragraph stays visible.\n\n";
    let body = format!(
        "{opening}{}",
        "This part of the message wraps across several lines. ".repeat(14)
    );
    for width in [px(347.), px(538.)] {
        let layout = |visual: &mut VisualTestContext, body: &str, preview| {
            let text = StyledText::new(body.to_owned());
            let layout = text.layout().clone();
            visual.draw(
                point(px(16.), px(24.)),
                size(AvailableSpace::Definite(width), AvailableSpace::MinContent),
                |_, cx| {
                    commit_message_box("fixture", Palette::for_mode(cx.theme().mode), preview, cx)
                        .child(text)
                },
            );
            layout
        };
        let preview = layout(visual, &body, true);
        let full = layout(visual, &body, false);
        let truncated = preview.text();
        let prefix = truncated
            .strip_suffix('…')
            .expect("Preview should end in an ellipsis");
        assert!(prefix.starts_with(opening));
        assert!(body.starts_with(prefix));
        assert!(prefix.len() < body.len());
        assert_eq!(full.text(), body);

        let preview_text = preview.wrapped_text();
        let full_text = full.wrapped_text();
        assert_eq!(preview_text.lines().count(), MESSAGE_PREVIEW_LINES);
        for (preview, full) in preview_text
            .lines()
            .zip(full_text.lines())
            .take(MESSAGE_PREVIEW_LINES - 1)
        {
            assert_eq!(preview, full);
        }
        assert_eq!(preview.bounds().origin, full.bounds().origin);
        assert_eq!(preview.line_height(), full.line_height());
        let paragraph_end = opening.find('\n').unwrap();
        for index in [0, paragraph_end, opening.len()] {
            let position = preview
                .position_for_index(index)
                .expect("Opening text is laid out");
            assert!(preview.bounds().contains(&position));
            assert_eq!(Some(position), full.position_for_index(index));
        }
        assert!(preview.bounds().size.height < full.bounds().size.height);
    }
}

fn settle(visual: &mut VisualTestContext) {
    for _ in 0..5 {
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
    }
}

fn wait_for_review(
    visual: &mut VisualTestContext,
    expected: &str,
    mut ready: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        visual.executor().advance_clock(Duration::from_millis(100));
        settle(visual);
        if ready(visual) {
            return;
        }
        assert!(Instant::now() < deadline, "Waiting for {expected}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn open<'a>(
    cx: &'a mut TestAppContext,
    temp: &Path,
    root: &Path,
) -> (Entity<GitPanel>, &'a mut VisualTestContext) {
    let store = Arc::new(Store::new(temp.join("state")).unwrap());
    let config = crate::config::ConfigFile::load(Some(temp.join("config.toml")));
    let (workspace, visual) = cx.add_window_view(|window, cx| {
        Workspace::with_config(store, config, WorkspaceView::Git, window, cx)
    });
    visual.simulate_resize(size(px(1280.), px(720.)));
    visual.update(|window, cx| {
        window.activate_window();
        workspace.update(cx, |workspace, cx| {
            workspace.open_repository(
                Location {
                    root: root.to_owned(),
                    file: None,
                },
                window,
                cx,
            );
        });
    });
    settle(visual);
    let panel = visual.update(|_, cx| workspace.read(cx).git.clone().unwrap());
    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.layout.show_history = false;
            panel.layout.split = false;
            panel.layout.wrap = false;
            cx.notify();
        })
    });
    settle(visual);
    (panel, visual)
}

#[::core::prelude::v1::test]
#[ignore = "manual release-mode benchmark with generated Git fixtures"]
fn git_untracked_review_response() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir(&root).unwrap();
    setup(&root);
    fs::write(root.join("base.txt"), "base\n").unwrap();
    command(&root, &["add", "base.txt"]);
    command(&root, &["commit", "-qm", "Base"]);
    let oid = String::from_utf8(
        Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let text = "An untracked line used to measure Git review response.\n".repeat(640);
    let path = "untracked-000.txt";
    let row = "git-tree-row:file:untracked-000.txt";
    for index in 0..512 {
        fs::write(root.join(format!("untracked-{index:03}.txt")), &text).unwrap();
    }
    let mut samples = Vec::new();
    for _ in 0..20 {
        let state = tempfile::tempdir().unwrap();
        let mut cx = test_context();
        let (panel, visual) = open(&mut cx, state.path(), &root);
        visual.update(|window, cx| {
            cx.set_reduce_motion(true);
            panel.update(cx, |panel, cx| {
                panel.set_tree_visible(true, cx);
                panel.select_history_target(Some(oid.trim()), window, cx);
                panel.worktree_collapsed_files = Arc::new(
                    (0..512)
                        .map(|index| format!("untracked-{index:03}.txt"))
                        .collect(),
                );
            });
        });
        settle(visual);
        let draw = |visual: &mut VisualTestContext| {
            let start = Instant::now();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
            start.elapsed().as_secs_f64() * 1000.
        };
        let start = Instant::now();
        visual.update(|window, cx| {
            panel.update(cx, |panel, cx| panel.select_worktree(window, cx));
        });
        let tree_draw = loop {
            visual.run_until_parked();
            let tree_draw = draw(visual);
            if visual.debug_bounds(row).is_some() {
                break tree_draw;
            }
            assert!(start.elapsed() < Duration::from_secs(5));
        };
        let first_tree = start.elapsed().as_secs_f64() * 1000.;
        visual.update(|_, cx| {
            let review = panel.read(cx).review.as_ref().unwrap();
            assert!(matches!(
                review.patches[review.by_path[path]],
                PatchState::Pending
            ));
        });
        let target = visual.debug_bounds(row).unwrap().center();
        let start = Instant::now();
        visual.simulate_click(target, Modifiers::default());
        draw(visual);
        let click_draw = start.elapsed().as_secs_f64() * 1000.;
        loop {
            visual.run_until_parked();
            draw(visual);
            if visual.update(|_, cx| {
                let review = panel.read(cx).review.as_ref().unwrap();
                matches!(review.patches[review.by_path[path]], PatchState::Ready)
            }) {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(5));
        }
        let click_patch = start.elapsed().as_secs_f64() * 1000.;
        samples.push([first_tree, tree_draw, click_draw, click_patch]);
    }
    for (index, label) in ["first_tree", "tree_draw", "click_draw", "click_patch"]
        .into_iter()
        .enumerate()
    {
        let mut values: Vec<_> = samples.iter().map(|sample| sample[index]).collect();
        values.sort_by(f64::total_cmp);
        eprintln!(
            "{label} p50_ms={:.2} p95_ms={:.2}",
            values[values.len() / 2],
            values[values.len() * 95 / 100 - 1],
        );
    }
}

#[::core::prelude::v1::test]
fn collapsed_untracked_files_show_counts_without_loading_patches() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir(&root).unwrap();
    setup(&root);
    command(&root, &["commit", "--allow-empty", "-qm", "Base"]);
    let path = "new.txt";
    fs::write(root.join(path), "one\r\ntwo\nthree").unwrap();
    fs::write(root.join("binary"), b"\0not text").unwrap();
    let mut app = test_context();
    let (panel, visual) = open(&mut app, temp.path(), &root);
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.set_tree_visible(true, cx);
            panel.set_files_collapsed(true, cx);
            panel.load_review(Selection::Worktree(Mode::Unstaged), false, window, cx);
        });
    });
    let has_stats = |visual: &mut VisualTestContext, expected| {
        visual.update(|_, cx| {
            let panel = panel.read(cx);
            let Some(review) = &panel.review else {
                return false;
            };
            if panel.detail_loading
                || review.totals != (0, 0)
                || review.untracked_totals != (expected, 0)
            {
                return false;
            }
            for path in [path, "binary"] {
                let ix = review.by_path[path];
                assert!(review.collapsed.contains(path));
                assert!(matches!(review.patches[ix], PatchState::Pending));
            }
            assert_eq!(review.stats[path].counts, Some((expected, 0)));
            assert!(review.stats["binary"].binary);
            true
        })
    };
    wait_for_review(visual, "untracked file statistics", |visual| {
        has_stats(visual, 3)
    });
    assert!(visual.debug_bounds("git-tree-counts:new.txt").is_some());
    assert!(visual.debug_bounds("git-review-untracked-counts").is_some());
    fs::write(root.join(path), "one\ntwo\nthree\nfour\n").unwrap();
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.refresh_review_paths([path.to_owned()].into(), window, cx)
        });
    });
    wait_for_review(visual, "updated statistics after an edit", |visual| {
        has_stats(visual, 4)
    });
    assert!(visual.debug_bounds("git-review-untracked-counts").is_some());
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| panel.toggle_whitespace(window, cx));
    });
    wait_for_review(
        visual,
        "raw statistics while whitespace is ignored",
        |visual| has_stats(visual, 4),
    );
    let tree_row = visual.debug_bounds("git-tree-row:file:new.txt").unwrap();
    visual.simulate_click(tree_row.center(), Modifiers::default());
    wait_for_review(visual, "patch after clicking the tree row", |visual| {
        visual.update(|_, cx| {
            let review = panel.read(cx).review.as_ref().unwrap();
            matches!(review.patches[review.by_path[path]], PatchState::Ready)
        })
    });
    visual.update(|_, cx| {
        let review = panel.read(cx).review.as_ref().unwrap();
        assert_eq!(review.stats[path].counts, Some((4, 0)));
        assert_eq!(review.totals, (0, 0));
        assert_eq!(review.untracked_totals, (4, 0));
    });
    // Clicking the second file can scroll the summary preamble offscreen.
    assert_eq!(
        visual.debug_bounds("git-review-untracked-counts").is_some(),
        visual.debug_bounds("git-review-summary").is_some()
    );
}

#[::core::prelude::v1::test]
fn svg_uses_xml_in_source_and_git_snapshots() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir(&root).unwrap();
    setup(&root);
    let path = "icon.svg";
    fs::write(root.join(path), "<svg>\n  <!-- old -->\n</svg>\n").unwrap();
    command(&root, &["add", path]);
    command(&root, &["commit", "-qm", "Initial"]);
    fs::write(root.join(path), "<svg>\n  <!-- new -->\n</svg>\n").unwrap();

    let mut app = test_context();
    let (panel, visual) = open(&mut app, temp.path(), &root);
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.load_review(Selection::Worktree(Mode::All), false, window, cx);
        });
    });
    wait_for_review(visual, "the SVG source in the Git diff", |visual| {
        visual.update(|_, cx| {
            let Some(review) = panel.read(cx).review.as_ref() else {
                return false;
            };
            review.by_path.get(path).is_some_and(|ix| {
                review.sources.get(ix).is_some_and(|sources| {
                    sources
                        .get(&(path.into(), DiffSide::Original))
                        .is_some_and(|source| {
                            assert_eq!(source.editor().read(cx).language_name().as_str(), "xml");
                            true
                        })
                })
            })
        })
    });
    let workspace = visual.update(|window, cx| {
        let workspace = panel.read(cx).workspace.upgrade().unwrap();
        workspace.update(cx, |workspace, cx| {
            workspace.switch_view(WorkspaceView::Editor, window, cx);
            workspace.open_file(path.into(), false, window, cx);
        });
        workspace
    });
    wait_for_review(visual, "the SVG source editor", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .files
                .get(Path::new(path))
                .is_some_and(|file| {
                    let editor = file.editor.read(cx);
                    assert_eq!(editor.language_name().as_str(), "xml");
                    true
                })
        })
    });
}

#[::core::prelude::v1::test]
fn file_association_highlights_ux_in_source_and_git_snapshots() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir(&root).unwrap();
    setup(&root);
    let path = "main.ux";
    fs::write(
        root.join(path),
        "<template>\n  <text>old</text>\n</template>\n",
    )
    .unwrap();
    command(&root, &["add", path]);
    command(&root, &["commit", "-qm", "Initial"]);
    fs::write(
        root.join(path),
        "<template>\n  <text>new</text>\n</template>\n",
    )
    .unwrap();
    fs::write(
        temp.path().join("config.toml"),
        "[files.associations]\n\"*.ux\" = \"html\"\n\"*.rs\" = \"missing-language\"\n",
    )
    .unwrap();

    let mut app = test_context();
    let (panel, visual) = open(&mut app, temp.path(), &root);
    let owner = visual.update(|_, cx| panel.read(cx).workspace.upgrade().unwrap());
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.load_review(Selection::Worktree(Mode::All), false, window, cx);
        });
    });
    wait_for_review(visual, "the UX patch", |visual| {
        visual.update(|_, cx| {
            panel.read(cx).review.as_ref().is_some_and(|review| {
                review.by_path.get(path).is_some_and(|&ix| {
                    matches!(review.patches[ix], PatchState::Ready)
                        && review.sources.get(&ix).is_some_and(|sources| {
                            sources.contains_key(&(path.into(), DiffSide::Original))
                        })
                })
            })
        })
    });
    let diff_source = visual.update(|_, cx| {
        let review = panel.read(cx).review.as_ref().unwrap();
        let editor = review.sources[&review.by_path[path]][&(path.into(), DiffSide::Original)]
            .editor()
            .clone();
        assert_eq!(editor.read(cx).language_name().as_str(), "html");
        editor
    });
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            let ix = panel.review.as_ref().unwrap().by_path[path];
            panel.open_layer_snapshot(ix, None, Side::Old, 1, window, cx);
        });
    });
    wait_for_review(visual, "the original UX snapshot", |visual| {
        visual.update(|_, cx| {
            panel
                .read(cx)
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.editor.as_ref())
                .is_some_and(|editor| {
                    assert_eq!(editor.read(cx).language_name().as_str(), "html");
                    true
                })
        })
    });
    visual.update(|window, cx| {
        owner.update(cx, |owner, cx| {
            assert!(
                owner
                    .associated_highlight(Path::new("example.rs"))
                    .is_none()
            );
            assert_eq!(
                owner
                    .source_language(Path::new("example.rs"), &gpui_component::input::Rope::new())
                    .as_str(),
                "rust",
            );
            owner.switch_view(WorkspaceView::Editor, window, cx);
            owner.open_file(path.into(), false, window, cx);
        });
    });
    wait_for_review(visual, "the UX source editor", |visual| {
        visual.update(|_, cx| {
            owner
                .read(cx)
                .files
                .get(Path::new(path))
                .is_some_and(|file| {
                    let editor = file.editor.read(cx);
                    assert_eq!(editor.language_name().as_str(), "text");
                    editor.display_map().is_fold_candidate(0)
                })
        })
    });
    let (editor, snapshot) = visual.update(|window, cx| {
        let editor = owner.read(cx).files[Path::new(path)].editor.clone();
        let snapshot = panel
            .read(cx)
            .snapshot
            .as_ref()
            .unwrap()
            .editor
            .clone()
            .unwrap();
        editor.update(cx, |editor, cx| {
            editor.edit_ranges(&[(19..22, "draft".into())], window, cx);
            editor.set_selected_range(19..24, cx);
        });
        (editor, snapshot)
    });
    let draft = visual.update(|_, cx| editor.read(cx).text().clone());
    crate::repository::atomic_write(&temp.path().join("config.toml"), b"[files.associations]\n")
        .unwrap();
    wait_for_review(
        visual,
        "the removed file association to refresh both editors",
        |visual| {
            visual.update(|_, cx| {
                let editor = editor.read(cx);
                snapshot.read(cx).language_name().as_str() == "text"
                    && diff_source.read(cx).language_name().as_str() == "text"
                    && !editor.display_map().is_fold_candidate(0)
            })
        },
    );
    visual.update(|_, cx| {
        assert_eq!(owner.read(cx).files[Path::new(path)].editor, editor);
        assert_eq!(editor.read(cx).text(), &draft);
        assert_eq!(editor.read(cx).selected_range(), 19..24);
        assert_eq!(
            panel.read(cx).snapshot.as_ref().unwrap().editor.as_ref(),
            Some(&snapshot)
        );
    });
}

fn report(
    panel: &Entity<GitPanel>,
    visual: &mut VisualTestContext,
    incoming: &DiffLinePosition,
    label: &str,
) {
    visual.update(|window, cx| {
        let panel = panel.read(cx);
        let diff = panel.diff.read(cx);
        let anchor = diff.viewport_anchor();
        let position = anchor.as_ref().map(|a| (a.path(), a.line().map(|line| line.line())));
        let editor = panel.editor.focused_column(window, cx).read(cx);
        let bounds = panel.review_source_bounds(incoming, cx).map(|b| b.top());
        let ready = panel.review.as_ref().map(|r| r.patches.iter().filter(|p| matches!(p, PatchState::Ready)).count());
        eprintln!("{label} focus={} anchor={position:?} y={bounds:?} offset={:?} visible={:?} ready={ready:?}", window.is_window_active(), editor.scroll_offset().y, editor.visible_row_range());
    });
}

#[::core::prelude::v1::test]
fn hunk_toolbar_keeps_mixed_diff_in_place_across_repeated_toggles() {
    for split in [false, true] {
        check_hunk_toggles(split);
    }
}

fn check_hunk_toggles(split: bool) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir(&root).unwrap();
    setup(&root);
    let path = "b.txt";
    let original = (1..=130)
        .map(|line| format!("original line {line}\n"))
        .collect::<Vec<_>>();
    for file in ["a.txt", path, "c.txt"] {
        fs::write(root.join(file), original.concat()).unwrap();
    }
    command(&root, &["add", "."]);
    command(&root, &["commit", "-qm", "Initial"]);

    let mut disk = original.clone();
    disk.remove(99);
    disk[57] = "modified middle line\n".into();
    disk.insert(11, "additional early line\n".into());
    let disk = disk.concat();
    fs::write(root.join(path), &disk).unwrap();
    for file in ["a.txt", "c.txt"] {
        fs::write(root.join(file), format!("changed\n{}", original.concat())).unwrap();
    }

    let mut cx = test_context();
    let (panel, visual) = open(&mut cx, temp.path(), &root);
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.layout.split = split;
            let ix = panel.review.as_ref().unwrap().by_path[path];
            panel.reveal_file(ix, true, window, cx);
        })
    });
    settle(visual);
    let source_bounds = |visual: &mut VisualTestContext, position: &DiffLinePosition| {
        visual.update(|_, cx| panel.read(cx).review_source_bounds(position, cx).unwrap())
    };

    for (side, line) in [(DiffSide::Modified, 59), (DiffSide::Original, 100)] {
        let position = DiffLinePosition::new(path, side, line);
        visual.update(|_, cx| {
            panel
                .read(cx)
                .diff
                .clone()
                .update(cx, |diff, cx| diff.scroll_to_line(position.clone(), cx));
        });
        crate::workspace::finish_scroll_navigation(visual);
        let bounds = source_bounds(visual, &position);
        let revision = visual.update(|_, cx| panel.read(cx).diff.read(cx).editor_row_revision());
        let hover = point(bounds.left() + px(56.), bounds.center().y);
        for staged in [true, false, true, false] {
            let selector = if staged {
                "git-hunk-action:0"
            } else {
                "git-hunk-action:1"
            };
            visual.simulate_mouse_move(hover, None, Modifiers::default());
            visual.update(|window, cx| window.draw(cx).clear(cx));
            let button = visual.debug_bounds(selector).unwrap_or_else(|| {
                panic!("missing {selector}, split={split}, {side:?} line {line}")
            });
            visual.simulate_mouse_move(button.center(), None, Modifiers::default());
            visual.simulate_click(button.center(), Modifiers::default());
            visual.update(|window, cx| window.draw(cx).clear(cx));
            assert_eq!(source_bounds(visual, &position), bounds);
            settle(visual);
            assert_eq!(
                source_bounds(visual, &position),
                bounds,
                "split={split}, {side:?} {line}, stage={staged}"
            );
            visual.update(|_, cx| {
                let panel = panel.read(cx);
                assert!(panel.stage_error.is_none(), "{:?}", panel.stage_error);
                assert_eq!(panel.diff.read(cx).editor_row_revision(), revision);
                let review = panel.review.as_ref().unwrap();
                let status = &review.detail.status.as_ref().unwrap()[path];
                assert_eq!(status.staged, staged);
                assert!(status.unstaged);
            });
            let mut indexed = original.clone();
            if staged {
                if side == DiffSide::Modified {
                    indexed[57] = "modified middle line\n".into();
                } else {
                    indexed.remove(99);
                }
            }
            let output = Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(["show", ":b.txt"])
                .output()
                .unwrap();
            assert!(output.status.success());
            assert_eq!(output.stdout, indexed.concat().as_bytes());
            assert_eq!(fs::read_to_string(root.join(path)).unwrap(), disk);
        }
    }

    visual.update(|_, cx| {
        let workspace = panel.read(cx).workspace.upgrade().unwrap();
        workspace.update(cx, |workspace, _| workspace.repository_watch_active = false);
    });
    let position = DiffLinePosition::new(path, DiffSide::Original, 100);
    let before = source_bounds(visual, &position);
    visual.deactivate_window();
    visual.update(|window, _| window.activate_window());
    settle(visual);
    assert_eq!(source_bounds(visual, &position), before);
}

#[::core::prelude::v1::test]
fn worktree_watch_skips_ignored_paths_and_refreshes_tracked_edits_with_the_same_status() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir(&root).unwrap();
    setup(&root);
    let path = "watched.txt";
    let ignored = Path::new("ignored.log");
    fs::write(root.join(".gitignore"), "*.log\nwatched.txt\n").unwrap();
    fs::write(root.join(path), "initial version\n").unwrap();
    command(&root, &["add", "."]);
    command(&root, &["add", "-f", path]);
    command(&root, &["commit", "-qm", "Initial"]);
    fs::write(root.join(path), "first external edit\n").unwrap();

    let mut cx = test_context();
    let (panel, visual) = open(&mut cx, temp.path(), &root);
    let has_text = |visual: &mut VisualTestContext, text: &str| {
        visual.update(|window, cx| {
            let panel = panel.read(cx);
            panel
                .editor
                .focused_column(window, cx)
                .read(cx)
                .text()
                .to_string()
                .contains(text)
        })
    };
    assert!(has_text(visual, "first external edit"));

    let detail = visual.update(|_, cx| panel.read(cx).review.as_ref().unwrap().detail.clone());
    fs::write(root.join(ignored), "ignored build output\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        visual.executor().advance_clock(crate::git::watch::DEBOUNCE);
        settle(visual);
        let workspace_saw_file = visual.update(|_, cx| {
            let panel = panel.read(cx);
            assert!(Arc::ptr_eq(&panel.review.as_ref().unwrap().detail, &detail));
            let workspace = panel.workspace.upgrade().unwrap();
            let workspace = workspace.read(cx);
            workspace
                .repository_snapshot
                .as_ref()
                .and_then(|repo| repo.children.get(Path::new("")))
                .is_some_and(|entries| entries.iter().any(|entry| entry.path == ignored))
        });
        if workspace_saw_file {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Workspace missed the ignored creation"
        );
        std::thread::sleep(Duration::from_millis(15));
    }

    fs::write(root.join(path), "second external edit\nanother line\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        visual.executor().advance_clock(crate::git::watch::DEBOUNCE);
        settle(visual);
        if has_text(visual, "second external edit") {
            break;
        }
        if Instant::now() >= deadline {
            visual.update(|_, cx| {
                let panel = panel.read(cx);
                let active = panel
                    .workspace
                    .upgrade()
                    .unwrap()
                    .read(cx)
                    .repository_watch_active;
                let review = panel.review.as_ref().unwrap();
                let text = review.documents[0].patch_source_lines().collect::<Vec<_>>();
                panic!(
                    "watch active={active}, git error={:?}, detail error={:?}, patch={text:?}",
                    panel.history_error, panel.detail_error
                );
            });
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    visual.update(|_, cx| assert_eq!(panel.read(cx).review.as_ref().unwrap().totals, (2, 1)));
}

#[::core::prelude::v1::test]
fn worktree_refresh_retains_stats_for_files_without_loaded_patches() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir(&root).unwrap();
    setup(&root);
    let path = "tracked.txt";
    fs::write(root.join(path), "before\n").unwrap();
    command(&root, &["add", "."]);
    command(&root, &["commit", "-qm", "Initial"]);
    fs::write(root.join(path), "after\n").unwrap();

    let mut cx = test_context();
    let (panel, visual) = open(&mut cx, temp.path(), &root);
    let mut previous = visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            let previous = panel.review.take().unwrap();
            panel.refresh_review_paths(HashSet::from([path.into()]), window, cx);
            previous
        })
    });
    let ix = previous.by_path[path];
    previous.patches[ix] = PatchState::Pending;
    assert_eq!(previous.documents[ix].additions(), 1);
    assert_eq!(
        change_stat(&previous.stats, &previous.detail.files[ix]).counts,
        Some((1, 1))
    );

    settle(visual);
    visual.update(|_, cx| {
        panel.update(cx, |panel, _| {
            let review = panel.review.as_mut().unwrap();
            let ix = review.by_path[path];
            review.stats = Rc::default();
            review.counts = Rc::default();
            review.patches[ix] = PatchState::Pending;
            review.patch_display[ix] = PatchDisplay::default();
            review.documents[ix] = translated_placeholder(&review.detail.files[ix]).unwrap();
            review.reconcile_worktree(&mut previous, &HashSet::from([path.into()]));
            assert_eq!(
                change_stat(&review.stats, &review.detail.files[ix]).counts,
                Some((1, 1))
            );
            assert_eq!(review.totals, (1, 1));
            assert_eq!(review.documents[ix].additions(), 1);
            assert_eq!(review.patch_display[ix].truncated, Some(false));
        });
    });
}

#[::core::prelude::v1::test]
fn slow_worktree_reads_publish_during_continuous_writes_and_keep_open_snapshots() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir(&root).unwrap();
    setup(&root);
    let path = "z-watched.txt";
    fs::write(root.join(path), "original\n").unwrap();
    command(&root, &["add", "."]);
    command(&root, &["commit", "-qm", "Initial"]);
    fs::write(root.join(path), "revision 1\n").unwrap();

    let mut cx = test_context();
    let (panel, visual) = open(&mut cx, temp.path(), &root);
    let delay = Duration::from_millis(350);
    let (backend, detail) = visual.update(|_, cx| {
        let panel = panel.read(cx);
        (
            panel.backend.clone(),
            panel.review.as_ref().unwrap().detail.clone(),
        )
    });
    let mut stale_file = detail.files[0].clone();
    stale_file.worktree = None;
    let (patch, assets) = review_patch(&backend, &detail, &stale_file, 3, false, None).unwrap();
    assert_eq!(patch.document.additions(), 1);
    assert!(assets.version.is_none() && assets.operations.is_none());
    visual.update(|window, cx| {
        let workspace = panel.read(cx).workspace.upgrade().unwrap();
        // Deliver filesystem events directly so the test controls their timing.
        workspace.update(cx, |workspace, _| {
            workspace.repository_watch = Task::ready(())
        });
        panel.update(cx, |panel, cx| {
            panel.loader.review_read_delay = delay;
            panel.reveal_tree_file(path, window, cx);
        });
    });
    settle(visual);

    let notify = |visual: &mut VisualTestContext, path: &str| {
        visual.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.repository_changed(
                    git::watch::RepoChanges {
                        paths: [path.to_owned()].into(),
                        ..Default::default()
                    },
                    window,
                    cx,
                );
            })
        });
        settle(visual);
    };
    let progress = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| {
            let panel = panel.read(cx);
            let review = panel.review.as_ref().unwrap();
            let ix = review.by_path[path];
            assert_eq!(review.patch_display[ix].truncated, Some(false));
            assert!(!panel.writes_busy(cx));
            (
                review.documents[ix].additions(),
                review.totals.0,
                !panel.repo_changes.is_empty(),
            )
        })
    };
    assert_eq!(progress(visual), (1, 1, false));

    let mut published = HashSet::new();
    let mut queued = false;
    for revision in 2..=24 {
        fs::write(
            root.join(path),
            format!("revision {revision}\n").repeat(revision),
        )
        .unwrap();
        notify(visual, path);
        let (patch, stat, pending) = progress(visual);
        assert!(patch > 0 && stat > 0);
        assert!(patch <= revision && stat <= revision);
        if patch > 1 && stat > 1 {
            published.insert(patch);
        }
        queued |= pending;
        visual.executor().advance_clock(Duration::from_millis(65));
        settle(visual);
    }
    assert!(queued, "Writes should accumulate while a read is pending");
    assert!(
        published.len() >= 2,
        "Updates should publish while writes are ongoing: {published:?}"
    );
    for _ in 0..4 {
        visual.executor().advance_clock(delay);
        settle(visual);
    }
    assert_eq!(progress(visual), (24, 24, false));

    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            let ix = panel.review.as_ref().unwrap().by_path[path];
            panel.open_layer_snapshot(ix, None, Side::New, 1, window, cx);
        })
    });
    settle(visual);
    let editor = visual.update(|_, cx| {
        panel
            .read(cx)
            .snapshot
            .as_ref()
            .unwrap()
            .editor
            .clone()
            .unwrap()
    });
    fs::write(root.join("a-added.txt"), "another changed file\n").unwrap();
    notify(visual, "a-added.txt");
    visual.executor().advance_clock(delay);
    settle(visual);
    visual.update(|_, cx| {
        let panel = panel.read(cx);
        assert_eq!(
            panel.active_file(cx),
            Some(1),
            "The snapshot file moved in the tree"
        );
        assert!(panel.snapshot.as_ref().unwrap().editor.as_ref() == Some(&editor));
    });

    fs::write(root.join(path), "original\n").unwrap();
    notify(visual, path);
    visual.executor().advance_clock(delay);
    settle(visual);
    visual.update(|_, cx| {
        let panel = panel.read(cx);
        assert_eq!(
            panel.active_file(cx),
            None,
            "The snapshot path left the worktree review"
        );
        let snapshot = panel.snapshot.as_ref().unwrap();
        assert_eq!(snapshot.detail.files[snapshot.file].path, path);
        assert!(snapshot.editor.as_ref() == Some(&editor));
        assert_eq!(
            editor.read(cx).text().to_string(),
            "revision 24\n".repeat(24)
        );
    });
}

#[::core::prelude::v1::test]
fn changed_worktree_status_keeps_net_diff_readable_without_edit_targets() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    setup(root);
    let path = "layered.txt";
    fs::write(root.join(path), "original\n").unwrap();
    command(root, &["add", path]);
    command(root, &["commit", "-qm", "Initial"]);
    fs::write(root.join(path), "staged change\n").unwrap();
    command(root, &["add", path]);
    fs::write(root.join(path), "worktree change\n").unwrap();
    let backend = crate::repository::Repository::open_root(root.to_owned())
        .unwrap()
        .git_backend();
    let (detail, _) = backend
        .review_files(Comparison::Worktree {
            mode: Mode::All,
            base: None,
        })
        .unwrap();
    let mut file = detail.files[0].clone();
    file.worktree.as_mut().unwrap().code = '?';
    let (patch, assets) = review_patch(&backend, &detail, &file, 3, false, None).unwrap();
    let lines = patch
        .document
        .patch_source_lines()
        .map(|(_, _, text)| text)
        .collect::<Vec<_>>();
    assert_eq!(lines, ["original", "worktree change"]);
    assert!(assets.version.is_none() && assets.operations.is_none());
}

#[::core::prelude::v1::test]
fn inserting_a_blank_line_in_a_staged_new_file_refreshes_the_diff() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir(&root).unwrap();
    setup(&root);
    command(&root, &["commit", "--allow-empty", "-qm", "Initial"]);
    let name = "package.sh";
    let path = Path::new(name);
    let shebang = "#!/usr/bin/env bash";
    let source = format!("{shebang}\nset -euo pipefail\n");
    fs::write(root.join(path), &source).unwrap();
    command(&root, &["add", name]);

    let mut cx = test_context();
    let (panel, visual) = open(&mut cx, temp.path(), &root);
    wait_for_review(visual, "the editable staged diff", |visual| {
        visual.update(|window, cx| {
            let editor = panel.read(cx).editor.focused_column(window, cx).clone();
            let Some(offset) = editor.read(cx).text().to_string().find(shebang) else {
                return false;
            };
            let caret = offset + shebang.len();
            editor.update(cx, |editor, cx| {
                editor.set_selected_range(caret..caret, cx);
                editor.focus(window, cx);
            });
            panel.read(cx).editing_path(window, cx).as_deref() == Some(path)
        })
    });

    visual.simulate_keystrokes("enter");
    wait_for_review(visual, "the refreshed live diff", |visual| {
        visual.update(|_, cx| {
            let review = panel.read(cx).review.as_ref().unwrap();
            review.live.contains_key(&review.by_path[name])
        })
    });
    let expected = format!("{shebang}\n\nset -euo pipefail\n");
    visual.update(|window, cx| {
        let panel = panel.read(cx);
        let editor = panel.editor.focused_column(window, cx).read(cx);
        assert!(editor.text().to_string().contains(&expected));
        let workspace = panel.workspace.upgrade().unwrap();
        let file = &workspace.read(cx).files[path];
        assert_eq!(file.committed.to_string(), expected);
    });
}

#[::core::prelude::v1::test]
fn local_diff_edits_stay_visible_and_editable_across_layout_and_filter_changes() {
    for split in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        fs::create_dir(&root).unwrap();
        setup(&root);
        command(&root, &["commit", "--allow-empty", "-qm", "Initial"]);
        let name = "a.sh";
        let path = Path::new(name);
        let shebang = "#!/usr/bin/env bash";
        let last = "echo done";
        fs::write(root.join(name), format!("{shebang}\n{last}\n")).unwrap();
        fs::write(root.join("b.sh"), "echo next file\n").unwrap();
        command(&root, &["add", "."]);

        let mut cx = test_context();
        let (panel, visual) = open(&mut cx, temp.path(), &root);
        let set_split = |visual: &mut VisualTestContext, split| {
            visual.update(|_, cx| {
                panel.update(cx, |panel, cx| {
                    panel.layout.split = split;
                    cx.notify();
                });
            });
        };
        set_split(visual, split);
        let editor =
            visual.update(|window, cx| panel.read(cx).editor.focused_column(window, cx).clone());
        let focus_line_end = |visual: &mut VisualTestContext, line: &str| {
            visual.update(|window, cx| {
                let Some(start) = editor.read(cx).text().to_string().find(line) else {
                    return false;
                };
                let caret = start + line.len();
                editor.update(cx, |editor, cx| {
                    editor.set_selected_range(caret..caret, cx);
                    editor.focus(window, cx);
                });
                panel.read(cx).editing_path(window, cx).as_deref() == Some(path)
            })
        };
        let is_split = |visual: &mut VisualTestContext| {
            visual.update(|_, cx| panel.read(cx).diff.read(cx).mode() == DiffMode::Split)
        };
        let header = "git-editor-file-header:b.sh";
        wait_for_review(visual, "both staged files", |visual| {
            visual.debug_bounds(header).is_some()
                && is_split(visual) == split
                && focus_line_end(visual, shebang)
        });
        let revision = visual.update(|_, cx| panel.read(cx).diff.read(cx).editor_row_revision());
        visual.simulate_keystrokes("enter enter");
        settle(visual);

        // Inspect the frame before the debounced patch has been published.
        let position = DiffLinePosition::new(name, DiffSide::Modified, 4);
        let last_line = visual.update(|_, cx| {
            let panel = panel.read(cx);
            assert_eq!(panel.diff.read(cx).editor_row_revision(), revision);
            panel.review_source_bounds(&position, cx).unwrap()
        });
        assert_eq!(
            visual.debug_bounds(header).unwrap().top(),
            last_line.bottom()
        );

        set_split(visual, !split);
        settle(visual);
        visual.simulate_input("echo draft");
        let expected = format!("{shebang}\n\necho draft\n{last}\n");
        visual.update(|_, cx| {
            assert!(editor.read(cx).text().to_string().contains(&expected));
        });
        wait_for_review(visual, "the requested layout and live patch", |visual| {
            is_split(visual) != split
                && visual.update(|_, cx| {
                    let review = panel.read(cx).review.as_ref().unwrap();
                    review.live.contains_key(&review.by_path[name])
                })
        });

        for mode in [Mode::Staged, Mode::All] {
            visual.update(|window, cx| {
                panel.update(cx, |panel, cx| {
                    panel.load_review(Selection::Worktree(mode), false, window, cx);
                });
            });
            wait_for_review(visual, "the selected worktree filter", |visual| {
                visual.update(|_, cx| {
                    let panel = panel.read(cx);
                    panel.review.as_ref().is_some_and(|review| {
                        review.detail.comparison.worktree_mode() == Some(mode)
                            && matches!(review.patches[review.by_path[name]], PatchState::Ready)
                    })
                })
            });
        }
        wait_for_review(
            visual,
            "the editable draft after switching filters",
            |visual| focus_line_end(visual, "echo draft"),
        );
        visual.simulate_input(" kept");
        visual.update(|_, cx| {
            let workspace = panel.read(cx).workspace.upgrade().unwrap();
            assert_eq!(
                workspace.read(cx).files[path].committed.to_string(),
                expected.replace("echo draft", "echo draft kept")
            );
        });
        assert_eq!(
            fs::read_to_string(root.join(name)).unwrap(),
            format!("{shebang}\n{last}\n")
        );
    }
}

#[::core::prelude::v1::test]
fn typing_after_pending_diff_undo_or_redo_uses_the_visible_caret() {
    for (split, redo) in [(false, false), (false, true), (true, false), (true, true)] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        fs::create_dir(&root).unwrap();
        setup(&root);
        command(&root, &["commit", "--allow-empty", "-qm", "Initial"]);
        let name = "a.txt";
        let path = Path::new(name);
        let source = "first\nsecond line with words\n";
        fs::write(root.join(name), source).unwrap();
        command(&root, &["add", name]);
        let mut cx = test_context();
        let (panel, visual) = open(&mut cx, temp.path(), &root);
        visual.update(|_, cx| {
            panel.update(cx, |panel, cx| {
                panel.layout.split = split;
                cx.notify();
            })
        });
        let editor =
            visual.update(|window, cx| panel.read(cx).editor.focused_column(window, cx).clone());
        let focus_line = |visual: &mut VisualTestContext, prefix: &str| {
            visual.update(|window, cx| {
                let Some(start) = editor.read(cx).text().to_string().find(prefix) else {
                    return false;
                };
                let caret = start + prefix.len();
                editor.update(cx, |editor, cx| {
                    editor.focus(window, cx);
                    editor.set_selected_range(caret..caret, cx);
                });
                panel.read(cx).editing_path(window, cx).as_deref() == Some(path)
            })
        };
        let assert_projection = |visual: &mut VisualTestContext, text: &str, prefix: &str| {
            visual.update(|_, cx| {
                let editor = editor.read(cx);
                let projected = editor.text().to_string();
                assert!(
                    projected.contains(text),
                    "split={split}, redo={redo}: {projected:?}"
                );
                assert!(
                    projected[..editor.cursor()].ends_with(prefix),
                    "split={split}, redo={redo}"
                );
            });
        };

        wait_for_review(visual, "editable diff", |visual| {
            focus_line(visual, "first")
        });
        visual.simulate_input(" draft");
        wait_for_review(visual, "published initial draft", |visual| {
            visual.update(|_, cx| {
                let panel = panel.read(cx);
                let review = panel.review.as_ref().unwrap();
                review.live.contains_key(&review.by_path[name])
            })
        });
        let revision = visual.update(|_, cx| panel.read(cx).diff.read(cx).editor_row_revision());

        assert!(focus_line(visual, "first draft"));
        visual.simulate_keystrokes("enter");
        assert!(focus_line(visual, "second line"));
        visual
            .update(|window, cx| window.dispatch_action(Box::new(gpui_component::input::Undo), cx));
        assert_projection(
            visual,
            "first draft\nsecond line with words\n",
            "second line",
        );
        if redo {
            visual.update(|window, cx| {
                window.dispatch_action(Box::new(gpui_component::input::Redo), cx)
            });
            assert_projection(
                visual,
                "first draft\n\nsecond line with words\n",
                "second line",
            );
        }

        visual.simulate_input("MARK");
        let gap = if redo { "\n\n" } else { "\n" };
        let expected = format!("first draft{gap}second lineMARK with words\n");
        assert_projection(visual, &expected, "second lineMARK");
        visual.update(|_, cx| {
            let panel = panel.read(cx);
            assert_eq!(panel.diff.read(cx).editor_row_revision(), revision);
            let workspace = panel.workspace.upgrade().unwrap();
            assert_eq!(
                workspace.read(cx).files[path].committed.to_string(),
                expected
            );
        });
        wait_for_review(visual, "rebuilt patch with the new input", |visual| {
            visual.update(|_, cx| panel.read(cx).diff.read(cx).editor_row_revision() != revision)
        });
        assert_projection(visual, &expected, "second lineMARK");
        assert_eq!(fs::read_to_string(root.join(name)).unwrap(), source);
    }
}

#[::core::prelude::v1::test]
fn pending_diff_replays_history_across_collapsed_context() {
    for split in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        fs::create_dir(&root).unwrap();
        setup(&root);
        let name = "text.txt";
        let path = Path::new(name);
        let context = (0..24)
            .map(|i| format!("context {i:02}\n"))
            .collect::<String>();
        fs::write(root.join(path), format!("old first\n{context}old last\n")).unwrap();
        command(&root, &["add", name]);
        command(&root, &["commit", "-qm", "Initial"]);
        let disk = format!("new first with words\n{context}new last with words\n");
        fs::write(root.join(path), &disk).unwrap();
        let mut cx = test_context();
        let (panel, visual) = open(&mut cx, temp.path(), &root);
        let editor = visual.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.layout.split = split;
                cx.notify();
            });
            panel.read(cx).editor.focused_column(window, cx).clone()
        });
        let focus = |visual: &mut VisualTestContext, marker: &str| {
            focus_review_line(visual, &panel, &editor, path, marker, None)
        };
        wait_for_review(visual, "editable hunks", |visual| {
            focus(visual, "new first")
        });
        // One source-editor transaction changes both hunks and preserves the
        // omitted context between them. The first hunk also changes height.
        let draft = format!("draft first with words\nextra line\n{context}draft last with words\n");
        visual.update(|window, cx| {
            let workspace = panel.read(cx).workspace.upgrade().unwrap();
            let source = workspace.read(cx).files[path].editor.clone();
            source.update(cx, |source, cx| {
                source.edit_ranges(&[(0..disk.len(), draft.clone())], window, cx);
            });
        });
        wait_for_review(visual, "visible draft hunks", |visual| {
            focus(visual, "draft last")
        });
        let revision = visual.update(|_, cx| panel.read(cx).diff.read(cx).editor_row_revision());
        let check = |visual: &mut VisualTestContext, text: &str, caret: &str, pending: bool| {
            visual.update(|window, cx| {
                assert_review_history(window, cx, &panel, &editor, path, text, caret);
                let projected = editor.read(cx).text().to_string();
                let (first, last) = (text.lines().next().unwrap(), text.lines().last().unwrap());
                assert!(
                    projected.contains(first) && projected.contains(last),
                    "{projected:?}"
                );
                assert_eq!(
                    projected.contains("extra line"),
                    text.contains("extra line")
                );
                assert!(!projected.contains("context 12"));
                assert_eq!(
                    panel.read(cx).diff.read(cx).editor_row_revision() == revision,
                    pending,
                    "split={split}, caret after {caret:?}"
                );
            });
        };

        check(visual, &draft, "draft last", true);
        visual
            .update(|window, cx| window.dispatch_action(Box::new(gpui_component::input::Undo), cx));
        check(visual, &disk, "new last", true);
        visual
            .update(|window, cx| window.dispatch_action(Box::new(gpui_component::input::Redo), cx));
        check(visual, &draft, "draft last", true);
        visual.update(|window, cx| {
            window.dispatch_keystroke(gpui::Keystroke::parse("?").unwrap(), cx);
        });
        let expected = draft.replace("last with", "last? with");
        check(visual, &expected, "draft last?", true);
        wait_for_review(visual, "rebuilt draft patch", |visual| {
            visual.update(|_, cx| panel.read(cx).diff.read(cx).editor_row_revision() != revision)
        });
        check(visual, &expected, "draft last?", false);
        assert_eq!(fs::read_to_string(root.join(path)).unwrap(), disk);
    }
}

#[::core::prelude::v1::test]
fn pending_diff_undo_preserves_multiple_carets_for_typing() {
    for split in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        fs::create_dir(&root).unwrap();
        setup(&root);
        command(&root, &["commit", "--allow-empty", "-qm", "Initial"]);
        let name = "text.txt";
        let path = Path::new(name);
        let disk = "first with words\nsecond with words\nthird with words\n";
        fs::write(root.join(path), disk).unwrap();
        command(&root, &["add", name]);
        let mut cx = test_context();
        let (panel, visual) = open(&mut cx, temp.path(), &root);
        let editor = visual.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.layout.split = split;
                cx.notify();
            });
            panel.read(cx).editor.focused_column(window, cx).clone()
        });
        wait_for_review(visual, "editable diff", |visual| {
            focus_review_line(visual, &panel, &editor, path, "third", None)
        });
        visual.simulate_input(" draft");
        wait_for_review(visual, "initial draft", |visual| {
            visual.update(|_, cx| {
                let review = panel.read(cx).review.as_ref().unwrap();
                review.live.contains_key(&review.by_path[name])
            })
        });
        let revision = visual.update(|_, cx| panel.read(cx).diff.read(cx).editor_row_revision());
        assert!(focus_review_line(
            visual,
            &panel,
            &editor,
            path,
            "third draft",
            None
        ));
        visual.simulate_keystrokes("enter");
        assert!(focus_review_line(
            visual,
            &panel,
            &editor,
            path,
            "first",
            Some("second")
        ));
        visual
            .update(|window, cx| window.dispatch_action(Box::new(gpui_component::input::Undo), cx));
        visual.simulate_input("?");

        let expected = "first? with words\nsecond? with words\nthird draft with words\n";
        let check = |visual: &mut VisualTestContext| {
            visual.update(|window, cx| {
                assert_review_history(window, cx, &panel, &editor, path, expected, "first?");
                assert!(editor.read(cx).text().to_string().contains(expected));
                panel.read(cx).diff.read(cx).editor_row_revision()
            })
        };
        assert_eq!(check(visual), revision);
        wait_for_review(visual, "rebuilt draft patch", |visual| {
            check(visual) != revision
        });
        assert_eq!(fs::read_to_string(root.join(path)).unwrap(), disk);
    }
}

fn focus_review_line(
    visual: &mut VisualTestContext,
    panel: &Entity<GitPanel>,
    editor: &Entity<EditorState>,
    path: &Path,
    marker: &str,
    second: Option<&str>,
) -> bool {
    visual.update(|window, cx| {
        let projected = editor.read(cx).text().to_string();
        let Some(caret) = projected.find(marker).map(|pos| pos + marker.len()) else {
            return false;
        };
        editor.update(cx, |editor, cx| {
            editor.focus(window, cx);
            editor.set_selected_range(caret..caret, cx);
            if let Some(marker) = second {
                let caret = projected.find(marker).unwrap() + marker.len();
                editor.add_selection(caret..caret, cx);
            }
        });
        panel.read(cx).editing_path(window, cx).as_deref() == Some(path)
    })
}

fn assert_review_history(
    window: &Window,
    cx: &App,
    panel: &Entity<GitPanel>,
    editor: &Entity<EditorState>,
    path: &Path,
    expected: &str,
    caret: &str,
) {
    let editor = editor.read(cx);
    let panel = panel.read(cx);
    let workspace = panel.workspace.upgrade().unwrap();
    assert_eq!(
        workspace.read(cx).files[path].committed.to_string(),
        expected
    );
    let projected = editor.text().to_string();
    assert!(
        projected[..editor.cursor()].ends_with(caret),
        "{projected:?}"
    );
    assert_eq!(panel.editing_path(window, cx).as_deref(), Some(path));
}

#[::core::prelude::v1::test]
fn custom_workspace_diff_edits_undoes_and_saves_against_the_selected_base() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir(&root).unwrap();
    setup(&root);
    let name = "text.txt";
    let path = Path::new(name);
    fs::write(root.join(path), "comparison base\nshared\n").unwrap();
    command(&root, &["add", name]);
    command(&root, &["commit", "-qm", "Comparison base"]);
    command(&root, &["branch", "comparison-base"]);
    fs::write(root.join(path), "ordinary index\nshared\n").unwrap();
    command(&root, &["commit", "-qam", "Ordinary index"]);
    fs::write(root.join(path), "working content\nshared\n").unwrap();

    let mut cx = test_context();
    let (panel, visual) = open(&mut cx, temp.path(), &root);
    let branch = "refs/heads/comparison-base";
    let focus_line = |visual: &mut VisualTestContext, expected: &str| {
        visual.update(|window, cx| {
            let editor = panel.read(cx).editor.focused_column(window, cx).clone();
            editor.update(cx, |editor, cx| {
                let offset = editor.text().to_string().find(expected).unwrap();
                editor.set_selected_range(offset..offset, cx);
                editor.focus(window, cx);
            });
            window.draw(cx).clear(cx);
            assert_eq!(
                panel.read(cx).editing_path(window, cx).as_deref(),
                Some(path)
            );
        });
    };
    let wait_for_patch = |visual: &mut VisualTestContext, expected: &str| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            visual.executor().advance_clock(Duration::from_millis(100));
            settle(visual);
            let ready = visual.update(|window, cx| {
                let panel = panel.read(cx);
                let Some(review) = &panel.review else {
                    return false;
                };
                let Some(&ix) = review.by_path.get(name) else {
                    return false;
                };
                let workspace = panel.workspace.upgrade().unwrap();
                let editable = !panel.detail_loading
                    && review.openable[ix]
                    && review.versions.contains_key(&ix)
                    && matches!(review.patches[ix], PatchState::Ready)
                    && workspace.read(cx).files.contains_key(path);
                if !editable {
                    return false;
                }
                let mut source = review.documents[ix].patch_source_lines();
                let has_base = source.any(|(_, _, text)| text == "comparison base");
                let has_edited_row = source.any(|(_, _, text)| text == expected);
                assert!(review.operations.is_empty());
                has_base
                    && has_edited_row
                    && panel
                        .editor
                        .focused_column(window, cx)
                        .read(cx)
                        .text()
                        .to_string()
                        .contains(expected)
            });
            if ready {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "Waiting for custom diff text {expected}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    for (arbitrary, start, prefix) in [
        (true, "working content", "arbitrary "),
        (false, "arbitrary working content", "branch "),
    ] {
        visual.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                if arbitrary {
                    let base = panel
                        .history
                        .as_ref()
                        .unwrap()
                        .branches
                        .iter()
                        .find(|item| item.reference == branch)
                        .unwrap()
                        .oid
                        .clone();
                    panel.load_review(
                        Selection::Compare {
                            base: Some(base),
                            target: None,
                            previous: Box::new(Selection::Worktree(Mode::All)),
                        },
                        false,
                        window,
                        cx,
                    );
                } else {
                    panel.select_branch(branch.to_owned(), window, cx);
                }
                panel.editor.focus(window, cx);
            });
        });
        wait_for_patch(visual, start);
        focus_line(visual, start);
        visual.simulate_input(prefix);
        let edited = format!("{prefix}{start}");
        wait_for_patch(visual, &edited);
        assert_eq!(
            fs::read_to_string(root.join(path)).unwrap(),
            format!("{start}\nshared\n")
        );
        focus_line(visual, &edited);
        visual
            .update(|window, cx| window.dispatch_action(Box::new(gpui_component::input::Undo), cx));
        wait_for_patch(visual, start);
        focus_line(visual, start);
        visual
            .update(|window, cx| window.dispatch_action(Box::new(gpui_component::input::Redo), cx));
        wait_for_patch(visual, &edited);
        focus_line(visual, &edited);
        visual.update(|window, cx| {
            window.dispatch_action(Box::new(crate::workspace::SaveFile), cx);
        });
        settle(visual);
        assert_eq!(
            fs::read_to_string(root.join(path)).unwrap(),
            format!("{edited}\nshared\n")
        );
        wait_for_patch(visual, &edited);
    }
}

#[::core::prelude::v1::test]
#[ignore = "manual release-mode timing probe for cold diffs"]
fn cold_bottom_probe() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    fs::create_dir(&root).unwrap();
    setup(&root);
    command(&root, &["commit", "--allow-empty", "-qm", "Initial"]);
    let file_count = 42;
    for ix in 0..file_count {
        let body = (0..1050).map(|line| format!("file {ix} content at line {line} with enough words to shape twice over in a long enough editor line plus some extra content to wrap many of the lines\n")).collect::<String>();
        fs::write(root.join(format!("{ix:02}.txt")), body).unwrap();
    }
    let mut cx = test_context();
    let (panel, visual) = open(&mut cx, tmp.path(), &root);
    for ix in 0..file_count - 4 {
        visual
            .update(|window, cx| panel.update(cx, |panel, cx| panel.request_patch(ix, window, cx)));
        visual.run_until_parked();
    }
    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.layout.split = true;
            panel.layout.wrap = false;
            cx.notify();
        })
    });
    settle(visual);
    let near = DiffLinePosition::new("37.txt", DiffSide::Modified, 1000);
    visual.update(|_, cx| {
        panel
            .read(cx)
            .diff
            .clone()
            .update(cx, |diff, cx| diff.scroll_to_line(near.clone(), cx))
    });
    settle(visual);
    let position = visual.update(|window, cx| {
        panel
            .read(cx)
            .editor
            .focused_column(window, cx)
            .read(cx)
            .input_bounds()
            .center()
    });
    report(&panel, visual, &near, "cold end before");
    let mut last_offset = None;
    let mut bottom_frames = 0;
    for frame in 0..28 {
        let event = ScrollEvent {
            position,
            delta: ScrollDelta::Pixels(point(px(0.), px(-5000.))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Pointer,
        };
        visual.update(|window, cx| {
            window.dispatch_event(PlatformInput::Scroll(event), cx);
        });
        visual.executor().advance_clock(Duration::from_millis(17));
        let cost = visual.update(|window, cx| {
            let start = Instant::now();
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
            start.elapsed()
        });
        eprintln!("cold end frame {frame}: draw {cost:?}");
        report(&panel, visual, &near, "cold end sample");
        let offset = visual.update(|window, cx| {
            let panel = panel.read(cx);
            panel
                .editor
                .focused_column(window, cx)
                .read(cx)
                .scroll_offset()
                .y
        });
        if let Some(old) = last_offset {
            assert!(offset <= old, "scroll reversed at frame {frame}");
            bottom_frames = if offset == old { bottom_frames + 1 } else { 0 };
        }
        last_offset = Some(offset);
        let start = Instant::now();
        visual.run_until_parked();
        eprintln!("cold end frame {frame}: settle {:?}", start.elapsed());
    }
    assert!(
        bottom_frames >= 2,
        "scroll never reached the final boundary"
    );
    visual.update(|_, cx| {
        let panel = panel.read(cx);
        let diff = panel.diff.read(cx);
        assert_eq!(diff.top_file().map(SharedString::as_str), Some("41.txt"));
        assert!(
            panel
                .review
                .as_ref()
                .unwrap()
                .patches
                .iter()
                .all(|patch| { matches!(patch, PatchState::Ready) })
        );
    });
}

#[::core::prelude::v1::test]
fn historical_binary_thumbnails_skip_automatic_patches_and_keep_text_diffs() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir(&root).unwrap();
    setup(&root);
    let png = image::RgbImage::from_pixel(8, 8, image::Rgb([32, 160, 144]));
    png.save(root.join("b-deleted.jpg")).unwrap();
    fs::write(root.join("d-text.svg"), "<svg>old</svg>\n").unwrap();
    command(&root, &["add", "."]);
    command(&root, &["commit", "-qm", "Initial"]);
    png.save(root.join("a-added.png")).unwrap();
    fs::remove_file(root.join("b-deleted.jpg")).unwrap();
    fs::write(root.join("c-text.png"), "Text despite the suffix\n").unwrap();
    fs::write(root.join("d-text.svg"), "<svg>new</svg>\n").unwrap();
    command(&root, &["add", "-A"]);
    command(&root, &["commit", "-qm", "Image changes"]);
    let mut app = test_context();
    let (panel, visual) = open(&mut app, temp.path(), &root);
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            let oid = panel.history.as_ref().unwrap().head.clone().unwrap();
            panel.select_history_target(Some(&oid), window, cx);
        });
    });
    wait_for_review(
        visual,
        "binary metadata, image previews, and text patches",
        |visual| {
            visual.update(|_, cx| {
                let panel = panel.read(cx);
                let Some(review) = panel.review.as_ref() else {
                    return false;
                };
                if panel.loader.stats_loading || review.detail.comparison.commit_target().is_none()
                {
                    return false;
                }
                let ix = |path| review.by_path[path];
                let added = ix("a-added.png");
                let deleted = ix("b-deleted.jpg");
                if !review.images.contains_key(&added) || !review.images.contains_key(&deleted) {
                    return false;
                }
                for index in [added, deleted] {
                    assert!(matches!(review.patches[index], PatchState::Pending));
                    assert!(change_stat(&review.stats, &review.detail.files[index]).binary);
                }
                assert!(matches!(
                    review.images[&added],
                    [DiffImage::Missing, DiffImage::Ready(_)]
                ));
                assert!(matches!(
                    review.images[&deleted],
                    [DiffImage::Ready(_), DiffImage::Missing]
                ));
                ["c-text.png", "d-text.svg"].into_iter().all(|path| {
                    let index = ix(path);
                    matches!(review.patches[index], PatchState::Ready)
                        && review.documents[index].hunk_locations().next().is_some()
                })
            })
        },
    );

    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            let ix = panel.review.as_ref().unwrap().by_path["a-added.png"];
            panel.reveal_file(ix, true, window, cx);
        });
    });
    settle(visual);
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            let review = panel.review.as_ref().unwrap();
            let ix = review.by_path["a-added.png"];
            assert!(matches!(review.patches[ix], PatchState::Pending));
            panel.request_patch(ix, window, cx);
        });
    });
    wait_for_review(visual, "explicit binary patch", |visual| {
        visual.update(|_, cx| {
            let review = panel.read(cx).review.as_ref().unwrap();
            let ix = review.by_path["a-added.png"];
            matches!(review.patches[ix], PatchState::Ready) && review.documents[ix].is_binary()
        })
    });
}

#[::core::prelude::v1::test]
fn pinned_diff_file_header_blocks_hover_and_keeps_popups_below_it() {
    use gpui_component::input::{HoverProvider, Rope};
    use lsp_types::{Hover, HoverContents, MarkedString};
    use std::{cell::Cell, rc::Rc};

    struct Documentation(Rc<Cell<usize>>);
    impl HoverProvider for Documentation {
        fn hover(
            &self,
            _: &Rope,
            _: usize,
            _: &mut Window,
            _: &mut App,
        ) -> Task<anyhow::Result<Option<Hover>>> {
            self.0.set(self.0.get() + 1);
            Task::ready(Ok(Some(Hover {
                contents: HoverContents::Scalar(MarkedString::String("Diff documentation".into())),
                range: None,
            })))
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir(&root).unwrap();
    setup(&root);
    let path = "symbols.txt";
    let source = |prefix| {
        (1..=120)
            .map(|line| format!("{prefix}_symbol_{line:03}\n"))
            .collect::<String>()
    };
    fs::write(root.join(path), source("old")).unwrap();
    command(&root, &["add", path]);
    command(&root, &["commit", "-qm", "Initial"]);
    fs::write(root.join(path), source("new")).unwrap();

    for split in [false, true] {
        let mut cx = test_context();
        cx.update(|cx| cx.set_reduce_motion(true));
        let state_dir = temp.path().join(if split { "split" } else { "unified" });
        let (panel, visual) = open(&mut cx, &state_dir, &root);
        visual.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.layout.split = split;
                panel.load_review(Selection::Worktree(Mode::All), false, window, cx);
                cx.notify();
            });
        });

        let position = DiffLinePosition::new(path, DiffSide::Modified, 24);
        wait_for_review(visual, "the projected source rows", |visual| {
            visual.update(|_, cx| panel.read(cx).review_source_bounds(&position, cx).is_some())
        });
        let (modified, original) = visual.update(|window, cx| {
            let panel = panel.read(cx);
            (
                panel.editor.focused_column(window, cx).clone(),
                panel.editor.original_state().clone(),
            )
        });
        let viewport = visual.debug_bounds("git-diff-editor").unwrap();
        let row =
            visual.update(|_, cx| panel.read(cx).review_source_bounds(&position, cx).unwrap());
        visual.update(|_, cx| {
            modified.update(cx, |editor, cx| {
                let offset = editor.scroll_offset();
                editor.set_scroll_offset(
                    point(offset.x, offset.y + viewport.top() + px(4.) - row.top()),
                    cx,
                );
            });
        });
        settle(visual);

        let header = visual
            .debug_bounds("git-editor-file-header:symbols.txt")
            .unwrap();
        assert_eq!(header.top(), viewport.top());
        let requests = Rc::new(Cell::new(0));
        let advance_hover = |visual: &mut VisualTestContext| {
            for millis in [150, 151] {
                settle(visual);
                visual
                    .executor()
                    .advance_clock(Duration::from_millis(millis));
            }
            settle(visual);
        };
        let mut wheel_position = header.center();
        for (editor, prefix) in [(&modified, "new"), (&original, "old")]
            .into_iter()
            .take(if split { 2 } else { 1 })
        {
            visual.update(|_, cx| {
                editor.update(cx, |state, cx| {
                    state.lsp_mut().hover_provider = Some(Rc::new(Documentation(requests.clone())));
                    cx.notify();
                });
            });
            let symbol = |visual: &mut VisualTestContext, line| {
                let name = format!("{prefix}_symbol_{line:03}");
                visual.update(|_, cx| {
                    let state = editor.read(cx);
                    let offset = state.text().to_string().find(&name).unwrap();
                    state
                        .range_to_bounds(&(offset..offset + name.len()))
                        .unwrap()
                })
            };
            let covered = symbol(visual, 24).center();
            let exposed = symbol(visual, 26).center();
            assert!(header.contains(&covered));
            assert!(exposed.y > header.bottom());
            wheel_position = covered;
            let before = requests.get();
            visual.simulate_mouse_move(covered, None, Modifiers::default());
            advance_hover(visual);
            assert_eq!(requests.get(), before);
            assert!(visual.debug_bounds("hover-markdown").is_none());

            let caret = visual.update(|_, cx| editor.read(cx).cursor());
            visual.simulate_click(covered, Modifiers::default());
            assert_eq!(visual.update(|_, cx| editor.read(cx).cursor()), caret);

            visual.simulate_mouse_move(exposed, None, Modifiers::default());
            advance_hover(visual);
            assert_eq!(requests.get(), before + 1);
            let docs = visual.debug_bounds("hover-markdown").unwrap();
            assert!(docs.top() >= header.bottom());
            assert!(docs.bottom() <= viewport.bottom());
            visual.simulate_mouse_move(
                point(viewport.right() - px(2.), header.center().y),
                None,
                Modifiers::default(),
            );
            settle(visual);
        }

        let before = visual.update(|_, cx| modified.read(cx).scroll_offset().y);
        visual.simulate_event(ScrollEvent {
            position: wheel_position,
            delta: ScrollDelta::Pixels(point(px(0.), px(-60.))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Pointer,
        });
        settle(visual);
        assert!(visual.update(|_, cx| modified.read(cx).scroll_offset().y) < before);
    }
}

#[::core::prelude::v1::test]
fn image_diff_thumbnails_only_scale_down_and_stay_centered() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir(&root).unwrap();
    setup(&root);
    let save = |path, width, height, color| {
        image::RgbImage::from_pixel(width, height, image::Rgb(color))
            .save(root.join(path))
            .unwrap();
    };
    save("wide.png", 24, 12, [35, 160, 150]);
    save("tall.png", 12, 24, [80, 168, 95]);
    command(&root, &["add", "."]);
    command(&root, &["commit", "-qm", "Small image"]);
    save("wide.png", 400, 200, [185, 90, 65]);
    save("tall.png", 200, 400, [59, 122, 208]);
    command(&root, &["commit", "-qam", "Wide image"]);

    let mut app = test_context();
    let (panel, visual) = open(&mut app, temp.path(), &root);
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            let oid = panel.history.as_ref().unwrap().head.clone().unwrap();
            panel.select_history_target(Some(&oid), window, cx);
        });
    });
    wait_for_review(visual, "committed image diff", |visual| {
        visual.update(|_, cx| {
            panel
                .read(cx)
                .review
                .as_ref()
                .is_some_and(|review| review.detail.comparison.commit_target().is_some())
        })
    });
    visual.update(|_, cx| panel.update(cx, |panel, cx| panel.toggle_single_file(cx)));
    for (width, scale) in [(1280., 1.), (520., 2.)] {
        visual.simulate_scale_factor_change(scale);
        visual.simulate_resize(size(px(width), px(760.)));
        for (path, sizes) in [
            (
                "wide.png",
                [
                    ("git-image-thumbnail:before:wide.png", 24., 12.),
                    ("git-image-thumbnail:after:wide.png", 400., 200.),
                ],
            ),
            (
                "tall.png",
                [
                    ("git-image-thumbnail:before:tall.png", 12., 24.),
                    ("git-image-thumbnail:after:tall.png", 200., 400.),
                ],
            ),
        ] {
            visual.update(|window, cx| {
                panel.update(cx, |panel, cx| {
                    let index = panel.review.as_ref().unwrap().by_path[path];
                    panel.reveal_file(index, true, window, cx);
                });
            });
            for (selector, w, h) in sizes {
                let mut painted = None;
                wait_for_review(visual, selector, |visual| {
                    let Some(logical) = visual.debug_bounds(selector) else {
                        return false;
                    };
                    let slot = logical.scale(scale);
                    painted = visual.update(|window, _| {
                        window.painted_images().iter().find_map(|image| {
                            let offset = image.bounds.center() - slot.center();
                            (offset.x.0.abs() < 1. && offset.y.0.abs() < 1.)
                                .then_some((slot, image.bounds))
                        })
                    });
                    painted.is_some()
                });
                let (slot, image) = painted.unwrap();
                let factor = scale.min(slot.size.width.0 / w).min(slot.size.height.0 / h);
                assert!((image.size.width.0 - w * factor).abs() < 1.);
                assert!((image.size.height.0 - h * factor).abs() < 1.);
            }
        }
    }
}

fn advance_scroll_frame(visual: &mut VisualTestContext, milliseconds: u64) {
    visual
        .executor()
        .advance_clock(Duration::from_millis(milliseconds));
    visual.update(|window, cx| {
        window.simulate_next_frame(cx);
        window.draw(cx).clear(cx);
    });
}

#[::core::prelude::v1::test]
fn upward_smooth_scroll_survives_patch_publication_above_viewport() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir(&root).unwrap();
    setup(&root);
    let make_lines = |prefix: &str, count: usize| -> String {
        (1..=count)
            .map(|line| format!("{prefix} line {line:03}\n"))
            .collect()
    };
    fs::write(root.join("a.txt"), make_lines("a-old", 60)).unwrap();
    fs::write(root.join("b.txt"), make_lines("b-old", 40)).unwrap();
    fs::write(root.join("c.txt"), make_lines("c-old", 80)).unwrap();
    command(&root, &["add", "."]);
    command(&root, &["commit", "-qm", "Initial"]);
    fs::write(root.join("a.txt"), make_lines("a-new", 60)).unwrap();
    fs::write(root.join("b.txt"), make_lines("b-new", 40)).unwrap();
    let mut c_new = make_lines("c-old", 80);
    c_new = c_new
        .replace("c-old line 005\n", "c-new line 005\n")
        .replace("c-old line 020\n", "c-new line 020\n");
    fs::write(root.join("c.txt"), c_new).unwrap();

    let mut cx = test_context();
    cx.update(|cx| {
        cx.set_smooth_scrolling(true);
        cx.set_reduce_motion(false);
    });
    let (panel, visual) = open(&mut cx, temp.path(), &root);
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.load_review(Selection::Worktree(Mode::Unstaged), false, window, cx);
            cx.notify();
        });
    });
    wait_for_review(visual, "all three patches ready", |visual| {
        visual.update(|_, cx| {
            panel.read(cx).review.as_ref().is_some_and(|review| {
                review.detail.files.len() == 3
                    && review
                        .patches
                        .iter()
                        .all(|state| matches!(state, PatchState::Ready))
            })
        })
    });

    let c_ix = visual.update(|_, cx| panel.read(cx).review.as_ref().unwrap().by_path["c.txt"]);
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.reload_patch(c_ix, true, window, cx);
        });
    });
    wait_for_review(visual, "c.txt fold row after context expansion", |visual| {
        visual.update(|_, cx| {
            let panel = panel.read(cx);
            panel
                .review
                .as_ref()
                .is_some_and(|review| matches!(review.patches[c_ix], PatchState::Ready))
                && panel
                    .diff
                    .read(cx)
                    .editor_rows()
                    .any(|row| matches!(row, gpui_component::diff::DiffEditorRow::Fold(..)))
        })
    });

    // Scroll so c.txt's fold/second hunk is visible and a.txt is well above the viewport.
    let target = DiffLinePosition::new("c.txt", DiffSide::Modified, 20);
    let (a_ix, a_patch) = visual.update(|_, cx| {
        let panel_ref = panel.read(cx);
        let review = panel_ref.review.as_ref().unwrap();
        let a_ix = review.by_path["a.txt"];
        let a_patch = super::model::review_patch(
            &panel_ref.backend,
            &review.detail,
            &review.detail.files[a_ix],
            3,
            false,
            None,
        )
        .unwrap();
        (a_ix, a_patch)
    });
    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.diff.update(cx, |diff, cx| {
                diff.scroll_to_line(target.clone(), cx);
            });
        });
    });
    settle(visual);

    // Replace a.txt with a Pending placeholder while keeping c.txt in view.
    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            let review = panel.review.as_mut().unwrap();
            let placeholder = git::placeholder(&review.detail.files[a_ix], "").unwrap();
            review.patches[a_ix] = PatchState::Pending;
            review.documents[a_ix] = placeholder.clone();
            review.patch_display[a_ix] = PatchDisplay::default();
            panel.loader.patch_loading = [true, true];
            panel
                .diff
                .update(cx, |diff, cx| diff.replace_file(placeholder, cx));
            panel.editor.restore_viewport();
        });
    });
    settle(visual);

    // Position the fold row near the top of the viewport.
    visual.update(|_, cx| {
        let panel_ref = panel.read(cx);
        let fold_row = panel_ref
            .diff
            .read(cx)
            .editor_rows()
            .position(|row| matches!(row, gpui_component::diff::DiffEditorRow::Fold(..)))
            .expect("c.txt should have a fold row between hunks");
        panel_ref
            .editor
            .modified_state()
            .clone()
            .update(cx, |editor, cx| {
                editor.scroll_to_projected_line(fold_row, px(0.), cx);
            });
    });
    settle(visual);

    let line_65_y = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| {
            panel
                .read(cx)
                .review_source_bounds(&target, cx)
                .expect("line 65 should be visible in c.txt")
                .top()
        })
    };
    let y0 = line_65_y(visual);
    let viewport = visual.debug_bounds("git-diff-editor").unwrap();

    // Start an upward smooth wheel scroll.
    visual.simulate_event(ScrollEvent {
        position: viewport.center(),
        delta: ScrollDelta::Lines(point(0., 8.)),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    });
    advance_scroll_frame(visual, 16);
    let y1 = line_65_y(visual);
    assert!(
        y1 > y0,
        "upward wheel scroll should move c.txt downward on screen: y0={y0:?}, y1={y1:?}"
    );

    // Publish a.txt's multi-line patch above the viewport while wheel animation is in flight.
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.publish_patch(a_ix, Ok(a_patch), window, cx);
        });
    });

    let mut prev_y = y1;
    for frame in 0..12 {
        advance_scroll_frame(visual, 16);
        let y = line_65_y(visual);
        assert!(
            y >= prev_y - px(0.5),
            "frame {frame}: upward scroll snapped backward after patch publication: prev={prev_y:?}, cur={y:?}"
        );
        prev_y = y;
    }
    assert!(
        prev_y - y1 > px(20.),
        "wheel momentum was lost after patch publication: y1={y1:?}, final={prev_y:?}"
    );
}

#[::core::prelude::v1::test]
fn scrolling_up_into_pending_file_expands_upward_without_jumping() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir(&root).unwrap();
    setup(&root);
    let make_lines = |prefix: &str, count: usize| -> String {
        (1..=count)
            .map(|line| format!("{prefix} line {line:03}\n"))
            .collect()
    };
    fs::write(root.join("first.txt"), make_lines("first-old", 40)).unwrap();
    fs::write(root.join("second.txt"), make_lines("second-old", 40)).unwrap();
    command(&root, &["add", "."]);
    command(&root, &["commit", "-qm", "Initial"]);
    fs::write(root.join("first.txt"), make_lines("first-new", 40)).unwrap();
    fs::write(root.join("second.txt"), make_lines("second-new", 40)).unwrap();

    let mut cx = test_context();
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, visual) = open(&mut cx, temp.path(), &root);
    wait_for_review(visual, "both patches ready", |visual| {
        visual.update(|_, cx| {
            panel.read(cx).review.as_ref().is_some_and(|review| {
                review.detail.files.len() == 2
                    && review
                        .patches
                        .iter()
                        .all(|state| matches!(state, PatchState::Ready))
            })
        })
    });

    let first_ix =
        visual.update(|_, cx| panel.read(cx).review.as_ref().unwrap().by_path["first.txt"]);

    // Test both Pending and Loading (real start_patch_job sets Loading before publish_patch).
    for use_loading in [false, true] {
        let first_patch = visual.update(|_, cx| {
            let panel_ref = panel.read(cx);
            let review = panel_ref.review.as_ref().unwrap();
            super::model::review_patch(
                &panel_ref.backend,
                &review.detail,
                &review.detail.files[first_ix],
                3,
                false,
                None,
            )
            .unwrap()
        });

        // Reset first.txt to placeholder and scroll so first.txt's header/notice is at
        // the top of the viewport while second.txt's header is visible below it.
        visual.update(|_, cx| {
            panel.update(cx, |panel, cx| {
                let review = panel.review.as_mut().unwrap();
                let placeholder = git::placeholder(&review.detail.files[first_ix], "").unwrap();
                review.patches[first_ix] = if use_loading {
                    PatchState::Loading
                } else {
                    PatchState::Pending
                };
                review.documents[first_ix] = placeholder.clone();
                review.patch_display[first_ix] = PatchDisplay::default();
                panel.loader.patch_loading = [true, true];
                panel
                    .diff
                    .update(cx, |diff, cx| diff.replace_file(placeholder, cx));
                panel.editor.restore_viewport();
            });
        });
        settle(visual);
        visual.update(|_, cx| {
            let panel_ref = panel.read(cx);
            let first_header_row = panel_ref
                .diff
                .read(cx)
                .editor_rows()
                .position(|row| matches!(row, gpui_component::diff::DiffEditorRow::File(path) if path.as_str() == "first.txt"))
                .unwrap();
            panel_ref
                .editor
                .modified_state()
                .clone()
                .update(cx, |editor, cx| {
                    editor.scroll_to_projected_line(first_header_row, px(0.), cx);
                });
        });
        settle(visual);

        let second_top_before = visual
            .debug_bounds("git-editor-file-header:second.txt")
            .expect("second.txt header should be visible below pending first.txt")
            .top();

        visual.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.publish_patch(first_ix, Ok(first_patch), window, cx);
            });
        });
        settle(visual);

        let second_top_after = visual
            .debug_bounds("git-editor-file-header:second.txt")
            .expect("second.txt header should remain anchored in the viewport")
            .top();
        assert!(
            (second_top_after - second_top_before).abs() <= px(1.),
            "placeholder expansion (use_loading={use_loading}) should keep second.txt header in place: before={second_top_before:?}, after={second_top_after:?}"
        );
    }
}

#[::core::prelude::v1::test]
fn split_diff_column_handoff_cancels_opposing_wheel_scroll() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir(&root).unwrap();
    setup(&root);
    let make_lines = |prefix: &str, count: usize| -> String {
        (1..=count)
            .map(|line| format!("{prefix} line {line:03}\n"))
            .collect()
    };
    fs::write(root.join("split.txt"), make_lines("old", 160)).unwrap();
    command(&root, &["add", "."]);
    command(&root, &["commit", "-qm", "Initial"]);
    fs::write(root.join("split.txt"), make_lines("new", 160)).unwrap();

    let mut cx = test_context();
    cx.update(|cx| {
        cx.set_smooth_scrolling(true);
        cx.set_reduce_motion(false);
    });
    let (panel, visual) = open(&mut cx, temp.path(), &root);
    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.layout.split = true;
            cx.notify();
        });
    });
    wait_for_review(visual, "split diff ready", |visual| {
        visual.update(|_, cx| {
            let panel = panel.read(cx);
            panel.diff.read(cx).mode() == DiffMode::Split
                && panel.review.as_ref().is_some_and(|review| {
                    review
                        .patches
                        .iter()
                        .all(|state| matches!(state, PatchState::Ready))
                })
        })
    });

    let viewport = visual.debug_bounds("git-diff-editor").unwrap();
    let left_pos = point(
        viewport.left() + viewport.size.width * 0.25,
        viewport.center().y,
    );
    let right_pos = point(
        viewport.left() + viewport.size.width * 0.75,
        viewport.center().y,
    );

    // Move down first so there is room to scroll back up.
    visual.update(|_, cx| {
        let (original, modified) = {
            let panel_ref = panel.read(cx);
            (
                panel_ref.editor.original_state().clone(),
                panel_ref.editor.modified_state().clone(),
            )
        };
        for editor in [original, modified] {
            editor.update(cx, |editor, cx| {
                editor.set_scroll_offset(point(px(0.), px(-600.)), cx);
            });
        }
    });
    settle(visual);

    // Start a strong downward wheel scroll on the left column.
    visual.simulate_event(ScrollEvent {
        position: left_pos,
        delta: ScrollDelta::Lines(point(0., -10.)),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    });
    advance_scroll_frame(visual, 16);

    let offsets = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| {
            let editor = &panel.read(cx).editor;
            (
                editor.original_state().read(cx).scroll_offset().y,
                editor.modified_state().read(cx).scroll_offset().y,
            )
        })
    };
    let (left_before_handoff, right_before_handoff) = offsets(visual);
    assert!(
        left_before_handoff < px(-600.),
        "left column should have started scrolling down: {left_before_handoff:?}"
    );

    // Switch immediately to the right column and scroll upward.
    visual.simulate_event(ScrollEvent {
        position: right_pos,
        delta: ScrollDelta::Lines(point(0., 8.)),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    });
    for _ in 0..16 {
        advance_scroll_frame(visual, 16);
    }

    let (left_after, right_after) = offsets(visual);
    assert!(
        right_after > right_before_handoff + px(20.),
        "right column should scroll upward cleanly after handoff: before={right_before_handoff:?}, after={right_after:?}"
    );
    assert!(
        left_after > left_before_handoff + px(20.),
        "left column should follow upward instead of pulling the right column back down: before={left_before_handoff:?}, after={left_after:?}"
    );
}

#[::core::prelude::v1::test]
fn upward_diff_scroll_updates_changed_tree_position_including_top() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir(&root).unwrap();
    setup(&root);
    let make_lines = |prefix: &str, count: usize| -> String {
        (1..=count)
            .map(|line| format!("{prefix} line {line:03}\n"))
            .collect()
    };
    for i in 0..45 {
        fs::write(
            root.join(format!("file_{i:02}.txt")),
            make_lines(&format!("old_{i:02}"), 15),
        )
        .unwrap();
    }
    command(&root, &["add", "."]);
    command(&root, &["commit", "-qm", "Initial"]);
    for i in 0..45 {
        fs::write(
            root.join(format!("file_{i:02}.txt")),
            make_lines(&format!("new_{i:02}"), 15),
        )
        .unwrap();
    }

    let mut cx = test_context();
    cx.update(|cx| {
        cx.set_smooth_scrolling(true);
        cx.set_reduce_motion(false);
    });
    let (panel, visual) = open(&mut cx, temp.path(), &root);
    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.layout.show_tree = true;
            cx.notify();
        });
    });
    wait_for_review(visual, "all 45 files ready", |visual| {
        visual.update(|_, cx| {
            panel
                .read(cx)
                .review
                .as_ref()
                .is_some_and(|review| review.detail.files.len() == 45)
        })
    });

    let tree_offset_y = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| panel.read(cx).tree_scroll.0.borrow().base_handle.offset().y)
    };

    // Reveal the last file so the right-hand changed tree scrolls down near the bottom.
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            let ix = panel.review.as_ref().unwrap().by_path["file_44.txt"];
            panel.reveal_file(ix, false, window, cx);
        });
    });
    wait_for_review(
        visual,
        "file_44.txt ready and tree scrolled down",
        |visual| {
            visual.update(|_, cx| {
                let panel = panel.read(cx);
                let ix = panel.review.as_ref().unwrap().by_path["file_44.txt"];
                panel.active_file(cx) == Some(ix)
                    && matches!(
                        panel.review.as_ref().unwrap().patches[ix],
                        PatchState::Ready
                    )
                    && panel.tree_scroll.0.borrow().base_handle.offset().y < px(-100.)
            })
        },
    );
    let tree_at_44 = tree_offset_y(visual);

    // Put file_36.txt back into Pending and publish it mid-scroll to exercise concurrent
    // patch publication + upward wheel scrolling.
    let (ix_36, patch_36) = visual.update(|_, cx| {
        let panel_ref = panel.read(cx);
        let review = panel_ref.review.as_ref().unwrap();
        let ix = review.by_path["file_36.txt"];
        let patch = super::model::review_patch(
            &panel_ref.backend,
            &review.detail,
            &review.detail.files[ix],
            3,
            false,
            None,
        )
        .unwrap();
        (ix, patch)
    });
    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            let review = panel.review.as_mut().unwrap();
            let placeholder = git::placeholder(&review.detail.files[ix_36], "").unwrap();
            review.patches[ix_36] = PatchState::Pending;
            review.documents[ix_36] = placeholder.clone();
            review.patch_display[ix_36] = PatchDisplay::default();
            panel
                .diff
                .update(cx, |diff, cx| diff.replace_file(placeholder, cx));
            panel.editor.restore_viewport();
        });
    });
    settle(visual);

    let mut patch_36 = Some(patch_36);
    let viewport = visual.debug_bounds("git-diff-editor").unwrap();
    for step in 0..45 {
        visual.simulate_event(ScrollEvent {
            position: viewport.center(),
            delta: ScrollDelta::Lines(point(0., 16.)),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Pointer,
        });
        advance_scroll_frame(visual, 16);
        if step == 2 {
            let patch = patch_36.take().unwrap();
            visual.update(|window, cx| {
                panel.update(cx, |panel, cx| {
                    panel.publish_patch(ix_36, Ok(patch), window, cx);
                });
            });
        }
    }
    settle(visual);

    let (active_mid, ix_30) = visual.update(|_, cx| {
        let panel = panel.read(cx);
        (
            panel.active_file(cx),
            panel.review.as_ref().unwrap().by_path["file_30.txt"],
        )
    });
    assert!(
        active_mid.is_some_and(|ix| ix < ix_30),
        "upward diff scroll should advance active_file above file_30.txt ({ix_30}): {active_mid:?}"
    );
    let tree_mid = tree_offset_y(visual);
    assert!(
        tree_mid > tree_at_44,
        "right-hand tree should scroll upward when diff scrolls up: at_44={tree_at_44:?}, mid={tree_mid:?}"
    );

    // Scroll all the way back to the top (Preamble) and verify the tree also returns to row 0.
    for _ in 0..30 {
        visual.simulate_event(ScrollEvent {
            position: viewport.center(),
            delta: ScrollDelta::Lines(point(0., 40.)),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Pointer,
        });
        advance_scroll_frame(visual, 16);
    }
    settle(visual);

    visual.update(|_, cx| {
        let panel = panel.read(cx);
        assert_eq!(panel.active_file(cx), None);
        assert_eq!(
            panel.tree_scroll.0.borrow().base_handle.offset().y,
            px(0.),
            "right-hand tree should return to top when diff reaches Preamble"
        );
    });
}

#[::core::prelude::v1::test]
fn tree_click_then_mouse_or_scrollbar_scroll_keeps_tree_in_sync() {
    use gpui::MouseButton;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir(&root).unwrap();
    setup(&root);
    let make_lines = |prefix: &str, count: usize| -> String {
        (1..=count)
            .map(|line| format!("{prefix} line {line:03}\n"))
            .collect()
    };
    for i in 0..45 {
        fs::write(
            root.join(format!("file_{i:02}.txt")),
            make_lines(&format!("old_{i:02}"), 10),
        )
        .unwrap();
    }
    command(&root, &["add", "."]);
    command(&root, &["commit", "-qm", "Initial"]);
    for i in 0..45 {
        fs::write(
            root.join(format!("file_{i:02}.txt")),
            make_lines(&format!("new_{i:02}"), 10),
        )
        .unwrap();
    }

    let mut cx = test_context();
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, visual) = open(&mut cx, temp.path(), &root);
    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.layout.show_tree = true;
            cx.notify();
        });
    });
    wait_for_review(visual, "all 45 files ready", |visual| {
        visual.update(|_, cx| {
            panel
                .read(cx)
                .review
                .as_ref()
                .is_some_and(|review| review.detail.files.len() == 45)
        })
    });

    // Reveal the last file (which may clamp before reaching the very top of the viewport),
    // and ensure pending_file_reveal clears cleanly instead of getting stuck.
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            let ix = panel.review.as_ref().unwrap().by_path["file_44.txt"];
            panel.reveal_file(ix, false, window, cx);
        });
    });
    wait_for_review(
        visual,
        "bottom-clamped pending_file_reveal clears",
        |visual| {
            visual.update(|_, cx| {
                let panel = panel.read(cx);
                let ix = panel.review.as_ref().unwrap().by_path["file_44.txt"];
                panel.pending_file_reveal.is_none()
                    && matches!(
                        panel.review.as_ref().unwrap().patches[ix],
                        PatchState::Ready
                    )
            })
        },
    );
    let tree_at_bottom =
        visual.update(|_, cx| panel.read(cx).tree_scroll.0.borrow().base_handle.offset().y);
    assert!(tree_at_bottom < px(-100.));

    // Click an upper file to start a reveal, then interrupt it with a left-mouse interaction
    // (such as grabbing the diff scrollbar) and scroll to file_10.txt.
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            let ix = panel.review.as_ref().unwrap().by_path["file_30.txt"];
            panel.reveal_file(ix, true, window, cx);
        });
    });
    let viewport = visual.debug_bounds("git-diff-editor").unwrap();
    visual.simulate_mouse_down(
        point(viewport.right() - px(4.), viewport.center().y),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.simulate_mouse_up(
        point(viewport.right() - px(4.), viewport.center().y),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.update(|_, cx| {
        assert!(panel.read(cx).pending_file_reveal.is_none());
    });

    // Simulate scrollbar/direct offset scrolling up to file_10.txt without Wheel/ScrollEvent.
    visual.update(|_, cx| {
        let modified = panel.read(cx).editor.modified_state().clone();
        let row = panel
            .read(cx)
            .diff
            .read(cx)
            .editor_rows()
            .position(|row| matches!(row, gpui_component::diff::DiffEditorRow::File(path) if path.as_str() == "file_10.txt"))
            .unwrap();
        modified.update(cx, |editor, cx| {
            editor.scroll_to_projected_line(row, px(0.), cx);
        });
    });
    settle(visual);

    visual.update(|_, cx| {
        let panel = panel.read(cx);
        let ix_10 = panel.review.as_ref().unwrap().by_path["file_10.txt"];
        assert_eq!(panel.active_file(cx), Some(ix_10));
        let tree_y = panel.tree_scroll.0.borrow().base_handle.offset().y;
        assert!(
            tree_y > tree_at_bottom,
            "right-hand tree should scroll upward to match file_10.txt: bottom={tree_at_bottom:?}, current={tree_y:?}"
        );
    });
}

#[::core::prelude::v1::test]
fn scrolling_up_with_multiple_pending_placeholders_keeps_loaded_file_anchored() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir(&root).unwrap();
    setup(&root);
    let make_lines = |prefix: &str, count: usize| -> String {
        (1..=count)
            .map(|line| format!("{prefix} line {line:03}\n"))
            .collect()
    };
    fs::write(root.join("a.txt"), make_lines("a-old", 40)).unwrap();
    fs::write(root.join("b.txt"), make_lines("b-old", 40)).unwrap();
    fs::write(root.join("c.txt"), make_lines("c-old", 40)).unwrap();
    command(&root, &["add", "."]);
    command(&root, &["commit", "-qm", "Initial"]);
    fs::write(root.join("a.txt"), make_lines("a-new", 40)).unwrap();
    fs::write(root.join("b.txt"), make_lines("b-new", 40)).unwrap();
    fs::write(root.join("c.txt"), make_lines("c-new", 40)).unwrap();

    let mut cx = test_context();
    cx.update(|cx| {
        cx.set_smooth_scrolling(true);
        cx.set_reduce_motion(false);
    });
    let (panel, visual) = open(&mut cx, temp.path(), &root);
    wait_for_review(visual, "all three patches ready", |visual| {
        visual.update(|_, cx| {
            panel.read(cx).review.as_ref().is_some_and(|review| {
                review.detail.files.len() == 3
                    && review
                        .patches
                        .iter()
                        .all(|state| matches!(state, PatchState::Ready))
            })
        })
    });

    let (a_ix, b_ix, b_patch) = visual.update(|_, cx| {
        let panel_ref = panel.read(cx);
        let review = panel_ref.review.as_ref().unwrap();
        let a_ix = review.by_path["a.txt"];
        let b_ix = review.by_path["b.txt"];
        let b_patch = super::model::review_patch(
            &panel_ref.backend,
            &review.detail,
            &review.detail.files[b_ix],
            3,
            false,
            None,
        )
        .unwrap();
        (a_ix, b_ix, b_patch)
    });

    // Put [Pending a.txt (top), Loading b.txt, Loaded c.txt] in the viewport.
    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            let review = panel.review.as_mut().unwrap();
            let a_placeholder = git::placeholder(&review.detail.files[a_ix], "").unwrap();
            let b_placeholder = git::placeholder(&review.detail.files[b_ix], "").unwrap();
            review.patches[a_ix] = PatchState::Pending;
            review.pending_assets.remove(&a_ix);
            review.documents[a_ix] = a_placeholder.clone();
            review.patch_display[a_ix] = PatchDisplay::default();
            review.patches[b_ix] = PatchState::Loading;
            review.pending_assets.remove(&b_ix);
            review.documents[b_ix] = b_placeholder.clone();
            review.patch_display[b_ix] = PatchDisplay::default();
            panel.loader.patch_loading = [true, true];
            panel.diff.update(cx, |diff, cx| {
                diff.replace_files([a_placeholder, b_placeholder], cx);
            });
            panel.editor.restore_viewport();
        });
    });
    settle(visual);
    visual.update(|_, cx| {
        let panel_ref = panel.read(cx);
        let a_header_row = panel_ref
            .diff
            .read(cx)
            .editor_rows()
            .position(|row| {
                matches!(row, gpui_component::diff::DiffEditorRow::File(path) if path.as_str() == "a.txt")
            })
            .unwrap();
        panel_ref
            .editor
            .modified_state()
            .clone()
            .update(cx, |editor, cx| {
                editor.scroll_to_projected_line(a_header_row, px(0.), cx);
            });
    });
    settle(visual);

    // Record upward scroll direction via a real ScrollEvent.
    let viewport = visual.debug_bounds("git-diff-editor").unwrap();
    visual.simulate_event(ScrollEvent {
        position: viewport.center(),
        delta: ScrollDelta::Lines(point(0., 2.)),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    });
    advance_scroll_frame(visual, 16);

    let c_top_before = visual
        .debug_bounds("git-editor-file-header:c.txt")
        .expect("c.txt header should be visible below pending a.txt and loading b.txt")
        .top();

    // Publish b.txt while a.txt (not b.txt) is at the top of the viewport.
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.publish_patch(b_ix, Ok(b_patch), window, cx);
        });
    });
    settle(visual);

    let c_top_after = visual
        .debug_bounds("git-editor-file-header:c.txt")
        .expect("c.txt header should stay anchored in the viewport")
        .top();
    assert!(
        (c_top_after - c_top_before).abs() <= px(1.),
        "expanding b.txt below pending a.txt while scrolling up must keep loaded c.txt anchored: before={c_top_before:?}, after={c_top_after:?}"
    );
}

#[::core::prelude::v1::test]
fn pending_notice_height_stable_when_active_file_moves() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir(&root).unwrap();
    setup(&root);
    let make_lines = |prefix: &str, count: usize| -> String {
        (1..=count)
            .map(|line| format!("{prefix} line {line:03}\n"))
            .collect()
    };
    for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        fs::write(root.join(name), make_lines(name, 20)).unwrap();
    }
    command(&root, &["add", "."]);
    command(&root, &["commit", "-qm", "Initial"]);
    for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        fs::write(root.join(name), make_lines(&format!("{name}-new"), 20)).unwrap();
    }

    let mut cx = test_context();
    cx.update(|cx| cx.set_reduce_motion(true));
    let (panel, visual) = open(&mut cx, temp.path(), &root);
    wait_for_review(visual, "all four patches ready", |visual| {
        visual.update(|_, cx| {
            panel.read(cx).review.as_ref().is_some_and(|review| {
                review.detail.files.len() == 4
                    && review
                        .patches
                        .iter()
                        .all(|state| matches!(state, PatchState::Ready))
            })
        })
    });

    // Replace a/b/c with unloaded placeholders and keep d.txt loaded.
    let indices = visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            let review = panel.review.as_mut().unwrap();
            let placeholders: Vec<_> = ["a.txt", "b.txt", "c.txt"]
                .into_iter()
                .map(|name| {
                    let ix = review.by_path[name];
                    let placeholder = git::placeholder(&review.detail.files[ix], "").unwrap();
                    review.patches[ix] = PatchState::Pending;
                    review.pending_assets.remove(&ix);
                    review.documents[ix] = placeholder.clone();
                    review.patch_display[ix] = PatchDisplay::default();
                    placeholder
                })
                .collect();
            let indices = [
                review.by_path["a.txt"],
                review.by_path["b.txt"],
                review.by_path["c.txt"],
            ];
            review.active = Some(indices[0]);
            panel.loader.patch_loading = [true, true];
            panel
                .diff
                .update(cx, |diff, cx| diff.replace_files(placeholders, cx));
            panel.editor.restore_viewport();
            indices
        })
    });
    settle(visual);
    visual.update(|_, cx| {
        let panel_ref = panel.read(cx);
        let a_row = panel_ref
            .diff
            .read(cx)
            .editor_rows()
            .position(|row| {
                matches!(row, gpui_component::diff::DiffEditorRow::File(path) if path.as_str() == "a.txt")
            })
            .unwrap();
        panel_ref
            .editor
            .modified_state()
            .clone()
            .update(cx, |editor, cx| {
                editor.scroll_to_projected_line(a_row, px(0.), cx);
            });
    });
    settle(visual);

    let baseline = visual
        .debug_bounds("git-editor-file-header:d.txt")
        .expect("d.txt header should be visible below unloaded placeholders")
        .top();

    for &ix in &indices[1..] {
        visual.update(|_, cx| {
            panel.update(cx, |panel, cx| {
                panel.review.as_mut().unwrap().active = Some(ix);
                App::notify(cx, panel.review_pane.entity_id());
                cx.notify();
            });
        });
        settle(visual);
        let current = visual
            .debug_bounds("git-editor-file-header:d.txt")
            .expect("d.txt header should remain visible")
            .top();
        assert!(
            (current - baseline).abs() <= px(0.5),
            "moving active_file to placeholder index {ix} shifted d.txt header: baseline={baseline:?}, current={current:?}"
        );
    }
}

#[::core::prelude::v1::test]
fn upward_smooth_scroll_from_last_file_bottom_with_real_loading_and_soft_wrap() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir(&root).unwrap();
    setup(&root);
    let long_doc = |prefix: &str, lines: usize| -> String {
        (1..=lines)
            .map(|line| {
                format!(
                    "{prefix} line {line:03}: this is a deliberately long markdown paragraph sentence designed to soft wrap across multiple display rows in the git diff view.\n"
                )
            })
            .collect()
    };
    let short_tail = |prefix: &str, lines: usize| -> String {
        (1..=lines)
            .map(|line| format!("pub fn {prefix}_{line}() -> usize {{\t{line} }}\n"))
            .collect()
    };
    for i in 0..16 {
        fs::write(
            root.join(format!("docs_{i:02}.md")),
            long_doc(&format!("old-{i:02}"), 100),
        )
        .unwrap();
    }
    for i in 0..4 {
        fs::write(
            root.join(format!("tail_{i:02}.rs")),
            short_tail(&format!("old_{i:02}"), 6),
        )
        .unwrap();
    }
    command(&root, &["add", "."]);
    command(&root, &["commit", "-qm", "Initial"]);
    for i in 0..16 {
        fs::write(
            root.join(format!("docs_{i:02}.md")),
            long_doc(&format!("new-{i:02}"), 100),
        )
        .unwrap();
    }
    for i in 0..4 {
        fs::write(
            root.join(format!("tail_{i:02}.rs")),
            short_tail(&format!("new_{i:02}"), 6),
        )
        .unwrap();
    }

    let mut cx = test_context();
    cx.update(|cx| {
        cx.set_smooth_scrolling(true);
        cx.set_reduce_motion(false);
    });
    let (panel, visual) = open(&mut cx, temp.path(), &root);
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.layout.split = false;
            panel.layout.wrap = true;
            panel.loader.review_read_delay = Duration::from_millis(25);
            panel.load_review(Selection::Worktree(Mode::Unstaged), false, window, cx);
            cx.notify();
        });
    });
    wait_for_review(visual, "review files loaded", |visual| {
        visual.update(|_, cx| {
            panel
                .read(cx)
                .review
                .as_ref()
                .is_some_and(|review| review.detail.files.len() == 20)
        })
    });

    // Jump straight to the last file via the tree click entry point and wait for it to load
    // while leaving upper docs pending.
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.reveal_tree_file("tail_03.rs", window, cx);
        });
    });
    wait_for_review(visual, "last file ready", |visual| {
        visual.update(|_, cx| {
            let panel = panel.read(cx);
            let review = panel.review.as_ref().unwrap();
            let ix = review.by_path["tail_03.rs"];
            matches!(review.patches[ix], PatchState::Ready) && panel.pending_file_reveal.is_none()
        })
    });

    // Scroll to the very bottom of the diff view.
    let viewport = visual.debug_bounds("git-diff-editor").unwrap();
    visual.simulate_event(ScrollEvent {
        position: viewport.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-2000.))),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    });
    for _ in 0..8 {
        advance_scroll_frame(visual, 16);
    }

    let visible_headers = |visual: &mut VisualTestContext| -> Vec<(&'static str, Pixels)> {
        const SELECTORS: [(&str, &str); 20] = [
            ("docs_00.md", "git-editor-file-header:docs_00.md"),
            ("docs_01.md", "git-editor-file-header:docs_01.md"),
            ("docs_02.md", "git-editor-file-header:docs_02.md"),
            ("docs_03.md", "git-editor-file-header:docs_03.md"),
            ("docs_04.md", "git-editor-file-header:docs_04.md"),
            ("docs_05.md", "git-editor-file-header:docs_05.md"),
            ("docs_06.md", "git-editor-file-header:docs_06.md"),
            ("docs_07.md", "git-editor-file-header:docs_07.md"),
            ("docs_08.md", "git-editor-file-header:docs_08.md"),
            ("docs_09.md", "git-editor-file-header:docs_09.md"),
            ("docs_10.md", "git-editor-file-header:docs_10.md"),
            ("docs_11.md", "git-editor-file-header:docs_11.md"),
            ("docs_12.md", "git-editor-file-header:docs_12.md"),
            ("docs_13.md", "git-editor-file-header:docs_13.md"),
            ("docs_14.md", "git-editor-file-header:docs_14.md"),
            ("docs_15.md", "git-editor-file-header:docs_15.md"),
            ("tail_00.rs", "git-editor-file-header:tail_00.rs"),
            ("tail_01.rs", "git-editor-file-header:tail_01.rs"),
            ("tail_02.rs", "git-editor-file-header:tail_02.rs"),
            ("tail_03.rs", "git-editor-file-header:tail_03.rs"),
        ];
        let mut headers = Vec::new();
        for (path, selector) in SELECTORS {
            if let Some(bounds) = visual.debug_bounds(selector)
                && bounds.top() >= viewport.top()
                && bounds.top() < viewport.bottom()
            {
                headers.push((path, bounds.top()));
            }
        }
        headers
    };

    let mut prev_headers = visible_headers(visual);
    let start_top_file = visual.update(|_, cx| panel.read(cx).diff.read(cx).top_file().cloned());
    let unloaded_before_scroll = visual.update(|_, cx| {
        let panel = panel.read(cx);
        let review = panel.review.as_ref().unwrap();
        (0..16)
            .filter(|&i| {
                let ix = review.by_path[&format!("docs_{i:02}.md")];
                !matches!(review.patches[ix], PatchState::Ready)
            })
            .count()
    });
    assert!(
        unloaded_before_scroll > 0,
        "expected upper doc files to still be pending/loading before scrolling up"
    );

    // Drive continuous upward smooth wheel scrolling while patches (Loading -> Ready) and
    // progressive wrap batches finish asynchronously in the background.
    for frame in 0..50 {
        if frame < 40 && frame % 3 == 0 {
            visual.simulate_event(ScrollEvent {
                position: viewport.center(),
                delta: ScrollDelta::Lines(point(0., 5.)),
                modifiers: Modifiers::default(),
                touch_phase: TouchPhase::Moved,
                source: ScrollSource::Pointer,
            });
        }
        advance_scroll_frame(visual, 16);
        visual.run_until_parked();
        let cur_headers = visible_headers(visual);
        for (path, cur_y) in &cur_headers {
            if let Some((_, prev_y)) = prev_headers.iter().find(|(p, _)| p == path) {
                assert!(
                    *cur_y >= *prev_y - px(0.5),
                    "frame {frame}: upward scroll snapped backward on {path}: prev={prev_y:?}, cur={cur_y:?}"
                );
            }
        }
        prev_headers = cur_headers;
    }

    let end_top_file = visual.update(|_, cx| panel.read(cx).diff.read(cx).top_file().cloned());
    assert!(
        end_top_file
            .as_deref()
            .is_some_and(|path| path.starts_with("docs_") && path.ends_with(".md")),
        "upward smooth scroll should smoothly cross from tail_*.rs into docs_*.md: start={start_top_file:?}, end={end_top_file:?}"
    );
}

#[::core::prelude::v1::test]
fn review_summary_separates_tracked_and_untracked_totals() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir(&root).unwrap();
    setup(&root);
    fs::write(root.join("tracked.txt"), "one\ntwo\nthree\n").unwrap();
    fs::write(root.join("deleted.txt"), "gone1\ngone2\n").unwrap();
    command(&root, &["add", "."]);
    command(&root, &["commit", "-qm", "Initial"]);
    let head = String::from_utf8(
        Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_owned();

    fs::write(root.join("tracked.txt"), "one\ntwo changed\nthree\nfour\n").unwrap();
    fs::remove_file(root.join("deleted.txt")).unwrap();
    fs::write(root.join("untracked.txt"), "u1\nu2\nu3\nu4\nu5\n").unwrap();
    fs::write(root.join("untracked.bin"), b"\0binary").unwrap();

    let mut cx = test_context();
    let (panel, visual) = open(&mut cx, temp.path(), &root);
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.set_tree_visible(true, cx);
            panel.set_files_collapsed(true, cx);
            panel.load_review(Selection::Worktree(Mode::All), false, window, cx);
        });
    });
    for mode in [Mode::All, Mode::Unstaged] {
        visual.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.load_review(Selection::Worktree(mode), false, window, cx);
            });
        });
        wait_for_review(visual, "mixed worktree stats", |visual| {
            visual.update(|_, cx| {
                let panel = panel.read(cx);
                let Some(review) = &panel.review else {
                    return false;
                };
                !panel.detail_loading
                    && review.totals == (2, 3)
                    && review.untracked_totals == (5, 0)
            })
        });
        let metadata = visual.debug_bounds("git-review-metadata").unwrap();
        let diff_counts = visual.debug_bounds("git-review-diff-counts").unwrap();
        let untracked_counts = visual.debug_bounds("git-review-untracked-counts").unwrap();
        assert!(metadata.contains(&diff_counts.origin));
        assert!(diff_counts.right() <= metadata.right() + px(0.5));
        assert!(diff_counts.contains(&untracked_counts.origin));
        assert!(untracked_counts.right() <= diff_counts.right() + px(0.5));
    }

    // Loading the untracked file's patch preserves split totals without moving or double-counting.
    let tree_row = visual
        .debug_bounds("git-tree-row:file:untracked.txt")
        .unwrap();
    visual.simulate_click(tree_row.center(), Modifiers::default());
    wait_for_review(visual, "loaded untracked patch", |visual| {
        visual.update(|_, cx| {
            let review = panel.read(cx).review.as_ref().unwrap();
            matches!(
                review.patches[review.by_path["untracked.txt"]],
                PatchState::Ready
            )
        })
    });
    visual.update(|_, cx| {
        let review = panel.read(cx).review.as_ref().unwrap();
        assert_eq!(review.totals, (2, 3));
        assert_eq!(review.untracked_totals, (5, 0));
    });

    // Staged mode only includes tracked staged changes and hides the untracked indicator.
    command(&root, &["add", "tracked.txt"]);
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.load_review(Selection::Worktree(Mode::Staged), false, window, cx);
        });
    });
    wait_for_review(visual, "staged review stats", |visual| {
        visual.update(|_, cx| {
            let panel = panel.read(cx);
            let Some(review) = &panel.review else {
                return false;
            };
            !panel.detail_loading
                && review.detail.files.len() == 1
                && review.totals == (2, 1)
                && review.untracked_totals == (0, 0)
        })
    });
    assert!(visual.debug_bounds("git-review-diff-counts").is_none());
    assert!(visual.debug_bounds("git-review-untracked-counts").is_none());

    // Commit reviews never report untracked totals or render the untracked indicator.
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.load_review(Selection::Commit(head.clone(), None), false, window, cx);
        });
    });
    wait_for_review(visual, "commit review stats", |visual| {
        visual.update(|_, cx| {
            let panel = panel.read(cx);
            let Some(review) = &panel.review else {
                return false;
            };
            !panel.detail_loading && review.totals == (5, 0) && review.untracked_totals == (0, 0)
        })
    });
    assert!(visual.debug_bounds("git-review-diff-counts").is_none());
    assert!(visual.debug_bounds("git-review-untracked-counts").is_none());
}

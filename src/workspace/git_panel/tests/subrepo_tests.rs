use super::*;

fn init_test_repo(dir: &Path, file: &str, content: &str, message: &str) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-qb", "main"]);
    git(dir, &["config", "user.name", "Subrepo Author"]);
    git(dir, &["config", "user.email", "subrepo@example.invalid"]);
    git(dir, &["config", "commit.gpgSign", "false"]);
    fs::write(dir.join(file), content).unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-qm", message]);
}

#[::core::prelude::v1::test]
fn git_panel_hides_repo_picker_without_subrepos() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("solo");
    init_test_repo(&root, "main.rs", "fn main() {}\n", "solo initial");

    let store = Arc::new(Store::new(fixture.path().join("state")).unwrap());
    let platform = gpui_platform::current_platform(true);
    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        platform.text_system(),
    );
    cx.update(gpui_component::init);
    let config = crate::config::ConfigFile::load(Some(fixture.path().join("config.toml")));
    let (workspace, visual) = cx.add_window_view(|window, cx| {
        Workspace::with_config(store, config, WorkspaceView::Git, window, cx)
    });
    visual.simulate_resize(size(px(1400.), px(850.)));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_repository(Location { root, file: None }, window, cx);
        });
    });
    for _ in 0..8 {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }

    assert!(visual.debug_bounds("git-branch-picker").is_some());
    assert!(visual.debug_bounds("git-repo-picker-trigger").is_none());
    assert!(visual.debug_bounds("git-toolbar-repo-chip").is_none());
    visual.update(|_, cx| {
        assert!(workspace.read(cx).subrepos.is_empty());
    });
}

#[::core::prelude::v1::test]
fn git_panel_switches_subrepo_persists_picker_in_stashes_reflog_and_opens_prefixed_file() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("parent");
    init_test_repo(&root, "README.md", "parent\n", "parent initial");

    let sub_origin = fixture.path().join("sub-origin");
    init_test_repo(&sub_origin, "sub.rs", "pub fn sub() {}\n", "sub initial");
    git(
        &root,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            sub_origin.to_str().unwrap(),
            "vendor/sub",
        ],
    );
    git(&root, &["commit", "-qm", "add submodule"]);

    // Ignored plain nested repo with uncommitted modification.
    fs::write(root.join(".gitignore"), "packages/nested/\n").unwrap();
    git(&root, &["add", ".gitignore"]);
    git(&root, &["commit", "-qm", "ignore nested"]);
    let nested = root.join("packages/nested");
    init_test_repo(&nested, "lib.rs", "line 1\nline 2\n", "nested initial");
    fs::write(nested.join("lib.rs"), "line 1\nline 2 changed\n").unwrap();

    // Modify submodule so parent diff sees a submodule change.
    fs::write(root.join("vendor/sub/sub.rs"), "pub fn sub() { 1 }\n").unwrap();

    let store = Arc::new(Store::new(fixture.path().join("state")).unwrap());
    let platform = gpui_platform::current_platform(true);
    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        platform.text_system(),
    );
    cx.update(gpui_component::init);
    let config = crate::config::ConfigFile::load(Some(fixture.path().join("config.toml")));
    let (workspace, visual) = cx.add_window_view(|window, cx| {
        Workspace::with_config(store, config, WorkspaceView::Git, window, cx)
    });
    visual.simulate_resize(size(px(1400.), px(850.)));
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

    let settle = |visual: &mut VisualTestContext| {
        for _ in 0..8 {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
    };
    settle(visual);

    // Unified two-row picker must appear once subrepos are discovered.
    assert!(visual.debug_bounds("git-repo-picker-trigger").is_some());
    assert!(visual.debug_bounds("git-branch-picker").is_some());
    let panel = visual.update(|_, cx| workspace.read(cx).git.clone().unwrap());

    // Open the repo picker and verify section headers and items do not overlap vertically.
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.set_repo_picker_open(true, window, cx);
        });
    });
    settle(visual);
    let main_header = visual
        .debug_bounds("git-repo-section:main")
        .expect("main section header bounds");
    let main_item = visual
        .debug_bounds("git-repo-item:main")
        .expect("main repo item bounds");
    let sub_header = visual
        .debug_bounds("git-repo-section:submodules")
        .expect("submodules section header bounds");
    let sub_item = visual
        .debug_bounds("git-repo-item:vendor/sub")
        .expect("submodule item bounds");
    let nested_header = visual
        .debug_bounds("git-repo-section:nested")
        .expect("nested section header bounds");
    let nested_item = visual
        .debug_bounds("git-repo-item:packages/nested")
        .expect("nested repo item bounds");
    for (name, bounds) in [
        ("main_header", main_header),
        ("main_item", main_item),
        ("sub_header", sub_header),
        ("sub_item", sub_item),
        ("nested_header", nested_header),
        ("nested_item", nested_item),
    ] {
        assert!(
            bounds.size.height > px(0.),
            "{name} should have positive height, got {:?}",
            bounds.size.height
        );
    }
    assert!(main_header.bottom() <= main_item.top());
    assert!(main_item.bottom() <= sub_header.top());
    assert!(sub_header.bottom() <= sub_item.top());
    assert!(sub_item.bottom() <= nested_header.top());
    assert!(nested_header.bottom() <= nested_item.top());

    // Clicking outside the repo picker dismisses it automatically.
    let popup = visual
        .debug_bounds("git-repo-picker-popup")
        .expect("repo picker popup bounds");
    let outside = point(popup.right() + px(120.), popup.center().y);
    visual.simulate_mouse_down(outside, MouseButton::Left, Modifiers::none());
    visual.simulate_mouse_up(outside, MouseButton::Left, Modifiers::none());
    std::thread::sleep(Duration::from_millis(120));
    settle(visual);
    assert!(visual.debug_bounds("git-repo-picker-popup").is_none());

    // Switch to the ignored nested repo and verify its history + uncommitted diff are loaded.
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.select_subrepo(Some(PathBuf::from("packages/nested")), window, cx);
        });
    });
    settle(visual);
    visual.update(|_, cx| {
        let panel = panel.read(cx);
        assert_eq!(
            panel.active_subrepo.as_deref(),
            Some(Path::new("packages/nested"))
        );
        assert!(
            panel
                .commits
                .iter()
                .any(|commit| commit.subject == "nested initial")
        );
        let review = panel.review.as_ref().expect("nested worktree review");
        assert!(review.by_path.contains_key("lib.rs"));
        assert_eq!(
            panel.workspace_path("lib.rs"),
            PathBuf::from("packages/nested/lib.rs")
        );
    });

    // Staging inside the nested subrepo updates the nested repo's index without error.
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.stage_files(vec!["lib.rs".to_owned()], true, window, cx);
        });
    });
    settle(visual);
    let staged_output = String::from_utf8(
        Command::new("git")
            .arg("-C")
            .arg(&nested)
            .args(["diff", "--cached", "--name-only"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert_eq!(staged_output.trim(), "lib.rs");
    visual.update(|_, cx| {
        assert!(panel.read(cx).stage_error.is_none());
    });

    // Repo picker remains visible in Stashes and Reflog modes.
    for mode in [HistoryViewMode::Stashes, HistoryViewMode::Reflog] {
        visual.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.set_history_mode(mode, Some(window), cx);
            });
        });
        settle(visual);
        assert!(visual.debug_bounds("git-repo-picker-trigger").is_some());
    }
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.set_history_mode(HistoryViewMode::Commits, Some(window), cx);
        });
    });
    settle(visual);

    // Collapsed history pane shows the fallback toolbar repo chip.
    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.set_history_visible(false, cx);
        });
    });
    settle(visual);
    assert!(visual.debug_bounds("git-toolbar-repo-chip").is_some());

    // Opening a file from the nested subrepo opens the workspace-prefixed path in Editor.
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.open_diff_file_in_editor("lib.rs", window, cx);
        });
    });
    settle(visual);
    visual.update(|_, cx| {
        assert_eq!(workspace.read(cx).view, WorkspaceView::Editor);
        assert_eq!(
            workspace.read(cx).tabs.active(),
            Some(Path::new("packages/nested/lib.rs"))
        );
    });

    // Switch back to main repo.
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.set_history_visible(true, cx);
            panel.select_subrepo(None, window, cx);
        });
    });
    settle(visual);
    visual.update(|_, cx| {
        let panel = panel.read(cx);
        assert!(panel.active_subrepo.is_none());
        assert!(
            panel
                .commits
                .iter()
                .any(|commit| commit.subject == "ignore nested")
        );
    });
}

#[::core::prelude::v1::test]
fn editor_gutter_blame_and_tree_status_route_to_nested_subrepo() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("parent");
    init_test_repo(&root, "README.md", "parent\n", "parent initial");
    fs::write(root.join(".gitignore"), "packages/nested/\n").unwrap();
    git(&root, &["add", ".gitignore"]);
    git(&root, &["commit", "-qm", "ignore nested"]);

    let nested = root.join("packages/nested");
    init_test_repo(&nested, "lib.rs", "alpha\nbeta\n", "nested blame commit");
    fs::write(nested.join("lib.rs"), "alpha\nbeta modified\n").unwrap();

    let store = Arc::new(Store::new(fixture.path().join("state")).unwrap());
    let platform = gpui_platform::current_platform(true);
    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        platform.text_system(),
    );
    cx.update(gpui_component::init);
    let config = crate::config::ConfigFile::load(Some(fixture.path().join("config.toml")));
    let (workspace, visual) = cx.add_window_view(|window, cx| {
        Workspace::with_config(store, config, WorkspaceView::Editor, window, cx)
    });
    visual.simulate_resize(size(px(1400.), px(850.)));
    visual.update(|window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.open_repository(Location { root, file: None }, window, cx);
        });
    });
    let target = PathBuf::from("packages/nested/lib.rs");
    for _ in 0..8 {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    visual.update(|window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.open_file(target.clone(), true, window, cx);
        });
    });
    for _ in 0..12 {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }

    visual.update(|window, cx| {
        workspace.update(cx, |ws, cx| {
            let file = ws.files.get(&target).unwrap();
            file.editor.update(cx, |editor, cx| {
                editor.set_cursor_position(gpui_component::input::Position::new(0, 0), window, cx);
            });
            ws.refresh_editor_blame(window, cx);
        });
    });
    for _ in 0..12 {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }

    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        // File tree status includes the modified file inside the ignored nested repo and colors ancestors.
        let colors = crate::workspace::Palette::for_mode(cx.theme().mode);
        let file_entry = crate::repository::Entry {
            path: target.clone(),
            directory: false,
            symlink: false,
            broken_symlink: false,
            symlink_target: None,
            ignored: true,
        };
        let dir_entry = crate::repository::Entry {
            path: PathBuf::from("packages/nested"),
            directory: true,
            symlink: false,
            broken_symlink: false,
            symlink_target: None,
            ignored: true,
        };
        assert!(
            ws.tree
                .tree_status
                .decoration_color(&file_entry, colors, cx)
                .is_some(),
            "expected modified file inside nested repo to have tree status color"
        );
        assert!(
            ws.tree
                .tree_status
                .decoration_color(&dir_entry, colors, cx)
                .is_some(),
            "expected nested repo directory to have propagated tree status color"
        );

        // Editor Git state uses the subrepo diff and HEAD (not the parent repo).
        let file = ws.files.get(&target).expect("opened nested repo file");
        let changes = file
            .git
            .changes_for_test()
            .expect("editor git changes loaded from nested repo");
        assert!(
            !changes.layers.is_empty(),
            "expected diff layer for modified line"
        );
        let nested_head = String::from_utf8(
            Command::new("git")
                .arg("-C")
                .arg(&nested)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        let nested_head = nested_head.trim();
        assert_eq!(
            changes.version.head.as_deref(),
            Some(nested_head),
            "editor git changes must come from the nested repository HEAD"
        );
        let blame = file
            .git
            .blame_commit_for_test()
            .expect("inline blame should resolve for line 0 inside nested repo");
        assert_eq!(blame.oid, nested_head);
        assert_eq!(blame.subject, "nested blame commit");
    });
}

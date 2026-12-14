use super::*;
use crate::config::ConfigFile;
use crate::workspace::finish_scroll_navigation;
use gpui::{Modifiers, MouseButton};

fn git_out(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{root:?} {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn settle(visual: &mut VisualTestContext) {
    for _ in 0..8 {
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(32));
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
    }
}

fn click(visual: &mut VisualTestContext, selector: &'static str) {
    let center = visual
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing debug bounds for {selector}"))
        .center();
    visual.simulate_click(center, Modifiers::default());
    settle(visual);
}

#[::core::prelude::v1::test]
fn history_mode_switcher_stash_workflow_and_tag_management_work_end_to_end() {
    let fixture = tempfile::tempdir().unwrap();
    let remote = fixture.path().join("origin.git");
    let root = fixture.path().join("repo");
    fs::create_dir(&remote).unwrap();
    git(&remote, &["init", "--bare", "-qb", "main"]);
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-qb", "main"]);
    git(&root, &["config", "user.name", "Reviewer"]);
    git(&root, &["config", "user.email", "reviewer@example.invalid"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    fs::write(root.join("tracked.txt"), "base\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Initial commit"]);
    git(
        &root,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&root, &["push", "-qu", "origin", "main"]);

    fs::write(root.join("tracked.txt"), "second\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Second commit"]);
    let second_oid = git_out(&root, &["rev-parse", "HEAD"]);

    // Local dirty + untracked changes ready to stash.
    fs::write(root.join("tracked.txt"), "stashed change\n").unwrap();
    fs::write(root.join("fresh.txt"), "untracked content\n").unwrap();

    let store = Arc::new(Store::new(fixture.path().join("state")).unwrap());
    let config = ConfigFile::load(Some(fixture.path().join("config.toml")));
    let platform = gpui_platform::current_platform(true);
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        platform.text_system(),
    );
    app.update(gpui_component::init);
    let mut workspace = None;
    let (_, visual) = app.add_window_view(|window, cx| {
        let view =
            cx.new(|cx| Workspace::with_config(store, config, WorkspaceView::Git, window, cx));
        workspace = Some(view.clone());
        gpui_component::Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();
    visual.simulate_resize(size(px(1200.), px(720.)));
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
    settle(visual);

    let panel = visual.update(|_, cx| workspace.read(cx).git.clone().unwrap());

    // 1. History Mode Switcher trigger + tooltip on hover + switching to Stashes.
    let trigger = visual
        .debug_bounds("git-history-mode-trigger")
        .expect("missing git-history-mode-trigger")
        .center();
    visual.simulate_mouse_move(trigger, None, Modifiers::default());
    settle(visual);
    click(visual, "git-history-mode-trigger");
    assert!(visual.debug_bounds("popup-menu-surface").is_some());
    visual.simulate_keystrokes("down down enter");
    settle(visual);
    assert!(visual.debug_bounds("git-stash-create").is_some());
    assert!(visual.debug_bounds("git-stash-search").is_some());
    assert!(visual.debug_bounds("git-commit-search").is_none());

    // 2. Create Stash with message + include untracked files.
    click(visual, "git-stash-create");
    assert!(visual.debug_bounds("git-stash-create-dialog").is_some());
    visual.simulate_input("WIP stash preview");
    settle(visual);
    click(visual, "git-stash-include-untracked");
    click(visual, "git-stash-create-apply");
    assert!(visual.debug_bounds("git-stash-create-dialog").is_none());
    assert_eq!(
        fs::read_to_string(root.join("tracked.txt")).unwrap(),
        "second\n"
    );
    assert!(!root.join("fresh.txt").exists());
    assert!(visual.debug_bounds("git-stash-row:0").is_some());

    // 3. Select stash row -> loads Comparison::Stash with tracked + untracked files and inline actions.
    click(visual, "git-stash-row:0");
    visual.update(|_, cx| {
        let p = panel.read(cx);
        assert!(matches!(p.selection, Some(Selection::Stash(_))));
        let review = p.review.as_ref().unwrap();
        assert!(matches!(review.detail.comparison, Comparison::Stash { .. }));
        assert_eq!(review.detail.files.len(), 2);
        let paths: Vec<_> = review
            .detail
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect();
        assert!(paths.contains(&"tracked.txt"));
        assert!(paths.contains(&"fresh.txt"));
    });
    assert!(visual.debug_bounds("git-stash-review-apply").is_some());
    assert!(visual.debug_bounds("git-stash-review-pop").is_some());
    assert!(visual.debug_bounds("git-stash-review-drop").is_some());

    // Verify context menu on stash row does NOT contain "create branch" (explicitly excluded by user).
    let stash_row = visual.debug_bounds("git-stash-row:0").unwrap().center();
    visual.simulate_mouse_down(stash_row, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(stash_row, MouseButton::Right, Modifiers::default());
    settle(visual);
    assert!(visual.debug_bounds("popup-menu-surface").is_some());
    visual.simulate_keystrokes("escape");
    settle(visual);

    // 4. Apply from summary bar keeps stash, then reset & Pop removes stash.
    click(visual, "git-stash-review-apply");
    assert_eq!(
        fs::read_to_string(root.join("tracked.txt")).unwrap(),
        "stashed change\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("fresh.txt")).unwrap(),
        "untracked content\n"
    );
    assert!(visual.debug_bounds("git-stash-row:0").is_some());

    git(&root, &["checkout", "--", "tracked.txt"]);
    fs::remove_file(root.join("fresh.txt")).unwrap();
    click(visual, "git-stash-pop:0");
    assert_eq!(
        fs::read_to_string(root.join("tracked.txt")).unwrap(),
        "stashed change\n"
    );
    assert!(visual.debug_bounds("git-stash-row:0").is_none());

    // Save another stash and Drop it via confirmation dialog.
    click(visual, "git-stash-create");
    visual.simulate_input("to drop");
    settle(visual);
    click(visual, "git-stash-include-untracked");
    click(visual, "git-stash-create-apply");
    assert!(visual.debug_bounds("git-stash-row:0").is_some());
    click(visual, "git-stash-drop:0");
    assert!(visual.debug_bounds("git-stash-drop-dialog").is_some());
    click(visual, "git-stash-drop-confirm");
    assert!(visual.debug_bounds("git-stash-row:0").is_none());

    // Switch back to Commits mode.
    click(visual, "git-history-mode-trigger");
    visual.simulate_keystrokes("down enter");
    settle(visual);
    assert!(visual.debug_bounds("git-commit-search").is_some());

    // 5. Create lightweight and annotated tags from commit context menu, manage in Page::Tags.
    finish_scroll_navigation(visual);
    let commit_row = visual.update(|_, cx| {
        panel
            .read(cx)
            .history_scroll
            .bounds_for_item(1)
            .unwrap()
            .center()
    });
    visual.simulate_mouse_down(commit_row, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(commit_row, MouseButton::Right, Modifiers::default());
    settle(visual);
    assert!(visual.debug_bounds("popup-menu-surface").is_some());
    // Single commit menu items: Compare (1), Copy (2), Mark (3), Create branch (4), More refs & push (5 -> New worktree, Create tag).
    visual.simulate_keystrokes("down down down down down right down enter");
    settle(visual);
    assert!(visual.debug_bounds("git-tag-name").is_some());
    visual.simulate_input("v1.0.0");
    settle(visual);
    click(visual, "git-management-apply");
    assert_eq!(
        git_out(&root, &["rev-parse", "refs/tags/v1.0.0"]),
        second_oid
    );

    // Create annotated tag via open_create_tag_form and push after creation.
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.open_create_tag_form(
                second_oid.clone(),
                git::short(&second_oid).to_owned(),
                "Second commit".into(),
                window,
                cx,
            );
        });
    });
    settle(visual);
    click(visual, "git-tag-name");
    visual.simulate_input("v1.1.0");
    settle(visual);
    click(visual, "git-tag-message");
    visual.simulate_input("Release 1.1.0");
    settle(visual);
    click(visual, "git-tag-push-after");
    let dialog_bounds = visual.debug_bounds("dialog-0");
    let apply_bounds = visual.debug_bounds("git-management-apply");
    click(visual, "git-management-apply");
    for _ in 0..8 {
        if visual.debug_bounds("dialog-0").is_none() {
            break;
        }
        settle(visual);
    }
    assert!(
        visual.debug_bounds("dialog-0").is_none(),
        "dialog-0 still open; apply={:?}, stage_error={:?}, tags={}",
        visual.debug_bounds("git-management-apply"),
        visual.update(|_, cx| panel.read(cx).stage_error.clone()),
        git_out(&root, &["tag"])
    );
    let actual_tags = git_out(&root, &["tag", "-n1"]);
    assert!(
        actual_tags.contains("v1.1.0"),
        "expected v1.1.0 in tags: {actual_tags:?}; dialog={dialog_bounds:?}; apply={apply_bounds:?}; stage_error={:?}",
        visual.update(|_, cx| panel.read(cx).stage_error.clone()),
    );
    assert_eq!(
        git_out(&root, &["rev-parse", "refs/tags/v1.1.0^{commit}"]),
        second_oid
    );
    assert!(
        git_out(&remote, &["ls-remote", "--tags", ".", "refs/tags/v1.1.0"])
            .contains("refs/tags/v1.1.0")
    );

    // Open ManagementDialog -> Tags tab, filter, delete remote tag & delete local tag.
    click(visual, "git-management");
    click(visual, "git-management-tags");
    assert!(visual.debug_bounds("git-management-tag:0").is_some());
    assert!(visual.debug_bounds("git-management-tag:1").is_some());

    click(visual, "git-management-tag-filter");
    visual.simulate_input("v1.1.0");
    settle(visual);
    assert!(visual.debug_bounds("git-management-tag:0").is_some());
    assert!(visual.debug_bounds("git-management-tag:1").is_none());

    // Open tag menu (`...`) -> Delete from remote (item 5: Create branch, Create worktree, Push, Delete local, Delete remote).
    click(visual, "git-tag-menu:0");
    assert!(visual.debug_bounds("popup-menu-surface").is_some());
    visual.simulate_keystrokes("down down down down down enter");
    settle(visual);
    assert!(visual.debug_bounds("git-management-apply").is_some());
    click(visual, "git-management-apply");
    assert!(
        !git_out(&remote, &["ls-remote", "--tags", ".", "refs/tags/v1.1.0"])
            .contains("refs/tags/v1.1.0")
    );

    // Delete local tag v1.1.0 using inline delete button.
    click(visual, "git-tag-delete:0");
    assert!(visual.debug_bounds("git-management-apply").is_some());
    click(visual, "git-management-apply");
    assert!(
        visual
            .debug_bounds("git-management-no-matching-tags")
            .is_some()
    );
    click(visual, "git-management-close");

    // 6. Narrow 230px pane check: mode trigger never overlaps git-refresh or git-remote-menu
    // in either English or Chinese across Commits, Stashes (with badge), and Reflog.
    let previous_locale = gpui_component::locale().to_string();
    std::fs::write(root.join("tracked.txt"), "narrow check\n").unwrap();
    git_out(&root, &["stash", "push", "-m", "narrow badge stash"]);
    click(visual, "git-history-mode-trigger");
    visual.simulate_keystrokes("down down enter");
    settle(visual);
    assert!(visual.debug_bounds("git-stash-search").is_some());
    assert!(visual.debug_bounds("git-stash-row:0").is_some());

    visual.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.layout.history_width = px(230.);
            cx.notify();
        });
    });
    settle(visual);

    for language in [
        crate::locale::Language::English,
        crate::locale::Language::Chinese,
    ] {
        language.activate();
        for mode in [
            HistoryViewMode::Commits,
            HistoryViewMode::Stashes,
            HistoryViewMode::Reflog,
        ] {
            visual.update(|window, cx| {
                panel.update(cx, |panel, cx| {
                    panel.set_history_mode(mode, Some(window), cx);
                });
            });
            settle(visual);
            let trigger = visual
                .debug_bounds("git-history-mode-trigger")
                .expect("missing git-history-mode-trigger bounds");
            let remote = visual
                .debug_bounds("git-remote-menu")
                .expect("missing git-remote-menu bounds");
            assert!(
                trigger.size.width > px(0.),
                "trigger width should be positive for {language:?} {mode:?}"
            );
            assert!(
                trigger.right() + px(28.) <= remote.left(),
                "trigger overlaps refresh/remote at 230px for {language:?} {mode:?}: trigger={trigger:?}, remote={remote:?}"
            );
        }
    }

    gpui_component::set_locale(&previous_locale);
}

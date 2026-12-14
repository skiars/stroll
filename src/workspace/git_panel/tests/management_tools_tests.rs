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
fn git_management_batch1_tools_work_end_to_end() {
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
    fs::write(root.join("base.txt"), "base\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Initial commit"]);
    let first = git_out(&root, &["rev-parse", "HEAD"]);
    git(
        &root,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&root, &["push", "-qu", "origin", "main"]);

    // Set up:
    // - `ahead-branch`: non-checked-out branch with an unpushed commit
    // - `ff-branch`: non-checked-out branch behind `origin/ff-branch`
    // - `merged-clean`: merged branch eligible for clean up
    // - `gone-clean`: unmerged branch whose upstream `origin/gone-clean` is gone
    // - `stale-remote`: remote branch to delete / prune
    git(&root, &["checkout", "-qb", "ahead-branch"]);
    fs::write(root.join("ahead.txt"), "ahead\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Ahead branch commit"]);
    let ahead_oid = git_out(&root, &["rev-parse", "HEAD"]);

    git(&root, &["checkout", "-qb", "ff-branch", &first]);
    git(&root, &["push", "-qu", "origin", "ff-branch"]);
    git(&root, &["checkout", "-qb", "ff-work", &first]);
    fs::write(root.join("ff.txt"), "ff\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Fast-forward target"]);
    let ff_target = git_out(&root, &["rev-parse", "HEAD"]);
    git(
        &root,
        &["push", "-q", "origin", "HEAD:refs/heads/ff-branch"],
    );
    git(&root, &["checkout", "-q", "main"]);
    git(&root, &["branch", "-D", "ff-work"]);
    git(&root, &["fetch", "-q", "origin"]);

    git(&root, &["branch", "merged-clean", &first]);

    git(&root, &["checkout", "-qb", "gone-clean", &first]);
    fs::write(root.join("gone.txt"), "gone\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Gone branch commit"]);
    git(&root, &["push", "-qu", "origin", "gone-clean"]);
    git(&remote, &["branch", "-D", "gone-clean"]);

    git(
        &root,
        &["push", "-q", "origin", "HEAD:refs/heads/stale-remote"],
    );
    git(&root, &["push", "-q", "origin", "HEAD:refs/heads/to-prune"]);
    git(&root, &["fetch", "-q", "origin"]);
    git(&remote, &["branch", "-D", "to-prune"]);

    git(&root, &["checkout", "-q", "main"]);
    fs::write(root.join("second.txt"), "second\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Second main commit"]);
    let second = git_out(&root, &["rev-parse", "HEAD"]);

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

    // 1. Push non-checked-out local branch `ahead-branch` via BranchMenu (`Push…`).
    click(visual, "git-management");
    click(visual, "git-management-branches");
    // Sorted local branches: 0 = ahead-branch, 1 = ff-branch, 2 = gone-clean, 3 = main, 4 = merged-clean.
    // Inline fast-forward button must appear on `ff-branch` (index 1) and NOT on `main` (index 3).
    assert!(visual.debug_bounds("git-branch-fast-forward:1").is_some());
    assert!(visual.debug_bounds("git-branch-fast-forward:3").is_none());

    // Click inline fast-forward on `ff-branch`.
    click(visual, "git-branch-fast-forward:1");
    assert_eq!(
        git_out(&root, &["rev-parse", "refs/heads/ff-branch"]),
        ff_target
    );

    // Open `ahead-branch` menu and trigger `Push…` (after Checkout, Create, New worktree, Merge, Rebase).
    let branch0 = visual
        .debug_bounds("git-management-branch:0")
        .unwrap()
        .center();
    visual.simulate_mouse_down(branch0, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(branch0, MouseButton::Right, Modifiers::default());
    settle(visual);
    assert!(visual.debug_bounds("popup-menu-surface").is_some());
    // Checkout (1), Create (2), New worktree (3), Merge (4), Rebase (5), Push… (6)
    visual.simulate_keystrokes("down down down down down down enter");
    settle(visual);
    assert!(visual.debug_bounds("git-push-dialog").is_some());
    assert!(visual.debug_bounds("git-push-upstream-field").is_some());
    click(visual, "git-push-apply");
    assert!(visual.debug_bounds("git-push-dialog").is_none());
    assert_eq!(
        git_out(&remote, &["rev-parse", "refs/heads/ahead-branch"]),
        ahead_oid
    );
    assert_eq!(git_out(&root, &["branch", "--show-current"]), "main");

    // 2. Fetch & prune + Delete remote branch in ManagementDialog.
    click(visual, "git-management");
    click(visual, "git-management-remote-branches");
    assert!(
        visual
            .debug_bounds("git-management-remote-branch:refs/remotes/origin/to-prune")
            .is_some()
    );
    click(visual, "git-management-fetch-prune");
    assert!(
        visual
            .debug_bounds("git-management-remote-branch:refs/remotes/origin/to-prune")
            .is_none()
    );
    let stale_remote = visual
        .debug_bounds("git-management-remote-branch:refs/remotes/origin/stale-remote")
        .unwrap()
        .center();
    visual.simulate_mouse_down(stale_remote, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(stale_remote, MouseButton::Right, Modifiers::default());
    settle(visual);
    assert!(visual.debug_bounds("popup-menu-surface").is_some());
    visual.simulate_keystrokes("up enter");
    settle(visual);
    assert!(visual.debug_bounds("git-management-apply").is_some());
    click(visual, "git-management-apply");
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(&remote)
            .args(["rev-parse", "--verify", "refs/heads/stale-remote"])
            .output()
            .unwrap()
            .status
            .code()
            != Some(0)
    );

    // 3. Clean up branches (`CleanBranchesForm`).
    click(visual, "git-management-branches");
    click(visual, "git-management-cleanup");
    assert!(visual.debug_bounds("git-clean-branches-list").is_some());
    // Default selection: `merged-clean` checked, `gone-clean` unchecked -> Select all checks both,
    // Deselect all disables apply, Select all enables apply.
    click(visual, "git-clean-deselect-all");
    click(visual, "git-management-apply");
    assert!(visual.debug_bounds("git-clean-branches-list").is_some());
    click(visual, "git-clean-select-all");
    click(visual, "git-management-apply");
    assert!(visual.debug_bounds("git-clean-branches-list").is_none());
    assert!(
        !Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["rev-parse", "--verify", "refs/heads/merged-clean"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        !Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["rev-parse", "--verify", "refs/heads/gone-clean"])
            .output()
            .unwrap()
            .status
            .success()
    );
    click(visual, "git-management-close");

    // 4. Commit context menu: Move branch here… & Push commit to remote…
    // Create two unoccupied branches (`movable-ff` at `first`, `movable-other` at `ahead_oid`)
    // after CleanBranches removed the synced/merged ones.
    git(&root, &["branch", "movable-ff", &first]);
    git(&root, &["branch", "movable-other", &ahead_oid]);
    // Ensure history is visible and find row 2 (`first`).
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.layout.show_history = true;
            panel.refresh(window, cx);
        });
    });
    settle(visual);
    finish_scroll_navigation(visual);
    let commit_row = visual.update(|_, cx| {
        panel
            .read(cx)
            .history_scroll
            .bounds_for_item(1)
            .unwrap()
            .center()
    });
    // Click row 1 (`second`) so selection is `second`, then right-click row 2 (`first`) where menu items are deterministic:
    // Compare (1), Copy (2), Mark (3), Create branch (4), More refs & push (5 -> New worktree, Create tag, Move branch here, Push commit).
    visual.simulate_click(commit_row, Modifiers::default());
    settle(visual);
    let first_row = visual.update(|_, cx| {
        panel
            .read(cx)
            .history_scroll
            .bounds_for_item(2)
            .unwrap()
            .center()
    });
    visual.simulate_mouse_down(first_row, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(first_row, MouseButton::Right, Modifiers::default());
    settle(visual);
    assert!(visual.debug_bounds("popup-menu-surface").is_some());
    visual.simulate_keystrokes("down down down down down right down down enter");
    settle(visual);
    assert!(visual.debug_bounds("git-move-branch-list").is_some());
    click(visual, "git-management-form-close");

    // Trigger Push commit to remote… from commit context menu on `first_row`.
    visual.simulate_mouse_down(first_row, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(first_row, MouseButton::Right, Modifiers::default());
    settle(visual);
    assert!(visual.debug_bounds("popup-menu-surface").is_some());
    visual.simulate_keystrokes("down down down down down right down down down enter");
    settle(visual);
    assert!(visual.debug_bounds("git-push-dialog").is_some());
    assert!(visual.debug_bounds("git-push-source").is_some());
    assert!(visual.debug_bounds("git-push-upstream-field").is_none());
    click(visual, "git-push-cancel");

    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.open_move_branch_form(
                second.clone(),
                git::short(&second).to_owned(),
                "Second main commit".into(),
                window,
                cx,
            );
        });
    });
    settle(visual);
    assert!(visual.debug_bounds("git-move-branch-list").is_some());
    assert!(visual.debug_bounds("git-move-branch-option:main").is_none());
    assert!(
        visual
            .debug_bounds("git-move-branch-option:movable-ff")
            .is_some()
    );
    click(visual, "git-move-branch-filter");
    visual.simulate_input("movable-f");
    settle(visual);
    assert!(
        visual
            .debug_bounds("git-move-branch-option:movable-other")
            .is_none()
    );
    click(visual, "git-move-branch-option:movable-ff");
    click(visual, "git-management-apply");
    assert!(visual.debug_bounds("git-move-branch-list").is_none());
    assert_eq!(
        git_out(&root, &["rev-parse", "refs/heads/movable-ff"]),
        second
    );

    // 5. Commit context menu: Push commit to remote… (`PushDialog::open_commit`).
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.open_commit_push(first.clone(), "Initial commit".into(), window, cx);
        });
    });
    settle(visual);
    assert!(visual.debug_bounds("git-push-dialog").is_some());
    assert!(visual.debug_bounds("git-push-source").is_some());
    assert!(visual.debug_bounds("git-push-upstream-field").is_none());
    let branch_field = visual.debug_bounds("git-push-branch").unwrap();
    visual.simulate_click(
        point(branch_field.center().x, branch_field.bottom() - px(8.)),
        Modifiers::default(),
    );
    #[cfg(target_os = "macos")]
    visual.simulate_keystrokes("cmd-a");
    #[cfg(not(target_os = "macos"))]
    visual.simulate_keystrokes("ctrl-a");
    visual.simulate_input("commit-snapshot");
    settle(visual);
    click(visual, "git-push-apply");
    assert!(visual.debug_bounds("git-push-dialog").is_none());
    assert_eq!(
        git_out(&remote, &["rev-parse", "refs/heads/commit-snapshot"]),
        first
    );
}

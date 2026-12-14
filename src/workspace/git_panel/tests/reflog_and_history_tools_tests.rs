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
    for _ in 0..10 {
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
fn restore_file_fixup_reflog_and_patch_workflows_work_end_to_end() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("repo");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-qb", "main"]);
    git(&root, &["config", "user.name", "Reviewer"]);
    git(&root, &["config", "user.email", "reviewer@example.invalid"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    git(&root, &["config", "core.autocrlf", "false"]);

    fs::write(root.join("first.txt"), "one\n").unwrap();
    fs::write(root.join("second.txt"), "two\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "First commit"]);
    let first_oid = git_out(&root, &["rev-parse", "HEAD"]);

    fs::write(root.join("first.txt"), "one\nupdated\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Second commit"]);
    let second_oid = git_out(&root, &["rev-parse", "HEAD"]);

    // Create an abandoned commit in the reflog for non-ancestor reset testing later.
    fs::write(root.join("second.txt"), "abandoned version\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Abandoned commit"]);
    let abandoned_oid = git_out(&root, &["rev-parse", "HEAD"]);
    git(&root, &["reset", "--hard", &second_oid]);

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
                    file: Some(PathBuf::from("first.txt")),
                },
                window,
                cx,
            );
        });
    });
    settle(visual);

    let panel = visual.update(|_, cx| workspace.read(cx).git.clone().unwrap());

    // 1. #6 Restore file from commit (both tree context menu & diff file `...` menu) + updates open editor buffer.
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.load_review(
                Selection::Commit(first_oid.clone(), None),
                false,
                window,
                cx,
            );
        });
    });
    settle(visual);

    let file_row = visual
        .debug_bounds("git-tree-row:file:first.txt")
        .expect("missing tree row for first.txt")
        .center();
    visual.simulate_mouse_down(file_row, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(file_row, MouseButton::Right, Modifiers::default());
    settle(visual);
    assert!(visual.debug_bounds("popup-menu-surface").is_some());
    // Last item in commit file context menu is "Restore file" submenu (opens left near window right edge).
    visual.simulate_keystrokes("up left enter");
    settle(visual);
    assert!(visual.debug_bounds("git-restore-revision-dialog").is_some());
    click(visual, "git-confirm-revision-restore");
    assert_eq!(fs::read_to_string(root.join("first.txt")).unwrap(), "one\n");
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        let file = ws.files.get(Path::new("first.txt")).unwrap();
        assert_eq!(file.editor.read(cx).text().to_string(), "one\n");
    });

    // Restore HEAD version back onto disk, then test "Restore version before this change…" on Second commit via diff file menu.
    git(&root, &["checkout", "--", "first.txt"]);
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.load_review(
                Selection::Commit(second_oid.clone(), None),
                false,
                window,
                cx,
            );
        });
    });
    settle(visual);
    click(visual, "git-file-menu:first.txt");
    assert!(visual.debug_bounds("popup-menu-surface").is_some());
    // Last item is "Restore file" submenu (opens left near window right edge) -> "Restore version before this change…" (second item).
    visual.simulate_keystrokes("up left down enter");
    settle(visual);
    assert!(visual.debug_bounds("git-restore-revision-dialog").is_some());
    click(visual, "git-confirm-revision-restore");
    assert_eq!(fs::read_to_string(root.join("first.txt")).unwrap(), "one\n");
    git(&root, &["checkout", "--", "first.txt"]);

    // 2. #9 Export / Copy patch from commit context menu + Apply patch dialog.
    finish_scroll_navigation(visual);
    let second_row = visual.update(|_, cx| {
        panel
            .read(cx)
            .history_scroll
            .bounds_for_item(1)
            .unwrap()
            .center()
    });
    visual.simulate_mouse_down(second_row, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(second_row, MouseButton::Right, Modifiers::default());
    settle(visual);
    assert!(visual.debug_bounds("popup-menu-surface").is_some());
    // Menu items: Compare (1), Copy (2), Mark (3), Create branch (4), More refs & push (5), Patch (6 -> Copy patch, Export .patch file…).
    visual.simulate_keystrokes("down down down down down down right enter");
    settle(visual);
    let copied_patch = visual
        .read_from_clipboard()
        .and_then(|item| item.text())
        .expect("patch copied to clipboard");
    assert!(copied_patch.contains("Subject: [PATCH] Second commit"));
    assert!(copied_patch.contains("+updated"));

    // Export .patch file… prompts for new path and writes the patch.
    visual.simulate_mouse_down(second_row, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(second_row, MouseButton::Right, Modifiers::default());
    settle(visual);
    visual.simulate_keystrokes("down down down down down down right down enter");
    settle(visual);
    assert!(visual.did_prompt_for_new_path());
    let exported_path = fixture.path().join("second.patch");
    visual.simulate_new_path_selection(|_| Some(exported_path.clone()));
    settle(visual);
    assert!(exported_path.is_file());
    assert!(
        fs::read_to_string(&exported_path)
            .unwrap()
            .contains("Subject: [PATCH] Second commit")
    );

    // Reset first.txt back to First commit content in working tree and apply patch via ApplyPatchDialog.
    fs::write(root.join("first.txt"), "one\n").unwrap();
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.open_apply_patch_dialog(window, cx);
        });
    });
    settle(visual);
    assert!(visual.debug_bounds("git-apply-patch-dialog").is_some());
    click(visual, "git-apply-patch-paste");
    // Advance clock past 150ms preview debounce.
    visual.executor().advance_clock(Duration::from_millis(200));
    settle(visual);
    assert!(visual.debug_bounds("git-apply-patch-preview").is_some());
    click(visual, "git-apply-patch-submit");
    assert!(visual.debug_bounds("git-apply-patch-dialog").is_none());
    assert_eq!(
        fs::read_to_string(root.join("first.txt")).unwrap(),
        "one\nupdated\n"
    );
    git(&root, &["checkout", "--", "first.txt"]);

    // 3. #7 One-click Fixup staged changes into historical commit + Undo.
    fs::write(root.join("second.txt"), "two\nfixed up into first\n").unwrap();
    git(&root, &["add", "second.txt"]);
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.refresh(window, cx);
        });
    });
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
    // On non-tip commit: Compare (1), Copy (2), Mark (3), Branch (4), Worktree (5), Move (6), Push (7), Tag (8), Copy patch (9), Export patch (10), Revert (11), Reword (12), Rebase (13), Fixup (14), Drop (15), Reset (16).
    visual.simulate_keystrokes("up up up enter");
    settle(visual);
    assert!(visual.debug_bounds("git-history-edit-apply").is_some());
    click(visual, "git-history-edit-apply");
    let new_head = git_out(&root, &["rev-parse", "HEAD"]);
    assert_ne!(new_head, second_oid);
    assert_eq!(
        git_out(&root, &["show", "HEAD~1:second.txt"]),
        "two\nfixed up into first"
    );
    assert!(visual.debug_bounds("git-history-rewrite-undo").is_some());
    click(visual, "git-history-rewrite-undo");
    assert_eq!(git_out(&root, &["rev-parse", "HEAD"]), second_oid);
    git(&root, &["reset", "--hard", &second_oid]);

    // 4. #8 Visual Reflog Explorer: mode switch, search, click entry, and non-ancestor reset.
    click(visual, "git-history-mode-trigger");
    assert!(visual.debug_bounds("popup-menu-surface").is_some());
    visual.simulate_keystrokes("down down down enter");
    settle(visual);
    assert!(visual.debug_bounds("git-reflog-ref-trigger").is_some());
    assert!(visual.debug_bounds("git-reflog-search").is_some());
    assert!(visual.debug_bounds("git-reflog-row:0").is_some());

    // Filter for the abandoned commit and reset current branch to it.
    click(visual, "git-reflog-search");
    visual.simulate_input("Abandoned commit");
    settle(visual);
    assert!(visual.debug_bounds("git-reflog-row:0").is_some());
    click(visual, "git-reflog-row:0");
    visual.update(|_, cx| {
        assert_eq!(
            panel
                .read(cx)
                .selection
                .as_ref()
                .and_then(Selection::target_commit),
            Some(abandoned_oid.as_str())
        );
    });

    let reflog_row = visual.debug_bounds("git-reflog-row:0").unwrap().center();
    visual.simulate_mouse_down(reflog_row, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(reflog_row, MouseButton::Right, Modifiers::default());
    settle(visual);
    assert!(visual.debug_bounds("popup-menu-surface").is_some());
    // Last item is "Reset Current Branch to Here…".
    visual.simulate_keystrokes("up enter");
    settle(visual);
    assert!(visual.debug_bounds("git-reset-dialog").is_some());
    click(visual, "git-reset-hard");
    click(visual, "git-history-edit-apply");
    assert_eq!(git_out(&root, &["rev-parse", "HEAD"]), abandoned_oid);
    assert_eq!(
        fs::read_to_string(root.join("second.txt")).unwrap(),
        "abandoned version\n"
    );

    // Switch back to Commits mode.
    click(visual, "git-history-mode-trigger");
    visual.simulate_keystrokes("down enter");
    settle(visual);
    assert!(visual.debug_bounds("git-commit-search").is_some());
}

use std::{path::Path, sync::Arc};

use anyhow::Result;
use gpui::{
    AppContext as _, Bounds, Entity, Focusable as _, Modifiers, MouseButton, MouseDownEvent,
    MouseUpEvent, Pixels, Point, TestAppContext, TestDispatcher, VisualTestContext, point, px,
    size,
};
use gpui_component::{ActiveTheme as _, Root, ThemeMode};
use rust_i18n::t;

use super::{Entry, LocatorLayout, Mode, Preview, Results, Workspace, WorkspaceView};
use crate::{
    config::ConfigFile,
    repository::{Repository, Store},
};

fn redraw(visual: &mut VisualTestContext) {
    visual.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

fn bounds(visual: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    visual.debug_bounds(selector).unwrap()
}

fn drag(visual: &mut VisualTestContext, start: Point<Pixels>, delta: Point<Pixels>) {
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    for fraction in [0.5, 1.] {
        visual.simulate_mouse_move(
            start + delta * fraction,
            Some(MouseButton::Left),
            Modifiers::none(),
        );
        redraw(visual);
    }
}

fn double_click(visual: &mut VisualTestContext, position: Point<Pixels>) {
    visual.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position,
        click_count: 2,
        ..Default::default()
    });
    visual.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position,
        click_count: 2,
        ..Default::default()
    });
    redraw(visual);
}

fn workspace_window(
    cx: &mut TestAppContext,
    store: Arc<Store>,
    config: ConfigFile,
    repository: Arc<Repository>,
) -> (Entity<Workspace>, &mut VisualTestContext) {
    let mut workspace = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let entity = cx.new(|cx| {
            let mut workspace =
                Workspace::with_config(store, config, WorkspaceView::Editor, window, cx);
            workspace.repository = Some(repository);
            workspace
        });
        workspace = Some(entity.clone());
        Root::new(entity, window, cx)
    });
    (workspace.unwrap(), visual)
}

fn test_app() -> TestAppContext {
    let cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(cfg!(target_os = "linux")),
    );
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
    });
    cx
}

fn test_repository(temp: &Path) -> Result<Arc<Repository>> {
    let repo = temp.join("repo");
    std::fs::create_dir(&repo)?;
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&repo)
            .status()?
            .success()
    );
    Ok(Arc::new(Repository::open(&repo)?))
}

#[test]
fn locator_shortcut_restores_the_last_tab_across_repositories() -> Result<()> {
    let first = tempfile::tempdir()?;
    let second = tempfile::tempdir()?;
    let state = first.path().join("state");
    let store = Arc::new(Store::new(state.clone())?);
    store.save_locator_layout(super::LocatorLayoutChange::Split(Some(0.4)))?;
    let config_path = first.path().join("config.toml");
    std::fs::write(&config_path, "[keyboard]\nvim_mode = true\n")?;
    let config = ConfigFile::load(Some(config_path));
    let open = if cfg!(target_os = "macos") {
        "cmd-p"
    } else {
        "ctrl-p"
    };
    let cx = &mut test_app();
    let (workspace, visual) = workspace_window(
        cx,
        store.clone(),
        config.clone(),
        test_repository(first.path())?,
    );
    visual.update(|window, _| window.activate_window());
    redraw(visual);
    visual.simulate_keystrokes(open);
    visual.update(|_, cx| assert!(workspace.read(cx).locator.mode == Mode::Files));
    visual.simulate_keystrokes("tab tab escape");
    assert_eq!(store.last_locator_tab()?.as_deref(), Some("symbols"));
    assert_eq!(store.locator_layout()?.split, Some(0.4));

    let reopened = Arc::new(Store::new(state)?);
    let (other, visual) = workspace_window(
        cx,
        reopened.clone(),
        config,
        test_repository(second.path())?,
    );
    visual.update(|window, cx| {
        window.activate_window();
        other.update(cx, |this, cx| {
            this.view = WorkspaceView::Docs;
            this.focus.focus(window, cx);
            cx.notify();
        });
    });
    redraw(visual);
    visual.simulate_keystrokes(open);
    visual.update(|_, cx| {
        let this = other.read(cx);
        assert!(this.locator.open && this.locator.mode == Mode::Files);
    });
    visual.simulate_keystrokes("escape");
    assert_eq!(reopened.last_locator_tab()?.as_deref(), Some("symbols"));
    visual.update(|window, cx| {
        other.update(cx, |this, cx| {
            this.view = WorkspaceView::Editor;
            this.focus.focus(window, cx);
            cx.notify();
        });
    });
    redraw(visual);
    visual.simulate_keystrokes(open);
    visual.update(|_, cx| {
        let this = other.read(cx);
        assert!(this.locator.open && this.locator.mode == Mode::Symbols);
    });
    visual.simulate_keystrokes("escape space space");
    visual.update(|_, cx| {
        let this = other.read(cx);
        assert!(this.locator.open && this.locator.mode == Mode::Files);
    });
    assert_eq!(store.last_locator_tab()?.as_deref(), Some("symbols"));
    visual.simulate_keystrokes("tab");
    visual.update(|_, cx| assert!(other.read(cx).locator.mode == Mode::Text));
    assert_eq!(store.last_locator_tab()?.as_deref(), Some("symbols"));
    visual.simulate_keystrokes("escape");
    visual.simulate_keystrokes(open);
    visual.update(|_, cx| {
        let this = other.read(cx);
        assert!(this.locator.open && this.locator.mode == Mode::Symbols);
    });
    visual.simulate_keystrokes("tab escape");
    assert_eq!(store.last_locator_tab()?.as_deref(), Some("projects"));
    Ok(())
}

#[test]
fn locator_projects_switch_tabs_focus_and_worktrees_from_the_keyboard() -> Result<()> {
    let cx = &mut test_app();
    let temp = tempfile::tempdir()?;
    let repository = test_repository(temp.path())?;
    let git = |args: &[&str]| -> Result<()> {
        let status = std::process::Command::new("git")
            .current_dir(&repository.root)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .status()?;
        anyhow::ensure!(status.success(), "git {args:?} failed");
        Ok(())
    };
    git(&["commit", "--quiet", "--allow-empty", "-m", "Initial"])?;
    let worktree = temp.path().join("checkout-red");
    let other = temp.path().join("checkout-blue");
    for (branch, path) in [("feature/red", &worktree), ("feature/blue", &other)] {
        git(&[
            "worktree",
            "add",
            "-q",
            "-b",
            branch,
            path.to_str().unwrap(),
        ])?;
    }
    let recent_root = temp.path().join("recent-project");
    git(&["init", "-q", recent_root.to_str().unwrap()])?;
    let saved_repo = temp.path().join("saved-project");
    let saved_checkout = temp.path().join("last-used-checkout");
    git(&["init", "-q", saved_repo.to_str().unwrap()])?;
    let saved_path = saved_repo.to_str().unwrap();
    git(&[
        "-C",
        saved_path,
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "Initial",
    ])?;
    git(&[
        "-C",
        saved_path,
        "worktree",
        "add",
        "-q",
        "-b",
        "last-used",
        saved_checkout.to_str().unwrap(),
    ])?;
    let saved_checkout = saved_checkout.canonicalize()?;
    let store = Arc::new(Store::new(temp.path().join("state"))?);
    store.remember_repository(&Repository::open(&recent_root)?)?;
    store.remember_repository(&Repository::open(&saved_checkout)?)?;
    let config = temp.path().join("config.toml");
    std::fs::write(
        &config,
        "[keyboard]\nvim_mode = true\n[lsp]\nenabled = false\n",
    )?;
    let (workspace, visual) = workspace_window(
        cx,
        store,
        ConfigFile::load(Some(config)),
        repository.clone(),
    );
    visual.simulate_resize(size(px(960.), px(620.)));
    visual.update(|window, cx| {
        window.activate_window();
        workspace.update(cx, |this, cx| this.focus.focus(window, cx));
    });
    redraw(visual);

    let check_mode = |visual: &mut VisualTestContext, mode| {
        visual.update(|window, cx| {
            let this = workspace.read(cx);
            assert!(this.locator.open && this.locator.mode == mode);
            assert!(
                this.locator
                    .inputs()
                    .query
                    .focus_handle(cx)
                    .is_focused(window)
            );
        });
    };
    visual.simulate_keystrokes("space p");
    visual.run_until_parked();
    check_mode(visual, Mode::Projects);
    for width in [520., 960.] {
        visual.simulate_resize(size(px(width), px(620.)));
        redraw(visual);
        let repositories = bounds(visual, "locator-project-repositories");
        let worktrees = bounds(visual, "locator-project-worktrees");
        let divider = bounds(visual, "locator-project-divider");
        let repository_row = bounds(visual, "locator-project-repository:0");
        let worktree_row = bounds(visual, "locator-project-worktree:0");
        assert_eq!(repositories.top(), worktrees.top());
        assert_eq!(repositories.bottom(), worktrees.bottom());
        assert_eq!(repository_row.top(), worktree_row.top());
        assert!((repositories.size.width - worktrees.size.width).abs() <= px(1.));
        assert!((divider.left() - worktrees.left()).abs() <= px(1.));
        assert_eq!(divider.top(), repositories.top());
        assert_eq!(divider.bottom(), repositories.bottom());
        assert_eq!(divider.size.width, px(1.));
        let repository_badge = bounds(visual, "locator-project-repository-current-badge");
        let worktree_badge = bounds(visual, "locator-project-worktree-current-badge");
        let worktree_marker = bounds(visual, "locator-project-worktree-marker:0");
        assert!((repository_row.right() - repository_badge.right() - px(10.)).abs() <= px(1.));
        assert!((worktree_row.right() - worktree_marker.right() - px(10.)).abs() <= px(1.));
        assert!(worktree_badge.right() < worktree_marker.left());
    }
    let initial_worktree = visual.update(|_, cx| {
        workspace
            .read(cx)
            .locator
            .projects
            .selected_worktree_root()
            .unwrap()
            .to_owned()
    });
    visual.simulate_keystrokes("down");
    visual.update(|_, cx| {
        assert_eq!(
            workspace.read(cx).locator.projects.selected_worktree_root(),
            Some(saved_checkout.as_path())
        )
    });
    visual.simulate_keystrokes("down");
    visual.update(|_, cx| {
        assert_eq!(
            workspace.read(cx).locator.projects.selected_worktree_root(),
            Some(recent_root.canonicalize().unwrap().as_path())
        )
    });
    visual.simulate_keystrokes("up up");
    visual.update(|_, cx| {
        assert_eq!(
            workspace.read(cx).locator.projects.selected_worktree_root(),
            Some(initial_worktree.as_path())
        )
    });
    visual.simulate_keystrokes("tab");
    check_mode(visual, Mode::Files);
    visual.simulate_input("file query");
    visual.simulate_keystrokes("tab");
    check_mode(visual, Mode::Text);
    visual.simulate_keystrokes("tab");
    check_mode(visual, Mode::Symbols);
    visual.simulate_keystrokes("tab");
    check_mode(visual, Mode::Projects);
    visual.simulate_keystrokes("tab");
    visual.update(|_, cx| assert_eq!(workspace.read(cx).locator_tab().query.query, "file query"));
    visual.simulate_keystrokes("shift-tab");
    check_mode(visual, Mode::Projects);

    visual.simulate_input("feature");
    visual.run_until_parked();
    let selected = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .locator
                .projects
                .selected_worktree()
                .unwrap()
        })
    };
    let first = selected(visual);
    visual.simulate_keystrokes("ctrl-tab");
    visual.update(|window, cx| {
        let this = workspace.read(cx);
        assert!(this.locator.mode == Mode::Projects);
        assert!(
            this.locator
                .inputs()
                .project_results_focus
                .is_focused(window)
        );
    });
    visual.simulate_keystrokes("alt-down");
    assert_eq!(selected(visual), first + 1);
    visual.simulate_keystrokes("alt-up");
    assert_eq!(selected(visual), first);
    visual.simulate_keystrokes("ctrl-shift-tab");
    check_mode(visual, Mode::Projects);
    visual.simulate_input(" RED");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    visual.update(|_, cx| {
        let this = workspace.read(cx);
        assert!(!this.locator.open);
        assert_eq!(
            this.repository.as_ref().unwrap().root,
            worktree.canonicalize().unwrap()
        );
    });

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.open_project_locator(window, cx))
    });
    visual.run_until_parked();
    visual.simulate_input("recent-project");
    std::fs::remove_dir_all(&recent_root)?;
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    visual.update(|_, cx| {
        let this = workspace.read(cx);
        assert!(this.project_locator_active());
        assert!(this.locator.error.is_some());
        assert_eq!(this.locator_tab().query.query, "recent-project");
    });
    git(&["init", "-q", recent_root.to_str().unwrap()])?;
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    visual.update(|_, cx| {
        let this = workspace.read(cx);
        assert!(!this.locator.open);
        assert_eq!(
            this.repository.as_ref().unwrap().root,
            recent_root.canonicalize().unwrap()
        );
    });

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.open_project_locator(window, cx))
    });
    visual.simulate_input("saved-project");
    let check_remembered = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| {
            assert_eq!(
                workspace.read(cx).locator.projects.selected_worktree_root(),
                Some(saved_checkout.as_path())
            );
        });
    };
    check_remembered(visual);
    visual
        .executor()
        .advance_clock(std::time::Duration::from_millis(120));
    visual.run_until_parked();
    redraw(visual);
    assert!(visual.debug_bounds("locator-project-worktree:1").is_some());
    check_remembered(visual);
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    visual.update(|_, cx| {
        let this = workspace.read(cx);
        assert!(!this.locator.open);
        assert_eq!(this.repository.as_ref().unwrap().root, saved_checkout);
    });
    Ok(())
}

#[test]
fn locator_layout_drag_persists_and_fits_smaller_windows() -> Result<()> {
    let cx = &mut test_app();
    let temp = tempfile::tempdir()?;
    let repository = test_repository(temp.path())?;
    let state = temp.path().join("state");
    let store = Arc::new(Store::new(state.clone())?);
    let config = ConfigFile::load(Some(temp.path().join("config.toml")));
    let (workspace, visual) =
        workspace_window(cx, store.clone(), config.clone(), repository.clone());
    visual.simulate_resize(size(px(800.), px(600.)));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| workspace.open_locator(window, cx))
    });
    redraw(visual);
    let initial = bounds(visual, "locator-panel");
    assert_eq!(initial.size, size(px(640.), px(372.)));
    assert_eq!(initial.origin.x, px(80.));

    let grip = bounds(visual, "locator-divider").center();
    let delta = point(px(32.), px(0.));
    drag(visual, grip, delta);
    assert!((bounds(visual, "locator-divider").center().x - grip.x - delta.x).abs() <= px(1.));
    assert_eq!(store.locator_layout()?, LocatorLayout::default());
    visual.simulate_mouse_up(grip + delta, MouseButton::Left, Modifiers::none());
    let split = store.locator_layout()?.split.unwrap();
    assert!((split - 0.48).abs() < 0.002);

    let corner = bounds(visual, "locator-resize-corner");
    assert_eq!(corner.size, size(px(18.), px(18.)));
    assert_eq!(corner.right(), initial.right() - px(1.));
    assert_eq!(corner.bottom(), initial.bottom() - px(1.));
    let corner = corner.center();
    let delta = point(px(48.), px(38.));
    drag(visual, corner, delta);
    assert_eq!(
        bounds(visual, "locator-panel").size,
        size(px(688.), px(410.))
    );
    assert_eq!(store.locator_layout()?.size, None);
    visual.simulate_mouse_up(corner + delta, MouseButton::Left, Modifiers::none());
    let saved = LocatorLayout {
        size: Some((688., 410.)),
        split: Some(split),
    };
    assert_eq!(store.locator_layout()?, saved);

    visual.simulate_resize(size(px(640.), px(500.)));
    redraw(visual);
    let fitted = bounds(visual, "locator-panel");
    assert_eq!(fitted.size.width, px(616.));
    assert!(fitted.bottom() <= px(488.));
    assert!(visual.debug_bounds("locator-divider").is_none());
    assert_eq!(store.locator_layout()?, saved);
    visual.simulate_resize(size(px(800.), px(600.)));
    redraw(visual);
    assert_eq!(
        bounds(visual, "locator-panel").size,
        size(px(688.), px(410.))
    );
    assert!(visual.debug_bounds("locator-divider").is_some());

    let reopened = Arc::new(Store::new(state)?);
    let (workspace, visual) = workspace_window(cx, reopened, config, repository);
    visual.simulate_resize(size(px(1180.), px(780.)));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| workspace.open_text_locator(window, cx))
    });
    redraw(visual);
    let panel = bounds(visual, "locator-panel");
    assert_eq!(panel.size, size(px(688.), px(410.)));
    let grip = bounds(visual, "locator-divider").center();
    assert!((grip.x - panel.left() - panel.size.width * split).abs() <= px(2.));

    double_click(visual, grip);
    assert_eq!(
        store.locator_layout()?,
        LocatorLayout {
            split: None,
            ..saved
        }
    );
    let corner = bounds(visual, "locator-resize-corner").center();
    double_click(visual, corner);
    assert_eq!(
        bounds(visual, "locator-panel").size,
        size(px(800.), px(480.))
    );
    assert_eq!(store.locator_layout()?, LocatorLayout::default());
    Ok(())
}

#[test]
fn locator_text_search_places_options_in_the_field_and_help_in_the_footer() -> Result<()> {
    let cx = &mut test_app();
    let temp = tempfile::tempdir()?;
    let (workspace, visual) = workspace_window(
        cx,
        Arc::new(Store::new(temp.path().join("state"))?),
        ConfigFile::load(Some(temp.path().join("config.toml"))),
        test_repository(temp.path())?,
    );
    visual.simulate_resize(size(px(1050.), px(650.)));
    visual.update(|window, cx| workspace.update(cx, |this, cx| this.open_text_locator(window, cx)));
    redraw(visual);
    let field = bounds(visual, "locator-query");
    let mut trailing = field.center().x;
    for selector in ["find-case", "find-whole-word", "find-regex"] {
        let option = bounds(visual, selector);
        assert!(field.contains(&option.center()));
        assert!(option.left() >= trailing);
        trailing = option.right();
    }
    let footer = bounds(visual, "locator-footer");
    let status = bounds(visual, "locator-status");
    let help = bounds(visual, "locator-help");
    assert!(footer.contains(&status.center()) && footer.contains(&help.center()));
    assert!(status.right() < help.left());
    visual.update(|window, cx| {
        workspace
            .read(cx)
            .locator
            .inputs()
            .help_focus
            .clone()
            .focus(window, cx);
    });
    redraw(visual);
    let help_popup = bounds(visual, "locator-keyboard-help");
    assert!(help_popup.bottom() <= footer.top());

    visual.simulate_resize(size(px(475.), px(650.)));
    redraw(visual);
    let field = bounds(visual, "locator-query");
    let trigger = bounds(visual, "find-options-trigger");
    assert!(field.contains(&trigger.center()));
    assert!(visual.debug_bounds("find-case").is_none());
    visual.simulate_click(trigger.center(), Modifiers::none());
    redraw(visual);
    assert!(visual.debug_bounds("locator-keyboard-help").is_none());
    let regex = bounds(visual, "find-regex");
    visual.simulate_click(regex.center(), Modifiers::none());
    redraw(visual);
    visual.update(|_, cx| assert!(workspace.read(cx).locator_tab().query.regex));
    visual.simulate_keystrokes("escape");
    redraw(visual);
    assert!(visual.debug_bounds("find-options-actions").is_none());
    assert!(visual.debug_bounds("locator-panel").is_some());
    Ok(())
}

#[test]
fn locator_search_history_recalls_scope_and_restores_the_draft() -> Result<()> {
    let cx = &mut test_app();
    let temp = tempfile::tempdir()?;
    let repository = test_repository(temp.path())?;
    for path in ["first.txt", "second.txt"] {
        std::fs::write(repository.root.join(path), "draft")?;
    }
    let (workspace, visual) = workspace_window(
        cx,
        Arc::new(Store::new(temp.path().join("state"))?),
        ConfigFile::load(Some(temp.path().join("config.toml"))),
        repository,
    );
    visual.simulate_resize(size(px(1050.), px(650.)));
    let recent = super::TextQuery {
        query: "older".into(),
        scope: crate::locator::Scope {
            include: "src/**".into(),
            exclude: "src/tests/**".into(),
        },
        case_sensitive: true,
        whole_word: true,
        regex: true,
    };
    visual.update(|window, cx| {
        window.activate_window();
        workspace.update(cx, |this, cx| {
            this.locator_text_history().record(recent.clone());
            this.open_text_locator(window, cx);
        })
    });
    redraw(visual);
    assert!(visual.debug_bounds("locator-search-history").is_none());
    visual.simulate_input("draft");
    visual.simulate_keystrokes("up");
    visual.update(|_, cx| assert_eq!(workspace.read(cx).locator_tab().query.query, "draft"));
    visual.simulate_keystrokes("alt-up");
    visual.update(|_, cx| {
        let this = workspace.read(cx);
        assert_eq!(this.locator_tab().query, recent);
        let inputs = this.locator.inputs();
        assert_eq!(inputs.include.read(cx).value().as_str(), "src/**");
        assert_eq!(inputs.exclude.read(cx).value().as_str(), "src/tests/**");
    });
    visual.simulate_keystrokes("down");
    visual.update(|_, cx| assert_eq!(workspace.read(cx).locator_tab().query, recent));
    visual.simulate_keystrokes("alt-down");
    visual.update(|_, cx| {
        let this = workspace.read(cx);
        assert_eq!(this.locator_tab().query.query, "draft");
        assert!(!this.locator_tab().query.regex);
        assert!(this.locator_tab().query.scope.include.is_empty());
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.locator.search_task = gpui::Task::ready(());
            let items = ["first.txt", "second.txt"]
                .map(|path| Entry::file(path.into()))
                .to_vec();
            this.locator_apply_search_page(
                Ok(Results {
                    items,
                    ..Results::default()
                }),
                true,
                false,
                window,
                cx,
            );
        });
    });
    visual.run_until_parked();
    redraw(visual);
    visual.update(|window, cx| {
        assert!(workspace.read(cx).locator_text_query_focused(window, cx));
    });
    visual.simulate_keystrokes("down");
    visual.run_until_parked();
    visual.update(|window, cx| {
        let this = workspace.read(cx);
        assert!(this.locator_text_query_focused(window, cx));
        assert_eq!(this.locator_tab().query.query, "draft");
        assert_eq!(this.locator_navigation_index(), 1);
        assert_eq!(this.locator_text_history().entries(), [recent]);
    });
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    visual.update(|_, cx| assert!(!workspace.read(cx).locator.open));
    Ok(())
}

#[test]
fn locator_keeps_the_rendered_frame_until_the_latest_preview_is_ready() -> Result<()> {
    let cx = &mut test_app();
    let temp = tempfile::tempdir()?;
    let repository = test_repository(temp.path())?;
    for path in ["first.txt", "second.txt", "third.txt", "fourth.txt"] {
        std::fs::write(repository.root.join(path), "sample")?;
    }
    let (workspace, visual) = workspace_window(
        cx,
        Arc::new(Store::new(temp.path().join("state"))?),
        ConfigFile::load(Some(temp.path().join("config.toml"))),
        repository,
    );
    let page = |path: &str| {
        Ok(Results {
            items: vec![Entry::file(path.into())],
            ..Results::default()
        })
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_text_locator(window, cx);
            this.locator_tab_mut().query.query = "test".into();
            this.locator_apply_search_page(page("first.txt"), true, false, window, cx);
        })
    });
    visual.run_until_parked();
    redraw(visual);
    let footer = bounds(visual, "locator-footer");
    let assert_frame = |visual: &mut VisualTestContext, path: &str, count| {
        visual.update(|_, cx| {
            let this = workspace.read(cx);
            assert!(matches!(&this.locator.preview, Some(Preview::File(preview)) if preview.entry.path == Path::new(path)));
            assert_eq!(this.locator.items[this.locator_tab().selected].path, Path::new(path));
            assert_eq!(this.locator_status_text(), count);
        });
        assert_eq!(visual.debug_bounds("locator-footer"), Some(footer));
    };
    assert_frame(visual, "first.txt", t!("locator.matches_one"));

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.locator.results_current = false;
            this.locator.streaming = true;
            this.locator_apply_search_page(page("second.txt"), true, false, window, cx);
            this.locator_accept(window, cx);
            assert!(this.locator.open);
            assert!(!this.locator.pending.as_ref().unwrap().open);
        })
    });
    redraw(visual);
    assert_frame(visual, "first.txt", t!("locator.matches_one"));

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.locator.cancel_preview();
            this.locator_apply_search_page(page("third.txt"), true, false, window, cx);
            this.locator.streaming = false;
            this.locator_apply_search_page(page("fourth.txt"), false, true, window, cx);
        })
    });
    redraw(visual);
    assert_frame(visual, "first.txt", t!("locator.matches_one"));
    visual.run_until_parked();
    redraw(visual);
    assert_frame(visual, "third.txt", t!("locator.matches_other", count = 2));

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.locator_choose(1, true, window, cx);
            assert_eq!(this.locator_navigation_index(), 1);
        })
    });
    redraw(visual);
    assert_frame(visual, "third.txt", t!("locator.matches_other", count = 2));
    visual.run_until_parked();
    redraw(visual);
    assert_frame(visual, "fourth.txt", t!("locator.matches_other", count = 2));
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn locator_keeps_the_results_and_preview_pixels_while_replacing_a_file_query() -> Result<()> {
    use gpui::HeadlessAppContext;
    use gpui_wgpu::WgpuHeadlessRenderer;

    let temp = tempfile::tempdir()?;
    let repository = test_repository(temp.path())?;
    std::fs::write(repository.root.join("first.rs"), "fn old() {}\n")?;
    std::fs::write(repository.root.join("second.rs"), "fn replacement() {}\n")?;
    let store = Arc::new(Store::new(temp.path().join("state"))?);
    let config = ConfigFile::load(Some(temp.path().join("config.toml")));
    let mut app = HeadlessAppContext::with_platform(
        crate::test_support::text_system(true),
        Arc::new(gpui_kit_assets::AllAssets),
        || Ok(Some(Box::new(WgpuHeadlessRenderer::new()?))),
    );
    app.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
    });
    let viewport = size(px(960.), px(620.));
    let mut workspace = None;
    let window = app
        .open_window(viewport, |window, cx| {
            let view = cx.new(|cx| {
                let mut this =
                    Workspace::with_config(store, config, WorkspaceView::Editor, window, cx);
                this.repository = Some(repository);
                this
            });
            workspace = Some(view.clone());
            cx.new(|cx| Root::new(view, window, cx))
        })?
        .into();
    let workspace = workspace.unwrap();
    let apply = |app: &mut HeadlessAppContext, path: &str| {
        app.update_window(window, |_, window, cx| {
            workspace.update(cx, |this, cx| {
                if !this.locator.open {
                    assert!(this.show_locator(super::Mode::Files, window, cx));
                }
                this.locator.results_current = false;
                this.locator_tab_mut().query.query = path.into();
                let page = Results {
                    items: vec![Entry::file(path.into())],
                    ..Results::default()
                };
                this.locator_apply_search_page(Ok(page), true, false, window, cx);
            })
        })
    };
    let geometry = super::LocatorGeometry::new(viewport, LocatorLayout::default(), None).bounds;
    let frame = |app: &mut HeadlessAppContext| -> Result<_> {
        app.update_window(window, |_, window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        })?;
        let image = app.capture_screenshot(window)?;
        let x = (geometry.left() + px(8.)).as_f32() as u32;
        let y = (geometry.top() + px(88.)).as_f32() as u32;
        let width = (geometry.size.width - px(16.)).as_f32() as u32;
        let height = (geometry.size.height - px(94.)).as_f32() as u32;
        Ok(image::imageops::crop_imm(&image, x, y, width, height).to_image())
    };

    apply(&mut app, "first.rs")?;
    app.run_until_parked();
    let before = frame(&mut app)?;
    apply(&mut app, "second.rs")?;
    assert!(
        frame(&mut app)? == before,
        "the published panes changed while the preview was pending"
    );
    app.run_until_parked();
    assert!(
        frame(&mut app)? != before,
        "the ready replacement should be painted"
    );
    Ok(())
}

#[test]
fn locator_query_aligns_leading_search_icon_and_trailing_options() -> Result<()> {
    let cx = &mut test_app();
    let temp = tempfile::tempdir()?;
    let (workspace, visual) = workspace_window(
        cx,
        Arc::new(Store::new(temp.path().join("state"))?),
        ConfigFile::load(Some(temp.path().join("config.toml"))),
        test_repository(temp.path())?,
    );
    let assert_leading_inset = |visual: &mut VisualTestContext| {
        let field = bounds(visual, "locator-query");
        let icon = bounds(visual, "locator-query-icon");
        let left_inset = icon.left() - field.left();
        let top_inset = icon.top() - field.top();
        let bottom_inset = field.bottom() - icon.bottom();
        assert!(
            (left_inset - top_inset).abs() <= px(0.5)
                && (left_inset - bottom_inset).abs() <= px(0.5),
            "expected equal icon insets, got left={left_inset:?}, top={top_inset:?}, bottom={bottom_inset:?}"
        );
        visual.update(|window, cx| {
            let scaled = field.scale(window.scale_factor());
            let fill = crate::workspace::search_field_background(cx);
            assert!(
                window.painted_quads().iter().any(|quad| {
                    quad.bounds == scaled && quad.background.as_solid() == Some(fill)
                }),
                "missing translucent search background for locator-query"
            );
        });
    };

    visual.simulate_resize(size(px(1050.), px(650.)));
    visual.update(|window, cx| workspace.update(cx, |this, cx| this.open_locator(window, cx)));
    redraw(visual);
    assert_leading_inset(visual);

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.locator_activate_tab(super::Mode::Text, window, cx)
        })
    });
    redraw(visual);
    assert_leading_inset(visual);
    let field = bounds(visual, "locator-query");
    let regex = bounds(visual, "find-regex");
    assert!(
        ((field.right() - regex.right()) - px(3.)).abs() <= px(0.5),
        "expected trailing inset matching find bar (3 px from border), got {:?}",
        field.right() - regex.right()
    );

    visual.simulate_resize(size(px(475.), px(650.)));
    redraw(visual);
    assert_leading_inset(visual);
    let field = bounds(visual, "locator-query");
    let trigger = bounds(visual, "find-options-trigger");
    assert!(
        ((field.right() - trigger.right()) - px(3.)).abs() <= px(0.5),
        "expected narrow trigger inset matching find bar (3 px from border), got {:?}",
        field.right() - trigger.right()
    );
    Ok(())
}

#[test]
fn locator_result_actions_float_compactly_and_reveal_on_hover() -> Result<()> {
    let cx = &mut test_app();
    let temp = tempfile::tempdir()?;
    let repository = test_repository(temp.path())?;
    std::fs::write(
        repository
            .root
            .join("very_long_file_name_to_overlap_floating_actions.rs"),
        "fn main() {}\n",
    )?;
    std::fs::write(repository.root.join("second_file.rs"), "fn helper() {}\n")?;
    let (workspace, visual) = workspace_window(
        cx,
        Arc::new(Store::new(temp.path().join("state"))?),
        ConfigFile::load(Some(temp.path().join("config.toml"))),
        repository,
    );

    visual.simulate_resize(size(px(900.), px(600.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            assert!(this.show_locator(super::Mode::Files, window, cx));
            this.locator.results_current = true;
            this.locator_tab_mut().query.query = "file".into();
            let page = Results {
                items: vec![
                    Entry::file("very_long_file_name_to_overlap_floating_actions.rs".into()),
                    Entry::file("second_file.rs".into()),
                ],
                ..Results::default()
            };
            this.locator_apply_search_page(Ok(page), true, false, window, cx);
        })
    });
    visual.run_until_parked();
    redraw(visual);

    let row = bounds(visual, "locator-result:0");
    let content = bounds(visual, "locator-result-content:0");
    let actions = bounds(visual, "locator-result-actions:0");
    let reveal = bounds(visual, "locator-result-reveal:0");
    let open = bounds(visual, "locator-result-open:0");
    assert!(
        ((row.right() - content.right()) - px(10.)).abs() <= px(0.5),
        "expected result text to use full row width, row={row:?}, content={content:?}"
    );
    assert!(
        content.right() > actions.left(),
        "expected floating actions to overlay text area without reserving width"
    );
    assert_eq!(reveal.size, size(px(20.), px(20.)));
    assert_eq!(open.size, size(px(20.), px(20.)));

    let pill_alpha = |visual: &mut VisualTestContext, mode: ThemeMode| -> Option<f32> {
        let pill = bounds(visual, "locator-result-actions:0");
        visual.update(|window, cx| {
            let scale = window.scale_factor();
            let scaled = pill.scale(scale);
            let elevated = super::Palette::for_mode(mode).elevated;
            let _ = cx.theme();
            window.painted_quads().iter().find_map(|quad| {
                let bg = quad.background.as_solid()?;
                let same_bounds = (quad.bounds.left() - scaled.left()).0.abs() <= 1.5
                    && (quad.bounds.top() - scaled.top()).0.abs() <= 1.5
                    && (quad.bounds.size.width - scaled.size.width).0.abs() <= 1.5
                    && (quad.bounds.size.height - scaled.size.height).0.abs() <= 1.5;
                let same_rgb = (bg.h - elevated.h).abs() < 0.01
                    && (bg.s - elevated.s).abs() < 0.01
                    && (bg.l - elevated.l).abs() < 0.01;
                (same_bounds && same_rgb).then_some(bg.a)
            })
        })
    };

    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        visual.update(|_, cx| crate::workspace::apply_theme(mode, cx));
        visual.simulate_mouse_move(point(px(1.), px(1.)), None, Modifiers::none());
        redraw(visual);
        visual.update(|window, _| {
            let bounds = row.scale(window.scale_factor());
            let selected = super::Palette::for_mode(mode).accent.alpha(0.15);
            let highlight = window
                .painted_quads()
                .into_iter()
                .find(|quad| quad.bounds == bounds && quad.background.as_solid() == Some(selected))
                .expect("selected result background");
            assert_eq!(highlight.corner_radii, gpui::Corners::default());
        });
        assert!(
            pill_alpha(visual, mode).is_none_or(|alpha| alpha <= 0.01),
            "{mode:?}: expected actions hidden when pointer is outside row"
        );

        let row_hover = point(row.left() + px(24.), row.center().y);
        visual.simulate_mouse_move(row_hover, None, Modifiers::none());
        redraw(visual);
        let faint_alpha = pill_alpha(visual, mode)
            .unwrap_or_else(|| panic!("{mode:?}: missing floating pill backdrop on row hover"));
        assert!(
            (faint_alpha - 0.92 * super::LOCATOR_ACTIONS_ROW_HOVER_OPACITY).abs() < 0.03,
            "{mode:?}: expected semi-transparent pill on row hover, got {faint_alpha}"
        );

        visual.simulate_mouse_move(reveal.center(), None, Modifiers::none());
        redraw(visual);
        let full_alpha = pill_alpha(visual, mode)
            .unwrap_or_else(|| panic!("{mode:?}: missing floating pill backdrop on icon hover"));
        assert!(
            (full_alpha - 0.92).abs() < 0.03 && full_alpha > faint_alpha + 0.3,
            "{mode:?}: expected opaque-ish pill on icon hover, got {full_alpha} vs {faint_alpha}"
        );
    }

    visual.simulate_click(open.center(), Modifiers::none());
    visual.run_until_parked();
    redraw(visual);
    visual.update(|_, cx| {
        let this = workspace.read(cx);
        assert!(!this.locator.open);
        assert_eq!(
            this.active_file().map(|file| file.path.as_path()),
            Some(Path::new(
                "very_long_file_name_to_overlap_floating_actions.rs"
            ))
        );
    });
    Ok(())
}

#[test]
fn locator_neutral_colors_blend_with_elevated_surface() {
    let blend = |fg: gpui::Hsla, bg: gpui::Hsla| {
        let fg = gpui::Rgba::from(fg);
        let bg = gpui::Rgba::from(bg);
        let a = fg.a;
        [
            bg.r + a * (fg.r - bg.r),
            bg.g + a * (fg.g - bg.g),
            bg.b + a * (fg.b - bg.b),
        ]
    };
    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        let colors = crate::workspace::theme::Palette::for_mode(mode);
        for (name, translucent, opaque) in [
            ("border", super::locator_border(colors), colors.border),
            ("hover", super::locator_hover(colors), colors.hover),
            ("soft", super::locator_soft(colors), colors.soft),
        ] {
            assert!(
                translucent.a > 0.0 && translucent.a < 0.25,
                "{mode:?} {name}: expected subtle translucent color, got alpha {}",
                translucent.a
            );
            let actual = blend(translucent, colors.elevated);
            let expected = gpui::Rgba::from(opaque);
            for (channel, (actual, expected)) in actual
                .into_iter()
                .zip([expected.r, expected.g, expected.b])
                .enumerate()
            {
                assert!(
                    (actual - expected).abs() < 0.04,
                    "{mode:?} {name} channel {channel}: blended {actual:.3} vs opaque {expected:.3}"
                );
            }
        }
    }
}

use super::*;
use crate::{config::ConfigFile, workspace::WorkspaceView};
use gpui_component::{Theme, WindowExt as _, scroll::ScrollbarMode};
use std::{fs, process::Command, sync::Arc};

fn frame(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
}

#[::core::prelude::v1::test]
fn start_page_recent_files_support_keyboard_open_and_window_reuse() -> anyhow::Result<()> {
    use crate::workspace::app_coordinator::AppCoordinator;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let store = Arc::new(Store::new(root.join("state"))?);
    let config = ConfigFile::load(Some(root.join("config.toml")));
    let mut recent = Vec::new();
    for index in 0..=crate::workspace::app_menu::RECENT_FILE_LIMIT {
        let directory = root.join(format!("folder-{index}"));
        fs::create_dir(&directory)?;
        let path = directory.join("notes.txt");
        fs::write(&path, format!("Notes {index}\n"))?;
        store.record_standalone_opened(&path)?;
        recent.push(path);
    }
    let latest = recent.last().unwrap();
    let app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    let first = app.update(|cx| {
        gpui_component::init(cx);
        AppCoordinator::init(store.clone(), config, cx);
        crate::workspace::app_menu::init(cx);
        cx.set_reduce_motion(true);
        AppCoordinator::open_repository_window(None, None, true, false, cx)
    })?;
    let mut visual = VisualTestContext::from_window(first, &app);
    visual.simulate_resize(size(px(740.), px(480.)));
    let open_menu = |visual: &mut VisualTestContext| {
        frame(visual);
        let trigger = visual.debug_bounds("recent-files-start").unwrap();
        visual.simulate_click(trigger.center(), Modifiers::none());
        frame(visual);
    };
    let latest_row: &'static str = format!("recent-file-start:{}", paths::display(latest)).leak();
    let oldest_row: &'static str =
        format!("recent-file-start:{}", paths::display(&recent[0])).leak();
    open_menu(&mut visual);
    let first_row = visual.debug_bounds(latest_row).unwrap();
    assert!(first_row.top() >= px(0.) && first_row.bottom() <= px(480.));
    let trigger = visual.debug_bounds("recent-files-start").unwrap();
    assert!(visual.debug_bounds("popup-menu-surface").unwrap().bottom() <= trigger.top());
    assert!(visual.debug_bounds(oldest_row).is_none());
    visual.simulate_keystrokes("escape");
    frame(&mut visual);
    assert!(visual.debug_bounds(latest_row).is_none());

    open_menu(&mut visual);
    visual.simulate_keystrokes("down enter");
    app.run_until_parked();
    app.read(|cx| {
        assert_eq!(cx.windows(), [first]);
        let ws = AppCoordinator::active_workspace_and_window(cx).unwrap().1;
        assert_eq!(ws.read(cx).standalone_active_path(), Some(latest.as_path()));
    });

    let start =
        app.update(|cx| AppCoordinator::open_repository_window(None, None, true, false, cx))?;
    let mut visual = VisualTestContext::from_window(start, &app);
    let missing = root.join("deleted.txt");
    store.record_standalone_opened(&missing)?;
    open_menu(&mut visual);
    visual.simulate_keystrokes("down enter");
    app.run_until_parked();
    visual.update(|window, cx| {
        assert!(cx.windows().contains(&start));
        assert!(!window.notifications(cx).is_empty());
    });

    store.record_standalone_opened(latest)?;
    open_menu(&mut visual);
    visual.simulate_keystrokes("down enter");
    app.run_until_parked();
    app.read(|cx| {
        assert_eq!(cx.windows(), [first]);
        assert_eq!(cx.active_window(), Some(first));
    });

    let another = &recent[recent.len() - 2];
    store.record_standalone_opened(another)?;
    let start =
        app.update(|cx| AppCoordinator::open_repository_window(None, None, true, false, cx))?;
    let mut visual = VisualTestContext::from_window(start, &app);
    open_menu(&mut visual);
    let row = format!("recent-file-start:{}", paths::display(another)).leak();
    let position = visual.debug_bounds(row).unwrap().center();
    visual.simulate_click(position, Modifiers::none());
    app.run_until_parked();
    app.read(|cx| {
        assert_eq!(cx.windows(), [first]);
        let ws = AppCoordinator::active_workspace_and_window(cx).unwrap().1;
        let ws = ws.read(cx);
        assert_eq!(ws.tabs.paths(), &[latest.clone(), another.clone()]);
        assert_eq!(ws.standalone_active_path(), Some(another.as_path()));
    });

    let mut visual = VisualTestContext::from_window(first, &app);
    frame(&mut visual);
    app.update(|cx| {
        cx.dispatch_action(&crate::workspace::app_menu::OpenRecentFile(latest.clone()))
    });
    app.run_until_parked();
    app.read(|cx| {
        assert_eq!(cx.windows(), [first]);
        let ws = AppCoordinator::active_workspace_and_window(cx).unwrap().1;
        assert_eq!(ws.read(cx).standalone_active_path(), Some(latest.as_path()));
    });

    app.update(|cx| {
        cx.dispatch_action(&crate::workspace::app_menu::OpenRecentFile(missing.clone()))
    });
    frame(&mut visual);
    visual.update(|window, cx| assert!(!window.notifications(cx).is_empty()));
    Ok(())
}

#[::core::prelude::v1::test]
fn start_page_file_picker_can_cancel_or_open_a_document_in_place() -> anyhow::Result<()> {
    use crate::workspace::{OpenLocalFile, app_coordinator::AppCoordinator};

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let path = root.join("notes.md");
    fs::write(&path, "# Notes\n")?;
    let store = Arc::new(Store::new(root.join("state"))?);
    let config = ConfigFile::load(Some(root.join("config.toml")));
    let app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    let handle = app.update(|cx| {
        gpui_component::init(cx);
        AppCoordinator::init(store.clone(), config, cx);
        AppCoordinator::open_repository_window(None, None, true, false, cx)
    })?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    frame(&mut visual);
    visual.dispatch_action(OpenLocalFile);
    assert!(app.did_prompt_for_paths());
    app.simulate_path_prompt_response(|_| None);
    frame(&mut visual);
    app.read(|cx| {
        let (start, workspace) = AppCoordinator::active_workspace_and_window(cx).unwrap();
        assert_eq!(start, handle);
        assert!(workspace.read(cx).start_page_available());
    });
    visual.dispatch_action(OpenLocalFile);
    app.simulate_path_prompt_response(|_| Some(vec![path.clone()]));
    frame(&mut visual);
    app.read(|cx| {
        let (start, workspace) = AppCoordinator::active_workspace_and_window(cx).unwrap();
        assert_eq!(start, handle);
        let ws = workspace.read(cx);
        assert!(ws.standalone_state.standalone);
        assert_eq!(ws.view, WorkspaceView::Docs);
        assert_eq!(ws.standalone_active_path(), Some(path.as_path()));
    });
    Ok(())
}

#[::core::prelude::v1::test]
fn start_page_recent_file_activates_an_inactive_document_in_the_existing_reader()
-> anyhow::Result<()> {
    use crate::workspace::{app_coordinator::AppCoordinator, app_menu};

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let notes = root.join("notes.md");
    let guide = root.join("guide.md");
    fs::write(&notes, "# Notes\n")?;
    fs::write(&guide, "# Guide\n")?;
    let store = Arc::new(Store::new(root.join("state"))?);
    let config = ConfigFile::load(Some(root.join("config.toml")));
    let app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    let reader = app.update(|cx| {
        gpui_component::init(cx);
        AppCoordinator::init(store, config, cx);
        app_menu::init(cx);
        AppCoordinator::open_local_files(vec![notes.clone()], None, true, None, None, false, cx)
            .map(|handles| handles[0])
    })?;
    app.run_until_parked();
    app.update(|cx| {
        AppCoordinator::open_local_files(vec![guide.clone()], None, true, None, None, false, cx)
    })?;
    app.run_until_parked();
    app.read(|cx| {
        let (active, ws) = AppCoordinator::active_workspace_and_window(cx).unwrap();
        assert_eq!(active, reader);
        assert_eq!(ws.read(cx).standalone_active_path(), Some(guide.as_path()));
    });

    let start =
        app.update(|cx| AppCoordinator::open_repository_window(None, None, true, false, cx))?;
    let mut visual = VisualTestContext::from_window(start, &app);
    frame(&mut visual);
    visual.dispatch_action(app_menu::OpenRecentFile(notes.clone()));
    app.run_until_parked();
    app.read(|cx| {
        assert_eq!(cx.windows(), [reader]);
        let ws = AppCoordinator::active_workspace_and_window(cx).unwrap().1;
        let ws = ws.read(cx);
        assert_eq!(ws.view, WorkspaceView::Docs);
        assert_eq!(ws.standalone_active_path(), Some(notes.as_path()));
    });
    Ok(())
}

#[::core::prelude::v1::test]
fn start_page_file_picker_routes_to_existing_repository_and_standalone_windows()
-> anyhow::Result<()> {
    use crate::workspace::{
        OpenLocalFile, OpenLocalFileStandalone, app_coordinator::AppCoordinator,
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let repository = root.join("repo");
    fs::create_dir(&repository)?;
    assert!(
        Command::new("git")
            .arg("init")
            .arg("-q")
            .current_dir(&repository)
            .status()?
            .success()
    );
    let project_file = repository.join("project.txt");
    let local_file = root.join("local.txt");
    fs::write(&project_file, "Project\n")?;
    fs::write(&local_file, "Local\n")?;
    let store = Arc::new(Store::new(root.join("state"))?);
    let config = ConfigFile::load(Some(root.join("config.toml")));
    let app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    let (repository, standalone) = app.update(|cx| {
        gpui_component::init(cx);
        AppCoordinator::init(store, config, cx);
        let repository = AppCoordinator::open_repository_window(
            Some(Location {
                root: repository,
                file: None,
            }),
            Some(WorkspaceView::Editor),
            true,
            false,
            cx,
        )?;
        let standalone = AppCoordinator::open_local_files(
            vec![local_file.clone()],
            None,
            true,
            None,
            None,
            false,
            cx,
        )?[0];
        Ok::<_, anyhow::Error>((repository, standalone))
    })?;
    app.run_until_parked();
    let start =
        app.update(|cx| AppCoordinator::open_repository_window(None, None, true, false, cx))?;
    let mut visual = VisualTestContext::from_window(start, &app);
    frame(&mut visual);
    visual.dispatch_action(OpenLocalFile);
    app.simulate_path_prompt_response(|_| Some(vec![project_file.clone()]));
    app.run_until_parked();
    app.read(|cx| {
        assert!(!cx.windows().contains(&start));
        let (active, ws) = AppCoordinator::active_workspace_and_window(cx).unwrap();
        assert_eq!(active, repository);
        assert_eq!(ws.read(cx).tabs.paths(), [PathBuf::from("project.txt")]);
    });

    let start =
        app.update(|cx| AppCoordinator::open_repository_window(None, None, true, false, cx))?;
    let mut visual = VisualTestContext::from_window(start, &app);
    frame(&mut visual);
    visual.dispatch_action(OpenLocalFileStandalone);
    app.simulate_path_prompt_response(|_| Some(vec![project_file.clone()]));
    app.run_until_parked();
    app.read(|cx| {
        assert_eq!(cx.windows().len(), 2);
        assert!(!cx.windows().contains(&start));
        let (active, ws) = AppCoordinator::active_workspace_and_window(cx).unwrap();
        assert_eq!(active, standalone);
        let ws = ws.read(cx);
        assert_eq!(ws.tabs.paths(), &[local_file, project_file.clone()]);
        assert_eq!(ws.standalone_active_path(), Some(project_file.as_path()));
    });
    Ok(())
}

#[cfg(unix)]
#[::core::prelude::v1::test]
fn start_page_recent_file_recovers_a_draft_when_disk_access_is_denied() -> anyhow::Result<()> {
    use crate::workspace::app_coordinator::AppCoordinator;
    use std::{io::ErrorKind, os::unix::fs::PermissionsExt as _};

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let path = root.join("private.txt");
    fs::write(&path, "On disk\n")?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000))?;
    match fs::File::open(&path) {
        Ok(_) => return Ok(()), // A privileged test process can still read this file.
        Err(error) => assert_eq!(error.kind(), ErrorKind::PermissionDenied),
    }
    let store = Arc::new(Store::new(root.join("state"))?);
    let draft = "Recovered draft\n";
    store.update_editor_draft(None, &path, Some([0; 32]), Some(draft))?;
    store.record_standalone_opened(&path)?;
    let config = ConfigFile::load(Some(root.join("config.toml")));
    let app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    let start = app.update(|cx| {
        gpui_component::init(cx);
        AppCoordinator::init(store, config, cx);
        cx.set_reduce_motion(true);
        AppCoordinator::open_repository_window(None, None, true, false, cx)
    })?;
    let mut visual = VisualTestContext::from_window(start, &app);
    visual.simulate_resize(size(px(740.), px(480.)));
    frame(&mut visual);
    let button = visual.debug_bounds("recent-files-start").unwrap().center();
    visual.simulate_click(button, Modifiers::none());
    frame(&mut visual);
    visual.simulate_keystrokes("down enter");
    app.run_until_parked();
    app.read(|cx| {
        assert_eq!(cx.windows(), [start]);
        let ws = AppCoordinator::active_workspace_and_window(cx).unwrap().1;
        let ws = ws.read(cx);
        assert_eq!(ws.standalone_active_path(), Some(path.as_path()));
        let file = ws.active_file().unwrap();
        assert_eq!(file.editor.read(cx).text().to_string(), draft);
        assert_eq!(
            file.document.disk_issue,
            Some(crate::repository::FileReadIssue::PermissionDenied)
        );
    });
    Ok(())
}

#[::core::prelude::v1::test]
fn repository_tooltips_reveal_clipped_labels_and_shortened_paths() -> anyhow::Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let current = root.join("repository-label");
    let recent = root.join("recent-repository-with-a-name-long-enough-to-truncate-in-the-picker");
    let store = Arc::new(Store::new(root.join("state"))?);
    for path in [&current, &recent] {
        fs::create_dir(path)?;
        assert!(
            Command::new("git")
                .args(["init", "-qb", "feature/long-name"])
                .current_dir(path)
                .status()?
                .success()
        );
        store.remember_repository(&Repository::open(path)?)?;
    }
    let config = ConfigFile::load(Some(root.join("config.toml")));
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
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
        gpui_component::Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.repository_ui.home = None;
            this.open_repository(
                Location {
                    root: current.clone(),
                    file: None,
                },
                window,
                cx,
            );
        });
    });

    let hover = |visual: &mut VisualTestContext, label| {
        visual.simulate_mouse_move(point(px(10.), px(110.)), None, Modifiers::none());
        frame(visual);
        let bounds = visual.debug_bounds(label).expect(label);
        visual.simulate_mouse_move(bounds.center(), None, Modifiers::none());
        visual.executor().advance_clock(Duration::from_secs(1));
        frame(visual);
    };
    let trigger_labels = [
        (
            "overflow-label:repository-label",
            "overflow-label-tooltip:repository-label",
        ),
        (
            "overflow-label:feature/long-name",
            "overflow-label-tooltip:feature/long-name",
        ),
    ];
    visual.simulate_resize(size(px(620.), px(540.)));
    frame(visual);
    for (label, tooltip) in trigger_labels {
        hover(visual, label);
        assert!(
            visual.debug_bounds(tooltip).is_some(),
            "{label} in a narrow window"
        );
    }

    visual.simulate_resize(size(px(1600.), px(680.)));
    frame(visual);
    for (label, tooltip) in trigger_labels {
        hover(visual, label);
        assert!(
            visual.debug_bounds(tooltip).is_none(),
            "{label} in a wide window"
        );
    }

    let trigger = visual.debug_bounds("repository-menu-trigger").unwrap();
    visual.simulate_click(trigger.center(), Modifiers::none());
    frame(visual);
    let full_path_tooltip = "repository-full-path-tooltip";
    let current_overflow = format!("overflow-label-tooltip:{}", paths::display(&current)).leak();
    hover(visual, "current-repository-path");
    assert!(visual.debug_bounds(current_overflow).is_none());
    assert!(visual.debug_bounds(full_path_tooltip).is_none());

    let recent_overflow = format!("overflow-label-tooltip:{}", paths::display(&recent)).leak();
    hover(visual, "recent-repository-path");
    assert!(visual.debug_bounds(recent_overflow).is_some());
    assert!(visual.debug_bounds(full_path_tooltip).is_none());

    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.repository_ui.home = Some(root.clone());
            cx.notify();
        });
    });
    frame(visual);
    for path in ["current-repository-path", "recent-repository-path"] {
        hover(visual, path);
        assert!(visual.debug_bounds(full_path_tooltip).is_some(), "{path}");
    }
    Ok(())
}

#[::core::prelude::v1::test]
fn repository_picker_keeps_switches_in_place_and_submits_the_displayed_action() -> anyhow::Result<()>
{
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let current = root.join("current");
    let sandbox = root.join("sandbox");
    let nested = sandbox.join("nested");
    let store = Arc::new(Store::new(root.join("state"))?);
    let other_repos = (0..7).map(|ix| sandbox.join(format!("other-{ix}")));
    for path in [current.clone(), nested.clone()]
        .into_iter()
        .chain(other_repos)
    {
        fs::create_dir_all(&path)?;
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(&path)
                .status()?
                .success()
        );
        store.remember_repository(&Repository::open(&path)?)?;
    }
    let config = ConfigFile::load(Some(root.join("config.toml")));
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    app.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
    });
    let (workspace, visual) = app.add_window_view(|window, cx| {
        Workspace::with_config(store, config, WorkspaceView::Editor, window, cx)
    });
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.repository_ui.home = Some(root.join("empty-home"));
            workspace.open_repository(
                Location {
                    root: current.clone(),
                    file: None,
                },
                window,
                cx,
            );
        });
    });
    frame(visual);
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            assert_eq!(workspace.repository.as_ref().unwrap().root, current);
            workspace.choose_repository(&OpenRepository, window, cx);
        });
    });

    const SELECTORS: [&str; 5] = [
        "repository-picker-surface",
        "repository-location:local",
        "repository-location:ssh",
        "repository-tab-recent",
        "repository-tab-browse",
    ];
    let click = |visual: &mut VisualTestContext, position| {
        visual.simulate_click(position, Modifiers::none());
        frame(visual);
    };
    for (width, height) in [(1000., 720.), (740., 480.)] {
        visual.simulate_resize(size(px(width), px(height)));
        frame(visual);
        let bounds = SELECTORS.map(|id| visual.debug_bounds(id).expect(id));
        let path_button = visual.debug_bounds("submit-repository").unwrap();
        assert_eq!(path_button.size.width, path_button.size.height);
        let fixed_header = |visual: &mut VisualTestContext| {
            assert_eq!(
                visual.debug_bounds(SELECTORS[0]).unwrap().origin,
                bounds[0].origin
            );
            for (id, bounds) in SELECTORS[1..3]
                .iter()
                .copied()
                .zip(bounds[1..3].iter().copied())
            {
                assert_eq!(
                    visual.debug_bounds(id),
                    Some(bounds),
                    "{id} at {width} × {height}"
                );
            }
        };
        let fixed_tabs = |visual: &mut VisualTestContext, tabs| {
            assert_eq!(
                [SELECTORS[3], SELECTORS[4]].map(|id| visual.debug_bounds(id).unwrap()),
                tabs
            );
        };
        let local_tabs = [bounds[3], bounds[4]];
        click(visual, bounds[4].center());
        fixed_header(visual);
        fixed_tabs(visual, local_tabs);
        click(visual, bounds[4].center());
        fixed_header(visual);
        fixed_tabs(visual, local_tabs);
        visual.update(|_, cx| {
            let ui = &workspace.read(cx).repository_ui;
            assert!(ui.tab == PickerTab::Browse);
            assert_eq!(ui.directory.as_ref().unwrap().path, root);
        });
        click(visual, bounds[2].center());
        fixed_header(visual);
        let ssh_tabs = [SELECTORS[3], SELECTORS[4]].map(|id| visual.debug_bounds(id).unwrap());
        assert!(ssh_tabs[0].top() > local_tabs[0].top());
        let remote_button = visual.debug_bounds("submit-repository").unwrap();
        let host_button = visual.debug_bounds("select-ssh-host").unwrap();
        assert_eq!(remote_button.size, path_button.size);
        assert_eq!(remote_button.size.height, host_button.size.height);
        assert_eq!(remote_button.right(), host_button.right());
        assert!(host_button.size.width < px(120.));
        click(visual, bounds[2].center());
        visual.update(|window, cx| {
            workspace.update(cx, |workspace, cx| {
                let ui = &mut workspace.repository_ui;
                assert!(ui.remote.active);
                ui.remote
                    .input()
                    .update(cx, |input, cx| input.set_value("", window, cx));
                ui.input()
                    .update(cx, |input, cx| input.set_value("/srv/project", window, cx));
                assert_eq!(ui.path_action(cx), (PathAction::ConnectAndGo, None));
                ui.remote
                    .input()
                    .update(cx, |input, cx| input.set_value("devbox", window, cx));
                assert_eq!(
                    ui.path_action(cx),
                    (
                        PathAction::ConnectAndGo,
                        Some(PathBuf::from("/srv/project"))
                    )
                );
                ui.remote.error = Some("Connection failed. ".repeat(30));
                cx.notify();
            });
        });
        frame(visual);
        fixed_header(visual);
        let error_tabs = [SELECTORS[3], SELECTORS[4]].map(|id| visual.debug_bounds(id).unwrap());
        assert!(error_tabs[0].top() > ssh_tabs[0].top());
        click(visual, error_tabs[0].center());
        fixed_header(visual);
        fixed_tabs(visual, error_tabs);
        click(visual, bounds[1].center());
        fixed_header(visual);
        fixed_tabs(visual, local_tabs);
    }

    visual.update(|_, cx| Theme::set_scrollbar_mode(ScrollbarMode::Always, cx));
    frame(visual);
    let tabs = visual.debug_bounds("repository-picker-tabs").unwrap();
    let recent_id = format!("recent-row:{}", current.display()).leak();
    let recent = visual.debug_bounds(recent_id).unwrap();
    let gutter_x = tabs.right() + px(5.);
    assert_eq!(recent.right(), tabs.right());
    click(visual, point(gutter_x, recent.bottom() + px(90.)));
    assert!(visual.debug_bounds(recent_id).unwrap().top() < recent.top());

    let browse = visual
        .debug_bounds("repository-tab-browse")
        .unwrap()
        .center();
    click(visual, browse);
    let enter_path = |visual: &mut VisualTestContext, path: &Path, expected| {
        visual.update(|window, cx| {
            workspace.update(cx, |workspace, cx| {
                let ui = &workspace.repository_ui;
                ui.input().update(cx, |input, cx| {
                    input.set_value(paths::display(path), window, cx)
                });
                assert_eq!(ui.path_action(cx), (expected, Some(path.to_owned())));
            });
        });
        frame(visual);
    };
    let submit = |visual: &mut VisualTestContext| {
        let position = visual.debug_bounds("submit-repository").unwrap().center();
        click(visual, position);
    };
    enter_path(visual, &current, PathAction::Open);
    enter_path(visual, &sandbox, PathAction::Browse);
    submit(visual);
    visual.update(|_, cx| {
        let workspace = workspace.read(cx);
        assert!(workspace.repository_ui.picker_open);
        assert_eq!(
            workspace.repository_ui.directory.as_ref().unwrap().path,
            sandbox
        );
    });
    let label = paths::display(&nested);
    let row_id = format!("browse-directory-row:{label}").leak();
    let arrow_id = format!("open-listed-directory:{label}").leak();
    let row = visual.debug_bounds(row_id).unwrap();
    let arrow = visual.debug_bounds(arrow_id).unwrap();
    let browse_position = point(row.left() + px(24.), row.center().y);
    assert_eq!(row.right(), tabs.right());
    assert_eq!(arrow.right(), row.right());
    assert_eq!(arrow.top(), row.top());
    assert_eq!(arrow.bottom(), row.bottom());
    for position in [browse_position, arrow.center()] {
        visual.simulate_mouse_move(position, None, Modifiers::none());
        frame(visual);
        visual.update(|window, cx| {
            let hover = Palette::for_mode(cx.theme().mode).hover;
            let bounds = row.scale(window.scale_factor());
            assert!(window.painted_quads().iter().any(|quad| {
                quad.bounds == bounds && quad.background.as_solid() == Some(hover)
            }));
        });
    }
    click(visual, point(gutter_x, row.bottom() + px(80.)));
    assert!(visual.debug_bounds(row_id).unwrap().top() < row.top());

    enter_path(visual, &sandbox, PathAction::Browse);
    submit(visual);
    click(visual, browse_position);
    visual.update(|_, cx| {
        let workspace = workspace.read(cx);
        assert!(workspace.repository_ui.picker_open);
        assert_eq!(
            workspace.repository_ui.directory.as_ref().unwrap().path,
            nested
        );
        assert_eq!(workspace.repository.as_ref().unwrap().root, current);
    });

    enter_path(visual, &nested, PathAction::Open);
    enter_path(visual, &root.join("missing"), PathAction::OpenOrBrowse);
    submit(visual);
    visual.update(|_, cx| assert!(workspace.read(cx).repository_ui.error.is_some()));
    enter_path(visual, &nested, PathAction::Open);
    submit(visual);
    visual.update(|_, cx| {
        let workspace = workspace.read(cx);
        assert!(!workspace.repository_ui.picker_open);
        assert_eq!(workspace.repository.as_ref().unwrap().root, nested);
    });
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.choose_repository(&OpenRepository, window, cx);
        });
    });
    frame(visual);
    click(visual, browse);
    enter_path(visual, &sandbox, PathAction::Browse);
    submit(visual);
    let target = sandbox.join("other-0");
    let action_id = format!("open-listed-directory:{}", paths::display(&target)).leak();
    let action = visual.debug_bounds(action_id).unwrap();
    click(visual, action.center());
    visual.update(|_, cx| {
        let workspace = workspace.read(cx);
        assert!(!workspace.repository_ui.picker_open);
        assert_eq!(workspace.repository.as_ref().unwrap().root, target);
    });
    Ok(())
}

#[::core::prelude::v1::test]
fn repository_menu_reveals_projects_focused_by_keyboard() -> anyhow::Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let state = root.join("state");
    let store = Store::new(state.clone())?;
    let projects: Vec<_> = (0..32)
        .map(|ix| root.join(format!("project-{ix}")))
        .collect();
    for path in &projects {
        fs::create_dir(path)?;
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(path)
                .status()?
                .success()
        );
        store.remember_repository(&Repository::open(path)?)?;
    }
    let store = Arc::new(Store::new(state)?);
    let config = ConfigFile::load(Some(root.join("config.toml")));
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    app.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
    });
    let (workspace, visual) = app.add_window_view(|window, cx| {
        Workspace::with_config(store, config, WorkspaceView::Editor, window, cx)
    });
    visual.simulate_resize(size(px(740.), px(480.)));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| workspace.restore_repository(window, cx));
    });
    frame(visual);
    let trigger = visual
        .debug_bounds("repository-menu-trigger")
        .unwrap()
        .center();
    visual.simulate_click(trigger, Modifiers::none());
    frame(visual);
    let project_row = format!("recent-repository:{}", projects[2].display()).leak();
    let viewport = visual.debug_bounds("repository-menu-lists").unwrap();
    assert!(visual.debug_bounds(project_row).unwrap().top() >= viewport.bottom());
    visual.update(|_, cx| {
        let actual: Vec<_> = workspace
            .read(cx)
            .quick_recents()
            .map(|item| &item.root)
            .collect();
        assert_eq!(actual, projects[2..31].iter().rev().collect::<Vec<_>>());
    });

    // Up wraps to the fixed footer, then moves into the last project.
    for _ in 0..2 {
        visual.simulate_keystrokes("up");
        frame(visual);
    }
    let row = visual.debug_bounds(project_row).unwrap();
    assert!(row.top() >= viewport.top() && row.bottom() <= viewport.bottom());

    // Move up far enough to reveal the first project again, then open it.
    for _ in 0..28 {
        visual.simulate_keystrokes("up");
        frame(visual);
    }
    let first_row = format!("recent-repository:{}", projects[30].display()).leak();
    let row = visual.debug_bounds(first_row).unwrap();
    assert!(row.top() >= viewport.top() && row.bottom() <= viewport.bottom());
    let keystroke = Keystroke::parse("enter").unwrap();
    visual.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    visual.simulate_event(KeyUpEvent { keystroke });
    frame(visual);
    visual.update(|_, cx| {
        let workspace = workspace.read(cx);
        assert_eq!(workspace.repository.as_ref().unwrap().root, projects[30]);
        assert_eq!(
            workspace.store.recent_repositories().unwrap()[0].root,
            projects[30]
        );
    });
    Ok(())
}

#[::core::prelude::v1::test]
fn repository_menu_scrollbar_uses_the_popover_right_padding() -> anyhow::Result<()> {
    use gpui_component::scroll::ScrollbarMode;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let state = root.join("state");
    let store = Store::new(state.clone())?;
    let projects: Vec<_> = (0..24)
        .map(|ix| root.join(format!("project-{ix}")))
        .collect();
    for path in &projects {
        fs::create_dir(path)?;
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(path)
                .status()?
                .success()
        );
        store.remember_repository(&Repository::open(path)?)?;
    }
    let store = Arc::new(Store::new(state)?);
    let config = ConfigFile::load(Some(root.join("config.toml")));
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    app.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
        gpui_component::Theme::set_scrollbar_mode(ScrollbarMode::Always, cx);
    });
    let (workspace, visual) = app.add_window_view(|window, cx| {
        Workspace::with_config(store, config, WorkspaceView::Editor, window, cx)
    });
    visual.simulate_resize(size(px(740.), px(480.)));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| workspace.restore_repository(window, cx));
    });
    frame(visual);
    let trigger = visual
        .debug_bounds("repository-menu-trigger")
        .unwrap()
        .center();
    visual.simulate_click(trigger, Modifiers::none());
    frame(visual);

    let viewport = visual.debug_bounds("repository-menu-lists").unwrap();
    let row = visual
        .debug_bounds(format!("recent-repository:{}", projects[22].display()).leak())
        .unwrap();
    let (surface, thumb, device_pixel) = visual.update(|window, _| {
        let scale = window.scale_factor();
        let quads = window.painted_quads();
        let bounds = |quad: &Quad| quad.bounds.map(|value| px(value.0 / scale));
        let surface = quads
            .iter()
            .find(|quad| {
                let bounds = bounds(quad);
                quad.border_widths.left.0 > 0.
                    && quad.border_widths.right.0 > 0.
                    && bounds.left() < row.left()
                    && bounds.top() < viewport.top()
                    && bounds.bottom() > viewport.bottom()
                    && (bounds.right() - viewport.right()).abs() <= px(2.)
            })
            .map(bounds)
            .expect("the repository menu paints a bordered surface");
        let thumb = quads
            .iter()
            .map(bounds)
            .find(|bounds| {
                (bounds.size.width - px(4.)).abs() < px(0.1)
                    && (bounds.center().x - viewport.right()).abs() < px(10.)
                    && bounds.top() >= viewport.top()
                    && bounds.bottom() <= viewport.bottom()
                    && bounds.size.height > px(18.)
            })
            .expect("the repository menu paints a thin scrollbar thumb");
        (surface, thumb, px(1. / scale))
    });
    assert!((row.left() - surface.left() - (surface.right() - row.right())).abs() <= device_pixel);
    assert!(
        thumb.left() >= row.right() && thumb.right() <= viewport.right(),
        "thumb {thumb:?}, row {row:?}, viewport {viewport:?}"
    );
    let thumb_left_gap = thumb.left() - row.right();
    let thumb_right_gap = viewport.right() - thumb.right();
    assert!((thumb_left_gap - thumb_right_gap).abs() <= device_pixel);
    Ok(())
}

#[::core::prelude::v1::test]
fn repository_path_completion_preserves_undo_redo() -> anyhow::Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let target = root.join("alpha-project");
    fs::create_dir(&target)?;
    fs::write(root.join("config.toml"), "")?;
    let store = Arc::new(Store::new(root.join("state"))?);
    let config = ConfigFile::load(Some(root.join("config.toml")));
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    app.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
    });
    let (workspace, visual) = app.add_window_view(|window, cx| {
        Workspace::with_config(store, config, WorkspaceView::Editor, window, cx)
    });
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.repository_ui.home = Some(root.join("empty-home"));
            workspace.choose_repository(&OpenRepository, window, cx);
        });
    });
    frame(visual);

    let typed = format!("{}/alp", root.display());
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.repository_ui.input().update(cx, |input, cx| {
                input.focus(window, cx);
            });
        });
    });
    visual.simulate_input(&typed);
    frame(visual);

    let expected_completed = format!("{}/", target.display());
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.choose_path_completion(target.clone(), window, cx);
        });
    });
    frame(visual);
    let value = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .repository_ui
                .input()
                .read(cx)
                .value()
                .to_string()
        })
    };
    assert_eq!(value(visual), expected_completed);

    let (undo, redo) = if cfg!(target_os = "macos") {
        ("cmd-z", "cmd-shift-z")
    } else {
        ("ctrl-z", "ctrl-shift-z")
    };
    visual.simulate_keystrokes(undo);
    frame(visual);
    assert_eq!(value(visual), typed);

    visual.simulate_keystrokes(redo);
    frame(visual);
    assert_eq!(value(visual), expected_completed);
    Ok(())
}

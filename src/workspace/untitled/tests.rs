use std::process::Command;

use gpui::{TestAppContext, TestDispatcher};
use gpui_component::{Root, input::Undo};

use super::*;
use crate::workspace::app_coordinator::AppCoordinator;

fn app(root: &Path) -> Result<TestAppContext> {
    let store = Arc::new(Store::new(root.join("state"))?);
    let config = ConfigFile::load(Some(root.join("config.toml")));
    let app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    app.update(|cx| {
        gpui_component::init(cx);
        AppCoordinator::init(store, config, cx);
        app_menu::init(cx);
        cx.bind_keys([KeyBinding::new(new_file_key(), NewFile, None)]);
    });
    Ok(app)
}

fn new_file_key() -> &'static str {
    if cfg!(target_os = "macos") {
        "cmd-n"
    } else {
        "ctrl-n"
    }
}

fn workspace(app: &mut TestAppContext, handle: AnyWindowHandle) -> Result<Entity<Workspace>> {
    app.update_window(handle, |root, window, cx| {
        let workspace = root
            .downcast::<Root>()
            .unwrap()
            .read(cx)
            .view()
            .clone()
            .downcast::<Workspace>()
            .unwrap();
        window.draw(cx).clear(cx);
        workspace
    })
}

fn repo(root: &Path, name: &str) -> Result<PathBuf> {
    let path = root.join(name);
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&path)
            .status()?
            .success()
    );
    fs::write(path.join("existing.txt"), "existing\n")?;
    Ok(path)
}

fn open_repo(app: &mut TestAppContext, root: &Path) -> Result<AnyWindowHandle> {
    app.update(|cx| {
        AppCoordinator::open_repository_window(
            Some(Location {
                root: root.to_owned(),
                file: Some(PathBuf::from("existing.txt")),
            }),
            Some(WorkspaceView::Editor),
            true,
            false,
            cx,
        )
    })
}

fn edit(
    app: &mut TestAppContext,
    handle: AnyWindowHandle,
    workspace: &Entity<Workspace>,
    text: &str,
) -> Result<(PathBuf, Entity<EditorState>)> {
    app.update_window(handle, |_, window, cx| {
        let this = workspace.read(cx);
        let path = this.tabs.active().unwrap().to_owned();
        assert!(is_untitled(&path));
        let editor = this.files[&path].editor.clone();
        editor.update(cx, |editor, cx| editor.insert(text, window, cx));
        window.draw(cx).clear(cx);
        (path, editor)
    })
}

fn cli_request(root: &Path, args: &[&str]) -> Result<crate::instance::LaunchRequest> {
    use crate::instance::{CliCommand, parse_cli_args};

    let CliCommand::Launch(request) = parse_cli_args(args.iter().map(|arg| (*arg).into()), root)?
    else {
        unreachable!("Test arguments should launch Stroll");
    };
    Ok(request)
}

#[::core::prelude::v1::test]
fn local_cli_opens_named_drafts_and_creates_even_an_empty_file_on_save() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let existing = root.join("existing.md");
    fs::write(&existing, "Existing document\n")?;
    let destination = root.join("nested/notes/draft.md");
    let mut app = app(&root)?;
    let handle = app.update(|cx| {
        AppCoordinator::handle_launch_request(
            cli_request(&root, &["existing.md", "nested/notes/draft.md"])?,
            None,
            cx,
        )?;
        Ok::<_, anyhow::Error>(AppCoordinator::find_standalone_window(cx).unwrap())
    })?;
    let view = workspace(&mut app, handle)?;
    app.update(|cx| {
        let this = view.read(cx);
        assert_eq!(this.view, WorkspaceView::Editor);
        assert_eq!(this.tab_labels(), ["existing.md", "draft.md"]);
        let key = this.tabs.active().unwrap();
        assert!(this.tab_is_dirty(key));
        assert_eq!(this.active_file().unwrap().editor.read(cx).text(), "");
    });
    assert!(!root.join("nested").exists());

    app.dispatch_action(handle, SaveFile);
    app.run_until_parked();
    assert_eq!(fs::read(&destination)?, b"");
    assert_eq!(fs::read_to_string(existing)?, "Existing document\n");
    app.read(|cx| {
        let this = view.read(cx);
        assert_eq!(this.tabs.active(), Some(destination.as_path()));
        assert!(!this.tab_is_dirty(&destination));
    });
    Ok(())
}

#[::core::prelude::v1::test]
fn local_repo_cli_keeps_the_draft_if_the_target_appears() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let repo = repo(&root, "repo")?;
    let destination = repo.join("nested/draft.txt");
    let discarded = repo.join("discarded/draft.txt");
    let mut app = app(&root)?;
    let request = cli_request(&repo, &[".", "nested/draft.txt"])?;
    let handle = app.update(|cx| {
        AppCoordinator::handle_launch_request(request.clone(), None, cx)?;
        Ok::<_, anyhow::Error>(cx.active_window().unwrap())
    })?;
    app.run_until_parked();
    let view = workspace(&mut app, handle)?;
    assert!(!destination.parent().unwrap().exists());
    let (draft, editor) = edit(&mut app, handle, &view, "Draft contents\n")?;
    app.update(|cx| AppCoordinator::handle_forwarded_launch_request(request, None, cx))?;
    app.read(|cx| {
        let this = view.read(cx);
        assert_eq!(this.tabs.paths(), &[draft.clone()]);
        assert_eq!(this.active_file().unwrap().editor, editor);
        assert_eq!(this.display_file_name(&draft), "draft.txt");
    });
    let request = cli_request(&repo, &["existing.txt", "nested/draft.txt"])?;
    app.update(|cx| AppCoordinator::handle_forwarded_launch_request(request, None, cx))?;
    app.run_until_parked();
    app.read(|cx| {
        let this = view.read(cx);
        assert_eq!(this.tab_labels(), ["draft.txt", "existing.txt"]);
        assert_eq!(this.active_file().unwrap().editor, editor);
    });

    // Even a file matching the draft's original empty baseline is a conflict.
    fs::create_dir(destination.parent().unwrap())?;
    fs::write(&destination, "")?;
    app.dispatch_action(handle, SaveFile);
    app.run_until_parked();
    assert_eq!(fs::read(&destination)?, b"");
    app.update_window(handle, |_, window, cx| {
        let this = view.read(cx);
        assert!(this.tab_is_dirty(&draft));
        assert_eq!(this.tabs.active(), Some(draft.as_path()));
        assert_eq!(editor.read(cx).text(), "Draft contents\n");
        assert!(!window.notifications(cx).is_empty());
    })?;

    fs::remove_file(&destination)?;
    app.dispatch_action(handle, SaveFile);
    app.run_until_parked();
    assert_eq!(fs::read_to_string(&destination)?, "Draft contents\n");

    let request = cli_request(&repo, &[".", "discarded/draft.txt"])?;
    app.update(|cx| AppCoordinator::handle_forwarded_launch_request(request, None, cx))?;
    app.dispatch_action(handle, CloseTab);
    app.update_window(handle, |_, window, cx| {
        view.update(cx, |this, cx| {
            assert!(this.tab_bar.confirming_close);
            let draft = this.tabs.active().unwrap().to_path_buf();
            this.resolve_tab_close(&draft, false, window, cx);
        });
    })?;
    app.run_until_parked();
    assert!(!discarded.parent().unwrap().exists());
    Ok(())
}

#[::core::prelude::v1::test]
fn new_standalone_file_menu_opens_a_fresh_window_each_time() -> Result<()> {
    use crate::workspace::OpenLocalFileStandalone;
    use crate::workspace::app_menu::NewStandaloneFile;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let repo = repo(&root, "repo")?;
    let mut app = app(&root)?;
    let repository = open_repo(&mut app, &repo)?;
    let standalone = app.update(|cx| AppCoordinator::open_new_file(true, cx))?;
    app.run_until_parked();
    let repo_workspace = workspace(&mut app, repository)?;
    let standalone_workspace = workspace(&mut app, standalone)?;

    let file_menu = |app: &TestAppContext, handle| {
        app.update(|cx| {
            AppCoordinator::mark_active(handle, cx);
            app_menu::build_app_menus(cx)
                .into_iter()
                .find(|menu| menu.name.as_ref() == t!("menu.file").as_ref())
                .unwrap()
                .items
        })
    };
    let mut new_standalone = None;
    for (handle, is_repository) in [(standalone, false), (repository, true)] {
        let mut new_file_count = 0;
        for item in file_menu(&app, handle) {
            if let MenuItem::Action { name, action, .. } = item {
                assert!(!action.as_any().is::<OpenLocalFileStandalone>());
                if action.as_any().is::<NewFile>() {
                    new_file_count += 1;
                }
                if action.as_any().is::<NewStandaloneFile>() {
                    assert!(is_repository);
                    assert_eq!(name.as_ref(), t!("menu.new_standalone_file").as_ref());
                    assert!(new_standalone.replace(action).is_none());
                }
            }
        }
        assert_eq!(new_file_count, 1);
    }

    let new_standalone = new_standalone.unwrap();
    for count in [3, 4] {
        app.update_window(repository, |_, window, cx| {
            window.dispatch_action(new_standalone.boxed_clone(), cx);
        })?;
        app.run_until_parked();
        let windows = app.update(|cx| cx.windows());
        assert_eq!(windows.len(), count);
    }
    let new_windows = app.update(|cx| cx.windows());
    for handle in new_windows
        .into_iter()
        .filter(|handle| *handle != repository && *handle != standalone)
    {
        let created = workspace(&mut app, handle)?;
        app.update(|cx| {
            let ws = created.read(cx);
            assert!(ws.standalone_state.standalone);
            assert_eq!(ws.tab_labels(), ["Untitled"]);
        });
    }
    app.update(|cx| {
        assert_eq!(repo_workspace.read(cx).tab_labels(), ["existing.txt"]);
        assert_eq!(standalone_workspace.read(cx).tab_labels(), ["Untitled"]);
    });
    Ok(())
}

#[::core::prelude::v1::test]
fn new_file_replaces_the_start_page_even_with_another_standalone_window() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let mut app = app(&root)?;
    let standalone = app.update(|cx| AppCoordinator::open_new_file(true, cx))?;
    let start =
        app.update(|cx| AppCoordinator::open_repository_window(None, None, true, false, cx))?;
    let before = app.update_window(start, |_, window, _| window.window_bounds().get_bounds())?;
    let _ = workspace(&mut app, start)?;
    app.simulate_keystrokes(start, new_file_key());
    let converted = workspace(&mut app, start)?;
    let existing = workspace(&mut app, standalone)?;
    app.update_window(start, |_, window, cx| {
        assert_eq!(cx.windows().len(), 2);
        assert_eq!(window.window_bounds().get_bounds(), before);
        assert!(converted.read(cx).standalone_state.standalone);
        assert_eq!(converted.read(cx).tab_labels(), ["Untitled"]);
        assert_eq!(existing.read(cx).tab_labels(), ["Untitled"]);
        assert!(
            AppCoordinator::windows_by_recency(cx)
                .iter()
                .any(|(handle, ws)| { *handle == start && ws == &converted })
        );
    })?;
    Ok(())
}

#[::core::prelude::v1::test]
fn new_file_and_first_save_stay_in_the_dispatching_window_and_tab() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let repo_a = repo(&root, "repo-a")?;
    let repo_b = repo(&root, "repo-b")?;
    let mut app = app(&root)?;
    let repo_a_handle = open_repo(&mut app, &repo_a)?;
    let repo_b_handle = open_repo(&mut app, &repo_b)?;
    let standalone_a = app.update(|cx| AppCoordinator::open_new_file(true, cx))?;
    let standalone_b = app.update(|cx| AppCoordinator::open_new_file(true, cx))?;
    app.run_until_parked();
    let repo_a_workspace = workspace(&mut app, repo_a_handle)?;
    let repo_b_workspace = workspace(&mut app, repo_b_handle)?;
    let standalone_a_workspace = workspace(&mut app, standalone_a)?;
    let standalone_b_workspace = workspace(&mut app, standalone_b)?;

    // The coordinator's active window deliberately differs from the action's origin.
    app.update(|cx| AppCoordinator::mark_active(standalone_b, cx));
    app.dispatch_action(standalone_a, NewFile);
    app.simulate_keystrokes(repo_a_handle, new_file_key());
    app.update(|cx| {
        assert_eq!(cx.windows().len(), 4);
        assert_eq!(
            standalone_a_workspace.read(cx).tab_labels(),
            ["Untitled", "Untitled 2"]
        );
        assert_eq!(standalone_b_workspace.read(cx).tab_labels(), ["Untitled"]);
        assert_eq!(
            repo_a_workspace.read(cx).tab_labels(),
            ["existing.txt", "Untitled"]
        );
        assert_eq!(repo_b_workspace.read(cx).tab_labels(), ["existing.txt"]);
    });

    let (standalone_draft, standalone_editor) = edit(
        &mut app,
        standalone_a,
        &standalone_a_workspace,
        "standalone\n",
    )?;
    // Add a later tab and reselect this draft, so removing and reopening would move it.
    app.simulate_keystrokes(standalone_a, new_file_key());
    app.update_window(standalone_a, |_, window, cx| {
        standalone_a_workspace.update(cx, |this, cx| {
            this.activate_tab(&standalone_draft, window, cx)
        });
        window.draw(cx).clear(cx);
    })?;
    let standalone_path = root.join("standalone.txt");
    app.dispatch_action(standalone_a, SaveFile);
    app.simulate_new_path_selection(|_| Some(standalone_path.clone()));
    app.run_until_parked();
    assert_eq!(fs::read_to_string(&standalone_path)?, "standalone\n");

    let (repo_draft, repo_editor) = edit(&mut app, repo_a_handle, &repo_a_workspace, "worktree\n")?;
    let save_to = |app: &mut TestAppContext, path: Option<PathBuf>| {
        app.dispatch_action(repo_a_handle, SaveFile);
        app.simulate_new_path_selection(|directory| {
            assert_eq!(directory, repo_a);
            path
        });
        app.run_until_parked();
    };
    save_to(&mut app, None);
    save_to(&mut app, Some(repo_b.join("out-of-worktree.txt")));
    save_to(&mut app, Some(repo_a.join("existing.txt")));
    assert!(!repo_b.join("out-of-worktree.txt").exists());
    assert_eq!(
        fs::read_to_string(repo_a.join("existing.txt"))?,
        "existing\n"
    );
    app.update(|cx| {
        let ws = repo_a_workspace.read(cx);
        assert_eq!(ws.tabs.active(), Some(repo_draft.as_path()));
        assert_eq!(ws.files[&repo_draft].editor, repo_editor);
        assert_eq!(repo_editor.read(cx).text(), "worktree\n");
    });

    let saved = PathBuf::from("subdir/worktree.txt");
    save_to(&mut app, Some(repo_a.join(&saved)));
    assert_eq!(fs::read_to_string(repo_a.join(&saved))?, "worktree\n");
    app.update(|cx| {
        let standalone = standalone_a_workspace.read(cx);
        assert_eq!(standalone.tabs.index(&standalone_path), Some(1));
        assert_eq!(standalone.tabs.active(), Some(standalone_path.as_path()));
        assert_eq!(standalone.files[&standalone_path].editor, standalone_editor);
        assert_eq!(
            standalone.tab_labels(),
            ["Untitled", "standalone.txt", "Untitled 3"]
        );
        let ws = repo_a_workspace.read(cx);
        assert_eq!(ws.tabs.active(), Some(saved.as_path()));
        assert_eq!(ws.tabs.index(&saved), Some(1));
        assert_eq!(ws.files[&saved].editor, repo_editor);
        assert!(!ws.tab_is_dirty(&saved));
        assert!(
            ws.repository_snapshot.as_ref().unwrap().children[&PathBuf::from("subdir")]
                .iter()
                .any(|entry| entry.path == saved)
        );
        assert_eq!(repo_b_workspace.read(cx).tab_labels(), ["existing.txt"]);
        assert_eq!(standalone_b_workspace.read(cx).tab_labels(), ["Untitled"]);
        assert_eq!(cx.windows().len(), 4);
    });
    workspace(&mut app, repo_a_handle)?;
    app.dispatch_action(repo_a_handle, Undo);
    app.update(|cx| {
        assert_eq!(repo_editor.read(cx).text(), "");
        assert!(repo_a_workspace.read(cx).tab_is_dirty(&saved));
    });
    assert_eq!(fs::read_to_string(repo_a.join(saved))?, "worktree\n");
    Ok(())
}

#[::core::prelude::v1::test]
fn dirty_untitled_is_protected_when_closing_or_switching_worktrees() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let repo_a = repo(&root, "repo-a")?;
    let repo_b = repo(&root, "repo-b")?;
    let mut app = app(&root)?;
    let handle = open_repo(&mut app, &repo_a)?;
    app.run_until_parked();
    let workspace = workspace(&mut app, handle)?;
    app.dispatch_action(handle, NewFile);
    let (draft, editor) = edit(&mut app, handle, &workspace, "keep me\n")?;

    app.update_window(handle, |_, window, cx| {
        workspace.update(cx, |this, cx| {
            assert!(!this.request_window_close(window, cx));
            assert!(this.tab_bar.confirming_close);
            assert!(
                !this
                    .session
                    .tabs
                    .paths()
                    .iter()
                    .any(|path| is_untitled(path))
            );
            this.cancel_tab_close(window, cx);
            window.close_dialog(cx);
            this.open_repository(
                Location {
                    root: repo_b.clone(),
                    file: None,
                },
                window,
                cx,
            );
            assert!(this.tab_bar.confirming_close);
        });
    })?;
    app.run_until_parked();
    app.update(|cx| {
        assert_eq!(workspace.read(cx).repository.as_ref().unwrap().root, repo_a);
        assert_eq!(editor.read(cx).text(), "keep me\n");
    });

    let file = repo_a.join("before-switch.txt");
    app.update_window(handle, |_, window, cx| {
        workspace.update(cx, |this, cx| {
            this.resolve_tab_close(&draft, true, window, cx)
        });
    })?;
    app.simulate_new_path_selection(|directory| {
        assert_eq!(directory, repo_a);
        Some(file.clone())
    });
    app.run_until_parked();
    assert_eq!(fs::read_to_string(file)?, "keep me\n");
    app.update(|cx| {
        let this = workspace.read(cx);
        assert_eq!(this.repository.as_ref().unwrap().root, repo_b);
        assert!(!this.tab_bar.confirming_close);
        assert!(!this.tabs.paths().iter().any(|path| is_untitled(path)));
    });
    Ok(())
}

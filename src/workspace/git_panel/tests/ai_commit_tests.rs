use super::*;
use gpui_component::notification::NotificationType;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

struct AiCommitHarness {
    _fixture: tempfile::TempDir,
    root: PathBuf,
    workspace: Entity<Workspace>,
    panel: Entity<GitPanel>,
}

fn setup_ai_commit_panel<'a>(
    app: &'a mut TestAppContext,
    url: &str,
) -> anyhow::Result<(AiCommitHarness, &'a mut VisualTestContext)> {
    use crate::config::ConfigFile;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir(&root)?;
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "user.name", "Reviewer"]);
    git(&root, &["config", "user.email", "reviewer@example.invalid"]);
    fs::write(root.join("a.txt"), "a staged change\n")?;
    git(&root, &["add", "a.txt"]);
    fs::write(root.join("a.txt"), "an unstaged change\n")?;

    let config_path = fixture.path().join("config.toml");
    let mut config = ConfigFile::load(Some(config_path.clone()));
    let mut settings = config.current().clone();
    settings.ai = crate::ai::save_provider(&config_path, &settings.ai, url, "reader", "mock-key")?;
    config.save(settings)?;
    assert!(!fs::read_to_string(&config_path)?.contains("mock-key"));

    let store = Arc::new(Store::new(fixture.path().join("state"))?);
    let mut workspace = None;
    let (_, visual) = app.add_window_view(|window, cx| {
        let view =
            cx.new(|cx| Workspace::with_config(store, config, WorkspaceView::Git, window, cx));
        workspace = Some(view.clone());
        gpui_component::Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();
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
        })
    });
    visual.run_until_parked();
    let panel = visual.update(|_, cx| workspace.read(cx).git.clone().unwrap());
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.load_review(Selection::Worktree(Mode::All), false, window, cx);
            panel.layout.show_history = false;
            cx.notify();
        })
    });
    for _ in 0..4 {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    Ok((
        AiCommitHarness {
            _fixture: fixture,
            root,
            workspace,
            panel,
        },
        visual,
    ))
}

fn wait_for_ai_idle(visual: &mut VisualTestContext, panel: &Entity<GitPanel>) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        visual.run_until_parked();
        let pending = visual.update(|_, cx| panel.read(cx).commit.ai_pending);
        if !pending || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    visual.update(|_, cx| assert!(!panel.read(cx).commit.ai_pending));
}

#[::core::prelude::v1::test]
fn git_ai_button_fills_and_regenerates_editable_draft_from_the_staged_snapshot()
-> anyhow::Result<()> {
    crate::ai::install_test_keyring();
    const MESSAGE: &str = "feat: add the staged file";
    const REGENERATED: &str = "feat: replace the draft";
    let (url, provider) = crate::ai::mock_endpoint(vec![
        (
            200,
            r#"{"choices":[{"finish_reason":"stop","message":{"content":"feat: add the staged file"}}]}"#,
        ),
        (
            200,
            r#"{"choices":[{"finish_reason":"stop","message":{"content":"feat: replace the draft"}}]}"#,
        ),
    ]);

    let platform = gpui_platform::current_platform(true);
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        platform.text_system(),
    );
    app.update(gpui_component::init);
    let (harness, visual) = setup_ai_commit_panel(&mut app, &url)?;
    let panel = &harness.panel;

    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            // Hold a read-only refresh open while the button is clicked and the response arrives.
            panel.detail_loading = true;
            cx.notify();
        });
        cx.set_reduce_motion(true);
        gpui_component::Theme::global_mut(cx).colors.popover = rgb(0x714269).into();
        window.draw(cx).clear(cx);
    });
    let hover_has_tooltip = |visual: &mut VisualTestContext, position| {
        visual.simulate_mouse_move(position, None, Modifiers::default());
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.executor().advance_clock(Duration::from_secs(1));
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.draw(cx).clear(cx);
            let fill: Hsla = rgb(0x714269).into();
            window.painted_quads().iter().any(|quad| {
                quad.background == fill.into() || quad.background == fill.alpha(0.5).into()
            })
        })
    };
    let reason = visual.debug_bounds("git-commit-disabled-reason").unwrap();
    assert!(!hover_has_tooltip(visual, reason.center()));
    let button = visual.debug_bounds("git-generate-commit-message").unwrap();
    let commit = visual.debug_bounds("git-create-commit").unwrap();
    assert_eq!(button.size, size(commit.size.height, commit.size.height));
    assert!(reason.right() <= button.left());
    assert!(hover_has_tooltip(visual, button.center()));
    visual.simulate_click(button.center(), Modifiers::default());
    wait_for_ai_idle(visual, panel);
    visual.update(|window, cx| {
        assert!(panel.read(cx).detail_loading);
        assert!(
            harness
                .workspace
                .read(cx)
                .messages
                .read(cx)
                .latest()
                .is_none()
        );
        let input = panel.read(cx).commit.message.clone();
        assert_eq!(input.read(cx).value(), MESSAGE);
        input.update(cx, |input, cx| {
            input.set_value("An edited message", window, cx)
        });
        assert_eq!(input.read(cx).value(), "An edited message");
    });
    assert!(!hover_has_tooltip(visual, point(px(1.), px(1.))));
    assert!(visual.debug_bounds("git-commit-disabled-reason").is_none());
    let button = visual.debug_bounds("git-generate-commit-message").unwrap();
    assert!(hover_has_tooltip(visual, button.center()));
    visual.simulate_click(button.center(), Modifiers::default());
    wait_for_ai_idle(visual, panel);
    visual.update(|_, cx| {
        assert_eq!(panel.read(cx).commit.message.read(cx).value(), REGENERATED);
        assert!(
            harness
                .workspace
                .read(cx)
                .messages
                .read(cx)
                .latest()
                .is_none()
        );
    });
    let requests = provider.join().unwrap();
    assert_eq!(requests.len(), 2);
    let sent = requests[0]["messages"][1]["content"].as_str().unwrap();
    assert!(sent.contains("+a staged change"));
    assert!(!sent.contains("an unstaged change"));
    assert!(
        !Command::new("git")
            .args(["rev-parse", "--verify", "HEAD"])
            .current_dir(&harness.root)
            .output()?
            .status
            .success()
    );
    Ok(())
}

#[::core::prelude::v1::test]
fn git_ai_generation_survives_stage_and_view_changes_but_respects_manual_edits()
-> anyhow::Result<()> {
    crate::ai::install_test_keyring();
    const GENERATED: &str = "feat: keep generated draft";
    let (requested_tx, requested_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let (url, provider) = crate::ai::mock_endpoint_before_reply(
        vec![
            (
                200,
                r#"{"choices":[{"finish_reason":"stop","message":{"content":"feat: keep generated draft"}}]}"#,
            ),
            (
                200,
                r#"{"choices":[{"finish_reason":"stop","message":{"content":"feat: should not overwrite"}}]}"#,
            ),
        ],
        move || {
            let _ = requested_tx.send(());
            let _ = release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5));
        },
    );

    struct ReleaseOnDrop(Option<mpsc::Sender<()>>);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            self.0.take();
        }
    }
    let _guard = ReleaseOnDrop(Some(release_tx.clone()));

    let platform = gpui_platform::current_platform(true);
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        platform.text_system(),
    );
    app.update(gpui_component::init);
    let (harness, visual) = setup_ai_commit_panel(&mut app, &url)?;
    let panel = &harness.panel;

    // 1. Start generation, then switch review mode and stage another file while in flight.
    let button = visual.debug_bounds("git-generate-commit-message").unwrap();
    visual.simulate_click(button.center(), Modifiers::default());
    requested_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("first AI request should reach mock server");

    fs::write(harness.root.join("b.txt"), "staged while generating\n")?;
    git(&harness.root, &["add", "b.txt"]);
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.load_review(Selection::Worktree(Mode::Unstaged), false, window, cx);
            assert!(panel.commit.ai_pending);
        });
    });
    visual.run_until_parked();
    visual.update(|_, cx| assert!(panel.read(cx).commit.ai_pending));

    release_tx.send(()).unwrap();
    wait_for_ai_idle(visual, panel);
    visual.update(|_, cx| {
        assert_eq!(panel.read(cx).commit.message.read(cx).value(), GENERATED);
        let expected_toast = t!("ai.commit_staged_changed");
        assert!(matches!(
            harness.workspace.read(cx).messages.read(cx).latest(),
            Some((NotificationType::Info, text)) if text == expected_toast.as_ref()
        ));
    });

    // 2. Manual edits while generation is in flight cancel and preserve user input.
    visual.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.load_review(Selection::Worktree(Mode::All), false, window, cx);
            panel.commit.message.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
        });
    });
    for _ in 0..4 {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }

    let button = visual.debug_bounds("git-generate-commit-message").unwrap();
    visual.simulate_click(button.center(), Modifiers::default());
    requested_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("second AI request should reach mock server");

    let input_bounds = visual.update(|_, cx| panel.read(cx).commit.message.read(cx).input_bounds());
    visual.simulate_click(input_bounds.center(), Modifiers::default());
    visual.simulate_input("User typed draft");
    visual.run_until_parked();
    visual.update(|_, cx| {
        assert!(!panel.read(cx).commit.ai_pending);
    });

    release_tx.send(()).unwrap();
    visual.run_until_parked();
    visual.update(|_, cx| {
        assert_eq!(
            panel.read(cx).commit.message.read(cx).value(),
            "User typed draft"
        );
    });

    let requests = provider.join().unwrap();
    assert_eq!(requests.len(), 2);
    Ok(())
}

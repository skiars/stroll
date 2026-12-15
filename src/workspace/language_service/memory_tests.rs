use std::fs;

use anyhow::Result;
use futures_lite::future::block_on;
use gpui::{VisualTestContext, px, size};
use gpui_component::input::Rope;
use rust_i18n::t;

use super::completion_tests::{frame, wait, with_workspace_editor};
use super::{SessionState, paths};

fn click(visual: &mut VisualTestContext, selector: &'static str) -> Result<()> {
    wait(visual, selector, |visual| {
        visual.debug_bounds(selector).is_some()
    })?;
    let bounds = visual.debug_bounds(selector).unwrap();
    visual.simulate_click(bounds.center(), Default::default());
    frame(visual);
    Ok(())
}

#[test]
fn language_service_panel_samples_the_current_process_tree() -> Result<()> {
    const CHILD_RSS_INCREASE: u64 = 16 * 1024 * 1024;

    let fixture = tempfile::tempdir()?;
    let script = fixture.path().join("server.py");
    fs::write(
        &script,
        include_str!("../../../tests/fixtures/lsp_memory.py"),
    )?;
    let config = format!("[lsp.rust]\ncommand = 'python3 -u {}'\n", script.display());
    let source = "fn main() {}\n";
    with_workspace_editor(
        fixture.path(),
        "main.rs",
        &config,
        source,
        0,
        |visual, workspace, _| {
            let (key, process, document) = visual.update(|_, cx| {
                let view = workspace.read(cx);
                let key = view.active_language_service_key().unwrap().clone();
                let editor = view
                    .active_file()
                    .unwrap()
                    .language_server
                    .as_ref()
                    .unwrap();
                (
                    key.clone(),
                    view.language_memory_process(&key).unwrap(),
                    editor.document.clone(),
                )
            });
            let memory = |visual: &mut VisualTestContext| {
                visual.update(|_, cx| workspace.read(cx).language_service_memory(&key))
            };
            let row_selector: &'static str = format!(
                "language-service-row:{}:{}",
                key.server_id(),
                paths::display(&key.root)
            )
            .leak();
            let open_detail = |visual: &mut VisualTestContext| -> Result<()> {
                click(visual, "status-language-service")?;
                click(visual, row_selector)
            };
            assert!(memory(visual).is_none());
            open_detail(visual)?;
            assert!(
                visual
                    .debug_bounds("language-service-server: python3 · 2.3.4")
                    .is_some()
            );
            wait(visual, "first LSP memory sample", |visual| {
                memory(visual).is_some_and(|sample| sample.bytes > 0)
            })?;
            let initial = memory(visual).unwrap();
            assert!(visual.debug_bounds("language-service-memory").is_some());

            block_on(document.hover(Rope::from(source), 0))?;
            wait(visual, "LSP child process memory", |visual| {
                memory(visual)
                    .is_some_and(|sample| sample.bytes >= initial.bytes + CHILD_RSS_INCREASE)
            })?;
            let with_child = memory(visual).unwrap();

            click(visual, "status-language-service")?;
            assert!(visual.update(|_, cx| workspace.read(cx).lsp.lsp_panel.is_none()));
            assert!(memory(visual).is_none());
            wait(visual, "LSP panel dismissal", |visual| {
                visual.debug_bounds("language-service-memory").is_none()
            })?;
            block_on(document.hover(Rope::from(source), 0))?;

            open_detail(visual)?;
            wait(visual, "LSP memory after reopening the panel", |visual| {
                memory(visual)
                    .is_some_and(|sample| sample.bytes + CHILD_RSS_INCREASE <= with_child.bytes)
            })?;
            visual.update(|_, cx| {
                workspace.update(cx, |view, cx| {
                    view.control_language_service(&key, true, cx);
                    assert!(view.language_service_memory(&key).is_none());
                });
            });
            wait(visual, "replacement LSP process sample", |visual| {
                visual.update(|_, cx| {
                    let view = workspace.read(cx);
                    view.language_memory_process(&key)
                        .is_some_and(|current| current != process)
                        && view
                            .language_service_memory(&key)
                            .is_some_and(|sample| sample.bytes > 0)
                })
            })?;

            visual.simulate_resize(size(px(520.), px(480.)));
            frame(visual);
            let title = visual
                .debug_bounds("language-service-server: python3 · 2.3.4")
                .unwrap();
            let version = visual.debug_bounds("language-service-version").unwrap();
            let copy = visual.debug_bounds("copy-language-service-info").unwrap();
            let memory_bounds = visual.debug_bounds("language-service-memory").unwrap();
            assert!(title.right() <= version.left());
            assert!(version.right() <= copy.left());
            assert_eq!(title.center().y, version.center().y);
            assert!((title.center().y - copy.center().y).abs() <= px(1.));
            assert!(title.bottom() <= memory_bounds.top());
            assert!(memory_bounds.left() >= px(0.) && memory_bounds.right() <= px(520.));

            click(visual, "copy-language-service-info")?;
            let copied = visual
                .update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
                .unwrap();
            assert!(copied.contains("python3 2.3.4"));
            assert!(copied.contains(&t!("lsp.memory_rss").as_ref()));
            assert!(copied.contains(&paths::display(&key.root)));
            Ok(())
        },
    )
}

#[test]
fn language_service_list_samples_each_project_and_controls_the_selected_server() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let script = fixture.path().join("server.py");
    fs::write(
        &script,
        include_str!("../../../tests/fixtures/lsp_memory.py"),
    )?;
    let config = format!(
        "[lsp.clangd]\ncommand = 'python3 -u {}'\n",
        script.display()
    );
    let root = fixture.path().join("repository");
    for project in ["alpha", "beta"] {
        fs::create_dir_all(root.join(project))?;
        fs::write(root.join(project).join(".clangd"), "")?;
        fs::write(root.join(project).join("main.cpp"), "int main() {}\n")?;
    }
    fs::write(root.join("notes.txt"), "Workspace notes\n")?;
    with_workspace_editor(
        fixture.path(),
        "alpha/main.cpp",
        &config,
        "int main() {}\n",
        0,
        |visual, workspace, _| {
            let alpha = visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .active_language_service_key()
                    .unwrap()
                    .clone()
            });
            let open = |visual: &mut VisualTestContext, path: &str| {
                visual.update(|window, cx| {
                    workspace.update(cx, |view, cx| {
                        view.open_file(path.into(), false, window, cx);
                    })
                });
            };
            open(visual, "beta/main.cpp");
            wait(visual, "second clangd session", |visual| {
                visual.update(|_, cx| {
                    let view = workspace.read(cx);
                    view.active_language_service_key().is_some_and(|key| {
                        key != &alpha
                            && view
                                .lsp
                                .language_servers
                                .get(key)
                                .and_then(|service| service.client())
                                .is_some_and(|client| client.state() == SessionState::Ready)
                    })
                })
            })?;
            let beta = visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .active_language_service_key()
                    .unwrap()
                    .clone()
            });
            assert_eq!(alpha.server_id(), beta.server_id());
            assert_ne!(alpha.root, beta.root);
            click(visual, "status-language-service")?;
            assert!(visual.debug_bounds("language-service-current").is_some());
            visual.simulate_keystrokes("escape");
            wait(visual, "closed LSP panel", |visual| {
                visual.update(|_, cx| workspace.read(cx).lsp.lsp_panel.is_none())
            })?;

            open(visual, "notes.txt");
            wait(visual, "plain-text editor", |visual| {
                visual.update(|_, cx| {
                    workspace
                        .read(cx)
                        .active_file()
                        .is_some_and(|file| file.path == std::path::Path::new("notes.txt"))
                })
            })?;
            let (alpha_process, beta_process) = visual.update(|_, cx| {
                let view = workspace.read(cx);
                assert!(view.lsp.lsp_panel.is_none());
                (
                    view.language_memory_process(&alpha).unwrap(),
                    view.language_memory_process(&beta).unwrap(),
                )
            });
            let total =
                alpha_process.sample().unwrap().bytes + beta_process.sample().unwrap().bytes;
            let status = t!("lsp.ready_count", count = 2);
            let label = t!("lsp.tooltip", status = status);
            let tooltip_selector = format!(
                "language-service-tooltip: {label} · {}",
                super::memory_label(Some(total))
            )
            .leak();
            visual.simulate_mouse_move(gpui::point(px(2.), px(2.)), None, Default::default());
            frame(visual);
            let trigger = visual.debug_bounds("status-language-service").unwrap();
            visual.simulate_mouse_move(trigger.center(), None, Default::default());
            wait(visual, "status tooltip with combined RSS", |visual| {
                visual.debug_bounds(tooltip_selector).is_some()
            })?;
            assert!(visual.update(|_, cx| workspace.read(cx).lsp.lsp_panel.is_none()));

            click(visual, "status-language-service")?;
            wait(
                visual,
                "status tooltip dismissal on opening the list",
                |visual| visual.debug_bounds(tooltip_selector).is_none(),
            )?;
            assert!(visual.debug_bounds("language-service-current").is_none());

            let count = t!("lsp.service_count_other", count = 2);
            let bounds = |visual: &mut VisualTestContext, total| {
                visual.debug_bounds(
                    format!(
                        "language-service-summary: {count} · {}",
                        super::memory_label(Some(total))
                    )
                    .leak(),
                )
            };
            wait(visual, "both row samples and combined RSS", |visual| {
                let samples = visual.update(|_, cx| {
                    let view = workspace.read(cx);
                    Some((
                        view.language_service_memory(&alpha)?.bytes,
                        view.language_service_memory(&beta)?.bytes,
                    ))
                });
                samples.is_some_and(|(left, right)| bounds(visual, left + right).is_some())
            })?;
            let row = |prefix: &str, key: &super::ServerKey| {
                format!("{prefix}:{}:{}", key.server_id(), paths::display(&key.root))
            };
            let alpha_row = row("language-service-row", &alpha).leak();
            let beta_row = row("language-service-row", &beta).leak();
            let alpha_row_stop = row("language-service-row-stop", &alpha).leak();
            let alpha_row_restart = row("language-service-row-restart", &alpha).leak();
            assert!(
                visual.debug_bounds(alpha_row).unwrap().top()
                    < visual.debug_bounds(beta_row).unwrap().top()
            );
            assert!(visual.debug_bounds("language-service-footer").is_some());

            // Row-level Stop stops only alpha and stays on the list view.
            click(visual, alpha_row_stop)?;
            assert!(visual.update(|_, cx| {
                let view = workspace.read(cx);
                view.lsp
                    .lsp_panel
                    .as_ref()
                    .is_some_and(|panel| panel.selected.is_none())
                    && view.language_service_memory(&alpha).is_none()
                    && view.language_service_memory(&beta).is_some()
            }));
            wait(visual, "total RSS without row-stopped service", |visual| {
                visual
                    .update(|_, cx| {
                        let view = workspace.read(cx);
                        view.language_service_memory(&beta)
                            .map(|sample| sample.bytes)
                    })
                    .is_some_and(|bytes| bounds(visual, bytes).is_some())
            })?;

            // Row-level Start restarts alpha without leaving the list view.
            wait(visual, "row-stopped alpha service stopped", |visual| {
                visual.update(|_, cx| {
                    workspace
                        .read(cx)
                        .lsp
                        .language_servers
                        .get(&alpha)
                        .and_then(|service| service.client())
                        .is_some_and(|client| client.state() == SessionState::Stopped)
                })
            })?;
            click(visual, alpha_row_restart)?;
            wait(visual, "row-restarted alpha service ready", |visual| {
                visual.update(|_, cx| {
                    let view = workspace.read(cx);
                    view.lsp
                        .lsp_panel
                        .as_ref()
                        .is_some_and(|panel| panel.selected.is_none())
                        && view
                            .lsp
                            .language_servers
                            .get(&alpha)
                            .and_then(|service| service.client())
                            .is_some_and(|client| client.state() == SessionState::Ready)
                })
            })?;

            // Footer Stop All stops both alpha and beta.
            click(visual, "language-service-stop-all")?;
            assert!(visual.update(|_, cx| {
                let view = workspace.read(cx);
                view.language_service_memory(&alpha).is_none()
                    && view.language_service_memory(&beta).is_none()
            }));

            // Footer Start All brings both alpha and beta back up.
            wait(visual, "footer stop-all stops both services", |visual| {
                visual.update(|_, cx| {
                    let view = workspace.read(cx);
                    [&alpha, &beta].into_iter().all(|key| {
                        view.lsp
                            .language_servers
                            .get(key)
                            .and_then(|service| service.client())
                            .is_some_and(|client| client.state() == SessionState::Stopped)
                    })
                })
            })?;
            click(visual, "language-service-restart-all")?;
            wait(
                visual,
                "footer start-all brings both services ready and sampled",
                |visual| {
                    visual.update(|_, cx| {
                        let view = workspace.read(cx);
                        [&alpha, &beta].into_iter().all(|key| {
                            view.lsp
                                .language_servers
                                .get(key)
                                .and_then(|service| service.client())
                                .is_some_and(|client| client.state() == SessionState::Ready)
                                && view
                                    .language_service_memory(key)
                                    .is_some_and(|sample| sample.bytes > 0)
                        })
                    })
                },
            )?;

            click(visual, alpha_row)?;
            click(visual, "stop-language-service")?;
            assert!(visual.update(|_, cx| {
                let view = workspace.read(cx);
                view.active_language_service_key().is_none()
                    && view.language_service_memory(&alpha).is_none()
                    && view.language_service_memory(&beta).is_some()
            }));
            click(visual, "language-service-back")?;
            wait(visual, "total RSS without stopped service", |visual| {
                visual
                    .update(|_, cx| {
                        let view = workspace.read(cx);
                        view.language_service_memory(&beta)
                            .map(|sample| sample.bytes)
                    })
                    .is_some_and(|bytes| bounds(visual, bytes).is_some())
            })?;
            assert!(visual.debug_bounds(alpha_row).is_some());
            Ok(())
        },
    )
}

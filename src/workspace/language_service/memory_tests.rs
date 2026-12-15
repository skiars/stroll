use std::{fs, process::Command};

use anyhow::{Result, ensure};
use futures_lite::future::block_on;
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, VisualTestContext, WindowOptions, px, size,
};
use gpui_component::input::Rope;
use rust_i18n::t;

use super::completion_tests::{frame, wait, with_workspace_editor};
use super::{ServerProject, SessionState, paths};
use crate::{
    config::ConfigFile,
    process_memory::{HostMemory, MemoryPressure, ProcessMemory},
    repository::Location,
};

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
            let (key, rkey, process, document) = visual.update(|_, cx| {
                let view = workspace.read(cx);
                let key = view.active_language_service_key().unwrap().clone();
                let rkey = view.registry_key(&key);
                let editor = view
                    .active_file()
                    .unwrap()
                    .language_server
                    .as_ref()
                    .unwrap();
                (
                    key.clone(),
                    rkey,
                    view.language_memory_process(&key, cx).unwrap(),
                    editor.document.clone(),
                )
            });
            let memory = |visual: &mut VisualTestContext| {
                visual.update(|_, cx| workspace.read(cx).language_service_memory(&rkey, cx))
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
                    assert!(view.language_service_memory(&rkey, cx).is_none());
                });
            });
            wait(visual, "replacement LSP process sample", |visual| {
                visual.update(|_, cx| {
                    let view = workspace.read(cx);
                    view.language_memory_process(&key, cx)
                        .is_some_and(|current| current != process)
                        && view
                            .language_service_memory(&rkey, cx)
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
    fs::write(
        root.join("alpha").join("extra.cpp"),
        "int extra() { return 1; }\n",
    )?;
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
                                .language_service(key, cx)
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
            let (alpha_rkey, beta_rkey, alpha_process, beta_process) = visual.update(|_, cx| {
                let view = workspace.read(cx);
                assert!(view.lsp.lsp_panel.is_none());
                (
                    view.registry_key(&alpha),
                    view.registry_key(&beta),
                    view.language_memory_process(&alpha, cx).unwrap(),
                    view.language_memory_process(&beta, cx).unwrap(),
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
                        view.language_service_memory(&alpha_rkey, cx)?.bytes,
                        view.language_service_memory(&beta_rkey, cx)?.bytes,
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
                    && view.language_service_memory(&alpha_rkey, cx).is_none()
                    && view.language_service_memory(&beta_rkey, cx).is_some()
            }));
            wait(visual, "total RSS without row-stopped service", |visual| {
                visual
                    .update(|_, cx| {
                        let view = workspace.read(cx);
                        view.language_service_memory(&beta_rkey, cx)
                            .map(|sample| sample.bytes)
                    })
                    .is_some_and(|bytes| bounds(visual, bytes).is_some())
            })?;

            // Row-level Start restarts alpha without leaving the list view.
            wait(visual, "row-stopped alpha service stopped", |visual| {
                visual.update(|_, cx| {
                    workspace
                        .read(cx)
                        .language_service(&alpha, cx)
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
                            .language_service(&alpha, cx)
                            .and_then(|service| service.client())
                            .is_some_and(|client| client.state() == SessionState::Ready)
                })
            })?;

            // Footer Stop All stops both alpha and beta.
            click(visual, "language-service-stop-all")?;
            assert!(visual.update(|_, cx| {
                let view = workspace.read(cx);
                view.language_service_memory(&alpha_rkey, cx).is_none()
                    && view.language_service_memory(&beta_rkey, cx).is_none()
            }));

            // Footer Start All brings both alpha and beta back up.
            wait(visual, "footer stop-all stops both services", |visual| {
                visual.update(|_, cx| {
                    let view = workspace.read(cx);
                    [&alpha, &beta].into_iter().all(|key| {
                        view.language_service(key, cx)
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
                        [(&alpha, &alpha_rkey), (&beta, &beta_rkey)]
                            .into_iter()
                            .all(|(key, rkey)| {
                                view.language_service(key, cx)
                                    .and_then(|service| service.client())
                                    .is_some_and(|client| client.state() == SessionState::Ready)
                                    && view
                                        .language_service_memory(rkey, cx)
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
                    && view.language_service_memory(&alpha_rkey, cx).is_none()
                    && view.language_service_memory(&beta_rkey, cx).is_some()
            }));
            click(visual, "language-service-back")?;
            wait(visual, "total RSS without stopped service", |visual| {
                visual
                    .update(|_, cx| {
                        let view = workspace.read(cx);
                        view.language_service_memory(&beta_rkey, cx)
                            .map(|sample| sample.bytes)
                    })
                    .is_some_and(|bytes| bounds(visual, bytes).is_some())
            })?;
            assert!(visual.debug_bounds(alpha_row).is_some());

            // Manually stopped server stays stopped when opening another file in the same project
            // until the user explicitly starts/restarts it.
            open(visual, "alpha/extra.cpp");
            wait(
                visual,
                "alpha/extra.cpp opened with resolved project",
                |visual| {
                    visual.update(|_, cx| {
                        workspace.read(cx).active_file().is_some_and(|file| {
                            file.path == std::path::Path::new("alpha/extra.cpp")
                                && file.server_project.is_some()
                        })
                    })
                },
            )?;
            for _ in 0..5 {
                frame(visual);
            }
            visual.update(|_, cx| {
                let view = workspace.read(cx);
                assert!(
                    view.language_service(&alpha, cx)
                        .and_then(|service| service.client())
                        .is_some_and(|client| client.state() == SessionState::Stopped)
                );
            });
            Ok(())
        },
    )
}

#[test]
fn external_definition_reuses_origin_server_for_cargo_registry() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let repo = fixture.path().join("repo");
    std::fs::create_dir_all(repo.join("src"))?;
    std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"demo\"\n")?;
    let main_rs = repo.join("src/main.rs");
    std::fs::write(&main_rs, "fn main() {}\n")?;

    let origin = ServerProject::for_local_file(&main_rs, None).unwrap();
    let dep_rs = fixture
        .path()
        .join("home/.cargo/registry/src/index/dep-1.0.0/src/lib.rs");
    std::fs::create_dir_all(dep_rs.parent().unwrap())?;
    std::fs::write(&dep_rs, "pub fn dep() {}\n")?;

    assert!(ServerProject::for_local_file(&dep_rs, None).is_none());
    let reused = origin.reuse_for_external(&dep_rs, None).unwrap();
    assert!(reused.key == origin.key);
    assert!(origin.reuse_for_external(&dep_rs, Some("text")).is_none());
    Ok(())
}

#[test]
fn multi_window_shared_lsp_groups_windows_and_pressure_ui() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let script = fixture.path().join("server.py");
    fs::write(
        &script,
        include_str!("../../../tests/fixtures/lsp_memory.py"),
    )?;
    let config_toml = format!(
        "[lsp.clangd]\ncommand = 'python3 -u {}'\n",
        script.display()
    );
    let root = fixture.path().join("repository");
    for project in ["alpha", "beta"] {
        fs::create_dir_all(root.join(project))?;
        fs::write(root.join(project).join(".clangd"), "")?;
        fs::write(root.join(project).join("main.cpp"), "int main() {}\n")?;
    }
    fs::write(
        root.join("alpha").join("extra.cpp"),
        "int extra() { return 1; }\n",
    )?;
    let other_root = fixture.path().join("other_repo");
    fs::create_dir_all(&other_root)?;
    ensure!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&other_root)
            .status()?
            .success()
    );
    fs::write(other_root.join(".clangd"), "")?;
    fs::write(other_root.join("lib.cpp"), "int other() {}\n")?;

    with_workspace_editor(
        fixture.path(),
        "alpha/main.cpp",
        &config_toml,
        "int main() {}\n",
        0,
        |visual, first, _| {
            visual.update(|window, _| window.activate_window());
            let alpha = visual.update(|_, cx| {
                first
                    .read(cx)
                    .active_language_service_key()
                    .unwrap()
                    .clone()
            });
            let alpha_rkey = visual.update(|_, cx| first.read(cx).registry_key(&alpha));
            let alpha_proc = visual
                .update(|_, cx| first.read(cx).language_memory_process(&alpha, cx))
                .unwrap();

            // Second window opens the SAME repo: shares the existing server without spawning another.
            let config_path = fixture.path().join("config.toml");
            let second = visual.update(|_, cx| -> Result<Entity<super::Workspace>> {
                let store = first.read(cx).store.clone();
                let mut entity = None;
                cx.open_window(
                    WindowOptions {
                        focus: false,
                        ..Default::default()
                    },
                    |window, cx| {
                        let view = cx.new(|cx| {
                            super::Workspace::with_config(
                                store,
                                ConfigFile::load(Some(config_path)),
                                crate::workspace::WorkspaceView::Editor,
                                window,
                                cx,
                            )
                        });
                        view.update(cx, |view, cx| {
                            view.open_repository(
                                Location {
                                    root: root.clone(),
                                    file: Some("beta/main.cpp".into()),
                                },
                                window,
                                cx,
                            );
                        });
                        entity = Some(view.clone());
                        cx.new(|cx| gpui_component::Root::new(view, window, cx))
                    },
                )?;
                Ok(entity.unwrap())
            })?;

            wait(
                visual,
                "second window shares alpha and launches beta",
                |visual| {
                    visual.update(|_, cx| {
                        let second_view = second.read(cx);
                        let second_ready = second_view
                            .active_language_service_key()
                            .and_then(|key| second_view.language_service(key, cx))
                            .and_then(|s| s.client())
                            .is_some_and(|c| c.state() == SessionState::Ready);
                        second_ready
                            && cx
                                .try_global::<super::LspRegistry>()
                                .is_some_and(|r| r.entries.len() == 2)
                    })
                },
            )?;

            // Opening the same alpha project in `second` attaches without spawning a duplicate process.
            let beta = visual.update(|window, cx| {
                second.update(cx, |view, cx| {
                    let beta = view.active_language_service_key().unwrap().clone();
                    view.open_file("alpha/main.cpp".into(), false, window, cx);
                    beta
                })
            });
            let beta_rkey = visual.update(|_, cx| second.read(cx).registry_key(&beta));
            frame(visual);
            visual.update(|_, cx| {
                let second_view = second.read(cx);
                assert!(second_view.language_memory_process(&alpha, cx) == Some(alpha_proc));
                assert_eq!(cx.global::<super::LspRegistry>().entries.len(), 2);
            });

            // Switch `second` back to `beta` only and re-open `alpha` ONLY in `first`? No: open a distinct repo in `second` so `beta` is ONLY in `其他窗口`!
            visual.update(|window, cx| {
                second.update(cx, |view, cx| {
                    view.open_repository(
                        Location {
                            root: other_root.clone(),
                            file: Some("lib.cpp".into()),
                        },
                        window,
                        cx,
                    );
                });
            });
            wait(
                visual,
                "other repo LSP ready and old beta detached",
                |visual| {
                    visual.update(|_, cx| {
                        let view = second.read(cx);
                        view.active_language_service_key()
                            .and_then(|k| view.language_service(k, cx))
                            .and_then(|s| s.client())
                            .is_some_and(|c| c.state() == SessionState::Ready)
                            && !cx
                                .global::<super::LspRegistry>()
                                .entries
                                .contains_key(&beta_rkey)
                    })
                },
            )?;

            let (other_key, other_rkey) = visual.update(|_, cx| {
                let view = second.read(cx);
                let key = view.active_language_service_key().unwrap().clone();
                let rkey = view.registry_key(&key);
                (key, rkey)
            });

            // Inject controlled simulated memory pressure (Elevated without auto-evicting):
            // Total 8 GiB, Available 2200 MiB (< 1.5x reserve), alpha = 500 MiB, other = 600 MiB.
            let gib = 1024_u64 * 1024 * 1024;
            let mib = 1024_u64 * 1024;
            let expected_budget = visual.update(|_, cx| {
                cx.update_global::<super::LspRegistry, _>(|registry, cx| {
                    registry.host_memory_overrides.insert(
                        super::MemoryDomain::Local,
                        HostMemory {
                            total_bytes: 8 * gib,
                            available_bytes: 2200 * mib,
                            pressure: MemoryPressure::Normal,
                        },
                    );
                    registry
                        .process_memory_overrides
                        .insert(alpha_rkey.clone(), ProcessMemory { bytes: 500 * mib });
                    registry
                        .process_memory_overrides
                        .insert(other_rkey.clone(), ProcessMemory { bytes: 600 * mib });
                    registry.evaluate_now(cx);
                    registry
                        .domain_budget(&super::MemoryDomain::Local)
                        .budget_bytes
                })
            });
            first.update(visual, |_, cx| cx.notify());
            frame(visual);

            // Combined tooltip across all windows shows total = 1100 MiB without current/all split.
            let combined_str = super::super::format_binary_size(1100 * mib);
            let ready2 = t!("lsp.ready_count", count = 2);
            let tooltip_base = t!("lsp.tooltip", status = ready2);
            let tooltip_sel: &'static str =
                format!("language-service-tooltip: {tooltip_base} · {combined_str}").leak();
            visual.simulate_mouse_move(gpui::point(px(2.), px(2.)), None, Default::default());
            frame(visual);
            let trigger = visual.debug_bounds("status-language-service").unwrap();
            visual.simulate_mouse_move(trigger.center(), None, Default::default());
            wait(visual, "combined multi-window tooltip total", |visual| {
                visual.debug_bounds(tooltip_sel).is_some()
            })?;

            // Popover shows:
            // - header summary with `/ <budget>` to the right of `· 2200 MiB`
            // - integrated divider+progress bar (`language-service-memory-bar`)
            // - `当前窗口` and `其他窗口` group headers, NO switch-to-window button
            // - `释放后台` replacing `全部重启`
            click(visual, "status-language-service")?;
            let count_label = t!("lsp.service_count_other", count = 2);
            let budget_str = super::super::format_binary_size(expected_budget);
            let pressured_summary: &'static str =
                format!("language-service-summary: {count_label} · {combined_str} / {budget_str}")
                    .leak();
            wait(visual, "pressured LSP popover layout", |visual| {
                visual.debug_bounds(pressured_summary).is_some()
                    && visual.debug_bounds("language-service-memory-bar").is_some()
                    && visual
                        .debug_bounds("language-service-group-current")
                        .is_none()
                    && visual
                        .debug_bounds("language-service-group-other")
                        .is_some()
                    && visual
                        .debug_bounds("language-service-release-background")
                        .is_some()
                    && visual
                        .debug_bounds("language-service-restart-all")
                        .is_none()
            })?;
            assert!(visual.debug_bounds("language-service-row-switch").is_none());

            // Clicking `释放后台` stops background `other_key` and removes it from the list while keeping `alpha` active.
            click(visual, "language-service-release-background")?;
            visual.update(|_, cx| {
                let first_view = first.read(cx);
                let second_view = second.read(cx);
                assert!(matches!(
                    first_view.language_service(&alpha, cx),
                    Some(super::LanguageService::Session { .. })
                ));
                assert!(second_view.language_service(&other_key, cx).is_none());
                assert!(
                    !cx.global::<super::LspRegistry>()
                        .entries
                        .contains_key(&other_rkey)
                );
            });

            // Once memory headroom is normal again, activating `second`'s active file automatically restarts `other_key`.
            visual.update(|_, cx| {
                cx.update_global::<super::LspRegistry, _>(|registry, _| {
                    registry.host_memory_overrides.insert(
                        super::MemoryDomain::Local,
                        HostMemory {
                            total_bytes: 64 * gib,
                            available_bytes: 40 * gib,
                            pressure: MemoryPressure::Normal,
                        },
                    );
                });
                second.update(cx, |view, cx| view.ensure_active_file_language_service(cx));
            });
            wait(
                visual,
                "background-evicted server auto-restarted",
                |visual| {
                    visual.update(|_, cx| {
                        second
                            .read(cx)
                            .language_service(&other_key, cx)
                            .and_then(|s| s.client())
                            .is_some_and(|c| c.state() == SessionState::Ready)
                    })
                },
            )?;

            // Even a different-domain (SSH) failed service in another live window is grouped under `其他窗口`
            // from a local window.
            visual.update(|_, cx| {
                let mut remote_server_key = other_key.clone();
                remote_server_key.remote = true;
                let remote_rkey = super::RegistryKey {
                    key: remote_server_key,
                    domain: super::MemoryDomain::Remote("dev-box".into()),
                };
                let remote_att = super::WindowAttachment {
                    workspace: second.downgrade(),
                    window_handle: second.read(cx).lsp.lsp_window,
                    open_docs: 1,
                    has_active_file: true,
                };
                cx.update_global::<super::LspRegistry, _>(|registry, _| {
                    registry.insert_service(
                        remote_rkey.clone(),
                        super::LanguageService::Failed("remote".into()),
                        "clangd".into(),
                        Some("dev-box".into()),
                        Some((second.entity_id(), remote_att)),
                    );
                });
                let (current, other) = first.read(cx).registry_service_keys(first.entity_id(), cx);
                assert!(current.contains(&alpha_rkey));
                assert!(other.contains(&remote_rkey));
            });

            // Detaching the closed second window removes its orphaned entries while keeping first alive.
            visual.update(|_, cx| {
                super::LspRegistry::detach_workspace_in_app(second.entity_id(), cx);
                let registry = cx.global::<super::LspRegistry>();
                assert!(!registry.entries.contains_key(&other_rkey));
                assert!(registry.entries.contains_key(&alpha_rkey));
            });
            visual.update(|_, cx| {
                first.update(cx, |view, cx| view.detach_all_language_services(cx));
                assert!(cx.global::<super::LspRegistry>().entries.is_empty());
            });
            Ok(())
        },
    )
}

#[test]
fn closing_last_tab_and_switching_views_keep_lsp_in_current_window() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let script = fixture.path().join("server.py");
    fs::write(
        &script,
        include_str!("../../../tests/fixtures/lsp_memory.py"),
    )?;
    let config_toml = format!("[lsp.rust]\ncommand = 'python3 -u {}'\n", script.display());
    with_workspace_editor(
        fixture.path(),
        "main.rs",
        &config_toml,
        "fn main() {}\n",
        0,
        |visual, workspace, _| {
            let (ws_id, rkey) = visual.update(|_, cx| {
                let view = workspace.read(cx);
                let key = view.active_language_service_key().unwrap().clone();
                (workspace.entity_id(), view.registry_key(&key))
            });

            // Switch to Docs and back, then close the only file tab.
            visual.update(|window, cx| {
                workspace.update(cx, |view, cx| {
                    view.switch_view(crate::workspace::WorkspaceView::Docs, window, cx);
                    view.switch_view(crate::workspace::WorkspaceView::Editor, window, cx);
                    view.remove_tab(std::path::Path::new("main.rs"), window, cx);
                });
            });
            frame(visual);

            visual.update(|_, cx| {
                let view = workspace.read(cx);
                let (current, other) = view.registry_service_keys(ws_id, cx);
                assert!(current.contains(&rkey));
                assert!(other.is_empty());
                let entry = &cx.global::<super::LspRegistry>().entries[&rkey];
                assert_eq!(entry.attachments.get(&ws_id).map(|a| a.open_docs), Some(0));
            });

            click(visual, "status-language-service")?;
            assert!(
                visual
                    .debug_bounds("language-service-group-current")
                    .is_none()
            );
            assert!(
                visual
                    .debug_bounds("language-service-group-other")
                    .is_none()
            );
            Ok(())
        },
    )
}

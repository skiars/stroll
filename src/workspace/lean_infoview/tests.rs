use std::{
    fs,
    path::Path,
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use gpui::{
    AppContext as _, Entity, EntityInputHandler as _, Modifiers, TestAppContext, TestDispatcher,
    VisualTestContext, px, size,
};
use gpui_component::{Root, input::EditorState};

use super::{PinLeanGoal, RestartLeanFile, ToggleLeanInfoView};
use crate::{
    config::ConfigFile,
    repository::{Location, Store},
    workspace::{FileOpen, Workspace, WorkspaceView, language_service::LanguageService},
};

fn frame(visual: &mut VisualTestContext) {
    visual.executor().advance_clock(Duration::from_millis(25));
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.simulate_next_frame(cx);
        window.draw(cx).clear(cx);
    });
}

fn wait(
    visual: &mut VisualTestContext,
    expected: &str,
    mut ready: impl FnMut(&mut VisualTestContext) -> bool,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        frame(visual);
        if ready(visual) {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "Timed out waiting for {expected}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn write_mock_lean_server(
    dir: &Path,
    log_path: &Path,
    target_file: &Path,
    plain_only: bool,
) -> Result<String> {
    let script_path = dir.join("mock_lean_lsp.py");
    let target_uri = url::Url::from_file_path(target_file).unwrap().to_string();
    let script = format!(
        r#"import json, sys

log_path = {log_path:?}
target_uri = {target_uri:?}
plain_only = {plain_only}
stream = sys.stdin.buffer
out = sys.stdout.buffer

def send(obj):
    data = json.dumps(obj).encode()
    out.write(b"Content-Length: %d\r\n\r\n" % len(data) + data)
    out.flush()

def log(entry):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(entry) + "\n")

session_counter = 0
documents = {{}}

def scan_blocks(text):
    lines = text.splitlines()
    symbols = []
    folds = []
    for i, line in enumerate(lines):
        stripped = line.lstrip()
        for kw in ("theorem ", "lemma ", "example", "def "):
            if stripped.startswith(kw):
                end = i
                while end + 1 < len(lines) and (lines[end + 1].startswith("  ") or lines[end + 1].startswith("\t")):
                    end += 1
                name = stripped.split()[1] if len(stripped.split()) > 1 and kw != "example" else kw.strip()
                symbols.append({{
                    "name": name,
                    "kind": 6,
                    "range": {{"start": {{"line": i, "character": 0}}, "end": {{"line": end, "character": len(lines[end])}}}},
                    "selectionRange": {{"start": {{"line": i, "character": 0}}, "end": {{"line": i, "character": len(line)}}}}
                }})
                if end > i:
                    folds.append({{"startLine": i, "endLine": end, "kind": "region"}})
                break
    return symbols, folds

while header := stream.readline():
    length = int(header.split(b":", 1)[1])
    while stream.readline().strip():
        pass
    msg = json.loads(stream.read(length))
    method = msg.get("method")
    if "id" not in msg:
        log({{"notification": method, "params": msg.get("params")}})
        if method == "textDocument/didOpen":
            uri = msg["params"]["textDocument"]["uri"]
            documents[uri] = msg["params"]["textDocument"]["text"]
            send({{
                "jsonrpc": "2.0",
                "method": "$/lean/fileProgress",
                "params": {{
                    "textDocument": {{"uri": uri, "version": msg["params"]["textDocument"]["version"]}},
                    "processing": []
                }}
            }})
        continue

    msg_id_placeholder = None
    req_id = msg["id"]
    params = msg.get("params", {{}})
    log({{"request": method, "params": params}})

    if method == "initialize":
        send({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "capabilities": {{
                    "textDocumentSync": 2,
                    "documentSymbolProvider": True,
                    "foldingRangeProvider": True
                }}
            }}
        }})
    elif method == "textDocument/documentSymbol":
        uri = params.get("textDocument", {{}}).get("uri", "")
        symbols, _ = scan_blocks(documents.get(uri, ""))
        send({{"jsonrpc": "2.0", "id": req_id, "result": symbols}})
    elif method == "textDocument/foldingRange":
        uri = params.get("textDocument", {{}}).get("uri", "")
        _, folds = scan_blocks(documents.get(uri, ""))
        send({{"jsonrpc": "2.0", "id": req_id, "result": folds}})
    elif method == "$/lean/rpc/connect":
        if plain_only:
            send({{"jsonrpc": "2.0", "id": req_id, "error": {{"code": -32601, "message": "Method not found"}}}})
        else:
            session_counter += 1
            send({{"jsonrpc": "2.0", "id": req_id, "result": {{"sessionId": f"sess-{{session_counter}}"}}}})
    elif method == "$/lean/plainGoal":
        send({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "rendered": "n : Nat\n⊢ n = n",
                "goals": ["n : Nat\n⊢ n = n"]
            }}
        }})
    elif method == "$/lean/plainTermGoal":
        send({{"jsonrpc": "2.0", "id": req_id, "result": None}})
    elif method == "$/lean/rpc/call":
        rpc_method = params.get("method")
        rpc_params = params.get("params", {{}})
        if rpc_method == "Lean.Widget.getInteractiveGoals":
            pos = rpc_params.get("position", {{}})
            line = pos.get("line", 0)
            goal_ref = 100 + line * 10
            send({{
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {{
                    "goals": [{{
                        "userName": f"case_L{{line + 1}}",
                        "goalPrefix": "⊢ ",
                        "mvarId": f"_uniq.{{line}}",
                        "ctx": {{"p": goal_ref + 1}},
                        "hyps": [
                            {{
                                "names": ["n"],
                                "fvarIds": ["_fvar.1"],
                                "type": {{"tag": [{{"info": {{"p": goal_ref + 2}}, "subexprPos": "/0"}}, {{"text": "ℕ"}}]}},
                                "isInstance": False,
                                "isInserted": True
                            }},
                            {{
                                "names": ["inst"],
                                "fvarIds": ["_fvar.2"],
                                "type": {{"text": "Add ℕ"}},
                                "isInstance": True
                            }}
                        ],
                        "type": {{
                            "tag": [
                                {{"info": {{"p": goal_ref + 3}}, "subexprPos": "", "diffStatus": "wasChanged"}},
                                {{"text": f"n = n"}}
                            ]
                        }}
                    }}]
                }}
            }})
        elif rpc_method == "Lean.Widget.getInteractiveTermGoal":
            send({{"jsonrpc": "2.0", "id": req_id, "result": None}})
        elif rpc_method == "Lean.Widget.getInteractiveDiagnostics":
            send({{
                "jsonrpc": "2.0",
                "id": req_id,
                "result": [{{
                    "range": {{"start": {{"line": 2, "character": 2}}, "end": {{"line": 2, "character": 7}}}},
                    "severity": 2,
                    "message": {{"text": "declaration uses 'sorry'"}}
                }}]
            }})
        elif rpc_method == "Lean.Widget.InteractiveDiagnostics.infoToInteractive":
            send({{
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {{
                    "type": {{"tag": [{{"info": {{"p": 901}}, "subexprPos": ""}}, {{"text": "Prop"}}]}},
                    "exprExplicit": {{"tag": [{{"info": {{"p": 902}}, "subexprPos": ""}}, {{"text": "@Eq ℕ n n"}}]}},
                    "doc": "Equality on **ℕ**."
                }}
            }})
        elif rpc_method == "Lean.Widget.getGoToLocation":
            send({{
                "jsonrpc": "2.0",
                "id": req_id,
                "result": [{{
                    "targetUri": target_uri,
                    "targetRange": {{"start": {{"line": 1, "character": 0}}, "end": {{"line": 1, "character": 7}}}},
                    "targetSelectionRange": {{"start": {{"line": 1, "character": 4}}, "end": {{"line": 1, "character": 7}}}}
                }}]
            }})
        else:
            send({{"jsonrpc": "2.0", "id": req_id, "result": None}})
    else:
        send({{"jsonrpc": "2.0", "id": req_id, "result": None}})
"#,
        log_path = log_path.to_string_lossy(),
        target_uri = target_uri,
        plain_only = if plain_only { "True" } else { "False" },
    );
    fs::write(&script_path, script)?;
    let python = if cfg!(windows) { "python" } else { "python3" };
    Ok(format!("{python} -u {}", script_path.display()))
}

fn with_lean_workspace(
    fixture: &Path,
    plain_only: bool,
    body: impl FnOnce(
        &mut VisualTestContext,
        &Entity<Workspace>,
        &Entity<EditorState>,
        &Path,
    ) -> Result<()>,
) -> Result<()> {
    let root = fixture.join("repository");
    fs::create_dir_all(&root)?;
    ensure!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&root)
            .status()?
            .success()
    );
    let main_lean = root.join("Main.lean");
    let helper_lean = root.join("Helper.lean");
    fs::write(
        &main_lean,
        "def helper : Nat := 42\ntheorem demo (n : Nat) : n = n := by\n  sorry\n",
    )?;
    fs::write(&helper_lean, "def other : Nat := 7\n")?;

    let log_path = fixture.join("lsp.jsonl");
    let command = write_mock_lean_server(fixture, &log_path, &helper_lean, plain_only)?;
    let config_path = fixture.join("config.toml");
    fs::write(&config_path, format!("[lsp.lean]\ncommand = '{command}'\n"))?;
    let config = ConfigFile::load(Some(config_path));
    let store = Arc::new(Store::new(fixture.join("state"))?);

    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    app.update(|cx| {
        gpui_component::init(cx);
        crate::workspace::shortcuts::ensure(cx);
    });
    let mut workspace = None;
    let (_, visual) = app.add_window_view(|window, cx| {
        let view =
            cx.new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
        workspace = Some(view.clone());
        Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();
    visual.simulate_resize(size(px(1100.), px(640.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_repository(
                Location {
                    root: root.clone(),
                    file: Some("Main.lean".into()),
                },
                window,
                cx,
            );
        });
    });

    wait(
        visual,
        "lean server ready and infoview snapshot",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.active_file().is_some_and(|file| {
                    file.language_server.is_some()
                        && file.server_project.as_ref().is_some_and(|project| {
                            matches!(
                                ws.lsp.language_servers.get(&project.key),
                                Some(LanguageService::Session { client, .. })
                                    if client.state() == crate::lsp::SessionState::Ready
                            )
                        })
                        && ws
                            .lean_infoview
                            .live
                            .as_ref()
                            .and_then(|live| live.snapshot.as_ref())
                            .is_some()
                })
            })
        },
    )?;

    let editor = visual.update(|window, cx| {
        let editor = workspace.read(cx).active_file().unwrap().editor.clone();
        editor.update(cx, |state, cx| state.focus(window, cx));
        editor
    });
    frame(visual);
    body(visual, &workspace, &editor, &log_path)
}

fn read_log(log_path: &Path) -> Vec<serde_json::Value> {
    let content = fs::read_to_string(log_path).unwrap_or_default();
    content
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

#[test]
fn lean_infoview_auto_opens_and_toggle_persists_session() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    with_lean_workspace(fixture.path(), false, |visual, workspace, _editor, _| {
        assert!(visual.debug_bounds("lean-infoview-panel").is_some());
        assert!(visual.debug_bounds("lean-infoview-split").is_some());
        assert!(visual.debug_bounds("status-lean-infoview").is_some());

        // Default split should be near 0.62
        let split = visual.debug_bounds("lean-infoview-split").unwrap();
        let divider = visual.debug_bounds("lean-infoview-divider-anchor").unwrap();
        let ratio = (f32::from(divider.left() - split.left())) / f32::from(split.size.width);
        assert!((ratio - 0.62).abs() < 0.03, "unexpected ratio {ratio}");

        // Toggle closed via header close button
        let close = visual.debug_bounds("lean-infoview-close").unwrap();
        visual.simulate_click(close.center(), Modifiers::none());
        frame(visual);

        assert!(visual.debug_bounds("lean-infoview-panel").is_none());
        visual.update(|_, cx| {
            assert_eq!(workspace.read(cx).session.lean_infoview_open, Some(false));
        });

        // Toggle back open via action
        visual.update(|window, cx| {
            window.dispatch_action(Box::new(ToggleLeanInfoView), cx);
        });
        frame(visual);
        assert!(visual.debug_bounds("lean-infoview-panel").is_some());
        visual.update(|_, cx| {
            assert_eq!(workspace.read(cx).session.lean_infoview_open, Some(true));
        });
        Ok(())
    })
}

#[test]
fn lean_infoview_renders_diff_and_collapses_instances_until_clicked() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    with_lean_workspace(fixture.path(), false, |visual, workspace, _, _| {
        // Normal hyp rendered, instance hyp collapsed by default
        assert!(visual.debug_bounds("live:goal:0:hyp:0").is_some());
        assert!(visual.debug_bounds("live:goal:0:inst:1").is_none());
        let toggle = visual
            .debug_bounds("lean-infoview-instances-toggle:live:0:_uniq.0")
            .unwrap();
        visual.simulate_click(toggle.center(), Modifiers::none());
        frame(visual);

        assert!(visual.debug_bounds("live:goal:0:inst:1").is_some());
        visual.update(|_, cx| {
            let live = workspace.read(cx).lean_infoview.live.as_ref().unwrap();
            let hyp = &live.snapshot.as_ref().unwrap().goals.as_ref().unwrap()[0].hyps[0];
            assert_eq!(hyp.is_inserted, Some(true));
        });
        Ok(())
    })
}

#[test]
fn lean_infoview_multi_pin_persists_across_tab_switches_and_unpin_releases_refs() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    with_lean_workspace(
        fixture.path(),
        false,
        |visual, workspace, editor, log_path| {
            // Pin goal #1 at line 0
            let pin_btn = visual.debug_bounds("lean-infoview-pin").unwrap();
            visual.simulate_click(pin_btn.center(), Modifiers::none());
            frame(visual);

            // Move cursor to line 2 and wait for live snapshot update, then pin goal #2
            visual.update(|_, cx| {
                editor.update(cx, |ed, cx| {
                    let text = ed.text().clone();
                    let off = gpui_component::input::RopeExt::position_to_offset(
                        &text,
                        &lsp_types::Position::new(2, 0),
                    );
                    ed.set_selected_range(off..off, cx);
                });
            });
            wait(visual, "second cursor line snapshot", |visual| {
                visual.update(|_, cx| {
                    workspace
                        .read(cx)
                        .lean_infoview
                        .live
                        .as_ref()
                        .is_some_and(|l| l.line == 2 && !l.loading)
                })
            })?;

            visual.update(|window, cx| {
                window.dispatch_action(Box::new(PinLeanGoal), cx);
            });
            frame(visual);
            visual.update(|_, cx| {
                assert_eq!(workspace.read(cx).lean_infoview.pins.len(), 2);
            });

            // Switch to Helper.lean and confirm both pinned cards stay visible!
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.request_file(
                        "Helper.lean".into(),
                        FileOpen::Select {
                            preview: false,
                            position: None,
                        },
                        window,
                        cx,
                    );
                });
            });
            wait(visual, "Helper.lean active", |visual| {
                visual.update(|_, cx| {
                    workspace
                        .read(cx)
                        .tabs
                        .active()
                        .is_some_and(|p| p == Path::new("Helper.lean"))
                })
            })?;
            frame(visual);

            assert!(visual.debug_bounds("lean-infoview-panel").is_some());
            assert!(visual.debug_bounds("lean-infoview-pin-card:1").is_some());
            assert!(visual.debug_bounds("lean-infoview-pin-card:2").is_some());

            // Unpin goal #1 and verify $/lean/rpc/release is sent for its refs
            let unpin1 = visual.debug_bounds("lean-infoview-unpin:1").unwrap();
            visual.simulate_click(unpin1.center(), Modifiers::none());
            wait(visual, "rpc/release after unpin", |_| {
                read_log(log_path)
                    .iter()
                    .any(|entry| entry["notification"] == "$/lean/rpc/release")
            })?;
            visual.update(|_, cx| {
                assert_eq!(workspace.read(cx).lean_infoview.pins.len(), 1);
            });
            Ok(())
        },
    )
}

#[test]
fn lean_infoview_all_messages_click_jumps_to_target_line() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    with_lean_workspace(fixture.path(), false, |visual, _workspace, editor, _| {
        let toggle = visual
            .debug_bounds("lean-infoview-all-messages-toggle")
            .unwrap();
        visual.simulate_click(toggle.center(), Modifiers::none());
        frame(visual);

        let jump = visual
            .debug_bounds("lean-infoview-jump:msg:diag:0")
            .unwrap();
        visual.simulate_click(jump.center(), Modifiers::none());
        frame(visual);

        visual.update(|_, cx| {
            assert_eq!(editor.read(cx).cursor_position().line, 2);
        });
        Ok(())
    })
}

#[test]
fn lean_infoview_subexpr_click_opens_inspector_and_goto_jumps() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    with_lean_workspace(fixture.path(), false, |visual, workspace, _editor, _| {
        let goal_type_bounds = visual.debug_bounds("live:goal:0:type").unwrap();
        let click_point = gpui::point(
            goal_type_bounds.left() + px(4.),
            goal_type_bounds.center().y,
        );
        visual.simulate_click(click_point, Modifiers::none());

        wait(visual, "subexpr inspector loaded", |visual| {
            visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .lean_infoview
                    .subexpr_inspector
                    .as_ref()
                    .is_some_and(|ins| !ins.loading && !ins.stack.is_empty())
            })
        })?;
        frame(visual);

        assert!(visual.debug_bounds("lean-infoview-inspector").is_some());
        let copy_btn = visual.debug_bounds("lean-infoview-inspector-copy").unwrap();
        visual.simulate_click(copy_btn.center(), Modifiers::none());
        frame(visual);
        assert_eq!(
            visual
                .read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some("@Eq ℕ n n : Prop")
        );

        let goto_def = visual
            .debug_bounds("lean-infoview-inspector-goto-def")
            .unwrap();
        visual.simulate_click(goto_def.center(), Modifiers::none());

        wait(visual, "open_definition jumped to Helper.lean", |visual| {
            visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .tabs
                    .active()
                    .is_some_and(|p| p == Path::new("Helper.lean"))
            })
        })?;
        Ok(())
    })
}

#[test]
fn lean_infoview_falls_back_to_plain_goal_when_rpc_unsupported() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    with_lean_workspace(fixture.path(), true, |visual, workspace, _, _| {
        visual.update(|_, cx| {
            let snap = workspace
                .read(cx)
                .lean_infoview
                .live
                .as_ref()
                .and_then(|l| l.snapshot.as_ref())
                .unwrap();
            assert!(!snap.is_rpc);
            assert!(snap.plain_goal_fallback.is_some());
        });
        assert!(visual.debug_bounds("lean-infoview-panel").is_some());
        Ok(())
    })
}

#[test]
fn lean_infoview_restart_file_triggers_document_restart() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    with_lean_workspace(
        fixture.path(),
        false,
        |visual, _workspace, _editor, log_path| {
            let initial_opens = read_log(log_path)
                .iter()
                .filter(|entry| entry["notification"] == "textDocument/didOpen")
                .count();
            assert_eq!(initial_opens, 1);

            visual.update(|window, cx| {
                window.dispatch_action(Box::new(RestartLeanFile), cx);
            });

            wait(visual, "didClose + didOpen from Document::restart", |_| {
                let entries = read_log(log_path);
                let closes = entries
                    .iter()
                    .filter(|entry| entry["notification"] == "textDocument/didClose")
                    .count();
                let opens = entries
                    .iter()
                    .filter(|entry| entry["notification"] == "textDocument/didOpen")
                    .count();
                closes >= 1 && opens >= 2
            })?;
            Ok(())
        },
    )
}

#[test]
fn lean_infoview_missing_or_failed_server_shows_no_server_message() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repository");
    fs::create_dir_all(&root)?;
    ensure!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&root)
            .status()?
            .success()
    );
    fs::write(
        root.join("Main.lean"),
        "theorem demo (n : Nat) : n = n := by\n  rfl\n",
    )?;

    let config_path = fixture.path().join("config.toml");
    fs::write(&config_path, "[lsp]\nenabled = false\n")?;
    let config = ConfigFile::load(Some(config_path));
    let store = Arc::new(Store::new(fixture.path().join("state"))?);

    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(true),
    );
    app.update(|cx| {
        gpui_component::init(cx);
        crate::workspace::shortcuts::ensure(cx);
    });
    let mut workspace = None;
    let (_, visual) = app.add_window_view(|window, cx| {
        let view =
            cx.new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
        workspace = Some(view.clone());
        Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();
    visual.simulate_resize(size(px(1100.), px(640.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_repository(
                Location {
                    root: root.clone(),
                    file: Some("Main.lean".into()),
                },
                window,
                cx,
            );
        });
    });

    wait(visual, "live placeholder rendered", |visual| {
        visual
            .debug_bounds("lean-infoview-live-placeholder")
            .is_some()
    })?;

    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        let live = ws.lean_infoview.live.as_ref().unwrap();
        assert_eq!(
            ws.live_placeholder_message(live).as_ref(),
            rust_i18n::t!("lean_infoview.no_server").as_ref()
        );
    });

    // Also verify failed LanguageService state yields no_server rather than waiting_for_server.
    visual.update(|_, cx| {
        workspace.update(cx, |ws, _cx| {
            let key = ws
                .files
                .get(Path::new("Main.lean"))
                .and_then(|f| f.server_project.as_ref())
                .map(|p| p.key.clone());
            if let Some(key) = key {
                ws.lsp.startup_lsp.enabled = true;
                ws.lsp
                    .language_servers
                    .insert(key, LanguageService::Failed("lean failed".into()));
            }
            let live = ws.lean_infoview.live.as_ref().unwrap();
            assert_eq!(
                ws.live_placeholder_message(live).as_ref(),
                rust_i18n::t!("lean_infoview.no_server").as_ref()
            );
        });
    });
    Ok(())
}

#[test]
fn lean_infoview_non_lean_tab_with_pins_hides_pin_button_and_live_header() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    with_lean_workspace(fixture.path(), false, |visual, workspace, _, _| {
        let notes = fixture.path().join("repository").join("notes.txt");
        fs::write(&notes, "plain text notes\n")?;

        let pin_btn = visual.debug_bounds("lean-infoview-pin").unwrap();
        visual.simulate_click(pin_btn.center(), Modifiers::none());
        frame(visual);

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.request_file(
                    "notes.txt".into(),
                    FileOpen::Select {
                        preview: false,
                        position: None,
                    },
                    window,
                    cx,
                );
            });
        });
        wait(visual, "notes.txt active", |visual| {
            visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .tabs
                    .active()
                    .is_some_and(|p| p == Path::new("notes.txt"))
            })
        })?;
        frame(visual);

        assert!(visual.debug_bounds("lean-infoview-panel").is_some());
        assert!(visual.debug_bounds("lean-infoview-pin-card:1").is_some());
        assert!(visual.debug_bounds("lean-infoview-pin").is_none());
        assert!(visual.debug_bounds("lean-infoview-progress").is_none());
        assert!(visual.debug_bounds("lean-infoview-restart").is_none());
        assert!(
            visual
                .debug_bounds("lean-infoview-header-location")
                .is_some()
        );

        // Closing all tabs hides the InfoView status bar button.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.close_tabs(vec!["Main.lean".into(), "notes.txt".into()], window, cx);
            });
        });
        frame(visual);
        assert!(visual.debug_bounds("status-lean-infoview").is_none());
        Ok(())
    })
}

#[test]
fn lean_infoview_paused_on_other_lean_tab_shows_paused_notice() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    with_lean_workspace(fixture.path(), false, |visual, workspace, _, _| {
        let pause_btn = visual.debug_bounds("lean-infoview-pause").unwrap();
        visual.simulate_click(pause_btn.center(), Modifiers::none());
        frame(visual);

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.request_file(
                    "Helper.lean".into(),
                    FileOpen::Select {
                        preview: false,
                        position: None,
                    },
                    window,
                    cx,
                );
            });
        });
        wait(visual, "Helper.lean active", |visual| {
            visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .tabs
                    .active()
                    .is_some_and(|p| p == Path::new("Helper.lean"))
            })
        })?;
        frame(visual);

        assert!(visual.debug_bounds("lean-infoview-paused-notice").is_some());

        // Clicking Resume refreshes Helper.lean and clears the paused notice.
        let resume_btn = visual.debug_bounds("lean-infoview-pause").unwrap();
        visual.simulate_click(resume_btn.center(), Modifiers::none());
        wait(visual, "Helper.lean live snapshot after resume", |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                !ws.lean_infoview.paused
                    && ws.lean_infoview.live.as_ref().is_some_and(|live| {
                        live.path == Path::new("Helper.lean")
                            && !live.loading
                            && live.snapshot.is_some()
                    })
            })
        })?;
        frame(visual);
        assert!(visual.debug_bounds("lean-infoview-paused-notice").is_none());
        Ok(())
    })
}

#[test]
fn lean_infoview_cursor_move_preserves_trace_expansions_until_edit() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    with_lean_workspace(fixture.path(), false, |visual, workspace, editor, _| {
        visual.update(|_, cx| {
            workspace.update(cx, |this, _| {
                for key in ["live:diag:0:trace:0", "msg:diag:0:trace:0"] {
                    this.lean_infoview.trace_expansions.insert(
                        key.to_owned(),
                        super::TraceExpansionState {
                            expanded: true,
                            lazy: None,
                            refs: Vec::new(),
                            session_id: None,
                            document: None,
                        },
                    );
                }
            });
        });

        // Move cursor without editing text.
        visual.update(|_, cx| {
            editor.update(cx, |ed, cx| {
                let text = ed.text().clone();
                let off = gpui_component::input::RopeExt::position_to_offset(
                    &text,
                    &lsp_types::Position::new(2, 0),
                );
                ed.set_selected_range(off..off, cx);
            });
        });
        wait(visual, "cursor moved to line 2", |visual| {
            visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .lean_infoview
                    .live
                    .as_ref()
                    .is_some_and(|l| l.line == 2 && !l.loading)
            })
        })?;

        visual.update(|_, cx| {
            let traces = &workspace.read(cx).lean_infoview.trace_expansions;
            assert!(traces.contains_key("live:diag:0:trace:0"));
            assert!(traces.contains_key("msg:diag:0:trace:0"));
        });

        // Editing text clears live/msg trace expansions.
        visual.update(|window, cx| {
            editor.update(cx, |ed, cx| {
                ed.replace_text_in_range(None, " ", window, cx);
            });
        });
        frame(visual);
        visual.update(|_, cx| {
            let traces = &workspace.read(cx).lean_infoview.trace_expansions;
            assert!(!traces.contains_key("live:diag:0:trace:0"));
            assert!(!traces.contains_key("msg:diag:0:trace:0"));
        });
        Ok(())
    })
}

#[test]
fn lean_infoview_shows_fallback_editor_diagnostics_and_fatal_progress_pill() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    with_lean_workspace(fixture.path(), false, |visual, workspace, editor, _| {
        visual.update(|_, cx| {
            let path = std::path::PathBuf::from("Main.lean");
            workspace.update(cx, |this, cx| {
                // Simulate fatal $/lean/fileProgress (kind: 2) and empty RPC diagnostics
                // alongside a standard LSP diagnostic published on the editor.
                this.on_lean_document_updated(
                    &path,
                    Some(vec![crate::lsp::lean::FileProgressProcessingInfo {
                        range: lsp_types::Range::new(
                            lsp_types::Position::new(0, 0),
                            lsp_types::Position::new(1, 0),
                        ),
                        kind: Some(crate::lsp::lean::FILE_PROGRESS_FATAL_ERROR),
                    }]),
                    false,
                    cx,
                );
                let cursor_line = this.lean_infoview.live.as_ref().map_or(0, |l| l.line);
                if let Some(live) = this.lean_infoview.live.as_mut()
                    && let Some(snapshot) = live.snapshot.as_mut()
                {
                    snapshot.diagnostics.clear();
                }
                editor.update(cx, |ed, cx| {
                    let text = ed.text().clone();
                    if let Some(set) = ed.diagnostics_mut() {
                        set.reset(&text);
                        set.extend(vec![lsp_types::Diagnostic {
                            range: lsp_types::Range::new(
                                lsp_types::Position::new(cursor_line, 0),
                                lsp_types::Position::new(cursor_line, 6),
                            ),
                            severity: Some(lsp_types::DiagnosticSeverity::ERROR),
                            message: "unknown module prefix 'Missing'".into(),
                            ..Default::default()
                        }]);
                    }
                    cx.notify();
                });
                cx.notify();
            });
        });
        frame(visual);
        assert!(visual.debug_bounds("lean-infoview-progress").is_none());
        assert!(
            visual
                .debug_bounds("lean-infoview-fatal-progress")
                .is_some()
        );
        assert!(
            visual
                .debug_bounds("lean-infoview-cursor-messages")
                .is_some()
        );
        assert!(visual.debug_bounds("lean-infoview-all-messages").is_some());
        Ok(())
    })
}

#[test]
fn lean_infoview_stale_utf8_hovered_subexpr_does_not_panic_on_render() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    with_lean_workspace(fixture.path(), false, |visual, workspace, _, _| {
        visual.update(|_, cx| {
            workspace.update(cx, |this, cx| {
                if let Some(live) = this.lean_infoview.live.as_mut()
                    && let Some(snapshot) = live.snapshot.as_mut()
                    && let Some(goals) = snapshot.goals.as_mut()
                    && let Some(goal) = goals.first_mut()
                {
                    goal.type_ = crate::lsp::lean::TaggedText::Tag(
                        crate::lsp::lean::SubexprInfo {
                            info: crate::lsp::lean::RpcRef(serde_json::json!({ "p": 999 })),
                            subexpr_pos: String::new(),
                            diff_status: None,
                        },
                        Box::new(crate::lsp::lean::TaggedText::Text("∀ x : ℕ, x → ℕ".into())),
                    );
                }
                // Simulate a stale hover range landing inside the multi-byte '∀' char (0..3).
                this.lean_infoview.hovered_subexpr = Some(super::HoveredSubexpr {
                    element_id: "live:goal:0:type".into(),
                    range: 1..4,
                });
                cx.notify();
            });
        });
        frame(visual);
        assert!(visual.debug_bounds("lean-infoview-goals").is_some());
        Ok(())
    })
}

#[test]
fn lean_gutter_proof_status_progress_and_lsp_folding() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    with_lean_workspace(fixture.path(), false, |visual, workspace, editor, _| {
        wait(visual, "lean symbols and lsp folding populated", |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                let path = Path::new("Main.lean");
                let file = ws.files.get(path)?;
                let has_fold = file.editor.read(cx).display_map().is_fold_candidate(1);
                let has_decl = !file.lean_gutter.declarations.is_empty();
                Some(has_fold && has_decl)
            }) == Some(true)
        })?;
        frame(visual);

        // LSP folding survives TextMate empty highlighter fold updates.
        visual.update(|_, cx| {
            editor.update(cx, |ed, cx| {
                ed.apply_highlighter_fold_candidates(Vec::new(), cx);
                assert!(ed.display_map().is_fold_candidate(1));
            });
        });
        frame(visual);

        // Verified theorem shows check icon; non-sorry warning keeps check icon.
        assert!(visual.debug_bounds("gutter-icon-check-1").is_some());
        let path = std::path::PathBuf::from("Main.lean");
        visual.update(|_, cx| {
            editor.update(cx, |ed, cx| {
                let text = ed.text().clone();
                if let Some(set) = ed.diagnostics_mut() {
                    set.reset(&text);
                    set.extend(vec![lsp_types::Diagnostic {
                        range: lsp_types::Range::new(
                            lsp_types::Position::new(1, 14),
                            lsp_types::Position::new(1, 15),
                        ),
                        severity: Some(lsp_types::DiagnosticSeverity::WARNING),
                        message: "unused variable `n`".into(),
                        ..Default::default()
                    }]);
                }
                cx.notify();
            });
            workspace.update(cx, |this, cx| {
                this.on_lean_document_updated(&path, None, true, cx);
            });
        });
        frame(visual);
        assert!(visual.debug_bounds("gutter-icon-check-1").is_some());

        // `sorry` warning shows amber warning icon.
        visual.update(|_, cx| {
            editor.update(cx, |ed, cx| {
                let text = ed.text().clone();
                if let Some(set) = ed.diagnostics_mut() {
                    set.reset(&text);
                    set.extend(vec![lsp_types::Diagnostic {
                        range: lsp_types::Range::new(
                            lsp_types::Position::new(2, 2),
                            lsp_types::Position::new(2, 7),
                        ),
                        severity: Some(lsp_types::DiagnosticSeverity::WARNING),
                        message: "declaration uses `sorry`".into(),
                        ..Default::default()
                    }]);
                }
                cx.notify();
            });
            workspace.update(cx, |this, cx| {
                this.on_lean_document_updated(&path, None, true, cx);
            });
        });
        frame(visual);
        assert!(visual.debug_bounds("gutter-icon-warning-1").is_some());

        // Active fileProgress shows spinner icon and fold-edge progress bar.
        visual.update(|_, cx| {
            workspace.update(cx, |this, cx| {
                this.on_lean_document_updated(
                    &path,
                    Some(vec![crate::lsp::lean::FileProgressProcessingInfo {
                        range: lsp_types::Range::new(
                            lsp_types::Position::new(1, 0),
                            lsp_types::Position::new(3, 0),
                        ),
                        kind: Some(crate::lsp::lean::FILE_PROGRESS_PROCESSING),
                    }]),
                    false,
                    cx,
                );
                let ranges = this.files[&path].lean_gutter.progress_marks.get_ranges(cx);
                assert_eq!(ranges.len(), 1);
            });
        });
        frame(visual);
        assert!(visual.debug_bounds("gutter-icon-spinner-1").is_some());

        // Fatal progress shows error icon.
        visual.update(|_, cx| {
            workspace.update(cx, |this, cx| {
                this.on_lean_document_updated(
                    &path,
                    Some(vec![crate::lsp::lean::FileProgressProcessingInfo {
                        range: lsp_types::Range::new(
                            lsp_types::Position::new(1, 0),
                            lsp_types::Position::new(3, 0),
                        ),
                        kind: Some(crate::lsp::lean::FILE_PROGRESS_FATAL_ERROR),
                    }]),
                    false,
                    cx,
                );
            });
        });
        frame(visual);
        assert!(visual.debug_bounds("gutter-icon-error-1").is_some());

        // Clear progress & diagnostics, add a non-foldable decl on line 0, and click its icon.
        visual.update(|window, cx| {
            editor.update(cx, |ed, cx| {
                if let Some(set) = ed.diagnostics_mut() {
                    set.clear();
                }
                ed.set_cursor_position(lsp_types::Position::new(2, 0), window, cx);
                cx.notify();
            });
            workspace.update(cx, |this, cx| {
                this.lean_infoview.progress.remove(&path);
                if let Some(file) = this.files.get_mut(&path) {
                    file.lean_gutter.symbols_task = gpui::Task::ready(());
                    file.lean_gutter.declarations.push(
                        crate::workspace::lean_gutter::LeanProofDecl {
                            name: "ex".into(),
                            header_line: 0,
                            start_line: 0,
                            end_line: 0,
                        },
                    );
                }
                this.sync_lean_gutter_indicators(&path, cx);
            });
        });
        frame(visual);
        assert!(visual.debug_bounds("gutter-icon-check-1").is_some());
        let ex_icon = visual.debug_bounds("gutter-icon-0").unwrap();
        visual.simulate_click(ex_icon.center(), Modifiers::none());
        frame(visual);
        visual.update(|_, cx| {
            assert_eq!(editor.read(cx).cursor_position().line, 0);
        });
        Ok(())
    })
}

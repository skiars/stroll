use std::{
    collections::HashMap,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use gpui::{
    AnyWindowHandle, AppContext as _, Entity, Focusable as _, Modifiers, MouseButton,
    MouseDownEvent, MouseUpEvent, Pixels, Point, TestAppContext, TestDispatcher, VisualTestContext,
    px, size,
};
use gpui_component::Root;

use super::ToggleAgentPanel;
use crate::{
    agent::protocol::{AgentRunState, AssistantBlock, ToolCallStatus, TranscriptItem},
    config::ConfigFile,
    repository::{Location, Store},
    session::{RightInspectorLayout, RightInspectorTab},
    workspace::{Workspace, WorkspaceView},
};

fn simulate_double_click(visual: &mut VisualTestContext, position: Point<Pixels>) {
    visual.simulate_event(MouseDownEvent {
        position,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    visual.simulate_event(MouseUpEvent {
        position,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
    });
}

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

fn init_git_repo(root: &Path) -> Result<()> {
    ensure!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(root)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?
            .success()
    );
    ensure!(
        Command::new("git")
            .args(["config", "user.email", "test@example.com"])
            .current_dir(root)
            .status()?
            .success()
    );
    ensure!(
        Command::new("git")
            .args(["config", "user.name", "Test User"])
            .current_dir(root)
            .status()?
            .success()
    );
    ensure!(
        Command::new("git")
            .args(["add", "-A"])
            .current_dir(root)
            .status()?
            .success()
    );
    ensure!(
        Command::new("git")
            .args(["commit", "-q", "-m", "init", "--allow-empty"])
            .current_dir(root)
            .status()?
            .success()
    );
    Ok(())
}

fn write_mock_pi_script(dir: &Path, log_path: &Path, root: &Path) -> Result<PathBuf> {
    let script_path = dir.join("mock_pi.py");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, sys

LOG_PATH = {log_path:?}
DEFAULT_ROOT = {root:?}

if "--version" in sys.argv:
    print("pi 1.10.0-mock")
    sys.exit(0)

session_path = None
for i, arg in enumerate(sys.argv[1:]):
    if arg == "--session" and i + 2 < len(sys.argv):
        session_path = sys.argv[i + 2]
    elif arg.startswith("--session="):
        session_path = arg.split("=", 1)[1]

def log(entry):
    with open(LOG_PATH, "a", encoding="utf-8") as f:
        f.write(json.dumps(entry) + "\n")

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

messages = []
if session_path and os.path.isfile(session_path):
    with open(session_path, "r", encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            try:
                entry = json.loads(line)
            except Exception:
                continue
            if entry.get("type") == "message" and isinstance(entry.get("message"), dict):
                messages.append(entry["message"])

session_id = "sess-mock-1"
session_name = "Mock Session"
model = {{"provider": "anthropic", "id": "claude-sonnet-4-5", "name": "Claude Sonnet 4.5"}}
thinking_level = "medium"
is_streaming = False
steering_queue = []
follow_up_queue = []
turn_counter = 0

def load_session_messages(path):
    loaded = []
    if path and os.path.isfile(path):
        with open(path, "r", encoding="utf-8") as f:
            for line in f:
                line = line.strip()
                if not line:
                    continue
                try:
                    entry = json.loads(line)
                except Exception:
                    continue
                if entry.get("type") == "message" and isinstance(entry.get("message"), dict):
                    loaded.append(entry["message"])
    return loaded

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    cmd = json.loads(line)
    ctype = cmd.get("type")
    req_id = cmd.get("id")
    log(cmd)

    if ctype == "get_state":
        emit({{
            "type": "response",
            "command": "get_state",
            "id": req_id,
            "success": True,
            "data": {{
                "sessionId": session_id,
                "sessionFile": session_path,
                "sessionName": session_name,
                "model": model,
                "thinkingLevel": thinking_level,
                "isStreaming": is_streaming,
                "isCompacting": False,
                "autoCompactionEnabled": True,
                "messageCount": len(messages),
                "pendingMessageCount": len(steering_queue) + len(follow_up_queue),
            }},
        }})
    elif ctype == "get_messages":
        emit({{
            "type": "response",
            "command": "get_messages",
            "id": req_id,
            "success": True,
            "data": {{"messages": messages}},
        }})
    elif ctype == "get_available_models":
        emit({{
            "type": "response",
            "command": "get_available_models",
            "id": req_id,
            "success": True,
            "data": {{"models": [
                model,
                {{"provider": "openai", "id": "gpt-5", "name": "GPT-5"}},
            ]}},
        }})
    elif ctype == "get_available_thinking_levels":
        emit({{
            "type": "response",
            "command": "get_available_thinking_levels",
            "id": req_id,
            "success": True,
            "data": {{"levels": ["off", "low", "medium", "high"]}},
        }})
    elif ctype == "get_session_stats":
        emit({{
            "type": "response",
            "command": "get_session_stats",
            "id": req_id,
            "success": True,
            "data": {{"tokens": {{"input": 10, "output": 20, "total": 30}}, "cost": 0.0}},
        }})
    elif ctype == "prompt":
        msg = cmd.get("message", "")
        behavior = cmd.get("streamingBehavior")
        if is_streaming and behavior in ("steer", "followUp"):
            if behavior == "steer":
                steering_queue.append(msg)
            else:
                follow_up_queue.append(msg)
            emit({{
                "type": "response",
                "command": "prompt",
                "id": req_id,
                "success": True,
                "data": {{"disposition": "queued"}},
            }})
            emit({{
                "type": "queue_update",
                "steering": list(steering_queue),
                "followUp": list(follow_up_queue),
            }})
            continue

        turn_counter += 1
        emit({{
            "type": "response",
            "command": "prompt",
            "id": req_id,
            "success": True,
            "data": {{"disposition": "started"}},
        }})
        user_msg = {{"role": "user", "content": msg, "timestamp": turn_counter * 10}}
        messages.append(user_msg)
        emit({{"type": "agent_start"}})
        emit({{"type": "message_start", "message": user_msg}})
        emit({{"type": "message_end", "message": user_msg}})

        if "stream-slow" in msg:
            is_streaming = True
            asst = {{"role": "assistant", "content": [{{"type": "text", "text": "Working..."}}], "timestamp": turn_counter * 10 + 1}}
            emit({{"type": "message_start", "message": asst}})
            emit({{"type": "message_update", "assistantMessageEvent": {{"type": "text_delta", "contentIndex": 0, "delta": "Working..."}}}})
            continue

        if "ask-confirm" in msg:
            emit({{
                "type": "extension_ui_request",
                "id": "ui-confirm-1",
                "method": "confirm",
                "title": "Apply risky change?",
                "message": "Confirm applying mock edit",
            }})
            continue

        if "ask-select" in msg:
            emit({{
                "type": "extension_ui_request",
                "id": "ui-select-1",
                "method": "select",
                "title": "Choose target",
                "options": ["Option Alpha", "Option Beta"],
            }})
            continue

        tool_id = f"tc-{{turn_counter}}"
        asst_start = {{"role": "assistant", "content": [], "timestamp": turn_counter * 10 + 1}}
        emit({{"type": "message_start", "message": asst_start}})
        emit({{"type": "message_update", "assistantMessageEvent": {{"type": "thinking_start", "contentIndex": 0}}}})
        emit({{"type": "message_update", "assistantMessageEvent": {{"type": "thinking_delta", "contentIndex": 0, "delta": "Checking repository files."}}}})
        emit({{"type": "message_update", "assistantMessageEvent": {{"type": "thinking_end", "contentIndex": 0}}}})
        emit({{"type": "message_update", "assistantMessageEvent": {{"type": "text_start", "contentIndex": 1}}}})
        emit({{"type": "message_update", "assistantMessageEvent": {{"type": "text_delta", "contentIndex": 1, "delta": "Inspected `src/lib.rs` successfully."}}}})
        emit({{"type": "message_update", "assistantMessageEvent": {{"type": "text_end", "contentIndex": 1}}}})
        emit({{"type": "message_update", "assistantMessageEvent": {{
            "type": "toolcall_end",
            "contentIndex": 2,
            "toolCall": {{"id": tool_id, "name": "read", "arguments": {{"path": os.path.join(DEFAULT_ROOT, "src/lib.rs"), "offset": 1}}}}
        }}}})
        emit({{
            "type": "tool_execution_start",
            "toolCallId": tool_id,
            "toolName": "read",
            "args": {{"path": os.path.join(DEFAULT_ROOT, "src/lib.rs"), "offset": 1}},
        }})
        emit({{
            "type": "tool_execution_end",
            "toolCallId": tool_id,
            "toolName": "read",
            "result": {{"content": [{{"type": "text", "text": "pub fn answer() -> i32 {{ 42 }}"}}]}},
            "isError": False,
        }})
        final_asst = {{
            "role": "assistant",
            "content": [
                {{"type": "thinking", "thinking": "Checking repository files."}},
                {{"type": "text", "text": "Inspected `src/lib.rs` successfully."}},
                {{"type": "toolCall", "id": tool_id, "name": "read", "arguments": {{"path": os.path.join(DEFAULT_ROOT, "src/lib.rs"), "offset": 1}}}},
            ],
            "timestamp": turn_counter * 10 + 2,
        }}
        messages.append(final_asst)
        emit({{"type": "message_end", "message": final_asst}})
        emit({{"type": "agent_end", "messages": [user_msg, final_asst]}})
        emit({{"type": "agent_settled", "aborted": False}})

    elif ctype == "clear_queue":
        s = list(steering_queue)
        f = list(follow_up_queue)
        steering_queue.clear()
        follow_up_queue.clear()
        emit({{
            "type": "response",
            "command": "clear_queue",
            "id": req_id,
            "success": True,
            "data": {{"steering": s, "followUp": f}},
        }})
    elif ctype == "abort":
        is_streaming = False
        emit({{"type": "response", "command": "abort", "id": req_id, "success": True}})
        emit({{"type": "agent_settled", "aborted": True}})
    elif ctype == "extension_ui_response":
        asst = {{"role": "assistant", "content": [{{"type": "text", "text": "Interaction handled."}}], "timestamp": 999}}
        messages.append(asst)
        emit({{"type": "message_start", "message": asst}})
        emit({{"type": "message_end", "message": asst}})
        emit({{"type": "agent_settled", "aborted": False}})
    elif ctype == "switch_session":
        target = cmd.get("sessionPath")
        session_path = target
        session_id = os.path.basename(target) if target else "switched"
        session_name = None
        messages = load_session_messages(target)
        emit({{
            "type": "response",
            "command": "switch_session",
            "id": req_id,
            "success": True,
            "data": {{"cancelled": False}},
        }})
    elif ctype == "new_session":
        session_path = None
        session_name = "New Session"
        messages = []
        emit({{
            "type": "response",
            "command": "new_session",
            "id": req_id,
            "success": True,
            "data": {{"cancelled": False}},
        }})
    elif ctype == "set_model":
        model = {{"provider": cmd.get("provider", ""), "id": cmd.get("modelId", ""), "name": cmd.get("modelId", "")}}
        emit({{"type": "response", "command": "set_model", "id": req_id, "success": True, "data": model}})
    elif ctype == "set_thinking_level":
        thinking_level = cmd.get("level", "medium")
        emit({{"type": "response", "command": "set_thinking_level", "id": req_id, "success": True}})
        emit({{"type": "thinking_level_changed", "level": thinking_level}})
    else:
        emit({{"type": "response", "command": ctype, "id": req_id, "success": True}})
"#
    );
    fs::write(&script_path, script)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755))?;
    }
    Ok(script_path)
}

fn write_mock_lean_server(dir: &Path, target_file: &Path) -> Result<String> {
    let script_path = dir.join("mock_lean_lsp.py");
    let target_uri = url::Url::from_file_path(target_file).unwrap().to_string();
    let script = format!(
        r#"import json, sys

target_uri = {target_uri:?}
stream = sys.stdin.buffer
out = sys.stdout.buffer

def send(obj):
    data = json.dumps(obj).encode()
    out.write(b"Content-Length: %d\r\n\r\n" % len(data) + data)
    out.flush()

session_counter = 0

while header := stream.readline():
    length = int(header.split(b":", 1)[1])
    while stream.readline().strip():
        pass
    msg = json.loads(stream.read(length))
    method = msg.get("method")
    if "id" not in msg:
        if method == "textDocument/didOpen":
            uri = msg["params"]["textDocument"]["uri"]
            send({{
                "jsonrpc": "2.0",
                "method": "$/lean/fileProgress",
                "params": {{"textDocument": {{"uri": uri, "version": msg["params"]["textDocument"]["version"]}}, "processing": []}},
            }})
        continue

    req_id = msg["id"]
    if method == "initialize":
        send({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{"capabilities": {{"textDocumentSync": 1}}}},
        }})
    elif method == "shutdown":
        send({{"jsonrpc": "2.0", "id": req_id, "result": None}})
    elif method == "$/lean/rpc/connect":
        session_counter += 1
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"sessionId": f"lean-rpc-{{session_counter}}"}}}})
    elif method == "$/lean/rpc/call":
        rpc_method = msg["params"].get("method")
        if rpc_method == "Lean.Widget.getInteractiveGoals":
            send({{
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {{
                    "goals": [{{
                        "hyps": [{{"names": ["n"], "type": {{"text": "Nat"}}, "isInstance": False, "isInserted": False, "isRemoved": False}}],
                        "type": {{"text": "n + 0 = n"}},
                        "goalPrefix": "⊢ ",
                        "userName": "base",
                    }}]
                }},
            }})
        elif rpc_method == "Lean.Widget.getInteractiveTermGoal":
            send({{"jsonrpc": "2.0", "id": req_id, "result": None}})
        elif rpc_method == "Lean.Widget.getInteractiveDiagnostics":
            send({{"jsonrpc": "2.0", "id": req_id, "result": []}})
        else:
            send({{"jsonrpc": "2.0", "id": req_id, "result": None}})
    elif method in ("textDocument/documentSymbol", "textDocument/foldingRange"):
        send({{"jsonrpc": "2.0", "id": req_id, "result": []}})
    elif method == "$/lean/rpc/release":
        send({{"jsonrpc": "2.0", "id": req_id, "result": None}})
    else:
        send({{"jsonrpc": "2.0", "id": req_id, "result": None}})
"#
    );
    fs::write(&script_path, script)?;
    Ok(format!("python3 -u {}", script_path.display()))
}

fn setup_workspace(
    root: &Path,
    config_toml: &str,
    initial_file: Option<&str>,
) -> Result<(TestAppContext, Entity<Workspace>, AnyWindowHandle)> {
    let fixture = root.parent().unwrap();
    let config_path = fixture.join("config.toml");
    fs::write(&config_path, config_toml)?;
    let config = ConfigFile::load(Some(config_path));
    let store = Arc::new(Store::new(fixture.join("state"))?);

    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(cfg!(target_os = "linux")),
    );
    app.update(gpui_component::init);

    let mut workspace = None;
    let (_, visual) = app.add_window_view(|window, cx| {
        let view =
            cx.new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
        workspace = Some(view.clone());
        Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();
    let handle = visual.update(|window, _| window.window_handle());
    visual.simulate_resize(size(px(1100.), px(720.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_repository(
                Location {
                    root: root.to_path_buf(),
                    file: initial_file.map(PathBuf::from),
                },
                window,
                cx,
            );
        });
    });
    frame(visual);
    Ok((app, workspace, handle))
}

#[test]
fn agent_panel_toggle_focus_send_stream_and_tool_path_navigation() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    fs::write(
        root.join("src/lib.rs"),
        "pub fn answer() -> i32 {\n    42\n}\n",
    )?;
    init_git_repo(&root)?;

    let log_path = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &log_path, &root)?;
    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
        mock_pi.to_string_lossy()
    );

    let (app, workspace, handle) = setup_workspace(&root, &config_toml, Some("README.md"))?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    // Toggle Agent panel via secondary-shift-a
    let toggle_key = if cfg!(target_os = "macos") {
        "cmd-shift-a"
    } else {
        "ctrl-shift-a"
    };
    visual.simulate_keystrokes(toggle_key);
    wait(visual, "agent panel open and ready", |visual| {
        visual.debug_bounds("agent-panel").is_some()
            && visual.update(|_, cx| {
                workspace.read(cx).agent_panel.active_handle.is_some()
                    && matches!(
                        workspace.read(cx).agent_panel.run_state,
                        AgentRunState::Idle
                    )
            })
    })?;

    // Verify composer is auto-focused
    visual.update(|window, cx| {
        let focused = workspace
            .read(cx)
            .agent_panel
            .composer_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        assert!(focused, "Agent composer should be focused on open");
    });

    // Shift+Enter inserts newline without sending
    visual.simulate_keystrokes("line1");
    visual.simulate_keystrokes("shift-enter");
    visual.simulate_keystrokes("line2");
    frame(visual);
    visual.update(|_, cx| {
        let value = workspace
            .read(cx)
            .agent_panel
            .composer_input
            .read(cx)
            .value()
            .to_string();
        assert_eq!(value, "line1\nline2");
        assert!(workspace.read(cx).agent_panel.transcript.is_empty());
    });

    // Replace with prompt and send via Enter
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("inspect lib", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");

    wait(
        visual,
        "assistant response with tool card settled",
        |visual| {
            visual.debug_bounds("agent-tool-path:src/lib.rs").is_some()
            && visual.update(|_, cx| {
                let ws = workspace.read(cx);
                !ws.agent_panel.is_streaming_or_active()
                    && ws.agent_panel.transcript.len() == 2
                    && ws.agent_panel.transcript.iter().any(|item| {
                        matches!(
                            item,
                            TranscriptItem::Assistant { blocks, streaming: false, .. }
                            if blocks.iter().any(|b| matches!(b, AssistantBlock::Thinking { .. }))
                                && blocks.iter().any(|b| matches!(
                                    b,
                                    AssistantBlock::ToolCall { status: ToolCallStatus::Completed, .. }
                                ))
                        )
                    })
            })
        },
    )?;

    // Click repo path in the tool card -> opens src/lib.rs in left editor
    let path_bounds = visual
        .debug_bounds("agent-tool-path:src/lib.rs")
        .expect("tool card path chip rendered");
    visual.simulate_click(path_bounds.center(), Modifiers::none());

    wait(visual, "src/lib.rs opened in left editor", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .active_file()
                .is_some_and(|file| file.path == Path::new("src/lib.rs"))
        })
    })?;

    Ok(())
}

#[test]
fn agent_panel_streaming_steer_followup_and_escape_abort_restores_queue() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let log_path = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &log_path, &root)?;
    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
        mock_pi.to_string_lossy()
    );

    let (app, workspace, handle) = setup_workspace(&root, &config_toml, Some("README.md"))?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    visual.update(|window, cx| window.dispatch_action(Box::new(ToggleAgentPanel), cx));
    wait(visual, "agent ready", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).agent_panel.active_handle.is_some()
                && matches!(
                    workspace.read(cx).agent_panel.run_state,
                    AgentRunState::Idle
                )
        })
    })?;

    // Start slow streaming turn
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("stream-slow", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");

    wait(visual, "streaming active", |visual| {
        visual.debug_bounds("agent-stop-button").is_some()
            && visual.update(|_, cx| workspace.read(cx).agent_panel.is_streaming_or_active())
    })?;

    // Enter while streaming -> Steer
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("steer msg", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");

    wait(visual, "steer queued", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.steering_queue == vec!["steer msg"])
    })?;

    // Alt+Enter while streaming -> Follow-up
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("followup msg", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("alt-enter");

    wait(visual, "follow-up queued", |visual| {
        visual
            .update(|_, cx| workspace.read(cx).agent_panel.follow_up_queue == vec!["followup msg"])
    })?;

    // Esc while streaming -> clear_queue + abort, restoring queued text into composer
    visual.simulate_keystrokes("escape");

    wait(visual, "aborted and queue restored", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            !ws.agent_panel.is_streaming_or_active()
                && ws.agent_panel.steering_queue.is_empty()
                && ws.agent_panel.follow_up_queue.is_empty()
                && ws.agent_panel.composer_input.read(cx).value().as_str()
                    == "steer msg\nfollowup msg"
        })
    })?;

    let logged = fs::read_to_string(&log_path)?;
    assert!(logged.contains("\"streamingBehavior\": \"steer\""));
    assert!(logged.contains("\"streamingBehavior\": \"followUp\""));
    assert!(logged.contains("\"type\": \"clear_queue\""));
    assert!(logged.contains("\"type\": \"abort\""));

    Ok(())
}

#[test]
fn agent_panel_inline_extension_ui_confirm_and_select() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let log_path = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &log_path, &root)?;
    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
        mock_pi.to_string_lossy()
    );

    let (app, workspace, handle) = setup_workspace(&root, &config_toml, Some("README.md"))?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    visual.update(|window, cx| window.dispatch_action(Box::new(ToggleAgentPanel), cx));
    wait(visual, "agent ready", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).agent_panel.active_handle.is_some()
                && matches!(
                    workspace.read(cx).agent_panel.run_state,
                    AgentRunState::Idle
                )
        })
    })?;

    // Trigger confirm interaction -> Enter confirms via interaction_focus
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("ask-confirm", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");

    wait(visual, "confirm interaction bar", |visual| {
        visual.debug_bounds("agent-interaction-confirm").is_some()
    })?;
    visual.simulate_keystrokes("enter");

    wait(visual, "confirm cleared", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).agent_panel.pending_interaction.is_none()
                && !workspace.read(cx).agent_panel.is_streaming_or_active()
        })
    })?;

    // Trigger select interaction
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("ask-select", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");

    wait(visual, "select interaction options", |visual| {
        visual.debug_bounds("agent-interaction-option:1").is_some()
    })?;
    let opt_bounds = visual.debug_bounds("agent-interaction-option:1").unwrap();
    visual.simulate_click(opt_bounds.center(), Modifiers::none());

    wait(visual, "select cleared and logged", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.pending_interaction.is_none())
            && fs::read_to_string(&log_path)
                .map(|s| s.contains("Option Beta"))
                .unwrap_or(false)
    })?;

    let logged = fs::read_to_string(&log_path)?;
    assert!(logged.contains("\"type\": \"extension_ui_response\""));
    assert!(logged.contains("\"confirmed\": true"));
    assert!(logged.contains("\"value\": \"Option Beta\""));

    Ok(())
}

#[test]
fn agent_panel_project_session_picker_aggregates_worktrees_and_switches() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let main_wt = fixture.path().join("repo");
    let linked_wt = fixture.path().join("repo-feature");
    fs::create_dir_all(&main_wt)?;
    fs::write(main_wt.join("README.md"), "# Demo\n")?;
    init_git_repo(&main_wt)?;
    ensure!(
        Command::new("git")
            .args([
                "worktree",
                "add",
                "-b",
                "feature/auth",
                linked_wt.to_str().unwrap(),
            ])
            .current_dir(&main_wt)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?
            .success()
    );

    let sessions_dir = fixture.path().join("pi-sessions");
    let main_dir = sessions_dir.join(crate::agent::discovery::encode_pi_cwd(&main_wt));
    let linked_dir = sessions_dir.join(crate::agent::discovery::encode_pi_cwd(&linked_wt));
    fs::create_dir_all(&main_dir)?;
    fs::create_dir_all(&linked_dir)?;

    let main_session_path = main_dir.join("main-sess.jsonl");
    fs::write(
        &main_session_path,
        format!(
            "{{\"type\":\"session\",\"version\":3,\"id\":\"sess-main\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"cwd\":{}}}\n{{\"type\":\"session_info\",\"id\":\"e1\",\"parentId\":null,\"timestamp\":\"2026-01-01T00:00:01Z\",\"name\":\"Main Worktree Task\"}}\n{{\"type\":\"message\",\"id\":\"e2\",\"parentId\":\"e1\",\"timestamp\":\"2026-01-01T00:00:02Z\",\"message\":{{\"role\":\"user\",\"content\":\"Hello from main\",\"timestamp\":1}}}}\n",
            serde_json::to_string(&main_wt)?
        ),
    )?;
    std::thread::sleep(Duration::from_millis(25));
    let linked_session_path = linked_dir.join("linked-sess.jsonl");
    fs::write(
        &linked_session_path,
        format!(
            "{{\"type\":\"session\",\"version\":3,\"id\":\"sess-linked\",\"timestamp\":\"2026-01-02T00:00:00Z\",\"cwd\":{}}}\n{{\"type\":\"session_info\",\"id\":\"e1\",\"parentId\":null,\"timestamp\":\"2026-01-02T00:00:01Z\",\"name\":\"Linked Feature Task\"}}\n{{\"type\":\"message\",\"id\":\"e2\",\"parentId\":\"e1\",\"timestamp\":\"2026-01-02T00:00:02Z\",\"message\":{{\"role\":\"user\",\"content\":\"Switched to linked session\",\"timestamp\":2}}}}\n",
            serde_json::to_string(&linked_wt)?
        ),
    )?;

    let log_path = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &log_path, &main_wt)?;
    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
        mock_pi.to_string_lossy()
    );

    let (app, workspace, handle) = setup_workspace(&main_wt, &config_toml, Some("README.md"))?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let mut test_env = HashMap::new();
    test_env.insert(
        OsString::from("PI_CODING_AGENT_SESSION_DIR"),
        sessions_dir.as_os_str().to_os_string(),
    );
    visual.update(|_, cx| {
        workspace.update(cx, |this, _| {
            this.agent_panel.test_sessions_env = Some(test_env);
        });
    });

    visual.update(|window, cx| window.dispatch_action(Box::new(ToggleAgentPanel), cx));
    wait(visual, "agent sessions loaded", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.active_handle.is_some()
                && ws.agent_panel.sessions.len() == 2
                && ws.agent_panel.picker_worktree_count == 2
        })
    })?;

    // Open session picker
    let trigger = visual
        .debug_bounds("agent-session-picker-trigger")
        .expect("session picker trigger rendered");
    visual.simulate_click(trigger.center(), Modifiers::none());
    wait(visual, "session picker rows rendered", |visual| {
        visual
            .debug_bounds("agent-session-row:sess-linked")
            .is_some()
            && visual.debug_bounds("agent-session-row:sess-main").is_some()
    })?;

    // Click linked worktree session -> switches transcript
    let linked_row = visual
        .debug_bounds("agent-session-row:sess-linked")
        .unwrap();
    visual.simulate_click(linked_row.center(), Modifiers::none());

    wait(visual, "transcript updated to switched session", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .transcript
                .iter()
                .any(|item| matches!(item, TranscriptItem::User { text, .. } if text == "Switched to linked session"))
        })
    })?;

    Ok(())
}

#[test]
fn agent_panel_lean_infoview_coexistence_stacked_tabbed_and_send_goal() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    let lean_file = root.join("Main.lean");
    fs::write(
        &lean_file,
        "theorem add_zero (n : Nat) : n + 0 = n := by\n  omega\n",
    )?;
    init_git_repo(&root)?;

    let log_path = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &log_path, &root)?;
    let lean_cmd = write_mock_lean_server(fixture.path(), &lean_file)?;
    let config_toml = format!(
        "[lsp]\nenabled = true\n[lsp.lean]\ncommand = {lean_cmd:?}\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
        mock_pi.to_string_lossy()
    );

    let (app, workspace, handle) = setup_workspace(&root, &config_toml, Some("Main.lean"))?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    // Wait for live Lean Infoview snapshot while Agent is closed -> standalone split preserved
    if let Err(err) = wait(
        visual,
        "live lean infoview with send-to-agent button",
        |visual| {
            visual.debug_bounds("lean-infoview-split").is_some()
                && visual
                    .debug_bounds("lean-infoview-divider-anchor")
                    .is_some()
                && visual.debug_bounds("lean-infoview-send-to-agent").is_some()
                && visual.debug_bounds("right-inspector-rail").is_none()
        },
    ) {
        let split_b = visual.debug_bounds("lean-infoview-split").is_some();
        let divider_b = visual.debug_bounds("lean-infoview-divider").is_some();
        let send_b = visual.debug_bounds("lean-infoview-send-to-agent").is_some();
        let diag = visual.update(|_, cx| {
            let ws = workspace.read(cx);
            let active = ws.active_file().map(|f| {
                (
                    f.path.clone(),
                    f.language_server.is_some(),
                    f.server_project.is_some(),
                )
            });
            let live = ws
                .lean_infoview
                .live
                .as_ref()
                .map(|l| (l.loading, l.snapshot.is_some(), l.error.clone()));
            let servers: Vec<_> = cx
                .try_global::<crate::workspace::language_service::LspRegistry>()
                .into_iter()
                .flat_map(|r| r.entries.values())
                .map(|entry| match &entry.service {
                    crate::workspace::language_service::LanguageService::Checking { .. } => {
                        "Checking"
                    }
                    crate::workspace::language_service::LanguageService::Session {
                        client, ..
                    } => match client.state() {
                        crate::lsp::SessionState::Starting => "Starting",
                        crate::lsp::SessionState::Ready => "Ready",
                        _ => "Other",
                    },
                    _ => "Other",
                })
                .collect();
            format!(
                "active={active:?}, live={live:?}, servers={servers:?}, split={split_b}, divider={divider_b}, send={send_b}",
            )
        });
        anyhow::bail!("{err}: {diag}");
    }

    // Click "Send Goal to Agent" -> opens Agent panel in Stacked mode with goal chip & focus
    let send_goal = visual.debug_bounds("lean-infoview-send-to-agent").unwrap();
    visual.simulate_click(send_goal.center(), Modifiers::none());

    wait(visual, "stacked right inspector with goal chip", |visual| {
        visual.debug_bounds("right-inspector-rail").is_some()
            && visual.debug_bounds("right-inspector-stacked").is_some()
            && visual
                .debug_bounds("agent-lean-split-divider-anchor")
                .is_some()
            && visual.debug_bounds("agent-att-chip:0").is_some()
            && visual.update(|window, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel
                    .composer_input
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
                    && ws.agent_panel.attachments.iter().any(|att| {
                        matches!(
                            att,
                            super::ContextAttachment::LeanGoal { state_text, .. }
                            if state_text.contains("n + 0 = n")
                        )
                    })
            })
    })?;

    // Double-click stacked split divider after changing split -> resets to 0.42
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.set_agent_lean_split_fraction(0.60);
            cx.notify();
        });
    });
    frame(visual);
    let divider = visual
        .debug_bounds("agent-lean-split-divider-anchor")
        .unwrap();
    simulate_double_click(visual, divider.center());
    frame(visual);
    visual.update(|_, cx| {
        assert!((workspace.read(cx).agent_lean_split_fraction() - 0.42).abs() < 0.01);
    });

    // Switch to Tabbed mode
    let layout_toggle = visual.debug_bounds("agent-lean-layout-toggle").unwrap();
    visual.simulate_click(layout_toggle.center(), Modifiers::none());

    wait(visual, "tabbed right inspector mode", |visual| {
        visual.debug_bounds("right-inspector-tabbed").is_some()
            && visual
                .debug_bounds("right-inspector-tab-infoview")
                .is_some()
            && visual.debug_bounds("right-inspector-tab-agent").is_some()
            && visual.update(|_, cx| {
                workspace.read(cx).session.agent_lean_layout == Some(RightInspectorLayout::Tabbed)
            })
    })?;

    // Switch to Infoview tab and verify Infoview takes full right rail
    let info_tab = visual.debug_bounds("right-inspector-tab-infoview").unwrap();
    visual.simulate_click(info_tab.center(), Modifiers::none());
    wait(visual, "infoview tab selected", |visual| {
        visual.debug_bounds("lean-infoview-panel").is_some()
            && visual.debug_bounds("agent-panel").is_none()
            && visual.update(|_, cx| {
                workspace.read(cx).session.agent_lean_active_tab
                    == Some(RightInspectorTab::LeanInfoView)
            })
    })?;

    Ok(())
}

#[cfg(unix)]
fn find_stroll_remote_binary() -> Result<PathBuf> {
    if let Some(path) = option_env!("CARGO_BIN_EXE_stroll-remote") {
        let p = PathBuf::from(path);
        if p.is_file() {
            return Ok(p);
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(target_profile_dir) = exe.parent().and_then(|p| p.parent())
    {
        let candidate = target_profile_dir.join("stroll-remote");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    let mut cmd = Command::new("cargo");
    cmd.args([
        "build",
        "--locked",
        "--no-default-features",
        "--bin",
        "stroll-remote",
    ]);
    if !cfg!(debug_assertions) {
        cmd.arg("--release");
    }
    ensure!(cmd.status()?.success(), "building stroll-remote failed");
    let exe = std::env::current_exe()?;
    let target_profile_dir = exe.parent().and_then(|p| p.parent()).unwrap();
    Ok(target_profile_dir.join("stroll-remote"))
}

#[cfg(unix)]
#[test]
fn agent_panel_remote_ssh_never_falls_back_to_local() -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = tempfile::tempdir()?;
    let repo = fixture.path().join("remote-repo");
    fs::create_dir_all(&repo)?;
    fs::write(repo.join("README.md"), "# Remote\n")?;
    init_git_repo(&repo)?;

    let stroll_remote = find_stroll_remote_binary()?;

    // Create a local mock `pi` binary on disk and verify it is NEVER invoked when remote `pi` is missing.
    let local_marker = fixture.path().join("local-pi-invoked.marker");
    let local_pi = fixture.path().join("local-pi");
    fs::write(
        &local_pi,
        format!("#!/bin/sh\ntouch {:?}\necho 'local pi 1.0'\n", local_marker),
    )?;
    fs::set_permissions(&local_pi, fs::Permissions::from_mode(0o755))?;

    // Remote login shell with empty PATH (no remote `pi`), wrapped around `stroll-remote`.
    let empty_remote_bin = fixture.path().join("empty-remote-bin");
    fs::create_dir_all(&empty_remote_bin)?;
    let login_shell = fixture.path().join("remote-login-sh");
    fs::write(
        &login_shell,
        format!(
            "#!/bin/sh\nexport PATH=\"{}\"\nprintf '\\0stroll-env\\0'\nexec /usr/bin/env -0\n",
            empty_remote_bin.display()
        ),
    )?;
    fs::set_permissions(&login_shell, fs::Permissions::from_mode(0o755))?;

    let wrapper = fixture.path().join("stroll-remote-wrap");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nexport SHELL=\"{}\"\nexec \"{}\" \"$@\"\n",
            login_shell.display(),
            stroll_remote.display()
        ),
    )?;
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755))?;

    let target = crate::remote::SshTarget {
        host: "fixture".into(),
        port: None,
        path: repo.clone(),
    };
    let ssh = crate::remote::SshSession::connect_test_helper_program(target.clone(), &wrapper)?;

    let config_path = fixture.path().join("config.toml");
    fs::write(
        &config_path,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = \"stroll-test-missing-remote-pi\"\nargs = [\"--mode\", \"rpc\"]\n",
    )?;
    let config = ConfigFile::load(Some(config_path));
    let store = Arc::new(Store::new(fixture.path().join("state"))?);

    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(cfg!(target_os = "linux")),
    );
    app.update(gpui_component::init);
    let mut workspace = None;
    let (_, visual) = app.add_window_view(|window, cx| {
        let view =
            cx.new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
        workspace = Some(view.clone());
        Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();
    let handle = visual.update(|window, _| window.window_handle());
    visual.simulate_resize(size(px(1100.), px(720.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_repository_with_ssh(
                Location {
                    root: target.locator(&repo),
                    file: None,
                },
                Some(ssh),
                window,
                cx,
            );
        });
    });

    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;
    wait(visual, "remote repository loaded", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .repository
                .as_ref()
                .is_some_and(|r| r.ssh.is_some())
        })
    })?;
    visual.update(|window, cx| window.dispatch_action(Box::new(ToggleAgentPanel), cx));

    if let Err(err) = wait(visual, "remote-only diagnostic card shown", |visual| {
        visual.debug_bounds("agent-diagnostic-card").is_some()
            && visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.active_handle.is_none()
                    && !ws.agent_panel.probing
                    && ws.agent_panel.probes.iter().any(|p| !p.available)
            })
    }) {
        let card_b = visual.debug_bounds("agent-diagnostic-card").is_some();
        let diag = visual.update(|_, cx| {
            let ws = workspace.read(cx);
            format!(
                "agent_open={:?}, probing={}, probe_error={:?}, probes={:?}, remote_unsupported={}, remote_disconnected={}, last_error={:?}, card={card_b}",
                ws.session.agent_open,
                ws.agent_panel.probing,
                ws.agent_panel.probe_error,
                ws.agent_panel.probes,
                ws.agent_panel.remote_unsupported,
                ws.agent_panel.remote_disconnected,
                ws.agent_panel.last_error,
            )
        });
        anyhow::bail!("{err}: {diag}");
    }

    assert!(
        !local_marker.exists(),
        "Remote repository must never fall back to local pi executable"
    );

    // Also verify old `stroll-remote` (without agent support) renders diagnostic card without local fallback.
    let old_helper = format!(
        r#"
import json, struct, sys

reader = sys.stdin.buffer
writer = sys.stdout.buffer

while len(header := reader.read(4)) == 4:
    length = struct.unpack(">I", header)[0]
    call = json.loads(reader.read(length))
    req = call["request"]
    if isinstance(req, dict) and "Hello" in req:
        ver = req["Hello"]
        if ver >= 58:
            reply = {{"Err": "SSH workspace protocol version mismatch"}}
        else:
            reply = {{"Ok": ver}}
    elif isinstance(req, dict) and "OpenWorkspace" in req:
        reply = {{"Ok": {{"root": {repo:?}, "common_dir": {common:?}, "name": "remote-repo", "branch": "main", "children": {{}}, "identity": "id", "remote_resource_read": False, "remote_resource_chunks": False}}}}
    elif req == "Worktrees":
        reply = {{"Ok": [{{"root": {repo:?}, "reference": "main", "main": True, "available": True, "locked": False, "branch": "main", "head": None, "missing": False}}]}}
    else:
        reply = {{"Err": f"Unsupported {{req}}"}}
    out = json.dumps({{"id": call["id"], "result": reply}}).encode()
    writer.write(struct.pack(">I", len(out)) + out)
    writer.flush()
"#,
        repo = repo.to_string_lossy(),
        common = repo.join(".git").to_string_lossy(),
    );
    let old_helper_path = fixture.path().join("old_helper.py");
    fs::write(&old_helper_path, &old_helper)?;
    let mut old_helper_cmd = Command::new("python3");
    old_helper_cmd.arg("-u").arg(&old_helper_path);
    let old_ssh = crate::remote::SshSession::connect_test_helper(target.clone(), old_helper_cmd)?;
    assert!(!old_ssh.supports_agent());
    let old_repo = crate::repository::Repository::open_ssh(old_ssh, repo.clone())?;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.reconnect_repository(old_repo, window, cx);
        });
    });
    wait(
        visual,
        "old stroll-remote diagnostic card shown",
        |visual| {
            visual.debug_bounds("agent-diagnostic-card").is_some()
                && visual.update(|_, cx| {
                    let ws = workspace.read(cx);
                    ws.agent_panel.remote_unsupported && ws.agent_panel.active_handle.is_none()
                })
        },
    )?;
    assert!(
        !local_marker.exists(),
        "Old stroll-remote must never fall back to local pi executable"
    );

    Ok(())
}

#[test]
fn agent_panel_narrow_window_clamps_rail_preserving_editor_comfort() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let log_path = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &log_path, &root)?;
    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
        mock_pi.to_string_lossy()
    );

    let (app, workspace, handle) = setup_workspace(&root, &config_toml, Some("src/lib.rs"))?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    // Narrow viewport (900px with 240px tree -> 660px content -> clamps rail to 280px)
    visual.simulate_resize(size(px(900.), px(620.)));
    visual.update(|window, cx| window.dispatch_action(Box::new(ToggleAgentPanel), cx));

    wait(visual, "narrow rail clamped to 280px", |visual| {
        visual
            .debug_bounds("right-inspector-rail")
            .is_some_and(|b| (f32::from(b.size.width) - 280.0).abs() < 2.0)
    })?;

    // Wide viewport (1400px -> default 360px)
    visual.simulate_resize(size(px(1400.), px(720.)));
    wait(visual, "default 360px width restored", |visual| {
        visual
            .debug_bounds("right-inspector-rail")
            .is_some_and(|b| (f32::from(b.size.width) - 360.0).abs() < 2.0)
    })?;

    // Expand toggle -> widens rail
    let expand = visual.debug_bounds("agent-expand-toggle").unwrap();
    visual.simulate_click(expand.center(), Modifiers::none());
    wait(visual, "expanded width applied", |visual| {
        visual
            .debug_bounds("right-inspector-rail")
            .is_some_and(|b| f32::from(b.size.width) > 500.0)
    })?;

    // Double-click rail divider -> resets width to 360px
    let divider = visual
        .debug_bounds("agent-rail-width-divider-anchor")
        .unwrap();
    simulate_double_click(visual, divider.center());
    wait(visual, "width reset to 360px", |visual| {
        visual
            .debug_bounds("right-inspector-rail")
            .is_some_and(|b| (f32::from(b.size.width) - 360.0).abs() < 2.0)
            && visual.update(|_, cx| workspace.read(cx).session.agent_expanded.is_none())
    })?;

    Ok(())
}

#[test]
fn agent_panel_at_completion_enter_accepts_and_next_enter_sends() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    fs::write(root.join("src/lib.rs"), "pub fn answer() -> i32 { 42 }\n")?;
    init_git_repo(&root)?;

    let log_path = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &log_path, &root)?;
    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
        mock_pi.to_string_lossy()
    );

    let (app, workspace, handle) = setup_workspace(&root, &config_toml, Some("src/lib.rs"))?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    visual.update(|window, cx| window.dispatch_action(Box::new(ToggleAgentPanel), cx));
    wait(visual, "agent ready", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).agent_panel.active_handle.is_some()
                && matches!(
                    workspace.read(cx).agent_panel.run_state,
                    AgentRunState::Idle
                )
        })
    })?;

    // Type `@lib` -> completion popup opens
    visual.simulate_input("check @lib");
    wait(visual, "at completion popup open", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_some()
    })?;

    // Press Enter -> inserts `@src/lib.rs ` WITHOUT sending
    visual.simulate_keystrokes("enter");
    wait(visual, "at completion accepted", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_none()
            && visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.composer_input.read(cx).value().as_str() == "check @src/lib.rs "
                    && ws.agent_panel.transcript.is_empty()
            })
    })?;

    // Type suffix and press Enter once -> sends immediately
    visual.simulate_input("now");
    frame(visual);
    visual.simulate_keystrokes("enter");
    wait(
        visual,
        "prompt sent on first enter after completion",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                !ws.agent_panel.is_streaming_or_active() && ws.agent_panel.transcript.len() == 2
            })
        },
    )?;

    Ok(())
}

#[test]
fn agent_panel_attach_selection_focuses_composer_and_scroll_sticks_to_bottom() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(
        root.join("src/lib.rs"),
        "pub fn one() -> i32 { 1 }\npub fn two() -> i32 { 2 }\n",
    )?;
    init_git_repo(&root)?;

    let log_path = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &log_path, &root)?;
    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
        mock_pi.to_string_lossy()
    );

    let (app, workspace, handle) = setup_workspace(&root, &config_toml, Some("src/lib.rs"))?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    visual.update(|window, cx| window.dispatch_action(Box::new(ToggleAgentPanel), cx));
    wait(visual, "agent ready", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).agent_panel.active_handle.is_some()
                && matches!(
                    workspace.read(cx).agent_panel.run_state,
                    AgentRunState::Idle
                )
        })
    })?;

    // Focus left editor and select text -> `+ Selection` button appears
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let editor = this.active_file().unwrap().editor.clone();
            editor.update(cx, |ed, cx| {
                ed.focus(window, cx);
                ed.select_all(window, cx);
            });
        });
    });
    wait(visual, "attach-selection button rendered", |visual| {
        visual.debug_bounds("agent-attach-selection").is_some()
    })?;

    // Click `+ Selection` -> chip appears AND composer becomes focused
    let attach_btn = visual.debug_bounds("agent-attach-selection").unwrap();
    visual.simulate_click(attach_btn.center(), Modifiers::none());
    wait(
        visual,
        "selection chip staged and composer focused",
        |visual| {
            visual.debug_bounds("agent-att-chip:0").is_some()
                && visual.update(|window, cx| {
                    workspace
                        .read(cx)
                        .agent_panel
                        .composer_input
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window)
                })
        },
    )?;

    // Send multiple turns so transcript overflows and verify auto-scroll sticks to bottom
    for turn in 1..=6 {
        visual.simulate_input(&format!("turn {turn}"));
        frame(visual);
        visual.simulate_keystrokes("enter");
        wait(visual, "turn settled", |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                !ws.agent_panel.is_streaming_or_active()
                    && ws.agent_panel.transcript.len() >= turn * 2
            })
        })?;
    }

    frame(visual);
    visual.update(|_, cx| {
        let scroll = &workspace.read(cx).agent_panel.transcript_scroll;
        let max_y = scroll.max_offset().y;
        let offset_y = scroll.offset().y;
        assert!(
            max_y > px(0.),
            "expected overflowing transcript, max_y={max_y:?}"
        );
        assert!(
            (offset_y + max_y).abs() <= px(2.),
            "expected transcript scrolled to bottom: offset_y={offset_y:?}, max_y={max_y:?}"
        );
    });

    Ok(())
}

#[test]
#[ignore = "requires local pi CLI and live LLM provider"]
fn real_pi_workspace_agent_panel_e2e() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("stroll-ui-e2e");
    fs::create_dir_all(&root)?;
    let readme = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("README.md"))
        .unwrap_or_else(|_| "# Stroll\n\nStroll is a desktop code and repository reader.\n".into());
    fs::write(root.join("README.md"), readme)?;
    init_git_repo(&root)?;

    struct CleanupSessionDir(Option<PathBuf>);
    impl Drop for CleanupSessionDir {
        fn drop(&mut self) {
            if let Some(path) = self.0.take() {
                let _ = fs::remove_dir_all(path);
            }
        }
    }
    let encoded_dir = crate::agent::discovery::pi_sessions_root(None)
        .map(|base| base.join(crate::agent::discovery::encode_pi_cwd(&root)));
    let _cleanup = CleanupSessionDir(encoded_dir);

    let config_toml = "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n";
    let (app, workspace, handle) = setup_workspace(&root, config_toml, Some("README.md"))?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let toggle_key = if cfg!(target_os = "macos") {
        "cmd-shift-a"
    } else {
        "ctrl-shift-a"
    };
    visual.simulate_keystrokes(toggle_key);

    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        frame(visual);
        let ready = visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.active_handle.is_some()
                && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                && !ws.agent_panel.models.is_empty()
                && !ws.agent_panel.thinking_levels.is_empty()
        });
        if ready {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "Timed out waiting for real pi Ready in Workspace"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value(
                    "Read README.md and reply with one short sentence stating what Stroll is.",
                    window,
                    cx,
                );
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");

    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        frame(visual);
        let settled = visual.update(|_, cx| {
            let ws = workspace.read(cx);
            if let Some(err) = &ws.agent_panel.last_error {
                panic!("Workspace agent panel error with real pi: {err}");
            }
            let has_completed_tool = ws.agent_panel.transcript.iter().any(|item| {
                matches!(
                    item,
                    TranscriptItem::Assistant { blocks, .. }
                    if blocks.iter().any(|b| matches!(
                        b,
                        AssistantBlock::ToolCall { status: ToolCallStatus::Completed, .. }
                    ))
                )
            });
            let has_text = ws.agent_panel.transcript.iter().any(|item| {
                matches!(
                    item,
                    TranscriptItem::Assistant { blocks, streaming: false, .. }
                    if blocks.iter().any(|b| matches!(
                        b,
                        AssistantBlock::Text { text } if !text.trim().is_empty()
                    ))
                )
            });
            !ws.agent_panel.is_streaming_or_active() && has_completed_tool && has_text
        });
        if settled && visual.debug_bounds("agent-tool-path:README.md").is_some() {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "Timed out waiting for real pi turn to settle in AgentThreadView"
        );
        std::thread::sleep(Duration::from_millis(25));
    }

    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        eprintln!(
            "Workspace AgentPanelState settled: models={}, thinking_levels={:?}, transcript_len={}, sessions_discovered={}",
            ws.agent_panel.models.len(),
            ws.agent_panel.thinking_levels,
            ws.agent_panel.transcript.len(),
            ws.agent_panel.sessions.len(),
        );
        assert!(
            !ws.agent_panel.sessions.is_empty(),
            "expected real pi session to be discovered in AgentPanelState.sessions"
        );
    });

    Ok(())
}

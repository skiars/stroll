use std::{
    cell::Cell,
    collections::HashMap,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use gpui::{
    AnyWindowHandle, AppContext as _, Entity, Focusable as _, Modifiers, MouseButton,
    MouseDownEvent, MouseUpEvent, Pixels, Point, ScrollDelta, ScrollEvent, TestAppContext,
    TestDispatcher, VisualTestContext, point, px, size,
};
use gpui_component::Root;

use super::ToggleAgentPanel;
use super::transcript_view::{MAX_INLINE_OUTPUT_BYTES, MAX_TEXT_VIEW_CACHE};
use crate::{
    agent::protocol::{
        AgentCommand, AgentEvent, AgentRunState, AssistantBlock, ToolCallStatus, TranscriptItem,
    },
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
    loaded_name = None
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
                if entry.get("type") == "session_info" and entry.get("name"):
                    loaded_name = entry.get("name")
                if entry.get("type") == "message" and isinstance(entry.get("message"), dict):
                    loaded.append(entry["message"])
    return loaded, loaded_name

fork_counter = 0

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
    elif ctype == "get_fork_messages":
        fork_msgs = []
        for idx, m in enumerate(messages):
            if m.get("role") == "user":
                fork_msgs.append({{"entryId": f"entry-u{{idx}}", "text": m.get("content", "")}})
        emit({{
            "type": "response",
            "command": "get_fork_messages",
            "id": req_id,
            "success": True,
            "data": {{"messages": fork_msgs}},
        }})
    elif ctype == "fork":
        entry_id = cmd.get("entryId", "")
        restored = ""
        if entry_id.startswith("entry-u"):
            try:
                cut = int(entry_id[len("entry-u"):])
                if 0 <= cut < len(messages):
                    restored = messages[cut].get("content", "")
                    messages = messages[:cut]
            except ValueError:
                pass
        fork_counter += 1
        session_id = f"{{session_id}}-fork-{{fork_counter}}"
        if session_path:
            fork_path = os.path.join(
                os.path.dirname(session_path),
                f"fork-{{fork_counter}}.jsonl",
            )
            with open(fork_path, "w", encoding="utf-8") as f:
                f.write(json.dumps({{"type": "session", "id": session_id, "cwd": DEFAULT_ROOT, "timestamp": "2026-01-01T00:00:00Z"}}) + "\n")
                for m in messages:
                    f.write(json.dumps({{"type": "message", "message": m}}) + "\n")
            session_path = fork_path
        emit({{
            "type": "response",
            "command": "fork",
            "id": req_id,
            "success": True,
            "data": {{"text": restored, "cancelled": False}},
        }})
    elif ctype == "set_session_name":
        session_name = cmd.get("name")
        emit({{"type": "response", "command": "set_session_name", "id": req_id, "success": True}})
        emit({{"type": "session_info_changed", "name": session_name}})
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

        if "code-block" in msg:
            asst_code = {{
                "role": "assistant",
                "content": [{{
                    "type": "text",
                    "text": "Here is an example:\n\n```rust\npub fn long_example_function_with_wide_signature(alpha: usize, beta: usize) -> usize {{\n    alpha + beta\n}}\n```",
                }}],
                "timestamp": turn_counter * 10 + 1,
            }}
            messages.append(asst_code)
            emit({{"type": "message_start", "message": asst_code}})
            emit({{"type": "message_end", "message": asst_code}})
            emit({{"type": "agent_end", "messages": [user_msg, asst_code]}})
            emit({{"type": "agent_settled", "aborted": False}})
            continue

        if "turn-steps" in msg:
            tool_id = f"tc-steps-{{turn_counter}}"
            asst_steps = {{
                "role": "assistant",
                "content": [
                    {{"type": "thinking", "thinking": "- **First line** of reasoning\nSecond detail line"}},
                    {{"type": "toolCall", "id": tool_id, "name": "read", "arguments": {{"path": os.path.join(DEFAULT_ROOT, "src/lib.rs"), "offset": 1}}}},
                    {{"type": "text", "text": "Final conclusion answer."}},
                ],
                "timestamp": turn_counter * 10 + 2,
            }}
            messages.append(asst_steps)
            emit({{"type": "message_start", "message": asst_steps}})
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
            emit({{"type": "message_end", "message": asst_steps}})
            emit({{"type": "agent_end", "messages": [user_msg, asst_steps]}})
            emit({{"type": "agent_settled", "aborted": False}})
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
        messages, loaded_name = load_session_messages(target)
        session_name = loaded_name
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

    let (app, workspace, handle) = setup_workspace(&root, &config_toml, None)?;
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

    let (app, workspace, handle) = setup_workspace(&root, &config_toml, None)?;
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

    let (app, workspace, handle) = setup_workspace(&root, &config_toml, None)?;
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

    // Open session picker and verify it floats without shifting empty-state body bounds
    let body_before = visual
        .debug_bounds("agent-empty-state")
        .expect("empty state bounds before picker");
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
    let body_during = visual
        .debug_bounds("agent-empty-state")
        .expect("empty state bounds while picker open");
    assert_eq!(
        body_before, body_during,
        "floating session picker must not steal vertical space from agent body"
    );

    // Keyboard down -> up -> enter switches to first session (linked worktree session)
    visual.simulate_keystrokes("down");
    wait(visual, "picker moved selection down", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.session_picker_selected == 1)
    })?;
    visual.simulate_keystrokes("up");
    wait(visual, "picker moved selection up", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.session_picker_selected == 0)
    })?;
    visual.simulate_keystrokes("enter");

    wait(visual, "transcript updated to switched session", |visual| {
        visual.update(|_, cx| {
            !workspace.read(cx).agent_panel.session_picker_open
                && workspace
                    .read(cx)
                    .agent_panel
                    .transcript
                    .iter()
                    .any(|item| matches!(item, TranscriptItem::User { text, .. } if text == "Switched to linked session"))
        })
    })?;

    // Re-open picker and verify Escape & outside click close it
    let trigger = visual.debug_bounds("agent-session-picker-trigger").unwrap();
    visual.simulate_click(trigger.center(), Modifiers::none());
    wait(visual, "session picker reopened", |visual| {
        visual.debug_bounds("agent-session-picker").is_some()
    })?;
    visual.simulate_keystrokes("escape");
    wait(visual, "session picker closed on escape", |visual| {
        visual.debug_bounds("agent-session-picker").is_none()
    })?;

    let trigger = visual.debug_bounds("agent-session-picker-trigger").unwrap();
    visual.simulate_click(trigger.center(), Modifiers::none());
    wait(
        visual,
        "session picker reopened for outside click",
        |visual| visual.debug_bounds("agent-session-picker").is_some(),
    )?;
    let panel = visual.debug_bounds("agent-panel").unwrap();
    visual.simulate_click(
        point(panel.center().x, panel.bottom() - px(8.)),
        Modifiers::none(),
    );
    wait(visual, "session picker closed on outside click", |visual| {
        visual.debug_bounds("agent-session-picker").is_none()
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
    fs::write(root.join("src/alpha.rs"), "pub fn alpha() {}\n")?;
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

    // Wait until background repo file indexing populates `src/alpha.rs`
    wait(visual, "repo files indexed for @ completion", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .repo_files_cache
                .iter()
                .any(|p| p == "src/alpha.rs")
        })
    })?;

    let empty_before = visual
        .debug_bounds("agent-empty-state")
        .expect("empty state bounds before @");

    // Type `@` -> multiple candidates appear and float above composer without shifting body
    visual.simulate_input("check @");
    wait(visual, "at completion popup open", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_some()
    })?;
    let empty_during = visual
        .debug_bounds("agent-empty-state")
        .expect("empty state bounds while @ open");
    assert_eq!(
        empty_before, empty_during,
        "@ completion popup must float without shifting agent body"
    );

    // Arrow Down / Up cycles selected index, Tab accepts highlighted file
    visual.simulate_keystrokes("down");
    wait(visual, "at completion moved down", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .completion
                .as_ref()
                .is_some_and(|s| s.selected_index == 1)
        })
    })?;
    visual.simulate_keystrokes("up");
    wait(visual, "at completion moved up", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .completion
                .as_ref()
                .is_some_and(|s| s.selected_index == 0)
        })
    })?;
    visual.simulate_keystrokes("tab");
    wait(visual, "at completion accepted via tab", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_none()
            && visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.composer_input.read(cx).value().as_str() == "check @src/lib.rs "
                    && ws.agent_panel.transcript.is_empty()
            })
    })?;

    // Type `@` then Escape -> dismisses popup without inserting or sending
    visual.simulate_input("@");
    wait(visual, "popup reopened for escape", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_some()
    })?;
    visual.simulate_keystrokes("escape");
    wait(visual, "popup dismissed on escape", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_none()
            && visual.update(|_, cx| workspace.read(cx).agent_panel.transcript.is_empty())
    })?;

    // Type `alp` and accept `@src/alpha.rs ` with Enter -> inserts without sending
    visual.simulate_input("alp");
    wait(visual, "second at completion open", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_some()
    })?;
    visual.simulate_keystrokes("enter");
    wait(
        visual,
        "second at completion accepted via enter",
        |visual| {
            visual.debug_bounds("agent-at-completion-popup").is_none()
                && visual.update(|_, cx| {
                    let ws = workspace.read(cx);
                    ws.agent_panel.composer_input.read(cx).value().as_str()
                        == "check @src/lib.rs @src/alpha.rs "
                        && ws.agent_panel.transcript.is_empty()
                })
        },
    )?;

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

    // Verify empty attachment strip is hidden, `+ File` sits on the bottom row with Send,
    // and status-agent is square/icon-only matching status-editor-wrap.
    frame(visual);
    assert!(
        visual.debug_bounds("agent-attachment-strip").is_none(),
        "empty attachment strip should be hidden"
    );
    let attach_bounds = visual.debug_bounds("agent-attach-file").unwrap();
    let send_bounds = visual.debug_bounds("agent-send-button").unwrap();
    assert!(
        (attach_bounds.center().y - send_bounds.center().y).abs() < px(4.),
        "attach-file ({attach_bounds:?}) should share the bottom row with send ({send_bounds:?})"
    );
    let status_agent = visual.debug_bounds("status-agent").unwrap();
    let status_wrap = visual.debug_bounds("status-editor-wrap").unwrap();
    assert!(
        (status_agent.size.width - status_agent.size.height).abs() <= px(1.)
            && (status_agent.size.height - status_wrap.size.height).abs() <= px(1.),
        "status-agent ({status_agent:?}) should be square icon-only matching status-editor-wrap ({status_wrap:?})"
    );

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

    // Send multiple turns (including a code-block turn) so transcript overflows and sticks to bottom
    for turn in 1..=6 {
        let prompt = if turn == 6 {
            format!("code-block turn {turn}")
        } else {
            format!("turn {turn}")
        };
        visual.simulate_input(&prompt);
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
    let (max_y, bottom_offset_y) = visual.update(|_, cx| {
        let tv = &workspace.read(cx).agent_panel.transcript_view;
        let list = tv.read(cx).list_state();
        let max_y = list.max_offset_for_scrollbar().y;
        let offset_y = list.scroll_px_offset_for_scrollbar().y;
        assert!(
            max_y > px(0.),
            "expected overflowing transcript, max_y={max_y:?}"
        );
        assert!(
            list.is_following_tail(),
            "expected transcript list to start in Tail follow mode"
        );
        assert!(
            (offset_y + max_y).abs() <= px(2.),
            "expected transcript scrolled to bottom: offset_y={offset_y:?}, max_y={max_y:?}"
        );
        (max_y, offset_y)
    });

    // Wheel scroll UP over the transcript (targeting the lower area where the code block sits)
    let transcript_bounds = visual
        .debug_bounds("agent-transcript")
        .expect("agent-transcript bounds");
    let scroll_point = point(
        transcript_bounds.center().x,
        transcript_bounds.bottom() - px(48.),
    );
    visual.simulate_mouse_move(scroll_point, None, Modifiers::none());
    frame(visual);
    for _ in 0..4 {
        visual.simulate_event(ScrollEvent {
            position: scroll_point,
            delta: ScrollDelta::Lines(point(0., 3.)),
            ..ScrollEvent::default()
        });
        frame(visual);
    }
    for _ in 0..16 {
        frame(visual);
    }

    let scrolled_up_y = visual.update(|_, cx| {
        let tv = &workspace.read(cx).agent_panel.transcript_view;
        let list = tv.read(cx).list_state();
        let offset_y = list.scroll_px_offset_for_scrollbar().y;
        assert!(
            !list.is_following_tail(),
            "upward wheel scroll must pause Tail follow mode"
        );
        assert!(
            offset_y > bottom_offset_y + px(20.),
            "expected upward scroll to move offset toward 0: before={bottom_offset_y:?}, after={offset_y:?}, max={max_y:?}"
        );
        offset_y
    });

    // Subsequent redraws must NOT snap back to bottom
    for _ in 0..3 {
        frame(visual);
    }
    visual.update(|_, cx| {
        let offset_y = workspace
            .read(cx)
            .agent_panel
            .transcript_view
            .read(cx)
            .list_state()
            .scroll_px_offset_for_scrollbar()
            .y;
        assert!(
            (offset_y - scrolled_up_y).abs() <= px(1.),
            "scroll offset must remain stable across redraws: expected={scrolled_up_y:?}, got={offset_y:?}"
        );
    });

    // Simulating a scrollbar drag to near top and receiving a stream update must NOT snap back
    visual.update(|_, cx| {
        let view = workspace.read(cx).agent_panel.transcript_view.clone();
        view.read(cx)
            .list_state()
            .set_offset_from_scrollbar(point(px(0.), px(-10.)));
        view.update(cx, |_, cx| cx.notify());
    });
    frame(visual);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::MessageUpdated {
                    id: "mock-asst-6".into(),
                    blocks: vec![AssistantBlock::Text {
                        text: "Updated code-block turn 6\n\nExtra streamed line.".into(),
                    }],
                    usage: None,
                },
                window,
                cx,
            );
        });
    });
    frame(visual);
    visual.update(|_, cx| {
        let tv = &workspace.read(cx).agent_panel.transcript_view;
        let list = tv.read(cx).list_state();
        let offset_y = list.scroll_px_offset_for_scrollbar().y;
        assert!(
            !list.is_following_tail(),
            "stream update while dragged near top must keep Tail follow paused"
        );
        assert!(
            (offset_y - px(-10.)).abs() <= px(1.),
            "scrollbar drag offset must be preserved: got={offset_y:?}"
        );
    });

    Ok(())
}

#[test]
fn agent_panel_super_long_session_virtualized_scroll_and_isolation() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("README.md"), "# Super Long Session\n")?;
    fs::write(root.join("src/lib.rs"), "pub fn demo() -> i32 { 7 }\n")?;
    init_git_repo(&root)?;

    let log_path = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &log_path, &root)?;
    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
        mock_pi.to_string_lossy()
    );

    let (app, workspace, handle) = setup_workspace(&root, &config_toml, None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let toggle_key = if cfg!(target_os = "macos") {
        "cmd-shift-a"
    } else {
        "ctrl-shift-a"
    };
    visual.simulate_keystrokes(toggle_key);
    wait(visual, "agent panel ready for long transcript", |visual| {
        visual.debug_bounds("agent-panel").is_some()
            && visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.active_handle.is_some()
                    && ws.agent_panel.snapshot.session_id.is_some()
                    && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                    && !ws.agent_panel.probing
                    && !ws.agent_panel.sessions_loading
            })
    })?;
    // Drain initial startup tasks before measuring Workspace notification isolation
    for _ in 0..10 {
        frame(visual);
    }

    // Build a 500-turn transcript (1,500+ flattened rows) including:
    // - @path chips in user turns
    // - a 12 KB multi-paragraph markdown reply split into prefix-stable chunks
    // - thinking blocks & collapsed tool calls
    // - a final bottom tool call with a 64 KB output payload
    let big_markdown = "Long markdown paragraph discussing virtualized transcript rendering and markdown block splitting across chunk boundaries.\n\n".repeat(110);
    assert!(big_markdown.len() > 12_000);
    let huge_output = "tool output line 0123456789abcdef\n".repeat(2_000);
    assert!(huge_output.len() > 64_000);

    let mut items = Vec::with_capacity(1000);
    for turn in 0..500 {
        let user_text = if turn % 10 == 0 {
            format!("Please inspect @src/lib.rs for turn {turn}")
        } else {
            format!("Turn {turn} prompt")
        };
        items.push(TranscriptItem::User {
            id: format!("u-{turn}"),
            text: user_text,
            timestamp_ms: Some(turn as u64),
        });

        let mut blocks = vec![
            AssistantBlock::Thinking {
                thinking: format!("Thought process for turn {turn}"),
                redacted: false,
            },
            AssistantBlock::ToolCall {
                id: if turn == 499 {
                    "call-big-tail".to_owned()
                } else {
                    format!("call-{turn}")
                },
                name: "bash".to_owned(),
                arguments: serde_json::json!({ "command": format!("cargo test --turn {turn}") }),
                arguments_raw: String::new(),
                status: ToolCallStatus::Completed,
                partial_output: None,
                output: Some(if turn == 499 {
                    huge_output.clone()
                } else {
                    format!("ok {turn}")
                }),
                is_error: false,
                duration_ms: Some(12),
                repo_paths: vec!["src/lib.rs".to_owned()],
            },
            AssistantBlock::Text {
                text: if turn % 25 == 0 {
                    big_markdown.clone()
                } else if turn == 499 {
                    "Final reply tail-line 0".to_owned()
                } else {
                    format!("Reply for turn {turn} with `inline_code`.")
                },
            },
        ];
        if turn == 499 {
            // Keep tool call visible right near the bottom above one short final paragraph
            blocks.swap(1, 2);
        }

        items.push(TranscriptItem::Assistant {
            id: format!("a-{turn}"),
            blocks,
            model: Some("test-model".to_owned()),
            provider: Some("test".to_owned()),
            usage: None,
            stop_reason: Some("stop".to_owned()),
            error_message: None,
            streaming: false,
            timestamp_ms: Some(turn as u64 + 1),
        });
    }

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(AgentEvent::TranscriptReplaced(items), window, cx);
        });
    });
    for _ in 0..4 {
        frame(visual);
    }

    let (row_count, _initial_bottom_offset_y, transcript_view) = visual.update(|_, cx| {
        let ws = workspace.read(cx);
        let tv = ws.agent_panel.transcript_view.clone();
        let tv_read = tv.read(cx);
        let rows = tv_read.row_count();
        let rendered = tv_read.last_frame_rendered_rows.get();
        let cached_tv = tv_read.cached_text_view_count();
        assert!(
            rows >= 1500,
            "expected >= 1500 flattened transcript rows for 500 turns, got {rows}"
        );
        assert!(
            rendered <= 32,
            "expected virtualized row rendering (<= 32 visible rows), got {rendered}"
        );
        assert!(
            cached_tv <= MAX_TEXT_VIEW_CACHE,
            "TextView cache exceeded LRU cap: {cached_tv} > {MAX_TEXT_VIEW_CACHE}"
        );
        let max_y = tv_read.list_state().max_offset_for_scrollbar().y;
        assert!(
            max_y > px(10_000.),
            "expected height hints across 2080 rows to give large scroll extent, got {max_y:?}"
        );
        assert!(
            tv_read.list_state().is_following_tail(),
            "expected list to follow tail after TranscriptReplaced"
        );
        (
            rows,
            tv_read.list_state().scroll_px_offset_for_scrollbar().y,
            tv,
        )
    });

    let workspace_notify_count = Rc::new(Cell::new(0usize));
    let _workspace_obs = visual.update(|_, cx| {
        let count = workspace_notify_count.clone();
        cx.observe(&workspace, move |_, _| {
            count.set(count.get() + 1);
        })
    });

    // Click visible tail tool call with 64 KB output to expand, check bounded display & zero Workspace notifications
    let tool_card_bounds = visual
        .debug_bounds("agent-tool-card:call-big-tail")
        .expect("tail tool call card should be visible");
    let ws_before_expand = workspace_notify_count.get();
    visual.simulate_click(
        point(
            tool_card_bounds.center().x,
            tool_card_bounds.top() + px(14.),
        ),
        Modifiers::none(),
    );
    frame(visual);
    visual.update(|_, cx| {
        assert_eq!(
            workspace_notify_count.get(),
            ws_before_expand,
            "toggling tool call must NOT notify Workspace"
        );
        let tv = transcript_view.read(cx);
        assert!(tv.is_tool_expanded("call-big-tail"));
        let entry = tv
            .expanded_tool_cache_entry("call-big-tail")
            .expect("expanded tool details should be lazily populated on expand");
        let output_len = entry.output.as_ref().map_or(0, |s| s.len());
        assert!(
            output_len > 0 && output_len <= MAX_INLINE_OUTPUT_BYTES + 256,
            "expanded tool output must be truncated safely: len={output_len}"
        );
    });

    // Collapse it again after scrolling its header into the viewport
    let transcript_viewport = visual
        .debug_bounds("agent-transcript")
        .expect("agent-transcript bounds");
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        let tv = ws.agent_panel.transcript_view.clone();
        let row_idx = tv
            .read(cx)
            .row_index_of_tool("call-big-tail")
            .expect("call-big-tail row exists");
        tv.read(cx).list_state().scroll_to(gpui::ListOffset {
            item_ix: row_idx,
            offset_in_item: px(0.),
        });
        tv.update(cx, |_, cx| cx.notify());
    });
    frame(visual);
    let ws_before_collapse = workspace_notify_count.get();
    let tool_card_bounds = visual
        .debug_bounds("agent-tool-card:call-big-tail")
        .expect("expanded tool card should be visible");
    assert!(
        tool_card_bounds.top() >= transcript_viewport.top(),
        "expected tool header inside transcript viewport: card={tool_card_bounds:?}, viewport={transcript_viewport:?}"
    );
    visual.simulate_click(
        point(
            tool_card_bounds.center().x,
            tool_card_bounds.top() + px(14.),
        ),
        Modifiers::none(),
    );
    frame(visual);
    visual.update(|_, cx| {
        assert_eq!(
            workspace_notify_count.get(),
            ws_before_collapse,
            "collapsing tool call must NOT notify Workspace"
        );
        let tv = transcript_view.read(cx);
        assert!(!tv.is_tool_expanded("call-big-tail"));
        assert!(tv.expanded_tool_cache_entry("call-big-tail").is_none());
    });

    // Return to tail before testing upward wheel scroll
    visual.update(|_, cx| {
        transcript_view.update(cx, |v, cx| v.scroll_to_bottom(cx));
    });
    frame(visual);
    let bottom_offset_y = visual.update(|_, cx| {
        transcript_view
            .read(cx)
            .list_state()
            .scroll_px_offset_for_scrollbar()
            .y
    });
    assert!(
        bottom_offset_y < px(-10_000.),
        "expected tail scroll offset to reflect full transcript height, got {bottom_offset_y:?}"
    );

    // Scroll UP 20 wheel events over transcript: zero Workspace notifications + bounded virtualized rows
    let transcript_bounds = visual
        .debug_bounds("agent-transcript")
        .expect("agent-transcript bounds");
    let scroll_point = transcript_bounds.center();
    visual.simulate_mouse_move(scroll_point, None, Modifiers::none());
    frame(visual);

    let ws_before_scroll = workspace_notify_count.get();
    for _ in 0..20 {
        visual.simulate_event(ScrollEvent {
            position: scroll_point,
            delta: ScrollDelta::Lines(point(0., 3.)),
            ..ScrollEvent::default()
        });
        frame(visual);
    }
    for _ in 0..16 {
        frame(visual);
    }

    let scrolled_up_y = visual.update(|_, cx| {
        assert_eq!(
            workspace_notify_count.get(),
            ws_before_scroll,
            "scrolling agent transcript must NOT notify Workspace (row_count={row_count})"
        );
        let tv = transcript_view.read(cx);
        let list = tv.list_state();
        let offset_y = list.scroll_px_offset_for_scrollbar().y;
        assert!(
            !list.is_following_tail(),
            "scrolling up must pause Tail following"
        );
        assert!(
            offset_y > bottom_offset_y + px(80.),
            "expected significant upward scroll: before={bottom_offset_y:?}, after={offset_y:?}"
        );
        let rendered = tv.last_frame_rendered_rows.get();
        assert!(
            rendered <= 32,
            "virtualized scroll rendered too many rows: {rendered}"
        );
        assert!(
            tv.cached_text_view_count() <= MAX_TEXT_VIEW_CACHE,
            "LRU cache exceeded cap during scroll: {}",
            tv.cached_text_view_count()
        );
        offset_y
    });

    // Stream tail update while scrolled up: zero Workspace notifications & scroll position preserved
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::MessageUpdated {
                    id: "a-499".to_owned(),
                    blocks: vec![
                        AssistantBlock::Thinking {
                            thinking: "Thought process for turn 499".to_owned(),
                            redacted: false,
                        },
                        AssistantBlock::Text {
                            text: "Final reply tail-line 0\n\nStreamed tail-line 1".to_owned(),
                        },
                        AssistantBlock::ToolCall {
                            id: "call-big-tail".to_owned(),
                            name: "bash".to_owned(),
                            arguments: serde_json::json!({ "command": "cargo test --turn 499" }),
                            arguments_raw: String::new(),
                            status: ToolCallStatus::Completed,
                            partial_output: None,
                            output: Some(huge_output.clone()),
                            is_error: false,
                            duration_ms: Some(12),
                            repo_paths: vec!["src/lib.rs".to_owned()],
                        },
                    ],
                    usage: None,
                },
                window,
                cx,
            );
        });
    });
    frame(visual);
    visual.update(|_, cx| {
        assert_eq!(
            workspace_notify_count.get(),
            ws_before_scroll,
            "streaming MessageUpdated must NOT notify Workspace"
        );
        let list = transcript_view.read(cx).list_state();
        assert!(!list.is_following_tail());
        let offset_y = list.scroll_px_offset_for_scrollbar().y;
        assert!(
            (offset_y - scrolled_up_y).abs() <= px(1.),
            "scrolled-up offset must hold during streaming: expected={scrolled_up_y:?}, got={offset_y:?}"
        );
    });

    // Return to bottom and verify tail following resumes on next stream delta
    visual.update(|_, cx| {
        transcript_view.update(cx, |v, cx| v.scroll_to_bottom(cx));
    });
    frame(visual);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::MessageUpdated {
                    id: "a-499".to_owned(),
                    blocks: vec![
                        AssistantBlock::Thinking {
                            thinking: "Thought process for turn 499".to_owned(),
                            redacted: false,
                        },
                        AssistantBlock::Text {
                            text: "Final reply tail-line 0\n\nStreamed tail-line 1\n\nTail-line 2"
                                .to_owned(),
                        },
                        AssistantBlock::ToolCall {
                            id: "call-big-tail".to_owned(),
                            name: "bash".to_owned(),
                            arguments: serde_json::json!({ "command": "cargo test --turn 499" }),
                            arguments_raw: String::new(),
                            status: ToolCallStatus::Completed,
                            partial_output: None,
                            output: Some(huge_output.clone()),
                            is_error: false,
                            duration_ms: Some(12),
                            repo_paths: vec!["src/lib.rs".to_owned()],
                        },
                    ],
                    usage: None,
                },
                window,
                cx,
            );
        });
    });
    frame(visual);
    visual.update(|_, cx| {
        let tv = &workspace.read(cx).agent_panel.transcript_view;
        let list = tv.read(cx).list_state();
        assert!(
            list.is_following_tail(),
            "expected Tail following to remain active at bottom"
        );
    });

    // Move pointer out of transcript and let scrollbar fade/idle animations finish before
    // verifying that typing in composer does NOT re-render the cached AgentTranscriptView.
    let composer_bounds = visual
        .debug_bounds("agent-composer")
        .expect("agent-composer bounds");
    visual.simulate_mouse_move(composer_bounds.center(), None, Modifiers::none());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.focus_agent_composer(window, cx));
    });
    let fade_deadline = Instant::now() + Duration::from_secs(3);
    let mut stable_frames = 0usize;
    let mut prev_renders = visual.update(|_, cx| transcript_view.read(cx).render_count.get());
    while stable_frames < 2 && Instant::now() < fade_deadline {
        std::thread::sleep(Duration::from_millis(50));
        frame(visual);
        let cur = visual.update(|_, cx| transcript_view.read(cx).render_count.get());
        if cur == prev_renders {
            stable_frames += 1;
        } else {
            stable_frames = 0;
            prev_renders = cur;
        }
    }
    assert!(
        stable_frames >= 2,
        "AgentTranscriptView did not reach idle cached state before composer test"
    );

    // Empty -> non-empty composer flips send button state; once active, further typing
    // in composer must NOT re-render the cached AgentTranscriptView.
    visual.simulate_input("hello");
    frame(visual);
    frame(visual);
    let tv_renders_before_typing =
        visual.update(|_, cx| transcript_view.read(cx).render_count.get());
    let bounds_before_typing = visual.debug_bounds("agent-transcript");
    visual.simulate_input(" world");
    frame(visual);
    frame(visual);
    let bounds_after_typing = visual.debug_bounds("agent-transcript");
    visual.update(|_, cx| {
        let tv_renders_after = transcript_view.read(cx).render_count.get();
        assert_eq!(
            tv_renders_after, tv_renders_before_typing,
            "typing in composer must NOT re-render cached AgentTranscriptView (bounds {bounds_before_typing:?} -> {bounds_after_typing:?})"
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
        if settled {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "Timed out waiting for real pi turn to settle in AgentThreadView"
        );
        std::thread::sleep(Duration::from_millis(25));
    }

    if visual.debug_bounds("agent-tool-path:README.md").is_none()
        && let Some(summary_bounds) = visual.debug_bounds("agent-turn-steps:msg-1")
    {
        visual.simulate_click(summary_bounds.center(), Modifiers::none());
        frame(visual);
    }
    assert!(
        visual.debug_bounds("agent-tool-path:README.md").is_some(),
        "expected README.md tool path after expanding settled turn steps"
    );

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

#[test]
fn agent_panel_auto_collapses_settled_turn_steps_and_expands_on_click() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("src/lib.rs"), "pub fn answer() -> i32 { 42 }\n")?;
    init_git_repo(&root)?;

    let log_path = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &log_path, &root)?;
    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
        mock_pi.to_string_lossy()
    );

    let (app, workspace, handle) = setup_workspace(&root, &config_toml, None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    visual.update(|window, cx| window.dispatch_action(Box::new(ToggleAgentPanel), cx));
    wait(visual, "agent panel idle", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).agent_panel.active_handle.is_some()
                && matches!(
                    workspace.read(cx).agent_panel.run_state,
                    AgentRunState::Idle
                )
        })
    })?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("run turn-steps", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");

    wait(visual, "turn-steps settled and collapsed", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            !ws.agent_panel.is_streaming_or_active() && ws.agent_panel.transcript.len() == 2
        }) && visual.debug_bounds("agent-turn-steps:msg-1").is_some()
    })?;

    // Intermediate steps are collapsed; conclusion copy button is visible.
    assert!(
        visual.debug_bounds("agent-tool-path:src/lib.rs").is_none(),
        "tool call should be auto-collapsed after turn settles"
    );
    assert!(
        visual.debug_bounds("agent-asst-copy:1").is_some(),
        "assistant conclusion copy button should be visible"
    );

    // Click the summary row to expand intermediate steps.
    let summary_bounds = visual
        .debug_bounds("agent-turn-steps:msg-1")
        .expect("turn steps summary row");
    visual.simulate_click(summary_bounds.center(), Modifiers::none());
    frame(visual);

    assert!(
        visual.debug_bounds("agent-tool-path:src/lib.rs").is_some(),
        "tool call should be visible after expanding summary"
    );
    assert!(
        visual.debug_bounds("agent-thinking:1:0").is_some(),
        "thinking block should be visible after expanding summary"
    );

    Ok(())
}

#[test]
fn agent_panel_fork_edit_resend_undo_and_send_failure_preserves_draft() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("src/lib.rs"), "pub fn answer() -> i32 { 42 }\n")?;
    init_git_repo(&root)?;

    let log_path = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &log_path, &root)?;
    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
        mock_pi.to_string_lossy()
    );

    let (app, workspace, handle) = setup_workspace(&root, &config_toml, None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    visual.update(|window, cx| window.dispatch_action(Box::new(ToggleAgentPanel), cx));
    wait(visual, "agent panel idle", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).agent_panel.active_handle.is_some()
                && matches!(
                    workspace.read(cx).agent_panel.run_state,
                    AgentRunState::Idle
                )
        })
    })?;

    // Clear session_name to verify derived_session_title falls back to first user prompt.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.snapshot.session_name = None;
            this.agent_panel
                .attachments
                .push(super::ContextAttachment::File {
                    path: "src/lib.rs".into(),
                });
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("turn-steps explain answer", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");

    wait(visual, "fork and edit action buttons available", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            !ws.agent_panel.is_streaming_or_active() && !ws.agent_panel.fork_messages.is_empty()
        }) && visual.debug_bounds("agent-user-fork:0").is_some()
            && visual.debug_bounds("agent-user-edit:0").is_some()
    })?;
    assert!(
        visual.debug_bounds("agent-undo-button").is_none(),
        "composer undo button should be removed"
    );

    let msg_bounds = visual
        .debug_bounds("agent-user-msg:0")
        .expect("user message bubble");
    let edit_bounds = visual
        .debug_bounds("agent-user-edit:0")
        .expect("user edit button");
    let fork_bounds = visual
        .debug_bounds("agent-user-fork:0")
        .expect("user fork button");
    assert!(
        edit_bounds.top() >= msg_bounds.bottom(),
        "edit button should sit below user bubble: msg={msg_bounds:?}, edit={edit_bounds:?}"
    );
    assert!(
        fork_bounds.top() >= msg_bounds.bottom(),
        "fork button should sit below user bubble: msg={msg_bounds:?}, fork={fork_bounds:?}"
    );

    visual.update(|_, cx| {
        assert_eq!(
            workspace.read(cx).derived_session_title(),
            "turn-steps explain answer"
        );
    });

    // Click user fork button (no confirmation modal) -> restores attachment chip + prompt text.
    visual.simulate_click(fork_bounds.center(), Modifiers::none());

    wait(visual, "fork restores composer and clears turn", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.transcript.is_empty()
                && ws.agent_panel.composer_input.read(cx).value().as_str()
                    == "turn-steps explain answer"
                && ws.agent_panel.attachments
                    == vec![super::ContextAttachment::File {
                        path: "src/lib.rs".into(),
                    }]
        })
    })?;

    // Simulate driver shutdown so send fails; draft and attachments must be preserved.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            if let Some(handle) = &this.agent_panel.active_handle {
                _ = handle
                    .driver
                    .send(crate::agent::protocol::AgentCommand::Shutdown);
            }
            std::thread::sleep(Duration::from_millis(60));
            this.send_agent_prompt(crate::agent::protocol::DeliveryMode::Normal, window, cx);
        });
    });
    frame(visual);
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert!(ws.agent_panel.last_error.is_some());
        assert_eq!(
            ws.agent_panel.composer_input.read(cx).value().as_str(),
            "turn-steps explain answer"
        );
        assert_eq!(
            ws.agent_panel.attachments,
            vec![super::ContextAttachment::File {
                path: "src/lib.rs".into(),
            }]
        );
    });

    Ok(())
}

#[test]
fn agent_panel_streaming_smooth_wheel_scroll_and_scroll_to_bottom_button() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    init_git_repo(&root)?;

    let log_path = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &log_path, &root)?;
    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
        mock_pi.to_string_lossy()
    );

    let (app, workspace, handle) = setup_workspace(&root, &config_toml, None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    visual.update(|_, cx| cx.set_smooth_scrolling(true));
    visual.update(|window, cx| window.dispatch_action(Box::new(ToggleAgentPanel), cx));
    wait(visual, "agent panel idle", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).agent_panel.active_handle.is_some()
                && matches!(
                    workspace.read(cx).agent_panel.run_state,
                    AgentRunState::Idle
                )
        })
    })?;

    let mut items = Vec::new();
    for i in 0..20 {
        items.push(TranscriptItem::User {
            id: format!("u-{i}"),
            text: format!("Question {i}"),
            timestamp_ms: Some(i as u64),
        });
        items.push(TranscriptItem::Assistant {
            id: format!("a-{i}"),
            blocks: vec![AssistantBlock::Text {
                text: format!("Answer paragraph {i}\n\nMore explanation for turn {i}."),
            }],
            model: None,
            provider: None,
            usage: None,
            stop_reason: None,
            error_message: None,
            streaming: i == 19,
            timestamp_ms: Some(i as u64 + 1),
        });
    }
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(AgentEvent::TranscriptReplaced(items), window, cx);
            this.apply_agent_event(
                AgentEvent::RunStateChanged(AgentRunState::Streaming),
                window,
                cx,
            );
        });
    });
    frame(visual);

    let bottom_y = visual.update(|_, cx| {
        let list = workspace
            .read(cx)
            .agent_panel
            .transcript_view
            .read(cx)
            .list_state();
        assert!(list.is_following_tail());
        list.scroll_px_offset_for_scrollbar().y
    });
    assert!(visual.debug_bounds("agent-scroll-to-bottom").is_none());

    let transcript_bounds = visual
        .debug_bounds("agent-transcript")
        .expect("agent-transcript bounds");
    let scroll_point = transcript_bounds.center();
    visual.simulate_mouse_move(scroll_point, None, Modifiers::none());
    frame(visual);

    // Wheel up with smooth scrolling enabled, then immediately fire a streaming MessageUpdated
    // before smooth-scroll animation frames settle.
    visual.simulate_event(ScrollEvent {
        position: scroll_point,
        delta: ScrollDelta::Lines(point(0., 4.)),
        ..ScrollEvent::default()
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::MessageUpdated {
                    id: "a-19".into(),
                    blocks: vec![AssistantBlock::Text {
                        text: "Answer paragraph 19\n\nMore explanation.\n\nStreamed delta line!"
                            .into(),
                    }],
                    usage: None,
                },
                window,
                cx,
            );
        });
    });
    for _ in 0..20 {
        frame(visual);
    }

    visual.update(|_, cx| {
        let list = workspace
            .read(cx)
            .agent_panel
            .transcript_view
            .read(cx)
            .list_state();
        assert!(
            !list.is_following_tail(),
            "smooth wheel up during streaming must break tail follow"
        );
        let current_y = list.scroll_px_offset_for_scrollbar().y;
        assert!(
            current_y > bottom_y + px(30.),
            "expected scroll offset to move up during streaming: bottom={bottom_y:?}, current={current_y:?}"
        );
    });

    let btn_bounds = visual
        .debug_bounds("agent-scroll-to-bottom")
        .expect("scroll-to-bottom floating button should appear when scrolled up");
    visual.simulate_click(btn_bounds.center(), Modifiers::none());
    frame(visual);

    visual.update(|_, cx| {
        let list = workspace
            .read(cx)
            .agent_panel
            .transcript_view
            .read(cx)
            .list_state();
        assert!(list.is_following_tail());
    });
    assert!(visual.debug_bounds("agent-scroll-to-bottom").is_none());

    Ok(())
}

#[test]
fn agent_panel_status_banners_usage_pill_and_inline_rename() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    init_git_repo(&root)?;

    let log_path = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &log_path, &root)?;
    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
        mock_pi.to_string_lossy()
    );

    let (app, workspace, handle) = setup_workspace(&root, &config_toml, None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    visual.update(|window, cx| window.dispatch_action(Box::new(ToggleAgentPanel), cx));
    wait(visual, "agent panel idle", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).agent_panel.active_handle.is_some()
                && matches!(
                    workspace.read(cx).agent_panel.run_state,
                    AgentRunState::Idle
                )
        })
    })?;

    // Usage ring appears when usage is reported and opens details popover on hover.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::UsageUpdated(crate::agent::protocol::AgentUsage {
                    input: 1200,
                    output: 300,
                    cache_read: 400,
                    cache_write: 100,
                    total_tokens: 2000,
                    cost_total: 0.012,
                    context_tokens: Some(45_000),
                    context_window: Some(200_000),
                    context_percent: Some(22.5),
                }),
                window,
                cx,
            );
        });
    });
    frame(visual);
    let usage_ring = visual
        .debug_bounds("agent-usage-pill")
        .expect("usage ring rendered");
    let hover_delay =
        visual.update(|_, cx| gpui_component::tooltip::TooltipDefaults::global(cx).show_delay());
    visual.simulate_mouse_move(usage_ring.center(), None, Modifiers::default());
    visual
        .executor()
        .advance_clock(hover_delay + Duration::from_millis(50));
    wait(visual, "context usage popover visible on hover", |visual| {
        visual.debug_bounds("agent-usage-popover").is_some()
    })?;

    // Retrying banner + abort retry button.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::AutoRetryStarted {
                    attempt: 1,
                    max_attempts: 3,
                    delay_ms: 500,
                    error_message: "rate limited".into(),
                },
                window,
                cx,
            );
        });
    });
    frame(visual);
    assert!(visual.debug_bounds("agent-status-banner").is_some());
    let abort_retry_bounds = visual
        .debug_bounds("agent-abort-retry")
        .expect("abort retry button");
    visual.simulate_click(abort_retry_bounds.center(), Modifiers::none());
    frame(visual);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(AgentEvent::RunStateChanged(AgentRunState::Idle), window, cx);
        });
    });
    frame(visual);

    // Inline session rename via session actions dropdown menu.
    let actions_btn = visual
        .debug_bounds("agent-session-actions")
        .expect("session actions button");
    visual.simulate_click(actions_btn.center(), Modifiers::none());
    wait(visual, "session actions menu open", |visual| {
        visual.debug_bounds("popup-menu-surface").is_some()
    })?;
    visual.simulate_keystrokes("down enter");
    wait(visual, "session rename input open", |visual| {
        visual.debug_bounds("agent-session-rename-input").is_some()
    })?;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel
                .session_rename_input
                .update(cx, |input, cx| {
                    input.set_value("Renamed via Header", window, cx);
                });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");

    wait(visual, "session renamed", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .snapshot
                .session_name
                .as_deref()
                == Some("Renamed via Header")
        })
    })?;

    Ok(())
}

#[test]
fn agent_panel_only_edit_cancel_and_submit_replaces_session() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    init_git_repo(&root)?;

    let sessions_dir = fixture.path().join("pi_sessions");
    let encoded_dir = sessions_dir.join(crate::agent::discovery::encode_pi_cwd(&root));
    fs::create_dir_all(&encoded_dir)?;
    let orig_session = encoded_dir.join("2026-01-01T00-00-00_orig-edit.jsonl");
    fs::write(
        &orig_session,
        concat!(
            "{\"type\":\"session\",\"id\":\"orig-edit\",\"cwd\":\"/tmp\",\"timestamp\":\"2026-01-01T00:00:00Z\"}\n",
            "{\"type\":\"session_info\",\"name\":\"Original Task\",\"timestamp\":\"2026-01-01T00:00:01Z\"}\n",
            "{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"First prompt\",\"timestamp\":10}}\n",
            "{\"type\":\"message\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"First reply\"}],\"timestamp\":11}}\n",
            "{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"Second prompt\",\"timestamp\":12}}\n",
            "{\"type\":\"message\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"Second reply\"}],\"timestamp\":13}}\n",
        ),
    )?;

    let log_path = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &log_path, &root)?;
    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
        mock_pi.to_string_lossy()
    );

    let (app, workspace, handle) = setup_workspace(&root, &config_toml, None)?;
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
    wait(visual, "agent panel idle", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).agent_panel.active_handle.is_some()
                && matches!(
                    workspace.read(cx).agent_panel.run_state,
                    AgentRunState::Idle
                )
        })
    })?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.switch_agent_session(orig_session.clone(), window, cx);
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("unsent draft", window, cx);
            });
        });
    });
    wait(visual, "switched to original session", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.snapshot.session_file.as_deref() == Some(orig_session.as_path())
                && ws.agent_panel.fork_messages.len() == 2
        }) && visual.debug_bounds("agent-user-edit:0").is_some()
    })?;

    // Click Edit on first user message -> enters pending edit mode, forks to temp file, keeps original.
    let edit_btn = visual
        .debug_bounds("agent-user-edit:0")
        .expect("user edit button");
    visual.simulate_click(edit_btn.center(), Modifiers::none());
    wait(visual, "edit mode banner shown", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.pending_edit.is_some()
                && ws.agent_panel.composer_input.read(cx).value().as_str() == "First prompt"
                && ws
                    .agent_panel
                    .snapshot
                    .session_file
                    .as_deref()
                    .is_some_and(|p| p != orig_session.as_path())
        }) && visual.debug_bounds("agent-edit-mode-banner").is_some()
            && visual.debug_bounds("agent-edit-cancel-button").is_some()
    })?;
    let temp_fork_1 = visual.update(|_, cx| {
        workspace
            .read(cx)
            .agent_panel
            .snapshot
            .session_file
            .clone()
            .unwrap()
    });
    assert!(orig_session.is_file(), "original must remain before submit");
    assert!(temp_fork_1.is_file());

    // Cancel edit -> switches back to original session, restores draft, deletes temp fork file.
    let cancel_btn = visual
        .debug_bounds("agent-edit-cancel-button")
        .expect("cancel edit button");
    visual.simulate_click(cancel_btn.center(), Modifiers::none());
    wait(visual, "edit cancelled and original restored", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.pending_edit.is_none()
                && ws.agent_panel.snapshot.session_file.as_deref() == Some(orig_session.as_path())
                && ws.agent_panel.composer_input.read(cx).value().as_str() == "unsent draft"
                && ws.agent_panel.transcript.len() == 4
        }) && visual.debug_bounds("agent-edit-mode-banner").is_none()
            && !temp_fork_1.exists()
    })?;
    assert!(orig_session.is_file());

    // Enter edit mode again, modify text, and submit -> original session file is deleted and name inherited.
    let edit_btn = visual
        .debug_bounds("agent-user-edit:0")
        .expect("user edit button");
    visual.simulate_click(edit_btn.center(), Modifiers::none());
    wait(visual, "re-entered edit mode", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.pending_edit.is_some()
                && ws
                    .agent_panel
                    .snapshot
                    .session_file
                    .as_deref()
                    .is_some_and(|p| p != orig_session.as_path())
        })
    })?;
    let new_edited_session = visual.update(|_, cx| {
        workspace
            .read(cx)
            .agent_panel
            .snapshot
            .session_file
            .clone()
            .unwrap()
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("Edited first prompt", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");

    wait(
        visual,
        "edited prompt committed and original deleted",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.pending_edit.is_none()
                    && !ws.agent_panel.is_streaming_or_active()
                    && ws.agent_panel.snapshot.session_name.as_deref() == Some("Original Task")
            }) && !orig_session.exists()
                && visual.debug_bounds("agent-edit-mode-banner").is_none()
        },
    )?;
    assert!(new_edited_session.is_file());

    Ok(())
}

#[test]
fn agent_panel_narrow_width_prevents_header_and_composer_squeezing() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    init_git_repo(&root)?;

    let log_path = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &log_path, &root)?;
    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
        mock_pi.to_string_lossy()
    );

    let (app, workspace, handle) = setup_workspace(&root, &config_toml, None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let viewport = window.viewport_size().width;
            let tree = this.visible_file_tree_width(viewport);
            this.set_agent_rail_width(super::MIN_AGENT_WIDTH, viewport, tree);
            cx.notify();
        });
        window.dispatch_action(Box::new(ToggleAgentPanel), cx);
    });
    wait(visual, "narrow agent panel idle", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).agent_panel.active_handle.is_some()
                && matches!(
                    workspace.read(cx).agent_panel.run_state,
                    AgentRunState::Idle
                )
        })
    })?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.snapshot.session_name =
                Some("Extremely Long Session Title That Should Truncate Gracefully".into());
            this.agent_panel.snapshot.model = Some(crate::agent::protocol::AgentModelInfo {
                provider: "anthropic".into(),
                id: "claude-sonnet-4-5-20260101".into(),
                name: Some("Claude Sonnet 4.5 Extended Preview".into()),
                reasoning: Some(true),
                context_window: Some(200_000),
            });
            this.agent_panel.snapshot.thinking_level = Some("medium".into());
            this.apply_agent_event(
                AgentEvent::UsageUpdated(crate::agent::protocol::AgentUsage {
                    input: 10_000,
                    output: 2_500,
                    cache_read: 0,
                    cache_write: 0,
                    total_tokens: 12_500,
                    cost_total: 0.05,
                    context_tokens: Some(64_000),
                    context_window: Some(200_000),
                    context_percent: Some(32.0),
                }),
                window,
                cx,
            );
        });
    });
    frame(visual);

    let panel = visual
        .debug_bounds("agent-panel")
        .expect("agent-panel bounds");
    let mut assert_non_overlapping = |selectors: &[&'static str], label: &str| {
        let mut prev_right: Option<Pixels> = None;
        for &selector in selectors {
            let b = visual
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{label}: missing {selector}"));
            assert!(
                b.left() >= panel.left() - px(1.) && b.right() <= panel.right() + px(1.),
                "{label}: {selector} out of panel bounds: {b:?} vs {panel:?}"
            );
            if let Some(pr) = prev_right {
                assert!(
                    b.left() >= pr - px(0.5),
                    "{label}: {selector} overlaps previous sibling: prev_right={pr:?}, left={:?}",
                    b.left()
                );
            }
            prev_right = Some(b.right());
        }
    };

    assert_non_overlapping(
        &[
            "agent-session-picker-trigger",
            "agent-session-actions",
            "agent-new-session",
            "agent-profile-badge",
            "agent-expand-toggle",
            "agent-close",
        ],
        "header",
    );
    assert_non_overlapping(
        &[
            "agent-attach-file",
            "agent-model-picker",
            "agent-thinking-picker",
            "agent-usage-pill",
            "agent-send-button",
        ],
        "composer",
    );

    for selector in [
        "agent-attach-file",
        "agent-model-picker",
        "agent-thinking-picker",
        "agent-usage-pill",
        "agent-send-button",
    ] {
        let bounds = visual.debug_bounds(selector).unwrap();
        assert!(
            (f32::from(bounds.size.height) - 22.0).abs() <= 0.5,
            "composer control {selector} height should be 22px, got {:?}",
            bounds.size.height
        );
    }

    // Rename session via session actions dropdown even at narrow panel width.
    let actions_btn = visual
        .debug_bounds("agent-session-actions")
        .expect("session actions button");
    visual.simulate_click(actions_btn.center(), Modifiers::none());
    wait(visual, "narrow session actions menu open", |visual| {
        visual.debug_bounds("popup-menu-surface").is_some()
    })?;
    visual.simulate_keystrokes("down enter");
    wait(visual, "narrow session rename input open", |visual| {
        visual.debug_bounds("agent-session-rename-input").is_some()
    })?;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel
                .session_rename_input
                .update(cx, |input, cx| {
                    input.set_value("Renamed Narrow", window, cx);
                });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");
    wait(visual, "narrow session renamed", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .snapshot
                .session_name
                .as_deref()
                == Some("Renamed Narrow")
        })
    })?;

    Ok(())
}

#[test]
fn agent_panel_markdown_floating_code_copy_and_ui_font_size() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    init_git_repo(&root)?;

    let log_path = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &log_path, &root)?;
    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
        mock_pi.to_string_lossy()
    );

    let (app, workspace, handle) = setup_workspace(&root, &config_toml, None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    visual.update(|window, cx| window.dispatch_action(Box::new(ToggleAgentPanel), cx));
    wait(visual, "agent panel idle", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).agent_panel.active_handle.is_some()
                && matches!(
                    workspace.read(cx).agent_panel.run_state,
                    AgentRunState::Idle
                )
        })
    })?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("code-block", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");

    wait(
        visual,
        "floating code block copy button rendered",
        |visual| {
            visual.debug_bounds("agent-code-copy").is_some()
                && visual.debug_bounds("agent-code-lang").is_some()
        },
    )?;

    // Changing ui_font_size within valid range updates theme.font_size used by agent messages without errors.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut next = this.config.current().clone();
            next.appearance.ui_font_size = 14.0;
            this.commit_settings(next, window, cx).unwrap();
        });
    });
    frame(visual);
    visual.update(|_, cx| {
        assert_eq!(gpui_component::ActiveTheme::theme(cx).font_size, px(14.));
    });
    assert!(visual.debug_bounds("agent-code-copy").is_some());
    assert!(visual.debug_bounds("agent-code-lang").is_some());

    Ok(())
}

#[test]
fn agent_panel_persists_state_across_reopen() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    init_git_repo(&root)?;

    let log_path = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &log_path, &root)?;
    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
        mock_pi.to_string_lossy()
    );

    let state_dir = fixture.path().join("state");
    let config_path = fixture.path().join("config.toml");
    fs::write(&config_path, &config_toml)?;

    {
        let config = ConfigFile::load(Some(config_path.clone()));
        let store = Arc::new(Store::new(state_dir.clone())?);
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(cfg!(target_os = "linux")),
        );
        app.update(gpui_component::init);

        let mut workspace = None;
        let (_, visual) = app.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Workspace::with_config(store.clone(), config, WorkspaceView::Editor, window, cx)
            });
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let workspace = workspace.unwrap();
        visual.simulate_resize(size(px(1200.), px(720.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_repository(
                    Location {
                        root: root.clone(),
                        file: None,
                    },
                    window,
                    cx,
                );
            });
        });
        frame(visual);

        visual.update(|window, cx| window.dispatch_action(Box::new(ToggleAgentPanel), cx));
        wait(visual, "agent panel open and idle", |visual| {
            visual.update(|_, cx| {
                workspace.read(cx).agent_panel.active_handle.is_some()
                    && matches!(
                        workspace.read(cx).agent_panel.run_state,
                        AgentRunState::Idle
                    )
            })
        })?;

        let saved_session = fixture.path().join("saved-session.jsonl");
        fs::write(
            &saved_session,
            "{\"type\":\"session_info\",\"name\":\"Persisted Session\"}\n{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"hello persisted\",\"timestamp\":1000}}\n",
        )?;

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.switch_agent_session(saved_session.clone(), window, cx);
                let viewport = window.viewport_size().width;
                let tree = this.visible_file_tree_width(viewport);
                this.set_agent_rail_width(412.0, viewport, tree);
                this.session.agent_lean_layout = Some(crate::session::RightInspectorLayout::Tabbed);
                this.session.agent_lean_active_tab =
                    Some(crate::session::RightInspectorTab::LeanInfoView);
                this.window_session.session_revision += 1;
                this.flush_session(cx).unwrap();

                let fresh_store = Store::new(state_dir.clone()).unwrap();
                let persisted = fresh_store
                    .session(this.repository.as_ref().unwrap())
                    .unwrap();
                assert_eq!(persisted.agent_open, Some(true));
                assert_eq!(persisted.agent_width, Some(412.0));
                assert_eq!(
                    persisted.agent_lean_layout,
                    Some(crate::session::RightInspectorLayout::Tabbed)
                );
                assert_eq!(
                    persisted.agent_lean_active_tab,
                    Some(crate::session::RightInspectorTab::LeanInfoView)
                );
                assert_eq!(persisted.agent_session_path, Some(saved_session.clone()));
            });
        });
    }

    // Reopen a fresh Workspace against the same Store and confirm Agent panel restores open + width + session.
    let saved_session = fixture.path().join("saved-session.jsonl");
    let config = ConfigFile::load(Some(config_path));
    let store = Arc::new(Store::new(state_dir)?);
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
    visual.simulate_resize(size(px(1200.), px(720.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_repository(
                Location {
                    root: root.clone(),
                    file: None,
                },
                window,
                cx,
            );
        });
    });
    wait(visual, "restored agent panel visible", |visual| {
        visual.debug_bounds("agent-panel").is_some()
            && visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel_open()
                    && ws.session.agent_width == Some(412.0)
                    && ws.session.agent_session_path == Some(saved_session.clone())
                    && ws.agent_panel.active_handle.is_some()
            })
    })?;

    Ok(())
}

#[test]
fn agent_panel_vim_shortcuts_and_focus_restoration() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("README.md"), "# Readme\n")?;
    fs::write(root.join("src/lib.rs"), "pub fn value() -> i32 { 1 }\n")?;
    init_git_repo(&root)?;

    let log_path = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &log_path, &root)?;
    let config_toml = format!(
        "[lsp]\nenabled = false\n[keyboard]\nvim_mode = true\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
        mock_pi.to_string_lossy()
    );

    let (app, workspace, handle) = setup_workspace(&root, &config_toml, Some("src/lib.rs"))?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    wait(visual, "active file focused in vim mode", |visual| {
        visual.update(|window, cx| {
            workspace
                .read(cx)
                .active_file()
                .is_some_and(|f| f.editor.read(cx).focus_handle(cx).is_focused(window))
        })
    })?;

    let toggle_key = if cfg!(target_os = "macos") {
        "cmd-shift-a"
    } else {
        "ctrl-shift-a"
    };

    // Ctrl+Shift+A opens Agent panel even with Vim mode active and focuses composer.
    visual.simulate_keystrokes(toggle_key);
    wait(
        visual,
        "agent panel opened via shortcut in vim mode",
        |visual| {
            visual.debug_bounds("agent-panel").is_some()
                && visual.update(|window, cx| workspace.read(cx).agent_panel_focused(window, cx))
        },
    )?;

    // Ctrl+H from Agent composer returns focus to editor.
    visual.simulate_keystrokes("ctrl-h");
    wait(visual, "ctrl-h returned focus to editor", |visual| {
        visual.update(|window, cx| {
            workspace
                .read(cx)
                .active_file()
                .is_some_and(|f| f.editor.read(cx).focus_handle(cx).is_focused(window))
        })
    })?;

    // Ctrl+L from editor moves focus into Agent composer.
    visual.simulate_keystrokes("ctrl-l");
    wait(visual, "ctrl-l moved focus to agent composer", |visual| {
        visual.update(|window, cx| workspace.read(cx).agent_panel_focused(window, cx))
    })?;

    // Switching to Docs view and pressing Ctrl+Shift+A brings back Editor while keeping Agent panel open.
    visual.simulate_keystrokes("ctrl-1");
    wait(visual, "switched to docs view", |visual| {
        visual.update(|_, cx| workspace.read(cx).view == WorkspaceView::Docs)
    })?;
    visual.simulate_keystrokes(toggle_key);
    wait(
        visual,
        "returned to editor keeping agent panel open",
        |visual| {
            visual.update(|window, cx| {
                let ws = workspace.read(cx);
                ws.view == WorkspaceView::Editor
                    && ws.agent_panel_open()
                    && ws.agent_panel_focused(window, cx)
            })
        },
    )?;

    // Pressing Ctrl+Shift+A again closes Agent panel and restores focus to editor.
    visual.simulate_keystrokes(toggle_key);
    wait(
        visual,
        "agent panel closed and focus restored to editor",
        |visual| {
            visual.debug_bounds("agent-panel").is_none()
                && visual.update(|window, cx| {
                    let ws = workspace.read(cx);
                    !ws.agent_panel_open()
                        && ws
                            .active_file()
                            .is_some_and(|f| f.editor.read(cx).focus_handle(cx).is_focused(window))
                })
        },
    )?;

    Ok(())
}

fn write_mock_acp_panel_script(dir: &Path, log_path: &Path, root: &Path) -> Result<PathBuf> {
    let script_path = dir.join("mock_acp_panel.py");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, sys

LOG_PATH = {log_path:?}
DEFAULT_ROOT = {root:?}

if "--version" in sys.argv:
    print("acp-panel-mock 1.0")
    sys.exit(0)

if "--session" in sys.argv or any(a.startswith("--session=") for a in sys.argv):
    print("ACP must not receive --session CLI arg", file=sys.stderr)
    sys.exit(3)

def log(entry):
    with open(LOG_PATH, "a", encoding="utf-8") as f:
        f.write(json.dumps(entry) + "\n")

def emit(obj):
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()

def make_config(model_val="claude-sonnet", think_val="low"):
    return [
        {{
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": model_val,
            "options": [
                {{"value": "claude-sonnet", "name": "Claude Sonnet"}},
                {{"value": "gpt-5", "name": "GPT-5"}},
            ],
        }},
        {{
            "id": "thought_level",
            "name": "Thinking",
            "category": "thought_level",
            "type": "select",
            "currentValue": think_val,
            "options": [
                {{"value": "low", "name": "low"}},
                {{"value": "high", "name": "high"}},
            ],
        }},
    ]

current_model = "claude-sonnet"
current_think = "low"
active_session = "acp-panel-1"
pending_prompt_id = None

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    log(msg)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {{}}

    if method == "initialize":
        emit({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "protocolVersion": 1,
                "agentCapabilities": {{
                    "loadSession": True,
                    "promptCapabilities": {{"image": True}},
                    "sessionCapabilities": {{"list": {{}}}},
                }},
            }},
        }})
    elif method == "session/new":
        emit({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "sessionId": active_session,
                "configOptions": make_config(current_model, current_think),
            }},
        }})
    elif method == "session/list":
        emit({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "sessions": [
                    {{
                        "sessionId": "acp-hist-1",
                        "cwd": DEFAULT_ROOT,
                        "title": "Previous ACP Chat",
                        "updatedAt": "2026-01-02T12:00:00Z",
                    }}
                ]
            }},
        }})
    elif method == "session/load":
        sid = params.get("sessionId", "acp-hist-1")
        active_session = sid
        emit({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "user_message_chunk",
                    "content": {{"type": "text", "text": "Loaded ACP prompt"}},
                }},
            }},
        }})
        emit({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "agent_message_chunk",
                    "content": {{"type": "text", "text": "Loaded ACP reply"}},
                }},
            }},
        }})
        emit({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "sessionId": sid,
                "configOptions": make_config(current_model, current_think),
            }},
        }})
    elif method == "session/set_config_option":
        if params.get("configId") == "model":
            current_model = params.get("value", current_model)
        elif params.get("configId") == "thought_level":
            current_think = params.get("value", current_think)
        emit({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{"configOptions": make_config(current_model, current_think)}},
        }})
    elif method == "session/prompt":
        sid = params.get("sessionId", active_session)
        target_file = os.path.join(DEFAULT_ROOT, "src", "lib.rs")
        pending_prompt_id = req_id
        emit({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "agent_thought_chunk",
                    "content": {{"type": "text", "text": "Checking ACP edit."}},
                }},
            }},
        }})
        emit({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "tool_call",
                    "toolCallId": "acp-tc-1",
                    "title": "Edit src/lib.rs",
                    "kind": "edit",
                    "status": "in_progress",
                    "locations": [{{"path": target_file, "line": 1}}],
                }},
            }},
        }})
        emit({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "acp-tc-1",
                    "status": "completed",
                    "content": [{{"type": "diff", "path": target_file, "oldText": "1", "newText": "2"}}],
                }},
            }},
        }})
        emit({{
            "jsonrpc": "2.0",
            "id": "acp-perm-1",
            "method": "session/request_permission",
            "params": {{
                "sessionId": sid,
                "toolCall": {{"toolCallId": "acp-tc-2", "title": "Apply ACP change", "kind": "edit"}},
                "options": [
                    {{"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"}},
                    {{"optionId": "reject_once", "name": "Reject", "kind": "reject_once"}},
                ],
            }},
        }})
    elif method is None and req_id == "acp-perm-1":
        if pending_prompt_id is not None:
            pid = pending_prompt_id
            pending_prompt_id = None
            emit({{
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {{
                    "sessionId": active_session,
                    "update": {{
                        "sessionUpdate": "agent_message_chunk",
                        "content": {{"type": "text", "text": "ACP edit complete."}},
                    }},
                }},
            }})
            emit({{"jsonrpc": "2.0", "id": pid, "result": {{"stopReason": "end_turn"}}}})
    elif method is not None and req_id is not None:
        emit({{"jsonrpc": "2.0", "id": req_id, "error": {{"code": -32601, "message": "Method not found"}}}})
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

#[test]
fn agent_panel_acp_profile_streaming_permission_model_and_session_switch() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    fs::write(root.join("src/lib.rs"), "pub fn value() -> i32 { 1 }\n")?;
    init_git_repo(&root)?;

    let pi_log = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &pi_log, &root)?;
    let acp_log = fixture.path().join("mock_acp_log.jsonl");
    let mock_acp = write_mock_acp_panel_script(fixture.path(), &acp_log, &root)?;

    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n[agent.profiles.acp]\nlabel = \"Antigravity\"\nprotocol = \"acp\"\ncommand = {:?}\nargs = [\"acp\"]\n",
        mock_pi.to_string_lossy(),
        mock_acp.to_string_lossy(),
    );

    let (app, workspace, handle) = setup_workspace(&root, &config_toml, None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    visual.update(|window, cx| window.dispatch_action(Box::new(ToggleAgentPanel), cx));
    wait(visual, "pi agent ready", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).agent_panel.active_handle.is_some()
                && matches!(
                    workspace.read(cx).agent_panel.run_state,
                    AgentRunState::Idle
                )
        })
    })?;

    // Switch profile to ACP
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.select_agent_profile("acp".into(), window, cx);
        });
    });

    wait(
        visual,
        "acp agent ready with models and sessions",
        |visual| {
            visual.debug_bounds("agent-model-picker").is_some()
                && visual.debug_bounds("agent-thinking-picker").is_some()
                && visual.update(|_, cx| {
                    let ws = workspace.read(cx);
                    matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                        && ws.agent_panel.snapshot.session_id.as_deref() == Some("acp-panel-1")
                        && ws.agent_panel.models.len() == 2
                        && ws.agent_panel.thinking_levels == ["low", "high"]
                        && ws.agent_panel.sessions.len() == 1
                        && ws.agent_panel.sessions[0].id == "acp-hist-1"
                })
        },
    )?;

    // Send prompt -> tool call + permission request -> click Allow once -> turn settles
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("edit with permission", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");

    wait(visual, "acp permission option rendered", |visual| {
        visual.debug_bounds("agent-interaction-option:0").is_some()
    })?;
    let allow_bounds = visual.debug_bounds("agent-interaction-option:0").unwrap();
    visual.simulate_click(allow_bounds.center(), Modifiers::none());

    wait(visual, "acp turn settled", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            !ws.agent_panel.is_streaming_or_active()
                && ws.agent_panel.pending_interaction.is_none()
                && ws.agent_panel.transcript.iter().any(|item| {
                    matches!(
                        item,
                        TranscriptItem::Assistant { blocks, streaming: false, .. }
                        if blocks.iter().any(|b| matches!(b, AssistantBlock::Thinking { .. }))
                            && blocks.iter().any(|b| matches!(b, AssistantBlock::ToolCall { status: ToolCallStatus::Completed, .. }))
                            && blocks.iter().any(|b| matches!(b, AssistantBlock::Text { text } if text == "ACP edit complete."))
                    )
                })
        })
    })?;
    if visual.debug_bounds("agent-tool-path:src/lib.rs").is_none()
        && let Some(summary_bounds) = visual.debug_bounds("agent-turn-steps:acp-msg-1")
    {
        visual.simulate_click(summary_bounds.center(), Modifiers::none());
        frame(visual);
    }
    assert!(
        visual.debug_bounds("agent-tool-path:src/lib.rs").is_some(),
        "expected src/lib.rs tool path after expanding settled turn steps"
    );

    // Switch model & thinking level
    visual.update(|_, cx| {
        let handle = workspace
            .read(cx)
            .agent_panel
            .active_handle
            .clone()
            .unwrap();
        handle
            .driver
            .send(AgentCommand::SetModel {
                provider: String::new(),
                model_id: "gpt-5".into(),
            })
            .unwrap();
        handle
            .driver
            .send(AgentCommand::SetThinkingLevel {
                level: "high".into(),
            })
            .unwrap();
    });
    wait(visual, "acp model and thinking updated", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel
                .snapshot
                .model
                .as_ref()
                .is_some_and(|m| m.id == "gpt-5")
                && ws.agent_panel.snapshot.thinking_level.as_deref() == Some("high")
        })
    })?;

    // Open session picker and switch to acp-hist-1 -> session/load replays history
    let trigger = visual
        .debug_bounds("agent-session-picker-trigger")
        .expect("session picker trigger rendered");
    visual.simulate_click(trigger.center(), Modifiers::none());
    wait(visual, "acp session row rendered", |visual| {
        visual
            .debug_bounds("agent-session-row:acp-hist-1")
            .is_some()
    })?;
    let row_bounds = visual.debug_bounds("agent-session-row:acp-hist-1").unwrap();
    visual.simulate_click(row_bounds.center(), Modifiers::none());

    wait(visual, "acp session switched and replayed", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            !ws.agent_panel.session_picker_open
                && ws.agent_panel.snapshot.session_id.as_deref() == Some("acp-hist-1")
                && ws
                    .agent_panel
                    .transcript
                    .iter()
                    .any(|item| matches!(item, TranscriptItem::User { text, .. } if text == "Loaded ACP prompt"))
                && ws.agent_panel.transcript.iter().any(|item| {
                    matches!(
                        item,
                        TranscriptItem::Assistant { blocks, .. }
                        if blocks.iter().any(|b| matches!(b, AssistantBlock::Text { text } if text == "Loaded ACP reply"))
                    )
                })
        })
    })?;

    Ok(())
}

fn write_mock_acp_full_script(dir: &Path, log_path: &Path, root: &Path) -> Result<PathBuf> {
    let script_path = dir.join("mock_acp_full.py");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, sys, time

LOG_PATH = {log_path:?}
STATE_PATH = LOG_PATH + ".state.json"
DEFAULT_ROOT = {root:?}

if "--version" in sys.argv:
    print("acp-full-mock 1.0")
    sys.exit(0)

if "--session" in sys.argv or any(a.startswith("--session=") for a in sys.argv):
    print("ACP must not receive --session CLI arg", file=sys.stderr)
    sys.exit(3)

def log(entry):
    with open(LOG_PATH, "a", encoding="utf-8") as f:
        f.write(json.dumps(entry) + "\n")

def emit(obj):
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()

def make_modes(mode_val="code"):
    return {{
        "currentModeId": mode_val,
        "availableModes": [
            {{"id": "code", "name": "Code"}},
            {{"id": "ask", "name": "Ask"}},
        ],
    }}

def make_config(model_val="claude-sonnet", think_val="low", approval_val="ask"):
    return [
        {{
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": model_val,
            "options": [
                {{"value": "claude-sonnet", "name": "Claude Sonnet"}},
                {{"value": "gpt-5", "name": "GPT-5"}},
            ],
        }},
        {{
            "id": "thought_level",
            "name": "Thinking",
            "category": "thought_level",
            "type": "select",
            "currentValue": think_val,
            "options": [
                {{"value": "low", "name": "low"}},
                {{"value": "high", "name": "high"}},
            ],
        }},
        {{
            "id": "approval_policy",
            "name": "Approval",
            "category": "other",
            "type": "select",
            "currentValue": approval_val,
            "options": [
                {{"value": "ask", "name": "Ask"}},
                {{"value": "auto", "name": "Auto"}},
            ],
        }},
    ]

def emit_commands(sid):
    cmds = [
        {{"name": "review", "description": "Review target file", "input": {{"hint": "<file>"}}}}
    ]
    for i in range(1, 10):
        cmds.append({{"name": f"cmd{{i}}", "description": f"Mock slash command {{i}}"}})
    emit({{
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {{
            "sessionId": sid,
            "update": {{
                "sessionUpdate": "available_commands_update",
                "availableCommands": cmds,
            }},
        }},
    }})

current_model = "claude-sonnet"
current_think = "low"
current_mode = "code"
current_approval = "ask"
active_session = "acp-panel-1"
default_turns = {{
    "acp-boot-1": [("Boot prompt", "Boot reply", "cursor-boot-1")],
    "acp-proj-1": [("Proj 1 prompt", "Proj 1 reply", "cursor-proj1-1")],
    "acp-proj-2": [("Proj 2 prompt", "Proj 2 reply", "cursor-proj2-1")],
    "acp-other-1": [("Other prompt", "Other reply", "cursor-other-1")],
    "acp-nocwd-1": [("Nocwd prompt", "Nocwd reply", "cursor-nocwd-1")],
}}

def load_state():
    if os.path.isfile(STATE_PATH):
        with open(STATE_PATH, "r", encoding="utf-8") as f:
            return json.load(f)
    return {{
        "new_seq": 0,
        "fork_seq": 0,
        "turn_seq": 0,
        "perm_seq": 0,
        "session_turns": default_turns,
    }}

def save_state():
    with open(STATE_PATH, "w", encoding="utf-8") as f:
        json.dump(state, f)

state = load_state()
session_turns = state["session_turns"]
pending_prompt = None

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {{}}
    log({{"method": method, "id": req_id, "params": params}})

    if method == "initialize":
        emit({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "protocolVersion": 1,
                "agentCapabilities": {{
                    "loadSession": True,
                    "sessionCapabilities": {{
                        "list": {{}},
                        "fork": {{}},
                        "title": {{}},
                    }},
                }},
            }},
        }})
    elif method == "session/new":
        state["new_seq"] += 1
        new_seq = state["new_seq"]
        active_session = "acp-panel-1" if new_seq == 1 else f"acp-new-{{new_seq}}"
        session_turns.setdefault(active_session, [])
        save_state()
        emit({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "sessionId": active_session,
                "modes": make_modes(current_mode),
                "configOptions": make_config(current_model, current_think, current_approval),
            }},
        }})
        emit_commands(active_session)
    elif method == "session/list":
        emit({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "sessions": [
                    {{
                        "sessionId": "acp-proj-1",
                        "cwd": DEFAULT_ROOT,
                        "title": "Project Session One",
                        "updatedAt": "2026-01-04T12:00:00Z",
                    }},
                    {{
                        "sessionId": "acp-proj-2",
                        "cwd": DEFAULT_ROOT,
                        "title": "Project Session Two",
                        "updatedAt": "2026-01-03T12:00:00Z",
                    }},
                    {{
                        "sessionId": "acp-other-1",
                        "cwd": "/tmp/other-repo",
                        "title": "Other Repo Chat",
                        "updatedAt": "2026-01-02T12:00:00Z",
                    }},
                    {{
                        "sessionId": "acp-nocwd-1",
                        "title": "Unscoped Chat",
                        "updatedAt": "2026-01-01T12:00:00Z",
                    }},
                ]
            }},
        }})
    elif method == "session/load":
        sid = params.get("sessionId", "acp-proj-1")
        if sid == "acp-proj-2":
            time.sleep(0.08)
        active_session = sid
        for u_text, a_text, cid in session_turns.get(sid, []):
            emit({{
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {{
                    "sessionId": sid,
                    "update": {{
                        "sessionUpdate": "user_message_chunk",
                        "content": {{"type": "text", "text": u_text}},
                    }},
                }},
            }})
            emit({{
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {{
                    "sessionId": sid,
                    "update": {{
                        "sessionUpdate": "agent_message_chunk",
                        "content": {{"type": "text", "text": a_text}},
                    }},
                }},
            }})
            emit({{
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {{
                    "sessionId": sid,
                    "update": {{
                        "sessionUpdate": "cursor_update",
                        "cursorId": cid,
                    }},
                }},
            }})
        emit({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "sessionId": sid,
                "modes": make_modes(current_mode),
                "configOptions": make_config(current_model, current_think, current_approval),
            }},
        }})
        emit_commands(sid)
    elif method == "session/fork":
        state["fork_seq"] += 1
        fork_seq = state["fork_seq"]
        src_sid = params.get("sessionId", active_session)
        new_sid = f"{{src_sid}}-fork-{{fork_seq}}"
        turns = list(session_turns.get(src_sid, []))
        cursor_id = params.get("cursorId")
        if cursor_id:
            kept = []
            for t in turns:
                kept.append(t)
                if t[2] == cursor_id:
                    break
            session_turns[new_sid] = kept
        else:
            session_turns[new_sid] = turns
        active_session = new_sid
        save_state()
        emit({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "sessionId": new_sid,
                "modes": make_modes(current_mode),
                "configOptions": make_config(current_model, current_think, current_approval),
            }},
        }})
        emit_commands(new_sid)
    elif method == "session/set_mode":
        current_mode = params.get("modeId", current_mode)
        emit({{"jsonrpc": "2.0", "id": req_id, "result": {{}}}})
        emit({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": active_session,
                "update": {{
                    "sessionUpdate": "current_mode_update",
                    "currentModeId": current_mode,
                }},
            }},
        }})
    elif method == "session/set_config_option":
        cid = params.get("configId")
        val = params.get("value")
        if cid == "model" and val:
            current_model = val
        elif cid == "thought_level" and val:
            current_think = val
        elif cid == "approval_policy" and val:
            current_approval = val
        emit({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{"configOptions": make_config(current_model, current_think, current_approval)}},
        }})
    elif method == "session/set_title":
        emit({{"jsonrpc": "2.0", "id": req_id, "result": {{}}}})
    elif method == "session/prompt":
        sid = params.get("sessionId", active_session)
        prompt_items = params.get("prompt") or []
        prompt_text = " ".join(p.get("text", "") for p in prompt_items if p.get("type") == "text")
        target_file = os.path.join(DEFAULT_ROOT, "src", "lib.rs")
        state["turn_seq"] += 1
        turn_seq = state["turn_seq"]
        cid = f"cursor-{{turn_seq}}"
        save_state()
        emit({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "plan",
                    "entries": [
                        {{"content": "Inspect repository state", "status": "completed"}},
                        {{"content": "Apply requested edit", "status": "in_progress"}},
                        {{"content": "Run targeted tests", "status": "pending"}},
                    ],
                }},
            }},
        }})
        if "with-permission" in prompt_text or "stream-slow" in prompt_text:
            state["perm_seq"] += 1
            perm_seq = state["perm_seq"]
            perm_id = f"acp-perm-{{perm_seq}}"
            save_state()
            pending_prompt = (req_id, sid, prompt_text, cid, perm_id)
            if "with-permission" in prompt_text:
                emit({{
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {{
                        "sessionId": sid,
                        "update": {{
                            "sessionUpdate": "agent_thought_chunk",
                            "content": {{"type": "text", "text": "Checking ACP edit."}},
                        }},
                    }},
                }})
                emit({{
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {{
                        "sessionId": sid,
                        "update": {{
                            "sessionUpdate": "tool_call",
                            "toolCallId": f"acp-tc-{{turn_seq}}",
                            "title": "Edit src/lib.rs",
                            "kind": "edit",
                            "status": "completed",
                            "locations": [{{"path": target_file, "line": 1}}],
                        }},
                    }},
                }})
            else:
                emit({{
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {{
                        "sessionId": sid,
                        "update": {{
                            "sessionUpdate": "agent_message_chunk",
                            "content": {{"type": "text", "text": "Streaming response..."}},
                        }},
                    }},
                }})
            emit({{
                "jsonrpc": "2.0",
                "id": perm_id,
                "method": "session/request_permission",
                "params": {{
                    "sessionId": sid,
                    "toolCall": {{
                        "toolCallId": f"acp-perm-tc-{{turn_seq}}",
                        "title": "Apply ACP change",
                        "kind": "edit",
                        "rawInput": {{"command": "cargo test --lib"}},
                        "locations": [{{"path": target_file, "line": 1}}],
                    }},
                    "options": [
                        {{"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"}},
                        {{"optionId": "reject_once", "name": "Reject", "kind": "reject_once"}},
                    ],
                }},
            }})
        else:
            reply_text = f"Reply to: {{prompt_text}}"
            session_turns.setdefault(sid, []).append((prompt_text, reply_text, cid))
            save_state()
            emit({{
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {{
                    "sessionId": sid,
                    "update": {{
                        "sessionUpdate": "agent_message_chunk",
                        "content": {{"type": "text", "text": reply_text}},
                    }},
                }},
            }})
            emit({{
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {{
                    "sessionId": sid,
                    "update": {{
                        "sessionUpdate": "cursor_update",
                        "cursorId": cid,
                    }},
                }},
            }})
            emit({{"jsonrpc": "2.0", "id": req_id, "result": {{"stopReason": "end_turn"}}}})
    elif method is None and pending_prompt is not None and req_id == pending_prompt[4]:
        pid, sid, prompt_text, cid, _ = pending_prompt
        pending_prompt = None
        reply_text = "ACP edit complete." if "with-permission" in prompt_text else "Slow stream done."
        session_turns.setdefault(sid, []).append((prompt_text, reply_text, cid))
        save_state()
        emit({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "agent_message_chunk",
                    "content": {{"type": "text", "text": reply_text}},
                }},
            }},
        }})
        emit({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "cursor_update",
                    "cursorId": cid,
                }},
            }},
        }})
        emit({{"jsonrpc": "2.0", "id": pid, "result": {{"stopReason": "end_turn"}}}})
    elif method is not None and req_id is not None:
        emit({{"jsonrpc": "2.0", "id": req_id, "error": {{"code": -32601, "message": "Method not found"}}}})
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

#[test]
fn agent_panel_acp_restart_persistence_and_project_session_filtering() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("src/lib.rs"), "pub fn ok() -> bool { true }\n")?;
    init_git_repo(&root)?;

    let pi_log = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &pi_log, &root)?;
    let acp_log = fixture.path().join("mock_acp_log.jsonl");
    let mock_acp = write_mock_acp_full_script(fixture.path(), &acp_log, &root)?;

    // Default profile is `pi`, but persisted session selects `acp`.
    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n[agent.profiles.acp]\nlabel = \"Antigravity\"\nprotocol = \"acp\"\ncommand = {:?}\nargs = [\"acp\"]\n",
        mock_pi.to_string_lossy(),
        mock_acp.to_string_lossy(),
    );
    let config_path = fixture.path().join("config.toml");
    fs::write(&config_path, &config_toml)?;
    let state_dir = fixture.path().join("state");

    {
        let repo = crate::repository::Repository::open(&root)?;
        let store = Store::new(state_dir.clone())?;
        store.save_session(
            &repo,
            &crate::session::WorktreeSession {
                agent_open: Some(true),
                agent_profile: Some("acp".into()),
                agent_session_path: Some(PathBuf::from("acp-boot-1")),
                ..Default::default()
            },
        )?;
    }

    let open_workspace =
        |session_root: &Path| -> Result<(TestAppContext, Entity<Workspace>, AnyWindowHandle)> {
            let config = ConfigFile::load(Some(config_path.clone()));
            let store = Arc::new(Store::new(state_dir.clone())?);
            let mut app = TestAppContext::build_with_text_system(
                TestDispatcher::new(0),
                None,
                crate::test_support::text_system(cfg!(target_os = "linux")),
            );
            app.update(gpui_component::init);
            let mut workspace = None;
            let (_, visual) = app.add_window_view(|window, cx| {
                let view = cx.new(|cx| {
                    Workspace::with_config(store, config, WorkspaceView::Editor, window, cx)
                });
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
                            root: session_root.to_path_buf(),
                            file: None,
                        },
                        window,
                        cx,
                    );
                });
            });
            Ok((app, workspace, handle))
        };

    // Boot #1: must automatically start ACP (NOT pi) and load sessions without manual profile switch.
    {
        let (app, workspace, handle) = open_workspace(&root)?;
        let mut visual = VisualTestContext::from_window(handle, &app);
        let visual = &mut visual;

        wait(visual, "acp booted and sessions loaded", |visual| {
            visual.debug_bounds("agent-panel").is_some()
                && visual.update(|_, cx| {
                    let ws = workspace.read(cx);
                    ws.active_agent_profile().id == "acp"
                        && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                        && ws.agent_panel.snapshot.session_id.as_deref() == Some("acp-boot-1")
                        && ws.agent_panel.sessions.len() == 4
                })
        })?;
        assert!(
            !pi_log.exists(),
            "pi must not start when session profile is acp"
        );

        // Open session picker -> by default `This project` is selected and only 2 current-repo sessions show.
        let trigger = visual
            .debug_bounds("agent-session-picker-trigger")
            .expect("session picker trigger");
        visual.simulate_click(trigger.center(), Modifiers::none());
        wait(visual, "project-filtered session picker open", |visual| {
            visual.debug_bounds("agent-session-picker").is_some()
                && visual.debug_bounds("agent-sessions-this-project").is_some()
                && visual.debug_bounds("agent-sessions-all-projects").is_some()
                && visual
                    .debug_bounds("agent-session-row:acp-proj-1")
                    .is_some()
                && visual
                    .debug_bounds("agent-session-row:acp-proj-2")
                    .is_some()
        })?;
        assert!(
            visual
                .debug_bounds("agent-session-row:acp-other-1")
                .is_none()
        );
        assert!(
            visual
                .debug_bounds("agent-session-row:acp-nocwd-1")
                .is_none()
        );
        assert!(
            visual
                .debug_bounds("agent-sessions-other-projects")
                .is_none()
        );

        // Toggle `All` -> other-project & unknown-cwd sessions appear under `Other projects`.
        let all_btn = visual
            .debug_bounds("agent-sessions-all-projects")
            .expect("all projects button");
        visual.simulate_click(all_btn.center(), Modifiers::none());
        wait(visual, "all-projects sessions shown", |visual| {
            visual
                .debug_bounds("agent-sessions-other-projects")
                .is_some()
                && visual
                    .debug_bounds("agent-session-row:acp-other-1")
                    .is_some()
                && visual
                    .debug_bounds("agent-session-row:acp-nocwd-1")
                    .is_some()
        })?;

        // Switch to `acp-proj-2` -> observe loading indicator, title backfill, and persisted session ID.
        let row2 = visual
            .debug_bounds("agent-session-row:acp-proj-2")
            .expect("acp-proj-2 row");
        visual.simulate_click(row2.center(), Modifiers::none());
        wait(visual, "session loading indicator visible", |visual| {
            visual.debug_bounds("agent-session-loading").is_some()
        })?;
        wait(
            visual,
            "acp-proj-2 loaded with backfilled title",
            |visual| {
                visual.debug_bounds("agent-session-loading").is_none()
                    && visual.update(|_, cx| {
                        let ws = workspace.read(cx);
                        ws.agent_panel.snapshot.session_id.as_deref() == Some("acp-proj-2")
                            && ws.derived_session_title() == "Project Session Two"
                            && ws.session.agent_session_path.as_deref()
                                == Some(Path::new("acp-proj-2"))
                    })
            },
        )?;

        visual.update(|_, cx| {
            workspace.update(cx, |this, cx| {
                this.flush_session(cx).unwrap();
            });
        });
    }

    // Boot #2: verify restart restores `acp-proj-2` via `session/load`.
    let acp_log_len_before_reboot = fs::read_to_string(&acp_log)?.lines().count();
    {
        let (app, workspace, handle) = open_workspace(&root)?;
        let mut visual = VisualTestContext::from_window(handle, &app);
        let visual = &mut visual;

        wait(visual, "rebooted workspace restored acp-proj-2", |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.active_agent_profile().id == "acp"
                    && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                    && ws.agent_panel.snapshot.session_id.as_deref() == Some("acp-proj-2")
                    && ws.session.agent_session_path.as_deref() == Some(Path::new("acp-proj-2"))
            })
        })?;
        let new_lines: Vec<&str> = fs::read_to_string(&acp_log)?
            .lines()
            .skip(acp_log_len_before_reboot)
            .map(str::to_owned)
            .collect::<Vec<_>>()
            .leak()
            .iter()
            .map(String::as_str)
            .collect();
        assert!(
            new_lines
                .iter()
                .any(|l| l.contains("\"session/load\"") && l.contains("\"acp-proj-2\"")),
            "expected reboot to send session/load for acp-proj-2, got: {new_lines:?}"
        );
    }

    Ok(())
}

#[test]
fn agent_panel_acp_completions_actions_modes_permission_plan_edit_and_queue() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    fs::write(root.join("src/lib.rs"), "pub fn value() -> i32 { 1 }\n")?;
    for i in 0..9 {
        fs::write(
            root.join(format!("src/file_{i}.rs")),
            format!("pub fn f{i}() -> usize {{ {i} }}\n"),
        )?;
        let skill_dir = root.join(format!(".agents/skills/skill-{i}"));
        fs::create_dir_all(&skill_dir)?;
        fs::write(
            skill_dir.join("SKILL.md"),
            format!("---\nname: skill-{i}\ndescription: Skill number {i}\n---\nDo {i}\n"),
        )?;
    }
    init_git_repo(&root)?;

    let pi_log = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &pi_log, &root)?;
    let acp_log = fixture.path().join("mock_acp_full_log.jsonl");
    let mock_acp = write_mock_acp_full_script(fixture.path(), &acp_log, &root)?;

    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n[agent.profiles.acp]\nlabel = \"Antigravity\"\nprotocol = \"acp\"\ncommand = {:?}\nargs = [\"acp\"]\n",
        mock_pi.to_string_lossy(),
        mock_acp.to_string_lossy(),
    );
    let config_path = fixture.path().join("config.toml");
    fs::write(&config_path, &config_toml)?;
    let config = ConfigFile::load(Some(config_path));
    let store = Arc::new(Store::new(fixture.path().join("state"))?);

    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(cfg!(target_os = "linux")),
    );
    let handle = app.update(|cx| {
        gpui_component::init(cx);
        crate::workspace::app_coordinator::AppCoordinator::init(store, config, cx);
        crate::workspace::app_coordinator::AppCoordinator::open_repository_window(
            Some(Location {
                root: root.clone(),
                file: None,
            }),
            None,
            false,
            false,
            cx,
        )
    })?;
    let workspace = handle.update(&mut app, |root, _, cx| {
        root.downcast::<Root>()
            .unwrap()
            .read(cx)
            .view()
            .clone()
            .downcast::<Workspace>()
            .unwrap()
    })?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;
    visual.simulate_resize(size(px(1100.), px(720.)));
    frame(visual);

    visual.update(|window, cx| window.dispatch_action(Box::new(ToggleAgentPanel), cx));
    wait(visual, "pi idle", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.active_handle.is_some()
                && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
        })
    })?;

    // Switch to ACP profile.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.select_agent_profile("acp".into(), window, cx);
        });
    });
    wait(
        visual,
        "acp ready with modes, config options, files, commands, and skills",
        |visual| {
            visual.debug_bounds("agent-mode-picker").is_some()
                && visual
                    .debug_bounds("agent-config-opt:approval_policy")
                    .is_some()
                && visual.update(|_, cx| {
                    let ws = workspace.read(cx);
                    matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                        && ws.agent_panel.snapshot.session_id.as_deref() == Some("acp-panel-1")
                        && ws.agent_panel.repo_files_cache.len() > 8
                        && ws.agent_panel.available_commands.len() > 8
                        && ws.agent_panel.local_skills.len() > 8
                })
        },
    )?;

    // 1. Verify @, /, $ completions with >8 candidates stay compact (<= 164px) and accept items.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.focus(window, cx);
            });
        });
    });
    visual.simulate_input("@");
    wait(visual, "@ completion popup open", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_some()
    })?;
    let at_popup = visual.debug_bounds("agent-at-completion-popup").unwrap();
    assert!(
        at_popup.size.height <= px(164.),
        "@ completion popup height must stay compact (<=164px), got {:?}",
        at_popup.size.height
    );
    visual.simulate_keystrokes("escape");
    wait(visual, "@ completion dismissed", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_none()
    })?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
        });
    });
    visual.simulate_input("/");
    wait(visual, "/ completion popup open", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_some()
    })?;
    let slash_popup = visual.debug_bounds("agent-at-completion-popup").unwrap();
    assert!(
        slash_popup.size.height <= px(164.),
        "/ completion popup height must stay compact (<=164px), got {:?}",
        slash_popup.size.height
    );
    visual.simulate_keystrokes("down tab");
    wait(visual, "/ command inserted", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_none()
            && visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .agent_panel
                    .composer_input
                    .read(cx)
                    .value()
                    .starts_with('/')
            })
    })?;

    visual.simulate_input("$skill");
    wait(visual, "$ skill completion popup open", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_some()
    })?;
    let skill_popup = visual.debug_bounds("agent-at-completion-popup").unwrap();
    assert!(
        skill_popup.size.height <= px(164.),
        "$ completion popup height must stay compact (<=164px), got {:?}",
        skill_popup.size.height
    );
    visual.simulate_keystrokes("down tab");
    wait(visual, "$ skill inserted", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_none()
            && visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .agent_panel
                    .composer_input
                    .read(cx)
                    .value()
                    .contains("$skill-")
            })
    })?;

    // 2. Verify native mode picker and extra configOptions picker.
    let mode_btn = visual.debug_bounds("agent-mode-picker").unwrap();
    visual.simulate_click(mode_btn.center(), Modifiers::none());
    wait(visual, "mode menu open", |visual| {
        visual.debug_bounds("popup-menu-surface").is_some()
    })?;
    visual.simulate_keystrokes("down down enter");
    wait(visual, "mode switched to ask", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).agent_panel.current_mode_id.as_deref() == Some("ask")
        })
    })?;

    let opt_btn = visual
        .debug_bounds("agent-config-opt:approval_policy")
        .unwrap();
    visual.simulate_click(opt_btn.center(), Modifiers::none());
    wait(visual, "approval_policy menu open", |visual| {
        visual.debug_bounds("popup-menu-surface").is_some()
    })?;
    visual.simulate_keystrokes("down down enter");
    wait(visual, "approval_policy updated to auto", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .config_options
                .iter()
                .any(|o| o.id == "approval_policy" && o.current_value == "auto")
        })
    })?;

    // 3. Send prompt -> plan strip + rich Permission card (detail + clickable location + buttons).
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("with-permission", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");

    wait(
        visual,
        "plan strip and rich permission card rendered",
        |visual| {
            visual.debug_bounds("agent-plan-strip").is_some()
                && visual.debug_bounds("agent-plan-entries").is_some()
                && visual.debug_bounds("agent-permission-detail").is_some()
                && visual.debug_bounds("agent-permission-loc:0").is_some()
                && visual.debug_bounds("agent-interaction-option:0").is_some()
                && visual.debug_bounds("agent-interaction-option:1").is_some()
        },
    )?;

    // Toggle plan strip collapsed and expanded again.
    let plan_toggle = visual.debug_bounds("agent-plan-toggle").unwrap();
    visual.simulate_click(plan_toggle.center(), Modifiers::none());
    wait(visual, "plan collapsed", |visual| {
        visual.debug_bounds("agent-plan-entries").is_none()
            && visual.update(|_, cx| workspace.read(cx).agent_panel.plan_collapsed)
    })?;
    let plan_toggle = visual.debug_bounds("agent-plan-toggle").unwrap();
    visual.simulate_click(plan_toggle.center(), Modifiers::none());
    wait(visual, "plan expanded", |visual| {
        visual.debug_bounds("agent-plan-entries").is_some()
            && visual.update(|_, cx| !workspace.read(cx).agent_panel.plan_collapsed)
    })?;

    // Click permission location chip -> opens src/lib.rs; then approve permission -> settles.
    let loc_chip = visual.debug_bounds("agent-permission-loc:0").unwrap();
    visual.simulate_click(loc_chip.center(), Modifiers::none());
    wait(visual, "permission location opened src/lib.rs", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .files
                .contains_key(Path::new("src/lib.rs"))
        })
    })?;
    let allow_btn = visual.debug_bounds("agent-interaction-option:0").unwrap();
    visual.simulate_click(allow_btn.center(), Modifiers::none());
    wait(visual, "acp permission turn settled", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            !ws.agent_panel.is_streaming_or_active()
                && ws.agent_panel.pending_interaction.is_none()
                && ws.agent_panel.transcript.len() == 2
        })
    })?;

    // 4. Session actions menu: Copy session ID, Copy deep link, Fork session, and handle_open_urls.
    let actions_btn = visual.debug_bounds("agent-session-actions").unwrap();
    visual.simulate_click(actions_btn.center(), Modifiers::none());
    wait(visual, "session actions open for copy id", |visual| {
        visual.debug_bounds("popup-menu-surface").is_some()
    })?;
    visual.simulate_keystrokes("down down down enter");
    frame(visual);
    let copied_id = visual
        .update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
        .unwrap_or_default();
    assert_eq!(copied_id, "acp-panel-1");

    let actions_btn = visual.debug_bounds("agent-session-actions").unwrap();
    visual.simulate_click(actions_btn.center(), Modifiers::none());
    wait(visual, "session actions open for copy deeplink", |visual| {
        visual.debug_bounds("popup-menu-surface").is_some()
    })?;
    visual.simulate_keystrokes("down down down down enter");
    frame(visual);
    let copied_deeplink = visual
        .update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
        .unwrap_or_default();
    assert!(
        copied_deeplink.starts_with("stroll://agent?")
            && copied_deeplink.contains("profile=acp")
            && copied_deeplink.contains("session=acp-panel-1"),
        "unexpected copied deeplink: {copied_deeplink}"
    );

    let actions_btn = visual.debug_bounds("agent-session-actions").unwrap();
    visual.simulate_click(actions_btn.center(), Modifiers::none());
    wait(visual, "session actions open for fork", |visual| {
        visual.debug_bounds("popup-menu-surface").is_some()
    })?;
    visual.simulate_keystrokes("down down enter");
    wait(visual, "session forked", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .snapshot
                .session_id
                .as_deref()
                == Some("acp-panel-1-fork-1")
        })
    })?;

    // Switch to pi profile, then open copied deeplink via AppCoordinator::handle_open_urls.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.select_agent_profile("pi".into(), window, cx);
        });
    });
    wait(visual, "switched to pi profile", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.active_agent_profile().id == "pi"
                && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
        })
    })?;
    app.update(|cx| {
        crate::workspace::app_coordinator::AppCoordinator::handle_open_urls(
            vec![copied_deeplink],
            cx,
        );
    });
    wait(
        visual,
        "deeplink restored acp profile and acp-panel-1",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.active_agent_profile().id == "acp"
                    && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                    && ws.agent_panel.snapshot.session_id.as_deref() == Some("acp-panel-1")
                    && ws.agent_panel.transcript.len() == 2
            })
        },
    )?;

    // Let copy confirmation toasts auto-dismiss before interacting with bottom-right composer controls.
    visual.executor().advance_clock(Duration::from_secs(6));
    frame(visual);

    // 5. ACP message-level Edit (cursorId for turn 1, session/new for turn 0) & Cancel restore.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("second turn", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");
    wait(visual, "second turn settled", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            !ws.agent_panel.is_streaming_or_active() && ws.agent_panel.transcript.len() == 4
        }) && visual.debug_bounds("agent-user-edit:2").is_some()
            && visual.debug_bounds("agent-user-edit:0").is_some()
    })?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("unsent draft", window, cx);
            });
        });
    });
    frame(visual);

    // Edit turn 1 -> forks via cursorId, then cancel restores acp-panel-1 & draft.
    let edit_turn_1 = visual.debug_bounds("agent-user-edit:2").unwrap();
    visual.simulate_click(edit_turn_1.center(), Modifiers::none());
    wait(visual, "turn 1 edit mode open via cursorId", |visual| {
        visual.debug_bounds("agent-edit-mode-banner").is_some()
            && visual.debug_bounds("agent-edit-cancel-button").is_some()
            && visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.composer_input.read(cx).value().as_str() == "second turn"
                    && ws.agent_panel.transcript.len() == 2
            })
    })?;
    let cancel_btn = visual.debug_bounds("agent-edit-cancel-button").unwrap();
    visual.simulate_click(cancel_btn.center(), Modifiers::none());
    wait(
        visual,
        "turn 1 edit cancelled and conversation restored",
        |visual| {
            visual.debug_bounds("agent-edit-mode-banner").is_none()
                && visual.update(|_, cx| {
                    let ws = workspace.read(cx);
                    ws.agent_panel.snapshot.session_id.as_deref() == Some("acp-panel-1")
                        && ws.agent_panel.transcript.len() == 4
                        && ws.agent_panel.composer_input.read(cx).value().as_str() == "unsent draft"
                })
        },
    )?;

    // Edit turn 0 -> forks via session/new, then cancel restores acp-panel-1.
    let edit_turn_0 = visual.debug_bounds("agent-user-edit:0").unwrap();
    visual.simulate_click(edit_turn_0.center(), Modifiers::none());
    wait(visual, "turn 0 edit mode open via session/new", |visual| {
        visual.debug_bounds("agent-edit-mode-banner").is_some()
            && visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.composer_input.read(cx).value().as_str() == "with-permission"
                    && ws.agent_panel.transcript.is_empty()
            })
    })?;
    let cancel_btn = visual.debug_bounds("agent-edit-cancel-button").unwrap();
    visual.simulate_click(cancel_btn.center(), Modifiers::none());
    wait(
        visual,
        "turn 0 edit cancelled and conversation restored",
        |visual| {
            visual.debug_bounds("agent-edit-mode-banner").is_none()
                && visual.update(|_, cx| {
                    let ws = workspace.read(cx);
                    ws.agent_panel.snapshot.session_id.as_deref() == Some("acp-panel-1")
                        && ws.agent_panel.transcript.len() == 4
                })
        },
    )?;

    // 6. Streaming prompt queues via agent-queue-button and auto-sends on settle.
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
    wait(
        visual,
        "stream-slow active with permission prompt",
        |visual| {
            visual.debug_bounds("agent-interaction-option:0").is_some()
                && visual.update(|_, cx| workspace.read(cx).agent_panel.is_streaming_or_active())
        },
    )?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("queued follow up", window, cx);
            });
        });
    });
    wait(visual, "agent-queue-button visible", |visual| {
        visual.debug_bounds("agent-queue-button").is_some()
    })?;
    let queue_btn = visual.debug_bounds("agent-queue-button").unwrap();
    visual.simulate_click(queue_btn.center(), Modifiers::none());
    wait(visual, "prompt queued locally", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.local_queued_prompts == ["queued follow up"]
                && ws.agent_panel.composer_input.read(cx).value().is_empty()
        })
    })?;

    // Approve pending permission -> stream-slow finishes -> queued prompt auto-sends & finishes.
    let allow_btn = visual.debug_bounds("agent-interaction-option:0").unwrap();
    visual.simulate_click(allow_btn.center(), Modifiers::none());
    wait(visual, "queued prompt auto-sent and settled", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            !ws.agent_panel.is_streaming_or_active()
                && ws.agent_panel.local_queued_prompts.is_empty()
                && ws.agent_panel.transcript.iter().any(|item| {
                    matches!(
                        item,
                        TranscriptItem::Assistant { blocks, .. }
                        if blocks.iter().any(|b| matches!(b, AssistantBlock::Text { text } if text == "Reply to: queued follow up"))
                    )
                })
        })
    })?;

    let log_text = fs::read_to_string(&acp_log)?;
    assert!(log_text.contains("\"session/set_mode\""));
    assert!(log_text.contains("\"session/set_config_option\""));
    assert!(log_text.contains("\"session/fork\""));
    assert!(log_text.contains("\"cursorId\""));

    Ok(())
}

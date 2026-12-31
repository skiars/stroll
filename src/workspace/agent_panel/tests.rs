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

use super::transcript_view::{MAX_INLINE_OUTPUT_BYTES, MAX_TEXT_VIEW_CACHE};
use super::{ManageAgentSessions, ToggleAgentPanel};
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

fn catalog_has_path(ws: &Workspace, target: &str, directory: bool) -> bool {
    ws.locator_catalog_snapshot().is_some_and(|catalog| {
        catalog.iter().any(|candidate| {
            candidate.directory == directory && candidate.path == Path::new(target)
        })
    })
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
import json, os, sys, threading, time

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

emit_lock = threading.Lock()

def emit(obj):
    with emit_lock:
        sys.stdout.write(json.dumps(obj) + "\n")
        sys.stdout.flush()

def load_session_messages(path):
    loaded = []
    loaded_name = None
    loaded_id = None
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
                if entry.get("type") == "session" and entry.get("id"):
                    loaded_id = entry.get("id")
                if entry.get("type") == "session_info" and entry.get("name"):
                    loaded_name = entry.get("name")
                if entry.get("type") == "message" and isinstance(entry.get("message"), dict):
                    loaded.append(entry["message"])
    return loaded, loaded_name, loaded_id

messages, loaded_name, loaded_id = load_session_messages(session_path)
session_id = loaded_id or "sess-mock-1"
session_name = loaded_name or "Mock Session"
model = {{"provider": "anthropic", "id": "claude-sonnet-4-5", "name": "Claude Sonnet 4.5"}}
thinking_level = "medium"
is_streaming = False
steering_queue = []
follow_up_queue = []
turn_counter = 0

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

        if "stream-bg-chunks" in msg:
            is_streaming = True
            asst_start = {{"role": "assistant", "content": [], "timestamp": turn_counter * 10 + 1}}
            emit({{"type": "message_start", "message": asst_start}})
            emit({{"type": "message_update", "assistantMessageEvent": {{"type": "text_start", "contentIndex": 0}}}})
            emit({{"type": "message_update", "assistantMessageEvent": {{"type": "text_delta", "contentIndex": 0, "delta": "Part1 "}}}})
            flag_dir = os.path.dirname(LOG_PATH)
            def _bg_worker(u_msg, t_num):
                global is_streaming
                bg_flag = os.path.join(flag_dir, "emit_bg.flag")
                live_flag = os.path.join(flag_dir, "emit_live.flag")
                while not os.path.exists(bg_flag):
                    time.sleep(0.01)
                emit({{"type": "message_update", "assistantMessageEvent": {{"type": "text_delta", "contentIndex": 0, "delta": "Part2-bg "}}}})
                while not os.path.exists(live_flag):
                    time.sleep(0.01)
                emit({{"type": "message_update", "assistantMessageEvent": {{"type": "text_delta", "contentIndex": 0, "delta": "Part3-live"}}}})
                emit({{"type": "message_update", "assistantMessageEvent": {{"type": "text_end", "contentIndex": 0, "content": "Part1 Part2-bg Part3-live"}}}})
                final_asst = {{
                    "role": "assistant",
                    "content": [{{"type": "text", "text": "Part1 Part2-bg Part3-live"}}],
                    "timestamp": t_num * 10 + 2,
                }}
                messages.append(final_asst)
                emit({{"type": "message_end", "message": final_asst}})
                emit({{"type": "agent_end", "messages": [u_msg, final_asst]}})
                emit({{"type": "agent_settled", "aborted": False}})
                is_streaming = False
            threading.Thread(target=_bg_worker, args=(user_msg, turn_counter), daemon=True).start()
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
        messages, loaded_name, loaded_id = load_session_messages(target)
        session_id = loaded_id or (os.path.basename(target) if target else "switched")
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
    app.update(|cx| {
        gpui_component::init(cx);
        crate::workspace::clipboard_images::init(cx);
    });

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

    // Esc (even pressed twice) while streaming must NOT abort.
    visual.simulate_keystrokes("escape escape");
    frame(visual);
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert!(ws.agent_panel.is_streaming_or_active());
        assert_eq!(ws.agent_panel.steering_queue, vec!["steer msg"]);
        assert_eq!(ws.agent_panel.follow_up_queue, vec!["followup msg"]);
    });
    let logged_after_esc = fs::read_to_string(&log_path)?;
    assert!(!logged_after_esc.contains("\"type\": \"clear_queue\""));
    assert!(!logged_after_esc.contains("\"type\": \"abort\""));

    // Clicking the explicit Stop button triggers clear_queue + abort and restores queued text.
    let stop_btn = visual.debug_bounds("agent-stop-button").unwrap();
    visual.simulate_click(stop_btn.center(), Modifiers::none());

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
            && visual.debug_bounds("agent-interaction-submit").is_some()
    })?;
    let opt_bounds = visual.debug_bounds("agent-interaction-option:1").unwrap();
    visual.simulate_click(opt_bounds.center(), Modifiers::none());
    frame(visual);

    // Clicking an option selects it without submitting until Submit is clicked.
    visual.update(|_, cx| {
        assert!(workspace.read(cx).agent_panel.pending_interaction.is_some());
        assert_eq!(workspace.read(cx).agent_panel.interaction_selected, 1);
    });
    let submit_bounds = visual.debug_bounds("agent-interaction-submit").unwrap();
    visual.simulate_click(submit_bounds.center(), Modifiers::none());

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

    // On a fresh empty session, no row is highlighted initially.
    // Keyboard down -> down -> up -> enter switches to first session (linked worktree session).
    visual.update(|_, cx| {
        assert_eq!(workspace.read(cx).agent_panel.session_picker_selected, None);
    });
    visual.simulate_keystrokes("down");
    wait(visual, "picker moved selection to first row", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.session_picker_selected == Some(0))
    })?;
    visual.simulate_keystrokes("down");
    wait(visual, "picker moved selection down", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.session_picker_selected == Some(1))
    })?;
    visual.simulate_keystrokes("up");
    wait(visual, "picker moved selection up", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.session_picker_selected == Some(0))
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

    // Switch back to Agent tab and verify Agent takes full right rail and composer regains focus
    let agent_tab = visual.debug_bounds("right-inspector-tab-agent").unwrap();
    visual.simulate_click(agent_tab.center(), Modifiers::none());
    wait(visual, "agent tab selected", |visual| {
        visual.debug_bounds("agent-panel").is_some()
            && visual.debug_bounds("lean-infoview-panel").is_none()
            && visual.update(|window, cx| {
                let ws = workspace.read(cx);
                ws.session.agent_lean_active_tab == Some(RightInspectorTab::Agent)
                    && ws
                        .agent_panel
                        .composer_input
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window)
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

    let missing_remote_config = fixture.path().join("missing-remote-config.toml");
    let wrapper = fixture.path().join("stroll-remote-wrap");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nexport SHELL=\"{}\"\nexport STROLL_CONFIG=\"{}\"\nexec \"{}\" \"$@\"\n",
            login_shell.display(),
            missing_remote_config.display(),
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
    app.update(|cx| {
        gpui_component::init(cx);
        crate::workspace::clipboard_images::init(cx);
    });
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

    // Wait until background locator indexing populates `src/alpha.rs`
    wait(visual, "repo files indexed for @ completion", |visual| {
        visual.update(|_, cx| catalog_has_path(workspace.read(cx), "src/alpha.rs", false))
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
                ws.agent_panel.composer_input.read(cx).value().as_str() == "check src/lib.rs:1 "
                    && ws.agent_panel.attachments.is_empty()
                    && ws.agent_panel.transcript.is_empty()
            })
    })?;

    // Type `@` then Escape -> dismisses popup without removing `@` or sending
    visual.simulate_input("@");
    wait(visual, "popup reopened for escape", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_some()
    })?;
    visual.simulate_keystrokes("escape");
    wait(visual, "popup dismissed on escape", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_none()
            && visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.composer_input.read(cx).value().as_str() == "check src/lib.rs:1 @"
                    && ws.agent_panel.transcript.is_empty()
            })
    })?;

    // Type `alp` and accept `src/alpha.rs ` with Enter -> removes `@`, inserts path without adding chip or sending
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
                        == "check src/lib.rs:1 src/alpha.rs "
                        && ws.agent_panel.attachments.is_empty()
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
            duration_ms: None,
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
            duration_ms: None,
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

    let scrolled_up_y = visual.update(|_, cx| {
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
        current_y
    });

    let btn_bounds = visual
        .debug_bounds("agent-scroll-to-bottom")
        .expect("scroll-to-bottom floating button should appear when scrolled up");
    visual.simulate_click(btn_bounds.center(), Modifiers::none());
    frame(visual);
    frame(visual);

    let mid_y = visual.update(|_, cx| {
        workspace
            .read(cx)
            .agent_panel
            .transcript_view
            .read(cx)
            .list_state()
            .scroll_px_offset_for_scrollbar()
            .y
    });
    assert!(
        mid_y < scrolled_up_y && mid_y > bottom_y,
        "scroll-to-bottom button should smoothly animate toward the bottom: scrolled_up={scrolled_up_y:?}, mid={mid_y:?}, bottom={bottom_y:?}"
    );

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
                    thought_tokens: 0,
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

    // Click Edit on first user message -> enters local edit mode without forking or changing session_file.
    let edit_btn = visual
        .debug_bounds("agent-user-edit:0")
        .expect("user edit button");
    visual.simulate_click(edit_btn.center(), Modifiers::none());
    wait(visual, "edit mode banner shown locally", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.pending_edit.is_some()
                && ws.agent_panel.composer_input.read(cx).value().as_str() == "First prompt"
                && ws.agent_panel.snapshot.session_file.as_deref() == Some(orig_session.as_path())
                && ws.agent_panel.transcript.len() == 4
        }) && visual.debug_bounds("agent-edit-mode-banner").is_some()
            && visual.debug_bounds("agent-edit-cancel-button").is_some()
    })?;
    assert!(orig_session.is_file(), "original must remain untouched");
    assert_eq!(
        fs::read_dir(&encoded_dir)?.count(),
        1,
        "entering edit mode must not create a temp fork file"
    );
    assert!(
        !fs::read_to_string(&log_path)?.contains("\"type\": \"fork\""),
        "entering edit mode must not send fork RPC"
    );

    // Cancel edit -> cancels locally, restores draft, leaves original session intact.
    let cancel_btn = visual
        .debug_bounds("agent-edit-cancel-button")
        .expect("cancel edit button");
    visual.simulate_click(cancel_btn.center(), Modifiers::none());
    wait(visual, "edit cancelled and draft restored", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.pending_edit.is_none()
                && ws.agent_panel.snapshot.session_file.as_deref() == Some(orig_session.as_path())
                && ws.agent_panel.composer_input.read(cx).value().as_str() == "unsent draft"
                && ws.agent_panel.transcript.len() == 4
        }) && visual.debug_bounds("agent-edit-mode-banner").is_none()
    })?;
    assert!(orig_session.is_file());
    assert!(
        !fs::read_to_string(&log_path)?.contains("\"type\": \"fork\""),
        "cancelling edit must not send fork RPC"
    );

    // Enter edit mode again, modify text, and submit -> forks at submit time, deletes original, and inherits name.
    let edit_btn = visual
        .debug_bounds("agent-user-edit:0")
        .expect("user edit button");
    visual.simulate_click(edit_btn.center(), Modifiers::none());
    wait(visual, "re-entered local edit mode", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.pending_edit.is_some()
                && ws.agent_panel.composer_input.read(cx).value().as_str() == "First prompt"
                && ws.agent_panel.snapshot.session_file.as_deref() == Some(orig_session.as_path())
        }) && visual.debug_bounds("agent-edit-mode-banner").is_some()
    })?;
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
                    && ws
                        .agent_panel
                        .snapshot
                        .session_file
                        .as_deref()
                        .is_some_and(|p| p != orig_session.as_path())
            }) && !orig_session.exists()
                && visual.debug_bounds("agent-edit-mode-banner").is_none()
        },
    )?;
    let new_edited_session = visual.update(|_, cx| {
        workspace
            .read(cx)
            .agent_panel
            .snapshot
            .session_file
            .clone()
            .unwrap()
    });
    assert_ne!(new_edited_session, orig_session);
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
                    thought_tokens: 0,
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
fn agent_panel_independent_font_size_updates_transcript_and_composer() -> Result<()> {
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

    wait(visual, "transcript rendered at default size", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            !ws.agent_panel.is_streaming_or_active() && ws.agent_panel.transcript.len() >= 2
        }) && visual.debug_bounds("agent-user-msg:0").is_some()
            && visual.debug_bounds("agent-code-copy").is_some()
    })?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.probed_project_key = Some(root.clone());
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("draft line 1\ndraft line 2", window, cx);
            });
        });
    });
    frame(visual);

    let initial_user_height = visual.debug_bounds("agent-user-msg:0").unwrap().size.height;
    let initial_composer_height = visual
        .debug_bounds("agent-composer-textarea")
        .unwrap()
        .size
        .height;
    let initial_list_max_y = visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert_eq!(ws.agent_panel.transcript_view.read(cx).font_size(), px(13.));
        assert_eq!(gpui_component::ActiveTheme::theme(cx).font_size, px(13.));
        ws.agent_panel
            .transcript_view
            .read(cx)
            .list_state()
            .max_offset_for_scrollbar()
            .y
    });

    // Increase agent.font_size to 22.0; UI font_size stays 13.0 and probes are preserved.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut next = this.config.current().clone();
            next.agent.font_size = 22.0;
            this.commit_settings(next, window, cx).unwrap();
        });
    });
    frame(visual);
    frame(visual);

    let large_user_height = visual.debug_bounds("agent-user-msg:0").unwrap().size.height;
    let large_composer_height = visual
        .debug_bounds("agent-composer-textarea")
        .unwrap()
        .size
        .height;
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert_eq!(ws.agent_panel.transcript_view.read(cx).font_size(), px(22.));
        assert_eq!(gpui_component::ActiveTheme::theme(cx).font_size, px(13.));
        assert_eq!(ws.agent_panel.probed_project_key.as_ref(), Some(&root));
        let large_list_max_y = ws
            .agent_panel
            .transcript_view
            .read(cx)
            .list_state()
            .max_offset_for_scrollbar()
            .y;
        assert!(
            large_list_max_y >= initial_list_max_y,
            "expected transcript scroll height not to shrink: {large_list_max_y:?} vs {initial_list_max_y:?}"
        );
    });
    assert!(
        large_user_height > initial_user_height,
        "expected user message row to grow taller: {large_user_height:?} vs {initial_user_height:?}"
    );
    assert!(
        large_composer_height > initial_composer_height,
        "expected composer textarea to grow taller: {large_composer_height:?} vs {initial_composer_height:?}"
    );

    // Lower bound (< 12px) renders cleanly and stays independent from ui_font_size changes.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut next = this.config.current().clone();
            next.agent.font_size = 10.0;
            this.commit_settings(next, window, cx).unwrap();
        });
    });
    frame(visual);
    frame(visual);

    let small_user_height = visual.debug_bounds("agent-user-msg:0").unwrap().size.height;
    assert!(
        small_user_height < large_user_height,
        "expected user message row to shrink: {small_user_height:?} vs {large_user_height:?}"
    );

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut next = this.config.current().clone();
            next.appearance.ui_font_size = 14.0;
            this.commit_settings(next, window, cx).unwrap();
        });
    });
    frame(visual);
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert_eq!(gpui_component::ActiveTheme::theme(cx).font_size, px(14.));
        assert_eq!(ws.agent_panel.transcript_view.read(cx).font_size(), px(10.));
    });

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
        app.update(|cx| {
            gpui_component::init(cx);
            crate::workspace::clipboard_images::init(cx);
        });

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
    app.update(|cx| {
        gpui_component::init(cx);
        crate::workspace::clipboard_images::init(cx);
    });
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

    // Switching to Docs view keeps Agent panel open and toggling stays in Docs view.
    visual.simulate_keystrokes("ctrl-1");
    wait(
        visual,
        "switched to docs view keeping agent panel open",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.view == WorkspaceView::Docs && ws.agent_panel_open()
            }) && visual.debug_bounds("agent-panel").is_some()
        },
    )?;
    visual.simulate_keystrokes(toggle_key);
    wait(visual, "agent panel closed inside docs view", |visual| {
        visual.debug_bounds("agent-panel").is_none()
            && visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.view == WorkspaceView::Docs && !ws.agent_panel_open()
            })
    })?;
    visual.simulate_keystrokes(toggle_key);
    wait(
        visual,
        "agent panel reopened and focused inside docs view",
        |visual| {
            visual.debug_bounds("agent-panel").is_some()
                && visual.update(|window, cx| {
                    let ws = workspace.read(cx);
                    ws.view == WorkspaceView::Docs
                        && ws.agent_panel_open()
                        && ws.agent_panel_focused(window, cx)
                })
        },
    )?;

    // Switching to Git view keeps Agent panel open inside Git view; toggling closes and restores Git focus.
    visual.simulate_keystrokes("ctrl-3");
    wait(
        visual,
        "switched to git view keeping agent panel open",
        |visual| {
            visual
                .debug_bounds("workspace-git-with-inspector")
                .is_some()
                && visual.debug_bounds("agent-panel").is_some()
                && visual.update(|_, cx| {
                    let ws = workspace.read(cx);
                    ws.view == WorkspaceView::Git && ws.agent_panel_open()
                })
        },
    )?;
    visual.simulate_keystrokes(toggle_key);
    wait(
        visual,
        "agent panel closed inside git view and focus restored to git panel",
        |visual| {
            visual.debug_bounds("agent-panel").is_none()
                && visual.update(|window, cx| {
                    let ws = workspace.read(cx);
                    ws.view == WorkspaceView::Git
                        && !ws.agent_panel_open()
                        && ws
                            .git
                            .as_ref()
                            .is_some_and(|panel| panel.read(cx).vim_focused(window, cx))
                })
        },
    )?;
    visual.simulate_keystrokes(toggle_key);
    wait(
        visual,
        "agent panel reopened and focused inside git view",
        |visual| {
            visual
                .debug_bounds("workspace-git-with-inspector")
                .is_some()
                && visual.debug_bounds("agent-panel").is_some()
                && visual.update(|window, cx| {
                    let ws = workspace.read(cx);
                    ws.view == WorkspaceView::Git
                        && ws.agent_panel_open()
                        && ws.agent_panel_focused(window, cx)
                })
        },
    )?;

    // Switching back to Editor keeps Agent panel open, and toggling closes and restores focus to editor.
    visual.simulate_keystrokes("ctrl-2");
    wait(
        visual,
        "returned to editor from git view keeping agent panel open",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.view == WorkspaceView::Editor && ws.agent_panel_open()
            })
        },
    )?;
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
                {{"value": "low", "name": "Low effort"}},
                {{"value": "high", "name": "High effort"}},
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
    write_mock_acp_full_script_with_caps(dir, log_path, root, true)
}

fn write_mock_acp_full_script_with_caps(
    dir: &Path,
    log_path: &Path,
    root: &Path,
    supports_title: bool,
) -> Result<PathBuf> {
    let script_path = dir.join("mock_acp_full.py");
    let session_caps_json = if supports_title {
        r#"{"list": {}, "fork": {}, "title": {}}"#
    } else {
        r#"{"list": {}, "fork": {}}"#
    };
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
                {{"value": "low", "name": "Low effort"}},
                {{"value": "high", "name": "High effort"}},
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
                    "sessionCapabilities": {session_caps_json},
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
            app.update(|cx| {
                gpui_component::init(cx);
                crate::workspace::clipboard_images::init(cx);
            });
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
                        && ws
                            .locator_catalog_snapshot()
                            .is_some_and(|catalog| catalog.len() > 8)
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

    // Edit turn 1 -> enters local edit mode without forking, then cancel restores draft & acp-panel-1.
    let edit_turn_1 = visual.debug_bounds("agent-user-edit:2").unwrap();
    visual.simulate_click(edit_turn_1.center(), Modifiers::none());
    wait(visual, "turn 1 local edit mode open", |visual| {
        visual.debug_bounds("agent-edit-mode-banner").is_some()
            && visual.debug_bounds("agent-edit-cancel-button").is_some()
            && visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.pending_edit.is_some()
                    && ws.agent_panel.snapshot.session_id.as_deref() == Some("acp-panel-1")
                    && ws.agent_panel.composer_input.read(cx).value().as_str() == "second turn"
                    && ws.agent_panel.transcript.len() == 4
            })
    })?;
    assert!(
        !fs::read_to_string(&acp_log)?.contains("\"cursorId\""),
        "entering turn 1 edit mode must not send cursorId fork RPC"
    );
    let cancel_btn = visual.debug_bounds("agent-edit-cancel-button").unwrap();
    visual.simulate_click(cancel_btn.center(), Modifiers::none());
    wait(
        visual,
        "turn 1 edit cancelled and draft restored",
        |visual| {
            visual.debug_bounds("agent-edit-mode-banner").is_none()
                && visual.update(|_, cx| {
                    let ws = workspace.read(cx);
                    ws.agent_panel.pending_edit.is_none()
                        && ws.agent_panel.snapshot.session_id.as_deref() == Some("acp-panel-1")
                        && ws.agent_panel.transcript.len() == 4
                        && ws.agent_panel.composer_input.read(cx).value().as_str() == "unsent draft"
                })
        },
    )?;
    assert!(
        !fs::read_to_string(&acp_log)?.contains("\"cursorId\""),
        "cancelling turn 1 edit must not send cursorId fork RPC"
    );

    // Edit turn 0 -> enters local edit mode without forking, then cancel restores draft & acp-panel-1.
    let edit_turn_0 = visual.debug_bounds("agent-user-edit:0").unwrap();
    visual.simulate_click(edit_turn_0.center(), Modifiers::none());
    wait(visual, "turn 0 local edit mode open", |visual| {
        visual.debug_bounds("agent-edit-mode-banner").is_some()
            && visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.pending_edit.is_some()
                    && ws.agent_panel.snapshot.session_id.as_deref() == Some("acp-panel-1")
                    && ws.agent_panel.composer_input.read(cx).value().as_str() == "with-permission"
                    && ws.agent_panel.transcript.len() == 4
            })
    })?;
    let cancel_btn = visual.debug_bounds("agent-edit-cancel-button").unwrap();
    visual.simulate_click(cancel_btn.center(), Modifiers::none());
    wait(
        visual,
        "turn 0 edit cancelled and draft restored",
        |visual| {
            visual.debug_bounds("agent-edit-mode-banner").is_none()
                && visual.update(|_, cx| {
                    let ws = workspace.read(cx);
                    ws.agent_panel.pending_edit.is_none()
                        && ws.agent_panel.snapshot.session_id.as_deref() == Some("acp-panel-1")
                        && ws.agent_panel.transcript.len() == 4
                        && ws.agent_panel.composer_input.read(cx).value().as_str() == "unsent draft"
                })
        },
    )?;

    // Submit turn 1 edit -> forks via cursorId at submit time and sends edited prompt.
    let edit_turn_1 = visual.debug_bounds("agent-user-edit:2").unwrap();
    visual.simulate_click(edit_turn_1.center(), Modifiers::none());
    wait(visual, "turn 1 edit mode re-opened for submit", |visual| {
        visual.debug_bounds("agent-edit-mode-banner").is_some()
            && visual.update(|_, cx| workspace.read(cx).agent_panel.pending_edit.is_some())
    })?;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("edited second turn", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");
    wait(
        visual,
        "turn 1 edit submitted via cursorId fork and settled",
        |visual| {
            visual.debug_bounds("agent-edit-mode-banner").is_none()
                && visual.update(|_, cx| {
                    let ws = workspace.read(cx);
                    ws.agent_panel.pending_edit.is_none()
                        && !ws.agent_panel.is_streaming_or_active()
                        && ws.agent_panel.snapshot.session_id.as_deref()
                            == Some("acp-panel-1-fork-2")
                        && transcript_contains_assistant_text(
                            &ws.agent_panel.transcript,
                            "Reply to: edited second turn",
                        )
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

#[test]
fn agent_panel_composer_top_padding_and_click_to_focus() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("src/lib.rs"), "pub fn one() -> i32 { 1 }\n")?;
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
    frame(visual);

    let composer = visual
        .debug_bounds("agent-composer")
        .expect("agent-composer bounds");
    let textarea = visual
        .debug_bounds("agent-composer-textarea")
        .expect("agent-composer-textarea bounds");
    assert!(
        textarea.top() - composer.top() >= px(10.),
        "composer textarea ({textarea:?}) should have >= 10px top inset inside {composer:?}"
    );
    assert!(
        textarea.left() - composer.left() >= px(8.),
        "composer textarea ({textarea:?}) should have >= 8px left inset inside {composer:?}"
    );

    // Move focus to the file editor so the composer starts unfocused.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let editor = this.active_file().unwrap().editor.clone();
            editor.update(cx, |ed, cx| ed.focus(window, cx));
        });
    });
    frame(visual);
    let unfocused = visual.update(|window, cx| {
        !workspace
            .read(cx)
            .agent_panel
            .composer_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
    });
    assert!(unfocused, "composer should be unfocused before click");

    // Clicking inside the composer's top padding strip should focus the textarea.
    let top_padding_click = point(composer.left() + px(24.), composer.top() + px(3.));
    visual.simulate_click(top_padding_click, Modifiers::none());
    wait(
        visual,
        "composer focused from top padding click",
        |visual| {
            visual.update(|window, cx| {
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

    Ok(())
}

#[test]
fn agent_panel_file_url_and_document_links_open_repo_and_outside_files() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    let outside = fixture.path().join("outside");
    fs::create_dir_all(root.join("docs"))?;
    fs::create_dir_all(root.join("src"))?;
    fs::create_dir_all(&outside)?;
    init_git_repo(&root)?;
    let root_canon = root.canonicalize()?;
    let outside_canon = outside.canonicalize()?;

    let readme_text = "# Readme\nSecond readme line\nThird readme line\n";
    let lib_text = "pub fn one() -> i32 { 1 }\npub fn two() -> i32 { 2 }\n";
    let plan_text = "# External Plan\n\n## Details\n\nOutside markdown body.\n";
    let snippet_text = "fn first() {}\nfn second() {}\nfn third() {}\n";

    let readme_disk = root_canon.join("docs/README.md");
    let lib_disk = root_canon.join("src/lib.rs");
    let plan_disk = outside_canon.join("plan.md");
    let snippet_disk = outside_canon.join("snippet.rs");
    fs::write(&readme_disk, readme_text)?;
    fs::write(&lib_disk, lib_text)?;
    fs::write(&plan_disk, plan_text)?;
    fs::write(&snippet_disk, snippet_text)?;

    let readme_url = url::Url::from_file_path(&readme_disk).unwrap();
    let lib_url = url::Url::from_file_path(&lib_disk).unwrap();
    let plan_url = url::Url::from_file_path(&plan_disk).unwrap();
    let snippet_url = url::Url::from_file_path(&snippet_disk).unwrap();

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
    wait(visual, "agent panel idle", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).agent_panel.active_handle.is_some()
                && matches!(
                    workspace.read(cx).agent_panel.run_state,
                    AgentRunState::Idle
                )
        })
    })?;

    let markdown = format!(
        "- [README.md]({readme_url}#L2-L3)\n\n- [lib.rs]({lib_url}#L2)\n\n- [plan.md]({plan_url})\n\n- [snippet.rs]({snippet_url}#L2-L3)\n"
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::Ready {
                    state: crate::agent::protocol::AgentSessionSnapshot::default(),
                    models: Vec::new(),
                    thinking_levels: Vec::new(),
                    messages: vec![TranscriptItem::Assistant {
                        id: "asst-links".into(),
                        blocks: vec![AssistantBlock::Text { text: markdown }],
                        model: None,
                        provider: None,
                        usage: None,
                        stop_reason: None,
                        error_message: None,
                        streaming: false,
                        timestamp_ms: None,
                        duration_ms: None,
                    }],
                },
                window,
                cx,
            );
        });
    });

    let transcript_links = |visual: &mut VisualTestContext| -> Vec<gpui::Bounds<Pixels>> {
        let Some(transcript) = visual.debug_bounds("agent-transcript") else {
            return Vec::new();
        };
        visual.update(|window, _| {
            let mut links: Vec<_> = window
                .painted_underlines()
                .into_iter()
                .map(|line| line.bounds.map(|value| px(value.0 / window.scale_factor())))
                .filter(|bounds| transcript.contains(&bounds.center()))
                .collect();
            links.sort_by(|a, b| a.top().as_f32().total_cmp(&b.top().as_f32()));
            links
        })
    };

    wait(visual, "rendered transcript link underlines", |visual| {
        transcript_links(visual).len() >= 4
    })?;

    // 1. Click rendered repo README.md#L2-L3 link in transcript.
    let links = transcript_links(visual);
    visual.simulate_click(links[0].center(), Modifiers::none());
    let readme_line2 = readme_text.find("Second readme line").unwrap();
    wait(
        visual,
        "clicked transcript link opens repo README at line 2",
        |visual| {
            visual.update(|_, cx| {
                workspace.read(cx).active_file().is_some_and(|file| {
                    file.path == Path::new("docs/README.md")
                        && file.editor.read(cx).selected_range() == (readme_line2..readme_line2)
                })
            })
        },
    )?;

    // 2. Click rendered outside snippet.rs#L2-L3 link in transcript.
    let links = transcript_links(visual);
    visual.simulate_click(links[3].center(), Modifiers::none());
    let snippet_line2 = snippet_text.find("fn second()").unwrap();
    wait(
        visual,
        "clicked outside file:// link opens snippet.rs at line 2",
        |visual| {
            visual.update(|_, cx| {
                workspace.read(cx).view == WorkspaceView::Editor
                    && workspace.read(cx).active_file().is_some_and(|file| {
                        file.path == snippet_disk
                            && file.editor.read(cx).selected_range()
                                == (snippet_line2..snippet_line2)
                    })
            })
        },
    )?;

    // 3. From Docs view, a file:// link with #L switches to Editor at that line.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.switch_view(WorkspaceView::Docs, window, cx);
            this.open_agent_link(&format!("{snippet_url}#L2-L3"), window, cx);
        });
    });
    wait(
        visual,
        "file://#L link from Docs switches to Editor at line 2",
        |visual| {
            visual.update(|_, cx| {
                workspace.read(cx).view == WorkspaceView::Editor
                    && workspace.read(cx).active_file().is_some_and(|file| {
                        file.path == snippet_disk
                            && file.editor.read(cx).selected_range()
                                == (snippet_line2..snippet_line2)
                    })
            })
        },
    )?;

    // 3. In-repo file:// link with #L2 opens repo-relative src/lib.rs at line 2.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_agent_link(&format!("{lib_url}#L2"), window, cx);
        });
    });
    let lib_line2 = lib_text.find("pub fn two()").unwrap();
    wait(visual, "repo lib.rs opened at line 2", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).active_file().is_some_and(|file| {
                file.path == Path::new("src/lib.rs")
                    && file.editor.read(cx).selected_range() == (lib_line2..lib_line2)
            })
        })
    })?;

    // 4. Outside file:// markdown opens in Docs when Docs view is active, and in Editor when Editor view is active.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.switch_view(WorkspaceView::Docs, window, cx);
            this.open_agent_link(plan_url.as_str(), window, cx);
        });
    });
    wait(visual, "outside plan.md opened in Docs view", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).view == WorkspaceView::Docs
                && workspace
                    .read(cx)
                    .doc
                    .as_ref()
                    .is_some_and(|doc| doc.read(cx).path == plan_disk)
        })
    })?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.switch_view(WorkspaceView::Editor, window, cx);
            this.open_agent_link(plan_url.as_str(), window, cx);
        });
    });
    wait(visual, "outside plan.md opened in Editor view", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).view == WorkspaceView::Editor
                && workspace
                    .read(cx)
                    .active_file()
                    .is_some_and(|file| file.path == plan_disk)
        })
    })?;

    // 5. Relative path:line and bare absolute path also open cleanly.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_agent_link("src/lib.rs:2", window, cx);
        });
    });
    wait(visual, "relative src/lib.rs:2 opened at line 2", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).active_file().is_some_and(|file| {
                file.path == Path::new("src/lib.rs")
                    && file.editor.read(cx).selected_range() == (lib_line2..lib_line2)
            })
        })
    })?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_agent_link(plan_disk.to_str().unwrap(), window, cx);
        });
    });
    wait(visual, "bare absolute outside path opened", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .active_file()
                .is_some_and(|file| file.path == plan_disk)
        })
    })?;

    Ok(())
}

struct MockBatch2Driver {
    capabilities: crate::agent::protocol::AgentCapabilities,
    commands: Arc<std::sync::Mutex<Vec<AgentCommand>>>,
    events_tx: async_channel::Sender<AgentEvent>,
    events_rx: async_channel::Receiver<AgentEvent>,
}

impl MockBatch2Driver {
    fn new(capabilities: crate::agent::protocol::AgentCapabilities) -> Arc<Self> {
        let (events_tx, events_rx) = async_channel::unbounded();
        Arc::new(Self {
            capabilities,
            commands: Arc::new(std::sync::Mutex::new(Vec::new())),
            events_tx,
            events_rx,
        })
    }

    fn emit(&self, event: AgentEvent) {
        self.events_tx.try_send(event).unwrap();
    }

    fn take_commands(&self) -> Vec<AgentCommand> {
        std::mem::take(&mut *self.commands.lock().unwrap())
    }
}

impl crate::agent::protocol::AgentDriver for MockBatch2Driver {
    fn capabilities(&self) -> crate::agent::protocol::AgentCapabilities {
        self.capabilities.clone()
    }

    fn send(&self, command: AgentCommand) -> Result<()> {
        self.commands.lock().unwrap().push(command);
        Ok(())
    }

    fn events(&self) -> async_channel::Receiver<AgentEvent> {
        self.events_rx.clone()
    }
}

#[test]
fn agent_panel_batch2_background_pool_stashing_pruning_and_events() -> Result<()> {
    use super::{BackgroundSessionIndicator, ContextAttachment};
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, AgentSessionSummary, ProjectAgentHub,
        protocol::{
            AgentCapabilities, AgentSessionSnapshot, InteractionRequest, InteractionResponse,
        },
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        None,
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile_pi = AgentProfile {
        id: "pi".into(),
        label: "Pi".into(),
        protocol: AgentProtocol::PiRpc,
        command: "pi".into(),
        args: Vec::new(),
        env: Default::default(),
    };

    let session_a_path = fixture.path().join("session-a.jsonl");
    let session_b_path = fixture.path().join("session-b.jsonl");

    let driver_a = MockBatch2Driver::new(AgentCapabilities {
        supports_session_switching: true,
        supports_steering: true,
        ..Default::default()
    });
    let handle_a_id = visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile_pi.clone(),
                AgentEndpoint::Local,
                driver_a.clone(),
            );
            this.attach_agent_handle(h.clone(), window, cx);
            h.id
        })
    });

    driver_a.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("sess-a".into()),
            session_file: Some(session_a_path.clone()),
            is_streaming: true,
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: vec![TranscriptItem::User {
            id: "u1".into(),
            text: "Hello A".into(),
            timestamp_ms: None,
        }],
    });
    wait(visual, "session A streaming", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.is_streaming_or_active()
                && ws.agent_panel.snapshot.session_id.as_deref() == Some("sess-a")
        })
    })?;

    // Stage a draft on A, then attach B after stashing A into background_sessions.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.attachments.push(ContextAttachment::File {
                path: "README.md".into(),
            });
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("draft for A", window, cx);
            });
            this.stash_active_session(cx);
            let h_b = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile_pi.clone(),
                AgentEndpoint::Local,
                MockBatch2Driver::new(AgentCapabilities::default()),
            );
            this.agent_panel.attachments.clear();
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
            this.attach_agent_handle(h_b, window, cx);
        });
    });

    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert!(
            ws.agent_panel
                .background_sessions
                .contains_key(&handle_a_id)
        );
        assert!(ws.agent_panel.any_session_running());
        assert!(!ws.agent_panel.any_session_needs_attention());
        let summary_a = AgentSessionSummary {
            id: "sess-a".into(),
            path: session_a_path.clone(),
            cwd: root.clone(),
            title: "A".into(),
            updated_at_ms: 0,
            message_count: 1,
            worktree_name: None,
            is_main_worktree: true,
        };
        assert_eq!(
            ws.background_session_status("pi", &summary_a),
            Some(BackgroundSessionIndicator::Running)
        );
    });

    // Background events update A while B is active.
    driver_a.emit(AgentEvent::MessageStarted {
        item: TranscriptItem::Assistant {
            id: "a1".into(),
            blocks: vec![AssistantBlock::Text {
                text: "Start".into(),
            }],
            model: None,
            provider: None,
            usage: None,
            stop_reason: None,
            error_message: None,
            streaming: true,
            timestamp_ms: None,
            duration_ms: None,
        },
    });
    // MessageUpdated for unseen id should fallback-insert.
    driver_a.emit(AgentEvent::MessageUpdated {
        id: "a2".into(),
        blocks: vec![AssistantBlock::Text {
            text: "Fallback chunk".into(),
        }],
        usage: None,
    });
    driver_a.emit(AgentEvent::InteractionRequested(
        InteractionRequest::Confirm {
            id: "req-bg".into(),
            title: "Confirm".into(),
            message: "Proceed?".into(),
            timeout_ms: None,
        },
    ));
    driver_a.emit(AgentEvent::AgentSettled { aborted: false });

    wait(visual, "background session A updated", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel
                .background_sessions
                .get(&handle_a_id)
                .is_some_and(|bg| {
                    bg.has_unread_output
                        && bg.transcript.len() == 3
                        && bg.pending_interaction.is_some()
                        && !bg.is_streaming_or_active()
                })
                && ws.agent_panel.any_session_needs_attention()
        })
    })?;

    // Switching to session A restores it from background_sessions with draft, transcript, and interaction.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.switch_agent_session(session_a_path.clone(), window, cx);
        });
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            assert_eq!(
                this.agent_panel.active_handle.as_ref().map(|h| h.id),
                Some(handle_a_id)
            );
            assert!(
                !this
                    .agent_panel
                    .background_sessions
                    .contains_key(&handle_a_id)
            );
            assert_eq!(
                this.agent_panel.composer_input.read(cx).value().as_str(),
                "draft for A"
            );
            assert_eq!(this.agent_panel.attachments.len(), 1);
            assert_eq!(this.agent_panel.transcript.len(), 3);
            assert!(this.agent_panel.pending_interaction.is_some());
            this.respond_agent_interaction(
                InteractionResponse::Confirm {
                    id: "req-bg".into(),
                    confirmed: true,
                },
                window,
                cx,
            );
        });
    });

    // No LRU eviction: stashing 6 idle sessions keeps all 6 alive in background_sessions.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            if let Some(old) = this.agent_panel.active_handle.take() {
                this.agent_panel.event_task = gpui::Task::ready(());
                _ = old.driver.send(AgentCommand::Shutdown);
                this.agent_panel.hub.remove(old.id);
            }
            this.shutdown_all_background_sessions();
            this.agent_panel.reset_session_view_state(cx);

            let mut drivers = Vec::new();
            for i in 0..6 {
                let d = MockBatch2Driver::new(AgentCapabilities::default());
                let h = this.agent_panel.hub.insert(
                    project_key.clone(),
                    root.clone(),
                    profile_pi.clone(),
                    AgentEndpoint::Local,
                    d.clone(),
                );
                this.attach_agent_handle(h, window, cx);
                this.agent_panel.transcript.push(TranscriptItem::User {
                    id: format!("u-{i}"),
                    text: format!("msg {i}"),
                    timestamp_ms: None,
                });
                this.agent_panel.active_session_key =
                    Some(session_b_path.with_file_name(format!("idle-{i}.jsonl")));
                this.stash_active_session(cx);
                this.agent_panel.reset_session_view_state(cx);
                drivers.push(d);
            }
            assert_eq!(this.agent_panel.background_sessions.len(), 6);
            for d in &drivers {
                let cmds = d.take_commands();
                assert!(
                    !cmds.iter().any(|c| matches!(c, AgentCommand::Shutdown)),
                    "idle background session must not be evicted/shut down: {cmds:?}"
                );
            }

            let active_driver = MockBatch2Driver::new(AgentCapabilities::default());
            let active_h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile_pi.clone(),
                AgentEndpoint::Local,
                active_driver.clone(),
            );
            this.attach_agent_handle(active_h, window, cx);
            assert!(this.agent_panel.active_handle.is_some());

            // Clearing repository shuts down and removes both active_handle and all background_sessions.
            this.repository = None;
            this.on_agent_repository_changed(Some(&project_key), window, cx);
            assert!(this.agent_panel.active_handle.is_none());
            assert!(this.agent_panel.background_sessions.is_empty());
            assert!(
                active_driver
                    .take_commands()
                    .iter()
                    .any(|c| matches!(c, AgentCommand::Shutdown))
            );
            for d in &drivers {
                assert!(
                    d.take_commands()
                        .iter()
                        .any(|c| matches!(c, AgentCommand::Shutdown))
                );
            }
        });
    });

    Ok(())
}

#[test]
fn agent_panel_batch2_preferences_persistence_and_mask_application() -> Result<()> {
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub,
        protocol::{
            AgentCapabilities, AgentConfigChoice, AgentConfigOption, AgentModeInfo, AgentModelInfo,
            AgentSessionSnapshot,
        },
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        None,
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile_acp = AgentProfile {
        id: "acp".into(),
        label: "ACP".into(),
        protocol: AgentProtocol::Acp,
        command: "acp".into(),
        args: Vec::new(),
        env: Default::default(),
    };
    let caps = AgentCapabilities {
        supports_model_selection: true,
        supports_thinking_level: true,
        supports_modes: true,
        ..Default::default()
    };

    let driver1 = MockBatch2Driver::new(caps.clone());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_profile = Some("acp".into());
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile_acp.clone(),
                AgentEndpoint::Local,
                driver1.clone(),
            );
            this.attach_agent_handle(h, window, cx);
            this.agent_panel.models = vec![AgentModelInfo {
                provider: "openai".into(),
                id: "gpt-5".into(),
                name: Some("GPT-5".into()),
                reasoning: Some(true),
                context_window: None,
            }];
            this.agent_panel.thinking_levels = vec!["low".into(), "high".into()];
            this.agent_panel.modes = vec![
                AgentModeInfo {
                    id: "ask".into(),
                    name: "Ask".into(),
                    description: None,
                },
                AgentModeInfo {
                    id: "code".into(),
                    name: "Code".into(),
                    description: None,
                },
            ];
            this.agent_panel.config_options = vec![AgentConfigOption {
                id: "verbosity".into(),
                name: "Verbosity".into(),
                category: None,
                description: None,
                current_value: "normal".into(),
                options: vec![
                    AgentConfigChoice {
                        value: "normal".into(),
                        name: "Normal".into(),
                        description: None,
                    },
                    AgentConfigChoice {
                        value: "verbose".into(),
                        name: "Verbose".into(),
                        description: None,
                    },
                ],
            }];

            this.set_agent_model("openai".into(), "gpt-5".into(), window, cx);
            this.set_agent_thinking_level("high".into(), window, cx);
            this.set_agent_mode("code".into(), window, cx);
            this.set_agent_config_option("verbosity".into(), "verbose".into(), window, cx);

            assert_eq!(
                this.agent_panel
                    .snapshot
                    .model
                    .as_ref()
                    .map(|m| m.id.as_str()),
                Some("gpt-5")
            );
            assert_eq!(
                this.agent_panel.snapshot.thinking_level.as_deref(),
                Some("high")
            );
            assert_eq!(this.agent_panel.current_mode_id.as_deref(), Some("code"));
            assert_eq!(this.agent_panel.config_options[0].current_value, "verbose");

            let stored = this
                .store
                .agent_profile_preferences("acp")
                .unwrap()
                .unwrap();
            assert_eq!(stored.model_id.as_deref(), Some("gpt-5"));
            assert_eq!(stored.thinking_level.as_deref(), Some("high"));
            assert_eq!(stored.mode_id.as_deref(), Some("code"));
            assert_eq!(
                stored.config_options.get("verbosity").map(String::as_str),
                Some("verbose")
            );
        });
    });

    // Attach a new session and emit Ready + ModesUpdated + ConfigOptionsUpdated; saved prefs should apply once.
    let driver2 = MockBatch2Driver::new(caps);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.reset_session_view_state(cx);
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile_acp.clone(),
                AgentEndpoint::Local,
                driver2.clone(),
            );
            this.attach_agent_handle(h, window, cx);
        });
    });
    let _ = driver2.take_commands();

    driver2.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("acp-2".into()),
            thinking_level: Some("low".into()),
            ..Default::default()
        },
        models: vec![AgentModelInfo {
            provider: "openai".into(),
            id: "gpt-5".into(),
            name: None,
            reasoning: None,
            context_window: None,
        }],
        thinking_levels: vec!["low".into(), "high".into()],
        messages: Vec::new(),
    });
    driver2.emit(AgentEvent::ModesUpdated {
        modes: vec![
            AgentModeInfo {
                id: "ask".into(),
                name: "Ask".into(),
                description: None,
            },
            AgentModeInfo {
                id: "code".into(),
                name: "Code".into(),
                description: None,
            },
        ],
        current_mode_id: Some("ask".into()),
    });
    driver2.emit(AgentEvent::ConfigOptionsUpdated(vec![AgentConfigOption {
        id: "verbosity".into(),
        name: "Verbosity".into(),
        category: None,
        description: None,
        current_value: "normal".into(),
        options: vec![
            AgentConfigChoice {
                value: "normal".into(),
                name: "Normal".into(),
                description: None,
            },
            AgentConfigChoice {
                value: "verbose".into(),
                name: "Verbose".into(),
                description: None,
            },
        ],
    }]));

    wait(visual, "saved preferences applied", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.applied_prefs_mask == 0b1111)
    })?;

    let cmds = driver2.take_commands();
    assert!(cmds.contains(&AgentCommand::SetModel {
        provider: "openai".into(),
        model_id: "gpt-5".into(),
    }));
    assert!(cmds.contains(&AgentCommand::SetThinkingLevel {
        level: "high".into(),
    }));
    assert!(cmds.contains(&AgentCommand::SetMode {
        mode_id: "code".into(),
    }));
    assert!(cmds.contains(&AgentCommand::SetConfigOption {
        config_id: "verbosity".into(),
        value: "verbose".into(),
    }));

    // Subsequent ModesUpdated should not re-send SetMode because PREF_MODE bit is set.
    driver2.emit(AgentEvent::ModesUpdated {
        modes: vec![AgentModeInfo {
            id: "code".into(),
            name: "Code".into(),
            description: None,
        }],
        current_mode_id: Some("ask".into()),
    });
    frame(visual);
    assert!(driver2.take_commands().is_empty());

    Ok(())
}

#[test]
fn agent_panel_batch2_interaction_queue_draft_protection_double_esc_and_delete() -> Result<()> {
    use super::ContextAttachment;
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, AgentSessionSummary, ProjectAgentHub,
        protocol::{
            AgentCapabilities, AgentSessionSnapshot, DeliveryMode, InteractionRequest,
            InteractionResponse,
        },
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        None,
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile_pi = AgentProfile {
        id: "pi".into(),
        label: "Pi".into(),
        protocol: AgentProtocol::PiRpc,
        command: "pi".into(),
        args: Vec::new(),
        env: Default::default(),
    };
    let driver = MockBatch2Driver::new(AgentCapabilities {
        supports_session_switching: true,
        supports_steering: true,
        ..Default::default()
    });
    let sess_file = fixture.path().join("sess-1.jsonl");
    fs::write(&sess_file, "{}\n")?;

    // Open panel and focus editor (NOT agent composer) to verify safe focus.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile_pi.clone(),
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.agent_panel.run_state = AgentRunState::Starting;
            this.attach_agent_handle(h, window, cx);

            // Send prompt while Starting -> queued locally, drained on Ready.
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("queued while starting", window, cx);
            });
            this.send_agent_prompt(DeliveryMode::Normal, window, cx);
            assert_eq!(
                this.agent_panel.local_queued_prompts,
                vec!["queued while starting"]
            );
        });
    });

    let _ = driver.take_commands();
    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("sess-1".into()),
            session_file: Some(sess_file.clone()),
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: vec![TranscriptItem::User {
            id: "u1".into(),
            text: "hi".into(),
            timestamp_ms: None,
        }],
    });
    wait(visual, "queued prompt drained on Ready", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .local_queued_prompts
                .is_empty()
        })
    })?;
    assert!(driver.take_commands().iter().any(|cmd| matches!(
        cmd,
        AgentCommand::Prompt { text, .. } if text == "queued while starting"
    )));

    // Safe focus + Interaction queue: blur composer (focus workspace content), then emit 2 interactions.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.focus_workspace_content(None, window, cx);
            assert!(!this.agent_panel_focused(window, cx));
        });
    });
    driver.emit(AgentEvent::InteractionRequested(
        InteractionRequest::Confirm {
            id: "int-1".into(),
            title: "First".into(),
            message: "First?".into(),
            timeout_ms: None,
        },
    ));
    driver.emit(AgentEvent::InteractionRequested(
        InteractionRequest::Confirm {
            id: "int-2".into(),
            title: "Second".into(),
            message: "Second?".into(),
            timeout_ms: None,
        },
    ));
    wait(visual, "two interactions queued", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.total_pending_interactions() == 2)
    })?;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            // Did not steal focus while composer/agent panel wasn't focused.
            assert!(!this.agent_panel.interaction_focus.is_focused(window));
            this.respond_agent_interaction(
                InteractionResponse::Confirm {
                    id: "int-1".into(),
                    confirmed: true,
                },
                window,
                cx,
            );
            assert_eq!(this.agent_panel.total_pending_interactions(), 1);
            assert_eq!(
                this.agent_panel
                    .pending_interaction
                    .as_ref()
                    .map(|r| match r {
                        InteractionRequest::Confirm { id, .. } => id.as_str(),
                        _ => "",
                    }),
                Some("int-2")
            );
            this.respond_agent_interaction(
                InteractionResponse::Confirm {
                    id: "int-2".into(),
                    confirmed: false,
                },
                window,
                cx,
            );
            assert_eq!(this.agent_panel.total_pending_interactions(), 0);
        });
    });

    // Draft protection on PromptRejected restores draft + attachments.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.attachments.push(ContextAttachment::File {
                path: "README.md".into(),
            });
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("rejected prompt", window, cx);
            });
            this.send_agent_prompt(DeliveryMode::Normal, window, cx);
            assert!(this.agent_panel.composer_input.read(cx).value().is_empty());
        });
    });
    driver.emit(AgentEvent::PromptRejected {
        message: "[Context File: README.md]\n\nrejected prompt".into(),
        error: "rejected".into(),
    });
    wait(visual, "rejected draft restored", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.composer_input.read(cx).value().as_str() == "rejected prompt"
                && ws.agent_panel.attachments.len() == 1
        })
    })?;

    // Esc while streaming must NOT abort; explicit abort_agent_run sends Abort & sets abort_in_flight.
    driver.emit(AgentEvent::RunStateChanged(AgentRunState::Streaming));
    wait(visual, "streaming", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.is_streaming_or_active())
    })?;
    let _ = driver.take_commands();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.handle_composer_escape(window, cx);
            this.handle_composer_escape(window, cx);
            assert!(!this.agent_panel.abort_in_flight);
        });
    });
    assert!(driver.take_commands().is_empty());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.abort_agent_run(window, cx);
            assert!(this.agent_panel.abort_in_flight);
        });
    });
    assert!(driver.take_commands().contains(&AgentCommand::Abort));
    driver.emit(AgentEvent::AgentSettled { aborted: true });
    wait(visual, "settled after abort", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            !ws.agent_panel.is_streaming_or_active() && !ws.agent_panel.abort_in_flight
        })
    })?;

    // SwitchSessionAborted restores idle_switch_backup cleanly.
    let bogus_path = fixture.path().join("bogus.jsonl");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.attachments.clear();
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
            this.switch_agent_session(bogus_path.clone(), window, cx);
            assert!(this.agent_panel.session_loading);
            assert!(this.agent_panel.idle_switch_backup.is_some());
        });
    });
    driver.emit(AgentEvent::SwitchSessionAborted {
        error: Some("switch aborted".into()),
    });
    wait(visual, "switch aborted restored backup", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            !ws.agent_panel.session_loading
                && ws.agent_panel.idle_switch_backup.is_none()
                && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                && ws.agent_panel.transcript.len() == 1
                && ws.agent_panel.last_error.as_deref() == Some("switch aborted")
        })
    })?;

    // Closed/Failed state keeps draft intact on send_agent_prompt.
    driver.emit(AgentEvent::Exited {
        stderr_tail: String::new(),
    });
    wait(visual, "exited", |visual| {
        visual.update(|_, cx| {
            matches!(
                workspace.read(cx).agent_panel.run_state,
                AgentRunState::Closed
            )
        })
    })?;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("keep on closed", window, cx);
            });
            this.send_agent_prompt(DeliveryMode::Normal, window, cx);
            assert_eq!(
                this.agent_panel.composer_input.read(cx).value().as_str(),
                "keep on closed"
            );
        });
    });

    // Session picker open clears filter & pre-selects current session; delete_agent_session_from_picker deletes idle file.
    let sessions_dir = fixture.path().join("pi-sessions");
    fs::create_dir_all(&sessions_dir)?;
    let idle_file = sessions_dir.join("idle-del.jsonl");
    fs::write(&idle_file, "{}\n")?;
    let mut test_env = HashMap::new();
    test_env.insert(
        OsString::from("PI_CODING_AGENT_SESSION_DIR"),
        sessions_dir.as_os_str().to_os_string(),
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.test_sessions_env = Some(test_env);
            this.agent_panel.sessions = vec![
                AgentSessionSummary {
                    id: "other".into(),
                    path: idle_file.clone(),
                    cwd: root.clone(),
                    title: "Other".into(),
                    updated_at_ms: 1,
                    message_count: 1,
                    worktree_name: None,
                    is_main_worktree: true,
                },
                AgentSessionSummary {
                    id: "sess-1".into(),
                    path: sess_file.clone(),
                    cwd: root.clone(),
                    title: "Sess 1".into(),
                    updated_at_ms: 2,
                    message_count: 1,
                    worktree_name: None,
                    is_main_worktree: true,
                },
            ];
            this.agent_panel.session_filter.update(cx, |input, cx| {
                input.set_value("stale filter", window, cx);
            });
            this.set_agent_session_picker_open(true, window, cx);
            assert!(this.agent_panel.session_filter.read(cx).value().is_empty());
            assert_eq!(this.agent_panel.session_picker_selected, Some(1));

            this.delete_agent_session_from_picker(idle_file.clone(), window, cx);
        });
    });
    wait(visual, "idle session file deleted", |_| !idle_file.exists())?;

    Ok(())
}

fn session_delete_selector(idx: usize) -> &'static str {
    match idx {
        0 => "agent-session-delete:0",
        1 => "agent-session-delete:1",
        2 => "agent-session-delete:2",
        _ => unreachable!("unexpected session delete index {idx}"),
    }
}

fn session_delete_confirm_selector(idx: usize) -> &'static str {
    match idx {
        0 => "agent-session-delete-confirm:0",
        1 => "agent-session-delete-confirm:1",
        2 => "agent-session-delete-confirm:2",
        _ => unreachable!("unexpected session delete confirm index {idx}"),
    }
}

fn transcript_contains_assistant_text(transcript: &[TranscriptItem], needle: &str) -> bool {
    transcript.iter().any(|item| match item {
        TranscriptItem::Assistant { blocks, .. } => blocks.iter().any(|block| match block {
            AssistantBlock::Text { text } => text.contains(needle),
            _ => false,
        }),
        _ => false,
    })
}

#[test]
fn agent_panel_switching_sessions_while_streaming_preserves_live_output() -> Result<()> {
    use super::BackgroundSessionIndicator;
    use crate::agent::AgentSessionSummary;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let sessions_dir = fixture.path().join("pi-sessions");
    let encoded_dir = sessions_dir.join(crate::agent::discovery::encode_pi_cwd(&root));
    fs::create_dir_all(&encoded_dir)?;
    let sess_a_path = encoded_dir.join("2026-01-01T00-00-00_sess-a.jsonl");
    fs::write(
        &sess_a_path,
        format!(
            "{{\"type\":\"session\",\"version\":3,\"id\":\"sess-a\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"cwd\":{}}}\n{{\"type\":\"session_info\",\"id\":\"e1\",\"parentId\":null,\"timestamp\":\"2026-01-01T00:00:01Z\",\"name\":\"Session A\"}}\n",
            serde_json::to_string(&root)?
        ),
    )?;
    std::thread::sleep(Duration::from_millis(25));
    let sess_b_path = encoded_dir.join("2026-01-02T00-00-00_sess-b.jsonl");
    fs::write(
        &sess_b_path,
        format!(
            "{{\"type\":\"session\",\"version\":3,\"id\":\"sess-b\",\"timestamp\":\"2026-01-02T00:00:00Z\",\"cwd\":{}}}\n{{\"type\":\"session_info\",\"id\":\"e1\",\"parentId\":null,\"timestamp\":\"2026-01-02T00:00:01Z\",\"name\":\"Session B\"}}\n",
            serde_json::to_string(&root)?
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
    wait(visual, "pi idle with two sessions", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.active_handle.is_some()
                && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                && ws.agent_panel.sessions.len() == 2
        })
    })?;

    // Switch to Session A via picker.
    let trigger = visual
        .debug_bounds("agent-session-picker-trigger")
        .expect("session picker trigger");
    visual.simulate_click(trigger.center(), Modifiers::none());
    wait(visual, "session A row rendered", |visual| {
        visual.debug_bounds("agent-session-row:sess-a").is_some()
    })?;
    let row_a = visual.debug_bounds("agent-session-row:sess-a").unwrap();
    visual.simulate_click(row_a.center(), Modifiers::none());
    wait(visual, "session A active", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            !ws.agent_panel.session_picker_open
                && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                && ws.agent_panel.snapshot.session_id.as_deref() == Some("sess-a")
        })
    })?;
    let handle_a_id = visual.update(|_, cx| {
        workspace
            .read(cx)
            .agent_panel
            .active_handle
            .as_ref()
            .unwrap()
            .id
    });

    // Start slow streaming turn in Session A.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("stream-bg-chunks", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");
    wait(visual, "session A streaming initial chunk", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.is_streaming_or_active()
                && transcript_contains_assistant_text(&ws.agent_panel.transcript, "Part1 ")
        })
    })?;

    // Switch to Session B while Session A is still streaming.
    let trigger = visual
        .debug_bounds("agent-session-picker-trigger")
        .expect("session picker trigger");
    visual.simulate_click(trigger.center(), Modifiers::none());
    wait(visual, "session B row rendered", |visual| {
        visual.debug_bounds("agent-session-row:sess-b").is_some()
    })?;
    let row_b = visual.debug_bounds("agent-session-row:sess-b").unwrap();
    visual.simulate_click(row_b.center(), Modifiers::none());
    wait(
        visual,
        "session B active while A runs in background",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                !ws.agent_panel.session_picker_open
                    && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                    && ws.agent_panel.snapshot.session_id.as_deref() == Some("sess-b")
                    && ws
                        .agent_panel
                        .background_sessions
                        .contains_key(&handle_a_id)
            })
        },
    )?;

    // Trigger Session A to emit a chunk while in the background.
    fs::write(fixture.path().join("emit_bg.flag"), b"1")?;
    wait(
        visual,
        "background session A receives chunk and marks unread",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                let summary_a = AgentSessionSummary {
                    id: "sess-a".into(),
                    path: sess_a_path.clone(),
                    cwd: root.clone(),
                    title: "Session A".into(),
                    updated_at_ms: 0,
                    message_count: 1,
                    worktree_name: None,
                    is_main_worktree: true,
                };
                ws.agent_panel
                    .background_sessions
                    .get(&handle_a_id)
                    .is_some_and(|bg| {
                        bg.has_unread_output
                            && bg.is_streaming_or_active()
                            && transcript_contains_assistant_text(&bg.transcript, "Part1 Part2-bg ")
                    })
                    && ws.background_session_status("pi", &summary_a)
                        == Some(BackgroundSessionIndicator::Running)
            })
        },
    )?;

    // Open session picker -> Session A row shows as streaming (delete disabled) and switch back to A.
    let trigger = visual
        .debug_bounds("agent-session-picker-trigger")
        .expect("session picker trigger");
    visual.simulate_click(trigger.center(), Modifiers::none());
    wait(
        visual,
        "session picker open with background session A",
        |visual| visual.debug_bounds("agent-session-row:sess-a").is_some(),
    )?;
    let sess_a_idx = visual.update(|_, cx| {
        workspace
            .read(cx)
            .agent_panel
            .sessions
            .iter()
            .position(|s| s.id == "sess-a")
            .unwrap()
    });
    assert!(
        visual
            .debug_bounds(session_delete_selector(sess_a_idx))
            .is_none(),
        "streaming background session must not render delete button"
    );
    let row_a = visual.debug_bounds("agent-session-row:sess-a").unwrap();
    visual.simulate_click(row_a.center(), Modifiers::none());

    // Immediately verify all background output is visible and streaming is still active.
    wait(visual, "switched back to session A", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            !ws.agent_panel.session_picker_open
                && ws.agent_panel.active_handle.as_ref().map(|h| h.id) == Some(handle_a_id)
        })
    })?;
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert!(ws.agent_panel.is_streaming_or_active());
        assert!(transcript_contains_assistant_text(
            &ws.agent_panel.transcript,
            "Part1 Part2-bg "
        ));
    });

    // Emit the subsequent live chunk and verify it continues rendering until settled.
    fs::write(fixture.path().join("emit_live.flag"), b"1")?;
    wait(
        visual,
        "session A completes live stream after restore",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                !ws.agent_panel.is_streaming_or_active()
                    && transcript_contains_assistant_text(
                        &ws.agent_panel.transcript,
                        "Part1 Part2-bg Part3-live",
                    )
            })
        },
    )?;

    Ok(())
}

#[test]
fn agent_panel_switching_harness_preserves_background_session_and_restores_last_session()
-> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let sessions_dir = fixture.path().join("pi-sessions");
    let encoded_dir = sessions_dir.join(crate::agent::discovery::encode_pi_cwd(&root));
    fs::create_dir_all(&encoded_dir)?;
    let pi_sess_path = encoded_dir.join("2026-01-01T00-00-00_pi-sess-1.jsonl");
    fs::write(
        &pi_sess_path,
        format!(
            "{{\"type\":\"session\",\"version\":3,\"id\":\"pi-sess-1\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"cwd\":{}}}\n{{\"type\":\"session_info\",\"id\":\"e1\",\"parentId\":null,\"timestamp\":\"2026-01-01T00:00:01Z\",\"name\":\"Pi Background Session\"}}\n",
            serde_json::to_string(&root)?
        ),
    )?;

    let pi_log = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &pi_log, &root)?;
    let acp_log = fixture.path().join("mock_acp_log.jsonl");
    let mock_acp = write_mock_acp_full_script(fixture.path(), &acp_log, &root)?;

    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n[agent.profiles.acp]\nlabel = \"Antigravity\"\nprotocol = \"acp\"\ncommand = {:?}\nargs = [\"acp\"]\n",
        mock_pi.to_string_lossy(),
        mock_acp.to_string_lossy(),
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
    wait(visual, "pi ready with session", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.active_handle.is_some()
                && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                && ws.agent_panel.sessions.len() == 1
        })
    })?;

    // Switch to pi-sess-1 so Pi has an explicit session file locator.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.switch_agent_session(pi_sess_path.clone(), window, cx);
        });
    });
    wait(visual, "pi-sess-1 active", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                && ws.agent_panel.snapshot.session_id.as_deref() == Some("pi-sess-1")
        })
    })?;
    let pi_handle_id = visual.update(|_, cx| {
        workspace
            .read(cx)
            .agent_panel
            .active_handle
            .as_ref()
            .unwrap()
            .id
    });

    // Start streaming in Pi.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("stream-bg-chunks", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");
    wait(visual, "pi streaming initial chunk", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.is_streaming_or_active()
                && transcript_contains_assistant_text(&ws.agent_panel.transcript, "Part1 ")
        })
    })?;

    // Switch harness to ACP -> Pi process must stay alive in background_sessions.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.select_agent_profile("acp".into(), window, cx);
        });
    });
    wait(visual, "acp active while pi runs in background", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.active_agent_profile().id == "acp"
                && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                && ws.agent_panel.snapshot.session_id.as_deref() == Some("acp-panel-1")
                && ws
                    .agent_panel
                    .background_sessions
                    .contains_key(&pi_handle_id)
                && ws.agent_panel.any_session_running()
                && ws.session.agent_last_sessions.get("pi") == Some(&pi_sess_path)
        })
    })?;

    let pi_log_contents = fs::read_to_string(&pi_log)?;
    assert!(!pi_log_contents.contains("\"type\": \"abort\""));
    assert!(!pi_log_contents.contains("\"type\": \"shutdown\""));

    // Let Pi emit background chunk and settle while ACP is foregrounded.
    fs::write(fixture.path().join("emit_bg.flag"), b"1")?;
    wait(
        visual,
        "pi background session receives Part2-bg",
        |visual| {
            visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .agent_panel
                    .background_sessions
                    .get(&pi_handle_id)
                    .is_some_and(|bg| {
                        bg.has_unread_output
                            && transcript_contains_assistant_text(&bg.transcript, "Part1 Part2-bg ")
                    })
            })
        },
    )?;
    fs::write(fixture.path().join("emit_live.flag"), b"1")?;
    wait(
        visual,
        "pi background session finishes Part3-live",
        |visual| {
            visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .agent_panel
                    .background_sessions
                    .get(&pi_handle_id)
                    .is_some_and(|bg| {
                        !bg.is_streaming_or_active()
                            && transcript_contains_assistant_text(
                                &bg.transcript,
                                "Part1 Part2-bg Part3-live",
                            )
                    })
            })
        },
    )?;

    // Switch back to Pi -> automatically restores previous Pi session with all new output intact.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.select_agent_profile("pi".into(), window, cx);
        });
    });
    wait(visual, "pi restored to previous session", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.active_agent_profile().id == "pi"
                && ws.agent_panel.active_handle.as_ref().map(|h| h.id) == Some(pi_handle_id)
                && ws.agent_panel.snapshot.session_id.as_deref() == Some("pi-sess-1")
                && ws.agent_panel.snapshot.session_file.as_deref() == Some(pi_sess_path.as_path())
                && transcript_contains_assistant_text(
                    &ws.agent_panel.transcript,
                    "Part1 Part2-bg Part3-live",
                )
        })
    })?;

    Ok(())
}

#[test]
fn agent_panel_persists_model_thinking_mode_config_and_titles_across_reopen() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let pi_log = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &pi_log, &root)?;
    let acp_log = fixture.path().join("mock_acp_log.jsonl");
    let mock_acp = write_mock_acp_full_script_with_caps(fixture.path(), &acp_log, &root, false)?;

    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n[agent.profiles.acp]\nlabel = \"Antigravity\"\nprotocol = \"acp\"\ncommand = {:?}\nargs = [\"acp\"]\n",
        mock_pi.to_string_lossy(),
        mock_acp.to_string_lossy(),
    );
    let config_path = fixture.path().join("config.toml");
    fs::write(&config_path, &config_toml)?;
    let state_dir = fixture.path().join("state");

    let open_workspace = || -> Result<(TestAppContext, Entity<Workspace>, AnyWindowHandle)> {
        let config = ConfigFile::load(Some(config_path.clone()));
        let store = Arc::new(Store::new(state_dir.clone())?);
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(cfg!(target_os = "linux")),
        );
        app.update(|cx| {
            gpui_component::init(cx);
            crate::workspace::clipboard_images::init(cx);
        });
        let mut workspace = None;
        let (_, mut visual) = app.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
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
                        root: root.clone(),
                        file: None,
                    },
                    window,
                    cx,
                );
            });
        });
        frame(&mut visual);
        Ok((app, workspace, handle))
    };

    {
        let (app, workspace, handle) = open_workspace()?;
        let mut visual = VisualTestContext::from_window(handle, &app);
        let visual = &mut visual;

        visual.update(|window, cx| window.dispatch_action(Box::new(ToggleAgentPanel), cx));
        wait(visual, "acp ready with pickers", |visual| {
            visual.debug_bounds("agent-model-picker").is_some()
                && visual.debug_bounds("agent-thinking-picker").is_some()
                && visual.debug_bounds("agent-mode-picker").is_some()
                && visual
                    .debug_bounds("agent-config-opt:approval_policy")
                    .is_some()
                && visual.update(|_, cx| {
                    let ws = workspace.read(cx);
                    matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                        && ws.agent_panel.snapshot.session_id.as_deref() == Some("acp-panel-1")
                })
        })?;

        // Verify friendly thinking choice labels were populated.
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            assert!(
                ws.agent_panel
                    .thinking_level_choices
                    .iter()
                    .any(|c| c.value == "high" && c.name == "High effort")
            );
        });

        // Select model via UI picker -> gpt-5.
        let model_btn = visual.debug_bounds("agent-model-picker").unwrap();
        visual.simulate_click(model_btn.center(), Modifiers::none());
        wait(visual, "model menu open", |visual| {
            visual.debug_bounds("popup-menu-surface").is_some()
        })?;
        visual.simulate_keystrokes("down down enter");
        wait(visual, "model updated to gpt-5", |visual| {
            visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .agent_panel
                    .snapshot
                    .model
                    .as_ref()
                    .is_some_and(|m| m.id == "gpt-5")
            })
        })?;

        // Select thinking level via UI picker -> high (displays "High effort").
        let think_btn = visual.debug_bounds("agent-thinking-picker").unwrap();
        visual.simulate_click(think_btn.center(), Modifiers::none());
        wait(visual, "thinking menu open", |visual| {
            visual.debug_bounds("popup-menu-surface").is_some()
        })?;
        visual.simulate_keystrokes("down down enter");
        wait(visual, "thinking level updated to high", |visual| {
            visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .agent_panel
                    .snapshot
                    .thinking_level
                    .as_deref()
                    == Some("high")
            })
        })?;

        // Select mode via UI picker -> ask.
        let mode_btn = visual.debug_bounds("agent-mode-picker").unwrap();
        visual.simulate_click(mode_btn.center(), Modifiers::none());
        wait(visual, "mode menu open", |visual| {
            visual.debug_bounds("popup-menu-surface").is_some()
        })?;
        visual.simulate_keystrokes("down down enter");
        wait(visual, "mode updated to ask", |visual| {
            visual.update(|_, cx| {
                workspace.read(cx).agent_panel.current_mode_id.as_deref() == Some("ask")
            })
        })?;

        // Select config option via UI picker -> approval_policy = auto.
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

        // Verify all 4 preferences are persisted in SQLite Store.
        visual.update(|_, cx| {
            let stored = workspace
                .read(cx)
                .store
                .agent_profile_preferences("acp")
                .unwrap()
                .expect("stored ACP prefs");
            assert_eq!(stored.model_id.as_deref(), Some("gpt-5"));
            assert_eq!(stored.thinking_level.as_deref(), Some("high"));
            assert_eq!(stored.mode_id.as_deref(), Some("ask"));
            assert_eq!(
                stored
                    .config_options
                    .get("approval_policy")
                    .map(String::as_str),
                Some("auto")
            );
        });

        // Rename acp-panel-1 inline via session actions menu -> persisted in agent_session_titles.
        let actions_btn = visual.debug_bounds("agent-session-actions").unwrap();
        visual.simulate_click(actions_btn.center(), Modifiers::none());
        wait(visual, "session actions open for rename", |visual| {
            visual.debug_bounds("popup-menu-surface").is_some()
        })?;
        visual.simulate_keystrokes("down enter");
        wait(visual, "rename input open", |visual| {
            visual.debug_bounds("agent-session-rename-input").is_some()
        })?;
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.agent_panel
                    .session_rename_input
                    .update(cx, |input, cx| {
                        input.set_value("Custom ACP Title", window, cx);
                    });
            });
        });
        frame(visual);
        visual.simulate_keystrokes("enter");
        wait(visual, "custom ACP title applied", |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.derived_session_title() == "Custom ACP Title"
                    && ws
                        .session
                        .agent_session_titles
                        .get("acp-panel-1")
                        .map(String::as_str)
                        == Some("Custom ACP Title")
            })
        })?;

        // Create a new session -> saved preferences are automatically re-applied via RPC.
        let new_btn = visual.debug_bounds("agent-new-session").unwrap();
        visual.simulate_click(new_btn.center(), Modifiers::none());
        wait(
            visual,
            "new ACP session re-applies saved preferences",
            |visual| {
                visual.update(|_, cx| {
                    let ws = workspace.read(cx);
                    ws.agent_panel.snapshot.session_id.as_deref() == Some("acp-new-2")
                        && ws.agent_panel.applied_prefs_mask == 0b1111
                        && ws
                            .agent_panel
                            .snapshot
                            .model
                            .as_ref()
                            .is_some_and(|m| m.id == "gpt-5")
                        && ws.agent_panel.snapshot.thinking_level.as_deref() == Some("high")
                        && ws.agent_panel.current_mode_id.as_deref() == Some("ask")
                        && ws
                            .agent_panel
                            .config_options
                            .iter()
                            .any(|o| o.id == "approval_policy" && o.current_value == "auto")
                })
            },
        )?;

        // Switch back to acp-panel-1 and flush session before reopening workspace.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.switch_agent_session(PathBuf::from("acp-panel-1"), window, cx);
            });
        });
        wait(visual, "switched back to acp-panel-1", |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                    && ws.agent_panel.snapshot.session_id.as_deref() == Some("acp-panel-1")
            })
        })?;
        visual.update(|_, cx| {
            workspace.update(cx, |this, cx| {
                this.flush_session(cx).unwrap();
            });
        });
    }

    // Reopen workspace on the same Store -> preferences re-applied via RPC and custom title survives!
    let acp_log_len_before = fs::read_to_string(&acp_log)?.lines().count();
    {
        let (app, workspace, handle) = open_workspace()?;
        let mut visual = VisualTestContext::from_window(handle, &app);
        let visual = &mut visual;

        wait(
            visual,
            "reopened workspace restored preferences and custom ACP title",
            |visual| {
                visual.update(|_, cx| {
                    let ws = workspace.read(cx);
                    ws.active_agent_profile().id == "acp"
                        && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                        && ws.agent_panel.snapshot.session_id.as_deref() == Some("acp-panel-1")
                        && ws.agent_panel.applied_prefs_mask == 0b1111
                        && ws
                            .agent_panel
                            .snapshot
                            .model
                            .as_ref()
                            .is_some_and(|m| m.id == "gpt-5")
                        && ws.agent_panel.snapshot.thinking_level.as_deref() == Some("high")
                        && ws.agent_panel.current_mode_id.as_deref() == Some("ask")
                        && ws
                            .agent_panel
                            .config_options
                            .iter()
                            .any(|o| o.id == "approval_policy" && o.current_value == "auto")
                        && ws.derived_session_title() == "Custom ACP Title"
                })
            },
        )?;

        let new_acp_lines: String = fs::read_to_string(&acp_log)?
            .lines()
            .skip(acp_log_len_before)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(new_acp_lines.contains("\"method\": \"session/set_mode\""));
        assert!(new_acp_lines.contains("\"modeId\": \"ask\""));
        assert!(new_acp_lines.contains("\"method\": \"session/set_config_option\""));
        assert!(new_acp_lines.contains("\"value\": \"gpt-5\""));
        assert!(new_acp_lines.contains("\"value\": \"high\""));
        assert!(new_acp_lines.contains("\"value\": \"auto\""));
    }

    Ok(())
}

#[test]
fn agent_panel_usage_ring_supports_click_popover_and_hover() -> Result<()> {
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
    wait(visual, "pi idle", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).agent_panel.active_handle.is_some()
                && matches!(
                    workspace.read(cx).agent_panel.run_state,
                    AgentRunState::Idle
                )
        })
    })?;

    // Run one turn so transcript is non-empty and Compact button is enabled in usage popover.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("hello", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");
    wait(visual, "turn settled", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            !ws.agent_panel.is_streaming_or_active() && !ws.agent_panel.transcript.is_empty()
        })
    })?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::UsageUpdated(crate::agent::protocol::AgentUsage {
                    input: 1200,
                    output: 300,
                    thought_tokens: 0,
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

    // 1. Hover opens usage card while usage_popover_open == false, and closes on mouse leave.
    let hover_delay =
        visual.update(|_, cx| gpui_component::tooltip::TooltipDefaults::global(cx).show_delay());
    visual.simulate_mouse_move(usage_ring.center(), None, Modifiers::default());
    visual
        .executor()
        .advance_clock(hover_delay + Duration::from_millis(50));
    wait(visual, "hover usage popover visible", |visual| {
        visual.debug_bounds("agent-usage-popover").is_some()
    })?;
    visual.update(|_, cx| {
        assert!(!workspace.read(cx).agent_panel.usage_popover_open);
    });
    visual.simulate_mouse_move(point(px(10.), px(10.)), None, Modifiers::default());
    visual.executor().advance_clock(Duration::from_secs(1));
    wait(visual, "hover usage popover dismissed", |visual| {
        visual.debug_bounds("agent-usage-popover").is_none()
    })?;

    // 2. Click pins popover open even after moving mouse away, then compact button triggers compact and closes.
    let usage_ring = visual.debug_bounds("agent-usage-pill").unwrap();
    visual.simulate_click(usage_ring.center(), Modifiers::none());
    wait(visual, "click-pinned usage popover open", |visual| {
        visual.debug_bounds("agent-usage-popover").is_some()
            && visual.debug_bounds("agent-compact-button").is_some()
            && visual.update(|_, cx| workspace.read(cx).agent_panel.usage_popover_open)
    })?;
    visual.simulate_mouse_move(point(px(10.), px(10.)), None, Modifiers::default());
    visual.executor().advance_clock(Duration::from_secs(1));
    frame(visual);
    assert!(
        visual.debug_bounds("agent-usage-popover").is_some(),
        "click-pinned popover must stay open without hover"
    );
    visual.update(|_, cx| {
        assert!(workspace.read(cx).agent_panel.usage_popover_open);
    });

    let compact_btn = visual.debug_bounds("agent-compact-button").unwrap();
    visual.simulate_click(compact_btn.center(), Modifiers::none());
    wait(visual, "compact closes click-pinned popover", |visual| {
        visual.debug_bounds("agent-usage-popover").is_none()
            && visual.update(|_, cx| !workspace.read(cx).agent_panel.usage_popover_open)
    })?;
    let logged = fs::read_to_string(&log_path)?;
    assert!(logged.contains("\"type\": \"compact\""));

    // 3. Re-open click-pinned popover and verify Escape closes it.
    let usage_ring = visual.debug_bounds("agent-usage-pill").unwrap();
    visual.simulate_click(usage_ring.center(), Modifiers::none());
    wait(visual, "popover reopened for escape", |visual| {
        visual.debug_bounds("agent-usage-popover").is_some()
            && visual.update(|_, cx| workspace.read(cx).agent_panel.usage_popover_open)
    })?;
    visual.simulate_keystrokes("escape");
    wait(visual, "popover dismissed on escape", |visual| {
        visual.debug_bounds("agent-usage-popover").is_none()
            && visual.update(|_, cx| !workspace.read(cx).agent_panel.usage_popover_open)
    })?;

    // 4. Re-open click-pinned popover and verify click-outside closes it.
    let usage_ring = visual.debug_bounds("agent-usage-pill").unwrap();
    visual.simulate_click(usage_ring.center(), Modifiers::none());
    wait(visual, "popover reopened for click-outside", |visual| {
        visual.debug_bounds("agent-usage-popover").is_some()
            && visual.update(|_, cx| workspace.read(cx).agent_panel.usage_popover_open)
    })?;
    visual.simulate_click(point(px(10.), px(10.)), Modifiers::none());
    wait(visual, "popover dismissed on click-outside", |visual| {
        visual.debug_bounds("agent-usage-popover").is_none()
            && visual.update(|_, cx| !workspace.read(cx).agent_panel.usage_popover_open)
    })?;

    Ok(())
}

#[test]
fn agent_panel_interaction_queue_and_no_editor_focus_theft() -> Result<()> {
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub,
        protocol::{
            AgentCapabilities, AgentSessionSnapshot, InteractionRequest, InteractionResponse,
            PermissionOption, PermissionOptionKind,
        },
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("src/lib.rs"), "pub fn value() -> i32 { 1 }\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) =
        setup_workspace(&root, "[lsp]\nenabled = false\n", Some("src/lib.rs"))?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile_acp = AgentProfile {
        id: "acp".into(),
        label: "ACP".into(),
        protocol: AgentProtocol::Acp,
        command: "acp".into(),
        args: Vec::new(),
        env: Default::default(),
    };
    let driver = MockBatch2Driver::new(AgentCapabilities::default());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key,
                root.clone(),
                profile_acp,
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.attach_agent_handle(h, window, cx);
        });
    });
    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("acp-int-1".into()),
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    wait(visual, "agent panel open and idle", |visual| {
        visual.debug_bounds("agent-panel").is_some()
            && visual.update(|_, cx| {
                matches!(
                    workspace.read(cx).agent_panel.run_state,
                    AgentRunState::Idle
                )
            })
    })?;

    // Open and focus the repository editor (src/lib.rs).
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.focus_workspace_content(None, window, cx);
        });
    });
    wait(visual, "editor focused", |visual| {
        visual.update(|window, cx| {
            workspace
                .read(cx)
                .active_file()
                .is_some_and(|f| f.editor.read(cx).focus_handle(cx).is_focused(window))
        })
    })?;

    // Deliver two concurrent Permission requests.
    let make_perm = |id: &str, title: &str| InteractionRequest::Permission {
        id: id.into(),
        title: title.into(),
        detail: Some(format!("detail for {id}")),
        locations: vec!["src/lib.rs:1".into()],
        options: vec![
            PermissionOption {
                id: "allow_once".into(),
                label: "Allow once".into(),
                kind: PermissionOptionKind::AllowOnce,
            },
            PermissionOption {
                id: "reject_once".into(),
                label: "Reject".into(),
                kind: PermissionOptionKind::RejectOnce,
            },
        ],
        source_session_id: None,
        source_session_title: None,
    };
    driver.emit(AgentEvent::InteractionRequested(make_perm(
        "perm-1",
        "Approve first edit",
    )));
    driver.emit(AgentEvent::InteractionRequested(make_perm(
        "perm-2",
        "Approve second edit",
    )));

    wait(
        visual,
        "permission queue badge and options visible",
        |visual| {
            visual.debug_bounds("agent-interaction-bar").is_some()
                && visual
                    .debug_bounds("agent-interaction-queue-count")
                    .is_some()
                && visual.debug_bounds("agent-interaction-option:0").is_some()
                && visual.update(|_, cx| {
                    workspace.read(cx).agent_panel.total_pending_interactions() == 2
                })
        },
    )?;

    // Editor must keep focus (interaction_focus must NOT steal focus from editor).
    visual.update(|window, cx| {
        let ws = workspace.read(cx);
        assert!(
            ws.active_file()
                .is_some_and(|f| f.editor.read(cx).focus_handle(cx).is_focused(window)),
            "editor must retain focus when permission request arrives"
        );
        assert!(!ws.agent_panel.interaction_focus.is_focused(window));
    });

    // Click Allow once for #1 -> #2 appears immediately.
    let _ = driver.take_commands();
    let allow_btn = visual.debug_bounds("agent-interaction-option:0").unwrap();
    visual.simulate_click(allow_btn.center(), Modifiers::none());
    wait(visual, "second permission request surfaced", |visual| {
        visual
            .debug_bounds("agent-interaction-queue-count")
            .is_none()
            && visual.debug_bounds("agent-interaction-option:1").is_some()
            && visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.total_pending_interactions() == 1
                    && matches!(
                        &ws.agent_panel.pending_interaction,
                        Some(InteractionRequest::Permission { id, .. }) if id == "perm-2"
                    )
            })
    })?;
    assert!(
        driver
            .take_commands()
            .contains(&AgentCommand::RespondInteraction(
                InteractionResponse::Value {
                    id: "perm-1".into(),
                    value: "allow_once".into(),
                }
            ))
    );

    // Click Reject for #2 -> interaction bar clears cleanly.
    let reject_btn = visual.debug_bounds("agent-interaction-option:1").unwrap();
    visual.simulate_click(reject_btn.center(), Modifiers::none());
    wait(visual, "all permission requests cleared", |visual| {
        visual.debug_bounds("agent-interaction-bar").is_none()
            && visual
                .update(|_, cx| workspace.read(cx).agent_panel.total_pending_interactions() == 0)
    })?;
    assert!(
        driver
            .take_commands()
            .contains(&AgentCommand::RespondInteraction(
                InteractionResponse::Value {
                    id: "perm-2".into(),
                    value: "reject_once".into(),
                }
            ))
    );

    Ok(())
}

#[test]
fn agent_panel_preserves_draft_on_starting_and_rejected_prompt_plus_ui_polish() -> Result<()> {
    use super::{BackgroundSessionIndicator, ContextAttachment};
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, AgentSessionSummary, ProjectAgentHub,
        protocol::{AgentCapabilities, AgentSessionSnapshot},
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src/workspace/agent_panel"))?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    fs::write(root.join("src/workspace/agent_panel/mod.rs"), "// mod\n")?;
    init_git_repo(&root)?;

    let sessions_dir = fixture.path().join("pi-sessions");
    let encoded_dir = sessions_dir.join(crate::agent::discovery::encode_pi_cwd(&root));
    fs::create_dir_all(&encoded_dir)?;
    let idle_file = encoded_dir.join("2026-01-01T00-00-00_idle-del.jsonl");
    fs::write(
        &idle_file,
        format!(
            "{{\"type\":\"session\",\"version\":3,\"id\":\"idle-del\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"cwd\":{}}}\n{{\"type\":\"session_info\",\"id\":\"e1\",\"parentId\":null,\"timestamp\":\"2026-01-01T00:00:01Z\",\"name\":\"Idle Delete Me\"}}\n",
            serde_json::to_string(&root)?
        ),
    )?;
    std::thread::sleep(Duration::from_millis(25));
    let bg_file = encoded_dir.join("2026-01-02T00-00-00_sess-bg.jsonl");
    fs::write(
        &bg_file,
        format!(
            "{{\"type\":\"session\",\"version\":3,\"id\":\"sess-bg\",\"timestamp\":\"2026-01-02T00:00:00Z\",\"cwd\":{}}}\n{{\"type\":\"session_info\",\"id\":\"e1\",\"parentId\":null,\"timestamp\":\"2026-01-02T00:00:01Z\",\"name\":\"Background Running\"}}\n",
            serde_json::to_string(&root)?
        ),
    )?;
    std::thread::sleep(Duration::from_millis(25));
    let fg_file = encoded_dir.join("2026-01-03T00-00-00_sess-fg.jsonl");
    fs::write(
        &fg_file,
        format!(
            "{{\"type\":\"session\",\"version\":3,\"id\":\"sess-fg\",\"timestamp\":\"2026-01-03T00:00:00Z\",\"cwd\":{}}}\n{{\"type\":\"session_info\",\"id\":\"e1\",\"parentId\":null,\"timestamp\":\"2026-01-03T00:00:01Z\",\"name\":\"Foreground\"}}\n",
            serde_json::to_string(&root)?
        ),
    )?;

    let (app, workspace, handle) = setup_workspace(&root, "[lsp]\nenabled = false\n", None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile_pi = AgentProfile {
        id: "pi".into(),
        label: "Pi".into(),
        protocol: AgentProtocol::PiRpc,
        command: "pi".into(),
        args: Vec::new(),
        env: Default::default(),
    };
    let caps = AgentCapabilities {
        supports_session_switching: true,
        supports_steering: true,
        ..Default::default()
    };

    let bg_driver = MockBatch2Driver::new(caps.clone());
    let fg_driver = MockBatch2Driver::new(caps);
    let mut test_env = HashMap::new();
    test_env.insert(
        OsString::from("PI_CODING_AGENT_SESSION_DIR"),
        sessions_dir.as_os_str().to_os_string(),
    );

    // 1. Attach background session (streaming) and stash it, then attach foreground in Starting state.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            this.agent_panel.test_sessions_env = Some(test_env);
            this.ensure_locator_catalog_warm(window, cx);
            let h_bg = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile_pi.clone(),
                AgentEndpoint::Local,
                bg_driver.clone(),
            );
            this.attach_agent_handle(h_bg, window, cx);
        });
    });
    bg_driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("sess-bg".into()),
            session_file: Some(bg_file.clone()),
            is_streaming: true,
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    wait(visual, "bg session streaming", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .snapshot
                .session_id
                .as_deref()
                == Some("sess-bg")
                && workspace.read(cx).agent_panel.is_streaming_or_active()
        })
    })?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.stash_active_session(cx);
            this.agent_panel.reset_session_view_state(cx);
            this.agent_panel.run_state = AgentRunState::Starting;
            let h_fg = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile_pi.clone(),
                AgentEndpoint::Local,
                fg_driver.clone(),
            );
            this.attach_agent_handle(h_fg, window, cx);
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("queued while starting", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");
    wait(
        visual,
        "prompt queued in local_queued_prompts while Starting",
        |visual| {
            visual.update(|_, cx| {
                workspace.read(cx).agent_panel.local_queued_prompts == vec!["queued while starting"]
            })
        },
    )?;

    let _ = fg_driver.take_commands();
    fg_driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("sess-fg".into()),
            session_file: Some(fg_file.clone()),
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: vec![TranscriptItem::User {
            id: "u1".into(),
            text: "hi".into(),
            timestamp_ms: None,
        }],
    });
    wait(visual, "local_queued_prompts flushed on Ready", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                && ws.agent_panel.local_queued_prompts.is_empty()
        })
    })?;
    assert!(fg_driver.take_commands().iter().any(|cmd| matches!(
        cmd,
        AgentCommand::Prompt { text, .. } if text == "queued while starting"
    )));
    fg_driver.emit(AgentEvent::AgentSettled { aborted: false });
    wait(visual, "queued prompt settled", |visual| {
        visual.update(|_, cx| !workspace.read(cx).agent_panel.is_streaming_or_active())
    })?;

    // 2. PromptRejected restores draft + attachments and renders ErrorBanner with agent-error-dismiss.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.attachments.push(ContextAttachment::File {
                path: "README.md".into(),
            });
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("rejected draft", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    let send_btn = visual
        .debug_bounds("agent-send-button")
        .expect("send button rendered");
    visual.simulate_click(send_btn.center(), Modifiers::none());
    frame(visual);

    fg_driver.emit(AgentEvent::PromptRejected {
        message: "[Context File: README.md]\n\nrejected draft".into(),
        error: "Prompt rejected by mock".into(),
    });
    wait(
        visual,
        "rejected draft restored and ErrorBanner shown",
        |visual| {
            visual.debug_bounds("agent-error-banner").is_some()
                && visual.debug_bounds("agent-error-dismiss").is_some()
                && visual.update(|_, cx| {
                    let ws = workspace.read(cx);
                    ws.agent_panel.composer_input.read(cx).value().as_str() == "rejected draft"
                        && ws.agent_panel.attachments.len() == 1
                })
        },
    )?;
    let dismiss_btn = visual.debug_bounds("agent-error-dismiss").unwrap();
    visual.simulate_click(dismiss_btn.center(), Modifiers::none());
    wait(visual, "error banner dismissed", |visual| {
        visual.debug_bounds("agent-error-banner").is_none()
            && visual.update(|_, cx| workspace.read(cx).agent_panel.last_error.is_none())
    })?;

    // 3. @file fuzzy matching: @apmod matches src/workspace/agent_panel/mod.rs.
    wait(visual, "locator catalog indexed mod.rs", |visual| {
        visual.update(|_, cx| {
            catalog_has_path(
                workspace.read(cx),
                "src/workspace/agent_panel/mod.rs",
                false,
            )
        })
    })?;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.attachments.clear();
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_input("@apmod");
    wait(visual, "@apmod completion popup opens", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_some()
    })?;
    visual.simulate_keystrokes("tab");
    wait(
        visual,
        "@apmod accepted src/workspace/agent_panel/mod.rs",
        |visual| {
            visual.debug_bounds("agent-at-completion-popup").is_none()
                && visual.update(|_, cx| {
                    let ws = workspace.read(cx);
                    ws.agent_panel.composer_input.read(cx).value().as_str()
                        == "src/workspace/agent_panel/mod.rs "
                        && ws.agent_panel.attachments.is_empty()
                })
        },
    )?;

    // 4. Session picker clears stale filter on open, shows background status, and delete button deletes idle Pi session.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.sessions = vec![
                AgentSessionSummary {
                    id: "sess-fg".into(),
                    path: fg_file.clone(),
                    cwd: root.clone(),
                    title: "Foreground".into(),
                    updated_at_ms: 300,
                    message_count: 1,
                    worktree_name: None,
                    is_main_worktree: true,
                },
                AgentSessionSummary {
                    id: "sess-bg".into(),
                    path: bg_file.clone(),
                    cwd: root.clone(),
                    title: "Background Running".into(),
                    updated_at_ms: 200,
                    message_count: 1,
                    worktree_name: None,
                    is_main_worktree: true,
                },
                AgentSessionSummary {
                    id: "idle-del".into(),
                    path: idle_file.clone(),
                    cwd: root.clone(),
                    title: "Idle Delete Me".into(),
                    updated_at_ms: 100,
                    message_count: 1,
                    worktree_name: None,
                    is_main_worktree: true,
                },
            ];
            this.agent_panel.session_filter.update(cx, |input, cx| {
                input.set_value("stale filter", window, cx);
            });
            assert_eq!(
                this.background_session_status("pi", &this.agent_panel.sessions[1]),
                Some(BackgroundSessionIndicator::Running)
            );
            this.set_agent_session_picker_open(true, window, cx);
        });
    });
    wait(
        visual,
        "session picker open with cleared filter and delete button",
        |visual| {
            visual.debug_bounds("agent-session-picker").is_some()
                && visual.debug_bounds("agent-session-row:sess-bg").is_some()
                && visual.debug_bounds("agent-session-row:idle-del").is_some()
                && visual.update(|_, cx| {
                    workspace
                        .read(cx)
                        .agent_panel
                        .session_filter
                        .read(cx)
                        .value()
                        .is_empty()
                })
        },
    )?;
    let bg_idx = visual.update(|_, cx| {
        workspace
            .read(cx)
            .agent_panel
            .sessions
            .iter()
            .position(|s| s.id == "sess-bg")
            .unwrap()
    });
    let del_idx = visual.update(|_, cx| {
        workspace
            .read(cx)
            .agent_panel
            .sessions
            .iter()
            .position(|s| s.id == "idle-del")
            .unwrap()
    });
    assert!(
        visual
            .debug_bounds(session_delete_selector(bg_idx))
            .is_none(),
        "streaming background session must not expose delete button"
    );
    let del_btn = visual
        .debug_bounds(session_delete_selector(del_idx))
        .expect("idle session delete button rendered");
    visual.simulate_click(del_btn.center(), Modifiers::none());
    wait(visual, "inline delete confirmation armed", |visual| {
        visual
            .debug_bounds(session_delete_confirm_selector(del_idx))
            .is_some()
    })?;
    assert!(
        idle_file.exists(),
        "first delete click must only arm inline confirmation"
    );

    let confirm_btn = visual
        .debug_bounds(session_delete_confirm_selector(del_idx))
        .expect("idle session confirm delete button rendered");
    visual.simulate_click(confirm_btn.center(), Modifiers::none());
    wait(
        visual,
        "idle session deleted via two-click picker confirm",
        |visual| {
            !idle_file.exists()
                && visual.update(|_, cx| {
                    !workspace
                        .read(cx)
                        .agent_panel
                        .sessions
                        .iter()
                        .any(|s| s.id == "idle-del")
                })
        },
    )?;

    Ok(())
}

#[test]
fn agent_panel_acp_compaction_and_interrupted_compaction_settles_spinner_and_allows_edit()
-> Result<()> {
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub,
        protocol::{
            AgentCapabilities, AgentCommandInfo, AgentSessionSnapshot, AgentUsage, ForkMessage,
        },
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        None,
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile_acp = AgentProfile {
        id: "acp".into(),
        label: "ACP".into(),
        protocol: AgentProtocol::Acp,
        command: "acp".into(),
        args: Vec::new(),
        env: Default::default(),
    };

    let driver = MockBatch2Driver::new(AgentCapabilities {
        supports_model_selection: true,
        supports_session_switching: true,
        supports_fork: true,
        supports_in_place_rewind: true,
        ..Default::default()
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile_acp.clone(),
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.attach_agent_handle(h, window, cx);
        });
    });

    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("acp-compact-1".into()),
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: vec![
            TranscriptItem::User {
                id: "u0".into(),
                text: "Initial question".into(),
                timestamp_ms: None,
            },
            TranscriptItem::Assistant {
                id: "a0".into(),
                blocks: vec![AssistantBlock::Text {
                    text: "Initial answer".into(),
                }],
                model: None,
                provider: None,
                usage: None,
                stop_reason: Some("end_turn".into()),
                error_message: None,
                streaming: false,
                timestamp_ms: None,
                duration_ms: None,
            },
        ],
    });
    driver.emit(AgentEvent::ForkMessagesUpdated(vec![ForkMessage {
        entry_id: "acp-turn-0".into(),
        text: "Initial question".into(),
    }]));
    wait(visual, "initial ACP turn ready", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                && ws.agent_panel.transcript.len() == 2
        }) && visual.debug_bounds("agent-user-edit:0").is_some()
    })?;

    driver.emit(AgentEvent::AvailableCommandsUpdated(vec![
        AgentCommandInfo {
            name: "compact".into(),
            description: "Summarize conversation".into(),
            input_hint: None,
            is_skill: false,
        },
    ]));
    driver.emit(AgentEvent::CapabilitiesUpdated(AgentCapabilities {
        supports_model_selection: true,
        supports_session_switching: true,
        supports_fork: true,
        supports_in_place_rewind: true,
        supports_compaction: true,
        ..Default::default()
    }));
    driver.emit(AgentEvent::UsageUpdated(AgentUsage {
        input: 1200,
        output: 400,
        total_tokens: 1600,
        context_tokens: Some(45_000),
        context_window: Some(200_000),
        context_percent: Some(22.5),
        ..Default::default()
    }));
    wait(
        visual,
        "usage pill and compaction capability active",
        |visual| {
            visual.debug_bounds("agent-usage-pill").is_some()
                && visual.update(|_, cx| {
                    workspace
                        .read(cx)
                        .agent_panel
                        .capabilities
                        .supports_compaction
                })
        },
    )?;

    // Click usage pill -> agent-compact-button is shown; dismiss popover, then trigger /compact via slash completion.
    let usage_pill = visual.debug_bounds("agent-usage-pill").unwrap();
    visual.simulate_click(usage_pill.center(), Modifiers::none());
    wait(visual, "usage popover shows compact button", |visual| {
        visual.debug_bounds("agent-usage-popover").is_some()
            && visual.debug_bounds("agent-compact-button").is_some()
    })?;
    visual.simulate_keystrokes("escape");
    wait(visual, "usage popover closed", |visual| {
        visual.debug_bounds("agent-usage-popover").is_none()
    })?;

    let _ = driver.take_commands();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_input("/compact");
    wait(visual, "/compact completion popup open", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_some()
    })?;
    visual.simulate_keystrokes("tab");
    wait(visual, "/compact completion accepted and sent", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_none()
            && driver.take_commands().into_iter().any(|cmd| {
                matches!(
                    cmd,
                    AgentCommand::Compact {
                        custom_instructions: None
                    }
                )
            })
    })?;

    // Simulate compaction lifecycle starting with a Running tool call, then aborting.
    driver.emit(AgentEvent::CompactionStarted {
        reason: "manual".into(),
    });
    driver.emit(AgentEvent::RunStateChanged(AgentRunState::Compacting));
    driver.emit(AgentEvent::MessageStarted {
        item: TranscriptItem::User {
            id: "u-compact".into(),
            text: "/compact".into(),
            timestamp_ms: None,
        },
    });
    driver.emit(AgentEvent::MessageStarted {
        item: TranscriptItem::Assistant {
            id: "a-compact".into(),
            blocks: vec![AssistantBlock::ToolCall {
                id: "compact-tc".into(),
                name: "Compact conversation".into(),
                arguments: serde_json::json!({}),
                arguments_raw: String::new(),
                status: ToolCallStatus::Running,
                partial_output: None,
                output: None,
                is_error: false,
                duration_ms: None,
                repo_paths: Vec::new(),
            }],
            model: None,
            provider: None,
            usage: None,
            stop_reason: None,
            error_message: None,
            streaming: true,
            timestamp_ms: None,
            duration_ms: None,
        },
    });
    wait(
        visual,
        "compaction running with spinner tool call",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.is_streaming_or_active()
                    && matches!(ws.agent_panel.run_state, AgentRunState::Compacting)
                    && ws.agent_panel.transcript.len() == 4
            })
        },
    )?;

    driver.emit(AgentEvent::MessageEnded {
        item: TranscriptItem::Assistant {
            id: "a-compact".into(),
            blocks: vec![AssistantBlock::ToolCall {
                id: "compact-tc".into(),
                name: "Compact conversation".into(),
                arguments: serde_json::json!({}),
                arguments_raw: String::new(),
                status: ToolCallStatus::Error,
                partial_output: None,
                output: Some("Cancelled".into()),
                is_error: true,
                duration_ms: None,
                repo_paths: Vec::new(),
            }],
            model: None,
            provider: None,
            usage: None,
            stop_reason: Some("aborted".into()),
            error_message: None,
            streaming: false,
            timestamp_ms: None,
            duration_ms: None,
        },
    });
    driver.emit(AgentEvent::CompactionEnded {
        reason: "manual".into(),
        summary: None,
        aborted: true,
        will_retry: false,
        error_message: None,
    });
    driver.emit(AgentEvent::AgentSettled { aborted: true });
    driver.emit(AgentEvent::RunStateChanged(AgentRunState::Idle));
    driver.emit(AgentEvent::ForkMessagesUpdated(vec![
        ForkMessage {
            entry_id: "acp-turn-0".into(),
            text: "Initial question".into(),
        },
        ForkMessage {
            entry_id: "acp-turn-1".into(),
            text: "/compact".into(),
        },
    ]));
    wait(
        visual,
        "interrupted compaction settled and tool call marked Error",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                !ws.agent_panel.is_streaming_or_active()
                    && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                    && !ws.agent_panel.abort_in_flight
                    && ws.agent_panel.transcript.iter().any(|item| {
                        matches!(
                            item,
                            TranscriptItem::Assistant { blocks, .. }
                            if blocks.iter().any(|b| matches!(
                                b,
                                AssistantBlock::ToolCall {
                                    id,
                                    status: ToolCallStatus::Error,
                                    ..
                                } if id == "compact-tc"
                            ))
                        )
                    })
            }) && visual.debug_bounds("agent-user-edit:2").is_some()
        },
    )?;

    let edit_compact = visual.debug_bounds("agent-user-edit:2").unwrap();
    visual.simulate_click(edit_compact.center(), Modifiers::none());
    wait(
        visual,
        "interrupted compaction turn can enter edit mode",
        |visual| {
            visual.debug_bounds("agent-edit-mode-banner").is_some()
                && visual.update(|_, cx| {
                    let ws = workspace.read(cx);
                    ws.agent_panel.pending_edit.is_some()
                        && ws.agent_panel.composer_input.read(cx).value().as_str() == "/compact"
                })
        },
    )?;

    Ok(())
}

#[test]
fn agent_panel_occupied_codex_session_enters_read_only_mode_and_empty_error_banner_visible()
-> Result<()> {
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub,
        protocol::{AgentCapabilities, AgentSessionSnapshot, AgentUsage},
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"codex\"\n[agent.profiles.codex]\nlabel = \"Codex\"\nprotocol = \"acp\"\ncommand = \"codex-acp\"\n",
        None,
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile_codex = AgentProfile {
        id: "codex".into(),
        label: "Codex".into(),
        protocol: AgentProtocol::Acp,
        command: "codex-acp".into(),
        args: Vec::new(),
        env: Default::default(),
    };

    let driver = MockBatch2Driver::new(AgentCapabilities {
        supports_session_switching: true,
        supports_session_read: true,
        supports_session_fork: true,
        supports_session_close: true,
        ..Default::default()
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile_codex.clone(),
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.attach_agent_handle(h, window, cx);
        });
    });

    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("codex-empty-1".into()),
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    wait(visual, "empty codex session ready", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.active_handle.is_some()
                && ws.agent_panel.transcript.is_empty()
                && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
        })
    })?;

    // Empty session still displays error banner and dismiss button on SwitchSessionAborted.
    driver.emit(AgentEvent::SwitchSessionAborted {
        error: Some("corrupt session".into()),
    });
    wait(
        visual,
        "error banner visible on empty transcript",
        |visual| {
            visual.debug_bounds("agent-error-banner").is_some()
                && visual.debug_bounds("agent-error-dismiss").is_some()
                && visual.update(|_, cx| workspace.read(cx).agent_panel.transcript.is_empty())
        },
    )?;
    let dismiss_btn = visual.debug_bounds("agent-error-dismiss").unwrap();
    visual.simulate_click(dismiss_btn.center(), Modifiers::none());
    wait(visual, "error banner dismissed", |visual| {
        visual.debug_bounds("agent-error-banner").is_none()
            && visual.update(|_, cx| workspace.read(cx).agent_panel.last_error.is_none())
    })?;

    // Switch to occupied-codex-1 -> SessionOccupied -> ReadSession -> SessionReadOnlyLoaded.
    let _ = driver.take_commands();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.switch_agent_session(PathBuf::from("occupied-codex-1"), window, cx);
        });
    });
    wait(visual, "SwitchSession command sent", |_| {
        driver.take_commands().into_iter().any(|cmd| {
            matches!(
                cmd,
                AgentCommand::SwitchSession { path } if path == PathBuf::from("occupied-codex-1")
            )
        })
    })?;

    driver.emit(AgentEvent::SessionOccupied {
        session_id: "occupied-codex-1".into(),
        message: "In use by Codex app".into(),
        can_read: true,
    });
    wait(
        visual,
        "read-only mode entered and ReadSession dispatched",
        |visual| {
            visual.update(|_, cx| workspace.read(cx).agent_panel.read_only_session.is_some())
                && driver.take_commands().into_iter().any(|cmd| {
                    matches!(
                        cmd,
                        AgentCommand::ReadSession { session_id } if session_id == "occupied-codex-1"
                    )
                })
        },
    )?;

    driver.emit(AgentEvent::SessionReadOnlyLoaded {
        session_id: "occupied-codex-1".into(),
        title: Some("Codex Read-Only Title".into()),
        messages: vec![
            TranscriptItem::User {
                id: "ro-u1".into(),
                text: "Check status".into(),
                timestamp_ms: None,
            },
            TranscriptItem::Assistant {
                id: "ro-a1".into(),
                blocks: vec![AssistantBlock::Text {
                    text: "All good".into(),
                }],
                model: None,
                provider: None,
                usage: None,
                stop_reason: Some("end_turn".into()),
                error_message: None,
                streaming: false,
                timestamp_ms: None,
                duration_ms: None,
            },
        ],
        usage: Some(AgentUsage {
            input: 500,
            output: 200,
            total_tokens: 700,
            context_tokens: Some(700),
            context_window: Some(200_000),
            context_percent: Some(0.35),
            ..Default::default()
        }),
    });
    wait(
        visual,
        "readonly banner, controls, title, and transcript rendered",
        |visual| {
            visual.debug_bounds("agent-readonly-banner").is_some()
                && visual.debug_bounds("agent-readonly-retry").is_some()
                && visual.debug_bounds("agent-readonly-refresh").is_some()
                && visual.debug_bounds("agent-readonly-fork").is_some()
                && visual.update(|_, cx| {
                    let ws = workspace.read(cx);
                    ws.agent_panel.transcript.len() == 2
                        && ws.agent_panel.snapshot.session_name.as_deref()
                            == Some("Codex Read-Only Title")
                        && ws.agent_panel.usage.is_some()
                })
        },
    )?;

    // Disabled composer ignores input and send button never dispatches AgentCommand::Prompt in read-only mode.
    let _ = driver.take_commands();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_input("blocked in readonly");
    frame(visual);
    visual.update(|_, cx| {
        assert!(
            workspace
                .read(cx)
                .agent_panel
                .composer_input
                .read(cx)
                .value()
                .is_empty(),
            "disabled readonly composer must ignore typed input"
        );
    });
    let send_btn = visual.debug_bounds("agent-send-button").unwrap();
    visual.simulate_click(send_btn.center(), Modifiers::none());
    frame(visual);
    assert!(
        !driver
            .take_commands()
            .into_iter()
            .any(|cmd| matches!(cmd, AgentCommand::Prompt { .. })),
        "read-only mode must not send AgentCommand::Prompt"
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("blocked in readonly", window, cx);
            });
        });
    });
    frame(visual);
    let send_btn = visual.debug_bounds("agent-send-button").unwrap();
    visual.simulate_click(send_btn.center(), Modifiers::none());
    frame(visual);
    assert!(
        !driver
            .take_commands()
            .into_iter()
            .any(|cmd| matches!(cmd, AgentCommand::Prompt { .. })),
        "disabled send button in read-only mode must not send AgentCommand::Prompt even with text"
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
        });
    });
    frame(visual);

    // Refresh button sends ReadSession again.
    let refresh_btn = visual.debug_bounds("agent-readonly-refresh").unwrap();
    visual.simulate_click(refresh_btn.center(), Modifiers::none());
    wait(visual, "readonly refresh sent ReadSession", |_| {
        driver.take_commands().into_iter().any(|cmd| {
            matches!(
                cmd,
                AgentCommand::ReadSession { session_id } if session_id == "occupied-codex-1"
            )
        })
    })?;
    driver.emit(AgentEvent::SessionReadOnlyLoaded {
        session_id: "occupied-codex-1".into(),
        title: Some("Codex Read-Only Title".into()),
        messages: vec![
            TranscriptItem::User {
                id: "ro-u1".into(),
                text: "Check status".into(),
                timestamp_ms: None,
            },
            TranscriptItem::Assistant {
                id: "ro-a1".into(),
                blocks: vec![AssistantBlock::Text {
                    text: "All good".into(),
                }],
                model: None,
                provider: None,
                usage: None,
                stop_reason: Some("end_turn".into()),
                error_message: None,
                streaming: false,
                timestamp_ms: None,
                duration_ms: None,
            },
        ],
        usage: None,
    });
    wait(visual, "readonly refresh settled", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .read_only_session
                .as_ref()
                .is_some_and(|ro| !ro.refreshing)
        })
    })?;

    // Retry button triggers SwitchSession and clears read-only mode on Ready.
    let retry_btn = visual.debug_bounds("agent-readonly-retry").unwrap();
    visual.simulate_click(retry_btn.center(), Modifiers::none());
    wait(visual, "readonly retry sent SwitchSession", |_| {
        driver.take_commands().into_iter().any(|cmd| {
            matches!(
                cmd,
                AgentCommand::SwitchSession { path } if path == PathBuf::from("occupied-codex-1")
            )
        })
    })?;
    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("occupied-codex-1".into()),
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    wait(
        visual,
        "readonly cleared after retry takeover Ready",
        |visual| {
            visual.debug_bounds("agent-readonly-banner").is_none()
                && visual.update(|_, cx| workspace.read(cx).agent_panel.read_only_session.is_none())
        },
    )?;

    // Re-enter occupied read-only and click Fork -> sends ForkSession.
    driver.emit(AgentEvent::SessionOccupied {
        session_id: "occupied-codex-1".into(),
        message: "In use by Codex app".into(),
        can_read: true,
    });
    wait(visual, "re-entered occupied read-only", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.read_only_session.is_some())
            && visual.debug_bounds("agent-readonly-fork").is_some()
    })?;
    let _ = driver.take_commands();
    let fork_btn = visual.debug_bounds("agent-readonly-fork").unwrap();
    visual.simulate_click(fork_btn.center(), Modifiers::none());
    wait(visual, "readonly fork sent ForkSession", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.read_only_session.is_none())
            && driver
                .take_commands()
                .into_iter()
                .any(|cmd| matches!(cmd, AgentCommand::ForkSession))
    })?;

    Ok(())
}

#[test]
fn agent_panel_acp_session_stays_alive_across_switch_even_with_supports_session_close() -> Result<()>
{
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub,
        protocol::{AgentCapabilities, AgentSessionSnapshot},
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let pi_log = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &pi_log, &root)?;
    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"codex\"\n[agent.profiles.codex]\nlabel = \"Codex\"\nprotocol = \"acp\"\ncommand = \"codex-acp\"\n[agent.profiles.pi]\nlabel = \"Pi\"\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
        mock_pi.to_string_lossy()
    );
    let (app, workspace, handle) = setup_workspace(&root, &config_toml, None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile_codex = AgentProfile {
        id: "codex".into(),
        label: "Codex".into(),
        protocol: AgentProtocol::Acp,
        command: "codex-acp".into(),
        args: Vec::new(),
        env: Default::default(),
    };

    let idle_driver = MockBatch2Driver::new(AgentCapabilities {
        supports_session_switching: true,
        supports_session_close: true,
        ..Default::default()
    });
    let idle_handle_id = visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile_codex.clone(),
                AgentEndpoint::Local,
                idle_driver.clone(),
            );
            this.attach_agent_handle(h.clone(), window, cx);
            h.id
        })
    });

    idle_driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("codex-idle-1".into()),
            is_streaming: false,
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: vec![TranscriptItem::User {
            id: "u1".into(),
            text: "Idle turn".into(),
            timestamp_ms: None,
        }],
    });
    wait(visual, "idle codex session ready", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.snapshot.session_id.as_deref() == Some("codex-idle-1")
                && !ws.agent_panel.is_streaming_or_active()
        })
    })?;
    let _ = idle_driver.take_commands();

    // Switching away from an idle Codex session with non-empty transcript keeps it alive in background_sessions.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("codex draft", window, cx);
            });
            this.select_agent_profile("pi".into(), window, cx);
        });
    });
    wait(
        visual,
        "switched to pi profile while idle codex kept alive",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.active_agent_profile().id == "pi"
                    && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
            })
        },
    )?;

    let idle_cmds = idle_driver.take_commands();
    assert!(
        !idle_cmds.iter().any(|cmd| matches!(
            cmd,
            AgentCommand::CloseSession { .. } | AgentCommand::Shutdown
        )),
        "idle codex session must stay alive without CloseSession or Shutdown: {idle_cmds:?}"
    );
    visual.update(|_, cx| {
        assert!(
            workspace
                .read(cx)
                .agent_panel
                .background_sessions
                .contains_key(&idle_handle_id),
            "idle session with supports_session_close must stay in background_sessions"
        );
    });

    // Switching back to codex immediately restores the live idle session and draft.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.select_agent_profile("codex".into(), window, cx);
        });
    });
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert_eq!(ws.active_agent_profile().id, "codex");
        assert_eq!(
            ws.agent_panel.active_handle.as_ref().map(|h| h.id),
            Some(idle_handle_id)
        );
        assert_eq!(
            ws.agent_panel.snapshot.session_id.as_deref(),
            Some("codex-idle-1")
        );
        assert_eq!(
            ws.agent_panel.composer_input.read(cx).value().as_str(),
            "codex draft"
        );
        assert!(
            !ws.agent_panel
                .background_sessions
                .contains_key(&idle_handle_id)
        );
    });

    // Streaming Codex session with supports_session_close == true also stays alive without CloseSession or Shutdown.
    let stream_driver = MockBatch2Driver::new(AgentCapabilities {
        supports_session_switching: true,
        supports_session_close: true,
        ..Default::default()
    });
    let stream_handle_id = visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
            this.agent_panel.reset_session_view_state(cx);
            if let Some(old) = this.agent_panel.active_handle.take() {
                this.agent_panel.event_task = gpui::Task::ready(());
                _ = old.driver.send(AgentCommand::Shutdown);
                this.agent_panel.hub.remove(old.id);
            }
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile_codex.clone(),
                AgentEndpoint::Local,
                stream_driver.clone(),
            );
            this.attach_agent_handle(h.clone(), window, cx);
            h.id
        })
    });

    stream_driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("codex-stream-1".into()),
            is_streaming: true,
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: vec![TranscriptItem::User {
            id: "u2".into(),
            text: "Streaming turn".into(),
            timestamp_ms: None,
        }],
    });
    wait(visual, "streaming codex session active", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.snapshot.session_id.as_deref() == Some("codex-stream-1")
                && ws.agent_panel.is_streaming_or_active()
        })
    })?;
    let _ = stream_driver.take_commands();

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.select_agent_profile("pi".into(), window, cx);
        });
    });
    wait(
        visual,
        "switched away from streaming codex session to pi",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.active_agent_profile().id == "pi"
                    && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
            })
        },
    )?;

    let stream_cmds = stream_driver.take_commands();
    assert!(
        !stream_cmds.iter().any(|cmd| matches!(
            cmd,
            AgentCommand::CloseSession { .. } | AgentCommand::Shutdown
        )),
        "streaming codex session must not be closed or shut down on switch: {stream_cmds:?}"
    );
    visual.update(|_, cx| {
        assert!(
            workspace
                .read(cx)
                .agent_panel
                .background_sessions
                .contains_key(&stream_handle_id),
            "streaming codex session must remain in background_sessions"
        );
    });

    // Switching back to codex immediately restores the live streaming session.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.select_agent_profile("codex".into(), window, cx);
        });
    });
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert_eq!(ws.active_agent_profile().id, "codex");
        assert_eq!(
            ws.agent_panel.active_handle.as_ref().map(|h| h.id),
            Some(stream_handle_id)
        );
        assert_eq!(
            ws.agent_panel.snapshot.session_id.as_deref(),
            Some("codex-stream-1")
        );
        assert!(ws.agent_panel.is_streaming_or_active());
    });

    Ok(())
}

#[test]
fn agent_panel_in_place_edit_deletes_old_acp_session_and_supports_two_click_picker_delete()
-> Result<()> {
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, AgentSessionSummary, ProjectAgentHub,
        protocol::{AgentCapabilities, AgentSessionSnapshot, ForkMessage},
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        None,
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile_acp = AgentProfile {
        id: "acp".into(),
        label: "ACP".into(),
        protocol: AgentProtocol::Acp,
        command: "acp".into(),
        args: Vec::new(),
        env: Default::default(),
    };

    let driver = MockBatch2Driver::new(AgentCapabilities {
        supports_fork: true,
        supports_session_fork: true,
        supports_session_delete: true,
        supports_session_switching: true,
        ..Default::default()
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile_acp.clone(),
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.attach_agent_handle(h, window, cx);
        });
    });

    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("acp-old-1".into()),
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: vec![
            TranscriptItem::User {
                id: "u0".into(),
                text: "orig prompt".into(),
                timestamp_ms: None,
            },
            TranscriptItem::Assistant {
                id: "a0".into(),
                blocks: vec![AssistantBlock::Text {
                    text: "orig answer".into(),
                }],
                model: None,
                provider: None,
                usage: None,
                stop_reason: Some("end_turn".into()),
                error_message: None,
                streaming: false,
                timestamp_ms: None,
                duration_ms: None,
            },
        ],
    });
    driver.emit(AgentEvent::ForkMessagesUpdated(vec![ForkMessage {
        entry_id: "acp-turn-0".into(),
        text: "orig prompt".into(),
    }]));
    driver.emit(AgentEvent::SessionsListed {
        sessions: vec![
            AgentSessionSummary {
                id: "acp-old-1".into(),
                path: PathBuf::from("acp-old-1"),
                cwd: root.clone(),
                title: "Old ACP Session".into(),
                updated_at_ms: 200,
                message_count: 2,
                worktree_name: None,
                is_main_worktree: true,
            },
            AgentSessionSummary {
                id: "acp-other-2".into(),
                path: PathBuf::from("acp-other-2"),
                cwd: root.clone(),
                title: "Other ACP Session".into(),
                updated_at_ms: 100,
                message_count: 1,
                worktree_name: None,
                is_main_worktree: true,
            },
        ],
        next_cursor: None,
        append: false,
    });
    wait(visual, "acp-old-1 ready with edit button", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .snapshot
                .session_id
                .as_deref()
                == Some("acp-old-1")
        }) && visual.debug_bounds("agent-user-edit:0").is_some()
    })?;

    // Enter edit mode locally, change text, and submit -> forks, sends edited prompt, and deletes acp-old-1.
    let _ = driver.take_commands();
    let edit_btn = visual.debug_bounds("agent-user-edit:0").unwrap();
    visual.simulate_click(edit_btn.center(), Modifiers::none());
    wait(visual, "edit mode open locally", |visual| {
        visual.debug_bounds("agent-edit-mode-banner").is_some()
            && visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.pending_edit.is_some()
                    && ws.agent_panel.composer_input.read(cx).value().as_str() == "orig prompt"
            })
    })?;
    assert!(
        !driver
            .take_commands()
            .into_iter()
            .any(|cmd| matches!(cmd, AgentCommand::Fork { .. })),
        "entering edit mode must not fork before submit"
    );

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("edited prompt", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");
    wait(visual, "Fork command sent for acp-turn-0", |_| {
        driver.take_commands().into_iter().any(|cmd| {
            matches!(
                cmd,
                AgentCommand::Fork { entry_id } if entry_id == "acp-turn-0"
            )
        })
    })?;

    driver.emit(AgentEvent::SessionInfoChanged {
        name: None,
        session_id: Some("acp-new-1".into()),
        session_file: None,
    });
    driver.emit(AgentEvent::Forked {
        restored_text: "orig prompt".into(),
    });
    let mut saw_prompt = false;
    let mut saw_delete = false;
    wait(
        visual,
        "edited prompt sent and old ACP session deleted",
        |visual| {
            for cmd in driver.take_commands() {
                match cmd {
                    AgentCommand::Prompt { text, .. } if text == "edited prompt" => {
                        saw_prompt = true;
                    }
                    AgentCommand::DeleteSession { path } if path == PathBuf::from("acp-old-1") => {
                        saw_delete = true;
                    }
                    _ => {}
                }
            }
            saw_prompt
                && saw_delete
                && visual.update(|_, cx| {
                    let ws = workspace.read(cx);
                    ws.agent_panel.pending_edit.is_none()
                        && ws.agent_panel.snapshot.session_id.as_deref() == Some("acp-new-1")
                })
        },
    )?;

    // Open session picker and verify two-click delete on acp-other-2.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.set_agent_session_picker_open(true, window, cx);
        });
    });
    driver.emit(AgentEvent::SessionsListed {
        sessions: vec![
            AgentSessionSummary {
                id: "acp-new-1".into(),
                path: PathBuf::from("acp-new-1"),
                cwd: root.clone(),
                title: "New ACP Session".into(),
                updated_at_ms: 300,
                message_count: 1,
                worktree_name: None,
                is_main_worktree: true,
            },
            AgentSessionSummary {
                id: "acp-other-2".into(),
                path: PathBuf::from("acp-other-2"),
                cwd: root.clone(),
                title: "Other ACP Session".into(),
                updated_at_ms: 100,
                message_count: 1,
                worktree_name: None,
                is_main_worktree: true,
            },
        ],
        next_cursor: None,
        append: false,
    });
    wait(visual, "session picker open with acp-other-2", |visual| {
        visual.debug_bounds("agent-session-picker").is_some()
            && visual
                .debug_bounds("agent-session-row:acp-other-2")
                .is_some()
    })?;
    let del_idx = visual.update(|_, cx| {
        workspace
            .read(cx)
            .agent_panel
            .sessions
            .iter()
            .position(|s| s.id == "acp-other-2")
            .unwrap()
    });
    let _ = driver.take_commands();
    let del_btn = visual
        .debug_bounds(session_delete_selector(del_idx))
        .expect("acp-other-2 delete button");
    visual.simulate_click(del_btn.center(), Modifiers::none());
    wait(
        visual,
        "inline delete confirm rendered for acp-other-2",
        |visual| {
            visual
                .debug_bounds(session_delete_confirm_selector(del_idx))
                .is_some()
        },
    )?;
    assert!(
        !driver
            .take_commands()
            .into_iter()
            .any(|cmd| matches!(cmd, AgentCommand::DeleteSession { .. })),
        "first click on delete must not send DeleteSession yet"
    );

    let confirm_btn = visual
        .debug_bounds(session_delete_confirm_selector(del_idx))
        .expect("acp-other-2 confirm delete button");
    visual.simulate_click(confirm_btn.center(), Modifiers::none());
    wait(
        visual,
        "DeleteSession sent for acp-other-2 on confirm click",
        |_| {
            driver.take_commands().into_iter().any(|cmd| {
                matches!(
                    cmd,
                    AgentCommand::DeleteSession { path } if path == PathBuf::from("acp-other-2")
                )
            })
        },
    )?;

    Ok(())
}

const TINY_TEST_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

fn attach_mock_acp_agent(
    visual: &mut VisualTestContext,
    workspace: &Entity<Workspace>,
    root: &Path,
) -> (Arc<MockBatch2Driver>, crate::agent::AgentProfile, PathBuf) {
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub,
        protocol::{AgentCapabilities, AgentSessionSnapshot},
    };

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap_or_else(|| root.to_path_buf())
    });
    let profile = AgentProfile {
        id: "acp".into(),
        label: "ACP".into(),
        protocol: AgentProtocol::Acp,
        command: "acp".into(),
        args: Vec::new(),
        env: Default::default(),
    };
    let driver = MockBatch2Driver::new(AgentCapabilities::default());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let handle = this.agent_panel.hub.insert(
                project_key.clone(),
                root.to_path_buf(),
                profile.clone(),
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.attach_agent_handle(handle, window, cx);
            this.ensure_locator_catalog_warm(window, cx);
            this.focus_agent_composer(window, cx);
        });
    });
    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot::default(),
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    (driver, profile, project_key)
}

#[test]
fn agent_panel_at_completion_cjk_email_dir_and_blur() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    fs::write(root.join("src/alpha.rs"), "pub fn alpha() {}\n")?;
    fs::write(root.join("src/lib.rs"), "pub fn answer() -> i32 { 42 }\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        Some("src/lib.rs"),
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;
    visual.update(|window, _| window.activate_window());
    let (_driver, _, _) = attach_mock_acp_agent(visual, &workspace, &root);

    wait(visual, "repo files and dirs indexed", |visual| {
        visual.update(|window, cx| {
            let ws = workspace.read(cx);
            catalog_has_path(ws, "src/alpha.rs", false)
                && catalog_has_path(ws, "src", true)
                && ws.agent_panel_focused(window, cx)
        })
    })?;

    // CJK prefix without space triggers `@` completion; accepting replaces `@` with path text without adding chip.
    visual.simulate_input("帮我看看@alp");
    wait(visual, "CJK @ completion popup open", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_some()
    })?;
    visual.simulate_keystrokes("enter");
    wait(visual, "CJK @ completion accepted (Scheme 1B)", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_none()
            && visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.composer_input.read(cx).value().as_str() == "帮我看看src/alpha.rs "
                    && ws.agent_panel.attachments.is_empty()
            })
    })?;

    // Email address must NOT trigger `@` completion.
    visual.simulate_input("user@example.com ");
    frame(visual);
    assert!(
        visual.debug_bounds("agent-at-completion-popup").is_none(),
        "email address should not open @ completion popup"
    );

    // Directory candidate appears for `@src` and accepts cleanly.
    visual.simulate_input("@src");
    wait(visual, "@src completion popup open", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_some()
            && visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .agent_panel
                    .completion
                    .as_ref()
                    .is_some_and(|c| c.trigger == super::CompletionTrigger::File)
            })
    })?;
    let has_dir = visual.update(|_, cx| {
        workspace
            .read(cx)
            .collect_agent_completion_files("src", 10, cx)
            .iter()
            .any(|(p, is_dir, _)| p == "src/" && *is_dir)
    });
    assert!(has_dir, "src/ directory candidate should be indexed");

    // Moving focus away (blur) dismisses popup while leaving `@src` intact in composer.
    visual.update(|window, cx| {
        let editor_focus = workspace
            .read(cx)
            .active_file()
            .unwrap()
            .editor
            .read(cx)
            .focus_handle(cx);
        editor_focus.focus(window, cx);
    });
    wait(visual, "completion dismissed on blur", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_none()
            && visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.completion.is_none()
                    && ws
                        .agent_panel
                        .composer_input
                        .read(cx)
                        .value()
                        .ends_with("@src")
            })
    })?;

    Ok(())
}

#[test]
fn agent_panel_drag_and_drop_tree_tab_and_external_paths() -> Result<()> {
    use gpui::{ExternalPaths, FileDropEvent, MouseMoveEvent};

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    fs::write(root.join("src/alpha.rs"), "pub fn alpha() {}\n")?;
    fs::write(root.join("src/lib.rs"), "pub fn answer() -> i32 { 42 }\n")?;
    init_git_repo(&root)?;

    let ext_png = fixture.path().join("outside-diagram.png");
    fs::write(&ext_png, TINY_TEST_PNG)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        Some("src/lib.rs"),
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;
    visual.update(|window, _| window.activate_window());
    let (_driver, _, _) = attach_mock_acp_agent(visual, &workspace, &root);

    wait(
        visual,
        "agent panel, tab, and tree row rendered",
        |visual| {
            visual.debug_bounds("agent-panel").is_some()
                && visual
                    .debug_bounds("workspace-tree-row:README.md")
                    .is_some()
                && visual.debug_bounds("select-tab:src/lib.rs").is_some()
        },
    )?;

    let agent_center = visual.debug_bounds("agent-panel").unwrap().center();

    // 1. Real mouse drag from file tree row -> Agent panel inserts path without adding File chip.
    let tree_center = visual
        .debug_bounds("workspace-tree-row:README.md")
        .unwrap()
        .center();
    visual.simulate_event(MouseDownEvent {
        position: tree_center,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 1,
        first_mouse: false,
    });
    visual.simulate_event(MouseMoveEvent {
        position: point(tree_center.x + px(12.), tree_center.y),
        pressed_button: Some(MouseButton::Left),
        modifiers: Modifiers::none(),
    });
    visual.simulate_event(MouseMoveEvent {
        position: agent_center,
        pressed_button: Some(MouseButton::Left),
        modifiers: Modifiers::none(),
    });
    visual.simulate_event(MouseUpEvent {
        position: agent_center,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 1,
    });
    wait(visual, "tree drag dropped into agent panel", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel
                .composer_input
                .read(cx)
                .value()
                .contains("README.md ")
                && ws.agent_panel.attachments.is_empty()
        })
    })?;

    // 2. Real mouse drag from editor tab -> Agent panel inserts path without adding File chip.
    let tab_center = visual
        .debug_bounds("select-tab:src/lib.rs")
        .unwrap()
        .center();
    visual.simulate_event(MouseDownEvent {
        position: tab_center,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 1,
        first_mouse: false,
    });
    visual.simulate_event(MouseMoveEvent {
        position: point(tab_center.x + px(12.), tab_center.y),
        pressed_button: Some(MouseButton::Left),
        modifiers: Modifiers::none(),
    });
    visual.simulate_event(MouseMoveEvent {
        position: agent_center,
        pressed_button: Some(MouseButton::Left),
        modifiers: Modifiers::none(),
    });
    visual.simulate_event(MouseUpEvent {
        position: agent_center,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 1,
    });
    wait(visual, "tab drag dropped into agent panel", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel
                .composer_input
                .read(cx)
                .value()
                .contains("src/lib.rs ")
                && ws.agent_panel.attachments.is_empty()
        })
    })?;

    // 3. ExternalPaths drop on local agent-panel inserts paths (including local images) without chips, and does NOT bubble to file_drop_area.
    let ext_png_display =
        crate::paths::display(&crate::repository::canonical_local_file(&ext_png)?);
    let open_files_before = visual.update(|_, cx| workspace.read(cx).files.len());
    let paths = ExternalPaths(vec![root.join("src/alpha.rs"), ext_png.clone()].into());
    visual.simulate_event(FileDropEvent::Entered {
        position: agent_center,
        paths,
    });
    visual.simulate_event(FileDropEvent::Submit {
        position: agent_center,
    });
    wait(
        visual,
        "external paths dropped onto agent panel",
        |visual| {
            visual.update(|window, cx| {
                let ws = workspace.read(cx);
                let value = ws.agent_panel.composer_input.read(cx).value();
                value.contains("src/alpha.rs ")
                    && value.contains(&format!("{ext_png_display} "))
                    && ws.agent_panel.attachments.is_empty()
                    && ws.agent_panel_focused(window, cx)
            })
        },
    )?;
    let open_files_after = visual.update(|_, cx| workspace.read(cx).files.len());
    assert_eq!(
        open_files_after, open_files_before,
        "ExternalPaths drop onto agent-panel must not bubble to file_drop_area"
    );

    Ok(())
}

#[test]
fn agent_panel_docs_view_panel_and_docs_tree_drag() -> Result<()> {
    use gpui::MouseMoveEvent;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Project Docs\n\nWelcome.\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        None,
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    // Pre-register a mock ACP handle so toggling in Docs starts immediately without spawning external CLI.
    let (_driver, _, _) = attach_mock_acp_agent(visual, &workspace, &root);
    visual.update(|window, cx| window.dispatch_action(Box::new(ToggleAgentPanel), cx));
    wait(visual, "agent closed before docs test", |visual| {
        visual.debug_bounds("agent-panel").is_none()
    })?;

    // Switch to Docs view, confirm View menu exposes ToggleAgentPanel unchecked, and open via its action.
    visual.simulate_keystrokes("ctrl-1");
    wait(visual, "docs view active", |visual| {
        visual.update(|_, cx| workspace.read(cx).view == WorkspaceView::Docs)
    })?;
    let toggle_action = visual.update(|_, cx| {
        let view_menu =
            crate::workspace::app_menu::build_app_menus_for_workspace(workspace.read(cx), cx)
                .into_iter()
                .find(|m| m.name.as_ref() == rust_i18n::t!("menu.view").as_ref())
                .expect("View menu present");
        view_menu
            .items
            .into_iter()
            .find_map(|item| match item {
                gpui::MenuItem::Action {
                    action, checked, ..
                } if action.as_any().is::<ToggleAgentPanel>() => {
                    assert!(
                        !checked,
                        "ToggleAgentPanel must start unchecked in View menu"
                    );
                    Some(action)
                }
                _ => None,
            })
            .expect("View menu must contain ToggleAgentPanel item")
    });
    visual.update(|window, cx| window.dispatch_action(toggle_action.boxed_clone(), cx));
    wait(
        visual,
        "agent panel opens inside Docs view without switching to Editor",
        |visual| {
            visual.debug_bounds("agent-panel").is_some()
                && visual
                    .debug_bounds("workspace-docs-with-inspector")
                    .is_some()
                && visual
                    .debug_bounds("workspace-tree-row:README.md")
                    .is_some()
                && visual.update(|window, cx| {
                    let ws = workspace.read(cx);
                    let checked = crate::workspace::app_menu::build_app_menus_for_workspace(ws, cx)
                        .into_iter()
                        .find(|m| m.name.as_ref() == rust_i18n::t!("menu.view").as_ref())
                        .and_then(|m| {
                            m.items.into_iter().find_map(|item| match item {
                                gpui::MenuItem::Action {
                                    action, checked, ..
                                } if action.as_any().is::<ToggleAgentPanel>() => Some(checked),
                                _ => None,
                            })
                        });
                    ws.view == WorkspaceView::Docs
                        && ws.agent_panel_open()
                        && ws.agent_panel_focused(window, cx)
                        && checked == Some(true)
                })
        },
    )?;

    // Drag a document row from Docs sidebar into Agent panel.
    let tree_center = visual
        .debug_bounds("workspace-tree-row:README.md")
        .unwrap()
        .center();
    let agent_center = visual.debug_bounds("agent-panel").unwrap().center();
    visual.simulate_event(MouseDownEvent {
        position: tree_center,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 1,
        first_mouse: false,
    });
    visual.simulate_event(MouseMoveEvent {
        position: point(tree_center.x + px(12.), tree_center.y),
        pressed_button: Some(MouseButton::Left),
        modifiers: Modifiers::none(),
    });
    visual.simulate_event(MouseMoveEvent {
        position: agent_center,
        pressed_button: Some(MouseButton::Left),
        modifiers: Modifiers::none(),
    });
    visual.simulate_event(MouseUpEvent {
        position: agent_center,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 1,
    });
    wait(visual, "docs tree row dropped into agent panel", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.view == WorkspaceView::Docs
                && ws
                    .agent_panel
                    .composer_input
                    .read(cx)
                    .value()
                    .contains("README.md ")
                && ws.agent_panel.attachments.is_empty()
        })
    })?;

    Ok(())
}

#[test]
fn agent_panel_git_view_panel_tree_drag_and_vim_navigation() -> Result<()> {
    use gpui::MouseMoveEvent;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("README.md"), "# Project Docs\n")?;
    fs::write(root.join("src/lib.rs"), "pub fn value() -> i32 { 1 }\n")?;
    init_git_repo(&root)?;
    fs::write(root.join("README.md"), "# Project Docs\n\nUpdated.\n")?;
    fs::write(root.join("src/lib.rs"), "pub fn value() -> i32 { 2 }\n")?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[keyboard]\nvim_mode = true\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        None,
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    visual.simulate_resize(size(px(1440.), px(720.)));
    let visual = &mut visual;

    let (_driver, _, _) = attach_mock_acp_agent(visual, &workspace, &root);
    visual.update(|window, cx| window.dispatch_action(Box::new(ToggleAgentPanel), cx));
    wait(visual, "agent closed before git test", |visual| {
        visual.debug_bounds("agent-panel").is_none()
    })?;

    // Switch to Git view and wait for the worktree tree rows to appear.
    visual.simulate_keystrokes("ctrl-3");
    wait(visual, "git view and tree rows ready", |visual| {
        visual.debug_bounds("git-tree-row:folder:src").is_some()
            && visual
                .debug_bounds("git-tree-row:file:src/lib.rs")
                .is_some()
            && visual.update(|_, cx| workspace.read(cx).view == WorkspaceView::Git)
    })?;
    let git_full_width = visual
        .debug_bounds("file-drop-content")
        .expect("git file-drop-content bounds present")
        .size
        .width;

    // Confirm View menu exposes ToggleAgentPanel unchecked, and open via its action.
    let toggle_action = visual.update(|_, cx| {
        let view_menu =
            crate::workspace::app_menu::build_app_menus_for_workspace(workspace.read(cx), cx)
                .into_iter()
                .find(|m| m.name.as_ref() == rust_i18n::t!("menu.view").as_ref())
                .expect("View menu present");
        view_menu
            .items
            .into_iter()
            .find_map(|item| match item {
                gpui::MenuItem::Action {
                    action, checked, ..
                } if action.as_any().is::<ToggleAgentPanel>() => {
                    assert!(
                        !checked,
                        "ToggleAgentPanel must start unchecked in View menu"
                    );
                    Some(action)
                }
                _ => None,
            })
            .expect("View menu must contain ToggleAgentPanel item")
    });
    visual.update(|window, cx| window.dispatch_action(toggle_action.boxed_clone(), cx));
    wait(
        visual,
        "agent panel opens inside Git view without switching to Editor",
        |visual| {
            visual.debug_bounds("agent-panel").is_some()
                && visual
                    .debug_bounds("workspace-git-with-inspector")
                    .is_some()
                && visual
                    .debug_bounds("git-tree-row:file:src/lib.rs")
                    .is_some()
                && visual.update(|window, cx| {
                    let ws = workspace.read(cx);
                    let checked = crate::workspace::app_menu::build_app_menus_for_workspace(ws, cx)
                        .into_iter()
                        .find(|m| m.name.as_ref() == rust_i18n::t!("menu.view").as_ref())
                        .and_then(|m| {
                            m.items.into_iter().find_map(|item| match item {
                                gpui::MenuItem::Action {
                                    action, checked, ..
                                } if action.as_any().is::<ToggleAgentPanel>() => Some(checked),
                                _ => None,
                            })
                        });
                    ws.view == WorkspaceView::Git
                        && ws.agent_panel_open()
                        && ws.agent_panel_focused(window, cx)
                        && checked == Some(true)
                })
        },
    )?;

    let git_narrow_width = visual
        .debug_bounds("file-drop-content")
        .expect("git file-drop-content bounds present with agent panel")
        .size
        .width;
    assert!(
        git_narrow_width < git_full_width,
        "git file-drop-content width must shrink when Agent panel opens ({git_narrow_width:?} < {git_full_width:?})"
    );

    // 1. Drag a file row from Git's changed-files tree into Agent panel.
    let file_center = visual
        .debug_bounds("git-tree-row:file:src/lib.rs")
        .unwrap()
        .center();
    let agent_center = visual.debug_bounds("agent-panel").unwrap().center();
    visual.simulate_event(MouseDownEvent {
        position: file_center,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 1,
        first_mouse: false,
    });
    visual.simulate_event(MouseMoveEvent {
        position: point(file_center.x + px(12.), file_center.y),
        pressed_button: Some(MouseButton::Left),
        modifiers: Modifiers::none(),
    });
    visual.simulate_event(MouseMoveEvent {
        position: agent_center,
        pressed_button: Some(MouseButton::Left),
        modifiers: Modifiers::none(),
    });
    visual.simulate_event(MouseUpEvent {
        position: agent_center,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 1,
    });
    wait(visual, "git tree file dropped into agent panel", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.view == WorkspaceView::Git
                && ws
                    .agent_panel
                    .composer_input
                    .read(cx)
                    .value()
                    .contains("src/lib.rs ")
                && ws.agent_panel.attachments.is_empty()
        })
    })?;

    // 2. Drag a folder row from Git's changed-files tree into Agent panel.
    let folder_center = visual
        .debug_bounds("git-tree-row:folder:src")
        .unwrap()
        .center();
    let agent_center = visual.debug_bounds("agent-panel").unwrap().center();
    visual.simulate_event(MouseDownEvent {
        position: folder_center,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 1,
        first_mouse: false,
    });
    visual.simulate_event(MouseMoveEvent {
        position: point(folder_center.x + px(12.), folder_center.y),
        pressed_button: Some(MouseButton::Left),
        modifiers: Modifiers::none(),
    });
    visual.simulate_event(MouseMoveEvent {
        position: agent_center,
        pressed_button: Some(MouseButton::Left),
        modifiers: Modifiers::none(),
    });
    visual.simulate_event(MouseUpEvent {
        position: agent_center,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 1,
    });
    wait(
        visual,
        "git tree folder dropped into agent panel",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.view == WorkspaceView::Git
                    && ws
                        .agent_panel
                        .composer_input
                        .read(cx)
                        .value()
                        .contains("src/ ")
                    && ws.agent_panel.attachments.is_empty()
            })
        },
    )?;

    // 3. Vim Ctrl+h moves focus from Agent panel back to Git's rightmost pane (tree), and Ctrl+l returns.
    visual.simulate_keystrokes("ctrl-h");
    wait(
        visual,
        "ctrl-h moves focus from agent panel back to git panel",
        |visual| {
            visual.update(|window, cx| {
                let ws = workspace.read(cx);
                ws.view == WorkspaceView::Git
                    && !ws.agent_panel_focused(window, cx)
                    && ws
                        .git
                        .as_ref()
                        .is_some_and(|panel| panel.read(cx).vim_focused(window, cx))
            })
        },
    )?;
    visual.simulate_keystrokes("ctrl-l");
    wait(
        visual,
        "ctrl-l moves focus from git rightmost pane back to agent panel",
        |visual| {
            visual.update(|window, cx| {
                let ws = workspace.read(cx);
                ws.view == WorkspaceView::Git && ws.agent_panel_focused(window, cx)
            })
        },
    )?;

    // 4. Ctrl+k moves focus to transcript and Ctrl+Left widens the Agent panel inside Git view.
    let initial_width = visual.update(|window, cx| workspace.read(cx).agent_rail_width(window));
    visual.simulate_keystrokes("ctrl-k");
    visual.simulate_keystrokes("ctrl-left");
    wait(
        visual,
        "ctrl-left widens agent panel while staying on git view",
        |visual| {
            visual.update(|window, cx| {
                let ws = workspace.read(cx);
                ws.view == WorkspaceView::Git && ws.agent_rail_width(window) > initial_width
            })
        },
    )?;

    // 5. attach_path_to_agent from Git view keeps WorkspaceView::Git active.
    visual.update(|window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.attach_path_to_agent(Path::new("README.md"), true, window, cx);
        });
    });
    wait(
        visual,
        "attach_path_to_agent adds attachment while staying on git view",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.view == WorkspaceView::Git
                    && ws
                        .agent_panel
                        .attachments
                        .contains(&super::ContextAttachment::File {
                            path: "README.md".into(),
                        })
            })
        },
    )?;

    // 6. Toggling via View menu action closes Agent panel and restores focus to GitPanel.
    visual.update(|window, cx| window.dispatch_action(toggle_action.boxed_clone(), cx));
    wait(
        visual,
        "agent panel closes in git view and restores focus to git panel",
        |visual| {
            visual.debug_bounds("agent-panel").is_none()
                && visual.update(|window, cx| {
                    let ws = workspace.read(cx);
                    ws.view == WorkspaceView::Git
                        && !ws.agent_panel_open()
                        && ws
                            .git
                            .as_ref()
                            .is_some_and(|panel| panel.read(cx).vim_focused(window, cx))
                })
        },
    )?;

    Ok(())
}

#[test]
fn agent_panel_hover_previews_links_and_chips() -> Result<()> {
    use gpui::MouseMoveEvent;
    use serde_json::json;

    use crate::docs::link_preview::{LinkPreviewSource, resolve_agent_destination};

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(
        root.join("src/alpha.rs"),
        "pub fn alpha_one() -> i32 { 1 }\npub fn alpha_two() -> i32 { 2 }\n",
    )?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        Some("src/alpha.rs"),
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;
    let (driver, _, _) = attach_mock_acp_agent(visual, &workspace, &root);

    // Verify LinkPreviewSource + destination resolution for line fragments and external URLs.
    let resolved_tooltips = Rc::new(Cell::new(None));
    let resolved_tooltips_flag = resolved_tooltips.clone();
    visual.update(|window, cx| {
        let repo = workspace.read(cx).repository.clone();
        assert!(matches!(
            resolve_agent_destination(repo.as_deref(), "src/alpha.rs:2"),
            Some(crate::docs::Destination::Local { fragment: Some(ref f), .. }) if f == "L2"
        ));
        assert!(matches!(
            resolve_agent_destination(repo.as_deref(), "src/alpha.rs#L2"),
            Some(crate::docs::Destination::Local { fragment: Some(ref f), .. }) if f == "L2"
        ));
        let source = LinkPreviewSource::for_agent(repo, workspace.downgrade());
        let local_task = source.agent_link_tooltip(&"src/alpha.rs#L2".into(), window, cx);
        let ext_task = source.agent_link_tooltip(&"https://example.com".into(), window, cx);
        cx.spawn(async move |_| {
            let local_ok = local_task.await.is_some();
            let ext_ok = ext_task.await.is_some();
            resolved_tooltips_flag.set(Some(local_ok && ext_ok));
        })
        .detach();

        workspace.update(cx, |this, cx| {
            this.agent_panel.attachments = vec![
                super::ContextAttachment::File {
                    path: "src/alpha.rs".into(),
                },
                super::ContextAttachment::Selection {
                    path: "src/alpha.rs".into(),
                    start_line: 1,
                    end_line: 2,
                    text: "pub fn alpha_one() -> i32 { 1 }".into(),
                },
                super::ContextAttachment::LeanGoal {
                    path: "src/alpha.rs".into(),
                    line: 2,
                    state_text: "⊢ 1 + 1 = 2".into(),
                },
            ];
            cx.notify();
        });
    });
    wait(visual, "agent link tooltips resolved", |_| {
        resolved_tooltips.get() == Some(true)
    })?;

    driver.emit(AgentEvent::MessageEnded {
        item: TranscriptItem::User {
            id: "u1".into(),
            text: "[Context File: src/alpha.rs]\n\nCheck [src/alpha.rs](src/alpha.rs#L2)".into(),
            timestamp_ms: None,
        },
    });
    driver.emit(AgentEvent::MessageEnded {
        item: TranscriptItem::Assistant {
            id: "a1".into(),
            blocks: vec![
                AssistantBlock::ToolCall {
                    id: "tc1".into(),
                    name: "read".into(),
                    arguments: json!({ "path": "src/alpha.rs", "offset": 2 }),
                    arguments_raw: String::new(),
                    partial_output: None,
                    output: Some("pub fn alpha_two() -> i32 { 2 }".into()),
                    is_error: false,
                    status: ToolCallStatus::Completed,
                    duration_ms: Some(12),
                    repo_paths: vec!["src/alpha.rs".into()],
                },
                AssistantBlock::Text {
                    text: "See [alpha](src/alpha.rs#L2) and [docs](https://example.com).".into(),
                },
            ],
            model: None,
            provider: None,
            usage: None,
            stop_reason: Some("end_turn".into()),
            error_message: None,
            streaming: false,
            timestamp_ms: None,
            duration_ms: None,
        },
    });

    wait(visual, "all agent chips rendered", |visual| {
        visual.debug_bounds("agent-att-chip:0").is_some()
            && visual.debug_bounds("agent-att-chip:1").is_some()
            && visual.debug_bounds("agent-att-chip:2").is_some()
            && visual.debug_bounds("agent-user-chip:0:0").is_some()
            && visual
                .debug_bounds("agent-tool-path:src/alpha.rs")
                .is_some()
    })?;

    // Hover over composer File chip, Selection chip, User chip, and Tool path chip.
    for selector in [
        "agent-att-chip:0",
        "agent-att-chip:1",
        "agent-user-chip:0:0",
        "agent-tool-path:src/alpha.rs",
    ] {
        let pos = visual.debug_bounds(selector).unwrap().center();
        visual.simulate_event(MouseMoveEvent {
            position: pos,
            pressed_button: None,
            modifiers: Modifiers::none(),
        });
        frame(visual);
    }

    Ok(())
}

#[test]
fn agent_panel_clipboard_image_paste_and_sends_images() -> Result<()> {
    use gpui::{ClipboardItem, Image, ImageFormat};

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        None,
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;
    let (driver, _, _) = attach_mock_acp_agent(visual, &workspace, &root);

    wait(visual, "composer focused", |visual| {
        visual.update(|window, cx| workspace.read(cx).agent_panel_focused(window, cx))
    })?;

    visual.update(|window, cx| {
        let item =
            ClipboardItem::new_image(&Image::from_bytes(ImageFormat::Png, TINY_TEST_PNG.to_vec()));
        cx.write_to_clipboard(item);
        window.dispatch_action(Box::new(gpui_base::input::Paste), cx);
    });

    wait(
        visual,
        "clipboard image attached to agent composer",
        |visual| {
            visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .agent_panel
                    .attachments
                    .iter()
                    .any(|att| {
                        matches!(
                            att,
                            super::ContextAttachment::Image {
                                mime_type,
                                base64_data,
                                ..
                            } if mime_type == "image/png" && !base64_data.is_empty()
                        )
                    })
            })
        },
    )?;

    visual.simulate_input("describe this screenshot");
    frame(visual);
    let _ = driver.take_commands();
    visual.simulate_keystrokes("enter");
    wait(visual, "prompt with attached image sent", |_| {
        driver.take_commands().into_iter().any(|cmd| {
            matches!(
                cmd,
                AgentCommand::Prompt { text, images, .. }
                    if text.contains("describe this screenshot")
                        && images.len() == 1
                        && images[0].mime_type == "image/png"
            )
        })
    })?;

    Ok(())
}

#[test]
fn agent_panel_file_picker_search_history_and_bash_copy() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    fs::write(root.join("src/alpha.rs"), "pub fn alpha() {}\n")?;
    fs::write(root.join("src/lib.rs"), "pub fn answer() -> i32 { 42 }\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        Some("src/lib.rs"),
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;
    let (driver, _, _) = attach_mock_acp_agent(visual, &workspace, &root);

    wait(visual, "attach button and repo files ready", |visual| {
        visual.debug_bounds("agent-attach-file").is_some()
            && visual.update(|_, cx| catalog_has_path(workspace.read(cx), "src/alpha.rs", false))
    })?;

    // 1. Searchable `+` file picker opens, filters, and attaches chosen file.
    let attach_btn = visual.debug_bounds("agent-attach-file").unwrap().center();
    visual.simulate_click(attach_btn, Modifiers::none());
    wait(visual, "agent-file-picker open", |visual| {
        visual.debug_bounds("agent-file-picker").is_some()
    })?;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.file_picker_filter.update(cx, |input, cx| {
                input.set_value("alpha", window, cx);
            });
        });
    });
    wait(visual, "file picker filtered to alpha", |visual| {
        visual.debug_bounds("agent-file-row:0").is_some()
    })?;
    let row0 = visual.debug_bounds("agent-file-row:0").unwrap().center();
    visual.simulate_click(row0, Modifiers::none());
    wait(visual, "alpha attached from file picker", |visual| {
        visual.debug_bounds("agent-file-picker").is_none()
            && visual.update(|_, cx| {
                workspace.read(cx).agent_panel.attachments.contains(
                    &super::ContextAttachment::File {
                        path: "src/alpha.rs".into(),
                    },
                )
            })
    })?;

    // 2. Composer prompt history Up/Down recall and draft restoration.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.focus_agent_composer(window, cx));
    });
    visual.simulate_input("first prompt");
    frame(visual);
    visual.simulate_keystrokes("enter");
    wait(visual, "first prompt cleared", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .composer_input
                .read(cx)
                .value()
                .is_empty()
        })
    })?;
    visual.simulate_input("second prompt");
    frame(visual);
    visual.simulate_keystrokes("enter");
    wait(visual, "second prompt cleared", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .composer_input
                .read(cx)
                .value()
                .is_empty()
        })
    })?;
    visual.simulate_input("wip draft");
    frame(visual);
    visual.simulate_keystrokes("up");
    wait(visual, "up recalls second prompt", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .composer_input
                .read(cx)
                .value()
                .as_str()
                == "second prompt"
        })
    })?;
    visual.simulate_keystrokes("up");
    wait(visual, "second up recalls first prompt", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .composer_input
                .read(cx)
                .value()
                .as_str()
                == "first prompt"
        })
    })?;
    visual.simulate_keystrokes("down");
    wait(visual, "down returns to second prompt", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .composer_input
                .read(cx)
                .value()
                .as_str()
                == "second prompt"
        })
    })?;
    visual.simulate_keystrokes("down");
    wait(visual, "second down restores draft", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .composer_input
                .read(cx)
                .value()
                .as_str()
                == "wip draft"
        })
    })?;

    // 3. Bash execution row copy button & selectable TextView rows render cleanly.
    driver.emit(AgentEvent::MessageEnded {
        item: TranscriptItem::BashExecution {
            id: "bash-1".into(),
            command: "echo hi".into(),
            output: "hi\nline2".into(),
            exit_code: Some(0),
            cancelled: false,
            timestamp_ms: None,
        },
    });
    wait(visual, "bash copy button rendered", |visual| {
        visual.debug_bounds("agent-bash-copy:0").is_some()
    })?;
    let bash_copy = visual.debug_bounds("agent-bash-copy:0").unwrap().center();
    visual.simulate_click(bash_copy, Modifiers::none());
    wait(visual, "bash output copied to clipboard", |visual| {
        visual.update(|_, cx| {
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref()
                == Some("hi\nline2")
        })
    })?;

    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn agent_panel_cached_movable_scroll_pixels_and_shifted_interactions() -> Result<()> {
    use gpui::{
        Bounds, HeadlessAppContext, MouseMoveEvent, PlatformInput, ScrollSource, TouchPhase,
    };
    use gpui_component::ThemeMode;
    use gpui_wgpu::WgpuHeadlessRenderer;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    fs::write(root.join("src/alpha.rs"), "pub fn alpha() -> i32 { 42 }\n")?;
    fs::write(root.join("src/beta.rs"), "pub fn beta() -> i32 { 99 }\n")?;
    init_git_repo(&root)?;

    let config_path = fixture.path().join("config.toml");
    fs::write(
        &config_path,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
    )?;
    let config = ConfigFile::load(Some(config_path));
    let store = Arc::new(Store::new(fixture.path().join("state"))?);

    let mut app = HeadlessAppContext::with_platform(
        crate::test_support::text_system(true),
        Arc::new(gpui_kit_assets::AllAssets),
        || Ok(Some(Box::new(WgpuHeadlessRenderer::new()?))),
    );
    app.update(|cx| {
        gpui_component::init(cx);
        crate::workspace::apply_theme(ThemeMode::Light, cx);
        cx.set_reduce_motion(false);
    });

    let mut workspace = None;
    let window: AnyWindowHandle = app
        .open_window(size(px(1100.), px(720.)), |window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
            workspace = Some(view.clone());
            cx.new(|cx| Root::new(view, window, cx))
        })?
        .into();
    let workspace = workspace.unwrap();

    app.update_window(window, |_, window, cx| {
        window.set_scale_factor(1.);
        window.activate_window();
        workspace.update(cx, |this, cx| {
            this.open_repository(
                Location {
                    root: root.clone(),
                    file: Some(PathBuf::from("README.md")),
                },
                window,
                cx,
            );
            this.session.agent_open = Some(true);
            cx.notify();
        });
    })?;
    for _ in 0..4 {
        app.run_until_parked();
        app.update_window(window, |_, window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        })?;
    }

    let mut items = Vec::new();
    for turn in 0..38 {
        items.push(TranscriptItem::User {
            id: format!("u-{turn}"),
            text: format!("Question {turn}: inspect `src/beta.rs`."),
            timestamp_ms: Some(turn as u64 * 2),
        });
        items.push(TranscriptItem::Assistant {
            id: format!("a-{turn}"),
            blocks: vec![
                AssistantBlock::ToolCall {
                    id: format!("call-{turn}"),
                    name: "read".to_owned(),
                    arguments: serde_json::json!({ "path": "src/beta.rs", "offset": 1 }),
                    arguments_raw: String::new(),
                    status: ToolCallStatus::Completed,
                    partial_output: None,
                    output: Some(format!("pub fn beta_{turn}() -> i32 {{ {turn} }}")),
                    is_error: false,
                    duration_ms: Some(7),
                    repo_paths: vec!["src/beta.rs".to_owned()],
                },
                AssistantBlock::Text {
                    text: format!("Turn {turn} summary paragraph with `inline_code`."),
                },
            ],
            model: Some("test-model".to_owned()),
            provider: Some("test".to_owned()),
            usage: None,
            stop_reason: Some("end_turn".to_owned()),
            error_message: None,
            streaming: false,
            timestamp_ms: Some(turn as u64 * 2 + 1),
            duration_ms: None,
        });
    }
    // Turn 38 ends with ToolCall so both the link chunk and the tool card stay uncollapsed.
    items.push(TranscriptItem::User {
        id: "u-38".to_owned(),
        text: "Inspect alpha target".to_owned(),
        timestamp_ms: Some(76),
    });
    items.push(TranscriptItem::Assistant {
        id: "a-38".to_owned(),
        blocks: vec![
            AssistantBlock::Text {
                text: "[Open alpha source file here](src/alpha.rs#L1) — follow-up link.\n\nSpacer paragraph one.\n\nSpacer paragraph two.".to_owned(),
            },
            AssistantBlock::ToolCall {
                id: "call-scroll-target".to_owned(),
                name: "read".to_owned(),
                arguments: serde_json::json!({ "path": "src/alpha.rs", "offset": 1 }),
                arguments_raw: String::new(),
                status: ToolCallStatus::Completed,
                partial_output: None,
                output: Some("pub fn alpha() -> i32 { 42 }\n".to_owned()),
                is_error: false,
                duration_ms: Some(5),
                repo_paths: vec!["src/alpha.rs".to_owned()],
            },
        ],
        model: Some("test-model".to_owned()),
        provider: Some("test".to_owned()),
        usage: None,
        stop_reason: Some("end_turn".to_owned()),
        error_message: None,
        streaming: false,
        timestamp_ms: Some(77),
        duration_ms: None,
    });
    items.push(TranscriptItem::User {
        id: "u-39".to_owned(),
        text: "Final turn".to_owned(),
        timestamp_ms: Some(78),
    });
    items.push(TranscriptItem::Assistant {
        id: "a-39".to_owned(),
        blocks: vec![AssistantBlock::Text {
            text: "Tail paragraph 1.\n\nTail paragraph 2.\n\nTail paragraph 3.\n\nTail paragraph 4.\n\nTail paragraph 5."
                .to_owned(),
        }],
        model: Some("test-model".to_owned()),
        provider: Some("test".to_owned()),
        usage: None,
        stop_reason: Some("end_turn".to_owned()),
        error_message: None,
        streaming: false,
        timestamp_ms: Some(79),
        duration_ms: None,
    });

    app.update_window(window, |_, window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            this.apply_agent_event(AgentEvent::TranscriptReplaced(items), window, cx);
            cx.notify();
        });
    })?;
    for _ in 0..4 {
        app.run_until_parked();
        app.update_window(window, |_, window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        })?;
    }

    let (tv, tool_row_idx, link_row_idx, viewport_bounds) =
        app.update_window(window, |_, _, cx| {
            let tv = workspace.read(cx).agent_panel.transcript_view.clone();
            let tv_read = tv.read(cx);
            let tool_idx = tv_read
                .row_index_of_tool("call-scroll-target")
                .expect("call-scroll-target row exists");
            let link_idx = tv_read
                .row_index_of_assistant_text_containing("Open alpha source file here")
                .expect("link row exists");
            let viewport = tv_read.list_state().viewport_bounds();
            assert!(
                viewport.size.height > px(200.) && viewport.size.width > px(200.),
                "transcript viewport should have non-zero size: {viewport:?}"
            );
            (tv, tool_idx, link_idx, viewport)
        })?;

    // Keep the wheel pointer inside the transcript viewport's outer horizontal row padding (px_3)
    // so rows sliding past a stationary pointer do not toggle `group_hover` between cached_movable
    // pure-scroll replay and the forced full repaint.
    let scroll_point = point(viewport_bounds.left() + px(4.), viewport_bounds.center().y);
    app.update_window(window, |_, window, cx| {
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: scroll_point,
                pressed_button: None,
                modifiers: Modifiers::none(),
            }),
            cx,
        );
    })?;
    let wheel_up = |app: &mut HeadlessAppContext, lines: f32| -> Result<()> {
        app.update_window(window, |_, window, cx| {
            window.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position: scroll_point,
                    delta: ScrollDelta::Lines(point(0., lines)),
                    source: ScrollSource::Pointer,
                    touch_phase: TouchPhase::Moved,
                    modifiers: Modifiers::none(),
                }),
                cx,
            );
        })?;
        Ok(())
    };
    let step_scroll_frame = |app: &mut HeadlessAppContext| -> Result<()> {
        app.advance_clock(Duration::from_millis(17));
        app.update_window(window, |_, window, cx| {
            window.simulate_next_frame(cx);
        })?;
        Ok(())
    };
    let step_frame = |app: &mut HeadlessAppContext| -> Result<()> {
        step_scroll_frame(app)?;
        app.run_until_parked();
        Ok(())
    };

    // Scroll up enough to leave tail mode and place both the link row and tool card
    // comfortably inside the upper-middle part of the viewport, then let motion and
    // the 500ms cursor blink settle before measuring consecutive scroll frames.
    for _ in 0..4 {
        wheel_up(&mut app, 2.5)?;
        step_frame(&mut app)?;
    }
    for _ in 0..28 {
        step_frame(&mut app)?;
    }

    // Start a smooth scroll and warm one scroll frame so any idle timer draw from
    // settle does not skew the frame_generation comparison across continuous scroll ticks.
    wheel_up(&mut app, 2.5)?;
    step_scroll_frame(&mut app)?;

    let (renders_before, tool_bounds_before, link_bounds_before, visible_rows) = app
        .update_window(window, |_, _, cx| {
            let tv_read = tv.read(cx);
            assert!(
                !tv_read.list_state().is_following_tail(),
                "wheel scroll should pause tail following"
            );
            assert!(
                tv_read.row_pool_len() > 0
                    && tv_read.row_pool_len() <= super::transcript_view::MAX_ROW_VIEW_POOL,
                "row pool should stay bounded"
            );
            let tool_b = tv_read
                .list_state()
                .bounds_for_item(tool_row_idx)
                .expect("tool row should be visible before pure-scroll check");
            let link_b = tv_read
                .list_state()
                .bounds_for_item(link_row_idx)
                .expect("link row should be visible before pure-scroll check");
            (
                tv_read.row_render_count.get(),
                tool_b,
                link_b,
                tv_read.last_frame_rendered_rows.get(),
            )
        })?;
    assert!(
        visible_rows >= 4,
        "expected multiple visible rows in viewport, got {visible_rows}"
    );

    // Step consecutive pure smooth-scroll frames while keeping the target rows in viewport.
    step_scroll_frame(&mut app)?;
    step_scroll_frame(&mut app)?;

    let (renders_after, tool_bounds_after, link_bounds_after, scale_factor, img_scrolled, img_full) =
        app.update_window(
            window,
            |_, window, cx| -> Result<(usize, Bounds<Pixels>, Bounds<Pixels>, f32, _, _)> {
                let tv_read = tv.read(cx);
                let renders_after = tv_read.row_render_count.get();
                let tool_b = tv_read
                    .list_state()
                    .bounds_for_item(tool_row_idx)
                    .expect("tool row should remain visible after smooth scroll");
                let link_b = tv_read
                    .list_state()
                    .bounds_for_item(link_row_idx)
                    .expect("link row should remain visible after smooth scroll");
                let scale_factor = window.scale_factor();
                let img_scrolled = window.render_to_image()?;
                window.refresh();
                window.draw(cx).clear(cx);
                let img_full = window.render_to_image()?;
                Ok((
                    renders_after,
                    tool_b,
                    link_b,
                    scale_factor,
                    img_scrolled,
                    img_full,
                ))
            },
        )??;

    // On pure-scroll frames, pre-populated unclipped rows skip TranscriptRowView::render
    // (at most 2 edge-clipping/entering boundary rows per frame across 2 frames).
    let delta_renders = renders_after - renders_before;
    assert!(
        delta_renders <= 4 && delta_renders < visible_rows,
        "expected cached_movable cache hits during smooth scroll (delta_renders={delta_renders}, visible_rows={visible_rows})"
    );
    assert_eq!(
        img_scrolled.dimensions(),
        img_full.dimensions(),
        "scrolled cached_movable frame dimensions must match forced full repaint"
    );
    if img_scrolled.as_raw() != img_full.as_raw() {
        let (w, h) = img_scrolled.dimensions();
        // Exclude the 12 logical-px wall-clock-fading scrollbar strip and areas
        // outside the transcript viewport (which may advance on wall-clock timers
        // like Toast/Scrollbar during software Vulkan readback between frames).
        let x_start = ((f32::from(viewport_bounds.left()) * scale_factor).ceil() as u32).min(w);
        let x_end =
            ((f32::from(viewport_bounds.right() - px(12.)) * scale_factor).floor() as u32).min(w);
        let y_start = ((f32::from(viewport_bounds.top()) * scale_factor).ceil() as u32).min(h);
        let y_end = ((f32::from(viewport_bounds.bottom()) * scale_factor).floor() as u32).min(h);
        assert!(
            x_end > x_start && y_end > y_start,
            "expected non-empty transcript comparison region"
        );
        let mut diff_count = 0usize;
        let mut max_delta = 0u8;
        let mut min_x = u32::MAX;
        let mut max_x = 0u32;
        let mut min_y = u32::MAX;
        let mut max_y = 0u32;
        let mut samples = Vec::new();
        for y in y_start..y_end {
            for x in x_start..x_end {
                let p_scrolled = img_scrolled.get_pixel(x, y).0;
                let p_full = img_full.get_pixel(x, y).0;
                if p_scrolled != p_full {
                    diff_count += 1;
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                    for c in 0..4 {
                        max_delta = max_delta.max(p_scrolled[c].abs_diff(p_full[c]));
                    }
                    if samples.len() < 8 {
                        samples.push((x, y, p_scrolled, p_full));
                    }
                }
            }
        }
        assert_eq!(
            diff_count,
            0,
            "scrolled cached_movable content pixel mismatch: dims=({w}x{h}) scale={scale_factor} region=({x_start}..{x_end}, {y_start}..{y_end}) diff_count={diff_count} max_channel_delta={max_delta} bbox=({min_x}..={max_x}, {min_y}..={max_y}) logical_bbox=({:.1}..={:.1}, {:.1}..={:.1}) viewport={viewport_bounds:?} tool_after={tool_bounds_after:?} link_after={link_bounds_after:?} samples={samples:?}",
            min_x as f32 / scale_factor,
            max_x as f32 / scale_factor,
            min_y as f32 / scale_factor,
            max_y as f32 / scale_factor,
        );
    }
    assert!(
        tool_bounds_after.top() > tool_bounds_before.top() + px(2.),
        "expected tool card to shift downward on upward scroll: before={tool_bounds_before:?}, after={tool_bounds_after:?}"
    );
    assert!(
        link_bounds_after.top() > link_bounds_before.top() + px(2.),
        "expected markdown link row to shift downward on upward scroll: before={link_bounds_before:?}, after={link_bounds_after:?}"
    );

    // Let smooth scroll settle before clicking shifted targets.
    for _ in 0..24 {
        step_frame(&mut app)?;
    }

    let (shifted_tool_bounds, shifted_link_bounds) = app.update_window(window, |_, _, cx| {
        let tv_read = tv.read(cx);
        (
            tv_read
                .list_state()
                .bounds_for_item(tool_row_idx)
                .expect("settled tool row visible"),
            tv_read
                .list_state()
                .bounds_for_item(link_row_idx)
                .expect("settled link row visible"),
        )
    })?;

    let click_at = |app: &mut HeadlessAppContext, pos: Point<Pixels>| -> Result<()> {
        app.update_window(window, |_, window, cx| {
            window.simulate_mouse_move(pos, cx);
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: pos,
                    click_count: 1,
                    ..Default::default()
                }),
                cx,
            );
            window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: pos,
                    click_count: 1,
                    ..Default::default()
                }),
                cx,
            );
        })?;
        app.run_until_parked();
        app.update_window(window, |_, window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        })?;
        Ok(())
    };

    // Click shifted tool card header and confirm it toggles expanded state.
    let tool_hdr_pt = point(
        shifted_tool_bounds.center().x,
        shifted_tool_bounds.top() + px(14.),
    );
    click_at(&mut app, tool_hdr_pt)?;
    app.update_window(window, |_, _, cx| {
        assert!(
            tv.read(cx).is_tool_expanded("call-scroll-target"),
            "clicking shifted tool card header at {tool_hdr_pt:?} must expand tool call"
        );
    })?;

    // Click shifted Markdown link in the AssistantTextChunk above the tool card and confirm it opens src/alpha.rs.
    let link_pt = point(
        shifted_link_bounds.left() + px(36.),
        shifted_link_bounds.top() + px(10.),
    );
    click_at(&mut app, link_pt)?;
    app.update_window(window, |_, _, cx| {
        let active = workspace.read(cx).active_file().map(|f| f.path.clone());
        assert_eq!(
            active.as_deref(),
            Some(Path::new("src/alpha.rs")),
            "clicking shifted assistant markdown link at {link_pt:?} must open src/alpha.rs"
        );
    })?;

    Ok(())
}

#[test]
fn agent_panel_vim_focus_browse_interactions_popups_and_isolation() -> Result<()> {
    use super::ReadOnlyAgentSession;
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, AgentSessionSummary, ProjectAgentHub,
        protocol::{
            AgentCapabilities, AgentSessionSnapshot, InteractionRequest, InteractionResponse,
            PermissionOption, PermissionOptionKind,
        },
    };
    use crate::workspace::agent_panel::DEFAULT_AGENT_WIDTH;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(
        root.join("README.md"),
        "# Guide\n\n## Details\n\nBody text\n",
    )?;
    fs::write(root.join("src/lib.rs"), "pub fn value() -> i32 { 1 }\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[keyboard]\nvim_mode = true\n",
        Some("src/lib.rs"),
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile_pi = AgentProfile {
        id: "pi".into(),
        label: "Pi".into(),
        protocol: AgentProtocol::PiRpc,
        command: "pi".into(),
        args: Vec::new(),
        env: Default::default(),
    };
    let driver = MockBatch2Driver::new(AgentCapabilities {
        supports_session_switching: true,
        ..Default::default()
    });
    let sess_file = fixture.path().join("sess-vim.jsonl");
    fs::write(&sess_file, "{}\n")?;

    let mut long_items = Vec::new();
    for i in 0..24 {
        long_items.push(TranscriptItem::User {
            id: format!("u-{i}"),
            text: format!("Question {i} about the codebase"),
            timestamp_ms: None,
        });
        long_items.push(TranscriptItem::Assistant {
            id: format!("a-{i}"),
            blocks: vec![AssistantBlock::Text {
                text: format!(
                    "Answer {i}:\n\n- Line one for item {i}\n- Line two for item {i}\n- Line three for item {i}\n"
                ),
            }],
            model: None,
            provider: None,
            usage: None,
            stop_reason: None,
            error_message: None,
            streaming: false,
            timestamp_ms: None,
            duration_ms: None,
        });
    }

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile_pi.clone(),
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.agent_panel.run_state = AgentRunState::Starting;
            this.attach_agent_handle(h, window, cx);
            this.agent_panel.sessions = vec![
                AgentSessionSummary {
                    path: sess_file.clone(),
                    id: "sess-vim".into(),
                    title: "First Session".into(),
                    cwd: root.clone(),
                    updated_at_ms: 200,
                    message_count: 2,
                    worktree_name: None,
                    is_main_worktree: true,
                },
                AgentSessionSummary {
                    path: fixture.path().join("sess-vim-2.jsonl"),
                    id: "sess-vim-2".into(),
                    title: "Second Session".into(),
                    cwd: root.clone(),
                    updated_at_ms: 100,
                    message_count: 1,
                    worktree_name: None,
                    is_main_worktree: true,
                },
            ];
        });
    });

    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("sess-vim".into()),
            session_file: Some(sess_file),
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: long_items,
    });
    wait(visual, "long transcript rendered", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .transcript_view
                .read(cx)
                .row_count()
                >= 24
        })
    })?;

    // 1. Docs view Ctrl+L / Ctrl+H symmetry.
    visual.simulate_keystrokes("ctrl-1");
    wait(visual, "docs view ready", |visual| {
        visual.update(|window, cx| {
            let ws = workspace.read(cx);
            ws.view == WorkspaceView::Docs
                && ws
                    .doc
                    .as_ref()
                    .is_some_and(|doc| doc.read(cx).content_focused(window, cx))
        })
    })?;
    visual.simulate_keystrokes("ctrl-l");
    wait(visual, "ctrl-l from docs focuses agent panel", |visual| {
        visual.update(|window, cx| workspace.read(cx).agent_panel_focused(window, cx))
    })?;
    visual.simulate_keystrokes("ctrl-h");
    wait(visual, "ctrl-h returns to docs reader", |visual| {
        visual.update(|window, cx| {
            workspace
                .read(cx)
                .doc
                .as_ref()
                .is_some_and(|doc| doc.read(cx).content_focused(window, cx))
        })
    })?;

    // 2. Editor view: click into transcript body -> agent_panel_focused & agent_transcript_focused -> Ctrl+H returns.
    visual.simulate_keystrokes("ctrl-2");
    wait(visual, "editor active", |visual| {
        visual.update(|window, cx| {
            let ws = workspace.read(cx);
            ws.view == WorkspaceView::Editor
                && ws
                    .active_file()
                    .is_some_and(|f| f.editor.read(cx).focus_handle(cx).is_focused(window))
        })
    })?;
    let body_bounds = visual.debug_bounds("agent-body-region").unwrap();
    visual.simulate_click(body_bounds.center(), Modifiers::none());
    wait(
        visual,
        "clicking transcript focuses agent transcript",
        |visual| {
            visual.update(|window, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel_focused(window, cx) && ws.agent_transcript_focused(window, cx)
            })
        },
    )?;
    visual.simulate_keystrokes("ctrl-h");
    wait(
        visual,
        "ctrl-h from transcript returns to editor",
        |visual| {
            visual.update(|window, cx| {
                workspace
                    .read(cx)
                    .active_file()
                    .is_some_and(|f| f.editor.read(cx).focus_handle(cx).is_focused(window))
            })
        },
    )?;

    // 3. Composer <-> Transcript transitions, Esc/Ctrl+[ while streaming (NO abort!), and Transcript scroll keys.
    visual.simulate_keystrokes("ctrl-l");
    wait(visual, "ctrl-l focuses composer", |visual| {
        visual.update(|window, cx| {
            workspace
                .read(cx)
                .agent_panel
                .composer_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        })
    })?;

    driver.emit(AgentEvent::RunStateChanged(AgentRunState::Streaming));
    wait(visual, "streaming active", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.is_streaming_or_active())
    })?;
    let _ = driver.take_commands();

    // Esc from composer while streaming does NOT abort and switches to transcript browse mode.
    visual.simulate_keystrokes("escape");
    wait(
        visual,
        "escape enters transcript without aborting",
        |visual| {
            visual.update(|window, cx| {
                let ws = workspace.read(cx);
                ws.agent_transcript_focused(window, cx) && ws.agent_panel.is_streaming_or_active()
            })
        },
    )?;
    assert!(driver.take_commands().is_empty());

    // `i` returns to composer; `ctrl-[` returns to transcript without aborting.
    visual.simulate_keystrokes("i");
    wait(visual, "i returns to composer", |visual| {
        visual.update(|window, cx| {
            workspace
                .read(cx)
                .agent_panel
                .composer_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        })
    })?;
    visual.simulate_keystrokes("ctrl-[");
    wait(
        visual,
        "ctrl-[ enters transcript without aborting",
        |visual| {
            visual.update(|window, cx| {
                let ws = workspace.read(cx);
                ws.agent_transcript_focused(window, cx) && ws.agent_panel.is_streaming_or_active()
            })
        },
    )?;
    assert!(driver.take_commands().is_empty());

    // Transcript scrolling: gg -> top, G -> bottom, k / ctrl-u -> scroll up, j / ctrl-d -> scroll down.
    visual.simulate_keystrokes("g g");
    wait(visual, "gg scrolls transcript to top", |visual| {
        visual.update(|_, cx| {
            let top = workspace
                .read(cx)
                .agent_panel
                .transcript_view
                .read(cx)
                .list_state()
                .logical_scroll_top();
            top.item_ix == 0 && top.offset_in_item == px(0.)
        })
    })?;
    visual.simulate_keystrokes("shift-g");
    wait(visual, "G scrolls transcript to bottom", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .transcript_view
                .read(cx)
                .list_state()
                .is_following_tail()
        })
    })?;
    visual.simulate_keystrokes("ctrl-u");
    wait(visual, "ctrl-u scrolls transcript up", |visual| {
        visual.update(|_, cx| {
            !workspace
                .read(cx)
                .agent_panel
                .transcript_view
                .read(cx)
                .list_state()
                .is_following_tail()
        })
    })?;

    driver.emit(AgentEvent::AgentSettled { aborted: false });
    wait(visual, "settled", |visual| {
        visual.update(|_, cx| !workspace.read(cx).agent_panel.is_streaming_or_active())
    })?;

    // Ctrl+J from transcript -> composer; Ctrl+K from composer -> transcript.
    visual.simulate_keystrokes("ctrl-j");
    wait(visual, "ctrl-j focuses composer", |visual| {
        visual.update(|window, cx| {
            workspace
                .read(cx)
                .agent_panel
                .composer_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        })
    })?;
    visual.simulate_keystrokes("ctrl-k");
    wait(visual, "ctrl-k focuses transcript", |visual| {
        visual.update(|window, cx| workspace.read(cx).agent_transcript_focused(window, cx))
    })?;

    // 4. Ctrl+Arrows resize: works in transcript browse, moves cursor in composer.
    let initial_width = visual.update(|window, cx| workspace.read(cx).agent_rail_width(window));
    assert!((f32::from(initial_width) - DEFAULT_AGENT_WIDTH).abs() < 1.0);
    visual.simulate_keystrokes("ctrl-left");
    frame(visual);
    let widened = visual.update(|window, cx| workspace.read(cx).agent_rail_width(window));
    assert!(widened > initial_width, "ctrl-left should widen agent rail");
    visual.simulate_keystrokes("ctrl-right");
    frame(visual);
    let restored = visual.update(|window, cx| workspace.read(cx).agent_rail_width(window));
    assert_eq!(restored, initial_width);

    // 5. KeyContext isolation in AgentComposer: Ctrl+W deletes previous word & keeps tab open; Ctrl+G does not open GoToLine; Ctrl+Left moves word cursor without resizing.
    visual.simulate_keystrokes("ctrl-j");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("hello world", window, cx);
                input.set_selected_range(11..11, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("ctrl-w");
    frame(visual);
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert_eq!(
            ws.agent_panel.composer_input.read(cx).value().as_str(),
            "hello "
        );
        assert_eq!(ws.tabs.paths().len(), 1, "ctrl-w must not close editor tab");
    });
    visual.simulate_keystrokes("ctrl-g");
    frame(visual);
    visual.update(|_, cx| {
        assert!(
            !workspace.read(cx).go_to_line.open,
            "ctrl-g must not open go_to_line in AgentPanel"
        );
    });
    visual.simulate_keystrokes("ctrl-left");
    frame(visual);
    visual.update(|window, cx| {
        let ws = workspace.read(cx);
        assert_eq!(
            ws.agent_rail_width(window),
            initial_width,
            "ctrl-left in composer must not resize rail"
        );
        assert_eq!(ws.agent_panel.composer_input.read(cx).cursor(), 0);
    });

    // 6. Popup guards & Vim keys: completion (@), session picker, file picker, rename.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_input("@");
    frame(visual);
    visual.update(|_, cx| assert!(workspace.read(cx).agent_panel.completion.is_some()));
    visual.simulate_keystrokes("ctrl-n");
    frame(visual);
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert_eq!(ws.tabs.paths().len(), 1);
        assert_eq!(
            ws.agent_panel.completion.as_ref().map(|c| c.selected_index),
            Some(1),
            "ctrl-n should advance completion selection"
        );
    });
    visual.simulate_keystrokes("ctrl-p");
    frame(visual);
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert!(
            !ws.locator.open,
            "ctrl-p in completion must not open locator"
        );
        assert_eq!(
            ws.agent_panel.completion.as_ref().map(|c| c.selected_index),
            Some(0)
        );
    });
    visual.simulate_keystrokes("ctrl-h");
    frame(visual);
    visual.update(|window, cx| {
        assert!(
            workspace.read(cx).agent_panel_focused(window, cx),
            "ctrl-h must not steal focus while completion is open"
        );
    });
    visual.simulate_keystrokes("ctrl-[");
    frame(visual);
    visual.update(|_, cx| assert!(workspace.read(cx).agent_panel.completion.is_none()));

    // Session picker guard & Ctrl+[ close.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.set_agent_session_picker_open(true, window, cx);
        });
    });
    frame(visual);
    visual.simulate_keystrokes("ctrl-h");
    frame(visual);
    visual.update(|window, cx| {
        let ws = workspace.read(cx);
        assert!(ws.agent_panel.session_picker_open);
        assert!(ws.agent_panel_focused(window, cx));
    });
    visual.simulate_keystrokes("ctrl-[");
    frame(visual);
    visual.update(|_, cx| assert!(!workspace.read(cx).agent_panel.session_picker_open));

    // File picker guard & Ctrl+[ close.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.set_agent_file_picker_open(true, window, cx);
        });
    });
    frame(visual);
    visual.simulate_keystrokes("ctrl-h");
    frame(visual);
    visual.update(|window, cx| {
        let ws = workspace.read(cx);
        assert!(ws.agent_panel.file_picker_open);
        assert!(ws.agent_panel_focused(window, cx));
    });
    visual.simulate_keystrokes("ctrl-[");
    frame(visual);
    visual.update(|_, cx| assert!(!workspace.read(cx).agent_panel.file_picker_open));

    // Rename guard & Ctrl+[ cancel.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.begin_rename_agent_session(window, cx);
        });
    });
    frame(visual);
    visual.simulate_keystrokes("ctrl-h");
    frame(visual);
    visual.update(|window, cx| {
        let ws = workspace.read(cx);
        assert!(ws.agent_panel.renaming_session);
        assert!(ws.agent_panel_focused(window, cx));
    });
    visual.simulate_keystrokes("ctrl-[");
    frame(visual);
    visual.update(|_, cx| assert!(!workspace.read(cx).agent_panel.renaming_session));

    // 7. Pending interaction routing + y/n/h/j/k/l/Ctrl+[.
    visual.simulate_keystrokes("ctrl-h");
    wait(visual, "back in editor", |visual| {
        visual.update(|window, cx| {
            workspace
                .read(cx)
                .active_file()
                .is_some_and(|f| f.editor.read(cx).focus_handle(cx).is_focused(window))
        })
    })?;

    driver.emit(AgentEvent::InteractionRequested(
        InteractionRequest::Confirm {
            id: "confirm-1".into(),
            title: "Proceed?".into(),
            message: "Confirm action".into(),
            timeout_ms: None,
        },
    ));
    wait(visual, "confirm interaction visible", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.pending_interaction.is_some())
    })?;
    visual.simulate_keystrokes("ctrl-l");
    wait(visual, "ctrl-l focuses interaction bar", |visual| {
        visual.update(|window, cx| {
            workspace
                .read(cx)
                .agent_panel
                .interaction_focus
                .is_focused(window)
        })
    })?;
    visual.simulate_keystrokes("y");
    frame(visual);
    assert!(
        driver
            .take_commands()
            .contains(&AgentCommand::RespondInteraction(
                InteractionResponse::Confirm {
                    id: "confirm-1".into(),
                    confirmed: true,
                }
            ))
    );

    driver.emit(AgentEvent::InteractionRequested(
        InteractionRequest::Confirm {
            id: "confirm-2".into(),
            title: "Proceed again?".into(),
            message: String::new(),
            timeout_ms: None,
        },
    ));
    wait(visual, "second confirm interaction visible", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.pending_interaction.is_some())
    })?;
    visual.simulate_keystrokes("ctrl-k");
    // Move to transcript then back down with ctrl-j into interaction bar, then press 'n' -> confirmed: false.
    wait(visual, "ctrl-k moved to transcript", |visual| {
        visual.update(|window, cx| workspace.read(cx).agent_transcript_focused(window, cx))
    })?;
    visual.simulate_keystrokes("ctrl-j");
    wait(visual, "ctrl-j moved to interaction bar", |visual| {
        visual.update(|window, cx| {
            workspace
                .read(cx)
                .agent_panel
                .interaction_focus
                .is_focused(window)
        })
    })?;
    visual.simulate_keystrokes("n");
    frame(visual);
    assert!(
        driver
            .take_commands()
            .contains(&AgentCommand::RespondInteraction(
                InteractionResponse::Confirm {
                    id: "confirm-2".into(),
                    confirmed: false,
                }
            ))
    );

    driver.emit(AgentEvent::InteractionRequested(
        InteractionRequest::Permission {
            id: "perm-1".into(),
            title: "Allow write?".into(),
            detail: None,
            locations: Vec::new(),
            options: vec![
                PermissionOption {
                    id: "allow".into(),
                    label: "Allow".into(),
                    kind: PermissionOptionKind::AllowOnce,
                },
                PermissionOption {
                    id: "deny".into(),
                    label: "Deny".into(),
                    kind: PermissionOptionKind::RejectOnce,
                },
            ],
            source_session_id: None,
            source_session_title: None,
        },
    ));
    wait(visual, "permission interaction visible", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.pending_interaction.is_some())
    })?;
    visual.simulate_keystrokes("ctrl-k");
    visual.simulate_keystrokes("ctrl-j");
    visual.simulate_keystrokes("j");
    frame(visual);
    visual.update(|_, cx| assert_eq!(workspace.read(cx).agent_panel.interaction_selected, 1));
    visual.simulate_keystrokes("k");
    frame(visual);
    visual.update(|_, cx| assert_eq!(workspace.read(cx).agent_panel.interaction_selected, 0));
    visual.simulate_keystrokes("ctrl-[");
    frame(visual);
    assert!(
        driver
            .take_commands()
            .contains(&AgentCommand::RespondInteraction(
                InteractionResponse::Cancel {
                    id: "perm-1".into(),
                }
            ))
    );

    // 8. Read-only session: Ctrl+L focuses transcript_focus and Ctrl+H returns.
    visual.simulate_keystrokes("ctrl-h");
    wait(visual, "editor focused before readonly test", |visual| {
        visual.update(|window, cx| {
            workspace
                .read(cx)
                .active_file()
                .is_some_and(|f| f.editor.read(cx).focus_handle(cx).is_focused(window))
        })
    })?;
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.read_only_session = Some(ReadOnlyAgentSession {
                session_id: "ro-1".into(),
                reason: "Occupied".into(),
                can_rpc_read: false,
                can_fork: false,
                refreshing: false,
            });
            cx.notify();
        });
    });
    frame(visual);
    visual.simulate_keystrokes("ctrl-l");
    wait(
        visual,
        "ctrl-l focuses readonly agent transcript",
        |visual| {
            visual.update(|window, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel_focused(window, cx) && ws.agent_transcript_focused(window, cx)
            })
        },
    )?;
    visual.simulate_keystrokes("ctrl-h");
    wait(
        visual,
        "ctrl-h returns from readonly agent to editor",
        |visual| {
            visual.update(|window, cx| {
                workspace
                    .read(cx)
                    .active_file()
                    .is_some_and(|f| f.editor.read(cx).focus_handle(cx).is_focused(window))
            })
        },
    )?;

    Ok(())
}

#[test]
fn agent_panel_vim_space_a_visual_selection_and_jump_history() -> Result<()> {
    use super::ContextAttachment;
    use crate::workspace::vim::source::Mode;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    fs::write(
        root.join("src/lib.rs"),
        "alpha one\nbeta two\ngamma three\ndelta four\nepsilon five\n",
    )?;
    fs::write(
        root.join("src/other.rs"),
        "pub fn first() {}\npub fn second() {}\n",
    )?;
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

    wait(visual, "editor focused", |visual| {
        visual.update(|window, cx| {
            workspace
                .read(cx)
                .active_file()
                .is_some_and(|f| f.editor.read(cx).focus_handle(cx).is_focused(window))
        })
    })?;

    // 1. Space a a opens Agent panel; Space a x toggles expanded width.
    visual.simulate_keystrokes("space a a");
    wait(visual, "space a a opened agent panel", |visual| {
        visual.update(|window, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel_open() && ws.agent_panel_focused(window, cx)
        })
    })?;
    visual.simulate_keystrokes("ctrl-h");
    wait(visual, "returned to editor", |visual| {
        visual.update(|window, cx| {
            workspace
                .read(cx)
                .active_file()
                .is_some_and(|f| f.editor.read(cx).focus_handle(cx).is_focused(window))
        })
    })?;
    visual.simulate_keystrokes("space a x");
    frame(visual);
    visual.update(|_, cx| assert_eq!(workspace.read(cx).session.agent_expanded, Some(true)));
    visual.simulate_keystrokes("space a x");
    frame(visual);
    visual.update(|_, cx| assert_eq!(workspace.read(cx).session.agent_expanded, None));

    // 2. Space a c opens session picker.
    visual.simulate_keystrokes("space a c");
    wait(visual, "space a c opened session picker", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.session_picker_open)
    })?;
    visual.simulate_keystrokes("ctrl-[");
    frame(visual);

    // 3. Space a o is no longer bound to the session picker.
    visual.simulate_keystrokes("ctrl-h");
    wait(visual, "back in editor", |visual| {
        visual.update(|window, cx| {
            workspace
                .read(cx)
                .active_file()
                .is_some_and(|f| f.editor.read(cx).focus_handle(cx).is_focused(window))
        })
    })?;
    visual.simulate_keystrokes("space a o");
    frame(visual);
    visual.update(|_, cx| {
        assert!(!workspace.read(cx).agent_panel.session_picker_open);
    });

    // 4. VisualLine (V) and VisualBlock (Ctrl+V) via Space a s: exact line bounds & exits Visual mode.
    wait(visual, "editor focused for visual tests", |visual| {
        visual.update(|window, cx| {
            workspace
                .read(cx)
                .active_file()
                .is_some_and(|f| f.editor.read(cx).focus_handle(cx).is_focused(window))
        })
    })?;
    visual.update(|_, cx| {
        workspace.update(cx, |this, _| this.agent_panel.attachments.clear());
    });
    visual.simulate_keystrokes("g g shift-v space a s");
    wait(visual, "single-line VisualLine attached", |visual| {
        visual.update(|_, cx| !workspace.read(cx).agent_panel.attachments.is_empty())
    })?;
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert_eq!(
            ws.agent_panel.attachments[0],
            ContextAttachment::Selection {
                path: "src/lib.rs".into(),
                start_line: 1,
                end_line: 1,
                text: "alpha one".into(),
            }
        );
        assert_eq!(ws.active_file().unwrap().vim.mode(), Mode::Normal);
    });

    // Multi-line VisualBlock (Ctrl+V): rows 1-2, cols 0..4 ("alph\nbeta").
    visual.simulate_keystrokes("ctrl-h");
    wait(visual, "back in editor for VisualBlock", |visual| {
        visual.update(|window, cx| {
            workspace
                .read(cx)
                .active_file()
                .is_some_and(|f| f.editor.read(cx).focus_handle(cx).is_focused(window))
        })
    })?;
    visual.update(|_, cx| {
        workspace.update(cx, |this, _| this.agent_panel.attachments.clear());
    });
    visual.simulate_keystrokes("g g 0 ctrl-v j l l l space a s");
    wait(visual, "VisualBlock attached", |visual| {
        visual.update(|_, cx| !workspace.read(cx).agent_panel.attachments.is_empty())
    })?;
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert_eq!(
            ws.agent_panel.attachments[0],
            ContextAttachment::Selection {
                path: "src/lib.rs".into(),
                start_line: 1,
                end_line: 2,
                text: "alph\nbeta".into(),
            }
        );
        assert_eq!(ws.active_file().unwrap().vim.mode(), Mode::Normal);
    });

    // 6. Agent file link jump history (Ctrl+O / Ctrl+I).
    visual.simulate_keystrokes("ctrl-h");
    wait(visual, "back in editor for jump test", |visual| {
        visual.update(|window, cx| {
            workspace
                .read(cx)
                .active_file()
                .is_some_and(|f| f.editor.read(cx).focus_handle(cx).is_focused(window))
        })
    })?;
    visual.simulate_keystrokes("4 shift-g");
    frame(visual);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_agent_repo_path("src/other.rs", Some(2), window, cx);
        });
    });
    wait(visual, "jumped to src/other.rs", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .active_file()
                .is_some_and(|f| f.path == Path::new("src/other.rs"))
        })
    })?;
    visual.simulate_keystrokes("ctrl-o");
    wait(visual, "ctrl-o returned to src/lib.rs", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .active_file()
                .is_some_and(|f| f.path == Path::new("src/lib.rs"))
        })
    })?;
    visual.simulate_keystrokes("ctrl-i");
    wait(visual, "ctrl-i replayed src/other.rs", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .active_file()
                .is_some_and(|f| f.path == Path::new("src/other.rs"))
        })
    })?;

    // 7. Space a a closes Agent panel.
    visual.simulate_keystrokes("space a a");
    wait(visual, "space a a closed agent panel", |visual| {
        visual.update(|_, cx| !workspace.read(cx).agent_panel_open())
    })?;

    Ok(())
}

#[test]
fn agent_panel_collapses_streaming_process_groups_and_auto_collapses_on_new_text() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("src/lib.rs"), "pub fn answer() -> i32 { 42 }\n")?;
    fs::write(root.join("src/auth.rs"), "pub fn login() {}\n")?;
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

    let edit_tool = |id: &str, path: &str, status: ToolCallStatus| AssistantBlock::ToolCall {
        id: id.into(),
        name: "edit".into(),
        arguments: serde_json::json!({ "path": path, "oldText": "a", "newText": "b" }),
        arguments_raw: String::new(),
        status,
        partial_output: None,
        output: (status == ToolCallStatus::Completed).then(|| "ok".into()),
        is_error: false,
        duration_ms: (status == ToolCallStatus::Completed).then_some(5),
        repo_paths: vec![path.into()],
    };

    // Start streaming Turn 1: User + [Thinking, Edit auth.rs]
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::RunStateChanged(AgentRunState::Streaming),
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::MessageStarted {
                    item: TranscriptItem::User {
                        id: "u1".into(),
                        text: "Fix auth".into(),
                        timestamp_ms: None,
                    },
                },
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::MessageStarted {
                    item: TranscriptItem::Assistant {
                        id: "a1".into(),
                        blocks: vec![
                            AssistantBlock::Thinking {
                                thinking: "Checking auth.rs".into(),
                                redacted: false,
                            },
                            edit_tool("tc1", "src/auth.rs", ToolCallStatus::Running),
                        ],
                        model: None,
                        provider: None,
                        usage: None,
                        stop_reason: None,
                        error_message: None,
                        streaming: true,
                        timestamp_ms: None,
                        duration_ms: None,
                    },
                },
                window,
                cx,
            );
        });
    });
    frame(visual);

    // 1. Streaming process group is collapsed by default and shows file edit summary.
    assert!(
        visual.debug_bounds("agent-turn-steps:u1").is_some(),
        "process group summary should render while streaming"
    );
    assert!(
        visual.debug_bounds("agent-tool-card:tc1").is_none(),
        "tool call inside streaming process group should be collapsed by default"
    );
    visual.update(|_, cx| {
        let tv = workspace.read(cx).agent_panel.transcript_view.read(cx);
        let (steps, edited_files, running) = tv.summary_info("u1").expect("u1 summary");
        assert_eq!(steps, 2);
        assert_eq!(edited_files, vec!["auth.rs".to_owned()]);
        assert!(running);
    });

    // 2. Click summary to expand live process group, then click inner thinking & tool to expand details.
    let g1_bounds = visual.debug_bounds("agent-turn-steps:u1").unwrap();
    visual.simulate_click(g1_bounds.center(), Modifiers::none());
    frame(visual);
    assert!(visual.debug_bounds("agent-tool-card:tc1").is_some());

    let think_bounds = visual.debug_bounds("agent-thinking:1:0").unwrap();
    visual.simulate_click(
        point(think_bounds.center().x, think_bounds.top() + px(10.)),
        Modifiers::none(),
    );
    frame(visual);

    let tc1_bounds = visual.debug_bounds("agent-tool-card:tc1").unwrap();
    visual.simulate_click(
        point(tc1_bounds.center().x, tc1_bounds.top() + px(14.)),
        Modifiers::none(),
    );
    frame(visual);
    visual.update(|_, cx| {
        let tv = workspace.read(cx).agent_panel.transcript_view.read(cx);
        assert!(tv.is_group_expanded("u1"));
        assert!(tv.is_thinking_expanded("a1:0"));
        assert!(tv.is_tool_expanded("tc1"));
    });

    // 3. First non-empty summary text block arrives -> auto-collapses expanded Group 1 & inner tool.
    let group1_blocks_done = vec![
        AssistantBlock::Thinking {
            thinking: "Checking auth.rs".into(),
            redacted: false,
        },
        edit_tool("tc1", "src/auth.rs", ToolCallStatus::Completed),
    ];
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut blocks = group1_blocks_done.clone();
            blocks.push(AssistantBlock::Text {
                text: "Intermediate summary".into(),
            });
            this.apply_agent_event(
                AgentEvent::MessageUpdated {
                    id: "a1".into(),
                    blocks,
                    usage: None,
                },
                window,
                cx,
            );
        });
    });
    frame(visual);

    assert!(
        visual.debug_bounds("agent-tool-card:tc1").is_none(),
        "new summary text should auto-collapse previously expanded process group"
    );
    visual.update(|_, cx| {
        let tv = workspace.read(cx).agent_panel.transcript_view.read(cx);
        assert!(!tv.is_group_expanded("u1"));
        assert!(!tv.is_thinking_expanded("a1:0"));
        assert!(!tv.is_tool_expanded("tc1"));
        assert!(
            tv.row_index_of_assistant_text_containing("Intermediate summary")
                .is_some()
        );
    });

    // 4. User re-expands Group 1 while summary text continues streaming -> subsequent deltas do NOT re-collapse it.
    let g1_bounds = visual.debug_bounds("agent-turn-steps:u1").unwrap();
    visual.simulate_click(g1_bounds.center(), Modifiers::none());
    frame(visual);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut blocks = group1_blocks_done.clone();
            blocks.push(AssistantBlock::Text {
                text: "Intermediate summary with more streamed tokens.".into(),
            });
            this.apply_agent_event(
                AgentEvent::MessageUpdated {
                    id: "a1".into(),
                    blocks,
                    usage: None,
                },
                window,
                cx,
            );
        });
    });
    frame(visual);
    assert!(
        visual.debug_bounds("agent-tool-card:tc1").is_some(),
        "streaming deltas on the same text block must not re-collapse user-opened group"
    );

    // 5. Phase 2 process group ([Thinking, Edit lib.rs]) starts -> collapsed by default; expand it, then final text collapses all.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut blocks = group1_blocks_done.clone();
            blocks.push(AssistantBlock::Text {
                text: "Intermediate summary with more streamed tokens.".into(),
            });
            blocks.push(AssistantBlock::Thinking {
                thinking: "Updating lib.rs".into(),
                redacted: false,
            });
            blocks.push(edit_tool("tc2", "src/lib.rs", ToolCallStatus::Completed));
            this.apply_agent_event(
                AgentEvent::MessageUpdated {
                    id: "a1".into(),
                    blocks,
                    usage: None,
                },
                window,
                cx,
            );
        });
    });
    frame(visual);
    assert!(visual.debug_bounds("agent-turn-steps:u1:1").is_some());
    assert!(visual.debug_bounds("agent-tool-card:tc2").is_none());

    let g2_bounds = visual.debug_bounds("agent-turn-steps:u1:1").unwrap();
    visual.simulate_click(g2_bounds.center(), Modifiers::none());
    frame(visual);
    assert!(visual.debug_bounds("agent-tool-card:tc2").is_some());

    // Final answer arrives -> auto-collapses both Group 1 and Group 2.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut blocks = group1_blocks_done.clone();
            blocks.push(AssistantBlock::Text {
                text: "Intermediate summary with more streamed tokens.".into(),
            });
            blocks.push(AssistantBlock::Thinking {
                thinking: "Updating lib.rs".into(),
                redacted: false,
            });
            blocks.push(edit_tool("tc2", "src/lib.rs", ToolCallStatus::Completed));
            let long_final_answer = format!(
                "Final answer complete.\n\n{}",
                "Detail line explaining the fix across modules.\n\n".repeat(35)
            );
            blocks.push(AssistantBlock::Text {
                text: long_final_answer,
            });
            this.apply_agent_event(
                AgentEvent::MessageEnded {
                    item: TranscriptItem::Assistant {
                        id: "a1".into(),
                        blocks,
                        model: None,
                        provider: None,
                        usage: None,
                        stop_reason: Some("end_turn".into()),
                        error_message: None,
                        streaming: false,
                        timestamp_ms: None,
                        duration_ms: None,
                    },
                },
                window,
                cx,
            );
            this.apply_agent_event(AgentEvent::AgentSettled { aborted: false }, window, cx);
        });
    });
    frame(visual);

    visual.update(|_, cx| {
        let tv = workspace.read(cx).agent_panel.transcript_view.read(cx);
        assert!(!tv.is_group_expanded("u1"));
        assert!(!tv.is_group_expanded("u1:1"));
        assert!(
            tv.row_index_of_assistant_text_containing("Intermediate summary")
                .is_some()
        );
        assert!(
            tv.row_index_of_assistant_text_containing("Final answer complete.")
                .is_some()
        );
    });

    // 6. Scroll up (unfollow tail): Turn 2 new text collapses Turn 2 without collapsing Turn 1's expanded group.
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.transcript_view.update(cx, |tv, cx| {
                tv.scroll_to_top(cx);
            });
        });
    });
    wait(visual, "scrolled back to top", |visual| {
        visual.debug_bounds("agent-turn-steps:u1").is_some()
    })?;
    let g1_bounds = visual.debug_bounds("agent-turn-steps:u1").unwrap();
    visual.simulate_click(g1_bounds.center(), Modifiers::none());
    frame(visual);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.transcript_view.update(cx, |tv, cx| {
                assert!(
                    tv.list_state().max_offset_for_scrollbar().y > px(0.),
                    "transcript should overflow viewport before testing scrolled-up isolation"
                );
                assert!(
                    !tv.list_state().is_following_tail(),
                    "transcript should remain unfollowed after scroll_to_top + frame"
                );
                let _ = cx;
            });
            this.apply_agent_event(
                AgentEvent::RunStateChanged(AgentRunState::Streaming),
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::MessageStarted {
                    item: TranscriptItem::User {
                        id: "u2".into(),
                        text: "Next turn".into(),
                        timestamp_ms: None,
                    },
                },
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::MessageStarted {
                    item: TranscriptItem::Assistant {
                        id: "a2".into(),
                        blocks: vec![
                            AssistantBlock::Thinking {
                                thinking: "Step 1".into(),
                                redacted: false,
                            },
                            edit_tool("tc3", "src/lib.rs", ToolCallStatus::Completed),
                        ],
                        model: None,
                        provider: None,
                        usage: None,
                        stop_reason: None,
                        error_message: None,
                        streaming: true,
                        timestamp_ms: None,
                        duration_ms: None,
                    },
                },
                window,
                cx,
            );
        });
    });
    frame(visual);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::MessageUpdated {
                    id: "a2".into(),
                    blocks: vec![
                        AssistantBlock::Thinking {
                            thinking: "Step 1".into(),
                            redacted: false,
                        },
                        edit_tool("tc3", "src/lib.rs", ToolCallStatus::Completed),
                        AssistantBlock::Text {
                            text: "Turn 2 reply.".into(),
                        },
                    ],
                    usage: None,
                },
                window,
                cx,
            );
            this.apply_agent_event(AgentEvent::AgentSettled { aborted: true }, window, cx);
        });
    });
    frame(visual);

    visual.update(|_, cx| {
        let tv = workspace.read(cx).agent_panel.transcript_view.read(cx);
        assert!(
            tv.is_group_expanded("u1"),
            "Turn 1 expanded group must stay open when user scrolled up"
        );
        assert!(
            !tv.is_group_expanded("u2"),
            "Turn 2 must stay collapsed including on abort"
        );
    });

    Ok(())
}

#[test]
fn agent_panel_expanded_step_group_renders_unified_box_with_clickable_left_edge() -> Result<()> {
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
            this.apply_agent_event(
                AgentEvent::MessageStarted {
                    item: TranscriptItem::User {
                        id: "u1".into(),
                        text: "Inspect build".into(),
                        timestamp_ms: None,
                    },
                },
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::MessageStarted {
                    item: TranscriptItem::Assistant {
                        id: "a1".into(),
                        blocks: vec![
                            AssistantBlock::Thinking {
                                thinking: "Check build status".into(),
                                redacted: false,
                            },
                            AssistantBlock::ToolCall {
                                id: "tc-gutter-1".into(),
                                name: "bash".into(),
                                arguments: serde_json::json!({ "command": "echo check" }),
                                arguments_raw: String::new(),
                                status: ToolCallStatus::Completed,
                                partial_output: None,
                                output: Some("check\n".into()),
                                is_error: false,
                                duration_ms: Some(12),
                                repo_paths: vec![],
                            },
                            AssistantBlock::Subagent {
                                session_id: "sub-gutter".into(),
                                title: "Refinement".into(),
                                description: Some("Verify lemma".into()),
                                state: crate::agent::protocol::SubagentState::Running,
                                can_cancel: true,
                                latest_activity: Some("lake build".into()),
                            },
                            AssistantBlock::Text {
                                text: "Finished review.".into(),
                            },
                        ],
                        model: None,
                        provider: None,
                        usage: None,
                        stop_reason: Some("end_turn".into()),
                        error_message: None,
                        streaming: false,
                        timestamp_ms: None,
                        duration_ms: Some(400),
                    },
                },
                window,
                cx,
            );
        });
    });
    frame(visual);

    // Collapsed initially: no outer box frame or collapse hitbox rendered.
    let collapsed_summary = visual
        .debug_bounds("agent-turn-steps:u1")
        .expect("collapsed summary bounds");
    assert!(visual.debug_bounds("agent-step-box-hdr:u1").is_none());
    assert!(visual.debug_bounds("agent-step-box-row:u1:0").is_none());
    assert!(
        visual
            .debug_bounds("agent-step-box-collapse-hdr:u1")
            .is_none()
    );

    // Expand the step group.
    visual.simulate_click(collapsed_summary.center(), Modifiers::none());
    frame(visual);

    let summary_bounds = visual
        .debug_bounds("agent-turn-steps:u1")
        .expect("expanded summary bounds");
    let hdr_box = visual
        .debug_bounds("agent-step-box-hdr:u1")
        .expect("header box bounds");
    let row0_box = visual
        .debug_bounds("agent-step-box-row:u1:0")
        .expect("row 0 box bounds");
    let row1_box = visual
        .debug_bounds("agent-step-box-row:u1:1")
        .expect("row 1 box bounds");
    let row2_box = visual
        .debug_bounds("agent-step-box-row:u1:2")
        .expect("row 2 box bounds");
    let c0_bounds = visual
        .debug_bounds("agent-thinking:1:0")
        .expect("thinking child bounds");
    let c1_bounds = visual
        .debug_bounds("agent-tool-card:tc-gutter-1")
        .expect("tool child bounds");
    let c2_bounds = visual
        .debug_bounds("agent-subagent-card:sub-gutter")
        .expect("subagent child bounds");
    let c1_collapse = visual
        .debug_bounds("agent-step-box-collapse:u1:1")
        .expect("child 1 collapse hitbox");
    let c2_collapse = visual
        .debug_bounds("agent-step-box-collapse:u1:2")
        .expect("child 2 collapse hitbox");

    // 1. Zero horizontal indent: inner rows span full width inside the 1px outer border.
    for (label, bounds) in [
        ("thinking", c0_bounds),
        ("tool", c1_bounds),
        ("subagent", c2_bounds),
    ] {
        let delta_left = (bounds.left() - summary_bounds.left()).abs();
        let delta_right = (bounds.right() - summary_bounds.right()).abs();
        assert!(
            delta_left <= px(1.) && delta_right <= px(1.),
            "{label} ({bounds:?}) should align flush with summary ({summary_bounds:?})"
        );
    }

    // 2. Box slices stitch seamlessly with zero vertical gaps.
    assert!(
        (hdr_box.bottom() - row0_box.top()).abs() < px(1.),
        "header box bottom ({hdr_box:?}) should meet row 0 top ({row0_box:?})"
    );
    assert!(
        (row0_box.bottom() - row1_box.top()).abs() < px(1.),
        "row 0 bottom ({row0_box:?}) should meet row 1 top ({row1_box:?})"
    );
    assert!(
        (row1_box.bottom() - row2_box.top()).abs() < px(1.),
        "row 1 bottom ({row1_box:?}) should meet row 2 top ({row2_box:?})"
    );

    // 3. Hovering left-edge collapse hitbox highlights the whole group; moving away clears it.
    visual.simulate_mouse_move(c1_collapse.center(), None, Modifiers::none());
    frame(visual);
    visual.update(|_, cx| {
        let tv = workspace.read(cx).agent_panel.transcript_view.read(cx);
        assert!(
            tv.hovered_step_group().is_some(),
            "hovering left edge should set hovered group"
        );
    });

    visual.simulate_mouse_move(
        point(px(2.), c1_collapse.center().y),
        None,
        Modifiers::none(),
    );
    frame(visual);
    visual.update(|_, cx| {
        let tv = workspace.read(cx).agent_panel.transcript_view.read(cx);
        assert!(
            tv.hovered_step_group().is_none(),
            "moving away from left edge should clear hovered group"
        );
    });

    // 4. Clicking left-edge collapse hitbox collapses the entire group and clears hover.
    visual.simulate_mouse_move(c2_collapse.center(), None, Modifiers::none());
    frame(visual);
    visual.simulate_click(c2_collapse.center(), Modifiers::none());
    frame(visual);
    visual.update(|_, cx| {
        let tv = workspace.read(cx).agent_panel.transcript_view.read(cx);
        assert!(!tv.is_group_expanded("u1"));
        assert!(tv.hovered_step_group().is_none());
    });
    assert!(visual.debug_bounds("agent-tool-card:tc-gutter-1").is_none());
    assert!(visual.debug_bounds("agent-step-box-hdr:u1").is_none());

    Ok(())
}

#[test]
fn agent_panel_collapsed_rows_do_not_overflow_or_clip_at_min_width() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(
        root.join("src/very_long_repository_module_name_for_overflow_check.rs"),
        "pub fn ok() {}\n",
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

    let long_file = "src/very_long_repository_module_name_for_overflow_check.rs";
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::RunStateChanged(AgentRunState::Streaming),
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::MessageStarted {
                    item: TranscriptItem::User {
                        id: "u-narrow-1".into(),
                        text: "Check narrow layout".into(),
                        timestamp_ms: None,
                    },
                },
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::MessageStarted {
                    item: TranscriptItem::Assistant {
                        id: "a-narrow-1".into(),
                        blocks: vec![
                            AssistantBlock::Thinking {
                                thinking: "Inspecting very_long_repository_module_name_for_overflow_check across multiple workspace layers".into(),
                                redacted: false,
                            },
                            AssistantBlock::ToolCall {
                                id: "tc-edit-1".into(),
                                name: "edit".into(),
                                arguments: serde_json::json!({ "path": long_file }),
                                arguments_raw: String::new(),
                                status: ToolCallStatus::Completed,
                                partial_output: None,
                                output: Some("ok".into()),
                                is_error: false,
                                duration_ms: Some(12),
                                repo_paths: vec![long_file.into()],
                            },
                            AssistantBlock::ToolCall {
                                id: "tc-edit-2".into(),
                                name: "write".into(),
                                arguments: serde_json::json!({ "path": "src/beta_module.rs" }),
                                arguments_raw: String::new(),
                                status: ToolCallStatus::Error,
                                partial_output: None,
                                output: Some("failed".into()),
                                is_error: true,
                                duration_ms: Some(45),
                                repo_paths: vec!["src/beta_module.rs".into()],
                            },
                            AssistantBlock::ToolCall {
                                id: "tc-edit-3".into(),
                                name: "edit".into(),
                                arguments: serde_json::json!({ "path": "src/gamma_module.rs" }),
                                arguments_raw: String::new(),
                                status: ToolCallStatus::Completed,
                                partial_output: None,
                                output: Some("ok".into()),
                                is_error: false,
                                duration_ms: Some(8),
                                repo_paths: vec!["src/gamma_module.rs".into()],
                            },
                            AssistantBlock::ToolCall {
                                id: "tc-bash-running".into(),
                                name: "bash".into(),
                                arguments: serde_json::json!({
                                    "command": "cargo test --release --locked --lib very_long_test_filter_name_that_would_otherwise_overflow"
                                }),
                                arguments_raw: String::new(),
                                status: ToolCallStatus::Running,
                                partial_output: None,
                                output: None,
                                is_error: false,
                                duration_ms: None,
                                repo_paths: vec![],
                            },
                        ],
                        model: None,
                        provider: None,
                        usage: None,
                        stop_reason: None,
                        error_message: None,
                        streaming: true,
                        timestamp_ms: None,
                        duration_ms: None,
                    },
                },
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::MessageStarted {
                    item: TranscriptItem::User {
                        id: "u-narrow-2".into(),
                        text: "Single tool call".into(),
                        timestamp_ms: None,
                    },
                },
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::MessageStarted {
                    item: TranscriptItem::Assistant {
                        id: "a-narrow-2".into(),
                        blocks: vec![
                            AssistantBlock::ToolCall {
                                id: "tc-acp-long".into(),
                                name: "Execute comprehensive workspace verification command with long title".into(),
                                arguments: serde_json::json!({ "path": long_file }),
                                arguments_raw: String::new(),
                                status: ToolCallStatus::Completed,
                                partial_output: None,
                                output: Some("ok".into()),
                                is_error: false,
                                duration_ms: Some(123),
                                repo_paths: vec![long_file.into()],
                            },
                            AssistantBlock::Text {
                                text: "Tool completed.".into(),
                            },
                            AssistantBlock::Thinking {
                                thinking: "Single thinking block with an extremely long first line that must truncate cleanly at minimum agent panel width without overflowing".into(),
                                redacted: false,
                            },
                        ],
                        model: None,
                        provider: None,
                        usage: None,
                        stop_reason: Some("end_turn".into()),
                        error_message: None,
                        streaming: false,
                        timestamp_ms: None,
                        duration_ms: None,
                    },
                },
                window,
                cx,
            );
        });
    });
    frame(visual);

    let transcript_bounds = visual
        .debug_bounds("agent-transcript")
        .expect("transcript bounds");
    assert!(
        transcript_bounds.size.width <= px(super::MIN_AGENT_WIDTH + 2.0),
        "expected narrow transcript width <= MIN_AGENT_WIDTH, got {:?}",
        transcript_bounds.size.width
    );

    let summary_bounds = visual
        .debug_bounds("agent-turn-steps:u-narrow-1")
        .expect("running summary row");
    let edits_bounds = visual
        .debug_bounds("agent-turn-steps-edits:u-narrow-1")
        .expect("running edits badge");
    let count_bounds = visual
        .debug_bounds("agent-turn-steps-count:u-narrow-1")
        .expect("running step count badge");
    let errors_bounds = visual
        .debug_bounds("agent-turn-steps-errors:u-narrow-1")
        .expect("running error badge");

    for (label, b) in [
        ("summary", summary_bounds),
        ("edits", edits_bounds),
        ("count", count_bounds),
        ("errors", errors_bounds),
    ] {
        assert!(
            b.size.width > px(0.),
            "{label} badge must have positive width"
        );
        assert!(
            b.right() <= transcript_bounds.right() + px(0.5)
                && b.right() <= summary_bounds.right() + px(0.5),
            "{label} badge overflowed: {b:?} vs summary={summary_bounds:?} transcript={transcript_bounds:?}"
        );
    }

    let tool_card = visual
        .debug_bounds("agent-tool-card:tc-acp-long")
        .expect("standalone long ACP tool card");
    let tool_duration = visual
        .debug_bounds("agent-tool-duration:tc-acp-long")
        .expect("tool duration");
    let tool_chevron = visual
        .debug_bounds("agent-tool-chevron:tc-acp-long")
        .expect("tool chevron");

    for (label, b) in [
        ("tool_card", tool_card),
        ("tool_duration", tool_duration),
        ("tool_chevron", tool_chevron),
    ] {
        assert!(b.size.width > px(0.), "{label} must have positive width");
        assert!(
            b.right() <= transcript_bounds.right() + px(0.5)
                && b.right() <= tool_card.right() + px(0.5),
            "{label} clipped or overflowed: {b:?} vs card={tool_card:?} transcript={transcript_bounds:?}"
        );
    }

    let thinking_bounds = visual
        .debug_bounds("agent-thinking:3:2")
        .expect("standalone thinking row");
    assert!(
        thinking_bounds.right() <= transcript_bounds.right() + px(0.5),
        "thinking row overflowed: {thinking_bounds:?} vs {transcript_bounds:?}"
    );

    Ok(())
}

fn write_mock_acp_shared_pool_script(dir: &Path, log_path: &Path) -> Result<PathBuf> {
    let script_path = dir.join("mock_acp_shared_pool.py");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, sys

LOG_PATH = {log_path:?}

if "--version" in sys.argv:
    print("acp-shared-pool-mock 1.0")
    sys.exit(0)

def log(entry):
    entry["pid"] = os.getpid()
    with open(LOG_PATH, "a", encoding="utf-8") as f:
        f.write(json.dumps(entry) + "\n")

def emit(obj):
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()

session_seq = 0
perm_seq = 0
pending_prompts = {{}}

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
                    "sessionCapabilities": {{"list": {{}}, "fork": {{}}, "close": {{}}}},
                }},
            }},
        }})
    elif method == "session/new":
        session_seq += 1
        sid = f"acp-sess-{{session_seq}}"
        emit({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "sessionId": sid,
                "modes": {{
                    "currentModeId": "code",
                    "availableModes": [{{"id": "code", "name": "Code"}}],
                }},
                "configOptions": [],
            }},
        }})
    elif method == "session/list":
        emit({{"jsonrpc": "2.0", "id": req_id, "result": {{"sessions": []}}}})
    elif method == "session/prompt":
        sid = params.get("sessionId")
        prompt_items = params.get("prompt") or []
        prompt_text = " ".join(p.get("text", "") for p in prompt_items if p.get("type") == "text")
        if "stream-slow" in prompt_text:
            perm_seq += 1
            perm_id = f"perm-{{perm_seq}}"
            pending_prompts[perm_id] = (req_id, sid, prompt_text)
            emit({{
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {{
                    "sessionId": sid,
                    "update": {{
                        "sessionUpdate": "agent_message_chunk",
                        "content": {{"type": "text", "text": f"Streaming in {{sid}}..."}},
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
                        "toolCallId": f"tc-{{perm_seq}}",
                        "title": "Confirm step",
                        "kind": "edit",
                    }},
                    "options": [
                        {{"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"}},
                        {{"optionId": "reject_once", "name": "Reject", "kind": "reject_once"}},
                    ],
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
                        "content": {{"type": "text", "text": f"Reply in {{sid}}: {{prompt_text}}"}},
                    }},
                }},
            }})
            emit({{"jsonrpc": "2.0", "id": req_id, "result": {{"stopReason": "end_turn"}}}})
    elif method is None and req_id in pending_prompts:
        pid, sid, _ = pending_prompts.pop(req_id)
        emit({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "agent_message_chunk",
                    "content": {{"type": "text", "text": " Slow stream done."}},
                }},
            }},
        }})
        emit({{"jsonrpc": "2.0", "id": pid, "result": {{"stopReason": "end_turn"}}}})
    elif method == "session/close":
        emit({{"jsonrpc": "2.0", "id": req_id, "result": {{}}}})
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
fn agent_panel_cross_project_keep_alive_and_shared_acp_process() -> Result<()> {
    use crate::agent::protocol::{DeliveryMode, InteractionResponse};

    let fixture = tempfile::tempdir()?;
    let repo_a = fixture.path().join("repo-a");
    let repo_b = fixture.path().join("repo-b");
    fs::create_dir_all(&repo_a)?;
    fs::create_dir_all(&repo_b)?;
    fs::write(repo_a.join("README.md"), "# Repo A\n")?;
    fs::write(repo_b.join("README.md"), "# Repo B\n")?;
    init_git_repo(&repo_a)?;
    init_git_repo(&repo_b)?;

    let acp_log = fixture.path().join("acp_shared_pool.jsonl");
    let mock_acp = write_mock_acp_shared_pool_script(fixture.path(), &acp_log)?;
    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = {:?}\n",
        mock_acp.to_string_lossy()
    );

    let (app, workspace, handle) = setup_workspace(&repo_a, &config_toml, None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let actual_repo_a = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_ref()
            .unwrap()
            .root
            .to_string_lossy()
            .into_owned()
    });

    // Open agent panel in Repo A and start a streaming session waiting on permission.
    visual.update(|window, cx| window.dispatch_action(Box::new(ToggleAgentPanel), cx));
    wait(visual, "Repo A ACP session idle", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.active_handle.is_some()
                && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                && ws.agent_panel.snapshot.session_id.as_deref() == Some("acp-sess-1")
        })
    })?;

    let handle_a_id = visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let id = this.agent_panel.active_handle.as_ref().unwrap().id;
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("stream-slow in A", window, cx);
            });
            this.send_agent_prompt(DeliveryMode::Normal, window, cx);
            id
        })
    });

    wait(
        visual,
        "Repo A ACP streaming with pending permission",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.is_streaming_or_active()
                    && ws.agent_panel.pending_interaction.is_some()
                    && transcript_contains_assistant_text(
                        &ws.agent_panel.transcript,
                        "Streaming in acp-sess-1...",
                    )
            })
        },
    )?;

    // Switch repository to Repo B via the real open_repository lifecycle path.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_repository(
                Location {
                    root: repo_b.clone(),
                    file: None,
                },
                window,
                cx,
            );
        });
    });
    wait(visual, "switched workspace to Repo B", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .repository
                .as_ref()
                .is_some_and(|r| r.root.ends_with("repo-b"))
        })
    })?;
    let actual_repo_b = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_ref()
            .unwrap()
            .root
            .to_string_lossy()
            .into_owned()
    });

    // Repo A's streaming session must stay alive in background_sessions across repository switch.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            assert!(
                this.agent_panel
                    .background_sessions
                    .contains_key(&handle_a_id),
                "Repo A session must remain in background_sessions after switching to Repo B"
            );
            if !this.agent_panel_open() {
                this.toggle_agent_panel(window, cx);
            }
        });
    });

    wait(
        visual,
        "Repo B ACP session idle on shared process",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.active_handle.is_some()
                    && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                    && ws.agent_panel.snapshot.session_id.as_deref() == Some("acp-sess-2")
            })
        },
    )?;

    let handle_b_id = visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let id = this.agent_panel.active_handle.as_ref().unwrap().id;
            assert_ne!(id, handle_a_id);
            assert!(
                this.agent_panel
                    .background_sessions
                    .contains_key(&handle_a_id)
            );
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("hello B", window, cx);
            });
            this.send_agent_prompt(DeliveryMode::Normal, window, cx);
            id
        })
    });

    wait(visual, "Repo B ACP reply settled", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                && !ws.agent_panel.is_streaming_or_active()
                && transcript_contains_assistant_text(
                    &ws.agent_panel.transcript,
                    "Reply in acp-sess-2: hello B",
                )
        })
    })?;

    // Inspect ACP log: single initialize, identical PID, distinct cwds per session/new.
    let log_raw = fs::read_to_string(&acp_log)?;
    let entries: Vec<serde_json::Value> = log_raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let pids: std::collections::HashSet<u64> =
        entries.iter().filter_map(|e| e["pid"].as_u64()).collect();
    assert_eq!(
        pids.len(),
        1,
        "expected single shared ACP PID, got {entries:?}"
    );
    let init_count = entries
        .iter()
        .filter(|e| e["method"].as_str() == Some("initialize"))
        .count();
    assert_eq!(init_count, 1, "expected single initialize, got {entries:?}");
    let new_cwds: Vec<String> = entries
        .iter()
        .filter(|e| e["method"].as_str() == Some("session/new"))
        .filter_map(|e| e["params"]["cwd"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        new_cwds,
        vec![actual_repo_a, actual_repo_b],
        "expected session/new cwds for Repo A and Repo B"
    );

    // Switch back to Repo A -> restores Repo A's live session seamlessly while preserving Repo B in background.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_repository(
                Location {
                    root: repo_a.clone(),
                    file: None,
                },
                window,
                cx,
            );
        });
    });
    wait(
        visual,
        "Repo A live session restored on switch back",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.repository
                    .as_ref()
                    .is_some_and(|r| r.root.ends_with("repo-a"))
                    && ws.agent_panel.active_handle.as_ref().map(|h| h.id) == Some(handle_a_id)
            })
        },
    )?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            assert_eq!(
                this.agent_panel.snapshot.session_id.as_deref(),
                Some("acp-sess-1")
            );
            assert!(
                this.agent_panel
                    .background_sessions
                    .contains_key(&handle_b_id)
            );
            assert!(this.agent_panel.pending_interaction.is_some());
            let req_id = match this.agent_panel.pending_interaction.as_ref().unwrap() {
                crate::agent::protocol::InteractionRequest::Permission { id, .. } => id.clone(),
                other => panic!("expected Permission interaction, got {other:?}"),
            };
            this.respond_agent_interaction(
                InteractionResponse::Value {
                    id: req_id,
                    value: "allow_once".into(),
                },
                window,
                cx,
            );
        });
    });

    wait(
        visual,
        "Repo A restored session finishes streaming",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                    && !ws.agent_panel.is_streaming_or_active()
                    && transcript_contains_assistant_text(
                        &ws.agent_panel.transcript,
                        "Streaming in acp-sess-1... Slow stream done.",
                    )
            })
        },
    )?;

    Ok(())
}

#[test]
fn agent_panel_post_submit_prompt_in_flight_and_starting_keep_alive() -> Result<()> {
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub,
        protocol::{AgentCapabilities, AgentSessionSnapshot, DeliveryMode},
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let pi_log = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &pi_log, &root)?;
    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"codex\"\n[agent.profiles.codex]\nlabel = \"Codex\"\nprotocol = \"acp\"\ncommand = \"codex-acp\"\n[agent.profiles.pi]\nlabel = \"Pi\"\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
        mock_pi.to_string_lossy()
    );
    let (app, workspace, handle) = setup_workspace(&root, &config_toml, None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile_codex = AgentProfile {
        id: "codex".into(),
        label: "Codex".into(),
        protocol: AgentProtocol::Acp,
        command: "codex-acp".into(),
        args: Vec::new(),
        env: Default::default(),
    };

    // Case 1: Prompt submitted (prompt_in_flight == true) before RunStateChanged(Streaming) arrives.
    let inflight_driver = MockBatch2Driver::new(AgentCapabilities {
        supports_session_switching: true,
        supports_session_close: true,
        ..Default::default()
    });
    let inflight_handle_id = visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile_codex.clone(),
                AgentEndpoint::Local,
                inflight_driver.clone(),
            );
            this.attach_agent_handle(h.clone(), window, cx);
            h.id
        })
    });
    inflight_driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("codex-inflight-1".into()),
            is_streaming: false,
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    wait(
        visual,
        "inflight codex session ready with empty transcript",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.snapshot.session_id.as_deref() == Some("codex-inflight-1")
                    && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
            })
        },
    )?;
    let _ = inflight_driver.take_commands();

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("prompt before streaming event", window, cx);
            });
            this.send_agent_prompt(DeliveryMode::Normal, window, cx);
            assert!(this.agent_panel.prompt_in_flight);
            assert!(matches!(this.agent_panel.run_state, AgentRunState::Idle));

            // Immediately switch profile BEFORE RunStateChanged(Streaming) arrives.
            this.select_agent_profile("pi".into(), window, cx);
            assert!(
                this.agent_panel
                    .background_sessions
                    .contains_key(&inflight_handle_id),
                "prompt_in_flight session must stay alive in background_sessions"
            );
            let bg = &this.agent_panel.background_sessions[&inflight_handle_id];
            assert!(bg.prompt_in_flight);
            assert!(bg.is_streaming_or_active());
        });
    });

    let inflight_cmds = inflight_driver.take_commands();
    assert!(
        inflight_cmds
            .iter()
            .any(|c| matches!(c, AgentCommand::Prompt { .. }))
    );
    assert!(
        !inflight_cmds.iter().any(|c| matches!(
            c,
            AgentCommand::CloseSession { .. } | AgentCommand::Shutdown
        )),
        "prompt_in_flight session must not receive CloseSession/Shutdown: {inflight_cmds:?}"
    );

    // Case 2: Session in AgentRunState::Starting stays alive on profile switch even with supports_session_close.
    let starting_driver = MockBatch2Driver::new(AgentCapabilities {
        supports_session_switching: true,
        supports_session_close: true,
        ..Default::default()
    });
    let starting_handle_id = visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            if let Some(old) = this.agent_panel.active_handle.take() {
                this.agent_panel.event_task = gpui::Task::ready(());
                _ = old.driver.send(AgentCommand::Shutdown);
                this.agent_panel.hub.remove(old.id);
            }
            this.agent_panel.reset_session_view_state(cx);
            this.session.agent_profile = Some("codex".into());
            this.agent_panel.run_state = AgentRunState::Starting;
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile_codex.clone(),
                AgentEndpoint::Local,
                starting_driver.clone(),
            );
            this.attach_agent_handle(h.clone(), window, cx);
            assert!(matches!(
                this.agent_panel.run_state,
                AgentRunState::Starting
            ));

            this.select_agent_profile("pi".into(), window, cx);
            assert!(
                this.agent_panel.background_sessions.contains_key(&h.id),
                "Starting session must stay alive in background_sessions"
            );
            h.id
        })
    });
    let starting_cmds = starting_driver.take_commands();
    assert!(
        !starting_cmds.iter().any(|c| matches!(
            c,
            AgentCommand::CloseSession { .. } | AgentCommand::Shutdown
        )),
        "Starting session must not receive CloseSession/Shutdown: {starting_cmds:?}"
    );
    visual.update(|_, cx| {
        assert!(
            workspace
                .read(cx)
                .agent_panel
                .background_sessions
                .contains_key(&starting_handle_id)
        );
    });

    Ok(())
}

#[test]
fn agent_panel_switch_and_new_preserve_dynamic_capabilities_on_occupied_and_abort() -> Result<()> {
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub,
        protocol::{AgentCapabilities, AgentSessionSnapshot},
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(&root, "[lsp]\nenabled = false\n", None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile_acp = AgentProfile {
        id: "acp".into(),
        label: "ACP".into(),
        protocol: AgentProtocol::Acp,
        command: "mock-acp".into(),
        args: Vec::new(),
        env: Default::default(),
    };
    let caps = AgentCapabilities {
        supports_session_switching: true,
        supports_fork: true,
        supports_session_fork: true,
        ..Default::default()
    };
    let driver = MockBatch2Driver::new(caps.clone());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile_acp.clone(),
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.attach_agent_handle(h, window, cx);
        });
    });
    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("sess-orig".into()),
            is_streaming: false,
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: vec![TranscriptItem::User {
            id: "u1".into(),
            text: "Msg before new".into(),
            timestamp_ms: None,
        }],
    });
    wait(visual, "initial session ready", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.snapshot.session_id.as_deref() == Some("sess-orig")
                && ws.agent_panel.capabilities.supports_fork
                && ws.agent_panel.capabilities.supports_session_fork
        })
    })?;
    let _ = driver.take_commands();

    // start_new_agent_session on an idle session with empty transcript preserves dynamic capabilities.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.transcript.clear();
            this.start_new_agent_session(window, cx);
            assert!(this.agent_panel.capabilities.supports_fork);
            assert!(this.agent_panel.capabilities.supports_session_fork);
            assert!(matches!(
                this.agent_panel.run_state,
                AgentRunState::Starting
            ));
        });
    });
    assert!(
        driver
            .take_commands()
            .iter()
            .any(|c| matches!(c, AgentCommand::NewSession))
    );

    // Emit Ready with non-empty transcript, then switch to an occupied session -> can_fork == true.
    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("sess-2".into()),
            is_streaming: false,
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: vec![TranscriptItem::User {
            id: "u2".into(),
            text: "Msg before occupied".into(),
            timestamp_ms: None,
        }],
    });
    wait(visual, "sess-2 ready", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .snapshot
                .session_id
                .as_deref()
                == Some("sess-2")
        })
    })?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.switch_agent_session(PathBuf::from("occupied-sess"), window, cx);
            assert!(this.agent_panel.capabilities.supports_fork);
            assert!(this.agent_panel.capabilities.supports_session_fork);
        });
    });
    driver.emit(AgentEvent::SessionOccupied {
        session_id: "occupied-sess".into(),
        message: "Session occupied by another process".into(),
        can_read: false,
    });
    wait(
        visual,
        "SessionOccupied sets read_only_session with can_fork",
        |visual| {
            visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .agent_panel
                    .read_only_session
                    .as_ref()
                    .is_some_and(|ro| ro.session_id == "occupied-sess" && ro.can_fork)
            })
        },
    )?;
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert!(ws.agent_panel.capabilities.supports_fork);
        assert!(ws.agent_panel.capabilities.supports_session_fork);
    });

    // Restore sess-3, then switch and emit SwitchSessionAborted -> rollback preserves capabilities.
    visual.update(|_, cx| {
        workspace.update(cx, |this, _| {
            this.agent_panel.read_only_session = None;
        });
    });
    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("sess-3".into()),
            is_streaming: false,
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: vec![TranscriptItem::User {
            id: "u3".into(),
            text: "Msg before abort".into(),
            timestamp_ms: None,
        }],
    });
    wait(visual, "sess-3 ready", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .snapshot
                .session_id
                .as_deref()
                == Some("sess-3")
        })
    })?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.switch_agent_session(PathBuf::from("bad-sess"), window, cx);
            assert!(this.agent_panel.capabilities.supports_fork);
            assert!(this.agent_panel.capabilities.supports_session_fork);
        });
    });
    driver.emit(AgentEvent::SwitchSessionAborted {
        error: Some("load failed".into()),
    });
    wait(
        visual,
        "SwitchSessionAborted rolls back transcript and capabilities",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.snapshot.session_id.as_deref() == Some("sess-3")
                    && ws.agent_panel.transcript.len() == 1
                    && ws.agent_panel.capabilities.supports_fork
                    && ws.agent_panel.capabilities.supports_session_fork
                    && ws.agent_panel.last_error.as_deref() == Some("load failed")
            })
        },
    )?;

    Ok(())
}

#[test]
fn agent_panel_failed_run_state_shows_diagnostic_when_empty_and_banner_when_nonempty() -> Result<()>
{
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub,
        protocol::{AgentCapabilities, AgentSessionSnapshot},
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(&root, "[lsp]\nenabled = false\n", None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    wait(visual, "repository opened", |visual| {
        visual.update(|_, cx| workspace.read(cx).repository.is_some())
    })?;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile = AgentProfile {
        id: "acp".into(),
        label: "ACP".into(),
        protocol: AgentProtocol::Acp,
        command: "mock-acp".into(),
        args: Vec::new(),
        env: Default::default(),
    };
    let driver = MockBatch2Driver::new(AgentCapabilities::default());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile.clone(),
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.attach_agent_handle(h, window, cx);
            cx.notify();
        });
    });

    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("sess-fail".into()),
            is_streaming: false,
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    wait(visual, "empty session ready", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel_open()
                && ws.agent_panel.active_handle.is_some()
                && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
        })
    })?;

    driver.emit(AgentEvent::RunStateChanged(AgentRunState::Failed(
        "auth failed: please sign in".into(),
    )));
    wait(
        visual,
        "Failed state renders diagnostic card when empty",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.active_handle.is_some()
                    && matches!(ws.agent_panel.run_state, AgentRunState::Failed(_))
                    && ws.agent_panel.transcript.is_empty()
            }) && visual.debug_bounds("agent-diagnostic-card").is_some()
                && visual.debug_bounds("agent-error-banner").is_none()
                && visual.debug_bounds("agent-status-banner").is_none()
        },
    )?;

    driver.emit(AgentEvent::MessageStarted {
        item: TranscriptItem::User {
            id: "u-fail".into(),
            text: "Hello before failure".into(),
            timestamp_ms: None,
        },
    });
    wait(
        visual,
        "Failed state switches to status banner when transcript non-empty",
        |visual| {
            visual.update(|_, cx| !workspace.read(cx).agent_panel.transcript.is_empty())
                && visual.debug_bounds("agent-diagnostic-card").is_none()
                && visual.debug_bounds("agent-status-banner").is_some()
        },
    )?;

    Ok(())
}

#[test]
fn agent_panel_exited_and_abort_settled_reset_state_and_clear_interactions() -> Result<()> {
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub,
        protocol::{AgentCapabilities, AgentSessionSnapshot, InteractionRequest},
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(&root, "[lsp]\nenabled = false\n", None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile = AgentProfile {
        id: "acp".into(),
        label: "ACP".into(),
        protocol: AgentProtocol::Acp,
        command: "mock-acp".into(),
        args: Vec::new(),
        env: Default::default(),
    };
    let driver = MockBatch2Driver::new(AgentCapabilities::default());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile.clone(),
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.attach_agent_handle(h, window, cx);
        });
    });
    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("sess-exit".into()),
            is_streaming: false,
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    wait(visual, "session ready", |visual| {
        visual.update(|_, cx| {
            matches!(
                workspace.read(cx).agent_panel.run_state,
                AgentRunState::Idle
            )
        })
    })?;

    // Part A: Exited transitions Compacting -> Closed, resets flags, clears pending interaction & queue.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.run_state = AgentRunState::Compacting;
            this.agent_panel.snapshot.is_compacting = true;
            this.agent_panel.prompt_in_flight = true;
            this.agent_panel.session_loading = true;
            this.apply_agent_event(
                AgentEvent::InteractionRequested(InteractionRequest::Confirm {
                    id: "req-1".into(),
                    title: "Confirm 1".into(),
                    message: "Proceed?".into(),
                    timeout_ms: None,
                }),
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::InteractionRequested(InteractionRequest::Confirm {
                    id: "req-2".into(),
                    title: "Confirm 2".into(),
                    message: "Next?".into(),
                    timeout_ms: None,
                }),
                window,
                cx,
            );
            assert!(this.agent_panel.pending_interaction.is_some());
            assert_eq!(this.agent_panel.pending_interaction_queue.len(), 1);
        });
    });
    driver.emit(AgentEvent::Exited {
        stderr_tail: "process terminated".into(),
    });
    wait(
        visual,
        "Exited transitions Compacting -> Closed and clears interactions",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                matches!(ws.agent_panel.run_state, AgentRunState::Closed)
                    && !ws.agent_panel.snapshot.is_compacting
                    && !ws.agent_panel.prompt_in_flight
                    && !ws.agent_panel.session_loading
                    && ws.agent_panel.pending_interaction.is_none()
                    && ws.agent_panel.pending_interaction_queue.is_empty()
                    && ws.agent_panel.last_error.as_deref() == Some("process terminated")
            })
        },
    )?;

    // Part B: abort_agent_run and AgentSettled { aborted: true } clear pending_interaction & queue.
    let driver2 = MockBatch2Driver::new(AgentCapabilities::default());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.reset_session_view_state(cx);
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile.clone(),
                AgentEndpoint::Local,
                driver2.clone(),
            );
            this.attach_agent_handle(h, window, cx);
            this.agent_panel.run_state = AgentRunState::Streaming;
            this.apply_agent_event(
                AgentEvent::InteractionRequested(InteractionRequest::Confirm {
                    id: "req-abort-1".into(),
                    title: "Confirm".into(),
                    message: "Proceed?".into(),
                    timeout_ms: None,
                }),
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::InteractionRequested(InteractionRequest::Confirm {
                    id: "req-abort-2".into(),
                    title: "Confirm 2".into(),
                    message: "Proceed 2?".into(),
                    timeout_ms: None,
                }),
                window,
                cx,
            );
            assert!(this.agent_panel.pending_interaction.is_some());
            assert_eq!(this.agent_panel.pending_interaction_queue.len(), 1);

            this.abort_agent_run(window, cx);
            assert!(this.agent_panel.pending_interaction.is_none());
            assert!(this.agent_panel.pending_interaction_queue.is_empty());

            // Also verify AgentSettled { aborted: true } clears late-arriving interactions.
            this.apply_agent_event(
                AgentEvent::InteractionRequested(InteractionRequest::Confirm {
                    id: "req-late-1".into(),
                    title: "Late".into(),
                    message: "Late?".into(),
                    timeout_ms: None,
                }),
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::InteractionRequested(InteractionRequest::Confirm {
                    id: "req-late-2".into(),
                    title: "Late 2".into(),
                    message: "Late 2?".into(),
                    timeout_ms: None,
                }),
                window,
                cx,
            );
            assert!(this.agent_panel.pending_interaction.is_some());
            assert_eq!(this.agent_panel.pending_interaction_queue.len(), 1);

            this.apply_agent_event(AgentEvent::AgentSettled { aborted: true }, window, cx);
            assert!(this.agent_panel.pending_interaction.is_none());
            assert!(this.agent_panel.pending_interaction_queue.is_empty());
        });
    });
    assert!(
        driver2
            .take_commands()
            .iter()
            .any(|c| matches!(c, AgentCommand::Abort))
    );

    Ok(())
}

#[test]
fn agent_panel_edit_preserves_images_and_abort_restores_local_queued_prompts() -> Result<()> {
    use super::ContextAttachment;
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub,
        protocol::{
            AgentCapabilities, AgentImage, AgentSessionSnapshot, DeliveryMode, ForkMessage,
        },
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(&root, "[lsp]\nenabled = false\n", None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile = AgentProfile {
        id: "acp".into(),
        label: "ACP".into(),
        protocol: AgentProtocol::Acp,
        command: "mock-acp".into(),
        args: Vec::new(),
        env: Default::default(),
    };
    let driver = MockBatch2Driver::new(AgentCapabilities {
        supports_fork: true,
        supports_steering: false,
        ..Default::default()
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile.clone(),
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.attach_agent_handle(h, window, cx);
        });
    });

    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("sess-edit-img".into()),
            is_streaming: false,
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: vec![TranscriptItem::User {
            id: "u1".into(),
            text: "Original question".into(),
            timestamp_ms: None,
        }],
    });
    driver.emit(AgentEvent::ForkMessagesUpdated(vec![ForkMessage {
        entry_id: "entry-1".into(),
        text: "Original question".into(),
    }]));
    wait(visual, "ready with fork messages", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                && ws.agent_panel.fork_messages.len() == 1
        })
    })?;
    let _ = driver.take_commands();

    // #11: in-place edit preserves attached images across Fork -> Forked.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.edit_agent_from_entry("entry-1".into(), 0, window, cx);
            this.agent_panel.attachments.push(ContextAttachment::Image {
                id: 1,
                label: "screenshot.png".into(),
                mime_type: "image/png".into(),
                base64_data: "AQID".into(),
                thumbnail: None,
            });
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("Edited with image", window, cx);
            });
            this.send_agent_prompt(DeliveryMode::Normal, window, cx);
            let submitting = this
                .agent_panel
                .pending_edit
                .as_ref()
                .and_then(|e| e.submitting.as_ref())
                .expect("pending_edit.submitting set");
            assert_eq!(submitting.text, "Edited with image");
            assert_eq!(
                submitting.images,
                vec![AgentImage {
                    data: "AQID".into(),
                    mime_type: "image/png".into(),
                }]
            );
        });
    });
    assert!(
        driver
            .take_commands()
            .iter()
            .any(|c| matches!(c, AgentCommand::Fork { entry_id } if entry_id == "entry-1"))
    );

    driver.emit(AgentEvent::Forked {
        restored_text: "Original question".into(),
    });
    wait(
        visual,
        "Forked dispatches Prompt with preserved image",
        |visual| visual.update(|_, cx| workspace.read(cx).agent_panel.pending_edit.is_none()),
    )?;
    let cmds_after_fork = driver.take_commands();
    assert!(
        cmds_after_fork.iter().any(|c| matches!(
            c,
            AgentCommand::Prompt { text, delivery: DeliveryMode::Normal, images }
                if text == "Edited with image"
                    && images == &[AgentImage { data: "AQID".into(), mime_type: "image/png".into() }]
        )),
        "expected Prompt with preserved image after Forked, got {cmds_after_fork:?}"
    );

    // #13: AgentSettled { aborted: true } restores local_queued_prompts (text + image) to composer.
    driver.emit(AgentEvent::RunStateChanged(AgentRunState::Streaming));
    wait(visual, "streaming before local queue", |visual| {
        visual.update(|_, cx| {
            matches!(
                workspace.read(cx).agent_panel.run_state,
                AgentRunState::Streaming
            )
        })
    })?;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.attachments.push(ContextAttachment::Image {
                id: 2,
                label: "queued.jpg".into(),
                mime_type: "image/jpeg".into(),
                base64_data: "BAUG".into(),
                thumbnail: None,
            });
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("queued follow-up", window, cx);
            });
            this.send_agent_prompt(DeliveryMode::Normal, window, cx);
            assert_eq!(this.agent_panel.local_queued_prompts.len(), 1);
            assert!(this.agent_panel.attachments.is_empty());
            assert!(this.agent_panel.composer_input.read(cx).value().is_empty());
        });
    });

    driver.emit(AgentEvent::AgentSettled { aborted: true });
    wait(
        visual,
        "aborted settle restores local_queued_prompts to composer",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.local_queued_prompts.is_empty()
                    && ws.agent_panel.composer_input.read(cx).value().as_str() == "queued follow-up"
                    && ws.agent_panel.attachments.iter().any(|att| {
                        matches!(
                            att,
                            ContextAttachment::Image { mime_type, base64_data, .. }
                                if mime_type == "image/jpeg" && base64_data == "BAUG"
                        )
                    })
            })
        },
    )?;

    Ok(())
}

#[test]
fn agent_panel_docked_queue_strip_controls_and_send_now_shortcut() -> Result<()> {
    use super::ContextAttachment;
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub,
        protocol::{AgentCapabilities, AgentImage, AgentSessionSnapshot, DeliveryMode},
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(&root, "[lsp]\nenabled = false\n", None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile = AgentProfile {
        id: "acp".into(),
        label: "ACP".into(),
        protocol: AgentProtocol::Acp,
        command: "mock-acp".into(),
        args: Vec::new(),
        env: Default::default(),
    };
    let driver = MockBatch2Driver::new(AgentCapabilities {
        supports_steering: false,
        supports_follow_up: false,
        ..Default::default()
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile.clone(),
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.attach_agent_handle(h, window, cx);
        });
    });

    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("sess-queue-strip".into()),
            is_streaming: false,
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: vec![TranscriptItem::User {
            id: "u1".into(),
            text: "Start".into(),
            timestamp_ms: None,
        }],
    });
    wait(visual, "agent ready", |visual| {
        visual.update(|_, cx| {
            matches!(
                workspace.read(cx).agent_panel.run_state,
                AgentRunState::Idle
            )
        })
    })?;

    driver.emit(AgentEvent::RunStateChanged(AgentRunState::Streaming));
    wait(visual, "streaming with shortcut hint", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            matches!(ws.agent_panel.run_state, AgentRunState::Streaming)
                && ws
                    .agent_panel
                    .composer_input
                    .read(cx)
                    .presentation()
                    .placeholder()
                    .contains(super::send_now_shortcut_label())
        })
    })?;

    // Queue 2 messages (first carries file + custom-labeled image attachment).
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.attachments.push(ContextAttachment::File {
                path: "README.md".into(),
            });
            this.agent_panel.attachments.push(ContextAttachment::Image {
                id: 9,
                label: "shot.png".into(),
                mime_type: "image/png".into(),
                base64_data: "AQID".into(),
                thumbnail: None,
            });
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("first queued", window, cx);
            });
            this.send_agent_prompt(DeliveryMode::FollowUp, window, cx);

            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("second queued", window, cx);
            });
            this.send_agent_prompt(DeliveryMode::FollowUp, window, cx);

            assert_eq!(this.agent_panel.local_queued_prompts.len(), 2);
        });
    });

    // Docked queue strip sits cleanly above the composer with per-item controls.
    wait(visual, "queue strip rendered above composer", |visual| {
        visual.debug_bounds("agent-queue-strip").is_some()
            && visual.debug_bounds("agent-composer").is_some()
            && visual.debug_bounds("agent-local-queue-row:0").is_some()
            && visual.debug_bounds("agent-local-queue-row:1").is_some()
            && visual
                .debug_bounds("agent-local-queue-send-now:0")
                .is_some()
            && visual.debug_bounds("agent-local-queue-edit:0").is_some()
            && visual.debug_bounds("agent-local-queue-remove:0").is_some()
    })?;
    let strip_bounds = visual.debug_bounds("agent-queue-strip").unwrap();
    let composer_bounds = visual.debug_bounds("agent-composer").unwrap();
    assert!(
        strip_bounds.bottom() <= composer_bounds.top(),
        "expected queue strip ({strip_bounds:?}) above composer ({composer_bounds:?})"
    );

    // Clicking Edit restores text + lossless attachments ahead of existing draft and focuses composer.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("draft tail", window, cx);
            });
        });
    });
    frame(visual);
    let edit_btn = visual.debug_bounds("agent-local-queue-edit:0").unwrap();
    visual.simulate_click(edit_btn.center(), Modifiers::none());
    wait(
        visual,
        "edit restores queued item ahead of draft",
        |visual| {
            visual.update(|window, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.local_queued_prompts.len() == 1
                && ws.agent_panel.composer_input.read(cx).value().as_str()
                    == "first queued\ndraft tail"
                && ws.agent_panel.attachments.iter().any(|att| {
                    matches!(
                        att,
                        ContextAttachment::Image { label, base64_data, .. }
                            if label == "shot.png" && base64_data == "AQID"
                    )
                })
                && ws.agent_panel.attachments.iter().any(|att| {
                    matches!(att, ContextAttachment::File { path } if path == "README.md")
                })
                && ws
                    .agent_panel
                    .composer_input
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
            })
        },
    )?;

    // Clear composer and queue another item so we have 2 items in queue: "second queued" and "third queued".
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.attachments.clear();
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("third queued", window, cx);
            });
            this.send_agent_prompt(DeliveryMode::FollowUp, window, cx);
            assert_eq!(this.agent_panel.local_queued_prompts.len(), 2);
        });
    });
    frame(visual);
    let _ = driver.take_commands();

    // Send-now on queued row 0 sets pending_immediate_prompt, shows badge row, and emits Abort.
    let send_now_row_btn = visual.debug_bounds("agent-local-queue-send-now:0").unwrap();
    visual.simulate_click(send_now_row_btn.center(), Modifiers::none());
    let mut saw_abort = false;
    wait(
        visual,
        "immediate row visible and Abort emitted",
        |visual| {
            if driver
                .take_commands()
                .iter()
                .any(|c| matches!(c, AgentCommand::Abort))
            {
                saw_abort = true;
            }
            saw_abort
                && visual.debug_bounds("agent-immediate-queue-row").is_some()
                && visual.update(|_, cx| {
                    workspace
                        .read(cx)
                        .agent_panel
                        .pending_immediate_prompt
                        .as_ref()
                        .is_some_and(|p| p.raw_text == "second queued")
                })
        },
    )?;

    // Settling with aborted:true dispatches the immediate prompt and keeps "third queued" in queue.
    driver.emit(AgentEvent::AgentSettled { aborted: true });
    wait(
        visual,
        "immediate prompt dispatched without dumping queue",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.pending_immediate_prompt.is_none()
                    && ws.agent_panel.local_queued_prompts == ["third queued"]
                    && ws.agent_panel.composer_input.read(cx).value().is_empty()
            })
        },
    )?;
    let cmds = driver.take_commands();
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            AgentCommand::Prompt { text, delivery: DeliveryMode::Normal, .. }
                if text == "second queued"
        )),
        "expected immediate prompt dispatch, got {cmds:?}"
    );

    // Ctrl+Enter / Cmd+Enter while streaming interrupts and sends immediately.
    driver.emit(AgentEvent::RunStateChanged(AgentRunState::Streaming));
    wait(visual, "streaming again", |visual| {
        visual.update(|_, cx| {
            matches!(
                workspace.read(cx).agent_panel.run_state,
                AgentRunState::Streaming
            )
        })
    })?;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("urgent interrupt", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    let _ = driver.take_commands();
    visual.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    });
    wait(
        visual,
        "shortcut queued immediate prompt and emitted Abort",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel
                    .pending_immediate_prompt
                    .as_ref()
                    .is_some_and(|p| p.raw_text == "urgent interrupt")
                    && ws.agent_panel.composer_input.read(cx).value().is_empty()
                    && ws.agent_panel.local_queued_prompts == ["third queued"]
            })
        },
    )?;
    assert!(
        driver
            .take_commands()
            .iter()
            .any(|c| matches!(c, AgentCommand::Abort))
    );
    driver.emit(AgentEvent::AgentSettled { aborted: true });
    wait(visual, "shortcut immediate prompt sent", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.pending_immediate_prompt.is_none()
                && ws.agent_panel.local_queued_prompts == ["third queued"]
        })
    })?;
    assert!(driver.take_commands().iter().any(|c| matches!(
        c,
        AgentCommand::Prompt { text, delivery: DeliveryMode::Normal, .. }
            if text == "urgent interrupt"
    )));

    // Footer stays unchanged (Queue + Stop only, no extra Send-now button), and manual Stop restores both pending + queued items.
    driver.emit(AgentEvent::RunStateChanged(AgentRunState::Streaming));
    wait(visual, "streaming for footer and stop test", |visual| {
        visual.update(|_, cx| {
            matches!(
                workspace.read(cx).agent_panel.run_state,
                AgentRunState::Streaming
            )
        })
    })?;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("button interrupt", window, cx);
                input.focus(window, cx);
            });
        });
    });
    wait(
        visual,
        "agent-queue-button visible without send-now button",
        |visual| {
            visual.debug_bounds("agent-queue-button").is_some()
                && visual.debug_bounds("agent-send-now-button").is_none()
        },
    )?;
    visual.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    });
    wait(visual, "shortcut set pending_immediate_prompt", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .pending_immediate_prompt
                .as_ref()
                .is_some_and(|p| p.raw_text == "button interrupt")
        })
    })?;
    let _ = driver.take_commands();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.abort_agent_run(window, cx);
        });
    });
    driver.emit(AgentEvent::AgentSettled { aborted: true });
    wait(
        visual,
        "manual stop restores pending immediate and queued prompts",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.pending_immediate_prompt.is_none()
                    && ws.agent_panel.local_queued_prompts.is_empty()
                    && ws.agent_panel.composer_input.read(cx).value().as_str()
                        == "button interrupt\nthird queued"
            })
        },
    )?;

    // Keep AgentImage referenced for clarity of image attachment check.
    let _ = AgentImage {
        data: String::new(),
        mime_type: String::new(),
    };
    Ok(())
}

#[test]
fn agent_panel_pi_docked_queue_strip_and_bulk_restore() -> Result<()> {
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub,
        protocol::{AgentCapabilities, AgentSessionSnapshot},
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(&root, "[lsp]\nenabled = false\n", None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile = AgentProfile {
        id: "pi".into(),
        label: "Pi".into(),
        protocol: AgentProtocol::PiRpc,
        command: "mock-pi".into(),
        args: Vec::new(),
        env: Default::default(),
    };
    let driver = MockBatch2Driver::new(AgentCapabilities {
        supports_steering: true,
        supports_follow_up: true,
        ..Default::default()
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile.clone(),
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.attach_agent_handle(h, window, cx);
        });
    });

    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("sess-pi-queue".into()),
            is_streaming: true,
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    driver.emit(AgentEvent::QueueUpdated {
        steering: vec!["s1".into()],
        follow_up: vec!["f1".into()],
    });

    wait(visual, "pi queue strip rendered above composer", |visual| {
        visual.debug_bounds("agent-queue-strip").is_some()
            && visual.debug_bounds("agent-composer").is_some()
            && visual.debug_bounds("agent-steer-row:0").is_some()
            && visual.debug_bounds("agent-followup-row:0").is_some()
            && visual.debug_bounds("agent-remote-queue-restore").is_some()
    })?;
    let strip_bounds = visual.debug_bounds("agent-queue-strip").unwrap();
    let composer_bounds = visual.debug_bounds("agent-composer").unwrap();
    assert!(
        strip_bounds.bottom() <= composer_bounds.top(),
        "expected pi queue strip ({strip_bounds:?}) above composer ({composer_bounds:?})"
    );

    let _ = driver.take_commands();
    let restore_btn = visual.debug_bounds("agent-remote-queue-restore").unwrap();
    visual.simulate_click(restore_btn.center(), Modifiers::none());
    let mut saw_clear_queue = false;
    wait(visual, "ClearQueue sent without Abort", |_| {
        let cmds = driver.take_commands();
        assert!(
            !cmds.iter().any(|c| matches!(c, AgentCommand::Abort)),
            "bulk restore must not send Abort: {cmds:?}"
        );
        if cmds.iter().any(|c| matches!(c, AgentCommand::ClearQueue)) {
            saw_clear_queue = true;
        }
        saw_clear_queue
    })?;

    // Explicitly check command wasn't missed: emit QueueClearedRestored and verify restore.
    driver.emit(AgentEvent::QueueClearedRestored {
        steering: vec!["s1".into()],
        follow_up: vec!["f1".into()],
    });
    wait(
        visual,
        "pi queue cleared and restored to composer",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.steering_queue.is_empty()
                    && ws.agent_panel.follow_up_queue.is_empty()
                    && ws.agent_panel.composer_input.read(cx).value().as_str() == "s1\nf1"
            })
        },
    )?;

    Ok(())
}

#[test]
fn agent_queue_item_tooltip_lays_out_horizontally() -> Result<()> {
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub,
        protocol::{AgentCapabilities, AgentSessionSnapshot, DeliveryMode},
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(&root, "[lsp]\nenabled = false\n", None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile = AgentProfile {
        id: "acp".into(),
        label: "ACP".into(),
        protocol: AgentProtocol::Acp,
        command: "mock-acp".into(),
        args: Vec::new(),
        env: Default::default(),
    };
    let driver = MockBatch2Driver::new(AgentCapabilities::default());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile.clone(),
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.attach_agent_handle(h, window, cx);
        });
    });

    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("sess-queue-tooltip".into()),
            is_streaming: false,
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: vec![TranscriptItem::User {
            id: "u1".into(),
            text: "Start".into(),
            timestamp_ms: None,
        }],
    });
    wait(visual, "agent ready", |visual| {
        visual.update(|_, cx| {
            matches!(
                workspace.read(cx).agent_panel.run_state,
                AgentRunState::Idle
            )
        })
    })?;

    driver.emit(AgentEvent::RunStateChanged(AgentRunState::Streaming));
    wait(visual, "streaming", |visual| {
        visual.update(|_, cx| {
            matches!(
                workspace.read(cx).agent_panel.run_state,
                AgentRunState::Streaming
            )
        })
    })?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value(
                    "docs/plans/store-update-and-placeholder-lambdas.md 提案现在已经完全实施了吗？或者还有未完成的部分？",
                    window,
                    cx,
                );
            });
            this.send_agent_prompt(DeliveryMode::FollowUp, window, cx);
        });
    });

    wait(visual, "local queue row visible", |visual| {
        visual.debug_bounds("agent-local-queue-row:0").is_some()
    })?;
    let row_bounds = visual.debug_bounds("agent-local-queue-row:0").unwrap();
    visual.simulate_mouse_move(
        point(row_bounds.left() + px(80.), row_bounds.center().y),
        None,
        Modifiers::none(),
    );
    visual.executor().advance_clock(Duration::from_millis(600));
    wait(visual, "queue item tooltip visible", |visual| {
        visual.debug_bounds("agent-queue-item-tooltip").is_some()
    })?;
    let tooltip_bounds = visual.debug_bounds("agent-queue-item-tooltip").unwrap();
    assert!(
        tooltip_bounds.size.width > tooltip_bounds.size.height,
        "queue item tooltip should lay out horizontally, not as a narrow vertical pill: {tooltip_bounds:?}"
    );
    assert!(
        tooltip_bounds.bottom() <= row_bounds.top() + px(1.),
        "queue item tooltip should render above row: tooltip={tooltip_bounds:?}, row={row_bounds:?}"
    );

    Ok(())
}

#[test]
fn agent_panel_builtin_slash_commands_and_input_interaction_enter_and_timeout() -> Result<()> {
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub,
        protocol::{
            AgentCapabilities, AgentSessionSnapshot, DeliveryMode, InteractionRequest,
            InteractionResponse,
        },
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(&root, "[lsp]\nenabled = false\n", None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile = AgentProfile {
        id: "pi".into(),
        label: "Pi".into(),
        protocol: AgentProtocol::PiRpc,
        command: "mock-pi".into(),
        args: Vec::new(),
        env: Default::default(),
    };
    let driver = MockBatch2Driver::new(AgentCapabilities {
        supports_compaction: true,
        supports_session_switching: true,
        ..Default::default()
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile.clone(),
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.attach_agent_handle(h, window, cx);
        });
    });
    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("sess-slash".into()),
            is_streaming: false,
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    wait(visual, "session ready for slash commands", |visual| {
        visual.update(|_, cx| {
            matches!(
                workspace.read(cx).agent_panel.run_state,
                AgentRunState::Idle
            )
        })
    })?;
    let _ = driver.take_commands();

    // #14: /compact and /new dispatch via try_dispatch_builtin_slash_command on manual submit.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("/compact focus on tests", window, cx);
            });
            this.send_agent_prompt(DeliveryMode::Normal, window, cx);
            assert!(this.agent_panel.composer_input.read(cx).value().is_empty());
        });
    });
    let compact_cmds = driver.take_commands();
    assert!(
        compact_cmds.iter().any(|c| matches!(
            c,
            AgentCommand::Compact { custom_instructions: Some(inst) } if inst == "focus on tests"
        )),
        "expected Compact command, got {compact_cmds:?}"
    );
    assert!(
        !compact_cmds
            .iter()
            .any(|c| matches!(c, AgentCommand::Prompt { .. }))
    );

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("/new", window, cx);
            });
            this.send_agent_prompt(DeliveryMode::Normal, window, cx);
            assert!(this.agent_panel.composer_input.read(cx).value().is_empty());
        });
    });
    let new_cmds = driver.take_commands();
    assert!(
        new_cmds
            .iter()
            .any(|c| matches!(c, AgentCommand::NewSession)),
        "expected NewSession command, got {new_cmds:?}"
    );
    assert!(
        !new_cmds
            .iter()
            .any(|c| matches!(c, AgentCommand::Prompt { .. }))
    );

    // #15: InteractionRequest::Input PressEnter submits Value, and timeout_ms: Some(40) auto-cancels.
    driver.emit(AgentEvent::InteractionRequested(
        InteractionRequest::Input {
            id: "inp-enter".into(),
            title: "API Token".into(),
            placeholder: Some("token".into()),
            timeout_ms: None,
        },
    ));
    wait(visual, "Input interaction activated", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.pending_interaction.is_some()
                && ws.agent_panel.interaction_input.is_some()
        })
    })?;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let input = this.agent_panel.interaction_input.as_ref().unwrap().clone();
            input.update(cx, |state, cx| {
                state.set_value("secret-42", window, cx);
                state.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");
    wait(visual, "Input interaction submitted on Enter", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.pending_interaction.is_none())
    })?;
    let enter_cmds = driver.take_commands();
    assert!(
        enter_cmds.iter().any(|c| matches!(
            c,
            AgentCommand::RespondInteraction(InteractionResponse::Value { id, value })
                if id == "inp-enter" && value == "secret-42"
        )),
        "expected Value response on PressEnter, got {enter_cmds:?}"
    );

    driver.emit(AgentEvent::InteractionRequested(
        InteractionRequest::Input {
            id: "inp-timeout".into(),
            title: "Timed Input".into(),
            placeholder: None,
            timeout_ms: Some(40),
        },
    ));
    wait(visual, "timed Input interaction activated", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.pending_interaction.is_some())
    })?;
    wait(visual, "timed Input interaction auto-cancelled", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.pending_interaction.is_none())
    })?;
    let timeout_cmds = driver.take_commands();
    assert!(
        timeout_cmds.iter().any(|c| matches!(
            c,
            AgentCommand::RespondInteraction(InteractionResponse::Cancel { id })
                if id == "inp-timeout"
        )),
        "expected Cancel response on timeout, got {timeout_cmds:?}"
    );

    Ok(())
}

#[test]
fn agent_panel_profile_background_indicator_and_session_display_title() -> Result<()> {
    use super::BackgroundSessionIndicator;
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, AgentSessionSummary, ProjectAgentHub,
        protocol::{AgentCapabilities, AgentSessionSnapshot, InteractionRequest},
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(&root, "[lsp]\nenabled = false\n", None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile_codex = AgentProfile {
        id: "codex".into(),
        label: "Codex".into(),
        protocol: AgentProtocol::Acp,
        command: "codex-acp".into(),
        args: Vec::new(),
        env: Default::default(),
    };
    let driver = MockBatch2Driver::new(AgentCapabilities::default());
    let bg_id = visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile_codex.clone(),
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.attach_agent_handle(h.clone(), window, cx);
            h.id
        })
    });
    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("bg-ind-1".into()),
            is_streaming: true,
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: vec![TranscriptItem::User {
            id: "u1".into(),
            text: "Working".into(),
            timestamp_ms: None,
        }],
    });
    wait(visual, "codex streaming before stash", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.is_streaming_or_active())
    })?;

    // #16: profile_background_indicator returns Running then Attention.
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.stash_active_session(cx);
            assert_eq!(
                this.profile_background_indicator("codex"),
                Some(BackgroundSessionIndicator::Running)
            );
            assert_eq!(this.profile_background_indicator("pi"), None);
        });
    });

    driver.emit(AgentEvent::InteractionRequested(
        InteractionRequest::Confirm {
            id: "bg-attn".into(),
            title: "Approval".into(),
            message: "Allow?".into(),
            timeout_ms: None,
        },
    ));
    wait(
        visual,
        "profile_background_indicator reports Attention",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel
                    .background_sessions
                    .get(&bg_id)
                    .is_some_and(|bg| bg.pending_interaction.is_some())
                    && ws.profile_background_indicator("codex")
                        == Some(BackgroundSessionIndicator::Attention)
            })
        },
    )?;

    // #17: session_display_title respects agent_session_titles override (by id and by path) in picker & filter.
    wait(visual, "repository opened for session picker", |visual| {
        visual.update(|_, cx| workspace.read(cx).repository.is_some())
    })?;
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            this.session.agent_profile = Some("codex".into());
            this.session
                .agent_session_titles
                .insert("sess-id-1".into(), "Override By ID".into());
            this.session
                .agent_session_titles
                .insert("/tmp/sess-path-2.jsonl".into(), "Override By Path".into());
            this.session
                .agent_session_titles
                .insert("sess-blank".into(), "   ".into());
            cx.notify();
        });
    });
    wait(visual, "session picker trigger visible", |visual| {
        visual
            .debug_bounds("agent-session-picker-trigger")
            .is_some()
    })?;
    let trigger = visual.debug_bounds("agent-session-picker-trigger").unwrap();
    visual.simulate_click(trigger.center(), Modifiers::none());
    wait(visual, "session picker popover open", |visual| {
        visual.debug_bounds("agent-session-picker").is_some()
    })?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let by_id = AgentSessionSummary {
                id: "sess-id-1".into(),
                path: PathBuf::from("/tmp/other.jsonl"),
                cwd: root.clone(),
                title: "Default One".into(),
                updated_at_ms: 0,
                message_count: 1,
                worktree_name: None,
                is_main_worktree: true,
            };
            let by_path = AgentSessionSummary {
                id: "sess-id-2".into(),
                path: PathBuf::from("/tmp/sess-path-2.jsonl"),
                cwd: root.clone(),
                title: "Default Two".into(),
                updated_at_ms: 0,
                message_count: 1,
                worktree_name: None,
                is_main_worktree: true,
            };
            let fallback = AgentSessionSummary {
                id: "sess-blank".into(),
                path: PathBuf::from("/tmp/sess-blank.jsonl"),
                cwd: root.clone(),
                title: "Original Fallback".into(),
                updated_at_ms: 0,
                message_count: 1,
                worktree_name: None,
                is_main_worktree: true,
            };

            this.agent_panel.sessions = vec![by_id, by_path, fallback];
            this.agent_panel.sessions_last_fetched = Some(Instant::now());
            this.agent_panel.session_filter.update(cx, |input, cx| {
                input.set_value("Override By ID", window, cx);
            });
            cx.notify();
        });
    });
    wait(
        visual,
        "picker filters by ID-keyed agent_session_titles override",
        |visual| {
            visual.debug_bounds("agent-session-row:sess-id-1").is_some()
                && visual.debug_bounds("agent-session-row:sess-id-2").is_none()
                && visual
                    .debug_bounds("agent-session-row:sess-blank")
                    .is_none()
        },
    )?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.session_filter.update(cx, |input, cx| {
                input.set_value("Override By Path", window, cx);
            });
            cx.notify();
        });
    });
    wait(
        visual,
        "picker filters by path-keyed agent_session_titles override",
        |visual| {
            visual.debug_bounds("agent-session-row:sess-id-2").is_some()
                && visual.debug_bounds("agent-session-row:sess-id-1").is_none()
                && visual
                    .debug_bounds("agent-session-row:sess-blank")
                    .is_none()
        },
    )?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.session_filter.update(cx, |input, cx| {
                input.set_value("Original Fallback", window, cx);
            });
            cx.notify();
        });
    });
    wait(
        visual,
        "blank override falls back to summary.title",
        |visual| {
            visual
                .debug_bounds("agent-session-row:sess-blank")
                .is_some()
                && visual.debug_bounds("agent-session-row:sess-id-1").is_none()
                && visual.debug_bounds("agent-session-row:sess-id-2").is_none()
        },
    )?;

    Ok(())
}

#[test]
fn agent_panel_config_change_reconciles_deleted_profile_and_invalidates_acp_pool() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let pi_log = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &pi_log, &root)?;
    let acp_log = fixture.path().join("acp_pool_invalidation.jsonl");
    let mock_acp = write_mock_acp_shared_pool_script(fixture.path(), &acp_log)?;

    let config_with_temp = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nlabel = \"Pi\"\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n[agent.profiles.acp_temp]\nlabel = \"Temp ACP\"\nprotocol = \"acp\"\ncommand = {:?}\n",
        mock_pi.to_string_lossy(),
        mock_acp.to_string_lossy(),
    );
    let config_without_temp = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nlabel = \"Pi\"\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
        mock_pi.to_string_lossy(),
    );

    let (app, workspace, handle) = setup_workspace(&root, &config_with_temp, None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    // Select acp_temp and start it so its AcpHost is pooled.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.select_agent_profile("acp_temp".into(), window, cx);
            if !this.agent_panel_open() {
                this.toggle_agent_panel(window, cx);
            }
        });
    });
    wait(visual, "acp_temp session idle", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.active_agent_profile().id == "acp_temp"
                && ws.agent_panel.active_handle.is_some()
                && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
        })
    })?;

    let first_entries: Vec<serde_json::Value> = fs::read_to_string(&acp_log)?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let first_pid = first_entries
        .iter()
        .find(|e| e["method"].as_str() == Some("initialize"))
        .and_then(|e| e["pid"].as_u64())
        .expect("first ACP initialize PID");

    // Delete acp_temp from config.toml and trigger config reload -> reconciles to default ("pi") and invalidates pool.
    let config_path = fixture.path().join("config.toml");
    fs::write(&config_path, &config_without_temp)?;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let prev = this.config.clone();
            this.config.reload().unwrap();
            this.apply_config(&prev, window, cx);
            assert_eq!(this.session.agent_profile.as_deref(), Some("pi"));
            assert_eq!(this.active_agent_profile().id, "pi");
        });
    });
    wait(visual, "reconciled to default pi profile", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.active_agent_profile().id == "pi"
                && ws
                    .agent_panel
                    .active_handle
                    .as_ref()
                    .is_some_and(|h| h.profile.id == "pi")
                && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
        })
    })?;

    // Re-add acp_temp with the identical command -> must spawn a NEW ACP process PID (pool entry was invalidated).
    fs::write(&config_path, &config_with_temp)?;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let prev = this.config.clone();
            this.config.reload().unwrap();
            this.apply_config(&prev, window, cx);
            this.select_agent_profile("acp_temp".into(), window, cx);
        });
    });
    wait(
        visual,
        "re-added acp_temp spawns fresh ACP host",
        |visual| {
            let count = fs::read_to_string(&acp_log)
                .map(|raw| raw.lines().filter(|l| l.contains("\"initialize\"")).count())
                .unwrap_or(0);
            count >= 2
                && visual.update(|_, cx| {
                    let ws = workspace.read(cx);
                    ws.active_agent_profile().id == "acp_temp"
                        && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                })
        },
    )?;

    let all_entries: Vec<serde_json::Value> = fs::read_to_string(&acp_log)?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let init_pids: Vec<u64> = all_entries
        .iter()
        .filter(|e| e["method"].as_str() == Some("initialize"))
        .filter_map(|e| e["pid"].as_u64())
        .collect();
    assert_eq!(
        init_pids.len(),
        2,
        "expected 2 initialize calls, got {init_pids:?}"
    );
    assert_ne!(
        init_pids[0],
        first_pid + 999_999, // sanity check type
    );
    assert_ne!(
        init_pids[0], init_pids[1],
        "expected invalidated ACP pool config to spawn a new process PID: {init_pids:?}"
    );

    Ok(())
}

#[test]
fn agent_panel_mermaid_renders_without_220px_squish_copies_source_and_opens_preview() -> Result<()>
{
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    init_git_repo(&root)?;
    fs::write(root.join("README.md"), "# Hello\n")?;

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

    let mermaid_src = "flowchart TD\nA[Step 1] --> B[Step 2]\nB --> C[Step 3]\nC --> D[Step 4]\nD --> E[Step 5]\nE --> F[Step 6]";
    let markdown = format!("```mermaid\n{mermaid_src}\n```\n");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::Ready {
                    state: crate::agent::protocol::AgentSessionSnapshot::default(),
                    models: Vec::new(),
                    thinking_levels: Vec::new(),
                    messages: vec![TranscriptItem::Assistant {
                        id: "asst-mermaid".into(),
                        blocks: vec![AssistantBlock::Text { text: markdown }],
                        model: None,
                        provider: None,
                        usage: None,
                        stop_reason: None,
                        error_message: None,
                        streaming: false,
                        timestamp_ms: None,
                        duration_ms: None,
                    }],
                },
                window,
                cx,
            );
        });
    });

    wait(visual, "agent mermaid diagram rendered", |visual| {
        visual
            .debug_bounds("document-mermaid-image")
            .is_some_and(|b| !b.is_empty())
            && visual.debug_bounds("doc-diagram-copy").is_some()
    })?;

    let diagram_bounds = visual.debug_bounds("document-mermaid-image").unwrap();
    assert!(
        diagram_bounds.size.height > px(225.),
        "Panel mode must not squish tall Mermaid into 220px height: {diagram_bounds:?}"
    );

    let copy_bounds = visual.debug_bounds("doc-diagram-copy").unwrap();
    visual.simulate_click(copy_bounds.center(), Modifiers::none());
    let copied = visual.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap());
    assert_eq!(copied, mermaid_src);

    visual.simulate_click(diagram_bounds.center(), Modifiers::none());
    wait(visual, "mermaid preview modal opened", |visual| {
        visual.debug_bounds("image-preview-close").is_some()
            && visual.debug_bounds("image-preview-controls").is_some()
    })?;
    visual.simulate_keystrokes("escape");
    wait(visual, "mermaid preview modal closed", |visual| {
        visual.debug_bounds("image-preview-close").is_none()
    })?;

    Ok(())
}

#[test]
fn agent_panel_link_context_menu_opens_docs_workspace_and_copies_paths() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    init_git_repo(&root)?;
    fs::write(root.join("README.md"), "# Guide\n\n## Details\nBody\n")?;
    fs::write(
        root.join("src/lib.rs"),
        "pub fn one() {}\npub fn two() {}\n",
    )?;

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
    wait(visual, "agent panel idle", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).agent_panel.active_handle.is_some()
                && matches!(
                    workspace.read(cx).agent_panel.run_state,
                    AgentRunState::Idle
                )
        })
    })?;

    let markdown = "- [README](README.md#details)\n\n- [lib](src/lib.rs:2)\n".to_owned();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::Ready {
                    state: crate::agent::protocol::AgentSessionSnapshot::default(),
                    models: Vec::new(),
                    thinking_levels: Vec::new(),
                    messages: vec![TranscriptItem::Assistant {
                        id: "asst-ctx-links".into(),
                        blocks: vec![AssistantBlock::Text { text: markdown }],
                        model: None,
                        provider: None,
                        usage: None,
                        stop_reason: None,
                        error_message: None,
                        streaming: false,
                        timestamp_ms: None,
                        duration_ms: None,
                    }],
                },
                window,
                cx,
            );
        });
    });

    let transcript_links = |visual: &mut VisualTestContext| -> Vec<gpui::Bounds<Pixels>> {
        let Some(transcript) = visual.debug_bounds("agent-transcript") else {
            return Vec::new();
        };
        visual.update(|window, _| {
            let mut links: Vec<_> = window
                .painted_underlines()
                .into_iter()
                .map(|line| line.bounds.map(|value| px(value.0 / window.scale_factor())))
                .filter(|bounds| transcript.contains(&bounds.center()))
                .collect();
            links.sort_by(|a, b| a.top().as_f32().total_cmp(&b.top().as_f32()));
            links
        })
    };

    wait(visual, "two transcript links rendered", |visual| {
        transcript_links(visual).len() >= 2
    })?;

    // 1. Right-click Markdown link -> Open in Docs (first item).
    let md_link = transcript_links(visual)[0].center();
    visual.simulate_mouse_down(md_link, MouseButton::Right, Modifiers::none());
    visual.simulate_mouse_up(md_link, MouseButton::Right, Modifiers::none());
    wait(visual, "context menu open for markdown link", |visual| {
        visual.debug_bounds("popup-menu-surface").is_some()
    })?;
    visual.simulate_keystrokes("down enter");
    wait(visual, "opened README.md in Docs view", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.view == WorkspaceView::Docs
                && ws
                    .doc
                    .as_ref()
                    .is_some_and(|doc| doc.read(cx).path == Path::new("README.md"))
        })
    })?;

    // 2. Right-click Markdown link again -> Open in Workspace (second item).
    let md_link = transcript_links(visual)[0].center();
    visual.simulate_mouse_down(md_link, MouseButton::Right, Modifiers::none());
    visual.simulate_mouse_up(md_link, MouseButton::Right, Modifiers::none());
    wait(
        visual,
        "context menu open again for markdown link",
        |visual| visual.debug_bounds("popup-menu-surface").is_some(),
    )?;
    visual.simulate_keystrokes("down down enter");
    wait(visual, "opened README.md in Editor workspace", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.view == WorkspaceView::Editor
                && ws
                    .active_file()
                    .is_some_and(|file| file.path == Path::new("README.md"))
        })
    })?;

    // 3. Right-click code link (src/lib.rs:2) -> Copy Path and Line (3rd from bottom: Add to Agent, Copy Absolute Path, Copy Path and Line).
    let code_link = transcript_links(visual)[1].center();
    visual.simulate_mouse_down(code_link, MouseButton::Right, Modifiers::none());
    visual.simulate_mouse_up(code_link, MouseButton::Right, Modifiers::none());
    wait(visual, "context menu open for code link", |visual| {
        visual.debug_bounds("popup-menu-surface").is_some()
    })?;
    visual.simulate_keystrokes("up up up enter");
    wait(visual, "copied src/lib.rs:2 to clipboard", |visual| {
        visual
            .read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref()
            == Some("src/lib.rs:2")
    })?;

    Ok(())
}

#[test]
fn agent_panel_streaming_link_preview_survives_updates_and_rich_settling() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    init_git_repo(&root)?;
    fs::write(
        root.join("src/lib.rs"),
        "pub fn one() {}\npub fn two() {}\n",
    )?;
    fs::write(root.join("src/alpha.rs"), "pub fn alpha() {}\n")?;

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
    wait(visual, "agent panel idle", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).agent_panel.active_handle.is_some()
                && matches!(
                    workspace.read(cx).agent_panel.run_state,
                    AgentRunState::Idle
                )
        })
    })?;

    let initial_text = "Check [lib](src/lib.rs#L1)".to_owned();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::RunStateChanged(AgentRunState::Streaming),
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::MessageStarted {
                    item: TranscriptItem::Assistant {
                        id: "stream-link-msg".into(),
                        blocks: vec![AssistantBlock::Text {
                            text: initial_text.clone(),
                        }],
                        model: None,
                        provider: None,
                        usage: None,
                        stop_reason: None,
                        error_message: None,
                        streaming: true,
                        timestamp_ms: None,
                        duration_ms: None,
                    },
                },
                window,
                cx,
            );
        });
    });

    let find_first_link = |visual: &mut VisualTestContext| -> Option<gpui::Bounds<Pixels>> {
        let transcript = visual.debug_bounds("agent-transcript")?;
        visual.update(|window, _| {
            let mut links: Vec<_> = window
                .painted_underlines()
                .into_iter()
                .map(|line| line.bounds.map(|value| px(value.0 / window.scale_factor())))
                .filter(|bounds| transcript.contains(&bounds.center()))
                .collect();
            links.sort_by(|a, b| a.left().as_f32().total_cmp(&b.left().as_f32()));
            links.into_iter().next()
        })
    };

    wait(visual, "streaming link painted", |visual| {
        find_first_link(visual).is_some()
    })?;
    let link_center = find_first_link(visual).unwrap().center();
    visual.simulate_mouse_move(link_center, None, Modifiers::default());
    visual.executor().advance_clock(Duration::from_millis(350));
    wait(visual, "streaming link preview visible", |visual| {
        visual.debug_bounds("document-link-hover-path").is_some()
    })?;

    // Stream another chunk into the same paragraph (re-parses last block).
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::MessageUpdated {
                    id: "stream-link-msg".into(),
                    blocks: vec![AssistantBlock::Text {
                        text: format!("{initial_text} and [alpha](src/alpha.rs#L1)"),
                    }],
                    usage: None,
                },
                window,
                cx,
            );
        });
    });
    for _ in 0..3 {
        frame(visual);
    }
    assert!(
        visual.debug_bounds("document-link-hover-path").is_some(),
        "link hover preview must survive streaming MessageUpdated re-parse"
    );

    // Settle the message with a Mermaid block so get_or_create_text_view upgrades to rich
    // extensions in place without dropping the active link preview.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let settled_text = format!(
                "{initial_text} and [alpha](src/alpha.rs#L1)\n\n```mermaid\ngraph TD;\nA-->B;\n```"
            );
            this.apply_agent_event(
                AgentEvent::MessageEnded {
                    item: TranscriptItem::Assistant {
                        id: "stream-link-msg".into(),
                        blocks: vec![AssistantBlock::Text { text: settled_text }],
                        model: None,
                        provider: None,
                        usage: None,
                        stop_reason: None,
                        error_message: None,
                        streaming: false,
                        timestamp_ms: None,
                        duration_ms: None,
                    },
                },
                window,
                cx,
            );
            this.apply_agent_event(AgentEvent::AgentSettled { aborted: false }, window, cx);
        });
    });
    for _ in 0..3 {
        frame(visual);
    }
    assert!(
        visual.debug_bounds("document-link-hover-path").is_some(),
        "link hover preview must survive in-place upgrade to rich extensions on settle"
    );

    Ok(())
}

#[test]
fn agent_panel_path_chip_interactive_preview_survives_collapse_and_shift() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    init_git_repo(&root)?;
    fs::write(
        root.join("src/lib.rs"),
        "pub fn one() {}\npub fn two() {}\n",
    )?;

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
    wait(visual, "agent panel idle", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).agent_panel.active_handle.is_some()
                && matches!(
                    workspace.read(cx).agent_panel.run_state,
                    AgentRunState::Idle
                )
        })
    })?;

    let thinking_block = AssistantBlock::Thinking {
        thinking: "Checking lib.rs".into(),
        redacted: false,
    };
    let tool_block = AssistantBlock::ToolCall {
        id: "call-read-1".into(),
        name: "read".into(),
        arguments: serde_json::json!({ "path": "src/lib.rs" }),
        arguments_raw: String::new(),
        partial_output: None,
        output: Some("1: pub fn one() {}".into()),
        is_error: false,
        status: ToolCallStatus::Completed,
        repo_paths: vec!["src/lib.rs".into()],
        duration_ms: Some(12),
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::RunStateChanged(AgentRunState::Streaming),
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::MessageStarted {
                    item: TranscriptItem::Assistant {
                        id: "tool-collapse-msg".into(),
                        blocks: vec![thinking_block.clone(), tool_block.clone()],
                        model: None,
                        provider: None,
                        usage: None,
                        stop_reason: None,
                        error_message: None,
                        streaming: true,
                        timestamp_ms: None,
                        duration_ms: None,
                    },
                },
                window,
                cx,
            );
        });
    });

    // Expand the turn steps group so auto_collapse_expanded_details collapses and unmounts the chip on text start.
    wait(visual, "turn steps summary rendered", |visual| {
        visual
            .debug_bounds("agent-turn-steps:tool-collapse-msg")
            .is_some()
    })?;
    let summary_hdr = visual
        .debug_bounds("agent-turn-steps:tool-collapse-msg")
        .unwrap();
    visual.simulate_click(summary_hdr.center(), Modifiers::none());
    wait(
        visual,
        "tool path chip visible after expanding group",
        |visual| visual.debug_bounds("agent-tool-path:src/lib.rs").is_some(),
    )?;

    let chip = visual
        .debug_bounds("agent-tool-path:src/lib.rs")
        .expect("tool path chip visible");
    let hover_delay =
        visual.update(|_, cx| gpui_component::tooltip::TooltipDefaults::global(cx).show_delay());
    visual.simulate_mouse_move(chip.center(), None, Modifiers::default());
    visual
        .executor()
        .advance_clock(hover_delay + Duration::from_millis(80));
    wait(visual, "path chip interactive preview visible", |visual| {
        visual.debug_bounds("document-link-hover-path").is_some()
    })?;

    // Move pointer into the interactive popup card before the trigger is collapsed/unmounted.
    let preview_bounds = visual.debug_bounds("document-link-hover-path").unwrap();
    visual.simulate_mouse_move(preview_bounds.center(), None, Modifiers::default());
    frame(visual);
    assert!(visual.debug_bounds("document-link-hover-path").is_some());

    // Stream assistant text -> auto_collapse_expanded_details collapses the steps group & unmounts tool card chip.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::MessageUpdated {
                    id: "tool-collapse-msg".into(),
                    blocks: vec![
                        thinking_block,
                        tool_block.clone(),
                        AssistantBlock::Text {
                            text: "Done reading the file.".into(),
                        },
                    ],
                    usage: None,
                },
                window,
                cx,
            );
        });
    });
    wait(visual, "tool path chip unmounted on collapse", |visual| {
        visual.debug_bounds("agent-tool-path:src/lib.rs").is_none()
    })?;
    for _ in 0..3 {
        frame(visual);
    }
    assert!(
        visual.debug_bounds("document-link-hover-path").is_some(),
        "hovered interactive path preview must remain open after trigger collapses/unmounts"
    );

    // Moving the pointer out of the popup closes it cleanly (even over the old anchor position).
    visual.simulate_mouse_move(chip.center(), None, Modifiers::default());
    visual.executor().advance_clock(Duration::from_secs(1));
    wait(
        visual,
        "detached interactive preview closes on leave",
        |visual| visual.debug_bounds("document-link-hover-path").is_none(),
    )?;

    Ok(())
}

#[test]
fn agent_panel_usage_ring_hover_card_survives_streaming_shift() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    init_git_repo(&root)?;
    fs::write(root.join("src/lib.rs"), "pub fn one() {}\n")?;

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
            this.apply_agent_event(
                AgentEvent::UsageUpdated(crate::agent::protocol::AgentUsage {
                    input: 1200,
                    output: 300,
                    thought_tokens: 0,
                    cache_read: 0,
                    cache_write: 0,
                    total_tokens: 1500,
                    cost_total: 0.01,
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

    let ring = visual
        .debug_bounds("agent-usage-pill")
        .expect("usage ring rendered");
    let hover_delay =
        visual.update(|_, cx| gpui_component::tooltip::TooltipDefaults::global(cx).show_delay());
    visual.simulate_mouse_move(ring.center(), None, Modifiers::default());
    visual
        .executor()
        .advance_clock(hover_delay + Duration::from_millis(80));
    wait(visual, "usage hover card visible", |visual| {
        visual.debug_bounds("agent-usage-popover").is_some()
    })?;

    // Move pointer into the hover card, then trigger streaming (which shifts the ring trigger via new buttons)
    // and update usage stats. The interactive card must stay open without flashing shut.
    let card = visual.debug_bounds("agent-usage-popover").unwrap();
    visual.simulate_mouse_move(card.center(), None, Modifiers::default());
    frame(visual);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::RunStateChanged(AgentRunState::Streaming),
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::UsageUpdated(crate::agent::protocol::AgentUsage {
                    input: 2400,
                    output: 600,
                    thought_tokens: 0,
                    cache_read: 0,
                    cache_write: 0,
                    total_tokens: 3000,
                    cost_total: 0.02,
                    context_tokens: Some(60_000),
                    context_window: Some(200_000),
                    context_percent: Some(30.0),
                }),
                window,
                cx,
            );
        });
    });
    for _ in 0..3 {
        frame(visual);
    }
    assert!(
        visual.debug_bounds("agent-usage-popover").is_some(),
        "interactive usage hover card must survive streaming trigger shift"
    );

    Ok(())
}

#[test]
fn agent_panel_right_click_path_chip_dismisses_hover_preview() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    init_git_repo(&root)?;
    fs::write(root.join("src/lib.rs"), "pub fn one() {}\n")?;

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
            this.apply_agent_event(
                AgentEvent::Ready {
                    state: crate::agent::protocol::AgentSessionSnapshot::default(),
                    models: Vec::new(),
                    thinking_levels: Vec::new(),
                    messages: vec![TranscriptItem::User {
                        id: "u-chip-1".into(),
                        text: "@src/lib.rs check this".into(),
                        timestamp_ms: None,
                    }],
                },
                window,
                cx,
            );
        });
    });

    wait(visual, "user chip rendered", |visual| {
        visual.debug_bounds("agent-user-chip:0:0").is_some()
    })?;
    let chip = visual.debug_bounds("agent-user-chip:0:0").unwrap();
    let hover_delay =
        visual.update(|_, cx| gpui_component::tooltip::TooltipDefaults::global(cx).show_delay());
    visual.simulate_mouse_move(chip.center(), None, Modifiers::default());
    visual
        .executor()
        .advance_clock(hover_delay + Duration::from_millis(80));
    wait(visual, "user chip hover preview visible", |visual| {
        visual.debug_bounds("document-link-hover-path").is_some()
    })?;

    visual.simulate_mouse_down(chip.center(), MouseButton::Right, Modifiers::none());
    visual.simulate_mouse_up(chip.center(), MouseButton::Right, Modifiers::none());
    wait(visual, "context menu opens and clears tooltip", |visual| {
        visual.debug_bounds("popup-menu-surface").is_some()
            && visual.debug_bounds("document-link-hover-path").is_none()
    })?;

    Ok(())
}

#[test]
fn agent_panel_interaction_requested_does_not_steal_focus_from_completion_or_menu() -> Result<()> {
    use crate::agent::protocol::{InteractionRequest, PermissionOption, PermissionOptionKind};

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    init_git_repo(&root)?;
    fs::write(root.join("src/lib.rs"), "pub fn one() {}\n")?;
    fs::write(root.join("src/alpha.rs"), "pub fn alpha() {}\n")?;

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
    wait(visual, "agent panel idle and repo indexed", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.active_handle.is_some()
                && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                && catalog_has_path(ws, "src/lib.rs", false)
        })
    })?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.focus_agent_composer(window, cx);
        });
    });
    frame(visual);
    visual.simulate_input("@lib");
    wait(visual, "@ completion popup open", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_some()
    })?;

    // InteractionRequested arriving while completion is open must render the bar
    // WITHOUT stealing focus or dismissing the completion popup.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::InteractionRequested(InteractionRequest::Permission {
                    id: "perm-comp".into(),
                    title: "Allow tool?".into(),
                    detail: None,
                    locations: Vec::new(),
                    options: vec![PermissionOption {
                        id: "allow".into(),
                        label: "Allow".into(),
                        kind: PermissionOptionKind::AllowOnce,
                    }],
                    source_session_id: None,
                    source_session_title: None,
                }),
                window,
                cx,
            );
        });
    });
    wait(visual, "interaction bar rendered", |visual| {
        visual.debug_bounds("agent-interaction-bar").is_some()
    })?;
    visual.update(|window, cx| {
        let ws = workspace.read(cx);
        assert!(
            ws.agent_panel
                .composer_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window),
            "composer must retain focus while @ completion popup is open"
        );
    });
    assert!(
        visual.debug_bounds("agent-at-completion-popup").is_some(),
        "@ completion popup must stay visible when InteractionRequested arrives"
    );

    // Clear completion, cancel first interaction, open session picker, and verify session filter
    // likewise keeps focus when another InteractionRequested arrives.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.completion = None;
            this.respond_agent_interaction(
                crate::agent::protocol::InteractionResponse::Cancel {
                    id: "perm-comp".into(),
                },
                window,
                cx,
            );
            this.set_agent_session_picker_open(true, window, cx);
        });
    });
    wait(visual, "session picker open", |visual| {
        visual.debug_bounds("agent-session-picker").is_some()
    })?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::InteractionRequested(InteractionRequest::Permission {
                    id: "perm-picker".into(),
                    title: "Allow second tool?".into(),
                    detail: None,
                    locations: Vec::new(),
                    options: vec![PermissionOption {
                        id: "allow".into(),
                        label: "Allow".into(),
                        kind: PermissionOptionKind::AllowOnce,
                    }],
                    source_session_id: None,
                    source_session_title: None,
                }),
                window,
                cx,
            );
        });
    });
    wait(visual, "second interaction bar rendered", |visual| {
        visual.debug_bounds("agent-interaction-bar").is_some()
    })?;
    visual.update(|window, cx| {
        let ws = workspace.read(cx);
        assert!(ws.agent_panel.session_picker_open);
        assert!(
            ws.agent_panel
                .session_filter
                .read(cx)
                .focus_handle(cx)
                .is_focused(window),
            "session picker filter must retain focus when InteractionRequested arrives"
        );
    });

    Ok(())
}

#[test]
fn agent_panel_composer_markdown_assist_word_jump_and_history_option_a() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    init_git_repo(&root)?;
    fs::write(root.join("src/lib.rs"), "pub fn one() {}\n")?;

    let (app, workspace, handle) =
        setup_workspace(&root, "[lsp]\nenabled = false\n", Some("src/lib.rs"))?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    visual.update(|window, cx| window.dispatch_action(Box::new(ToggleAgentPanel), cx));
    wait(visual, "agent panel opened", |visual| {
        visual.debug_bounds("agent-composer-textarea").is_some()
    })?;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.focus_agent_composer(window, cx);
        });
    });
    frame(visual);

    // 1. Markdown list continuation via Shift+Enter, mid-line split, Tab list indent,
    //    empty-marker exit, and Alt+Up line movement.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("- foobar", window, cx);
                input.set_selected_range(5..5, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("shift-enter");
    frame(visual);
    visual.update(|_, cx| {
        assert_eq!(
            workspace
                .read(cx)
                .agent_panel
                .composer_input
                .read(cx)
                .value()
                .as_str(),
            "- foo\n- bar"
        );
    });

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("- first", window, cx);
                input.set_selected_range(7..7, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("shift-enter");
    frame(visual);
    visual.simulate_keystrokes("tab");
    frame(visual);
    visual.update(|_, cx| {
        assert_eq!(
            workspace
                .read(cx)
                .agent_panel
                .composer_input
                .read(cx)
                .value()
                .as_str(),
            "- first\n  - "
        );
    });
    visual.simulate_keystrokes("shift-tab");
    frame(visual);
    visual.update(|_, cx| {
        assert_eq!(
            workspace
                .read(cx)
                .agent_panel
                .composer_input
                .read(cx)
                .value()
                .as_str(),
            "- first\n- "
        );
    });
    visual.simulate_keystrokes("shift-enter");
    frame(visual);
    visual.update(|_, cx| {
        assert_eq!(
            workspace
                .read(cx)
                .agent_panel
                .composer_input
                .read(cx)
                .value()
                .as_str(),
            "- first\n"
        );
    });

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("line a\nline b", window, cx);
                input.set_selected_range(10..10, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("alt-up");
    frame(visual);
    visual.update(|_, cx| {
        assert_eq!(
            workspace
                .read(cx)
                .agent_panel
                .composer_input
                .read(cx)
                .value()
                .as_str(),
            "line b\nline a"
        );
    });

    // 2. Chinese + punctuation word jumping inside Agent Composer.
    let cn = "今天天气很好，我们去写代码。";
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value(cn, window, cx);
                input.set_selected_range(0..0, cx);
            });
        });
    });
    frame(visual);
    let word_right = if cfg!(target_os = "macos") {
        "alt-right"
    } else {
        "ctrl-right"
    };
    visual.simulate_keystrokes(word_right);
    frame(visual);
    visual.update(|_, cx| {
        assert_eq!(
            workspace
                .read(cx)
                .agent_panel
                .composer_input
                .read(cx)
                .cursor(),
            "今天天气很好".len()
        );
    });

    // 3. Prompt history Option A with wrapped draft & Down-to-end.
    let wrapped_draft =
        "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike";
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.prompt_history = vec!["older prompt".into(), "latest prompt".into()];
            this.agent_panel.prompt_history_cursor = None;
            this.agent_panel.prompt_history_draft.clear();
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value(wrapped_draft, window, cx);
                let end = wrapped_draft.len();
                input.set_selected_range(end..end, cx);
            });
        });
    });
    frame(visual);
    assert!(visual.update(|_, cx| {
        !workspace
            .read(cx)
            .agent_panel
            .composer_input
            .read(cx)
            .is_on_first_visual_row()
    }));

    // Up from second visual row moves up to visual row 0 without recalling history yet.
    visual.simulate_keystrokes("up");
    frame(visual);
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert!(ws.agent_panel.prompt_history_cursor.is_none());
        assert_eq!(
            ws.agent_panel.composer_input.read(cx).value().as_str(),
            wrapped_draft
        );
        assert!(
            ws.agent_panel
                .composer_input
                .read(cx)
                .is_on_first_visual_row()
        );
        assert!(ws.agent_panel.composer_input.read(cx).cursor() > 0);
    });

    // Up on visual row 0 with cursor > 0 moves to offset 0 first (Option A).
    visual.simulate_keystrokes("up");
    frame(visual);
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert!(ws.agent_panel.prompt_history_cursor.is_none());
        assert_eq!(ws.agent_panel.composer_input.read(cx).cursor(), 0);
    });

    // Up at offset 0 recalls latest prompt; Up again recalls older prompt.
    visual.simulate_keystrokes("up");
    frame(visual);
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert_eq!(ws.agent_panel.prompt_history_cursor, Some(1));
        assert_eq!(
            ws.agent_panel.composer_input.read(cx).value().as_str(),
            "latest prompt"
        );
    });
    visual.simulate_keystrokes("up");
    frame(visual);
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert_eq!(ws.agent_panel.prompt_history_cursor, Some(0));
        assert_eq!(
            ws.agent_panel.composer_input.read(cx).value().as_str(),
            "older prompt"
        );
    });

    // Down steps forward back to draft; then Down on last row moves to end of draft.
    visual.simulate_keystrokes("down down");
    frame(visual);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            assert!(this.agent_panel.prompt_history_cursor.is_none());
            assert_eq!(
                this.agent_panel.composer_input.read(cx).value().as_str(),
                wrapped_draft
            );
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_selected_range(wrapped_draft.len() - 3..wrapped_draft.len() - 3, cx);
            });
            let _ = window;
        });
    });
    frame(visual);
    visual.simulate_keystrokes("down");
    frame(visual);
    visual.update(|_, cx| {
        assert_eq!(
            workspace
                .read(cx)
                .agent_panel
                .composer_input
                .read(cx)
                .cursor(),
            wrapped_draft.len()
        );
    });

    Ok(())
}

#[test]
fn agent_panel_subagent_strip_cards_drilldown_permission_cancel_and_gating() -> Result<()> {
    use crate::agent::protocol::{
        AgentSessionSnapshot, InteractionRequest, InteractionResponse, PermissionOption,
        PermissionOptionKind, SubagentCapabilities, SubagentInfo, SubagentState,
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("src/lib.rs"), "pub fn answer() -> i32 { 42 }\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        Some("src/lib.rs"),
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;
    let (driver, _, _) = attach_mock_acp_agent(visual, &workspace, &root);

    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("root-1".into()),
            ..AgentSessionSnapshot::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    wait(visual, "root acp ready", |v| {
        v.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .snapshot
                .session_id
                .as_deref()
                == Some("root-1")
        })
    })?;

    // 1. Root streams a turn and spawns read-only subagent sub-ro -> renders strip (A) + inline card (B)
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::RunStateChanged(AgentRunState::Streaming),
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::MessageStarted {
                    item: TranscriptItem::User {
                        id: "u1".into(),
                        text: "Inspect auth".into(),
                        timestamp_ms: None,
                    },
                },
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::MessageStarted {
                    item: TranscriptItem::Assistant {
                        id: "a1".into(),
                        blocks: vec![AssistantBlock::Text {
                            text: "Delegating inspection.".into(),
                        }],
                        model: None,
                        provider: None,
                        usage: None,
                        stop_reason: None,
                        error_message: None,
                        streaming: true,
                        timestamp_ms: None,
                        duration_ms: None,
                    },
                },
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::MessageUpdated {
                    id: "a1".into(),
                    blocks: vec![
                        AssistantBlock::Text {
                            text: "Delegating inspection.".into(),
                        },
                        AssistantBlock::Subagent {
                            session_id: "sub-ro".into(),
                            title: "Explorer".into(),
                            description: Some("Read-only search".into()),
                            state: SubagentState::Running,
                            can_cancel: true,
                            latest_activity: None,
                        },
                    ],
                    usage: None,
                },
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::SubagentUpdated(SubagentInfo {
                    session_id: "sub-ro".into(),
                    parent_session_id: "root-1".into(),
                    title: Some("Explorer".into()),
                    description: Some("Read-only search".into()),
                    cwd: None,
                    state: SubagentState::Running,
                    capabilities: SubagentCapabilities {
                        can_cancel: true,
                        can_prompt: false,
                    },
                    model: None,
                    thinking_level: None,
                }),
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::SubagentEvent {
                    session_id: "sub-ro".into(),
                    event: Box::new(AgentEvent::MessageStarted {
                        item: TranscriptItem::Assistant {
                            id: "sa1".into(),
                            blocks: vec![AssistantBlock::ToolCall {
                                id: "stc1".into(),
                                name: "read".into(),
                                arguments: serde_json::json!({"path": "src/lib.rs"}),
                                arguments_raw: String::new(),
                                status: ToolCallStatus::Completed,
                                partial_output: None,
                                output: Some("ok".into()),
                                is_error: false,
                                duration_ms: Some(2),
                                repo_paths: vec!["src/lib.rs".into()],
                            }],
                            model: None,
                            provider: None,
                            usage: None,
                            stop_reason: None,
                            error_message: None,
                            streaming: false,
                            timestamp_ms: None,
                            duration_ms: None,
                        },
                    }),
                },
                window,
                cx,
            );
        });
    });
    frame(visual);

    assert!(
        visual.debug_bounds("agent-subagents-strip").is_some(),
        "Scheme A subagent strip should render"
    );
    assert!(
        visual
            .debug_bounds("agent-subagent-strip-row:sub-ro")
            .is_some(),
        "Scheme A subagent strip row should render"
    );
    assert!(
        visual.debug_bounds("agent-subagent-card:sub-ro").is_some(),
        "Scheme B inline subagent card should render"
    );

    // 2. Child permission shows attribution badge + View button; clicking View drills into sub-ro
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::InteractionRequested(InteractionRequest::Permission {
                    id: "perm-sub-1".into(),
                    source_session_id: Some("sub-ro".into()),
                    source_session_title: Some("Explorer".into()),
                    title: "Run check".into(),
                    detail: Some("cargo check".into()),
                    locations: Vec::new(),
                    options: vec![PermissionOption {
                        id: "allow_once".into(),
                        label: "Allow once".into(),
                        kind: PermissionOptionKind::AllowOnce,
                    }],
                }),
                window,
                cx,
            );
        });
    });
    frame(visual);

    let view_btn = visual
        .debug_bounds("agent-permission-view-subagent:sub-ro")
        .expect("subagent permission View button should render");
    visual.simulate_click(view_btn.center(), Modifiers::none());
    frame(visual);

    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert_eq!(
            ws.agent_panel.focused_subagent_id.as_deref(),
            Some("sub-ro")
        );
        assert!(ws.agent_panel.is_composer_read_only());
    });
    assert!(
        visual.debug_bounds("agent-subagent-breadcrumb").is_some(),
        "Subagent breadcrumb should render when drilled down"
    );
    assert!(
        visual
            .debug_bounds("agent-subagent-readonly-banner")
            .is_some(),
        "Read-only banner should render for non-promptable subagent"
    );
    assert!(
        visual.debug_bounds("agent-tool-card:stc1").is_some(),
        "Subagent tool call should render inside drilled-down transcript view"
    );

    // Approve child permission while focused on subagent
    let allow_btn = visual
        .debug_bounds("agent-interaction-option:0")
        .expect("permission Allow button should render");
    visual.simulate_click(allow_btn.center(), Modifiers::none());
    frame(visual);
    assert!(driver.take_commands().iter().any(|cmd| matches!(
        cmd,
        AgentCommand::RespondInteraction(InteractionResponse::Value { id, value })
            if id == "perm-sub-1" && value == "allow_once"
    )));

    // Cancel running subagent from header cancel button
    let cancel_btn = visual
        .debug_bounds("agent-subagent-header-cancel")
        .expect("subagent header cancel button should render");
    visual.simulate_click(cancel_btn.center(), Modifiers::none());
    frame(visual);
    assert!(driver.take_commands().iter().any(|cmd| matches!(
        cmd,
        AgentCommand::CancelSubagent { session_id } if session_id == "sub-ro"
    )));

    // Navigate back to parent via breadcrumb back button
    let back_btn = visual
        .debug_bounds("agent-subagent-back")
        .expect("breadcrumb back button should render");
    visual.simulate_click(back_btn.center(), Modifiers::none());
    frame(visual);
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert!(ws.agent_panel.focused_subagent_id.is_none());
        assert!(!ws.agent_panel.is_composer_read_only());
    });
    assert!(visual.debug_bounds("agent-subagent-card:sub-ro").is_some());

    // 3. Phase 2: promptable idle subagent allows composer input and dispatches PromptSubagent
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::SubagentUpdated(SubagentInfo {
                    session_id: "sub-rw".into(),
                    parent_session_id: "root-1".into(),
                    title: Some("Worker".into()),
                    description: None,
                    cwd: None,
                    state: SubagentState::Idle {
                        stop_reason: Some("end_turn".into()),
                        error_message: None,
                    },
                    capabilities: SubagentCapabilities {
                        can_cancel: true,
                        can_prompt: true,
                    },
                    model: None,
                    thinking_level: None,
                }),
                window,
                cx,
            );
        });
    });
    frame(visual);

    let rw_row = visual
        .debug_bounds("agent-subagent-strip-row:sub-rw")
        .expect("promptable subagent strip row should render");
    visual.simulate_click(rw_row.center(), Modifiers::none());
    frame(visual);

    assert!(
        visual
            .debug_bounds("agent-subagent-readonly-banner")
            .is_none()
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            assert!(!this.agent_panel.is_composer_read_only());
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("please continue", window, cx);
            });
        });
    });
    frame(visual);

    let send_btn = visual
        .debug_bounds("agent-send-button")
        .expect("send button should render");
    visual.simulate_click(send_btn.center(), Modifiers::none());
    frame(visual);
    assert!(driver.take_commands().iter().any(|cmd| matches!(
        cmd,
        AgentCommand::PromptSubagent { session_id, text, .. }
            if session_id == "sub-rw" && text == "please continue"
    )));

    Ok(())
}

#[test]
fn agent_panel_subagents_preserved_across_session_stash_and_restore() -> Result<()> {
    use crate::agent::protocol::{
        AgentSessionSnapshot, SubagentCapabilities, SubagentInfo, SubagentState,
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("src/lib.rs"), "pub fn answer() -> i32 { 42 }\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        Some("src/lib.rs"),
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;
    let (driver, _, _) = attach_mock_acp_agent(visual, &workspace, &root);

    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("root-stash-1".into()),
            ..AgentSessionSnapshot::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    wait(visual, "root-stash-1 ready", |v| {
        v.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .snapshot
                .session_id
                .as_deref()
                == Some("root-stash-1")
        })
    })?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::SubagentUpdated(SubagentInfo {
                    session_id: "sub-stash".into(),
                    parent_session_id: "root-stash-1".into(),
                    title: Some("Saved Worker".into()),
                    description: None,
                    cwd: None,
                    state: SubagentState::Running,
                    capabilities: SubagentCapabilities {
                        can_cancel: true,
                        can_prompt: false,
                    },
                    model: None,
                    thinking_level: None,
                }),
                window,
                cx,
            );
            this.focus_subagent("sub-stash".into(), window, cx);
        });
    });
    frame(visual);

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let handle_id = this.agent_panel.active_handle.as_ref().unwrap().id;
            this.stash_active_session(cx);
            {
                let bg = this
                    .agent_panel
                    .background_sessions
                    .get(&handle_id)
                    .expect("stashed session");
                assert_eq!(bg.subagents.len(), 1);
                assert_eq!(bg.focused_subagent_id.as_deref(), Some("sub-stash"));
            }
            assert!(this.agent_panel.subagents.is_empty());
            assert!(this.agent_panel.focused_subagent_id.is_none());

            this.restore_background_session(handle_id, window, cx);
            assert_eq!(this.agent_panel.subagents.len(), 1);
            assert_eq!(
                this.agent_panel.focused_subagent_id.as_deref(),
                Some("sub-stash")
            );
        });
    });

    Ok(())
}

#[test]
fn agent_panel_delete_active_acp_with_draft_replaces_in_place_without_stashing() -> Result<()> {
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub,
        protocol::{AgentCapabilities, AgentSessionSnapshot},
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        None,
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile = AgentProfile {
        id: "acp".into(),
        label: "ACP".into(),
        protocol: AgentProtocol::Acp,
        command: "acp".into(),
        args: Vec::new(),
        env: Default::default(),
    };
    let driver = MockBatch2Driver::new(AgentCapabilities {
        supports_session_switching: true,
        supports_session_delete: true,
        ..Default::default()
    });

    let initial_handle_id = visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile.clone(),
                AgentEndpoint::Local,
                driver.clone(),
            );
            let id = h.id;
            this.attach_agent_handle(h, window, cx);
            id
        })
    });

    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("acp-active-del".into()),
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: vec![TranscriptItem::User {
            id: "u1".into(),
            text: "Old message".into(),
            timestamp_ms: None,
        }],
    });
    wait(visual, "acp-active-del ready", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                && ws.agent_panel.snapshot.session_id.as_deref() == Some("acp-active-del")
        })
    })?;

    let _ = driver.take_commands();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("unsent draft text", window, cx);
            });
            this.delete_agent_session_from_picker(PathBuf::from("acp-active-del"), window, cx);
        });
    });
    frame(visual);

    let cmds = driver.take_commands();
    assert!(
        cmds.iter()
            .any(|cmd| matches!(cmd, AgentCommand::DeleteSession { path } if path == Path::new("acp-active-del"))),
        "expected DeleteSession for active ACP session: {cmds:?}"
    );
    assert!(
        cmds.iter()
            .any(|cmd| matches!(cmd, AgentCommand::NewSession)),
        "expected NewSession on same handle: {cmds:?}"
    );

    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert!(
            ws.agent_panel.background_sessions.is_empty(),
            "deleted active ACP session must not be stashed into background_sessions"
        );
        assert_eq!(
            ws.agent_panel.active_handle.as_ref().map(|h| h.id),
            Some(initial_handle_id),
            "must stay on the same handle so DeleteSession completes cleanly"
        );
        assert_eq!(
            ws.agent_panel.composer_input.read(cx).value().as_ref(),
            "unsent draft text"
        );
        assert!(ws.session.agent_session_path.is_none());
    });

    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("acp-fresh-after-del".into()),
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    wait(visual, "replacement ACP session ready", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                && ws.agent_panel.snapshot.session_id.as_deref() == Some("acp-fresh-after-del")
        })
    })?;

    Ok(())
}

#[test]
fn agent_panel_read_only_error_clears_refreshing_and_fork_failure_restores_readonly() -> Result<()>
{
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub,
        protocol::{AgentCapabilities, AgentSessionSnapshot},
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        None,
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile = AgentProfile {
        id: "acp".into(),
        label: "ACP".into(),
        protocol: AgentProtocol::Acp,
        command: "acp".into(),
        args: Vec::new(),
        env: Default::default(),
    };
    let driver = MockBatch2Driver::new(AgentCapabilities {
        supports_session_switching: true,
        supports_session_fork: true,
        ..Default::default()
    });

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile.clone(),
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.attach_agent_handle(h, window, cx);
        });
    });

    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("acp-main".into()),
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    wait(visual, "acp-main ready", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .snapshot
                .session_id
                .as_deref()
                == Some("acp-main")
        })
    })?;

    driver.emit(AgentEvent::SessionOccupied {
        session_id: "ro-occupied-1".into(),
        message: "In use".into(),
        can_read: true,
    });
    wait(visual, "read-only entered with refreshing=true", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .read_only_session
                .as_ref()
                .is_some_and(|ro| ro.refreshing && ro.can_fork)
        })
    })?;

    // Error during _session/read must clear ro.refreshing.
    driver.emit(AgentEvent::Error("session/read RPC failed".into()));
    wait(
        visual,
        "Error clears read_only_session.refreshing",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel
                    .read_only_session
                    .as_ref()
                    .is_some_and(|ro| !ro.refreshing)
                    && ws.agent_panel.last_error.as_deref() == Some("session/read RPC failed")
            })
        },
    )?;

    // Forking read-only keeps composer locked while pending and restores read_only_session on ForkFailed.
    let _ = driver.take_commands();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.fork_read_only_session(window, cx);
            assert!(this.agent_panel.read_only_session.is_none());
            assert!(this.agent_panel.pending_fork_read_only_backup.is_some());
            assert!(this.agent_panel.is_composer_read_only());
        });
    });
    wait(visual, "ForkSession dispatched", |_| {
        driver
            .take_commands()
            .into_iter()
            .any(|cmd| matches!(cmd, AgentCommand::ForkSession))
    })?;

    driver.emit(AgentEvent::ForkFailed {
        error: "fork rejected".into(),
    });
    wait(visual, "ForkFailed restores read_only_session", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel
                .read_only_session
                .as_ref()
                .is_some_and(|ro| ro.session_id == "ro-occupied-1" && ro.can_fork)
                && ws.agent_panel.pending_fork_read_only_backup.is_none()
                && ws.agent_panel.is_composer_read_only()
                && ws.agent_panel.last_error.as_deref() == Some("fork rejected")
        })
    })?;

    Ok(())
}

#[test]
fn agent_panel_fresh_empty_acp_does_not_overwrite_last_session_until_prompt_and_config_fallback_clears_old_path()
-> Result<()> {
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub,
        protocol::{AgentCapabilities, AgentSessionSnapshot},
    };

    // Part A: Fresh empty ACP session does not overwrite agent_last_sessions on profile switch until a message is sent.
    {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir_all(&root)?;
        fs::write(root.join("README.md"), "# Demo\n")?;
        init_git_repo(&root)?;

        let (app, workspace, handle) = setup_workspace(
            &root,
            "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n[agent.profiles.pi]\nlabel = \"Pi\"\nprotocol = \"pi_rpc\"\ncommand = \"pi\"\n",
            None,
        )?;
        let mut visual = VisualTestContext::from_window(handle, &app);
        let visual = &mut visual;

        let project_key = visual.update(|_, cx| {
            workspace
                .read(cx)
                .repository
                .as_deref()
                .map(ProjectAgentHub::project_key)
                .unwrap()
        });
        let acp_profile = AgentProfile {
            id: "acp".into(),
            label: "ACP".into(),
            protocol: AgentProtocol::Acp,
            command: "acp".into(),
            args: Vec::new(),
            env: Default::default(),
        };
        let driver = MockBatch2Driver::new(AgentCapabilities {
            supports_session_switching: true,
            ..Default::default()
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.session.agent_open = Some(true);
                let h = this.agent_panel.hub.insert(
                    project_key.clone(),
                    root.clone(),
                    acp_profile.clone(),
                    AgentEndpoint::Local,
                    driver.clone(),
                );
                this.attach_agent_handle(h, window, cx);
            });
        });

        driver.emit(AgentEvent::Ready {
            state: AgentSessionSnapshot {
                session_id: Some("acp-real-1".into()),
                ..Default::default()
            },
            models: Vec::new(),
            thinking_levels: Vec::new(),
            messages: vec![TranscriptItem::User {
                id: "u1".into(),
                text: "Real session".into(),
                timestamp_ms: None,
            }],
        });
        wait(visual, "acp-real-1 persisted", |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.session.agent_last_sessions.get("acp") == Some(&PathBuf::from("acp-real-1"))
                    && !ws.agent_panel.session_is_fresh_empty_acp
            })
        })?;

        // Start new empty ACP session -> active_session_key is updated, but agent_last_sessions retains acp-real-1.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.start_new_agent_session(window, cx);
            });
        });
        driver.emit(AgentEvent::Ready {
            state: AgentSessionSnapshot {
                session_id: Some("acp-empty-2".into()),
                ..Default::default()
            },
            models: Vec::new(),
            thinking_levels: Vec::new(),
            messages: Vec::new(),
        });
        wait(visual, "acp-empty-2 ready as fresh empty", |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.session_is_fresh_empty_acp
                    && ws.agent_panel.active_session_key == Some(PathBuf::from("acp-empty-2"))
                    && ws.session.agent_session_path.is_none()
                    && ws.session.agent_last_sessions.get("acp")
                        == Some(&PathBuf::from("acp-real-1"))
            })
        })?;

        // Switching to Pi must NOT overwrite agent_last_sessions["acp"] with "acp-empty-2".
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.select_agent_profile("pi".into(), window, cx);
                assert_eq!(
                    this.session.agent_last_sessions.get("acp"),
                    Some(&PathBuf::from("acp-real-1"))
                );
            });
        });

        // Re-attach ACP on a fresh empty session and send a prompt -> materializes and persists it.
        let driver2 = MockBatch2Driver::new(AgentCapabilities {
            supports_session_switching: true,
            ..Default::default()
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.session.agent_profile = Some("acp".into());
                this.session.agent_session_path = None;
                let h = this.agent_panel.hub.insert(
                    project_key.clone(),
                    root.clone(),
                    acp_profile.clone(),
                    AgentEndpoint::Local,
                    driver2.clone(),
                );
                this.agent_panel.reset_session_view_state(cx);
                this.attach_agent_handle(h, window, cx);
            });
        });
        driver2.emit(AgentEvent::Ready {
            state: AgentSessionSnapshot {
                session_id: Some("acp-empty-3".into()),
                ..Default::default()
            },
            models: Vec::new(),
            thinking_levels: Vec::new(),
            messages: Vec::new(),
        });
        wait(visual, "acp-empty-3 ready as fresh empty", |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.session_is_fresh_empty_acp
                    && ws.agent_panel.snapshot.session_id.as_deref() == Some("acp-empty-3")
            })
        })?;

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.agent_panel.composer_input.update(cx, |input, cx| {
                    input.set_value("hello materialize", window, cx);
                });
                this.send_agent_prompt(crate::agent::protocol::DeliveryMode::Normal, window, cx);
                assert!(!this.agent_panel.session_is_fresh_empty_acp);
                assert_eq!(
                    this.session.agent_session_path,
                    Some(PathBuf::from("acp-empty-3"))
                );
                assert_eq!(
                    this.session.agent_last_sessions.get("acp"),
                    Some(&PathBuf::from("acp-empty-3"))
                );
            });
        });
    }

    // Part B: Deleting active profile in config falls back to default profile without leaking old agent_session_path.
    {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir_all(&root)?;
        fs::write(root.join("README.md"), "# Demo\n")?;
        init_git_repo(&root)?;

        let pi_log = fixture.path().join("mock_pi_log.jsonl");
        let mock_pi = write_mock_pi_script(fixture.path(), &pi_log, &root)?;
        let acp_log = fixture.path().join("mock_acp_log.jsonl");
        let mock_acp = write_mock_acp_shared_pool_script(fixture.path(), &acp_log)?;

        let config_with_temp = format!(
            "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nlabel = \"Pi\"\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n[agent.profiles.acp_temp]\nlabel = \"Temp ACP\"\nprotocol = \"acp\"\ncommand = {:?}\n",
            mock_pi.to_string_lossy(),
            mock_acp.to_string_lossy(),
        );
        let config_without_temp = format!(
            "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nlabel = \"Pi\"\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
            mock_pi.to_string_lossy(),
        );

        let (app, workspace, handle) = setup_workspace(&root, &config_with_temp, None)?;
        let mut visual = VisualTestContext::from_window(handle, &app);
        let visual = &mut visual;

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.select_agent_profile("acp_temp".into(), window, cx);
                if !this.agent_panel_open() {
                    this.toggle_agent_panel(window, cx);
                }
            });
        });
        wait(visual, "acp_temp idle", |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.active_agent_profile().id == "acp_temp"
                    && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
            })
        })?;

        // Simulate acp_temp having a non-empty persisted session path before it is deleted from config.
        visual.update(|_, cx| {
            workspace.update(cx, |this, _| {
                this.session.agent_session_path = Some(PathBuf::from("acp-temp-session-42"));
            });
        });

        let config_path = fixture.path().join("config.toml");
        fs::write(&config_path, &config_without_temp)?;
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let prev = this.config.clone();
                this.config.reload().unwrap();
                this.apply_config(&prev, window, cx);
                assert_eq!(this.session.agent_profile.as_deref(), Some("pi"));
                assert_eq!(this.session.agent_session_path, None);
            });
        });
        wait(
            visual,
            "pi spawned without leaked acp_temp session path",
            |visual| {
                visual.update(|_, cx| {
                    let ws = workspace.read(cx);
                    ws.active_agent_profile().id == "pi"
                        && ws
                            .agent_panel
                            .active_handle
                            .as_ref()
                            .is_some_and(|h| h.profile.id == "pi")
                        && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                        && ws.session.agent_session_path.is_none()
                        && ws.agent_panel.snapshot.session_file.is_none()
                })
            },
        )?;
    }

    Ok(())
}

#[test]
fn agent_panel_restart_local_pi_clears_deleted_session_file_and_switch_error_rolls_back()
-> Result<()> {
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub,
        protocol::{AgentCapabilities, AgentSessionSnapshot},
    };

    // Part A: Restarting a local Pi session whose .jsonl file was deleted clears agent_session_path.
    {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir_all(&root)?;
        fs::write(root.join("README.md"), "# Demo\n")?;
        init_git_repo(&root)?;

        let stale_session = fixture.path().join("deleted-pi-session.jsonl");
        fs::write(
            &stale_session,
            concat!(
                "{\"type\":\"session\",\"id\":\"pi-stale\"}\n",
                "{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"Hello\",\"timestamp\":1}}\n",
            ),
        )?;

        let pi_log = fixture.path().join("mock_pi_log.jsonl");
        let mock_pi = write_mock_pi_script(fixture.path(), &pi_log, &root)?;
        let config_toml = format!(
            "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nlabel = \"Pi\"\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
            mock_pi.to_string_lossy(),
        );

        let (app, workspace, handle) = setup_workspace(&root, &config_toml, None)?;
        let mut visual = VisualTestContext::from_window(handle, &app);
        let visual = &mut visual;

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.session.agent_session_path = Some(stale_session.clone());
                if !this.agent_panel_open() {
                    this.toggle_agent_panel(window, cx);
                }
            });
        });
        wait(visual, "pi booted with stale_session", |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                    && ws.session.agent_session_path.as_ref() == Some(&stale_session)
                    && !ws.agent_panel.transcript.is_empty()
            })
        })?;

        // Delete the .jsonl file and put the session in Failed state, then click Restart.
        fs::remove_file(&stale_session)?;
        visual.update(|_, cx| {
            workspace.update(cx, |this, cx| {
                this.agent_panel.run_state = AgentRunState::Failed("process exited".into());
                cx.notify();
            });
        });
        wait(
            visual,
            "restart button visible on Failed banner",
            |visual| visual.debug_bounds("agent-restart-session").is_some(),
        )?;

        let restart_btn = visual.debug_bounds("agent-restart-session").unwrap();
        visual.simulate_click(restart_btn.center(), Modifiers::none());
        wait(
            visual,
            "restarted pi cleared deleted session file path",
            |visual| {
                visual.update(|_, cx| {
                    let ws = workspace.read(cx);
                    matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                        && ws.session.agent_session_path.is_none()
                        && ws.agent_panel.snapshot.session_file.is_none()
                })
            },
        )?;
    }

    // Part B: Synchronous send failure in switch_agent_session rolls back active_session_key & agent_session_path.
    {
        struct FailingSwitchDriver {
            _events_tx: async_channel::Sender<AgentEvent>,
            events_rx: async_channel::Receiver<AgentEvent>,
        }
        impl crate::agent::protocol::AgentDriver for FailingSwitchDriver {
            fn capabilities(&self) -> AgentCapabilities {
                AgentCapabilities {
                    supports_session_switching: true,
                    ..Default::default()
                }
            }
            fn send(&self, command: AgentCommand) -> Result<()> {
                if matches!(command, AgentCommand::SwitchSession { .. }) {
                    anyhow::bail!("switch channel closed");
                }
                Ok(())
            }
            fn events(&self) -> async_channel::Receiver<AgentEvent> {
                self.events_rx.clone()
            }
        }

        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("repo");
        fs::create_dir_all(&root)?;
        fs::write(root.join("README.md"), "# Demo\n")?;
        init_git_repo(&root)?;

        let (app, workspace, handle) = setup_workspace(
            &root,
            "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
            None,
        )?;
        let mut visual = VisualTestContext::from_window(handle, &app);
        let visual = &mut visual;

        let project_key = visual.update(|_, cx| {
            workspace
                .read(cx)
                .repository
                .as_deref()
                .map(ProjectAgentHub::project_key)
                .unwrap()
        });
        let profile = AgentProfile {
            id: "acp".into(),
            label: "ACP".into(),
            protocol: AgentProtocol::Acp,
            command: "acp".into(),
            args: Vec::new(),
            env: Default::default(),
        };
        let (events_tx, events_rx) = async_channel::unbounded();
        let driver = Arc::new(FailingSwitchDriver {
            _events_tx: events_tx.clone(),
            events_rx,
        });

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.session.agent_open = Some(true);
                let h = this.agent_panel.hub.insert(
                    project_key,
                    root.clone(),
                    profile,
                    AgentEndpoint::Local,
                    driver.clone(),
                );
                this.attach_agent_handle(h, window, cx);
            });
        });

        events_tx
            .try_send(AgentEvent::Ready {
                state: AgentSessionSnapshot {
                    session_id: Some("acp-orig-1".into()),
                    ..Default::default()
                },
                models: Vec::new(),
                thinking_levels: Vec::new(),
                messages: vec![TranscriptItem::User {
                    id: "u1".into(),
                    text: "Existing".into(),
                    timestamp_ms: None,
                }],
            })
            .unwrap();
        wait(visual, "acp-orig-1 ready", |visual| {
            visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .agent_panel
                    .snapshot
                    .session_id
                    .as_deref()
                    == Some("acp-orig-1")
            })
        })?;

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.switch_agent_session(PathBuf::from("acp-target-bad"), window, cx);
                assert_eq!(
                    this.agent_panel.active_session_key,
                    Some(PathBuf::from("acp-orig-1"))
                );
                assert_eq!(
                    this.session.agent_session_path,
                    Some(PathBuf::from("acp-orig-1"))
                );
                assert!(this.agent_panel.idle_switch_backup.is_none());
                assert!(matches!(
                    this.agent_panel.run_state,
                    AgentRunState::Failed(_)
                ));
            });
        });
    }

    Ok(())
}

#[test]
fn agent_panel_session_picker_auto_fills_and_infinite_scrolls_without_persistent_load_more_button()
-> Result<()> {
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, AgentSessionSummary, ProjectAgentHub,
        protocol::{AgentCapabilities, AgentSessionSnapshot},
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        None,
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile = AgentProfile {
        id: "acp".into(),
        label: "ACP".into(),
        protocol: AgentProtocol::Acp,
        command: "acp".into(),
        args: Vec::new(),
        env: Default::default(),
    };
    let driver = MockBatch2Driver::new(AgentCapabilities {
        supports_session_switching: true,
        ..Default::default()
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key,
                root.clone(),
                profile,
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.attach_agent_handle(h, window, cx);
        });
    });

    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("sess-cur".into()),
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    wait(visual, "acp idle", |visual| {
        visual.update(|_, cx| {
            matches!(
                workspace.read(cx).agent_panel.run_state,
                AgentRunState::Idle
            )
        })
    })?;

    // Open session picker -> sends ListSessions.
    let _ = driver.take_commands();
    let trigger = visual
        .debug_bounds("agent-session-picker-trigger")
        .expect("session picker trigger");
    visual.simulate_click(trigger.center(), Modifiers::none());
    wait(visual, "picker open and ListSessions sent", |visual| {
        visual.debug_bounds("agent-session-picker").is_some()
            && driver
                .take_commands()
                .into_iter()
                .any(|cmd| matches!(cmd, AgentCommand::ListSessions))
    })?;

    // Empty page with next_cursor must NOT show "agent-sessions-load-more" as "No sessions found" error;
    // instead it auto-triggers ListSessionsMore to continue fetching.
    driver.emit(AgentEvent::SessionsListed {
        sessions: Vec::new(),
        next_cursor: Some("p1".into()),
        append: false,
    });
    wait(visual, "empty page with cursor auto-requests p1", |_| {
        driver
            .take_commands()
            .into_iter()
            .any(|cmd| matches!(cmd, AgentCommand::ListSessionsMore { cursor } if cursor == "p1"))
    })?;
    assert!(visual.debug_bounds("agent-sessions-loading-more").is_some());

    // Emit 3 sessions with cursor p2 -> still below min visible rows (8), so auto-fills p2.
    let make_summary = |idx: usize| AgentSessionSummary {
        id: format!("sess-{idx}"),
        path: PathBuf::from(format!("sess-{idx}")),
        cwd: root.clone(),
        title: format!("Session {idx}"),
        updated_at_ms: 1_700_000_000_000 + idx as u64,
        message_count: 1,
        worktree_name: None,
        is_main_worktree: true,
    };
    driver.emit(AgentEvent::SessionsListed {
        sessions: (1..=3).map(make_summary).collect(),
        next_cursor: Some("p2".into()),
        append: true,
    });
    wait(visual, "3 rows auto-triggers p2", |_| {
        driver
            .take_commands()
            .into_iter()
            .any(|cmd| matches!(cmd, AgentCommand::ListSessionsMore { cursor } if cursor == "p2"))
    })?;

    // Emit 7 more sessions (total 10, overflowing picker viewport) with cursor p3 ->
    // stops auto-loading AND hides the persistent load-more button while scrollable.
    driver.emit(AgentEvent::SessionsListed {
        sessions: (4..=10).map(make_summary).collect(),
        next_cursor: Some("p3".into()),
        append: true,
    });
    wait(
        visual,
        "10 rows rendered and scrollable without load-more button",
        |visual| {
            frame(visual);
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.sessions.len() == 10
                    && !ws.agent_panel.sessions_loading_more
                    && ws.agent_panel.session_picker_scroll.max_offset().y > px(0.)
            }) && visual.debug_bounds("agent-sessions-load-more").is_none()
        },
    )?;
    assert!(
        !driver
            .take_commands()
            .into_iter()
            .any(|cmd| matches!(cmd, AgentCommand::ListSessionsMore { .. })),
        "scrollable viewport with >= 8 rows should not auto-load p3 before scrolling"
    );

    // Scroll to the bottom of the picker -> infinite scroll automatically triggers ListSessionsMore("p3").
    let list_bounds = visual
        .debug_bounds("agent-session-row:sess-1")
        .expect("session row bounds");
    for _ in 0..8 {
        visual.simulate_event(ScrollEvent {
            position: list_bounds.center(),
            delta: ScrollDelta::Lines(point(0., -6.)),
            ..ScrollEvent::default()
        });
        frame(visual);
    }
    wait(
        visual,
        "scrolling to bottom triggers ListSessionsMore(p3)",
        |_| {
            driver.take_commands().into_iter().any(
                |cmd| matches!(cmd, AgentCommand::ListSessionsMore { cursor } if cursor == "p3"),
            )
        },
    )?;
    assert!(visual.debug_bounds("agent-sessions-loading-more").is_some());

    // Emit final page -> cursor cleared and loading-more spinner disappears.
    driver.emit(AgentEvent::SessionsListed {
        sessions: (11..=12).map(make_summary).collect(),
        next_cursor: None,
        append: true,
    });
    wait(
        visual,
        "final page appended and loading indicator cleared",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.sessions.len() == 12
                    && ws.agent_panel.sessions_next_cursor.is_none()
                    && !ws.agent_panel.sessions_loading_more
            }) && visual.debug_bounds("agent-sessions-loading-more").is_none()
                && visual.debug_bounds("agent-sessions-load-more").is_none()
        },
    )?;

    Ok(())
}

#[test]
fn agent_panel_session_content_search_hover_preview_and_manager_batch_delete_acp() -> Result<()> {
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, AgentSessionSummary, ProjectAgentHub,
        protocol::{AgentCapabilities, AgentSessionSnapshot, AssistantBlock, TranscriptItem},
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        None,
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile = AgentProfile {
        id: "acp".into(),
        label: "ACP".into(),
        protocol: AgentProtocol::Acp,
        command: "acp".into(),
        args: Vec::new(),
        env: Default::default(),
    };
    let driver = MockBatch2Driver::new(AgentCapabilities {
        supports_session_switching: true,
        supports_session_delete: true,
        ..Default::default()
    });

    // Pre-seed a cold session in SQLite that is NOT in page 1 of session/list.
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        let index = ws.store.agent_session_index();
        let cold_summary = AgentSessionSummary {
            id: "sess-cold-1".into(),
            path: PathBuf::from("sess-cold-1"),
            cwd: root.clone(),
            title: "Older optimization task".into(),
            updated_at_ms: 1_700_000_000_000,
            message_count: 2,
            worktree_name: None,
            is_main_worktree: true,
        };
        let cold_transcript = vec![
            TranscriptItem::User {
                id: "u-cold".into(),
                text: "请帮我排查 全文检索 延迟问题".into(),
                timestamp_ms: Some(1000),
            },
            TranscriptItem::Assistant {
                id: "a-cold".into(),
                blocks: vec![AssistantBlock::Text {
                    text: "已经通过 SQLite trigram 索引完成延迟优化。".into(),
                }],
                model: None,
                provider: None,
                usage: None,
                stop_reason: None,
                error_message: None,
                streaming: false,
                timestamp_ms: Some(2000),
                duration_ms: None,
            },
        ];
        index
            .upsert_transcript(
                "local",
                "acp",
                &cold_summary,
                &cold_transcript,
                None,
                None,
                None,
            )
            .unwrap();
    });

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key,
                root.clone(),
                profile,
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.attach_agent_handle(h, window, cx);
        });
    });

    // Runtime indexing on Ready for sess-cur.
    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("sess-cur".into()),
            session_name: Some("Current Active Session".into()),
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: vec![
            TranscriptItem::User {
                id: "u1".into(),
                text: "Inspect hover preview".into(),
                timestamp_ms: Some(1000),
            },
            TranscriptItem::Assistant {
                id: "a1".into(),
                blocks: vec![AssistantBlock::Text {
                    text: "Tail assistant message for hover preview.".into(),
                }],
                model: None,
                provider: None,
                usage: None,
                stop_reason: None,
                error_message: None,
                streaming: false,
                timestamp_ms: Some(2000),
                duration_ms: None,
            },
        ],
    });
    wait(visual, "acp idle and current session indexed", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                && ws
                    .agent_panel
                    .indexed_sessions
                    .get("sess-cur")
                    .is_some_and(|rec| rec.content_indexed && rec.tail_messages.len() == 2)
        })
    })?;

    // Open quick picker -> ListSessions sent.
    let _ = driver.take_commands();
    let trigger = visual
        .debug_bounds("agent-session-picker-trigger")
        .expect("session picker trigger");
    visual.simulate_click(trigger.center(), Modifiers::none());
    wait(visual, "picker open", |visual| {
        visual.debug_bounds("agent-session-picker").is_some()
            && driver
                .take_commands()
                .into_iter()
                .any(|cmd| matches!(cmd, AgentCommand::ListSessions))
    })?;

    // Emit 8 rows in page 1 (with sess-cur at the top) + cursor c2 (stops idle auto-load because >= 8 rows).
    let mut page1 = vec![
        AgentSessionSummary {
            id: "sess-cur".into(),
            path: PathBuf::from("sess-cur"),
            cwd: root.clone(),
            title: "Current Active Session".into(),
            updated_at_ms: 1_700_000_002_000,
            message_count: 2,
            worktree_name: None,
            is_main_worktree: true,
        },
        AgentSessionSummary {
            id: "sess-page1-b".into(),
            path: PathBuf::from("sess-page1-b"),
            cwd: root.clone(),
            title: "Page1 Delete B".into(),
            updated_at_ms: 1_700_000_001_001,
            message_count: 1,
            worktree_name: None,
            is_main_worktree: true,
        },
        AgentSessionSummary {
            id: "sess-page1-a".into(),
            path: PathBuf::from("sess-page1-a"),
            cwd: root.clone(),
            title: "Page1 Delete A".into(),
            updated_at_ms: 1_700_000_001_000,
            message_count: 1,
            worktree_name: None,
            is_main_worktree: true,
        },
    ];
    for i in 1..=5 {
        page1.push(AgentSessionSummary {
            id: format!("sess-extra-{i}"),
            path: PathBuf::from(format!("sess-extra-{i}")),
            cwd: root.clone(),
            title: format!("Extra Session {i}"),
            updated_at_ms: 1_700_000_000_100 + i as u64,
            message_count: 1,
            worktree_name: None,
            is_main_worktree: true,
        });
    }
    driver.emit(AgentEvent::SessionsListed {
        sessions: page1,
        next_cursor: Some("c2".into()),
        append: false,
    });
    wait(visual, "page 1 rows visible in picker", |visual| {
        visual
            .debug_bounds("agent-session-row:sess-page1-a")
            .is_some()
            && visual.debug_bounds("agent-session-row:sess-cur").is_some()
    })?;

    // Hover over sess-cur row -> agent-session-hover-preview appears with tail message.
    let row_bounds = visual
        .debug_bounds("agent-session-row:sess-cur")
        .expect("sess-cur row bounds");
    let hover_delay =
        visual.update(|_, cx| gpui_component::tooltip::TooltipDefaults::global(cx).show_delay());
    visual.simulate_mouse_move(row_bounds.center(), None, Modifiers::default());
    visual
        .executor()
        .advance_clock(hover_delay + Duration::from_millis(80));
    wait(visual, "hover tail preview visible", |visual| {
        visual.debug_bounds("agent-session-hover-preview").is_some()
    })?;

    // Move mouse away to dismiss hover tooltip, then verify arrow-key navigation triggers preview.
    visual.simulate_mouse_move(point(px(1.), px(1.)), None, Modifiers::default());
    visual.executor().advance_clock(Duration::from_millis(400));
    frame(visual);
    visual.simulate_keystrokes("down");
    frame(visual);
    visual.executor().advance_clock(Duration::from_millis(120));
    wait(visual, "keyboard navigation preview visible", |visual| {
        visual.debug_bounds("agent-session-hover-preview").is_some()
    })?;

    // Search by CJK body content not in page 1 -> finds sess-cold-1 and drains cursor c2.
    let _ = driver.take_commands();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.session_filter.update(cx, |input, cx| {
                input.focus(window, cx);
            });
        });
    });
    visual.simulate_input("全文检索");
    wait(
        visual,
        "content search finds sess-cold-1 beyond page 1",
        |visual| {
            visual
                .debug_bounds("agent-session-row:sess-cold-1")
                .is_some()
                && visual.update(|_, cx| {
                    workspace
                        .read(cx)
                        .agent_panel
                        .session_search_results
                        .as_ref()
                        .is_some_and(|hits| {
                            hits.iter().any(|h| {
                                h.summary.id == "sess-cold-1"
                                    && h.match_snippet
                                        .as_deref()
                                        .is_some_and(|s| s.contains("全文检索"))
                            })
                        })
                })
        },
    )?;
    assert!(
        driver
            .take_commands()
            .into_iter()
            .any(|cmd| matches!(cmd, AgentCommand::ListSessionsMore { cursor } if cursor == "c2")),
        "searching in picker should trigger background pagination drain"
    );
    driver.emit(AgentEvent::SessionsListed {
        sessions: Vec::new(),
        next_cursor: None,
        append: true,
    });
    frame(visual);

    // Open dual-pane Session Manager from the picker manage button.
    let manage_btn = visual
        .debug_bounds("agent-session-picker-manage")
        .expect("picker manage button");
    visual.simulate_click(manage_btn.center(), Modifiers::none());
    wait(visual, "session manager modal open", |visual| {
        visual.debug_bounds("agent-session-manager").is_some()
            && visual
                .debug_bounds("agent-session-manager-preview")
                .is_some()
            && visual
                .debug_bounds("agent-session-manager-row:sess-cold-1")
                .is_some()
    })?;

    // Drain Refresh ListSessions command triggered on modal open, then test zero-SwitchSession preview click.
    driver.emit(AgentEvent::SessionsListed {
        sessions: vec![
            AgentSessionSummary {
                id: "sess-page1-b".into(),
                path: PathBuf::from("sess-page1-b"),
                cwd: root.clone(),
                title: "Page1 Delete B".into(),
                updated_at_ms: 1_700_000_001_001,
                message_count: 1,
                worktree_name: None,
                is_main_worktree: true,
            },
            AgentSessionSummary {
                id: "sess-page1-a".into(),
                path: PathBuf::from("sess-page1-a"),
                cwd: root.clone(),
                title: "Page1 Delete A".into(),
                updated_at_ms: 1_700_000_001_000,
                message_count: 1,
                worktree_name: None,
                is_main_worktree: true,
            },
        ],
        next_cursor: None,
        append: false,
    });
    wait(visual, "session manager list settled", |visual| {
        visual
            .debug_bounds("agent-session-manager-row:sess-cold-1")
            .is_some()
            && visual
                .debug_bounds("agent-session-manager-row:sess-page1-a")
                .is_some()
    })?;
    let _ = driver.take_commands();

    let cold_row = visual
        .debug_bounds("agent-session-manager-row:sess-cold-1")
        .expect("cold row in manager");
    visual.simulate_click(cold_row.center(), Modifiers::none());
    frame(visual);
    assert!(
        !driver
            .take_commands()
            .into_iter()
            .any(|cmd| matches!(cmd, AgentCommand::SwitchSession { .. })),
        "highlighting a row in Session Manager must NOT send SwitchSession"
    );

    // Multi-select sess-page1-a & sess-page1-b and batch delete -> serialized DeleteSession.
    let chk_a = visual
        .debug_bounds("agent-session-manager-check:sess-page1-a")
        .expect("checkbox a");
    visual.simulate_click(chk_a.center(), Modifiers::none());
    let chk_b = visual
        .debug_bounds("agent-session-manager-check:sess-page1-b")
        .expect("checkbox b");
    visual.simulate_click(chk_b.center(), Modifiers::none());
    wait(visual, "batch delete button visible", |visual| {
        visual
            .debug_bounds("agent-session-manager-batch-delete")
            .is_some()
    })?;

    let del_btn = visual
        .debug_bounds("agent-session-manager-batch-delete")
        .unwrap();
    visual.simulate_click(del_btn.center(), Modifiers::none());
    wait(visual, "batch delete confirm visible", |visual| {
        visual
            .debug_bounds("agent-session-manager-batch-delete-confirm")
            .is_some()
    })?;

    let _ = driver.take_commands();
    let confirm_btn = visual
        .debug_bounds("agent-session-manager-batch-delete-confirm")
        .unwrap();
    visual.simulate_click(confirm_btn.center(), Modifiers::none());

    // First DeleteSession sent (only 1 in flight, serialized).
    let mut first_deleted = None;
    wait(visual, "first DeleteSession dispatched", |_| {
        let cmds = driver.take_commands();
        let deletes: Vec<PathBuf> = cmds
            .into_iter()
            .filter_map(|cmd| match cmd {
                AgentCommand::DeleteSession { path } => Some(path),
                _ => None,
            })
            .collect();
        if deletes.len() == 1 {
            first_deleted = Some(deletes[0].to_string_lossy().into_owned());
            true
        } else {
            false
        }
    })?;
    let first_id = first_deleted.unwrap();
    assert!(first_id == "sess-page1-b" || first_id == "sess-page1-a");

    // Finish first delete -> dispatches second DeleteSession, still no ListSessions refresh yet.
    driver.emit(AgentEvent::SessionDeleted {
        session_id: first_id.clone(),
        error: None,
    });
    let mut second_deleted = None;
    wait(
        visual,
        "second DeleteSession dispatched after first completes",
        |_| {
            let cmds = driver.take_commands();
            assert!(
                !cmds.iter().any(|c| matches!(c, AgentCommand::ListSessions)),
                "ListSessions must wait until batch delete queue drains"
            );
            for cmd in cmds {
                if let AgentCommand::DeleteSession { path } = cmd {
                    second_deleted = Some(path.to_string_lossy().into_owned());
                    return true;
                }
            }
            false
        },
    )?;
    let second_id = second_deleted.unwrap();
    assert_ne!(second_id, first_id);

    // Finish second delete -> single ListSessions refresh dispatched and SQLite index cleaned.
    driver.emit(AgentEvent::SessionDeleted {
        session_id: second_id,
        error: None,
    });
    wait(visual, "single ListSessions after batch drains", |_| {
        driver
            .take_commands()
            .into_iter()
            .any(|cmd| matches!(cmd, AgentCommand::ListSessions))
    })?;
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert!(ws.agent_panel.pending_acp_delete_queue.is_empty());
        assert!(!ws.agent_panel.acp_delete_in_flight);
        assert!(
            !ws.agent_panel.indexed_sessions.contains_key("sess-page1-a")
                && !ws.agent_panel.indexed_sessions.contains_key("sess-page1-b")
        );
    });

    Ok(())
}

#[test]
fn agent_panel_pi_session_content_search_and_batch_delete_jsonl() -> Result<()> {
    use crate::agent::discovery::encode_pi_cwd;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let sessions_dir = fixture.path().join("pi-sessions");
    let repo_sess_dir = sessions_dir.join(encode_pi_cwd(&root));
    fs::create_dir_all(&repo_sess_dir)?;

    let write_pi = |name: &str, id: &str, title: &str, body: &str| -> PathBuf {
        let path = repo_sess_dir.join(name);
        let lines = [
            serde_json::json!({ "type": "session", "version": 3, "id": id, "cwd": root }),
            serde_json::json!({ "type": "session_info", "name": title }),
            serde_json::json!({
                "type": "message",
                "message": { "role": "user", "content": format!("Prompt for {id}"), "timestamp": 1000 }
            }),
            serde_json::json!({
                "type": "message",
                "message": {
                    "role": "assistant",
                    "content": [{ "type": "text", "text": body }],
                    "timestamp": 2000
                }
            }),
        ];
        fs::write(
            &path,
            lines
                .iter()
                .map(|v| serde_json::to_string(v).unwrap())
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();
        path
    };

    let path_alpha = write_pi(
        "alpha.jsonl",
        "pi-alpha",
        "Alpha Task",
        "Contains alpha_needle",
    );
    std::thread::sleep(Duration::from_millis(15));
    let path_beta = write_pi(
        "beta.jsonl",
        "pi-beta",
        "Beta Task",
        "Contains beta_needle_marker",
    );
    std::thread::sleep(Duration::from_millis(15));
    let path_gamma = write_pi(
        "gamma.jsonl",
        "pi-gamma",
        "Gamma Task",
        "Contains gamma_keep",
    );

    let log_path = fixture.path().join("mock_pi_log.jsonl");
    let mock_pi = write_mock_pi_script(fixture.path(), &log_path, &root)?;
    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"pi\"\n[agent.profiles.pi]\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
        mock_pi.to_string_lossy()
    );

    let (app, workspace, handle) = setup_workspace(&root, &config_toml, Some("README.md"))?;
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
    wait(visual, "pi sessions loaded and disk-indexed", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.sessions.len() == 3
                && ws.agent_panel.session_index_stats.content_indexed_count == 3
        })
    })?;

    visual.update(|window, cx| window.dispatch_action(Box::new(ManageAgentSessions), cx));
    wait(visual, "session manager opened for pi", |visual| {
        visual.debug_bounds("agent-session-manager").is_some()
            && visual
                .debug_bounds("agent-session-manager-row:pi-beta")
                .is_some()
    })?;

    // Content search finds pi-beta by assistant body text.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel
                .session_manager_filter
                .update(cx, |input, cx| {
                    input.focus(window, cx);
                });
        });
    });
    visual.simulate_input("beta_needle_marker");
    wait(visual, "pi-beta filtered by body content", |visual| {
        visual
            .debug_bounds("agent-session-manager-row:pi-beta")
            .is_some()
            && visual
                .debug_bounds("agent-session-manager-row:pi-alpha")
                .is_none()
            && visual
                .debug_bounds("agent-session-manager-row:pi-gamma")
                .is_none()
    })?;

    // Clear filter, check alpha and beta, batch delete them.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel
                .session_manager_filter
                .update(cx, |input, cx| {
                    input.focus(window, cx);
                    input.select_all(window, cx);
                });
        });
    });
    visual.simulate_keystrokes("backspace");
    wait(visual, "all 3 pi rows visible again", |visual| {
        visual
            .debug_bounds("agent-session-manager-row:pi-alpha")
            .is_some()
            && visual
                .debug_bounds("agent-session-manager-row:pi-beta")
                .is_some()
    })?;

    let chk_alpha = visual
        .debug_bounds("agent-session-manager-check:pi-alpha")
        .unwrap();
    visual.simulate_click(chk_alpha.center(), Modifiers::none());
    let chk_beta = visual
        .debug_bounds("agent-session-manager-check:pi-beta")
        .unwrap();
    visual.simulate_click(chk_beta.center(), Modifiers::none());
    wait(visual, "pi batch delete button visible", |visual| {
        visual
            .debug_bounds("agent-session-manager-batch-delete")
            .is_some()
    })?;
    let del_btn = visual
        .debug_bounds("agent-session-manager-batch-delete")
        .unwrap();
    visual.simulate_click(del_btn.center(), Modifiers::none());
    wait(visual, "pi batch delete confirm visible", |visual| {
        visual
            .debug_bounds("agent-session-manager-batch-delete-confirm")
            .is_some()
    })?;
    let confirm_btn = visual
        .debug_bounds("agent-session-manager-batch-delete-confirm")
        .unwrap();
    visual.simulate_click(confirm_btn.center(), Modifiers::none());

    wait(
        visual,
        "alpha and beta deleted from disk and index",
        |visual| {
            !path_alpha.exists()
                && !path_beta.exists()
                && path_gamma.exists()
                && visual.update(|_, cx| {
                    let ws = workspace.read(cx);
                    ws.agent_panel.sessions.len() == 1
                        && ws.agent_panel.sessions[0].id == "pi-gamma"
                        && ws.agent_panel.session_index_stats.total_count == 1
                })
        },
    )?;

    Ok(())
}

#[test]
fn agent_panel_form_antigravity_style_select_multi_bool_number_and_validation() -> Result<()> {
    use crate::agent::{
        AgentEndpoint, AgentProfile, ProjectAgentHub,
        protocol::{
            AgentCapabilities, AgentSessionSnapshot, FormField, FormFieldKind, FormOption,
            InteractionRequest, InteractionResponse,
        },
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(&root, "[lsp]\nenabled = false\n", None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile = AgentProfile::preset_antigravity();
    let driver = MockBatch2Driver::new(AgentCapabilities::default());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile.clone(),
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.attach_agent_handle(h, window, cx);
        });
    });
    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("agy-1".into()),
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    wait(visual, "antigravity session ready", |visual| {
        visual.update(|_, cx| {
            matches!(
                workspace.read(cx).agent_panel.run_state,
                AgentRunState::Idle
            )
        })
    })?;
    let _ = driver.take_commands();

    driver.emit(AgentEvent::InteractionRequested(InteractionRequest::Form {
        id: "agy-form-1".into(),
        title: Some("Deploy Plan".into()),
        message: "Choose deployment parameters".into(),
        description: Some("Review choices before applying.".into()),
        fields: vec![
            FormField {
                name: "target".into(),
                title: "Target".into(),
                description: None,
                required: true,
                kind: FormFieldKind::SingleSelect {
                    options: vec![
                        FormOption {
                            value: "staging".into(),
                            label: "Staging".into(),
                            description: Some("Pre-prod cluster".into()),
                        },
                        FormOption {
                            value: "prod".into(),
                            label: "Production".into(),
                            description: None,
                        },
                    ],
                    default: None,
                },
            },
            FormField {
                name: "checks".into(),
                title: "Checks".into(),
                description: None,
                required: false,
                kind: FormFieldKind::MultiSelect {
                    options: vec![
                        FormOption {
                            value: "lint".into(),
                            label: "Lint".into(),
                            description: None,
                        },
                        FormOption {
                            value: "e2e".into(),
                            label: "E2E".into(),
                            description: None,
                        },
                    ],
                    default: Vec::new(),
                    min_items: None,
                    max_items: None,
                },
            },
            FormField {
                name: "dry_run".into(),
                title: "Dry Run".into(),
                description: None,
                required: false,
                kind: FormFieldKind::Boolean {
                    default: Some(false),
                },
            },
            FormField {
                name: "replicas".into(),
                title: "Replicas".into(),
                description: None,
                required: true,
                kind: FormFieldKind::Number {
                    integer: true,
                    default: None,
                    minimum: Some(1.0),
                    maximum: Some(10.0),
                },
            },
        ],
        source_session_id: None,
        source_session_title: None,
    }));

    wait(visual, "form fields rendered", |visual| {
        visual
            .debug_bounds("agent-interaction-field:0:option:1")
            .is_some()
            && visual
                .debug_bounds("agent-interaction-field:3:input")
                .is_some()
            && visual.debug_bounds("agent-interaction-submit").is_some()
    })?;

    // Clicking single-select option selects it without submitting.
    let opt1 = visual
        .debug_bounds("agent-interaction-field:0:option:1")
        .unwrap();
    visual.simulate_click(opt1.center(), Modifiers::none());
    frame(visual);
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert!(ws.agent_panel.pending_interaction.is_some());
        assert_eq!(
            ws.agent_panel
                .interaction_form
                .as_ref()
                .and_then(|f| f.single_select.get("target"))
                .map(String::as_str),
            Some("prod")
        );
    });
    assert!(driver.take_commands().is_empty());

    // Submit while required Replicas is empty -> validation error, bar stays open.
    let submit_btn = visual.debug_bounds("agent-interaction-submit").unwrap();
    visual.simulate_click(submit_btn.center(), Modifiers::none());
    wait(visual, "required validation error shown", |visual| {
        visual
            .debug_bounds("agent-interaction-validation-error")
            .is_some()
    })?;
    visual.update(|_, cx| {
        assert!(workspace.read(cx).agent_panel.pending_interaction.is_some());
    });
    assert!(driver.take_commands().is_empty());

    // Toggle MultiSelect options and Boolean checkbox.
    let m0 = visual
        .debug_bounds("agent-interaction-field:1:option:0")
        .unwrap();
    visual.simulate_click(m0.center(), Modifiers::none());
    let m1 = visual
        .debug_bounds("agent-interaction-field:1:option:1")
        .unwrap();
    visual.simulate_click(m1.center(), Modifiers::none());
    let toggle = visual
        .debug_bounds("agent-interaction-field:2:toggle")
        .unwrap();
    visual.simulate_click(toggle.center(), Modifiers::none());
    frame(visual);

    // Entering an out-of-range integer still triggers validation error on submit.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let input = this
                .agent_panel
                .interaction_form
                .as_ref()
                .unwrap()
                .text_inputs
                .get("replicas")
                .unwrap()
                .clone();
            input.update(cx, |state, cx| {
                state.set_value("0", window, cx);
            });
        });
    });
    frame(visual);
    let submit_btn = visual.debug_bounds("agent-interaction-submit").unwrap();
    visual.simulate_click(submit_btn.center(), Modifiers::none());
    wait(visual, "min value validation error shown", |visual| {
        visual
            .debug_bounds("agent-interaction-validation-error")
            .is_some()
    })?;
    assert!(driver.take_commands().is_empty());

    // Fixing input value via user typing emits InputEvent::Change, clears validation error, and allows Submit.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let input = this
                .agent_panel
                .interaction_form
                .as_ref()
                .unwrap()
                .text_inputs
                .get("replicas")
                .unwrap()
                .clone();
            input.update(cx, |state, cx| {
                state.focus(window, cx);
                state.select_all(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("backspace");
    visual.simulate_input("4");
    frame(visual);
    visual.update(|_, cx| {
        assert_eq!(
            workspace
                .read(cx)
                .agent_panel
                .interaction_form
                .as_ref()
                .and_then(|f| f.validation_error.as_ref()),
            None
        );
    });

    let submit_btn = visual.debug_bounds("agent-interaction-submit").unwrap();
    visual.simulate_click(submit_btn.center(), Modifiers::none());
    wait(visual, "form cleared after submit", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.pending_interaction.is_none())
    })?;

    let cmds = driver.take_commands();
    let accepted = cmds
        .iter()
        .find_map(|c| match c {
            AgentCommand::RespondInteraction(InteractionResponse::FormAccept { id, content }) => {
                Some((id.clone(), content.clone()))
            }
            _ => None,
        })
        .expect("FormAccept command emitted");
    assert_eq!(accepted.0, "agy-form-1");
    assert_eq!(accepted.1.get("target"), Some(&serde_json::json!("prod")));
    assert_eq!(
        accepted.1.get("checks"),
        Some(&serde_json::json!(["lint", "e2e"]))
    );
    assert_eq!(accepted.1.get("dry_run"), Some(&serde_json::json!(true)));
    assert_eq!(accepted.1.get("replicas"), Some(&serde_json::json!(4)));

    Ok(())
}

#[test]
fn agent_panel_form_long_field_titles_wrap_without_horizontal_overflow() -> Result<()> {
    use crate::agent::{
        AgentEndpoint, AgentProfile, ProjectAgentHub,
        protocol::{
            AgentCapabilities, AgentSessionSnapshot, FormField, FormFieldKind, FormOption,
            InteractionRequest,
        },
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(&root, "[lsp]\nenabled = false\n", None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile = AgentProfile::preset_antigravity();
    let driver = MockBatch2Driver::new(AgentCapabilities::default());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile.clone(),
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.attach_agent_handle(h, window, cx);
        });
    });
    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("agy-wrap-1".into()),
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    wait(visual, "antigravity session ready", |visual| {
        visual.update(|_, cx| {
            matches!(
                workspace.read(cx).agent_panel.run_state,
                AgentRunState::Idle
            )
        })
    })?;

    driver.emit(AgentEvent::InteractionRequested(InteractionRequest::Form {
        id: "agy-wrap-form".into(),
        title: Some("The agent has 3 questions.".into()),
        message: "Choose how to proceed".into(),
        description: None,
        fields: vec![
            FormField {
                name: "short".into(),
                title: "Short".into(),
                description: None,
                required: false,
                kind: FormFieldKind::SingleSelect {
                    options: vec![FormOption {
                        value: "a".into(),
                        label: "Option A".into(),
                        description: None,
                    }],
                    default: None,
                },
            },
            FormField {
                name: "long_required".into(),
                title: "The current workspace has 397 tracked modified files (src/crates/lib/tests/examples/packages/tools/benchmarks + docs cleanup + formal + README.md) and 18 untracked files — how would you like to commit them?".into(),
                description: None,
                required: true,
                kind: FormFieldKind::SingleSelect {
                    options: vec![FormOption {
                        value: "code".into(),
                        label: "Commit tracked code changes only".into(),
                        description: None,
                    }],
                    default: None,
                },
            },
            FormField {
                name: "long_optional".into(),
                title: "Before running the full release verification suite across src/workspace/agent_panel and docs/headless-validation.md, would you like to include the optional snapshot and performance benchmarks too?".into(),
                description: None,
                required: false,
                kind: FormFieldKind::SingleSelect {
                    options: vec![FormOption {
                        value: "skip".into(),
                        label: "Skip optional benchmarks".into(),
                        description: None,
                    }],
                    default: None,
                },
            },
        ],
        source_session_id: None,
        source_session_title: None,
    }));

    wait(visual, "form field titles rendered", |visual| {
        visual
            .debug_bounds("agent-interaction-field:0:title")
            .is_some()
            && visual
                .debug_bounds("agent-interaction-field:1:title")
                .is_some()
            && visual
                .debug_bounds("agent-interaction-field:2:title")
                .is_some()
    })?;

    let panel_bounds = visual.debug_bounds("agent-panel").unwrap();
    let bar_bounds = visual.debug_bounds("agent-interaction-bar").unwrap();
    let short_bounds = visual
        .debug_bounds("agent-interaction-field:0:title")
        .unwrap();
    let req_bounds = visual
        .debug_bounds("agent-interaction-field:1:title")
        .unwrap();
    let opt_bounds = visual
        .debug_bounds("agent-interaction-field:2:title")
        .unwrap();

    assert!(
        bar_bounds.left() >= panel_bounds.left() - px(1.)
            && bar_bounds.right() <= panel_bounds.right() + px(1.),
        "form bar overflowed agent panel horizontally: bar={bar_bounds:?}, panel={panel_bounds:?}"
    );
    assert!(
        req_bounds.right() <= bar_bounds.right() + px(1.),
        "required long field title overflowed bar horizontally: title={req_bounds:?}, bar={bar_bounds:?}"
    );
    assert!(
        req_bounds.size.height > short_bounds.size.height * 1.5,
        "required long field title did not wrap: req={req_bounds:?}, short={short_bounds:?}"
    );
    assert!(
        opt_bounds.right() <= bar_bounds.right() + px(1.),
        "optional long field title overflowed bar horizontally: title={opt_bounds:?}, bar={bar_bounds:?}"
    );
    assert!(
        opt_bounds.size.height > short_bounds.size.height * 1.5,
        "optional long field title did not wrap: opt={opt_bounds:?}, short={short_bounds:?}"
    );

    Ok(())
}

#[test]
fn agent_panel_form_codex_style_wire_order_decline_and_cancel() -> Result<()> {
    use crate::agent::protocol::InteractionRequest;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let log_path = fixture.path().join("codex-acp-form.jsonl");
    let script_path = fixture.path().join("mock-codex-acp.py");
    let script = r#"#!/usr/bin/env python3
import json, os, sys

log_path = os.environ["MOCK_CODEX_LOG"]

def log(obj):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(obj) + "\n")

def emit_raw(raw_line):
    sys.stdout.write(raw_line + "\n")
    sys.stdout.flush()

def emit(obj):
    emit_raw(json.dumps(obj))

pending_prompt_id = None

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    log(msg)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}

    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {"protocolVersion": 1, "agentCapabilities": {}, "authMethods": []},
        })
    elif method == "session/new":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "codex-sess-1"}})
    elif method == "session/prompt":
        pending_prompt_id = req_id
        blocks = params.get("prompt", [])
        text = " ".join(b.get("text", "") for b in blocks if b.get("type") == "text")
        if "ask-codex-form" in text:
            emit_raw(
                '{"jsonrpc":"2.0","id":"codex-q-1","method":"elicitation/create","params":{'
                '"sessionId":"codex-sess-1",'
                '"mode":"form",'
                '"message":"Answer questions to continue",'
                '"requestedSchema":{'
                '"type":"object",'
                '"title":"Clarification",'
                '"required":["q1","q2"],'
                '"properties":{'
                '"q1":{"type":"string","title":"Cache backend","oneOf":[{"const":"redis","title":"Redis"},{"const":"none","title":"None of the above"}]},'
                '"q1_note":{"type":"string","title":"Note for Cache backend"},'
                '"q2":{"type":"string","title":"Scope","oneOf":[{"const":"workspace","title":"Workspace"},{"const":"global","title":"Global"}]}'
                '}}}}'
            )
        elif "ask-decline" in text:
            emit({
                "jsonrpc": "2.0",
                "id": "codex-q-decline",
                "method": "elicitation/create",
                "params": {
                    "sessionId": "codex-sess-1",
                    "mode": "form",
                    "message": "Decline test",
                    "requestedSchema": {
                        "type": "object",
                        "properties": {"a": {"type": "string", "title": "A"}}
                    }
                }
            })
        elif "ask-cancel" in text:
            emit({
                "jsonrpc": "2.0",
                "id": "codex-q-cancel",
                "method": "elicitation/create",
                "params": {
                    "sessionId": "codex-sess-1",
                    "mode": "form",
                    "message": "Cancel test",
                    "requestedSchema": {
                        "type": "object",
                        "properties": {"a": {"type": "string", "title": "A"}}
                    }
                }
            })
    elif method is None and req_id in ("codex-q-1", "codex-q-decline", "codex-q-cancel"):
        if pending_prompt_id is not None:
            emit({"jsonrpc": "2.0", "id": pending_prompt_id, "result": {"stopReason": "end_turn"}})
            pending_prompt_id = None
"#;
    fs::write(&script_path, script)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&script_path)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script_path, perms)?;
    }

    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"codex\"\n[agent.profiles.codex]\nlabel = \"Codex\"\nprotocol = \"acp\"\ncommand = {:?}\n[agent.profiles.codex.env]\nMOCK_CODEX_LOG = {:?}\n",
        script_path.to_string_lossy(),
        log_path.to_string_lossy(),
    );
    let (app, workspace, handle) = setup_workspace(&root, &config_toml, None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    visual.update(|window, cx| window.dispatch_action(Box::new(ToggleAgentPanel), cx));
    wait(visual, "codex ACP ready", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.active_handle.is_some()
                && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                && ws.agent_panel.snapshot.session_id.as_deref() == Some("codex-sess-1")
        })
    })?;

    // 1. Codex multi-question form preserving exact wire order q1, q1_note, q2.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("ask-codex-form", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");

    wait(visual, "codex form fields rendered", |visual| {
        visual
            .debug_bounds("agent-interaction-field:0:option:0")
            .is_some()
            && visual
                .debug_bounds("agent-interaction-field:1:input")
                .is_some()
            && visual
                .debug_bounds("agent-interaction-field:2:option:1")
                .is_some()
    })?;

    visual.update(|_, cx| {
        let Some(InteractionRequest::Form { fields, .. }) =
            workspace.read(cx).agent_panel.pending_interaction.as_ref()
        else {
            panic!("expected InteractionRequest::Form");
        };
        let names: Vec<&str> = fields.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["q1", "q1_note", "q2"]);
    });

    let q1_opt0 = visual
        .debug_bounds("agent-interaction-field:0:option:0")
        .unwrap();
    visual.simulate_click(q1_opt0.center(), Modifiers::none());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let input = this
                .agent_panel
                .interaction_form
                .as_ref()
                .unwrap()
                .text_inputs
                .get("q1_note")
                .unwrap()
                .clone();
            input.update(cx, |state, cx| {
                state.set_value("use redis cluster", window, cx);
            });
        });
    });
    let q2_opt1 = visual
        .debug_bounds("agent-interaction-field:2:option:1")
        .unwrap();
    visual.simulate_click(q2_opt1.center(), Modifiers::none());
    frame(visual);

    let submit_btn = visual.debug_bounds("agent-interaction-submit").unwrap();
    visual.simulate_click(submit_btn.center(), Modifiers::none());
    wait(visual, "codex form accepted and settled", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.pending_interaction.is_none() && !ws.agent_panel.is_streaming_or_active()
        })
    })?;

    // 2. Decline button sends action: "decline".
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("ask-decline", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");
    wait(visual, "decline form rendered", |visual| {
        visual.debug_bounds("agent-interaction-decline").is_some()
    })?;
    let decline_btn = visual.debug_bounds("agent-interaction-decline").unwrap();
    visual.simulate_click(decline_btn.center(), Modifiers::none());
    wait(visual, "decline form settled", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.pending_interaction.is_none() && !ws.agent_panel.is_streaming_or_active()
        })
    })?;

    // 3. Escape sends action: "cancel".
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.composer_input.update(cx, |input, cx| {
                input.set_value("ask-cancel", window, cx);
                input.focus(window, cx);
            });
        });
    });
    frame(visual);
    visual.simulate_keystrokes("enter");
    wait(visual, "cancel form rendered", |visual| {
        visual.debug_bounds("agent-interaction-bar").is_some()
            && visual
                .debug_bounds("agent-interaction-field:0:input")
                .is_some()
    })?;
    visual.simulate_keystrokes("escape");
    wait(visual, "cancel form settled", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.pending_interaction.is_none() && !ws.agent_panel.is_streaming_or_active()
        })
    })?;

    let logged: Vec<serde_json::Value> = fs::read_to_string(&log_path)?
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .collect();
    let r1 = logged
        .iter()
        .find(|v| v.get("id") == Some(&serde_json::json!("codex-q-1")))
        .expect("codex-q-1 response");
    assert_eq!(r1["result"]["action"], serde_json::json!("accept"));
    assert_eq!(
        r1["result"]["content"],
        serde_json::json!({
            "q1": "redis",
            "q1_note": "use redis cluster",
            "q2": "global",
        })
    );

    let r_dec = logged
        .iter()
        .find(|v| v.get("id") == Some(&serde_json::json!("codex-q-decline")))
        .expect("codex-q-decline response");
    assert_eq!(r_dec["result"], serde_json::json!({ "action": "decline" }));

    let r_can = logged
        .iter()
        .find(|v| v.get("id") == Some(&serde_json::json!("codex-q-cancel")))
        .expect("codex-q-cancel response");
    assert_eq!(r_can["result"], serde_json::json!({ "action": "cancel" }));

    Ok(())
}

#[test]
fn agent_panel_pi_select_vertical_click_and_keyboard_nav() -> Result<()> {
    use crate::agent::{
        AgentEndpoint, AgentProfile, ProjectAgentHub,
        protocol::{
            AgentCapabilities, AgentSessionSnapshot, InteractionRequest, InteractionResponse,
        },
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(&root, "[lsp]\nenabled = false\n", None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile = AgentProfile::builtin_pi();
    let driver = MockBatch2Driver::new(AgentCapabilities {
        supports_extension_ui: true,
        ..Default::default()
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile.clone(),
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.attach_agent_handle(h, window, cx);
        });
    });
    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("pi-sel-1".into()),
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    wait(visual, "pi session ready", |visual| {
        visual.update(|_, cx| {
            matches!(
                workspace.read(cx).agent_panel.run_state,
                AgentRunState::Idle
            )
        })
    })?;
    let _ = driver.take_commands();

    // 1. Click option 1, navigate with arrows, then click Submit.
    driver.emit(AgentEvent::InteractionRequested(
        InteractionRequest::Select {
            id: "sel-1".into(),
            title: "Choose mode".into(),
            options: vec!["Alpha".into(), "Beta".into(), "Gamma".into()],
            timeout_ms: None,
        },
    ));
    wait(visual, "vertical select options rendered", |visual| {
        visual.debug_bounds("agent-interaction-option:0").is_some()
            && visual.debug_bounds("agent-interaction-option:2").is_some()
            && visual.debug_bounds("agent-interaction-submit").is_some()
    })?;

    // Verify vertical stacking (option 1 is below option 0).
    let b0 = visual.debug_bounds("agent-interaction-option:0").unwrap();
    let b1 = visual.debug_bounds("agent-interaction-option:1").unwrap();
    assert!(b1.origin.y > b0.origin.y);

    visual.simulate_click(b1.center(), Modifiers::none());
    frame(visual);
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert!(ws.agent_panel.pending_interaction.is_some());
        assert_eq!(ws.agent_panel.interaction_selected, 1);
    });
    assert!(driver.take_commands().is_empty());

    // Focus interaction bar and test arrow navigation + Submit click.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.focus_agent_interaction(window, cx);
        });
    });
    frame(visual);
    visual.simulate_keystrokes("down");
    frame(visual);
    visual.update(|_, cx| {
        assert_eq!(workspace.read(cx).agent_panel.interaction_selected, 2);
    });
    visual.simulate_keystrokes("up");
    frame(visual);
    visual.update(|_, cx| {
        assert_eq!(workspace.read(cx).agent_panel.interaction_selected, 1);
    });

    let submit_btn = visual.debug_bounds("agent-interaction-submit").unwrap();
    visual.simulate_click(submit_btn.center(), Modifiers::none());
    wait(visual, "select submitted via button", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.pending_interaction.is_none())
    })?;
    let cmds = driver.take_commands();
    assert!(cmds.iter().any(|c| matches!(
        c,
        AgentCommand::RespondInteraction(InteractionResponse::Value { id, value })
            if id == "sel-1" && value == "Beta"
    )));

    // 2. Keyboard Enter submits currently selected option.
    driver.emit(AgentEvent::InteractionRequested(
        InteractionRequest::Select {
            id: "sel-2".into(),
            title: "Second select".into(),
            options: vec!["First".into(), "Second".into()],
            timeout_ms: None,
        },
    ));
    wait(visual, "second select rendered", |visual| {
        visual.debug_bounds("agent-interaction-option:1").is_some()
    })?;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.focus_agent_interaction(window, cx);
        });
    });
    frame(visual);
    visual.simulate_keystrokes("down enter");
    wait(visual, "second select submitted via enter", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.pending_interaction.is_none())
    })?;
    let cmds2 = driver.take_commands();
    assert!(cmds2.iter().any(|c| matches!(
        c,
        AgentCommand::RespondInteraction(InteractionResponse::Value { id, value })
            if id == "sel-2" && value == "Second"
    )));

    Ok(())
}

#[test]
fn agent_panel_form_draft_persists_across_session_switch_and_subagent_cancel() -> Result<()> {
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentSessionSummary, ProjectAgentHub,
        protocol::{
            AgentCapabilities, AgentSessionSnapshot, FormField, FormFieldKind, FormOption,
            InteractionRequest, SubagentCapabilities, SubagentInfo, SubagentState,
        },
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"codex\"\n[agent.profiles.codex]\nlabel = \"Codex\"\nprotocol = \"acp\"\ncommand = \"codex-acp\"\n",
        None,
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile = AgentProfile::preset_codex();
    let driver_a = MockBatch2Driver::new(AgentCapabilities {
        supports_session_switching: true,
        ..Default::default()
    });
    let driver_b = MockBatch2Driver::new(AgentCapabilities {
        supports_session_switching: true,
        ..Default::default()
    });

    let sess_a_path = PathBuf::from("codex-sess-a");
    let sess_b_path = PathBuf::from("codex-sess-b");
    let mut handle_a_id = 0u64;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h_a = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile.clone(),
                AgentEndpoint::Local,
                driver_a.clone(),
            );
            handle_a_id = h_a.id;
            this.attach_agent_handle(h_a, window, cx);
            this.agent_panel.active_session_key = Some(sess_a_path.clone());
        });
    });
    driver_a.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("codex-sess-a".into()),
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    wait(visual, "session A ready", |visual| {
        visual.update(|_, cx| {
            matches!(
                workspace.read(cx).agent_panel.run_state,
                AgentRunState::Idle
            )
        })
    })?;

    // Emit subagent metadata + subagent-sourced Form interaction.
    driver_a.emit(AgentEvent::SubagentUpdated(SubagentInfo {
        session_id: "sub-1".into(),
        parent_session_id: "codex-sess-a".into(),
        title: Some("Researcher".into()),
        description: None,
        cwd: None,
        state: SubagentState::RequiresAction,
        capabilities: SubagentCapabilities {
            can_cancel: true,
            can_prompt: false,
        },
        model: None,
        thinking_level: None,
    }));
    driver_a.emit(AgentEvent::InteractionRequested(InteractionRequest::Form {
        id: "sub-form-1".into(),
        title: Some("Subagent Question".into()),
        message: "Confirm approach".into(),
        description: None,
        fields: vec![
            FormField {
                name: "choice".into(),
                title: "Choice".into(),
                description: None,
                required: true,
                kind: FormFieldKind::SingleSelect {
                    options: vec![
                        FormOption {
                            value: "opt_a".into(),
                            label: "Option A".into(),
                            description: None,
                        },
                        FormOption {
                            value: "opt_b".into(),
                            label: "Option B".into(),
                            description: None,
                        },
                    ],
                    default: None,
                },
            },
            FormField {
                name: "confirm_flag".into(),
                title: "Confirm Flag".into(),
                description: None,
                required: false,
                kind: FormFieldKind::Boolean {
                    default: Some(false),
                },
            },
            FormField {
                name: "notes".into(),
                title: "Notes".into(),
                description: None,
                required: false,
                kind: FormFieldKind::Text {
                    default: None,
                    min_length: None,
                    max_length: None,
                    format: None,
                    secret: false,
                },
            },
        ],
        source_session_id: Some("sub-1".into()),
        source_session_title: Some("Researcher".into()),
    }));

    wait(visual, "subagent form rendered with badge", |visual| {
        visual
            .debug_bounds("agent-permission-view-subagent:sub-1")
            .is_some()
            && visual
                .debug_bounds("agent-interaction-field:0:option:1")
                .is_some()
            && visual
                .debug_bounds("agent-interaction-field:1:toggle")
                .is_some()
            && visual
                .debug_bounds("agent-interaction-field:2:input")
                .is_some()
    })?;

    // Partially fill the form on session A.
    let opt_b = visual
        .debug_bounds("agent-interaction-field:0:option:1")
        .unwrap();
    visual.simulate_click(opt_b.center(), Modifiers::none());
    let bool_toggle = visual
        .debug_bounds("agent-interaction-field:1:toggle")
        .unwrap();
    visual.simulate_click(bool_toggle.center(), Modifiers::none());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let input = this
                .agent_panel
                .interaction_form
                .as_ref()
                .unwrap()
                .text_inputs
                .get("notes")
                .unwrap()
                .clone();
            input.update(cx, |state, cx| {
                state.set_value("partial draft", window, cx);
            });
        });
    });
    frame(visual);

    // Stash session A and attach session B.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.sessions = vec![
                AgentSessionSummary {
                    id: "codex-sess-a".into(),
                    path: sess_a_path.clone(),
                    cwd: root.clone(),
                    title: "A".into(),
                    updated_at_ms: 0,
                    message_count: 1,
                    worktree_name: None,
                    is_main_worktree: true,
                },
                AgentSessionSummary {
                    id: "codex-sess-b".into(),
                    path: sess_b_path.clone(),
                    cwd: root.clone(),
                    title: "B".into(),
                    updated_at_ms: 0,
                    message_count: 1,
                    worktree_name: None,
                    is_main_worktree: true,
                },
            ];
            this.stash_active_session(cx);
            let h_b = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile.clone(),
                AgentEndpoint::Local,
                driver_b.clone(),
            );
            this.attach_agent_handle(h_b, window, cx);
            this.agent_panel.active_session_key = Some(sess_b_path.clone());
        });
    });
    driver_b.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("codex-sess-b".into()),
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    wait(visual, "session B active and A stashed", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.pending_interaction.is_none()
                && ws.agent_panel.interaction_form.is_none()
                && ws
                    .agent_panel
                    .background_sessions
                    .contains_key(&handle_a_id)
        })
    })?;

    // Switch back to session A and verify partially filled form values are preserved!
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.switch_agent_session(sess_a_path.clone(), window, cx);
        });
    });
    wait(visual, "session A form restored with draft", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            let Some(form) = ws.agent_panel.interaction_form.as_ref() else {
                return false;
            };
            form.single_select.get("choice").map(String::as_str) == Some("opt_b")
                && form.booleans.get("confirm_flag").copied() == Some(true)
                && form
                    .text_inputs
                    .get("notes")
                    .is_some_and(|i| i.read(cx).value().as_str() == "partial draft")
        })
    })?;

    // Cancelling the source subagent clears the pending form interaction & form state.
    let _ = driver_a.take_commands();
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.cancel_subagent("sub-1".into(), cx);
        });
    });
    wait(
        visual,
        "subagent form cleared on cancel_subagent",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.pending_interaction.is_none()
                    && ws.agent_panel.interaction_form.is_none()
            })
        },
    )?;
    let cmds_a = driver_a.take_commands();
    assert!(cmds_a.iter().any(|c| matches!(
        c,
        AgentCommand::CancelSubagent { session_id } if session_id == "sub-1"
    )));

    Ok(())
}

#[cfg(unix)]
#[test]
fn agent_panel_remote_ssh_loads_remote_agent_config() -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = tempfile::tempdir()?;
    let raw_remote_repo = fixture.path().join("remote-repo");
    let raw_local_repo = fixture.path().join("local-repo");
    fs::create_dir_all(&raw_remote_repo)?;
    fs::create_dir_all(&raw_local_repo)?;
    fs::write(raw_remote_repo.join("README.md"), "# Remote\n")?;
    fs::write(raw_local_repo.join("README.md"), "# Local\n")?;
    init_git_repo(&raw_remote_repo)?;
    init_git_repo(&raw_local_repo)?;
    let remote_repo = raw_remote_repo.canonicalize()?;
    let local_repo = raw_local_repo.canonicalize()?;

    let stroll_remote = find_stroll_remote_binary()?;

    let remote_log = fixture.path().join("remote-pi.jsonl");
    let remote_mock_pi = write_mock_pi_script(fixture.path(), &remote_log, &remote_repo)?;
    let remote_bin = fixture.path().join("remote-bin");
    fs::create_dir_all(&remote_bin)?;
    let remote_agent_exe = remote_bin.join("remote-pi-agent");
    fs::copy(&remote_mock_pi, &remote_agent_exe)?;
    fs::set_permissions(&remote_agent_exe, fs::Permissions::from_mode(0o755))?;

    let login_shell = fixture.path().join("remote-login-sh");
    fs::write(
        &login_shell,
        format!(
            "#!/bin/sh\nexport PATH=\"{}:$PATH\"\nprintf '\\0stroll-env\\0'\nexec /usr/bin/env -0\n",
            remote_bin.display()
        ),
    )?;
    fs::set_permissions(&login_shell, fs::Permissions::from_mode(0o755))?;

    let remote_config_path = fixture.path().join("remote-config.toml");
    fs::write(
        &remote_config_path,
        r#"version = 1

[agent]
default = "remote_agent"
font_size = 24

[agent.profiles.remote_agent]
label = "Remote Agent"
protocol = "pi_rpc"
command = "remote-pi-agent"
args = ["--mode", "rpc"]
"#,
    )?;

    let wrapper = fixture.path().join("stroll-remote-wrap");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nexport SHELL=\"{}\"\nexport STROLL_CONFIG=\"{}\"\nexec \"{}\" \"$@\"\n",
            login_shell.display(),
            remote_config_path.display(),
            stroll_remote.display()
        ),
    )?;
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755))?;

    let target = crate::remote::SshTarget {
        host: "fixture".into(),
        port: None,
        path: remote_repo.clone(),
    };
    let ssh = crate::remote::SshSession::connect_test_helper_program(target.clone(), &wrapper)?;

    let local_log = fixture.path().join("local-pi.jsonl");
    let local_mock_pi = write_mock_pi_script(fixture.path(), &local_log, &local_repo)?;
    let local_config_path = fixture.path().join("local-config.toml");
    fs::write(
        &local_config_path,
        format!(
            "[lsp]\nenabled = false\n[agent]\ndefault = \"local_only\"\nfont_size = 15\n[agent.profiles.local_only]\nlabel = \"Local Only\"\nprotocol = \"pi_rpc\"\ncommand = {:?}\nargs = [\"--mode\", \"rpc\"]\n",
            local_mock_pi.to_string_lossy()
        ),
    )?;
    let config = ConfigFile::load(Some(local_config_path));
    let store = Arc::new(Store::new(fixture.path().join("state"))?);

    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(cfg!(target_os = "linux")),
    );
    app.update(|cx| {
        gpui_component::init(cx);
        crate::workspace::clipboard_images::init(cx);
    });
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
                    root: target.locator(&remote_repo),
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
    wait(
        visual,
        "remote agent started from remote config",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.active_handle.is_some()
                    && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
            })
        },
    )?;

    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        let settings = ws.effective_agent_settings();
        let profile_ids: Vec<String> = settings
            .effective_profiles()
            .into_iter()
            .map(|p| p.id)
            .collect();
        assert!(profile_ids.contains(&"pi".to_owned()), "{profile_ids:?}");
        assert!(
            profile_ids.contains(&"remote_agent".to_owned()),
            "{profile_ids:?}"
        );
        assert!(
            !profile_ids.contains(&"local_only".to_owned()),
            "{profile_ids:?}"
        );
        assert_eq!(settings.font_size, 15.0);
        assert_eq!(ws.active_agent_profile().id, "remote_agent");
        assert_eq!(
            ws.agent_panel
                .active_handle
                .as_ref()
                .unwrap()
                .profile
                .command,
            "remote-pi-agent"
        );
    });

    // When remote omits agent.default, fall back to local agent.default if present in remote profiles.
    fs::write(
        &remote_config_path,
        r#"version = 1

[agent.profiles.local_only]
label = "Remote Shared"
protocol = "pi_rpc"
command = "remote-pi-agent"
args = ["--mode", "rpc"]
"#,
    )?;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.refresh_agent_probes(window, cx);
        });
    });
    wait(
        visual,
        "remote config refreshed without default",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                !ws.agent_panel.probing
                    && ws
                        .effective_agent_settings()
                        .effective_profiles()
                        .iter()
                        .any(|p| p.id == "local_only")
            })
        },
    )?;
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        let settings = ws.effective_agent_settings();
        assert_eq!(settings.default, "local_only");
        assert_eq!(ws.active_agent_profile().id, "local_only");
    });

    // Switching back to a local repository restores local profiles.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_repository(
                Location {
                    root: local_repo.clone(),
                    file: None,
                },
                window,
                cx,
            );
        });
    });
    wait(visual, "switched back to local repository", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .repository
                .as_ref()
                .is_some_and(|r| r.ssh.is_none())
        })
    })?;
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        let profile_ids: Vec<String> = ws
            .effective_agent_settings()
            .effective_profiles()
            .into_iter()
            .map(|p| p.id)
            .collect();
        assert!(
            profile_ids.contains(&"local_only".to_owned()),
            "{profile_ids:?}"
        );
        assert!(
            !profile_ids.contains(&"remote_agent".to_owned()),
            "{profile_ids:?}"
        );
    });

    Ok(())
}

#[test]
fn agent_panel_dynamic_config_options_orchestrator_prefs_and_rollback() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let acp_log = fixture.path().join("mock_agy_dyn.jsonl");
    let script_path = fixture.path().join("mock_agy_dyn.py");
    fs::write(
        &script_path,
        r#"#!/usr/bin/env python3
import json
import os
import sys

log_path = os.environ["MOCK_AGY_DYN_LOG"]

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def log(obj):
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(obj) + "\n")

MODELS = [
    {"value": "gemini-4-neon", "name": "Gemini Neon"},
    {"value": "gemini-4-carbon", "name": "Gemini Carbon"},
    {"value": "gemini-pro-orchestrator-neon", "name": "Orchestrator (Neon)"},
    {"value": "claude-opus-5-5", "name": "Claude Opus 5.5"},
]
THOUGHTS = {
    "gemini-4-neon": (["low", "medium", "high", "xhigh"], "high"),
    "gemini-4-carbon": (["low", "medium", "high"], "high"),
    "gemini-pro-orchestrator-neon": ([], None),
    "claude-opus-5-5": (["low", "medium", "high"], "medium"),
}

cur_model = "gemini-4-neon"
cur_thought = "high"
reject_next_thought = False
session_seq = 0

def opts():
    out = [{"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": cur_model, "options": MODELS}]
    levels, _ = THOUGHTS[cur_model]
    if levels:
        out.append({
            "id": "thought_level",
            "name": "Thinking Level",
            "category": "thought_level",
            "type": "select",
            "currentValue": cur_thought,
            "options": [{"value": v, "name": v.title()} for v in levels],
        })
    return out

for raw in sys.stdin.buffer:
    line = raw.decode("utf-8").rstrip("\r\n")
    if not line:
        continue
    msg = json.loads(line)
    log(msg)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentInfo": {"name": "Antigravity ACP Server", "version": "1.6.1"},
                "agentCapabilities": {"loadSession": True, "sessionCapabilities": {"list": {}, "load": {}}},
                "authMethods": [],
            },
        })
    elif method == "session/new":
        session_seq += 1
        cur_model = "gemini-4-neon"
        cur_thought = "high"
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {"sessionId": f"s-{session_seq}", "configOptions": opts()},
        })
    elif method == "session/list":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessions": []}})
    elif method == "session/set_config_option":
        cid = params.get("configId")
        val = params.get("value")
        if cid == "model":
            cur_model = val
            _, cur_thought = THOUGHTS[val]
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"configOptions": opts()}})
        elif cid == "thought_level":
            levels, _ = THOUGHTS[cur_model]
            if val not in levels or reject_next_thought or os.environ.get("REJECT_THOUGHT_FILE") and os.path.exists(os.environ["REJECT_THOUGHT_FILE"]):
                emit({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {"code": -32602, "message": f'Thinking level "{val}" is not offered for model "{cur_model}"'},
                })
            else:
                cur_thought = val
                emit({"jsonrpc": "2.0", "id": req_id, "result": {"configOptions": opts()}})
"#,
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = fs::metadata(&script_path)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script_path, perms)?;
    }

    let reject_flag = fixture.path().join("reject_thought");
    let config_toml = format!(
        "[lsp]\nenabled = false\n[agent]\ndefault = \"agy\"\n[agent.profiles.agy]\nlabel = \"Antigravity\"\nprotocol = \"acp\"\ncommand = {:?}\n[agent.profiles.agy.env]\nMOCK_AGY_DYN_LOG = {:?}\nREJECT_THOUGHT_FILE = {:?}\n",
        script_path.to_string_lossy(),
        acp_log.to_string_lossy(),
        reject_flag.to_string_lossy(),
    );
    let config_path = fixture.path().join("config.toml");
    fs::write(&config_path, &config_toml)?;
    let state_dir = fixture.path().join("state");

    let open_workspace = || -> Result<(TestAppContext, Entity<Workspace>, AnyWindowHandle)> {
        let config = ConfigFile::load(Some(config_path.clone()));
        let store = Arc::new(Store::new(state_dir.clone())?);
        let mut app = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            crate::test_support::text_system(cfg!(target_os = "linux")),
        );
        app.update(|cx| {
            gpui_component::init(cx);
            crate::workspace::clipboard_images::init(cx);
        });
        let mut workspace = None;
        let (_, mut visual) = app.add_window_view(|window, cx| {
            let view = cx
                .new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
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
                        root: root.clone(),
                        file: None,
                    },
                    window,
                    cx,
                );
            });
        });
        frame(&mut visual);
        Ok((app, workspace, handle))
    };

    let (app, workspace, handle) = open_workspace()?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    // 1. Open agent panel on Neon -> thinking picker is visible.
    visual.update(|window, cx| window.dispatch_action(Box::new(ToggleAgentPanel), cx));
    wait(visual, "neon ready with thinking picker", |visual| {
        visual.debug_bounds("agent-model-picker").is_some()
            && visual.debug_bounds("agent-thinking-picker").is_some()
            && visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.snapshot.thinking_level.as_deref() == Some("high")
                    && ws.agent_panel.capabilities.supports_thinking_level
            })
    })?;

    // 2. Switch to Orchestrator -> thinking picker disappears and thinking_level clears.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.set_agent_model(
                String::new(),
                "gemini-pro-orchestrator-neon".into(),
                window,
                cx,
            );
        });
    });
    wait(visual, "orchestrator hides thinking picker", |visual| {
        visual.debug_bounds("agent-thinking-picker").is_none()
            && visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel
                    .snapshot
                    .model
                    .as_ref()
                    .map(|m| m.id.as_str())
                    == Some("gemini-pro-orchestrator-neon")
                    && ws.agent_panel.snapshot.thinking_level.is_none()
                    && !ws.agent_panel.capabilities.supports_thinking_level
                    && ws.agent_panel.last_error.is_none()
            })
    })?;

    // 3. Guarded set_agent_thinking_level on Orchestrator is a no-op (no error, no RPC).
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.set_agent_thinking_level("low".into(), window, cx);
        });
    });
    frame(visual);
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert!(ws.agent_panel.snapshot.thinking_level.is_none());
        assert!(ws.agent_panel.last_error.is_none());
    });

    // 4. Saved prefs (Orchestrator, low) restore cleanly on new session with no error.
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.save_agent_profile_preferences("agy", |prefs| {
                prefs.model_provider = Some(String::new());
                prefs.model_id = Some("gemini-pro-orchestrator-neon".into());
                prefs.thinking_level = Some("low".into());
            });
            let _ = cx;
        });
    });
    let new_btn = visual.debug_bounds("agent-new-session").unwrap();
    visual.simulate_click(new_btn.center(), Modifiers::none());
    wait(
        visual,
        "new session restores orchestrator without error",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.snapshot.session_id.as_deref() == Some("s-2")
                    && ws
                        .agent_panel
                        .snapshot
                        .model
                        .as_ref()
                        .map(|m| m.id.as_str())
                        == Some("gemini-pro-orchestrator-neon")
                    && ws.agent_panel.snapshot.thinking_level.is_none()
                    && ws.agent_panel.last_error.is_none()
            })
        },
    )?;

    // 5. Saved prefs (Claude Opus 5.5, high) on Neon-defaulting new session apply Claude AND then high.
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.save_agent_profile_preferences("agy", |prefs| {
                prefs.model_provider = Some(String::new());
                prefs.model_id = Some("claude-opus-5-5".into());
                prefs.thinking_level = Some("high".into());
            });
            let _ = cx;
        });
    });
    let new_btn = visual.debug_bounds("agent-new-session").unwrap();
    visual.simulate_click(new_btn.center(), Modifiers::none());
    wait(visual, "new session restores claude + high", |visual| {
        visual.debug_bounds("agent-thinking-picker").is_some()
            && visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.snapshot.session_id.as_deref() == Some("s-3")
                    && ws
                        .agent_panel
                        .snapshot
                        .model
                        .as_ref()
                        .map(|m| m.id.as_str())
                        == Some("claude-opus-5-5")
                    && ws.agent_panel.snapshot.thinking_level.as_deref() == Some("high")
                    && ws.agent_panel.last_error.is_none()
            })
    })?;

    // 6. Saved prefs (Carbon, xhigh) restore cleanly without error.
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.save_agent_profile_preferences("agy", |prefs| {
                prefs.model_provider = Some(String::new());
                prefs.model_id = Some("gemini-4-carbon".into());
                prefs.thinking_level = Some("xhigh".into());
            });
            let _ = cx;
        });
    });
    let new_btn = visual.debug_bounds("agent-new-session").unwrap();
    visual.simulate_click(new_btn.center(), Modifiers::none());
    wait(
        visual,
        "new session restores carbon without xhigh error",
        |visual| {
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.snapshot.session_id.as_deref() == Some("s-4")
                    && ws
                        .agent_panel
                        .snapshot
                        .model
                        .as_ref()
                        .map(|m| m.id.as_str())
                        == Some("gemini-4-carbon")
                    && ws.agent_panel.snapshot.thinking_level.as_deref() == Some("high")
                    && ws.agent_panel.last_error.is_none()
            })
        },
    )?;

    // 7. RPC error on set_agent_thinking_level rolls back BOTH snapshot.thinking_level AND SQLite prefs.
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.save_agent_profile_preferences("agy", |prefs| {
                prefs.thinking_level = Some("high".into());
            });
            let _ = cx;
        });
    });
    fs::write(&reject_flag, "1")?;
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.set_agent_thinking_level("low".into(), window, cx);
        });
    });
    wait(visual, "rejected thinking level rolled back", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.last_error.is_some()
                && ws.agent_panel.snapshot.thinking_level.as_deref() == Some("high")
                && ws
                    .store
                    .agent_profile_preferences("agy")
                    .ok()
                    .flatten()
                    .and_then(|p| p.thinking_level)
                    .as_deref()
                    == Some("high")
        })
    })?;

    // Ensure no invalid thought_level=xhigh RPC was ever sent to Carbon.
    let logged: Vec<serde_json::Value> = fs::read_to_string(&acp_log)?
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    assert!(
        !logged.iter().any(|v| {
            v.get("method") == Some(&serde_json::json!("session/set_config_option"))
                && v.pointer("/params/configId") == Some(&serde_json::json!("thought_level"))
                && v.pointer("/params/value") == Some(&serde_json::json!("xhigh"))
        }),
        "unexpected xhigh RPC sent: {logged:?}"
    );

    Ok(())
}

#[test]
fn agent_panel_session_manager_layout_and_scroll_with_tall_content() -> Result<()> {
    use crate::agent::{
        AgentSessionSummary,
        protocol::{AssistantBlock, ToolCallStatus, TranscriptItem},
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Layout test\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(&root, "[lsp]\nenabled = false\n", None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    wait(
        visual,
        "repository opened for session manager layout",
        |visual| visual.update(|_, cx| workspace.read(cx).repository.is_some()),
    )?;

    let long_files: Vec<String> = (0..6)
        .map(|i| {
            format!(
                "src/workspace/very_deeply_nested_module_directory/subsystem_{i}/implementation_component_with_long_name_{i}.rs"
            )
        })
        .collect();
    let long_body = (0..8)
        .map(|i| {
            format!(
                "Message paragraph {i}: tall_preview_marker lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor incididunt ut labore et dolore magna aliqua."
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    let sessions: Vec<AgentSessionSummary> = (0..20)
        .map(|i| AgentSessionSummary {
            id: format!("tall-{i:02}"),
            path: root.join(format!("sessions/tall-{i:02}.jsonl")),
            cwd: root.clone(),
            title: format!("Very long session title #{i:02} for checking truncation and clipping inside the manager"),
            updated_at_ms: 1_700_000_020_000 - (i as u64) * 1_000,
            message_count: 8,
            worktree_name: None,
            is_main_worktree: true,
        })
        .collect();

    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            let index = this.store.agent_session_index();
            for (idx, summary) in sessions.iter().enumerate() {
                let transcript: Vec<TranscriptItem> = if idx == 0 {
                    (0..4)
                        .flat_map(|turn| {
                            let blocks = if turn == 0 {
                                let mut b = vec![AssistantBlock::Text {
                                    text: format!("Assistant turn {turn}\n{long_body}"),
                                }];
                                for (fi, f) in long_files.iter().enumerate() {
                                    b.push(AssistantBlock::ToolCall {
                                        id: format!("call-{fi}"),
                                        name: "edit".into(),
                                        arguments: serde_json::json!({ "path": f }),
                                        arguments_raw: String::new(),
                                        status: ToolCallStatus::Completed,
                                        partial_output: None,
                                        output: Some("ok".into()),
                                        is_error: false,
                                        duration_ms: None,
                                        repo_paths: vec![f.clone()],
                                    });
                                }
                                b
                            } else {
                                vec![AssistantBlock::Text {
                                    text: format!("Assistant turn {turn}\n{long_body}"),
                                }]
                            };
                            [
                                TranscriptItem::User {
                                    id: format!("u-{turn}"),
                                    text: format!("User turn {turn}\n{long_body}"),
                                    timestamp_ms: Some(1_000 + turn as u64),
                                },
                                TranscriptItem::Assistant {
                                    id: format!("a-{turn}"),
                                    blocks,
                                    model: None,
                                    provider: None,
                                    usage: None,
                                    stop_reason: None,
                                    error_message: None,
                                    streaming: false,
                                    timestamp_ms: Some(2_000 + turn as u64),
                                    duration_ms: None,
                                },
                            ]
                        })
                        .collect()
                } else {
                    vec![TranscriptItem::User {
                        id: "u-0".into(),
                        text: format!("Session {idx} tall_preview_marker body text."),
                        timestamp_ms: Some(1_000),
                    }]
                };
                index
                    .upsert_transcript("local", "pi", summary, &transcript, None, None, None)
                    .expect("upsert transcript");
            }
            let recent = index
                .load_recent_sessions("local", "pi", 100)
                .expect("load recent");
            let stats = index.index_stats("local", "pi").expect("index stats");
            this.agent_panel.sessions = sessions.clone();
            this.agent_panel.sessions_last_fetched = Some(Instant::now());
            this.apply_indexed_catalog(recent, stats, cx);
            cx.notify();
        });
    });

    visual.update(|window, cx| window.dispatch_action(Box::new(ManageAgentSessions), cx));
    wait(visual, "session manager opened with 20 rows", |visual| {
        visual.debug_bounds("agent-session-manager").is_some()
            && visual
                .debug_bounds("agent-session-manager-row:tall-00")
                .is_some()
    })?;
    let first_row = visual
        .debug_bounds("agent-session-manager-row:tall-00")
        .expect("tall-00 row bounds");
    visual.simulate_click(first_row.center(), Modifiers::none());
    wait(visual, "tall-00 preview rendered", |visual| {
        visual
            .debug_bounds("agent-session-manager-preview-msg:0")
            .is_some()
    })?;

    // Trigger search so session 0 also renders its match snippet card while keeping all 20 rows.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel
                .session_manager_filter
                .update(cx, |input, cx| {
                    input.focus(window, cx);
                });
        });
    });
    visual.simulate_input("tall_preview_marker");
    wait(visual, "search applied for all 20 rows", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).agent_panel.session_search_query_applied == "tall_preview_marker"
        })
    })?;
    frame(visual);

    let assert_geometry = |visual: &mut VisualTestContext,
                           viewport_w: Pixels,
                           viewport_h: Pixels,
                           label: &str| {
        let dialog = visual
            .debug_bounds("agent-session-manager")
            .expect("dialog bounds");
        let header = visual
            .debug_bounds("agent-session-manager-header")
            .expect("header bounds");
        let search = visual
            .debug_bounds("agent-session-manager-search")
            .expect("search bounds");
        let body = visual
            .debug_bounds("agent-session-manager-body")
            .expect("body bounds");
        let left = visual
            .debug_bounds("agent-session-manager-left")
            .expect("left bounds");
        let preview = visual
            .debug_bounds("agent-session-manager-preview")
            .expect("preview bounds");
        let preview_header = visual
            .debug_bounds("agent-session-manager-preview-header")
            .expect("preview header bounds");
        let preview_scroll = visual
            .debug_bounds("agent-session-manager-preview-scroll")
            .expect("preview scroll bounds");
        let open_btn = visual
            .debug_bounds("agent-session-manager-open")
            .expect("open button bounds");

        assert!(
            dialog.left() >= px(-1.)
                && dialog.top() >= px(-1.)
                && dialog.right() <= viewport_w + px(1.)
                && dialog.bottom() <= viewport_h + px(1.),
            "[{label}] dialog out of viewport ({viewport_w:?}x{viewport_h:?}): {dialog:?}"
        );
        assert!(
            header.bottom() <= search.top() + px(1.) && search.bottom() <= body.top() + px(1.),
            "[{label}] vertical stack overlap: header={header:?} search={search:?} body={body:?}"
        );
        assert!(
            left.right() <= preview.left() + px(1.),
            "[{label}] panes overlap horizontally: left={left:?} preview={preview:?}"
        );
        assert!(
            (left.top() - body.top()).abs() <= px(1.)
                && (left.bottom() - body.bottom()).abs() <= px(1.)
                && (preview.top() - body.top()).abs() <= px(1.)
                && (preview.bottom() - body.bottom()).abs() <= px(1.),
            "[{label}] panes do not match body vertical bounds: body={body:?} left={left:?} preview={preview:?}"
        );
        assert!(
            preview_header.top() >= preview.top() - px(1.)
                && preview_header.bottom() <= preview_scroll.top() + px(1.),
            "[{label}] preview header misaligned: preview={preview:?} hdr={preview_header:?} scroll={preview_scroll:?}"
        );
        assert!(
            open_btn.left() >= preview_header.left() - px(1.)
                && open_btn.right() <= preview_header.right() + px(1.)
                && open_btn.top() >= preview_header.top() - px(1.)
                && open_btn.bottom() <= preview_header.bottom() + px(1.)
                && open_btn.right() <= preview.right() + px(1.),
            "[{label}] open button clipped: btn={open_btn:?} hdr={preview_header:?} preview={preview:?}"
        );
    };

    assert_geometry(visual, px(1100.), px(720.), "1100x720");

    let row0 = visual
        .debug_bounds("agent-session-manager-row:tall-00")
        .expect("row 0 bounds");
    let row1 = visual
        .debug_bounds("agent-session-manager-row:tall-01")
        .expect("row 1 bounds");
    assert!(
        row1.top() >= row0.bottom() - px(0.5),
        "left list rows overlap: row0={row0:?} row1={row1:?}"
    );

    let msg0 = visual
        .debug_bounds("agent-session-manager-preview-msg:0")
        .expect("msg 0 bounds");
    let msg1 = visual
        .debug_bounds("agent-session-manager-preview-msg:1")
        .expect("msg 1 bounds");
    let preview = visual
        .debug_bounds("agent-session-manager-preview")
        .expect("preview bounds");
    assert!(
        msg1.top() >= msg0.bottom() - px(0.5),
        "preview message cards overlap: msg0={msg0:?} msg1={msg1:?}"
    );
    assert!(
        msg0.right() <= preview.right() + px(1.),
        "preview message overflows horizontally: msg0={msg0:?} preview={preview:?}"
    );

    let (left_max_y, preview_max_y) = visual.update(|_, cx| {
        let ws = workspace.read(cx);
        (
            ws.agent_panel.session_manager_scroll.max_offset().y,
            ws.agent_panel.session_manager_preview_scroll.max_offset().y,
        )
    });
    assert!(
        left_max_y > px(100.),
        "expected left list to overflow and be scrollable, got max_offset.y={left_max_y:?}"
    );
    assert!(
        preview_max_y > px(200.),
        "expected preview pane to overflow and be scrollable, got max_offset.y={preview_max_y:?}"
    );

    // Scroll left list down.
    let list_bounds = visual
        .debug_bounds("agent-session-manager-list")
        .expect("list bounds");
    for _ in 0..4 {
        visual.simulate_event(ScrollEvent {
            position: list_bounds.center(),
            delta: ScrollDelta::Lines(point(0., -5.)),
            ..ScrollEvent::default()
        });
        frame(visual);
    }
    let left_offset_y = visual.update(|_, cx| {
        workspace
            .read(cx)
            .agent_panel
            .session_manager_scroll
            .offset()
            .y
    });
    assert!(
        left_offset_y < px(-10.),
        "expected left list to scroll down, got offset.y={left_offset_y:?}"
    );

    // Scroll right preview pane down and verify preview header stays pinned.
    let preview_scroll_bounds = visual
        .debug_bounds("agent-session-manager-preview-scroll")
        .expect("preview scroll bounds");
    for _ in 0..6 {
        visual.simulate_event(ScrollEvent {
            position: preview_scroll_bounds.center(),
            delta: ScrollDelta::Lines(point(0., -5.)),
            ..ScrollEvent::default()
        });
        frame(visual);
    }
    let preview_offset_y = visual.update(|_, cx| {
        workspace
            .read(cx)
            .agent_panel
            .session_manager_preview_scroll
            .offset()
            .y
    });
    assert!(
        preview_offset_y < px(-20.),
        "expected preview pane to scroll down, got offset.y={preview_offset_y:?}"
    );
    let preview_after = visual
        .debug_bounds("agent-session-manager-preview")
        .expect("preview after scroll");
    let preview_hdr_after = visual
        .debug_bounds("agent-session-manager-preview-header")
        .expect("preview header after scroll");
    assert!(
        (preview_hdr_after.top() - preview_after.top()).abs() <= px(1.),
        "preview header scrolled away: hdr={preview_hdr_after:?} preview={preview_after:?}"
    );

    // Narrow viewport check (640x440).
    visual.simulate_resize(size(px(640.), px(440.)));
    frame(visual);
    frame(visual);
    assert_geometry(visual, px(640.), px(440.), "640x440");

    Ok(())
}

#[test]
fn agent_panel_usage_popover_hides_empty_breakdown_merges_and_reconciles_model_change() -> Result<()>
{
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
            // Clear any startup breakdown emitted by the mock Pi script so this starts
            // like an ACP session/load that only reported context used/size.
            this.agent_panel.usage = None;
            this.apply_agent_event(
                AgentEvent::ModelChanged {
                    model: Some(crate::agent::protocol::AgentModelInfo {
                        provider: "google".into(),
                        id: "gemini-4-neon".into(),
                        name: Some("Gemini 4 Neon".into()),
                        reasoning: Some(true),
                        context_window: None,
                    }),
                },
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::UsageUpdated(crate::agent::protocol::AgentUsage {
                    context_tokens: Some(250_000),
                    context_window: Some(1_048_576),
                    context_percent: Some((250_000.0 / 1_048_576.0) * 100.0),
                    ..Default::default()
                }),
                window,
                cx,
            );
        });
    });
    frame(visual);

    // 1. Context-only usage opens popover without empty 0-valued breakdown rows.
    let pill = visual
        .debug_bounds("agent-usage-pill")
        .expect("usage pill rendered");
    visual.simulate_click(pill.center(), Modifiers::none());
    wait(visual, "context-only usage popover visible", |visual| {
        visual.debug_bounds("agent-usage-popover").is_some()
    })?;
    assert!(
        visual.debug_bounds("agent-usage-breakdown-rows").is_none(),
        "empty token breakdown rows should be hidden when only context used/size were reported"
    );

    // 2. Subsequent breakdown-only update merges cleanly and displays breakdown rows
    // while keeping context_window and context_percent.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::UsageUpdated(crate::agent::protocol::AgentUsage {
                    input: 1200,
                    output: 300,
                    thought_tokens: 150,
                    total_tokens: 1650,
                    ..Default::default()
                }),
                window,
                cx,
            );
        });
    });
    frame(visual);
    assert!(
        visual.debug_bounds("agent-usage-breakdown-rows").is_some(),
        "breakdown rows should appear once token breakdown is reported"
    );
    visual.update(|_, cx| {
        let u = workspace
            .read(cx)
            .agent_panel
            .usage
            .as_ref()
            .expect("usage present");
        assert_eq!(u.context_tokens, Some(250_000));
        assert_eq!(u.context_window, Some(1_048_576));
        assert_eq!(u.input, 1200);
        assert_eq!(u.thought_tokens, 150);
    });

    // 3. Re-emitting the same model preserves context_window/context_percent.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::ModelChanged {
                    model: Some(crate::agent::protocol::AgentModelInfo {
                        provider: "google".into(),
                        id: "gemini-4-neon".into(),
                        name: Some("Gemini 4 Neon".into()),
                        reasoning: Some(true),
                        context_window: None,
                    }),
                },
                window,
                cx,
            );
        });
    });
    visual.update(|_, cx| {
        let u = workspace.read(cx).agent_panel.usage.as_ref().unwrap();
        assert_eq!(u.context_window, Some(1_048_576));
        assert!(u.context_percent.is_some());
    });

    // 4. Switching to a different model without context_window clears stale window & percent.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::ModelChanged {
                    model: Some(crate::agent::protocol::AgentModelInfo {
                        provider: "anthropic".into(),
                        id: "claude-opus-5-5".into(),
                        name: Some("Claude Opus 5.5".into()),
                        reasoning: Some(true),
                        context_window: None,
                    }),
                },
                window,
                cx,
            );
        });
    });
    visual.update(|_, cx| {
        let u = workspace.read(cx).agent_panel.usage.as_ref().unwrap();
        assert_eq!(u.context_tokens, Some(250_000));
        assert_eq!(u.context_window, None);
        assert_eq!(u.context_percent, None);
    });

    Ok(())
}

#[test]
fn agent_panel_at_completion_active_file_line_and_selection_ordering() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("src/alpha.rs"), "pub fn alpha() {}\n")?;
    fs::write(
        root.join("src/lib.rs"),
        "line one\nline two\nline three\nline four\nline five\n",
    )?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        Some("src/lib.rs"),
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;
    visual.update(|window, _| window.activate_window());
    let (_driver, _, _) = attach_mock_acp_agent(visual, &workspace, &root);

    wait(visual, "repo catalog ready", |visual| {
        visual.update(|_, cx| catalog_has_path(workspace.read(cx), "src/alpha.rs", false))
    })?;

    // 1. No selection, cursor on line 3 -> #1 is `src/lib.rs:3`, #2 is `src/lib.rs`.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let editor = this.active_file().unwrap().editor.clone();
            editor.update(cx, |state, cx| {
                let offset = "line one\nline two\n".len();
                state.set_selected_range(offset..offset, cx);
            });
            this.focus_agent_composer(window, cx);
        });
    });
    visual.simulate_input("@");
    wait(visual, "@ completion popup open", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_some()
    })?;
    visual.update(|_, cx| {
        let items = workspace
            .read(cx)
            .collect_agent_completion_files("", 10, cx);
        assert_eq!(items[0], ("src/lib.rs:3".into(), false, true));
        assert_eq!(items[1], ("src/lib.rs".into(), false, false));
        // Active file must not be duplicated in subsequent slots.
        assert_eq!(
            items.iter().filter(|(p, _, _)| p == "src/lib.rs").count(),
            1
        );
    });
    // Accepting #1 strips `@` and inserts `src/lib.rs:3 `.
    visual.simulate_keystrokes("tab");
    wait(visual, "accepted path:line", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_none()
            && visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .agent_panel
                    .composer_input
                    .read(cx)
                    .value()
                    .as_str()
                    == "src/lib.rs:3 "
            })
    })?;

    // Accepting #2 via Down + Tab strips `@` and inserts `src/lib.rs `.
    visual.simulate_input("@");
    wait(visual, "@ completion reopened", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_some()
    })?;
    visual.simulate_keystrokes("down tab");
    wait(visual, "accepted plain path", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_none()
            && visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .agent_panel
                    .composer_input
                    .read(cx)
                    .value()
                    .as_str()
                    == "src/lib.rs:3 src/lib.rs "
            })
    })?;

    // 2. Multi-line selection (lines 2..4) -> #1 is `src/lib.rs:2-4`, #2 is `src/lib.rs`.
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            let editor = this.active_file().unwrap().editor.clone();
            editor.update(cx, |state, cx| {
                let start = "line one\n".len();
                let end = "line one\nline two\nline three\nline four".len();
                state.set_selected_range(start..end, cx);
            });
        });
    });
    visual.update(|_, cx| {
        let items = workspace
            .read(cx)
            .collect_agent_completion_files("", 10, cx);
        assert_eq!(items[0], ("src/lib.rs:2-4".into(), false, true));
        assert_eq!(items[1], ("src/lib.rs".into(), false, false));

        // Matching query keeps pinned items on top.
        let lib_items = workspace
            .read(cx)
            .collect_agent_completion_files("lib", 10, cx);
        assert_eq!(lib_items[0], ("src/lib.rs:2-4".into(), false, true));
        assert_eq!(lib_items[1], ("src/lib.rs".into(), false, false));

        // Non-matching query does NOT force active file to #1.
        let alpha_items = workspace
            .read(cx)
            .collect_agent_completion_files("alpha", 10, cx);
        assert_eq!(alpha_items[0], ("src/alpha.rs".into(), false, false));
    });

    // 3. Single-line selection (line 2) -> #1 is `src/lib.rs:2` (not `2-2`), #2 is `src/lib.rs`.
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            let editor = this.active_file().unwrap().editor.clone();
            editor.update(cx, |state, cx| {
                let start = "line one\n".len();
                let end = "line one\nline two".len();
                state.set_selected_range(start..end, cx);
            });
        });
    });
    visual.update(|_, cx| {
        let items = workspace
            .read(cx)
            .collect_agent_completion_files("", 10, cx);
        assert_eq!(items[0], ("src/lib.rs:2".into(), false, true));
        assert_eq!(items[1], ("src/lib.rs".into(), false, false));
    });

    Ok(())
}

#[test]
fn agent_panel_file_pickers_share_locator_and_deprioritize_ignored_files() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::create_dir_all(root.join("target/generated"))?;
    fs::write(root.join(".gitignore"), "target/\n")?;
    fs::write(root.join("src/lib.rs"), "pub fn lib() {}\n")?;
    for i in 0..15 {
        fs::write(
            root.join(format!("target/generated/gen_{i:02}.rs")),
            "pub fn gen() {}\n",
        )?;
    }
    init_git_repo(&root)?;
    fs::write(root.join("src/alpha.rs"), "pub fn alpha() {}\n")?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        Some("src/lib.rs"),
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;
    visual.update(|window, _| window.activate_window());
    let (_driver, _, _) = attach_mock_acp_agent(visual, &workspace, &root);

    wait(
        visual,
        "locator catalog ready with src/alpha.rs",
        |visual| visual.update(|_, cx| catalog_has_path(workspace.read(cx), "src/alpha.rs", false)),
    )?;

    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        let completion = ws.collect_agent_completion_files("", 10, cx);
        let first_ignored = completion
            .iter()
            .position(|(p, _, _)| p.starts_with("target/"));
        let alpha_pos = completion
            .iter()
            .position(|(p, is_dir, _)| p == "src/alpha.rs" && !is_dir)
            .expect(
                "tracked/visible source files must not be crowded out by ignored target/ files",
            );
        if let Some(first_ignored) = first_ignored {
            assert!(
                alpha_pos < first_ignored,
                "tracked/visible source files must outrank ignored target/ files: {completion:?}"
            );
        }

        let picker = ws.collect_agent_file_picker_items(cx);
        assert_eq!(picker[0].0, "src/lib.rs");
        assert!(picker[0].1, "active file should be marked open");
        assert!(
            picker.iter().any(|(p, _, _)| p == "src/alpha.rs"),
            "file picker should include visible source file"
        );
    });

    Ok(())
}

#[test]
fn agent_panel_docs_view_pins_doc_and_ranks_open_files_first() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::create_dir_all(root.join("docs"))?;
    fs::write(root.join("README.md"), "# Readme\n")?;
    fs::write(root.join("src/lib.rs"), "pub fn lib() {}\n")?;
    fs::write(root.join("src/other.rs"), "pub fn other() {}\n")?;
    fs::write(root.join("docs/guide.md"), "# Guide\n")?;
    fs::write(root.join("docs/a_note_lib.md"), "# Note lib\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        Some("src/lib.rs"),
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;
    visual.update(|window, _| window.activate_window());
    let (_driver, _, _) = attach_mock_acp_agent(visual, &workspace, &root);

    wait(visual, "repo catalog ready", |visual| {
        visual.update(|_, cx| catalog_has_path(workspace.read(cx), "docs/a_note_lib.md", false))
    })?;

    // Switch to Docs view with README.md loaded while src/lib.rs remains open in an editor tab.
    visual.simulate_keystrokes("ctrl-1");
    wait(visual, "docs view with README.md open", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.view == WorkspaceView::Docs
                && ws
                    .doc
                    .as_ref()
                    .is_some_and(|doc| doc.read(cx).path == Path::new("README.md"))
        })
    })?;

    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        let items = ws.collect_agent_completion_files("", 10, cx);
        assert_eq!(items[0], ("README.md".into(), false, false));
        assert_eq!(items.iter().filter(|(p, _, _)| p == "README.md").count(), 1);
        let lib_pos = items
            .iter()
            .position(|(p, _, _)| p == "src/lib.rs")
            .expect("open editor tab must remain in docs view @ completion list");
        let other_pos = items
            .iter()
            .position(|(p, _, _)| p == "src/other.rs")
            .expect("non-open file must be present");
        assert!(
            lib_pos < other_pos,
            "open editor tab should outrank non-open files in docs view: {items:?}"
        );

        // Searching ranks open items (editor tab `src/lib.rs`) ahead of non-open matches.
        let search_items = ws.collect_agent_completion_files("lib", 10, cx);
        assert_eq!(search_items[0], ("src/lib.rs".into(), false, false));

        // File picker in Docs view also pins the current doc and keeps editor tabs open.
        let picker = ws.collect_agent_file_picker_items(cx);
        assert_eq!(picker[0].0, "README.md");
        assert!(picker[0].1, "active doc should be marked open");
        assert!(
            picker.iter().any(|(p, open, _)| p == "src/lib.rs" && *open),
            "editor tab should remain marked open in file picker"
        );
    });

    // Switching back to Editor view pins the editor tab with its line number again.
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.view = WorkspaceView::Editor;
            cx.notify();
        });
    });
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        let items = ws.collect_agent_completion_files("", 10, cx);
        assert_eq!(items[0], ("src/lib.rs:1".into(), false, true));
        assert_eq!(items[1], ("src/lib.rs".into(), false, false));
        let readme_pos = items
            .iter()
            .position(|(p, _, _)| p == "README.md")
            .expect("open doc must remain in editor view @ completion list");
        let other_pos = items
            .iter()
            .position(|(p, _, _)| p == "src/other.rs")
            .expect("non-open file must be present");
        assert!(
            readme_pos < other_pos,
            "open doc should outrank non-open files in editor view: {items:?}"
        );
    });

    Ok(())
}

#[test]
fn agent_panel_find_triggers_options_and_excludes_collapsible_content() -> Result<()> {
    use crate::agent::protocol::{AssistantBlock, ToolCallStatus, TranscriptItem};

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("src/lib.rs"), "pub fn lib() {}\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        Some("src/lib.rs"),
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;
    visual.update(|window, _| window.activate_window());
    let (driver, _, _) = attach_mock_acp_agent(visual, &workspace, &root);

    driver.emit(AgentEvent::MessageStarted {
        item: TranscriptItem::User {
            id: "u1".into(),
            text: "Find target alphaToken and cat catalog".into(),
            timestamp_ms: None,
        },
    });
    driver.emit(AgentEvent::MessageStarted {
        item: TranscriptItem::Assistant {
            id: "a1".into(),
            blocks: vec![
                AssistantBlock::Thinking {
                    thinking: "hiddenThinkNeedle alphaToken".into(),
                    redacted: false,
                },
                AssistantBlock::ToolCall {
                    id: "tc1".into(),
                    name: "read".into(),
                    arguments: serde_json::json!({"path": "hiddenToolNeedle"}),
                    arguments_raw: "hiddenToolNeedle".into(),
                    status: ToolCallStatus::Completed,
                    partial_output: None,
                    output: Some("hiddenToolOutput alphaToken".into()),
                    is_error: false,
                    duration_ms: Some(1),
                    repo_paths: vec![],
                },
                AssistantBlock::Text {
                    text: "Visible **alphaToken** item-100 item-200".into(),
                },
            ],
            model: None,
            provider: None,
            usage: None,
            stop_reason: None,
            error_message: Some("errorNeedle".into()),
            streaming: false,
            timestamp_ms: None,
            duration_ms: None,
        },
    });
    driver.emit(AgentEvent::AgentSettled { aborted: false });

    wait(visual, "agent messages rendered", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .transcript_view
                .read(cx)
                .rows
                .len()
                >= 2
        })
    })?;

    // Open via Ctrl/Cmd+F from composer.
    let find = if cfg!(target_os = "macos") {
        "cmd-f"
    } else {
        "ctrl-f"
    };
    visual.simulate_keystrokes(find);
    frame(visual);
    assert!(
        visual.debug_bounds("find-bar").is_some(),
        "Ctrl/Cmd+F from composer should open Agent search bar"
    );

    // Query matches non-collapsible rows (user + assistant text + assistant error).
    visual.simulate_input("alphaToken");
    frame(visual);
    visual.update(|_, cx| {
        let tv = workspace.read(cx).agent_panel.transcript_view.read(cx);
        assert_eq!(
            tv.search_match_count(),
            2,
            "alphaToken must match only user and assistant text, not thinking/tool call"
        );
        assert!(tv.search_active_row().is_some());
    });

    // Collapsible thinking & tool call content must be excluded even when searched directly.
    visual.update(|window, cx| {
        let panel = workspace
            .read(cx)
            .agent_panel
            .transcript_view
            .read(cx)
            .search_panel()
            .unwrap();
        panel.update(cx, |p, cx| {
            p.open_with_query("hiddenThinkNeedle", window, cx)
        });
    });
    frame(visual);
    visual.update(|_, cx| {
        assert_eq!(
            workspace
                .read(cx)
                .agent_panel
                .transcript_view
                .read(cx)
                .search_match_count(),
            0
        );
    });
    visual.update(|window, cx| {
        let sp = workspace
            .read(cx)
            .agent_panel
            .transcript_view
            .read(cx)
            .search_panel()
            .unwrap();
        sp.update(cx, |p, cx| {
            p.open_with_query("hiddenToolOutput", window, cx)
        });
    });
    frame(visual);
    visual.update(|_, cx| {
        assert_eq!(
            workspace
                .read(cx)
                .agent_panel
                .transcript_view
                .read(cx)
                .search_match_count(),
            0
        );
    });

    // Error text IS searchable.
    visual.update(|window, cx| {
        let sp = workspace
            .read(cx)
            .agent_panel
            .transcript_view
            .read(cx)
            .search_panel()
            .unwrap();
        sp.update(cx, |p, cx| p.open_with_query("errorNeedle", window, cx));
    });
    frame(visual);
    visual.update(|_, cx| {
        assert_eq!(
            workspace
                .read(cx)
                .agent_panel
                .transcript_view
                .read(cx)
                .search_match_count(),
            1
        );
    });

    // Whole Word & Regex matching.
    visual.update(|window, cx| {
        let sp = workspace
            .read(cx)
            .agent_panel
            .transcript_view
            .read(cx)
            .search_panel()
            .unwrap();
        sp.update(cx, |p, cx| p.open_with_query("cat", window, cx));
    });
    frame(visual);
    visual.update(|_, cx| {
        assert_eq!(
            workspace
                .read(cx)
                .agent_panel
                .transcript_view
                .read(cx)
                .search_match_count(),
            2
        );
    });
    let whole_word = visual
        .debug_bounds("find-whole-word")
        .or_else(|| {
            visual.debug_bounds("find-options-trigger").map(|trigger| {
                visual.simulate_click(trigger.center(), Modifiers::none());
                frame(visual);
                visual.debug_bounds("find-whole-word").unwrap()
            })
        })
        .expect("whole-word option available");
    visual.simulate_click(whole_word.center(), Modifiers::none());
    frame(visual);
    visual.update(|_, cx| {
        assert_eq!(
            workspace
                .read(cx)
                .agent_panel
                .transcript_view
                .read(cx)
                .search_match_count(),
            1
        );
    });
    visual.simulate_click(whole_word.center(), Modifiers::none());
    let regex = visual
        .debug_bounds("find-regex")
        .expect("regex option available");
    visual.simulate_click(regex.center(), Modifiers::none());
    visual.update(|window, cx| {
        let sp = workspace
            .read(cx)
            .agent_panel
            .transcript_view
            .read(cx)
            .search_panel()
            .unwrap();
        sp.update(cx, |p, cx| p.open_with_query(r"item-\d+", window, cx));
    });
    frame(visual);
    visual.update(|_, cx| {
        assert_eq!(
            workspace
                .read(cx)
                .agent_panel
                .transcript_view
                .read(cx)
                .search_match_count(),
            2
        );
    });

    // No standalone search icon button in header; search lives in the `...` session actions menu.
    assert!(
        visual.debug_bounds("agent-find-toggle").is_none(),
        "agent header must not render a standalone agent-find-toggle button"
    );
    visual.simulate_keystrokes("escape");
    frame(visual);
    assert!(visual.debug_bounds("find-bar").is_none());

    let actions = visual
        .debug_bounds("agent-session-actions")
        .expect("agent-session-actions ellipsis button rendered");
    visual.simulate_click(actions.center(), Modifiers::none());
    wait(visual, "session actions menu open for find", |visual| {
        visual.debug_bounds("popup-menu-surface").is_some()
    })?;
    // Default capabilities with no session_id: [Rename, Find in conversation, Restart].
    visual.simulate_keystrokes("down down enter");
    wait(visual, "find bar opened from ellipsis menu", |visual| {
        visual.debug_bounds("find-bar").is_some()
            && visual.update(|window, cx| {
                workspace
                    .read(cx)
                    .agent_panel
                    .transcript_view
                    .read(cx)
                    .search_has_focus(window, cx)
            })
    })?;

    // Non-composer Ctrl/Cmd+F: clicking header, body, or a card that stops propagation
    // must move focus into AgentThread so Ctrl/Cmd+F opens Agent search (not Editor/Doc search).
    let focus_editor = |visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.active_file()
                    .unwrap()
                    .editor
                    .clone()
                    .update(cx, |ed, cx| ed.focus(window, cx));
            });
        });
        frame(visual);
    };
    let close_agent_find = |visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            let tv = workspace.read(cx).agent_panel.transcript_view.clone();
            super::AgentTranscriptView::dismiss_find(&tv, window, cx);
        });
        frame(visual);
        assert!(visual.debug_bounds("find-bar").is_none());
    };

    // 1. Clicking empty area of Agent header while focus is in Editor (clear of resize divider).
    close_agent_find(visual);
    focus_editor(visual);
    let header_bounds = visual.debug_bounds("agent-header").expect("agent header");
    visual.simulate_click(
        point(header_bounds.left() + px(8.), header_bounds.top() + px(3.)),
        Modifiers::none(),
    );
    frame(visual);
    visual.simulate_keystrokes(find);
    frame(visual);
    visual.update(|window, cx| {
        let ws = workspace.read(cx);
        let panel_contains = ws.agent_panel.panel_focus.contains_focused(window, cx);
        let transcript_focused = ws.agent_panel.transcript_focus.is_focused(window);
        let editor_open = ws.active_file().unwrap().editor.read(cx).search_session().open;
        let agent_open = ws.agent_panel.transcript_view.read(cx).search_is_open(cx);
        let focused = window.focused(cx).is_some();
        let editor_focused = ws
            .active_file()
            .unwrap()
            .editor
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let ctx = window.context_stack();
        assert!(
            agent_open,
            "agent_open={agent_open} editor_open={editor_open} panel_contains={panel_contains} transcript_focused={transcript_focused} editor_focused={editor_focused} focused={focused:?} ctx={ctx:?}"
        );
        assert!(!editor_open);
    });

    // 2. Clicking `#agent-body-region` / message row while focus is in Editor.
    close_agent_find(visual);
    focus_editor(visual);
    let body_bounds = visual
        .debug_bounds("agent-body-region")
        .expect("agent body region");
    visual.simulate_click(body_bounds.center(), Modifiers::none());
    frame(visual);
    visual.simulate_keystrokes(find);
    frame(visual);
    visual.update(|window, cx| {
        let ws = workspace.read(cx);
        let panel_contains = ws.agent_panel.panel_focus.contains_focused(window, cx);
        let transcript_focused = ws.agent_panel.transcript_focus.is_focused(window);
        let editor_open = ws.active_file().unwrap().editor.read(cx).search_session().open;
        let agent_open = ws.agent_panel.transcript_view.read(cx).search_is_open(cx);
        let focused = window.focused(cx).is_some();
        let editor_focused = ws
            .active_file()
            .unwrap()
            .editor
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let ctx = window.context_stack();
        assert!(
            agent_open,
            "agent_open={agent_open} editor_open={editor_open} panel_contains={panel_contains} transcript_focused={transcript_focused} editor_focused={editor_focused} focused={focused:?} ctx={ctx:?}"
        );
        assert!(!editor_open);
    });

    // 3. Clicking a card/row that stops propagation on mouse down while focus is in Editor.
    close_agent_find(visual);
    focus_editor(visual);
    let card_bounds = visual
        .update(|_, cx| {
            let tv = workspace.read(cx).agent_panel.transcript_view.read(cx);
            (0..tv.rows.len()).find_map(|i| {
                let row = &tv.rows[i];
                if matches!(
                    row,
                    super::transcript_view::TranscriptRow::TurnStepsSummary { .. }
                        | super::transcript_view::TranscriptRow::AssistantThinking { .. }
                        | super::transcript_view::TranscriptRow::AssistantToolCall { .. }
                ) {
                    tv.list_state.bounds_for_item(i)
                } else {
                    None
                }
            })
        })
        .expect("collapsible card row visible");
    visual.simulate_click(card_bounds.center(), Modifiers::none());
    frame(visual);
    visual.simulate_keystrokes(find);
    frame(visual);
    visual.update(|window, cx| {
        let ws = workspace.read(cx);
        let panel_contains = ws.agent_panel.panel_focus.contains_focused(window, cx);
        let transcript_focused = ws.agent_panel.transcript_focus.is_focused(window);
        let editor_open = ws.active_file().unwrap().editor.read(cx).search_session().open;
        let agent_open = ws.agent_panel.transcript_view.read(cx).search_is_open(cx);
        let focused = window.focused(cx).is_some();
        let editor_focused = ws
            .active_file()
            .unwrap()
            .editor
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let ctx = window.context_stack();
        assert!(
            agent_open,
            "agent_open={agent_open} editor_open={editor_open} panel_contains={panel_contains} transcript_focused={transcript_focused} editor_focused={editor_focused} focused={focused:?} ctx={ctx:?}"
        );
        assert!(!editor_open);
    });

    // 4. In Docs view (Workspace has `Reader` context), Ctrl/Cmd+F in Agent opens Agent search.
    close_agent_find(visual);
    visual.update(|window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.view = WorkspaceView::Docs;
            cx.notify();
            let _ = window;
        });
    });
    frame(visual);
    let body_bounds = visual
        .debug_bounds("agent-body-region")
        .expect("agent body region in Docs view");
    visual.simulate_click(body_bounds.center(), Modifiers::none());
    frame(visual);
    visual.simulate_keystrokes(find);
    frame(visual);
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert!(
            ws.agent_panel.transcript_view.read(cx).search_is_open(cx),
            "Ctrl/Cmd+F in Agent panel must open Agent search even in Docs (Reader) view"
        );
    });
    visual.update(|window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.view = WorkspaceView::Editor;
            cx.notify();
            let _ = window;
        });
    });
    frame(visual);

    // Narrow panel width folds options into `…` popover.
    let agent_panel = visual.debug_bounds("agent-panel").unwrap();
    let viewport = visual.update(|window, _| window.viewport_size());
    visual.simulate_resize(size(
        (viewport.width - agent_panel.size.width + px(260.)).max(px(400.)),
        viewport.height,
    ));
    frame(visual);
    if let Some(trigger) = visual.debug_bounds("find-options-trigger") {
        visual.simulate_click(trigger.center(), Modifiers::none());
        frame(visual);
        assert!(visual.debug_bounds("find-options-actions").is_some());
    }

    Ok(())
}

#[test]
fn agent_panel_find_steps_offscreen_streams_persists_across_switches_and_vim() -> Result<()> {
    use crate::agent::protocol::{
        AssistantBlock, SubagentCapabilities, SubagentInfo, SubagentState, TranscriptItem,
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("src/lib.rs"), "pub fn lib() {}\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        Some("src/lib.rs"),
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;
    visual.update(|window, _| window.activate_window());
    let (driver, _, _) = attach_mock_acp_agent(visual, &workspace, &root);

    // Seed independent editor & doc find histories first.
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        ws.file_find_history()
            .record(gpui_component::input::FindHistoryEntry {
                query: "EditorHistoryOnly".into(),
                case_sensitive: false,
                whole_word: false,
                regex: false,
            });
        ws.doc_find_history()
            .record(gpui_component::input::FindHistoryEntry {
                query: "DocHistoryOnly".into(),
                case_sensitive: false,
                whole_word: false,
                regex: false,
            });
    });

    // Populate a tall transcript with matches at top and bottom.
    for i in 0..30 {
        let text = if i == 0 {
            "First match needleStep here".to_owned()
        } else if i == 29 {
            "Last match needleStep here".to_owned()
        } else {
            format!("Filler row {i} with several words of context.")
        };
        driver.emit(AgentEvent::MessageStarted {
            item: TranscriptItem::User {
                id: format!("u-{i}"),
                text,
                timestamp_ms: None,
            },
        });
    }
    driver.emit(AgentEvent::SubagentUpdated(SubagentInfo {
        session_id: "sub-search".into(),
        parent_session_id: "root".into(),
        title: Some("Helper".into()),
        description: None,
        cwd: None,
        state: SubagentState::Idle {
            stop_reason: None,
            error_message: None,
        },
        capabilities: SubagentCapabilities {
            can_cancel: false,
            can_prompt: false,
        },
        model: None,
        thinking_level: None,
    }));
    driver.emit(AgentEvent::SubagentEvent {
        session_id: "sub-search".into(),
        event: Box::new(AgentEvent::MessageStarted {
            item: TranscriptItem::User {
                id: "su-1".into(),
                text: "Subagent needleStep occurrence".into(),
                timestamp_ms: None,
            },
        }),
    });
    driver.emit(AgentEvent::AgentSettled { aborted: false });

    wait(visual, "30 rows populated", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .transcript_view
                .read(cx)
                .rows
                .len()
                >= 30
        })
    })?;

    let settle_frames = |visual: &mut VisualTestContext| {
        for _ in 0..16 {
            visual.executor().advance_clock(Duration::from_millis(25));
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        }
    };
    settle_frames(visual);

    // Open Agent search via Ctrl/Cmd+F; Up must NOT recall Editor or Doc histories.
    let find = if cfg!(target_os = "macos") {
        "cmd-f"
    } else {
        "ctrl-f"
    };
    let copy = if cfg!(target_os = "macos") {
        "cmd-c"
    } else {
        "ctrl-c"
    };
    visual.simulate_keystrokes(find);
    frame(visual);
    visual.simulate_keystrokes("up");
    visual.simulate_keystrokes(find);
    visual.simulate_keystrokes(copy);
    visual.update(|_, cx| {
        let clip = cx.read_from_clipboard().and_then(|item| item.text());
        assert_ne!(clip.as_deref(), Some("EditorHistoryOnly"));
        assert_ne!(clip.as_deref(), Some("DocHistoryOnly"));
    });

    // Search needleStep -> 2 matches, step between row 0 and row 29 with top bar clearance.
    visual.simulate_input("needleStep");
    settle_frames(visual);
    visual.update(|_, cx| {
        assert_eq!(
            workspace
                .read(cx)
                .agent_panel
                .transcript_view
                .read(cx)
                .search_match_count(),
            2
        );
    });
    let bar_bounds = visual.debug_bounds("find-bar").expect("agent find bar");
    visual.simulate_keystrokes("shift-enter");
    settle_frames(visual);
    let active_row_first = visual.update(|_, cx| {
        let tv = workspace.read(cx).agent_panel.transcript_view.read(cx);
        (tv.search_active_row(), tv.list_state.bounds_for_item(0))
    });
    if let (Some(0), Some(row_bounds)) = active_row_first {
        assert!(
            row_bounds.top() >= bar_bounds.bottom() - px(1.),
            "row 0 match must clear floating bar: row={row_bounds:?}, bar={bar_bounds:?}"
        );
    }

    // Streaming update refreshes match count without hijacking scroll position back to bottom.
    let scroll_before_stream = visual.update(|_, cx| {
        workspace
            .read(cx)
            .agent_panel
            .transcript_view
            .read(cx)
            .list_state
            .logical_scroll_top()
    });
    driver.emit(AgentEvent::MessageStarted {
        item: TranscriptItem::Assistant {
            id: "a-stream".into(),
            blocks: vec![AssistantBlock::Text {
                text: "Streamed needleStep arrival".into(),
            }],
            model: None,
            provider: None,
            usage: None,
            stop_reason: None,
            error_message: None,
            streaming: true,
            timestamp_ms: None,
            duration_ms: None,
        },
    });
    visual.executor().advance_clock(Duration::from_millis(120));
    settle_frames(visual);
    visual.update(|_, cx| {
        let tv = workspace.read(cx).agent_panel.transcript_view.read(cx);
        assert_eq!(tv.search_match_count(), 3);
        assert_eq!(
            tv.list_state.logical_scroll_top().item_ix,
            scroll_before_stream.item_ix,
            "streaming refresh must not hijack scroll position"
        );
    });

    // Enter subagent: search bar stays open and re-runs query on subagent rows (1 match).
    visual.update(|window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.focus_subagent("sub-search".into(), window, cx);
        });
    });
    settle_frames(visual);
    visual.update(|_, cx| {
        let tv = workspace.read(cx).agent_panel.transcript_view.read(cx);
        assert!(tv.search_is_open(cx));
        assert_eq!(tv.search_match_count(), 1);
    });

    // Leave subagent: search bar stays open and re-runs query on parent rows (3 matches).
    let back = visual
        .debug_bounds("agent-subagent-back")
        .expect("subagent back button");
    visual.simulate_click(back.center(), Modifiers::none());
    settle_frames(visual);
    visual.update(|_, cx| {
        let tv = workspace.read(cx).agent_panel.transcript_view.read(cx);
        assert!(tv.search_is_open(cx));
        assert_eq!(tv.search_match_count(), 3);
    });

    // Escape closes search; Vim `/` opens and `n` / `N` step matches.
    visual.simulate_keystrokes("escape");
    frame(visual);
    visual.update(|window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.toggle_vim_mode(window, cx);
            ws.focus_agent_transcript(window, cx);
        });
    });
    frame(visual);
    visual.simulate_keystrokes("/");
    frame(visual);
    assert!(
        visual.debug_bounds("find-bar").is_some(),
        "Vim `/` should open Agent search bar"
    );
    visual.simulate_input("needleStep");
    settle_frames(visual);
    let before_n = visual.update(|_, cx| {
        workspace
            .read(cx)
            .agent_panel
            .transcript_view
            .read(cx)
            .search_active_row()
    });
    // Focus transcript with search open and verify Vim `n` / `N` step matches.
    visual.update(|window, cx| {
        workspace.update(cx, |ws, cx| ws.focus_agent_transcript(window, cx));
    });
    frame(visual);
    visual.simulate_keystrokes("n");
    settle_frames(visual);
    let after_n = visual.update(|_, cx| {
        workspace
            .read(cx)
            .agent_panel
            .transcript_view
            .read(cx)
            .search_active_row()
    });
    visual.simulate_keystrokes("shift-n");
    settle_frames(visual);
    let after_prev = visual.update(|_, cx| {
        workspace
            .read(cx)
            .agent_panel
            .transcript_view
            .read(cx)
            .search_active_row()
    });
    assert!(before_n.is_some() && after_n.is_some() && after_prev.is_some());
    assert_ne!(
        after_n, before_n,
        "Vim `n` should advance to another matching row"
    );
    assert_eq!(
        after_prev, before_n,
        "Vim `N` should step back to the previous matching row"
    );

    // Disable Vim mode and verify off-screen TextView focus recovery keeps Ctrl/Cmd+F working.
    visual.update(|window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.toggle_vim_mode(window, cx);
            let tv = ws.agent_panel.transcript_view.clone();
            super::AgentTranscriptView::dismiss_find(&tv, window, cx);
        });
    });
    settle_frames(visual);
    // Scroll to bottom, focus a bottom row's TextView, then scroll back to top so it unmounts.
    visual.update(|_, cx| {
        workspace
            .read(cx)
            .agent_panel
            .transcript_view
            .read(cx)
            .list_state
            .scroll_to(gpui::ListOffset {
                item_ix: 29,
                offset_in_item: px(0.),
            });
    });
    settle_frames(visual);
    let (bottom_focus, list_state) = visual.update(|_, cx| {
        let tv = workspace.read(cx).agent_panel.transcript_view.read(cx);
        let focus = tv
            .text_view_cache
            .iter()
            .find(|(k, _)| k.contains("u-29") || k.contains("a-stream"))
            .or_else(|| tv.text_view_cache.iter().next())
            .map(|(_, entry)| entry.state.read(cx).focus_handle().clone());
        (focus, tv.list_state.clone())
    });
    if let Some(focus) = bottom_focus {
        visual.update(|window, cx| focus.focus(window, cx));
        frame(visual);
    }
    list_state.scroll_to(gpui::ListOffset {
        item_ix: 0,
        offset_in_item: px(0.),
    });
    settle_frames(visual);
    visual.simulate_keystrokes(find);
    frame(visual);
    visual.update(|_, cx| {
        assert!(
            workspace
                .read(cx)
                .agent_panel
                .transcript_view
                .read(cx)
                .search_is_open(cx),
            "Ctrl/Cmd+F must still open Agent search after a focused TextView scrolls off-screen"
        );
    });

    Ok(())
}

#[test]
fn agent_panel_composer_undo_redo_across_path_completion_and_insertion() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("src/alpha.rs"), "pub fn alpha() {}\n")?;
    fs::write(root.join("src/lib.rs"), "pub fn lib() {}\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        Some("src/lib.rs"),
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;
    visual.update(|window, _| window.activate_window());
    let (_driver, _, _) = attach_mock_acp_agent(visual, &workspace, &root);

    wait(visual, "repo files indexed", |visual| {
        visual.update(|window, cx| {
            let ws = workspace.read(cx);
            catalog_has_path(ws, "src/alpha.rs", false) && ws.agent_panel_focused(window, cx)
        })
    })?;

    let (undo, redo) = if cfg!(target_os = "macos") {
        ("cmd-z", "cmd-shift-z")
    } else {
        ("ctrl-z", "ctrl-shift-z")
    };
    let composer_text = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .composer_input
                .read(cx)
                .value()
                .to_string()
        })
    };

    // Type prefix + `@alp` completion token, accept completion with Tab.
    visual.simulate_input("check @alp");
    wait(visual, "@ completion popup open", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_some()
    })?;
    visual.simulate_keystrokes("tab");
    wait(visual, "@ completion accepted", |visual| {
        visual.debug_bounds("agent-at-completion-popup").is_none()
            && composer_text(visual) == "check src/alpha.rs "
    })?;

    // Undo reverts the accepted completion atomically with cursor restored.
    visual.simulate_keystrokes(undo);
    frame(visual);
    assert_eq!(composer_text(visual), "check @alp");
    let cursor_after_undo = visual.update(|_, cx| {
        workspace
            .read(cx)
            .agent_panel
            .composer_input
            .read(cx)
            .cursor()
    });
    assert_eq!(cursor_after_undo, "check @alp".len());

    // Second Undo reverts the typed text back to empty.
    visual.simulate_keystrokes(undo);
    frame(visual);
    assert_eq!(composer_text(visual), "");

    // Redo restores typing and then the accepted completion.
    visual.simulate_keystrokes(redo);
    frame(visual);
    assert_eq!(composer_text(visual), "check @alp");
    #[cfg(not(target_os = "macos"))]
    {
        visual.simulate_keystrokes("ctrl-y");
        frame(visual);
        assert_eq!(composer_text(visual), "check src/alpha.rs ");
        visual.simulate_keystrokes(undo);
        frame(visual);
        assert_eq!(composer_text(visual), "check @alp");
    }
    visual.simulate_keystrokes(redo);
    frame(visual);
    assert_eq!(composer_text(visual), "check src/alpha.rs ");

    // Typing more text and inserting a path preserves per-step Undo/Redo.
    visual.simulate_input("extra");
    frame(visual);
    assert_eq!(composer_text(visual), "check src/alpha.rs extra");
    visual.update(|window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.insert_agent_path("src/lib.rs".into(), window, cx);
        });
    });
    frame(visual);
    assert_eq!(
        composer_text(visual),
        "check src/alpha.rs extra src/lib.rs "
    );
    visual.simulate_keystrokes(undo);
    frame(visual);
    assert_eq!(composer_text(visual), "check src/alpha.rs extra");
    visual.simulate_keystrokes(redo);
    frame(visual);
    assert_eq!(
        composer_text(visual),
        "check src/alpha.rs extra src/lib.rs "
    );

    Ok(())
}

#[test]
fn agent_panel_renders_latex_bracket_and_paren_math_and_copies_source() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    init_git_repo(&root)?;
    fs::write(root.join("src/lib.rs"), "pub fn one() {}\n")?;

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
    wait(visual, "agent panel idle", |visual| {
        visual.update(|_, cx| {
            workspace.read(cx).agent_panel.active_handle.is_some()
                && matches!(
                    workspace.read(cx).agent_panel.run_state,
                    AgentRunState::Idle
                )
        })
    })?;

    let formula = r"\frac{a + b}{c}";
    let text = format!("Given \\(x_1 > 0\\):\n\\[\n{formula}\n\\]\nDone.");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::RunStateChanged(AgentRunState::Streaming),
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::MessageEnded {
                    item: TranscriptItem::Assistant {
                        id: "latex-msg".into(),
                        blocks: vec![AssistantBlock::Text { text }],
                        model: None,
                        provider: None,
                        usage: None,
                        stop_reason: None,
                        error_message: None,
                        streaming: false,
                        timestamp_ms: None,
                        duration_ms: None,
                    },
                },
                window,
                cx,
            );
            this.apply_agent_event(AgentEvent::AgentSettled { aborted: false }, window, cx);
        });
    });

    wait(visual, "latex math rendered", |visual| {
        visual.debug_bounds("document-display-math-image").is_some()
            && visual.debug_bounds("document-inline-math-image").is_some()
            && visual.debug_bounds("doc-math-copy").is_some()
    })?;

    let copy_bounds = visual.debug_bounds("doc-math-copy").unwrap();
    visual.simulate_mouse_move(copy_bounds.center(), None, Modifiers::none());
    frame(visual);
    visual.simulate_click(copy_bounds.center(), Modifiers::none());
    let copied = visual.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap());
    assert_eq!(copied, formula);

    Ok(())
}

#[test]
fn agent_panel_subagent_folding_line_clamp_and_auto_collapse() -> Result<()> {
    use crate::agent::protocol::{
        AgentSessionSnapshot, SubagentCapabilities, SubagentInfo, SubagentState,
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("src/lib.rs"), "pub fn answer() -> i32 { 42 }\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        Some("src/lib.rs"),
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;
    let (driver, _, _) = attach_mock_acp_agent(visual, &workspace, &root);

    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("root-fold-1".into()),
            ..AgentSessionSnapshot::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    wait(visual, "root-fold-1 ready", |v| {
        v.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .snapshot
                .session_id
                .as_deref()
                == Some("root-fold-1")
        })
    })?;

    let multiline_msg = "Message Type: MESSAGE\nTask name: /root\nSender: /root/graph\nPayload:\nLine 1\nLine 2\nLine 3\nLine 4\nLine 5\nLine 6";
    let multiline_tool_name = "Run\nmulti\nline\ntool\ntitle\nnow";
    let multiline_sub_title = "Graph\nExplorer\nAgent";
    let multiline_sub_activity = "Reading\nrepo\ngraph\nfiles";

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::RunStateChanged(AgentRunState::Streaming),
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::MessageStarted {
                    item: TranscriptItem::User {
                        id: "u-fold".into(),
                        text: "Inspect".into(),
                        timestamp_ms: None,
                    },
                },
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::SubagentUpdated(SubagentInfo {
                    session_id: "sub-graph".into(),
                    parent_session_id: "root-fold-1".into(),
                    title: Some(multiline_sub_title.into()),
                    description: Some("Read-only\nhelper".into()),
                    cwd: None,
                    state: SubagentState::Running,
                    capabilities: SubagentCapabilities {
                        can_cancel: true,
                        can_prompt: false,
                    },
                    model: None,
                    thinking_level: None,
                }),
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::SubagentEvent {
                    session_id: "sub-graph".into(),
                    event: Box::new(AgentEvent::ToolExecutionStarted {
                        tool_call_id: "sub-tc1".into(),
                        tool_name: multiline_sub_activity.into(),
                        args: serde_json::json!({}),
                        repo_paths: Vec::new(),
                    }),
                },
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::MessageStarted {
                    item: TranscriptItem::Assistant {
                        id: "a-fold".into(),
                        blocks: vec![
                            AssistantBlock::Thinking {
                                thinking: "Step one\nStep two\nStep three".into(),
                                redacted: false,
                            },
                            AssistantBlock::ToolCall {
                                id: "tc-multi".into(),
                                name: multiline_tool_name.into(),
                                arguments: serde_json::json!({}),
                                arguments_raw: String::new(),
                                status: ToolCallStatus::Completed,
                                partial_output: None,
                                output: Some("done".into()),
                                is_error: false,
                                duration_ms: Some(15),
                                repo_paths: Vec::new(),
                            },
                            AssistantBlock::Subagent {
                                session_id: "sub-graph".into(),
                                title: multiline_sub_title.into(),
                                description: Some("Read-only\nhelper".into()),
                                state: SubagentState::Running,
                                can_cancel: true,
                                latest_activity: Some(multiline_sub_activity.into()),
                            },
                            AssistantBlock::SessionMessage {
                                message_id: "sm-fold-1".into(),
                                sender_session_id: Some("sub-graph".into()),
                                recipient_session_id: Some("root-fold-1".into()),
                                incoming: true,
                                from_parent: false,
                                peer_title: Some(multiline_sub_title.into()),
                                text: multiline_msg.into(),
                            },
                            AssistantBlock::Text {
                                text: "Final answer here.".into(),
                            },
                        ],
                        model: None,
                        provider: None,
                        usage: None,
                        stop_reason: None,
                        error_message: None,
                        streaming: false,
                        timestamp_ms: None,
                        duration_ms: None,
                    },
                },
                window,
                cx,
            );
            this.apply_agent_event(AgentEvent::AgentSettled { aborted: false }, window, cx);
        });
    });
    frame(visual);

    // 1. Subagents strip is expanded while sub-graph is active and its row is strictly 1 line tall.
    let strip_row_bounds = visual
        .debug_bounds("agent-subagent-strip-row:sub-graph")
        .expect("subagent strip row should be visible while running");
    assert!(
        f32::from(strip_row_bounds.size.height) < 36.0,
        "strip row with multiline title/activity must be 1 line tall, got {:?}",
        strip_row_bounds.size.height
    );

    // 2. Steps collapse into TurnStepsSummary BEFORE final text, and summary height <= 2 lines.
    let summary_bounds = visual
        .debug_bounds("agent-turn-steps:u-fold")
        .expect("turn steps summary should collapse thinking + tool + subagent + session_message");
    assert!(
        f32::from(summary_bounds.size.height) < 64.0,
        "summary row must be <= 2 lines tall, got {:?}",
        summary_bounds.size.height
    );
    let final_copy_bounds = visual
        .debug_bounds("agent-asst-copy:1")
        .expect("final assistant text copy button should render");
    assert!(
        summary_bounds.bottom() <= final_copy_bounds.top(),
        "summary ({summary_bounds:?}) should sit above final text ({final_copy_bounds:?})"
    );
    assert!(
        visual
            .debug_bounds("agent-subagent-card:sub-graph")
            .is_none(),
        "subagent card should start folded inside TurnStepsSummary"
    );
    assert!(
        visual
            .debug_bounds("agent-session-message:sm-fold-1")
            .is_none(),
        "session message should start folded inside TurnStepsSummary"
    );

    // 3. Clicking TurnStepsSummary expands inline subagent card (1 line tall), multiline tool (<= 2 lines), and collapsed SessionMessage (<= 2 lines preview).
    visual.simulate_click(summary_bounds.center(), Modifiers::none());
    frame(visual);

    let card_bounds = visual
        .debug_bounds("agent-subagent-card:sub-graph")
        .expect("inline subagent card should render after expanding summary");
    assert!(
        f32::from(card_bounds.size.height) < 36.0,
        "inline subagent card with multiline title/activity must be 1 line tall, got {:?}",
        card_bounds.size.height
    );
    let tool_bounds = visual
        .debug_bounds("agent-tool-card:tc-multi")
        .expect("multiline tool card should render after expanding summary");
    assert!(
        f32::from(tool_bounds.size.height) < 64.0,
        "collapsed multiline tool header must be <= 2 lines tall, got {:?}",
        tool_bounds.size.height
    );
    let smsg_collapsed_bounds = visual
        .debug_bounds("agent-session-message:sm-fold-1")
        .expect("session message card should render after expanding summary");
    assert!(
        f32::from(smsg_collapsed_bounds.size.height) < 88.0,
        "collapsed multiline session message should be compact, got {:?}",
        smsg_collapsed_bounds.size.height
    );
    assert!(
        visual
            .debug_bounds("agent-session-message-body:sm-fold-1")
            .is_none(),
        "session message body should start collapsed"
    );

    // 4. Clicking SessionMessage toggle expands and collapses its full body.
    let smsg_toggle_bounds = visual
        .debug_bounds("agent-session-message-toggle:sm-fold-1")
        .expect("session message toggle header should render");
    visual.simulate_click(smsg_toggle_bounds.center(), Modifiers::none());
    frame(visual);
    let smsg_body_bounds = visual
        .debug_bounds("agent-session-message-body:sm-fold-1")
        .expect("session message body should render when expanded");
    assert!(
        f32::from(smsg_body_bounds.size.height)
            > f32::from(smsg_collapsed_bounds.size.height) * 0.5,
        "expanded body should show multiline payload"
    );
    visual.update(|_, cx| {
        assert!(
            workspace
                .read(cx)
                .agent_panel
                .transcript_view
                .read(cx)
                .is_session_message_expanded("sm-fold-1")
        );
    });

    // 5. Auto-collapse expanded SessionMessage when new AssistantBlock::Text arrives.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut blocks = match &this.agent_panel.transcript[1] {
                TranscriptItem::Assistant { blocks, .. } => blocks.clone(),
                _ => Vec::new(),
            };
            blocks.push(AssistantBlock::Text {
                text: "New conclusion text.".into(),
            });
            this.apply_agent_event(
                AgentEvent::MessageUpdated {
                    id: "a-fold".into(),
                    blocks,
                    usage: None,
                },
                window,
                cx,
            );
        });
    });
    frame(visual);
    visual.update(|_, cx| {
        assert!(
            !workspace
                .read(cx)
                .agent_panel
                .transcript_view
                .read(cx)
                .is_session_message_expanded("sm-fold-1"),
            "session message should auto-collapse when new assistant text arrives"
        );
    });

    // 6. Auto-collapse subagents strip when all subagents transition to Idle; manual toggle expands again.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::SubagentUpdated(SubagentInfo {
                    session_id: "sub-graph".into(),
                    parent_session_id: "root-fold-1".into(),
                    title: Some(multiline_sub_title.into()),
                    description: Some("Read-only\nhelper".into()),
                    cwd: None,
                    state: SubagentState::Idle {
                        stop_reason: Some("end_turn".into()),
                        error_message: None,
                    },
                    capabilities: SubagentCapabilities {
                        can_cancel: false,
                        can_prompt: false,
                    },
                    model: None,
                    thinking_level: None,
                }),
                window,
                cx,
            );
        });
    });
    frame(visual);
    visual.update(|_, cx| {
        assert!(
            workspace.read(cx).agent_panel.subagents_strip_collapsed,
            "strip should auto-collapse when all subagents finish"
        );
    });
    assert!(
        visual
            .debug_bounds("agent-subagent-strip-row:sub-graph")
            .is_none(),
        "strip row should be hidden when auto-collapsed"
    );

    let toggle_bounds = visual
        .debug_bounds("agent-subagents-toggle")
        .expect("subagents strip toggle should remain visible");
    visual.simulate_click(toggle_bounds.center(), Modifiers::none());
    frame(visual);
    visual.update(|_, cx| {
        assert!(!workspace.read(cx).agent_panel.subagents_strip_collapsed);
    });
    assert!(
        visual
            .debug_bounds("agent-subagent-strip-row:sub-graph")
            .is_some(),
        "manual click should expand strip again"
    );

    Ok(())
}

#[test]
fn agent_panel_subagents_strip_auto_collapses_on_idle_history_load() -> Result<()> {
    use crate::agent::protocol::{
        AgentSessionSnapshot, SubagentCapabilities, SubagentInfo, SubagentState,
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("src/lib.rs"), "pub fn answer() -> i32 { 42 }\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        Some("src/lib.rs"),
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;
    let (driver, _, _) = attach_mock_acp_agent(visual, &workspace, &root);

    // Simulate a previous session having collapsed the strip before switching.
    visual.update(|_, cx| {
        workspace.update(cx, |this, _| {
            this.agent_panel.subagents_strip_collapsed = true;
        });
    });

    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("root-history-1".into()),
            ..AgentSessionSnapshot::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    wait(visual, "root-history-1 ready", |v| {
        v.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .snapshot
                .session_id
                .as_deref()
                == Some("root-history-1")
        })
    })?;

    // Ready resets the stale collapsed flag from the previous session.
    visual.update(|_, cx| {
        assert!(!workspace.read(cx).agent_panel.subagents_strip_collapsed);
    });

    // Loading a historical session with only an Idle subagent auto-collapses the strip.
    let idle_sub = SubagentInfo {
        session_id: "sub-hist-1".into(),
        parent_session_id: "root-history-1".into(),
        title: Some("Historical Explorer".into()),
        description: None,
        cwd: None,
        state: SubagentState::Idle {
            stop_reason: Some("end_turn".into()),
            error_message: None,
        },
        capabilities: SubagentCapabilities {
            can_cancel: false,
            can_prompt: false,
        },
        model: None,
        thinking_level: None,
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::SubagentHistoryLoaded {
                    info: idle_sub.clone(),
                    messages: Vec::new(),
                    plan: Vec::new(),
                    usage: None,
                },
                window,
                cx,
            );
        });
    });
    frame(visual);

    visual.update(|_, cx| {
        assert!(
            workspace.read(cx).agent_panel.subagents_strip_collapsed,
            "strip should auto-collapse when history loads with only idle subagents"
        );
    });
    assert!(
        visual
            .debug_bounds("agent-subagent-strip-row:sub-hist-1")
            .is_none(),
        "strip row should be hidden when auto-collapsed"
    );

    // Manual toggle expands the strip.
    let toggle_bounds = visual
        .debug_bounds("agent-subagents-toggle")
        .expect("subagents strip toggle should render");
    visual.simulate_click(toggle_bounds.center(), Modifiers::none());
    frame(visual);
    visual.update(|_, cx| {
        assert!(!workspace.read(cx).agent_panel.subagents_strip_collapsed);
    });
    assert!(
        visual
            .debug_bounds("agent-subagent-strip-row:sub-hist-1")
            .is_some(),
        "manual click should expand strip"
    );

    // Subsequent idle update must NOT override the user's manual expand.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(AgentEvent::SubagentUpdated(idle_sub), window, cx);
        });
    });
    frame(visual);
    visual.update(|_, cx| {
        assert!(
            !workspace.read(cx).agent_panel.subagents_strip_collapsed,
            "subsequent idle update must not re-collapse manually expanded strip"
        );
    });
    assert!(
        visual
            .debug_bounds("agent-subagent-strip-row:sub-hist-1")
            .is_some(),
        "strip row should remain visible after subsequent idle update"
    );

    Ok(())
}

#[test]
fn agent_panel_plan_strip_renders_all_step_statuses_and_readonly_agy_subagent() -> Result<()> {
    use crate::agent::protocol::{
        AgentPlanEntry, AgentSessionSnapshot, SubagentCapabilities, SubagentInfo, SubagentState,
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("src/lib.rs"), "pub fn answer() -> i32 { 42 }\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"agy\"\n[agent.profiles.agy]\nlabel = \"Antigravity\"\nprotocol = \"acp\"\ncommand = \"agy\"\n",
        Some("src/lib.rs"),
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;
    let (driver, _, _) = attach_mock_acp_agent(visual, &workspace, &root);

    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("agy-ui-root".into()),
            ..AgentSessionSnapshot::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: vec![TranscriptItem::Assistant {
            id: "a-1".into(),
            blocks: vec![AssistantBlock::Subagent {
                session_id: "agy-ui-sub".into(),
                title: "UI Scout".into(),
                description: Some("research".into()),
                state: SubagentState::Running,
                can_cancel: false,
                latest_activity: Some("Inspecting code".into()),
            }],
            model: None,
            provider: None,
            usage: None,
            stop_reason: None,
            error_message: None,
            streaming: false,
            timestamp_ms: None,
            duration_ms: None,
        }],
    });
    wait(visual, "agy-ui-root ready", |v| {
        v.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .snapshot
                .session_id
                .as_deref()
                == Some("agy-ui-root")
        })
    })?;

    driver.emit(AgentEvent::PlanUpdated(vec![
        AgentPlanEntry {
            content: "Done step".into(),
            status: "completed".into(),
            priority: None,
        },
        AgentPlanEntry {
            content: "Active step".into(),
            status: "in_progress".into(),
            priority: None,
        },
        AgentPlanEntry {
            content: "Pending step".into(),
            status: "pending".into(),
            priority: None,
        },
        AgentPlanEntry {
            content: "Skipped step".into(),
            status: "skipped".into(),
            priority: None,
        },
        AgentPlanEntry {
            content: "Failed step".into(),
            status: "failed".into(),
            priority: None,
        },
    ]));
    driver.emit(AgentEvent::SubagentHistoryLoaded {
        info: SubagentInfo {
            session_id: "agy-ui-sub".into(),
            parent_session_id: "agy-ui-root".into(),
            title: Some("UI Scout".into()),
            description: Some("research".into()),
            cwd: Some(root.clone()),
            state: SubagentState::Running,
            capabilities: SubagentCapabilities {
                can_cancel: false,
                can_prompt: false,
            },
            model: None,
            thinking_level: None,
        },
        messages: vec![TranscriptItem::SessionMessage {
            id: "sm-1".into(),
            message_id: "agy-msg-1".into(),
            sender_session_id: Some("agy-ui-root".into()),
            recipient_session_id: Some("agy-ui-sub".into()),
            incoming: true,
            from_parent: true,
            peer_title: None,
            text: "Check the plan strip.".into(),
            timestamp_ms: None,
        }],
        plan: Vec::new(),
        usage: None,
    });

    wait(visual, "plan strip and read-only subagent rendered", |v| {
        v.debug_bounds("agent-plan-strip").is_some()
            && v.debug_bounds("agent-plan-entries").is_some()
            && v.debug_bounds("agent-subagent-strip-row:agy-ui-sub")
                .is_some()
    })?;

    // Click into the read-only subagent and confirm the read-only banner and SessionMessage render.
    let sub_row = visual
        .debug_bounds("agent-subagent-strip-row:agy-ui-sub")
        .unwrap();
    visual.simulate_click(sub_row.center(), Modifiers::none());
    wait(visual, "drilled into read-only subagent", |v| {
        v.debug_bounds("agent-subagent-readonly-banner").is_some()
            && v.debug_bounds("agent-session-message:agy-msg-1").is_some()
    })?;

    Ok(())
}

#[test]
fn cached_movable_survives_rolled_back_transact_prepaint() -> Result<()> {
    use gpui::{
        AnyElement, App, AvailableSpace, Bounds, Context, Element, ElementId, GlobalElementId,
        InspectorElementId, IntoElement, LayoutId, ParentElement as _, Pixels, Render, Style,
        Styled as _, Window, div,
    };

    struct TextChild {
        label: &'static str,
    }

    impl Render for TextChild {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().w(px(120.)).h(px(24.)).child(self.label)
        }
    }

    struct ProbeElement {
        child: Entity<TextChild>,
        probe_in_transact: bool,
        draw_child: bool,
        prefix_lines: usize,
    }

    impl IntoElement for ProbeElement {
        type Element = Self;
        fn into_element(self) -> Self::Element {
            self
        }
    }

    impl Element for ProbeElement {
        type RequestLayoutState = ();
        type PrepaintState = Option<AnyElement>;

        fn id(&self) -> Option<ElementId> {
            None
        }

        fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
            None
        }

        fn request_layout(
            &mut self,
            _: Option<&GlobalElementId>,
            _: Option<&InspectorElementId>,
            window: &mut Window,
            cx: &mut App,
        ) -> (LayoutId, ()) {
            (
                window.request_layout(
                    Style {
                        size: size(px(200.).into(), px(200.).into()),
                        ..Default::default()
                    },
                    None,
                    cx,
                ),
                (),
            )
        }

        fn prepaint(
            &mut self,
            _: Option<&GlobalElementId>,
            _: Option<&InspectorElementId>,
            bounds: Bounds<Pixels>,
            _: &mut (),
            window: &mut Window,
            cx: &mut App,
        ) -> Option<AnyElement> {
            if self.probe_in_transact {
                let _: std::result::Result<(), ()> = window.transact(|window| {
                    // Shape extra text lines before probing the cached child so its saved
                    // LineLayoutIndex lies past the truncated length after rollback.
                    for i in 0..self.prefix_lines {
                        let mut filler = div()
                            .w(px(120.))
                            .h(px(16.))
                            .child(format!("probe-filler-{i}"))
                            .into_any_element();
                        filler.layout_as_root(
                            size(px(120.).into(), AvailableSpace::MinContent),
                            window,
                            cx,
                        );
                        filler.prepaint_at(bounds.origin, window, cx);
                    }
                    let mut probed = self
                        .child
                        .clone()
                        .cached_movable(div().w(px(120.)).h(px(24.)).style().clone());
                    probed.layout_as_root(
                        size(px(120.).into(), AvailableSpace::MinContent),
                        window,
                        cx,
                    );
                    probed.prepaint_at(bounds.origin, window, cx);
                    Err(())
                });
            }

            if self.draw_child {
                let mut child = self
                    .child
                    .clone()
                    .cached_movable(div().w(px(120.)).h(px(24.)).style().clone());
                child.layout_as_root(
                    size(px(120.).into(), AvailableSpace::MinContent),
                    window,
                    cx,
                );
                child.prepaint_at(bounds.origin, window, cx);
                Some(child)
            } else {
                None
            }
        }

        fn paint(
            &mut self,
            _: Option<&GlobalElementId>,
            _: Option<&InspectorElementId>,
            _: Bounds<Pixels>,
            _: &mut (),
            child: &mut Option<AnyElement>,
            window: &mut Window,
            cx: &mut App,
        ) {
            if let Some(child) = child.as_mut() {
                child.paint(window, cx);
            }
        }
    }

    struct Root {
        child: Entity<TextChild>,
        probe_in_transact: bool,
        draw_child: bool,
        prefix_lines: usize,
    }

    impl Render for Root {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            ProbeElement {
                child: self.child.clone(),
                probe_in_transact: self.probe_in_transact,
                draw_child: self.draw_child,
                prefix_lines: self.prefix_lines,
            }
        }
    }

    let mut cx = gpui::TestAppContext::single();
    let child = cx.new(|_| TextChild {
        label: "probed-cached-row",
    });
    let window = cx.add_window(|_, _| Root {
        child: child.clone(),
        probe_in_transact: true,
        draw_child: false,
        prefix_lines: 4,
    });

    // Frame 1: probe child inside a failing transact (cache miss).
    cx.update_window(window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
    })?;

    // Frame 2: draw the child for real. Previously panicked in LineLayoutCache::reuse_layouts.
    window.update(&mut cx, |root, _, cx| {
        root.probe_in_transact = false;
        root.draw_child = true;
        cx.notify();
    })?;
    cx.update_window(window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
    })?;

    // Frame 3: probe the now-cached child inside a failing transact (cache hit), then draw it
    // in the same frame.
    window.update(&mut cx, |root, _, cx| {
        root.probe_in_transact = true;
        root.draw_child = true;
        root.prefix_lines = 4;
        cx.notify();
    })?;
    cx.update_window(window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
    })?;

    Ok(())
}

#[test]
fn coalesce_agent_events_merges_consecutive_updates_and_preserves_order() {
    let usage = crate::agent::protocol::AgentUsage {
        input: 10,
        output: 20,
        ..Default::default()
    };
    let events = vec![
        AgentEvent::RunStateChanged(AgentRunState::Streaming),
        AgentEvent::MessageUpdated {
            id: "m1".into(),
            blocks: vec![AssistantBlock::Text { text: "a".into() }],
            usage: Some(usage.clone()),
        },
        AgentEvent::MessageUpdated {
            id: "m1".into(),
            blocks: vec![AssistantBlock::Text { text: "ab".into() }],
            usage: None,
        },
        AgentEvent::ToolExecutionUpdated {
            tool_call_id: "t1".into(),
            tool_name: "bash".into(),
            partial_output: Some("1".into()),
        },
        AgentEvent::ToolExecutionUpdated {
            tool_call_id: "t1".into(),
            tool_name: "bash".into(),
            partial_output: Some("12".into()),
        },
        AgentEvent::ToolExecutionUpdated {
            tool_call_id: "t2".into(),
            tool_name: "read".into(),
            partial_output: Some("x".into()),
        },
        AgentEvent::MessageUpdated {
            id: "m1".into(),
            blocks: vec![AssistantBlock::Text { text: "abc".into() }],
            usage: None,
        },
        AgentEvent::MessageEnded {
            item: TranscriptItem::Assistant {
                id: "m1".into(),
                blocks: vec![AssistantBlock::Text { text: "abc".into() }],
                model: None,
                provider: None,
                usage: None,
                stop_reason: None,
                error_message: None,
                streaming: false,
                timestamp_ms: None,
                duration_ms: None,
            },
        },
        AgentEvent::MessageUpdated {
            id: "m2".into(),
            blocks: vec![AssistantBlock::Text { text: "z".into() }],
            usage: None,
        },
    ];

    let coalesced = super::coalesce_agent_events(events);
    assert_eq!(coalesced.len(), 7);
    assert!(matches!(
        &coalesced[0],
        AgentEvent::RunStateChanged(AgentRunState::Streaming)
    ));
    match &coalesced[1] {
        AgentEvent::MessageUpdated {
            id,
            blocks,
            usage: u,
        } => {
            assert_eq!(id, "m1");
            assert_eq!(blocks, &[AssistantBlock::Text { text: "ab".into() }]);
            assert_eq!(u.as_ref(), Some(&usage));
        }
        other => panic!("expected coalesced MessageUpdated, got {other:?}"),
    }
    match &coalesced[2] {
        AgentEvent::ToolExecutionUpdated {
            tool_call_id,
            partial_output,
            ..
        } => {
            assert_eq!(tool_call_id, "t1");
            assert_eq!(partial_output.as_deref(), Some("12"));
        }
        other => panic!("expected coalesced ToolExecutionUpdated t1, got {other:?}"),
    }
    match &coalesced[3] {
        AgentEvent::ToolExecutionUpdated {
            tool_call_id,
            partial_output,
            ..
        } => {
            assert_eq!(tool_call_id, "t2");
            assert_eq!(partial_output.as_deref(), Some("x"));
        }
        other => panic!("expected ToolExecutionUpdated t2, got {other:?}"),
    }
    match &coalesced[4] {
        AgentEvent::MessageUpdated { id, blocks, .. } => {
            assert_eq!(id, "m1");
            assert_eq!(blocks, &[AssistantBlock::Text { text: "abc".into() }]);
        }
        other => panic!("expected second MessageUpdated m1, got {other:?}"),
    }
    assert!(matches!(&coalesced[5], AgentEvent::MessageEnded { .. }));
    assert!(matches!(
        &coalesced[6],
        AgentEvent::MessageUpdated { id, .. } if id == "m2"
    ));
}

#[test]
fn agent_panel_permission_dialog_clamps_long_command_without_overflow() -> Result<()> {
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub,
        protocol::{
            AgentCapabilities, AgentSessionSnapshot, InteractionRequest, PermissionOption,
            PermissionOptionKind,
        },
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("src/lib.rs"), "pub fn value() -> i32 { 1 }\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) =
        setup_workspace(&root, "[lsp]\nenabled = false\n", Some("src/lib.rs"))?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile_acp = AgentProfile {
        id: "acp".into(),
        label: "ACP".into(),
        protocol: AgentProtocol::Acp,
        command: "acp".into(),
        args: Vec::new(),
        env: Default::default(),
    };
    let driver = MockBatch2Driver::new(AgentCapabilities::default());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key,
                root.clone(),
                profile_acp,
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.attach_agent_handle(h, window, cx);
        });
    });
    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("acp-long-perm-1".into()),
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    wait(visual, "agent panel open and idle", |visual| {
        visual.debug_bounds("agent-panel").is_some()
            && visual.update(|_, cx| {
                matches!(
                    workspace.read(cx).agent_panel.run_state,
                    AgentRunState::Idle
                )
            })
    })?;

    let long_title = format!(
        "Run shell command with many flags {}",
        " --very-long-option=value".repeat(40)
    );
    let long_detail = "echo step && ".repeat(60);
    let long_location = format!("src/{}.rs:1", "very_long_filename_segment_".repeat(8));
    driver.emit(AgentEvent::InteractionRequested(
        InteractionRequest::Permission {
            id: "perm-long".into(),
            title: long_title,
            detail: Some(long_detail),
            locations: vec![long_location],
            options: vec![
                PermissionOption {
                    id: "allow_once".into(),
                    label: "Allow once".into(),
                    kind: PermissionOptionKind::AllowOnce,
                },
                PermissionOption {
                    id: "reject_once".into(),
                    label: "Reject".into(),
                    kind: PermissionOptionKind::RejectOnce,
                },
            ],
            source_session_id: None,
            source_session_title: None,
        },
    ));

    wait(visual, "long permission dialog rendered", |visual| {
        visual.debug_bounds("agent-interaction-bar").is_some()
            && visual.debug_bounds("agent-permission-detail").is_some()
            && visual.debug_bounds("agent-permission-loc:0").is_some()
            && visual.debug_bounds("agent-interaction-option:0").is_some()
            && visual.debug_bounds("agent-interaction-option:1").is_some()
    })?;

    let panel_bounds = visual.debug_bounds("agent-panel").unwrap();
    let bar_bounds = visual.debug_bounds("agent-interaction-bar").unwrap();
    let detail_bounds = visual.debug_bounds("agent-permission-detail").unwrap();
    let loc_bounds = visual.debug_bounds("agent-permission-loc:0").unwrap();
    let allow_bounds = visual.debug_bounds("agent-interaction-option:0").unwrap();
    let reject_bounds = visual.debug_bounds("agent-interaction-option:1").unwrap();

    assert!(
        bar_bounds.left() >= panel_bounds.left() - px(1.)
            && bar_bounds.right() <= panel_bounds.right() + px(1.),
        "permission bar overflowed agent panel horizontally: bar={bar_bounds:?}, panel={panel_bounds:?}"
    );
    assert!(
        detail_bounds.size.height <= px(121.),
        "permission detail height exceeded 120px cap: {detail_bounds:?}"
    );
    assert!(
        detail_bounds.right() <= bar_bounds.right() + px(1.),
        "permission detail overflowed bar horizontally: detail={detail_bounds:?}, bar={bar_bounds:?}"
    );
    assert!(
        loc_bounds.right() <= bar_bounds.right() + px(1.),
        "permission location chip overflowed bar horizontally: loc={loc_bounds:?}, bar={bar_bounds:?}"
    );
    assert!(
        allow_bounds.bottom() <= bar_bounds.bottom() + px(1.)
            && reject_bounds.bottom() <= bar_bounds.bottom() + px(1.),
        "permission action buttons clipped outside bar: allow={allow_bounds:?}, reject={reject_bounds:?}, bar={bar_bounds:?}"
    );
    assert!(
        bar_bounds.bottom() <= panel_bounds.bottom() + px(1.),
        "permission bar overflowed agent panel vertically: bar={bar_bounds:?}, panel={panel_bounds:?}"
    );

    Ok(())
}

#[test]
fn agent_context_strip_and_worktree_cwd_mismatch() -> Result<()> {
    use crate::agent::protocol::AgentSessionSnapshot;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    let other_wt = fixture.path().join("repo-wt");
    fs::create_dir_all(root.join("src"))?;
    fs::create_dir_all(other_wt.join("src"))?;
    fs::write(root.join("src/lib.rs"), "pub fn answer() -> i32 { 42 }\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"agy\"\n[agent.profiles.agy]\nlabel = \"Antigravity\"\nprotocol = \"acp\"\ncommand = \"agy\"\n",
        Some("src/lib.rs"),
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;
    let (driver, _, _) = attach_mock_acp_agent(visual, &workspace, &root);

    // 1. Empty new session with matching cwd shows the normal context strip above the composer.
    wait(visual, "context strip visible above composer", |v| {
        v.debug_bounds("agent-context-strip").is_some()
            && v.debug_bounds("agent-composer").is_some()
    })?;
    let strip_bounds = visual.debug_bounds("agent-context-strip").unwrap();
    let composer_bounds = visual.debug_bounds("agent-composer").unwrap();
    assert!(
        strip_bounds.bottom() <= composer_bounds.top() + px(1.),
        "context strip should sit above composer: strip={strip_bounds:?}, composer={composer_bounds:?}"
    );
    assert!(
        visual
            .debug_bounds("agent-context-strip-mismatch")
            .is_none(),
        "mismatch strip must not show when worktree_root matches repo.root"
    );

    // Hover the context strip and verify the managed tooltip renders horizontally above it.
    visual.simulate_mouse_move(strip_bounds.center(), None, Modifiers::none());
    visual.executor().advance_clock(Duration::from_millis(600));
    wait(visual, "context strip tooltip visible", |v| {
        v.debug_bounds("agent-context-strip-tooltip").is_some()
    })?;
    let tooltip_bounds = visual.debug_bounds("agent-context-strip-tooltip").unwrap();
    assert!(
        tooltip_bounds.size.width > tooltip_bounds.size.height,
        "context strip tooltip should lay out horizontally, not as a narrow vertical pill: {tooltip_bounds:?}"
    );

    // 2. Non-empty transcript hides the normal context strip when cwd matches.
    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("sess-match".into()),
            ..AgentSessionSnapshot::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: vec![TranscriptItem::User {
            id: "u-1".into(),
            text: "hello".into(),
            timestamp_ms: None,
        }],
    });
    wait(
        visual,
        "context strip hidden after transcript starts",
        |v| {
            v.debug_bounds("agent-context-strip").is_none()
                && v.debug_bounds("agent-context-strip-mismatch").is_none()
        },
    )?;

    // 3. Mismatched active_handle.worktree_root displays the mismatch warning strip above composer.
    visual.update(|window, cx| {
        workspace.update(cx, |ws, cx| {
            if let Some(handle) = ws.agent_panel.active_handle.as_mut() {
                handle.worktree_root = other_wt.clone();
            }
            cx.notify();
        });
        window.refresh();
    });
    wait(
        visual,
        "mismatch warning strip visible above composer",
        |v| {
            v.debug_bounds("agent-context-strip-mismatch").is_some()
                && v.debug_bounds("agent-composer").is_some()
        },
    )?;
    let mismatch_bounds = visual.debug_bounds("agent-context-strip-mismatch").unwrap();
    let composer_bounds = visual.debug_bounds("agent-composer").unwrap();
    assert!(
        mismatch_bounds.bottom() <= composer_bounds.top() + px(1.),
        "mismatch strip should sit above composer: mismatch={mismatch_bounds:?}, composer={composer_bounds:?}"
    );

    // 4. On an empty idle session with mismatched worktree_root, starting a new session
    //    must NOT reuse the stale handle via AgentCommand::NewSession.
    visual.update(|window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.agent_panel.transcript.clear();
            ws.agent_panel.run_state = AgentRunState::Idle;
            ws.start_new_agent_session(window, cx);
        });
    });
    assert!(
        !driver
            .take_commands()
            .iter()
            .any(|cmd| matches!(cmd, AgentCommand::NewSession)),
        "expected new session in mismatched worktree to respawn instead of sending NewSession on stale handle"
    );

    Ok(())
}

#[test]
fn session_picker_and_manager_selection_track_active_session_and_empty_state() -> Result<()> {
    use crate::agent::{AgentSessionSummary, session_index::IndexedSessionRecord};

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    init_git_repo(&root)?;
    let other_root = fixture.path().join("other");
    fs::create_dir_all(&other_root)?;

    let (app, workspace, handle) = setup_workspace(&root, "[lsp]\nenabled = false\n", None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let path_a = root.join("sess-a.jsonl");
    let path_b = root.join("sess-b.jsonl");
    let path_other = other_root.join("sess-other.jsonl");
    let summary_a = AgentSessionSummary {
        id: "sess-a".into(),
        path: path_a.clone(),
        cwd: root.clone(),
        title: "Session A".into(),
        updated_at_ms: 10,
        message_count: 1,
        worktree_name: None,
        is_main_worktree: true,
    };
    let summary_b = AgentSessionSummary {
        id: "sess-b".into(),
        path: path_b.clone(),
        cwd: root.clone(),
        title: "Session B".into(),
        updated_at_ms: 20,
        message_count: 2,
        worktree_name: None,
        is_main_worktree: true,
    };
    let summary_other = AgentSessionSummary {
        id: "sess-other".into(),
        path: path_other.clone(),
        cwd: other_root.clone(),
        title: "Other Project".into(),
        updated_at_ms: 5,
        message_count: 1,
        worktree_name: None,
        is_main_worktree: false,
    };

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.sessions = vec![summary_a.clone(), summary_b.clone()];
            this.agent_panel.indexed_catalog = vec![IndexedSessionRecord {
                summary: summary_other.clone(),
                content_indexed: false,
                tail_messages: Vec::new(),
                edited_files: Vec::new(),
                match_snippet: None,
            }];

            // 1. Fresh empty session highlights nothing in both picker and manager.
            this.agent_panel.snapshot.session_file = None;
            this.agent_panel.snapshot.session_id = None;
            this.agent_panel.active_session_key = None;
            this.set_agent_session_picker_open(true, window, cx);
            assert_eq!(this.agent_panel.session_picker_selected, None);
            this.open_agent_session_manager(window, cx);
            assert_eq!(this.agent_panel.session_manager_highlighted, None);

            // 2. active_session_key alone (before snapshot returns) selects the matching row.
            this.agent_panel.active_session_key = Some(path_b.clone());
            this.sync_session_picker_selection(cx);
            this.sync_session_manager_selection(cx);
            assert_eq!(this.agent_panel.session_picker_selected, Some(1));
            assert_eq!(this.agent_panel.session_manager_highlighted, Some(1));

            // 3. List reorder moves active session without leaving highlight on the wrong index.
            this.agent_panel.sessions = vec![summary_b.clone(), summary_a.clone()];
            this.sync_session_picker_selection(cx);
            this.sync_session_manager_selection(cx);
            assert_eq!(this.agent_panel.session_picker_selected, Some(0));
            assert_eq!(this.agent_panel.session_manager_highlighted, Some(0));

            // 4. Pinned row follows the session ID across reorders.
            this.agent_panel.session_picker_pinned_key = Some("sess-a".into());
            this.agent_panel.session_manager_pinned_key = Some("sess-a".into());
            this.agent_panel.sessions = vec![summary_a.clone(), summary_b.clone()];
            this.sync_session_picker_selection(cx);
            this.sync_session_manager_selection(cx);
            assert_eq!(this.agent_panel.session_picker_selected, Some(0));
            assert_eq!(this.agent_panel.session_manager_highlighted, Some(0));

            // 5. Indexed-catalog-only other-project session is found and offset by +1 for divider.
            this.agent_panel.session_picker_pinned_key = None;
            this.agent_panel.sessions_show_all_projects = true;
            this.agent_panel.active_session_key = Some(path_other.clone());
            let (selected, scroll_idx) = this.current_session_picker_index(true);
            assert_eq!(selected, Some(2));
            assert_eq!(scroll_idx, 3);
        });
    });

    Ok(())
}

#[test]
fn session_star_sorting_toggle_cleanup_and_badge_height() -> Result<()> {
    use crate::agent::AgentSessionSummary;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    init_git_repo(&root)?;
    let other_root = fixture.path().join("other");
    fs::create_dir_all(&other_root)?;

    let (app, workspace, handle) = setup_workspace(&root, "[lsp]\nenabled = false\n", None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let path_a = root.join("sess-a.jsonl");
    let path_b = root.join("sess-b.jsonl");
    let path_other_1 = other_root.join("other-1.jsonl");
    let path_other_2 = other_root.join("other-2.jsonl");

    let summary_a = AgentSessionSummary {
        id: "sess-a".into(),
        path: path_a.clone(),
        cwd: root.clone(),
        title: "Session A".into(),
        updated_at_ms: 20,
        message_count: 2,
        worktree_name: Some("feature/long-branch-name".into()),
        is_main_worktree: false,
    };
    let summary_b = AgentSessionSummary {
        id: "sess-b".into(),
        path: path_b.clone(),
        cwd: root.clone(),
        title: "Session B".into(),
        updated_at_ms: 10,
        message_count: 1,
        worktree_name: Some("main".into()),
        is_main_worktree: true,
    };
    let summary_other_1 = AgentSessionSummary {
        id: "other-1".into(),
        path: path_other_1.clone(),
        cwd: other_root.clone(),
        title: "Other 1".into(),
        updated_at_ms: 30,
        message_count: 1,
        worktree_name: None,
        is_main_worktree: false,
    };
    let summary_other_2 = AgentSessionSummary {
        id: "other-2".into(),
        path: path_other_2.clone(),
        cwd: other_root.clone(),
        title: "Other 2".into(),
        updated_at_ms: 15,
        message_count: 1,
        worktree_name: None,
        is_main_worktree: false,
    };

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.picker_worktree_count = 2;
            this.agent_panel.sessions = vec![
                summary_a.clone(),
                summary_b.clone(),
                summary_other_1.clone(),
                summary_other_2.clone(),
            ];
            let (current, other) = this.partitioned_sessions_for_query("");
            assert_eq!(
                current
                    .iter()
                    .map(|i| i.summary.id.as_str())
                    .collect::<Vec<_>>(),
                vec!["sess-a", "sess-b"]
            );
            assert_eq!(
                other
                    .iter()
                    .map(|i| i.summary.id.as_str())
                    .collect::<Vec<_>>(),
                vec!["other-1", "other-2"]
            );
            this.agent_panel.picker_worktree_roots = vec![
                (root.clone(), Some("main".into()), true),
                (root.join(".worktrees/feat"), Some("feat".into()), false),
            ];
            this.open_agent_session_manager(window, cx);
            this.agent_panel.sessions_task = gpui::Task::ready(());
            this.agent_panel.picker_worktree_count = 2;
            this.agent_panel.sessions = vec![
                summary_a.clone(),
                summary_b.clone(),
                summary_other_1.clone(),
                summary_other_2.clone(),
            ];
            cx.notify();
        });
    });

    wait(visual, "session manager rows rendered", |visual| {
        visual
            .debug_bounds("agent-session-manager-row:sess-a")
            .is_some()
            && visual
                .debug_bounds("agent-session-manager-row:sess-b")
                .is_some()
    })?;

    let badge_bounds = visual
        .debug_bounds("agent-session-manager-worktree-badge:sess-a")
        .expect("missing agent-session-manager-worktree-badge:sess-a");
    let star_bounds = visual
        .debug_bounds("agent-mgr-star:sess-b")
        .expect("missing agent-mgr-star:sess-b");
    assert!(
        badge_bounds.size.height <= px(16.5),
        "expected compact branch badge height <= 16.5px, got {:?}",
        badge_bounds.size.height
    );
    assert!(
        badge_bounds.size.height < star_bounds.size.height,
        "expected branch badge ({:?}) shorter than meta row action button ({:?})",
        badge_bounds.size.height,
        star_bounds.size.height
    );

    let rev_before = visual.update(|_, cx| workspace.read(cx).window_session.session_revision);
    visual.simulate_click(star_bounds.center(), Modifiers::none());
    wait(visual, "starred sess-b floats to top", |visual| {
        let row_a = visual.debug_bounds("agent-session-manager-row:sess-a");
        let row_b = visual.debug_bounds("agent-session-manager-row:sess-b");
        matches!((row_a, row_b), (Some(a), Some(b)) if b.top() < a.top())
    })?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            assert!(this.session.agent_starred_sessions.contains("sess-b"));
            assert!(this.window_session.session_revision > rev_before);
            assert!(this.agent_panel.session_manager_open);

            this.toggle_agent_session_star("other-2".into(), cx);
            let (current, other) = this.partitioned_sessions_for_query("");
            assert_eq!(
                current
                    .iter()
                    .map(|i| i.summary.id.as_str())
                    .collect::<Vec<_>>(),
                vec!["sess-b", "sess-a"]
            );
            assert_eq!(
                other
                    .iter()
                    .map(|i| i.summary.id.as_str())
                    .collect::<Vec<_>>(),
                vec!["other-2", "other-1"]
            );

            this.delete_agent_sessions_batch(vec![path_b.clone()], false, window, cx);
            assert!(!this.session.agent_starred_sessions.contains("sess-b"));
        });
    });

    Ok(())
}

#[test]
fn agent_panel_live_replay_preview_clears_loading_shows_permission_and_settles_idle() -> Result<()>
{
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub,
        protocol::{
            AgentCapabilities, AgentSessionSnapshot, AssistantBlock, InteractionRequest,
            PermissionOption, PermissionOptionKind, TranscriptItem,
        },
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        None,
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile_acp = AgentProfile {
        id: "acp".into(),
        label: "ACP".into(),
        protocol: AgentProtocol::Acp,
        command: "acp".into(),
        args: Vec::new(),
        env: Default::default(),
    };
    let driver = MockBatch2Driver::new(AgentCapabilities::default());

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key.clone(),
                root.clone(),
                profile_acp.clone(),
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.agent_panel.run_state = AgentRunState::Starting;
            this.agent_panel.session_loading = true;
            this.session.agent_session_path = Some(PathBuf::from("live-ui-1"));
            this.attach_agent_handle(h, window, cx);
        });
    });

    wait(visual, "loading spinner visible", |visual| {
        visual.debug_bounds("agent-session-loading").is_some()
    })?;

    driver.emit(AgentEvent::RunStateChanged(AgentRunState::Streaming));
    driver.emit(AgentEvent::TranscriptReplaced(vec![
        TranscriptItem::User {
            id: "acp-replay-preview-user".into(),
            text: "resume me".into(),
            timestamp_ms: None,
        },
        TranscriptItem::Assistant {
            id: "acp-replay-preview-assistant".into(),
            blocks: vec![AssistantBlock::Text {
                text: "partial live output".into(),
            }],
            model: None,
            provider: None,
            usage: None,
            stop_reason: None,
            error_message: None,
            streaming: true,
            timestamp_ms: None,
            duration_ms: None,
        },
    ]));
    driver.emit(AgentEvent::InteractionRequested(
        InteractionRequest::Permission {
            id: "perm-ui-1".into(),
            title: "Run cargo test".into(),
            detail: Some("cargo test --locked".into()),
            locations: Vec::new(),
            options: vec![
                PermissionOption {
                    id: "allow_once".into(),
                    label: "Allow".into(),
                    kind: PermissionOptionKind::AllowOnce,
                },
                PermissionOption {
                    id: "reject_once".into(),
                    label: "Reject".into(),
                    kind: PermissionOptionKind::RejectOnce,
                },
            ],
            source_session_id: None,
            source_session_title: None,
        },
    ));

    wait(
        visual,
        "live preview clears spinner and shows permission",
        |visual| {
            visual.debug_bounds("agent-session-loading").is_none()
                && visual.debug_bounds("agent-interaction-bar").is_some()
                && visual.update(|_, cx| {
                    let ws = workspace.read(cx);
                    !ws.agent_panel.session_loading
                        && matches!(ws.agent_panel.run_state, AgentRunState::Streaming)
                        && ws.agent_panel.transcript.len() == 2
                })
        },
    )?;

    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("live-ui-1".into()),
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: vec![
            TranscriptItem::User {
                id: "m1".into(),
                text: "resume me".into(),
                timestamp_ms: None,
            },
            TranscriptItem::Assistant {
                id: "m2".into(),
                blocks: vec![AssistantBlock::Text {
                    text: "complete output".into(),
                }],
                model: None,
                provider: None,
                usage: None,
                stop_reason: None,
                error_message: None,
                streaming: false,
                timestamp_ms: None,
                duration_ms: None,
            },
        ],
    });
    driver.emit(AgentEvent::RunStateChanged(AgentRunState::Idle));

    wait(visual, "final Ready settles to Idle", |visual| {
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            !ws.agent_panel.session_loading
                && matches!(ws.agent_panel.run_state, AgentRunState::Idle)
                && ws.agent_panel.transcript.len() == 2
                && matches!(
                    ws.agent_panel.transcript.last(),
                    Some(TranscriptItem::Assistant {
                        blocks,
                        streaming: false,
                        ..
                    }) if blocks.iter().any(|b| matches!(
                        b,
                        AssistantBlock::Text { text } if text == "complete output"
                    ))
                )
        })
    })?;

    Ok(())
}

fn reopen_workspace_for_draft_test(
    state_dir: &Path,
    config_path: &Path,
    repo_root: &Path,
) -> Result<(TestAppContext, Entity<Workspace>, AnyWindowHandle)> {
    let config = ConfigFile::load(Some(config_path.to_path_buf()));
    let store = Arc::new(Store::new(state_dir.to_path_buf())?);
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::test_support::text_system(cfg!(target_os = "linux")),
    );
    app.update(|cx| {
        gpui_component::init(cx);
        crate::workspace::clipboard_images::init(cx);
    });
    let mut workspace = None;
    let (_root, visual) = app.add_window_view(|window, cx| {
        let view =
            cx.new(|cx| Workspace::with_config(store, config, WorkspaceView::Editor, window, cx));
        workspace = Some(view.clone());
        Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();
    let handle = visual.update(|window, _| window.window_handle());
    visual.simulate_resize(size(px(1200.), px(720.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_repository(
                Location {
                    root: repo_root.to_path_buf(),
                    file: None,
                },
                window,
                cx,
            );
        });
    });
    wait(visual, "repository opened", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .repository
                .as_ref()
                .is_some_and(|r| r.root == repo_root)
        })
    })?;
    Ok((app, workspace, handle))
}

#[test]
fn agent_session_drafts_persist_skip_images_and_clear_on_delete() -> Result<()> {
    use crate::{
        agent::{
            AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub,
            protocol::AgentCapabilities,
        },
        workspace::agent_panel::ContextAttachment,
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let state_dir = fixture.path().join("state");
    let config_path = fixture.path().join("config.toml");
    let config_toml = "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n";
    fs::write(&config_path, config_toml)?;

    let sess_a = PathBuf::from("acp-sess-a");
    let sess_b = PathBuf::from("acp-sess-b");

    {
        let (app, workspace, handle) =
            reopen_workspace_for_draft_test(&state_dir, &config_path, &root)?;
        let mut visual = VisualTestContext::from_window(handle, &app);
        let project_key = visual.update(|_, cx| {
            workspace
                .read(cx)
                .repository
                .as_deref()
                .map(ProjectAgentHub::project_key)
                .unwrap()
        });
        let profile = AgentProfile {
            id: "acp".into(),
            label: "ACP".into(),
            protocol: AgentProtocol::Acp,
            command: "acp".into(),
            args: Vec::new(),
            env: Default::default(),
        };
        let driver = MockBatch2Driver::new(AgentCapabilities {
            supports_session_switching: true,
            ..AgentCapabilities::default()
        });

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.session.agent_open = Some(true);
                let h = this.agent_panel.hub.insert(
                    project_key,
                    root.clone(),
                    profile,
                    AgentEndpoint::Local,
                    driver.clone(),
                );
                this.attach_agent_handle(h, window, cx);
                this.agent_panel.run_state = AgentRunState::Idle;
                this.agent_panel.active_session_key = Some(sess_a.clone());
                this.session.agent_session_path = Some(sess_a.clone());
                this.agent_panel.composer_input.update(cx, |state, cx| {
                    state.set_value("draft for A @README.md", window, cx);
                });
                this.agent_panel.attachments = vec![
                    ContextAttachment::File {
                        path: "README.md".into(),
                    },
                    ContextAttachment::Image {
                        id: 1,
                        label: "paste.png".into(),
                        mime_type: "image/png".into(),
                        base64_data: "AAAA".into(),
                        thumbnail: None,
                    },
                ];

                this.switch_agent_session(sess_b.clone(), window, cx);
                this.agent_panel.run_state = AgentRunState::Idle;
                this.agent_panel.composer_input.update(cx, |state, cx| {
                    state.set_value("draft for B", window, cx);
                });
                this.agent_panel.attachments = vec![ContextAttachment::Selection {
                    path: "src/main.rs".into(),
                    start_line: 3,
                    end_line: 5,
                    text: "fn main() {}".into(),
                }];

                this.switch_agent_session(sess_a.clone(), window, cx);
                assert_eq!(
                    this.agent_panel.composer_input.read(cx).value().as_ref(),
                    "draft for A @README.md"
                );
                assert_eq!(this.agent_panel.attachments.len(), 2);

                this.flush_session(cx).unwrap();
            });
        });
    }

    // Reopen against same store: text + non-image attachments survive; Image is skipped.
    let (app, workspace, handle) =
        reopen_workspace_for_draft_test(&state_dir, &config_path, &root)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let a_draft = this
                .session
                .agent_session_drafts
                .get("acp-sess-a")
                .expect("session A draft persisted");
            assert_eq!(a_draft.text, "draft for A @README.md");
            assert_eq!(a_draft.attachments.len(), 1);

            let b_draft = this
                .session
                .agent_session_drafts
                .get("acp-sess-b")
                .expect("session B draft persisted");
            assert_eq!(b_draft.text, "draft for B");
            assert_eq!(b_draft.attachments.len(), 1);

            this.restore_agent_draft_for_slot(Some(&sess_a), window, cx);
            assert_eq!(
                this.agent_panel.composer_input.read(cx).value().as_ref(),
                "draft for A @README.md"
            );
            assert_eq!(
                this.agent_panel.attachments,
                vec![ContextAttachment::File {
                    path: "README.md".into(),
                }]
            );

            this.delete_agent_sessions_batch(vec![sess_a.clone()], false, window, cx);
            assert!(!this.session.agent_session_drafts.contains_key("acp-sess-a"));
            assert!(this.session.agent_session_drafts.contains_key("acp-sess-b"));
        });
    });

    Ok(())
}

#[test]
fn agent_new_session_draft_persists_and_clears_on_send() -> Result<()> {
    use crate::{
        agent::{
            AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub,
            protocol::AgentCapabilities,
        },
        workspace::agent_panel::DeliveryMode,
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let state_dir = fixture.path().join("state");
    let config_path = fixture.path().join("config.toml");
    fs::write(
        &config_path,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
    )?;

    {
        let (app, workspace, handle) =
            reopen_workspace_for_draft_test(&state_dir, &config_path, &root)?;
        let mut visual = VisualTestContext::from_window(handle, &app);
        let project_key = visual.update(|_, cx| {
            workspace
                .read(cx)
                .repository
                .as_deref()
                .map(ProjectAgentHub::project_key)
                .unwrap()
        });
        let profile = AgentProfile {
            id: "acp".into(),
            label: "ACP".into(),
            protocol: AgentProtocol::Acp,
            command: "acp".into(),
            args: Vec::new(),
            env: Default::default(),
        };
        let driver = MockBatch2Driver::new(AgentCapabilities {
            supports_session_switching: true,
            ..AgentCapabilities::default()
        });

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.session.agent_open = Some(true);
                let h = this.agent_panel.hub.insert(
                    project_key,
                    root.clone(),
                    profile,
                    AgentEndpoint::Local,
                    driver.clone(),
                );
                this.attach_agent_handle(h, window, cx);
                this.agent_panel.run_state = AgentRunState::Idle;
                this.agent_panel.session_is_fresh_empty_acp = true;
                this.agent_panel.active_session_key = Some(PathBuf::from("acp-temp-empty"));
                this.agent_panel.composer_input.update(cx, |state, cx| {
                    state.set_value("shared new session draft", window, cx);
                });

                this.switch_agent_session(PathBuf::from("acp-existing"), window, cx);
                assert_eq!(
                    this.agent_panel.composer_input.read(cx).value().as_ref(),
                    ""
                );
                this.agent_panel.run_state = AgentRunState::Idle;
                this.start_new_agent_session(window, cx);
                assert_eq!(
                    this.agent_panel.composer_input.read(cx).value().as_ref(),
                    "shared new session draft"
                );
                this.flush_session(cx).unwrap();
            });
        });
    }

    let (app, workspace, handle) =
        reopen_workspace_for_draft_test(&state_dir, &config_path, &root)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            assert_eq!(
                this.session
                    .agent_new_session_draft
                    .as_ref()
                    .map(|d| d.text.as_str()),
                Some("shared new session draft")
            );
            let profile = AgentProfile {
                id: "acp".into(),
                label: "ACP".into(),
                protocol: AgentProtocol::Acp,
                command: "acp".into(),
                args: Vec::new(),
                env: Default::default(),
            };
            let driver = MockBatch2Driver::new(AgentCapabilities::default());
            let h = this.agent_panel.hub.insert(
                project_key,
                root.clone(),
                profile,
                AgentEndpoint::Local,
                driver,
            );
            this.attach_agent_handle(h, window, cx);
            this.agent_panel.run_state = AgentRunState::Idle;
            this.agent_panel.session_is_fresh_empty_acp = true;
            this.agent_panel.active_session_key = Some(PathBuf::from("acp-temp-empty-2"));
            this.restore_agent_draft_for_slot(None, window, cx);
            assert_eq!(
                this.agent_panel.composer_input.read(cx).value().as_ref(),
                "shared new session draft"
            );

            this.send_agent_prompt(DeliveryMode::Normal, window, cx);
            assert_eq!(this.session.agent_new_session_draft, None);
            assert!(!this.agent_panel.session_is_fresh_empty_acp);
        });
    });

    Ok(())
}

#[test]
fn agent_failed_session_draft_survives_switch() -> Result<()> {
    use crate::{
        agent::{
            AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub,
            protocol::AgentCapabilities,
        },
        workspace::agent_panel::ContextAttachment,
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Demo\n")?;
    init_git_repo(&root)?;

    let state_dir = fixture.path().join("state");
    let config_path = fixture.path().join("config.toml");
    fs::write(
        &config_path,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
    )?;

    let (app, workspace, handle) =
        reopen_workspace_for_draft_test(&state_dir, &config_path, &root)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile = AgentProfile {
        id: "acp".into(),
        label: "ACP".into(),
        protocol: AgentProtocol::Acp,
        command: "acp".into(),
        args: Vec::new(),
        env: Default::default(),
    };
    let driver = MockBatch2Driver::new(AgentCapabilities {
        supports_session_switching: true,
        ..AgentCapabilities::default()
    });

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key,
                root.clone(),
                profile,
                AgentEndpoint::Local,
                driver,
            );
            this.attach_agent_handle(h, window, cx);
            let failed = PathBuf::from("acp-failed");
            let other = PathBuf::from("acp-other");
            this.agent_panel.active_session_key = Some(failed.clone());
            this.session.agent_session_path = Some(failed.clone());
            this.agent_panel.run_state = AgentRunState::Failed("boom".into());
            this.agent_panel.composer_input.update(cx, |state, cx| {
                state.set_value("keep me after failure", window, cx);
            });
            this.agent_panel.attachments = vec![ContextAttachment::File {
                path: "README.md".into(),
            }];

            this.switch_agent_session(other, window, cx);
            assert_eq!(
                this.agent_panel.composer_input.read(cx).value().as_ref(),
                ""
            );
            this.switch_agent_session(failed, window, cx);
            assert_eq!(
                this.agent_panel.composer_input.read(cx).value().as_ref(),
                "keep me after failure"
            );
            assert_eq!(
                this.agent_panel.attachments,
                vec![ContextAttachment::File {
                    path: "README.md".into(),
                }]
            );
        });
    });

    Ok(())
}

#[test]
fn agent_drafts_are_isolated_per_worktree_in_same_repo() -> Result<()> {
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, ProjectAgentHub, protocol::AgentCapabilities,
    };

    let fixture = tempfile::tempdir()?;
    let main_root = fixture.path().join("repo");
    let linked_root = fixture.path().join("linked");
    fs::create_dir_all(&main_root)?;
    fs::write(main_root.join("README.md"), "# Demo\n")?;
    init_git_repo(&main_root)?;
    let status = std::process::Command::new("git")
        .current_dir(&main_root)
        .args(["worktree", "add", "-qb", "linked"])
        .arg(&linked_root)
        .status()?;
    assert!(status.success(), "git worktree add failed");

    let state_dir = fixture.path().join("state");
    let config_path = fixture.path().join("config.toml");
    fs::write(
        &config_path,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
    )?;

    {
        let (app, workspace, handle) =
            reopen_workspace_for_draft_test(&state_dir, &config_path, &main_root)?;
        let mut visual = VisualTestContext::from_window(handle, &app);
        let project_key = visual.update(|_, cx| {
            workspace
                .read(cx)
                .repository
                .as_deref()
                .map(ProjectAgentHub::project_key)
                .unwrap()
        });
        let profile = AgentProfile {
            id: "acp".into(),
            label: "ACP".into(),
            protocol: AgentProtocol::Acp,
            command: "acp".into(),
            args: Vec::new(),
            env: Default::default(),
        };
        let driver = MockBatch2Driver::new(AgentCapabilities {
            supports_session_switching: true,
            ..AgentCapabilities::default()
        });

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.session.agent_open = Some(true);
                let h = this.agent_panel.hub.insert(
                    project_key,
                    main_root.clone(),
                    profile,
                    AgentEndpoint::Local,
                    driver,
                );
                this.attach_agent_handle(h, window, cx);
                this.agent_panel.run_state = AgentRunState::Idle;
                this.agent_panel.active_session_key = None;
                this.agent_panel.composer_input.update(cx, |state, cx| {
                    state.set_value("main new draft", window, cx);
                });
                this.open_repository(
                    Location {
                        root: linked_root.clone(),
                        file: None,
                    },
                    window,
                    cx,
                );
            });
        });

        wait(&mut visual, "switched to linked worktree", |visual| {
            visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .repository
                    .as_ref()
                    .is_some_and(|r| r.root == linked_root)
            })
        })?;

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                assert_eq!(
                    this.agent_panel.composer_input.read(cx).value().as_ref(),
                    ""
                );
                this.agent_panel.composer_input.update(cx, |state, cx| {
                    state.set_value("linked new draft", window, cx);
                });
                this.open_repository(
                    Location {
                        root: main_root.clone(),
                        file: None,
                    },
                    window,
                    cx,
                );
            });
        });

        wait(&mut visual, "switched back to main worktree", |visual| {
            visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .repository
                    .as_ref()
                    .is_some_and(|r| r.root == main_root)
            })
        })?;

        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            assert_eq!(
                ws.agent_panel.composer_input.read(cx).value().as_ref(),
                "main new draft"
            );
        });
    }

    // Reopen fresh Workspace and verify both worktrees preserved their own drafts.
    let (main_app, main_ws, main_handle) =
        reopen_workspace_for_draft_test(&state_dir, &config_path, &main_root)?;
    let mut main_visual = VisualTestContext::from_window(main_handle, &main_app);
    main_visual.update(|_, cx| {
        assert_eq!(
            main_ws
                .read(cx)
                .session
                .agent_new_session_draft
                .as_ref()
                .map(|d| d.text.as_str()),
            Some("main new draft")
        );
    });
    main_visual.update(|window, cx| {
        main_ws.update(cx, |this, cx| {
            this.open_repository(
                Location {
                    root: linked_root.clone(),
                    file: None,
                },
                window,
                cx,
            );
        });
    });
    wait(&mut main_visual, "reopened linked worktree", |visual| {
        visual.update(|_, cx| {
            main_ws
                .read(cx)
                .repository
                .as_ref()
                .is_some_and(|r| r.root == linked_root)
        })
    })?;
    main_visual.update(|_, cx| {
        assert_eq!(
            main_ws
                .read(cx)
                .session
                .agent_new_session_draft
                .as_ref()
                .map(|d| d.text.as_str()),
            Some("linked new draft")
        );
    });

    Ok(())
}

#[test]
fn agent_panel_collapsed_plan_and_subagents_live_ticker() -> Result<()> {
    use crate::agent::protocol::{
        AgentPlanEntry, SubagentCapabilities, SubagentInfo, SubagentState,
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("README.md"), "# Ticker test\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(&root, "[lsp]\nenabled = false\n", None)?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    wait(visual, "repo opened", |v| {
        v.update(|_, cx| workspace.read(cx).repository.is_some())
    })?;

    let chrome_entity = visual.update(|_, cx| {
        cx.set_reduce_motion(false);
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            this.agent_panel.snapshot.session_id = Some("root-ticker".into());
            this.agent_panel.plan_entries = vec![
                AgentPlanEntry {
                    content: "Completed setup".into(),
                    status: "completed".into(),
                    priority: None,
                },
                AgentPlanEntry {
                    content: "Indexing files".into(),
                    status: "in_progress".into(),
                    priority: None,
                },
                AgentPlanEntry {
                    content: "Running lints".into(),
                    status: "in_progress".into(),
                    priority: None,
                },
                AgentPlanEntry {
                    content: "Final summary".into(),
                    status: "pending".into(),
                    priority: None,
                },
            ];
            this.agent_panel.plan_collapsed = true;
            cx.notify();
            this.agent_panel.bottom_chrome_view.clone()
        })
    });
    frame(visual);

    // 1. Plan collapsed with 2 in_progress steps starts ticker timer and shows counter.
    assert!(visual.debug_bounds("agent-plan-collapsed-status").is_some());
    assert!(visual.debug_bounds("agent-plan-ticker-counter").is_some());
    visual.update(|_, cx| {
        let (key, idx, has_timer, has_transition, hovered) =
            chrome_entity.read(cx).plan_ticker_state();
        assert_eq!(key.as_deref(), Some("Indexing files"));
        assert_eq!(idx, 0);
        assert!(has_timer, "timer must be armed when 2+ active items rotate");
        assert!(!has_transition);
        assert!(!hovered);
    });

    // Advance past 3.5s -> rotates to item 1 with active transition.
    visual.executor().advance_clock(Duration::from_millis(3600));
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.simulate_next_frame(cx);
        window.draw(cx).clear(cx);
    });
    visual.update(|_, cx| {
        let (key, idx, has_timer, has_transition, _) = chrome_entity.read(cx).plan_ticker_state();
        assert_eq!(key.as_deref(), Some("Running lints"));
        assert_eq!(idx, 1);
        assert!(has_timer);
        assert!(
            has_transition,
            "slide transition should be active right after advance"
        );
    });

    // Advance past 220ms -> transition settles cleanly.
    visual.executor().advance_clock(Duration::from_millis(250));
    frame(visual);
    visual.update(|_, cx| {
        let (_, idx, _, has_transition, _) = chrome_entity.read(cx).plan_ticker_state();
        assert_eq!(idx, 1);
        assert!(!has_transition, "transition should settle after 220ms");
    });

    // 2. Hover pauses rotation and disarms timer.
    let plan_toggle = visual
        .debug_bounds("agent-plan-toggle")
        .expect("plan toggle bounds");
    visual.simulate_mouse_move(plan_toggle.center(), None, Modifiers::none());
    frame(visual);
    visual.update(|_, cx| {
        let (_, _, has_timer, _, hovered) = chrome_entity.read(cx).plan_ticker_state();
        assert!(hovered);
        assert!(!has_timer, "hovering must pause and disarm ticker timer");
    });
    visual.executor().advance_clock(Duration::from_millis(4000));
    frame(visual);
    visual.update(|_, cx| {
        let (_, idx, has_timer, _, _) = chrome_entity.read(cx).plan_ticker_state();
        assert_eq!(idx, 1, "index must not advance while hovered");
        assert!(!has_timer);
    });

    // Move mouse away -> resumes timer and advances.
    visual.simulate_mouse_move(point(px(2.), px(2.)), None, Modifiers::none());
    frame(visual);
    visual.update(|_, cx| {
        let (_, _, has_timer, _, hovered) = chrome_entity.read(cx).plan_ticker_state();
        assert!(!hovered);
        assert!(has_timer, "unhovering should re-arm timer");
    });
    visual.executor().advance_clock(Duration::from_millis(3600));
    frame(visual);
    visual.update(|_, cx| {
        let (key, idx, _, _, _) = chrome_entity.read(cx).plan_ticker_state();
        assert_eq!(idx, 0);
        assert_eq!(key.as_deref(), Some("Indexing files"));
    });

    // 3. Expanding plan disarms timer completely (zero idle overhead).
    let plan_toggle = visual.debug_bounds("agent-plan-toggle").unwrap();
    visual.simulate_click(plan_toggle.center(), Modifiers::none());
    frame(visual);
    visual.update(|_, cx| {
        assert!(!workspace.read(cx).agent_panel.plan_collapsed);
        let (key, _, has_timer, has_transition, hovered) =
            chrome_entity.read(cx).plan_ticker_state();
        assert!(key.is_none());
        assert!(!has_timer);
        assert!(!has_transition);
        assert!(!hovered);
    });

    // 4. Reduce motion skips transition animation (move cursor off toggle so hover does not pause).
    visual.simulate_mouse_move(point(px(2.), px(2.)), None, Modifiers::none());
    visual.update(|_, cx| {
        cx.set_reduce_motion(true);
        workspace.update(cx, |this, cx| {
            this.agent_panel.plan_collapsed = true;
            cx.notify();
        });
    });
    frame(visual);
    visual.executor().advance_clock(Duration::from_millis(3600));
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.simulate_next_frame(cx);
        window.draw(cx).clear(cx);
    });
    visual.update(|_, cx| {
        let (_, idx, _, has_transition, _) = chrome_entity.read(cx).plan_ticker_state();
        assert_eq!(idx, 1);
        assert!(
            !has_transition,
            "reduce_motion must skip slide transition animation"
        );
        cx.set_reduce_motion(false);
    });

    // 5. Single in_progress item renders statically without counter or timer.
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.plan_entries[2].status = "completed".into();
            cx.notify();
        });
    });
    frame(visual);
    assert!(visual.debug_bounds("agent-plan-collapsed-status").is_some());
    assert!(visual.debug_bounds("agent-plan-ticker-counter").is_none());
    visual.update(|_, cx| {
        let (_, _, has_timer, _, _) = chrome_entity.read(cx).plan_ticker_state();
        assert!(!has_timer, "single item must not arm a rotation timer");
    });

    // 6. All completed hides ticker slot with zero timer.
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            for entry in &mut this.agent_panel.plan_entries {
                entry.status = "completed".into();
            }
            cx.notify();
        });
    });
    frame(visual);
    assert!(visual.debug_bounds("agent-plan-collapsed-status").is_none());
    visual.update(|_, cx| {
        let (_, _, has_timer, _, _) = chrome_entity.read(cx).plan_ticker_state();
        assert!(!has_timer);
    });

    // 7. Failed plan step shows static status with zero timer.
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.plan_entries[3].status = "failed".into();
            cx.notify();
        });
    });
    frame(visual);
    assert!(visual.debug_bounds("agent-plan-collapsed-status").is_some());
    assert!(visual.debug_bounds("agent-plan-ticker-counter").is_none());
    visual.update(|_, cx| {
        let (key, _, has_timer, _, _) = chrome_entity.read(cx).plan_ticker_state();
        assert_eq!(key.as_deref(), Some("Final summary"));
        assert!(!has_timer);
    });

    // 8. Subagents: RequiresAction ordered first, rotates, anti-misclick expands without drill-in.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::SubagentUpdated(SubagentInfo {
                    session_id: "sub-run".into(),
                    parent_session_id: "root-ticker".into(),
                    title: Some("Code Scout".into()),
                    description: None,
                    cwd: Some(root.clone()),
                    state: SubagentState::Running,
                    capabilities: SubagentCapabilities {
                        can_cancel: false,
                        can_prompt: false,
                    },
                    model: None,
                    thinking_level: None,
                }),
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::SubagentUpdated(SubagentInfo {
                    session_id: "sub-attn".into(),
                    parent_session_id: "root-ticker".into(),
                    title: Some("Reviewer".into()),
                    description: None,
                    cwd: Some(root.clone()),
                    state: SubagentState::RequiresAction,
                    capabilities: SubagentCapabilities {
                        can_cancel: false,
                        can_prompt: false,
                    },
                    model: None,
                    thinking_level: None,
                }),
                window,
                cx,
            );
            this.apply_agent_event(
                AgentEvent::SubagentUpdated(SubagentInfo {
                    session_id: "sub-idle".into(),
                    parent_session_id: "root-ticker".into(),
                    title: Some("Archiver".into()),
                    description: None,
                    cwd: Some(root.clone()),
                    state: SubagentState::Idle {
                        stop_reason: None,
                        error_message: None,
                    },
                    capabilities: SubagentCapabilities {
                        can_cancel: false,
                        can_prompt: false,
                    },
                    model: None,
                    thinking_level: None,
                }),
                window,
                cx,
            );
            if let Some(sub) = this.agent_panel.subagents.get_mut("sub-run") {
                sub.latest_activity = Some("Reading thread.rs".into());
            }
            if let Some(sub) = this.agent_panel.subagents.get_mut("sub-attn") {
                sub.latest_activity = Some("Waiting for approval".into());
            }
            this.agent_panel.subagents_strip_collapsed = true;
            cx.notify();
        });
    });
    frame(visual);

    assert!(
        visual
            .debug_bounds("agent-subagents-collapsed-status")
            .is_some()
    );
    assert!(
        visual
            .debug_bounds("agent-subagents-ticker-counter")
            .is_some()
    );
    visual.update(|_, cx| {
        let (key, idx, has_timer, _, _) = chrome_entity.read(cx).subagents_ticker_state();
        assert_eq!(
            key.as_deref(),
            Some("sub-attn"),
            "RequiresAction subagent must take priority first"
        );
        assert_eq!(idx, 0);
        assert!(has_timer);
    });

    visual.executor().advance_clock(Duration::from_millis(3600));
    frame(visual);
    visual.update(|_, cx| {
        let (key, idx, _, _, _) = chrome_entity.read(cx).subagents_ticker_state();
        assert_eq!(key.as_deref(), Some("sub-run"));
        assert_eq!(idx, 1);
    });

    // Clicking directly on the collapsed ticker area expands the strip (anti-misclick).
    let ticker_bounds = visual
        .debug_bounds("agent-subagents-collapsed-status")
        .expect("subagents collapsed status bounds");
    visual.simulate_click(ticker_bounds.center(), Modifiers::none());
    frame(visual);
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert!(
            !ws.agent_panel.subagents_strip_collapsed,
            "clicking collapsed ticker must expand strip"
        );
        assert!(
            ws.agent_panel.focused_subagent_id.is_none(),
            "clicking collapsed ticker must not drill into a subagent"
        );
        let (_, _, has_timer, _, _) = chrome_entity.read(cx).subagents_ticker_state();
        assert!(!has_timer);
    });

    // All idle healthy -> auto-collapses, hides ticker slot, zero timer.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            for (sid, title) in [("sub-run", "Code Scout"), ("sub-attn", "Reviewer")] {
                this.apply_agent_event(
                    AgentEvent::SubagentUpdated(SubagentInfo {
                        session_id: sid.into(),
                        parent_session_id: "root-ticker".into(),
                        title: Some(title.into()),
                        description: None,
                        cwd: Some(root.clone()),
                        state: SubagentState::Idle {
                            stop_reason: None,
                            error_message: None,
                        },
                        capabilities: SubagentCapabilities {
                            can_cancel: false,
                            can_prompt: false,
                        },
                        model: None,
                        thinking_level: None,
                    }),
                    window,
                    cx,
                );
            }
        });
    });
    frame(visual);
    assert!(
        visual
            .debug_bounds("agent-subagents-collapsed-status")
            .is_none()
    );
    visual.update(|_, cx| {
        let (_, _, has_timer, _, _) = chrome_entity.read(cx).subagents_ticker_state();
        assert!(!has_timer);
    });

    // Errored idle subagent while collapsed -> static warning slot, zero timer.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.apply_agent_event(
                AgentEvent::SubagentUpdated(SubagentInfo {
                    session_id: "sub-run".into(),
                    parent_session_id: "root-ticker".into(),
                    title: Some("Code Scout".into()),
                    description: None,
                    cwd: Some(root.clone()),
                    state: SubagentState::Idle {
                        stop_reason: Some("error".into()),
                        error_message: Some("boom".into()),
                    },
                    capabilities: SubagentCapabilities {
                        can_cancel: false,
                        can_prompt: false,
                    },
                    model: None,
                    thinking_level: None,
                }),
                window,
                cx,
            );
            this.agent_panel.subagents_strip_collapsed = true;
            cx.notify();
        });
    });
    frame(visual);
    assert!(
        visual
            .debug_bounds("agent-subagents-collapsed-status")
            .is_some()
    );
    assert!(
        visual
            .debug_bounds("agent-subagents-ticker-counter")
            .is_none()
    );
    visual.update(|_, cx| {
        let (key, _, has_timer, _, _) = chrome_entity.read(cx).subagents_ticker_state();
        assert_eq!(key.as_deref(), Some("sub-run"));
        assert!(!has_timer);
    });

    Ok(())
}

#[test]
fn user_timestamp_and_unified_turn_footer_layout_for_text_tool_and_error_turns() -> Result<()> {
    use crate::agent::protocol::AgentSessionSnapshot;
    use serde_json::json;
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("src/lib.rs"), "pub fn lib() {}\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        Some("src/lib.rs"),
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;
    visual.update(|window, _| window.activate_window());
    let (driver, _, _) = attach_mock_acp_agent(visual, &workspace, &root);

    let now_ms = crate::workspace::git_time::unix_now() as u64 * 1000;
    let transcript = vec![
        // Turn 0: text + duration -> footer has duration + copy.
        TranscriptItem::User {
            id: "u-text".into(),
            text: "Explain lib.rs".into(),
            timestamp_ms: Some(now_ms.saturating_sub(120_000)),
        },
        TranscriptItem::Assistant {
            id: "a-text".into(),
            blocks: vec![AssistantBlock::Text {
                text: "It exports lib.".into(),
            }],
            model: None,
            provider: None,
            usage: None,
            stop_reason: Some("end_turn".into()),
            error_message: None,
            streaming: false,
            timestamp_ms: Some(now_ms.saturating_sub(115_800)),
            duration_ms: Some(4_200),
        },
        // Turn 1: tool-only + duration -> footer has duration, NO copy.
        TranscriptItem::User {
            id: "u-tool".into(),
            text: "Check file".into(),
            timestamp_ms: Some(now_ms.saturating_sub(60_000)),
        },
        TranscriptItem::Assistant {
            id: "a-tool".into(),
            blocks: vec![AssistantBlock::ToolCall {
                id: "tc-only".into(),
                name: "read".into(),
                arguments: json!({ "path": "src/lib.rs" }),
                arguments_raw: "{}".into(),
                status: ToolCallStatus::Completed,
                partial_output: None,
                output: Some("pub fn lib() {}".into()),
                is_error: false,
                duration_ms: Some(15),
                repo_paths: vec!["src/lib.rs".into()],
            }],
            model: None,
            provider: None,
            usage: None,
            stop_reason: Some("end_turn".into()),
            error_message: None,
            streaming: false,
            timestamp_ms: Some(now_ms.saturating_sub(59_100)),
            duration_ms: Some(900),
        },
        // Turn 2: error-only + duration -> footer has duration, NO copy.
        TranscriptItem::User {
            id: "u-err".into(),
            text: "Fail please".into(),
            timestamp_ms: Some(now_ms),
        },
        TranscriptItem::Assistant {
            id: "a-err".into(),
            blocks: Vec::new(),
            model: None,
            provider: None,
            usage: None,
            stop_reason: Some("error".into()),
            error_message: Some("network error".into()),
            streaming: false,
            timestamp_ms: Some(now_ms),
            duration_ms: Some(300),
        },
    ];

    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("footer-layout".into()),
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: transcript,
    });
    wait(visual, "transcript loaded with 3 turns", |visual| {
        visual.update(|_, cx| workspace.read(cx).agent_panel.transcript.len() == 6)
            && visual.debug_bounds("agent-user-time:0").is_some()
            && visual.debug_bounds("agent-turn-footer:u-err").is_some()
    })?;
    frame(visual);

    let user0 = visual
        .debug_bounds("agent-user-msg:0")
        .expect("user 0 bubble");
    let time0 = visual
        .debug_bounds("agent-user-time:0")
        .expect("user 0 relative timestamp");
    let copy0 = visual
        .debug_bounds("agent-user-copy:0")
        .expect("user 0 copy button");
    let time_left_inset = f32::from(time0.left()) - f32::from(user0.left());
    assert!(
        (4.0..=8.0).contains(&time_left_inset),
        "user timestamp ({time0:?}) should be optically inset from user bubble left edge ({user0:?}), got {time_left_inset}px"
    );
    assert!(
        time0.right() < copy0.left(),
        "user timestamp ({time0:?}) should sit to the left of user copy button ({copy0:?})"
    );
    assert!(
        (f32::from(time0.center().y) - f32::from(copy0.center().y)).abs() < 8.0,
        "user timestamp ({time0:?}) and copy button ({copy0:?}) should share the same footer row"
    );

    let dur0 = visual
        .debug_bounds("agent-turn-duration:u-text")
        .expect("turn 0 duration");
    let asst_copy1 = visual
        .debug_bounds("agent-asst-copy:1")
        .expect("turn 0 assistant copy button");
    assert!(
        dur0.right() < asst_copy1.left(),
        "turn 0 duration ({dur0:?}) should sit to the left of assistant copy button ({asst_copy1:?})"
    );

    assert!(
        visual.debug_bounds("agent-turn-footer:u-tool").is_some(),
        "tool-only turn should render unified footer"
    );
    assert!(
        visual.debug_bounds("agent-turn-duration:u-tool").is_some(),
        "tool-only turn should show duration"
    );
    assert!(
        visual.debug_bounds("agent-asst-copy:3").is_none(),
        "tool-only turn must NOT show assistant copy button"
    );

    assert!(
        visual.debug_bounds("agent-turn-footer:u-err").is_some(),
        "error turn should render unified footer"
    );
    assert!(
        visual.debug_bounds("agent-turn-duration:u-err").is_some(),
        "error turn should show duration"
    );
    assert!(
        visual.debug_bounds("agent-asst-copy:5").is_none(),
        "error turn must NOT show assistant copy button"
    );

    Ok(())
}

#[test]
fn acp_replay_hydrates_persisted_turn_timings_from_session_index() -> Result<()> {
    use crate::agent::{AgentSessionSummary, protocol::AgentSessionSnapshot};
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("src/lib.rs"), "pub fn lib() {}\n")?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        Some("src/lib.rs"),
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;
    visual.update(|window, _| window.activate_window());
    let (driver, _, _) = attach_mock_acp_agent(visual, &workspace, &root);

    let now_ms = crate::workspace::git_time::unix_now() as u64 * 1000;
    let saved_user_ts = now_ms.saturating_sub(180_000);
    let saved_duration = 5_400;

    // Seed persisted timings in the workspace SQLite index (simulating an earlier live turn).
    visual.update(|_, cx| {
        let ws = workspace.read(cx);
        let index = ws.store.agent_session_index();
        let summary = AgentSessionSummary {
            id: "acp-replay-1".into(),
            path: PathBuf::from("acp-replay-1"),
            cwd: root.clone(),
            title: "Hydrate timings".into(),
            updated_at_ms: now_ms,
            message_count: 2,
            worktree_name: None,
            is_main_worktree: true,
        };
        let live_transcript = vec![
            TranscriptItem::User {
                id: "live-u1".into(),
                text: "Persisted question".into(),
                timestamp_ms: Some(saved_user_ts),
            },
            TranscriptItem::Assistant {
                id: "live-a1".into(),
                blocks: vec![AssistantBlock::Text {
                    text: "Persisted answer.".into(),
                }],
                model: None,
                provider: None,
                usage: None,
                stop_reason: Some("end_turn".into()),
                error_message: None,
                streaming: false,
                timestamp_ms: Some(saved_user_ts + saved_duration),
                duration_ms: Some(saved_duration),
            },
        ];
        index
            .upsert_transcript("local", "acp", &summary, &live_transcript, None, None, None)
            .expect("seed turn timings");
    });

    // Simulate ACP replay with stripped timestamps & durations.
    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("acp-replay-1".into()),
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: vec![
            TranscriptItem::User {
                id: "replay-u1".into(),
                text: "Persisted question".into(),
                timestamp_ms: None,
            },
            TranscriptItem::Assistant {
                id: "replay-a1".into(),
                blocks: vec![AssistantBlock::Text {
                    text: "Persisted answer.".into(),
                }],
                model: None,
                provider: None,
                usage: None,
                stop_reason: None,
                error_message: None,
                streaming: false,
                timestamp_ms: None,
                duration_ms: None,
            },
        ],
    });

    wait(
        visual,
        "replayed ACP session hydrated from SQLite",
        |visual| {
            visual.update(|_, cx| {
            let ws = workspace.read(cx);
            matches!(
                ws.agent_panel.transcript.first(),
                Some(TranscriptItem::User { timestamp_ms: Some(ts), .. }) if *ts == saved_user_ts
            ) && matches!(
                ws.agent_panel.transcript.get(1),
                Some(TranscriptItem::Assistant { duration_ms: Some(ms), .. }) if *ms == saved_duration
            )
        }) && visual.debug_bounds("agent-user-time:0").is_some()
            && visual.debug_bounds("agent-turn-duration:replay-u1").is_some()
        },
    )?;

    Ok(())
}

#[test]
fn agent_panel_new_session_keeps_session_lists_at_top_and_reconciles_refresh() -> Result<()> {
    use crate::agent::{
        AgentEndpoint, AgentProfile, AgentProtocol, AgentSessionSummary, ProjectAgentHub,
        protocol::{AgentCapabilities, AgentSessionSnapshot},
        session_index::IndexedSessionRecord,
    };

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("repo");
    fs::create_dir_all(&root)?;
    init_git_repo(&root)?;

    let (app, workspace, handle) = setup_workspace(
        &root,
        "[lsp]\nenabled = false\n[agent]\ndefault = \"acp\"\n[agent.profiles.acp]\nlabel = \"ACP\"\nprotocol = \"acp\"\ncommand = \"acp\"\n",
        None,
    )?;
    let mut visual = VisualTestContext::from_window(handle, &app);
    let visual = &mut visual;

    let project_key = visual.update(|_, cx| {
        workspace
            .read(cx)
            .repository
            .as_deref()
            .map(ProjectAgentHub::project_key)
            .unwrap()
    });
    let profile = AgentProfile {
        id: "acp".into(),
        label: "ACP".into(),
        protocol: AgentProtocol::Acp,
        command: "acp".into(),
        args: Vec::new(),
        env: Default::default(),
    };
    let driver = MockBatch2Driver::new(AgentCapabilities {
        supports_session_switching: true,
        ..Default::default()
    });

    let make_sessions = || -> Vec<AgentSessionSummary> {
        (0..15)
            .map(|idx| AgentSessionSummary {
                id: format!("sess-{idx}"),
                path: PathBuf::from(format!("sess-{idx}")),
                cwd: root.clone(),
                title: format!("Session {idx}"),
                updated_at_ms: 1_700_000_000_000 + ((15 - idx) as u64 * 1_000),
                message_count: 1,
                worktree_name: None,
                is_main_worktree: true,
            })
            .collect()
    };

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.session.agent_open = Some(true);
            let h = this.agent_panel.hub.insert(
                project_key,
                root.clone(),
                profile,
                AgentEndpoint::Local,
                driver.clone(),
            );
            this.attach_agent_handle(h, window, cx);
            this.agent_panel.sessions = make_sessions();
        });
    });

    // Activate oldest session (index 14) so opening picker & manager scrolls down.
    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("sess-14".into()),
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    wait(visual, "sess-14 ready", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .snapshot
                .session_id
                .as_deref()
                == Some("sess-14")
        })
    })?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.set_agent_session_picker_open(true, window, cx);
            this.agent_panel.sessions_loading = false;
        });
    });
    wait(visual, "picker scrolled to bottom session", |visual| {
        frame(visual);
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .session_picker_scroll
                .offset()
                .y
                < px(-10.)
        })
    })?;

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_agent_session_manager(window, cx);
            this.agent_panel.sessions_loading = false;
        });
    });
    wait(visual, "manager scrolled to bottom session", |visual| {
        frame(visual);
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .session_manager_scroll
                .offset()
                .y
                < px(-10.)
        })
    })?;

    // Start a new session (even with a stale pending scroll_to_item queued on both handles).
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.close_agent_session_manager(window, cx);
            this.agent_panel.session_picker_scroll.scroll_to_item(14);
            this.agent_panel.session_manager_scroll.scroll_to_item(14);
            this.start_new_agent_session(window, cx);
            assert_eq!(this.agent_panel.session_picker_scroll.offset().y, px(0.));
            assert_eq!(this.agent_panel.session_manager_scroll.offset().y, px(0.));
        });
    });

    driver.emit(AgentEvent::Ready {
        state: AgentSessionSnapshot {
            session_id: Some("sess-new".into()),
            ..Default::default()
        },
        models: Vec::new(),
        thinking_levels: Vec::new(),
        messages: Vec::new(),
    });
    wait(visual, "sess-new ready", |visual| {
        visual.update(|_, cx| {
            workspace
                .read(cx)
                .agent_panel
                .snapshot
                .session_id
                .as_deref()
                == Some("sess-new")
        })
    })?;

    // 1. New session not yet listed (selected == None): picker and manager stay at top.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.set_agent_session_picker_open(true, window, cx);
            assert_eq!(this.agent_panel.session_picker_selected, None);
        });
    });
    frame(visual);
    frame(visual);
    let picker_y = visual.update(|_, cx| {
        workspace
            .read(cx)
            .agent_panel
            .session_picker_scroll
            .offset()
            .y
    });
    assert_eq!(picker_y, px(0.));

    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_agent_session_manager(window, cx);
            assert_eq!(this.agent_panel.session_manager_highlighted, None);
        });
    });
    frame(visual);
    frame(visual);
    let manager_y = visual.update(|_, cx| {
        workspace
            .read(cx)
            .agent_panel
            .session_manager_scroll
            .offset()
            .y
    });
    assert_eq!(manager_y, px(0.));

    // 2. New session indexed before sessions refreshes: merged chronologically at index 0.
    let new_summary = AgentSessionSummary {
        id: "sess-new".into(),
        path: PathBuf::from("sess-new"),
        cwd: root.clone(),
        title: "New Session".into(),
        updated_at_ms: 1_700_000_999_000,
        message_count: 1,
        worktree_name: None,
        is_main_worktree: true,
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.close_agent_session_manager(window, cx);
            let rec = IndexedSessionRecord {
                summary: new_summary.clone(),
                content_indexed: true,
                tail_messages: Vec::new(),
                edited_files: Vec::new(),
                match_snippet: None,
            };
            this.agent_panel
                .indexed_sessions
                .insert("sess-new".into(), rec.clone());
            this.agent_panel.indexed_catalog.insert(0, rec);
            let (current, _) = this.partitioned_sessions_for_query("");
            assert_eq!(current[0].summary.id, "sess-new");
            this.set_agent_session_picker_open(true, window, cx);
            assert_eq!(this.agent_panel.session_picker_selected, Some(0));
            this.open_agent_session_manager(window, cx);
            assert_eq!(this.agent_panel.session_manager_highlighted, Some(0));
        });
    });
    frame(visual);
    frame(visual);
    let manager_y_indexed = visual.update(|_, cx| {
        workspace
            .read(cx)
            .agent_panel
            .session_manager_scroll
            .offset()
            .y
    });
    assert_eq!(manager_y_indexed, px(0.));

    // 3. Stale bottom placement reconciles back to top on initial SessionsListed { append: false }.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.close_agent_session_manager(window, cx);
            this.agent_panel.indexed_catalog.clear();
            this.agent_panel.indexed_sessions.clear();
            let mut stale = make_sessions();
            stale.push(AgentSessionSummary {
                id: "sess-new".into(),
                path: PathBuf::from("sess-new"),
                cwd: root.clone(),
                title: "New Session".into(),
                updated_at_ms: 0,
                message_count: 0,
                worktree_name: None,
                is_main_worktree: true,
            });
            this.agent_panel.sessions = stale;
            this.set_agent_session_picker_open(true, window, cx);
        });
    });
    wait(
        visual,
        "picker initially scrolled to stale bottom row",
        |visual| {
            frame(visual);
            visual.update(|_, cx| {
                let ws = workspace.read(cx);
                ws.agent_panel.session_picker_scroll.offset().y < px(-10.)
                    && ws.agent_panel.session_picker_pending_scroll_sync
            })
        },
    )?;

    let mut refreshed = vec![new_summary.clone()];
    refreshed.extend(make_sessions());
    driver.emit(AgentEvent::SessionsListed {
        sessions: refreshed.clone(),
        next_cursor: None,
        append: false,
    });
    wait(visual, "refresh reconciles picker back to top", |visual| {
        frame(visual);
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.agent_panel.session_picker_selected == Some(0)
                && ws.agent_panel.session_picker_scroll.offset().y == px(0.)
                && !ws.agent_panel.session_picker_pending_scroll_sync
        })
    })?;

    // 4. Manual user scroll cancels pending_scroll_sync so arriving SessionsListed preserves scroll offset.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.agent_panel.sessions = refreshed.clone();
            this.set_agent_session_picker_open(true, window, cx);
        });
    });
    wait(visual, "picker ready for manual scroll", |visual| {
        frame(visual);
        visual.debug_bounds("agent-session-picker").is_some()
            && visual.update(|_, cx| {
                workspace
                    .read(cx)
                    .agent_panel
                    .session_picker_pending_scroll_sync
            })
    })?;
    let picker_bounds = visual
        .debug_bounds("agent-session-picker")
        .expect("picker bounds");
    let list_point = point(picker_bounds.center().x, picker_bounds.bottom() - px(40.));
    visual.simulate_event(ScrollEvent {
        position: list_point,
        delta: ScrollDelta::Lines(point(0., -3.)),
        ..ScrollEvent::default()
    });
    // Let the smooth-scroll animation settle before capturing the user's final offset.
    for _ in 0..20 {
        visual.executor().advance_clock(Duration::from_millis(25));
        frame(visual);
    }
    let user_offset_y = visual.update(|_, cx| {
        let ws = workspace.read(cx);
        assert!(
            !ws.agent_panel.session_picker_pending_scroll_sync,
            "manual ScrollEvent must cancel pending_scroll_sync"
        );
        ws.agent_panel.session_picker_scroll.offset().y
    });
    assert!(
        user_offset_y < px(-10.),
        "expected manual scroll offset < -10px, got {user_offset_y:?}"
    );
    driver.emit(AgentEvent::SessionsListed {
        sessions: refreshed,
        next_cursor: None,
        append: false,
    });
    wait(visual, "refresh preserves manual scroll offset", |visual| {
        frame(visual);
        visual.update(|_, cx| {
            let ws = workspace.read(cx);
            !ws.agent_panel.sessions_loading
                && ws.agent_panel.session_picker_scroll.offset().y == user_offset_y
        })
    })?;

    Ok(())
}

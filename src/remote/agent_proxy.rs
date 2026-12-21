use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{self, BufRead, BufReader, BufWriter, Write},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread,
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};

use crate::agent::{AgentProtocol, agy_bridge::AgyAcpBridge};

const MAX_LIVE_TOOL_PAYLOAD_BYTES: usize = 16 * 1024;
const MAX_HISTORY_SUMMARY_BYTES: usize = 512;
const MAX_PROXY_LINE_BYTES: usize = 256 * 1024 * 1024;
const HISTORY_IMAGE_OMITTED: &str = "[image omitted in remote history]";
const LIVE_IMAGE_OMITTED: &str = "[image omitted (exceeded 16 KB limit)]";
const HISTORY_BASH_OMITTED: &str = "… (output omitted in remote history)";
const SUMMARY_INPUT_KEYS: &[&str] = &[
    "path",
    "Path",
    "file_path",
    "filePath",
    "target_file",
    "target",
    "file",
    "paths",
    "command",
    "cmd",
    "pattern",
    "query",
    "url",
];

#[derive(Default)]
struct ProxyState {
    // ACP: RPC request id -> root sessionId for in-flight `session/load` / `_session/read`.
    pending_loads: HashMap<String, String>,
    // ACP: root sessionId -> active replay refcount.
    replaying_sessions: HashMap<String, usize>,
    // ACP: child subagent sessionId -> root sessionId registered during replay.
    replaying_subagents: HashMap<String, String>,
    // Pi RPC: request id -> true for in-flight `get_messages` requests.
    pending_get_messages: HashSet<String>,
}

impl ProxyState {
    fn has_acp_replay(&self) -> bool {
        !self.replaying_sessions.is_empty() || !self.pending_loads.is_empty()
    }

    fn has_pi_get_messages(&self) -> bool {
        !self.pending_get_messages.is_empty()
    }

    fn begin_acp_load(&mut self, id_key: String, session_id: String) {
        if let Some(prev_sid) = self.pending_loads.insert(id_key, session_id.clone()) {
            self.decrement_acp_session(&prev_sid);
        }
        *self.replaying_sessions.entry(session_id).or_insert(0) += 1;
    }

    fn finish_acp_load(&mut self, id_key: &str) -> bool {
        let Some(root_sid) = self.pending_loads.remove(id_key) else {
            return false;
        };
        self.decrement_acp_session(&root_sid);
        true
    }

    fn decrement_acp_session(&mut self, root_sid: &str) {
        let remove_root = match self.replaying_sessions.get_mut(root_sid) {
            Some(count) if *count > 1 => {
                *count -= 1;
                false
            }
            Some(_) => true,
            None => false,
        };
        if remove_root {
            self.replaying_sessions.remove(root_sid);
            self.replaying_subagents
                .retain(|_, mapped| mapped != root_sid);
        }
    }

    fn replay_root_for(&self, sid: &str) -> Option<String> {
        if self.replaying_sessions.contains_key(sid) {
            Some(sid.to_owned())
        } else {
            self.replaying_subagents.get(sid).cloned()
        }
    }

    fn register_subagent(&mut self, child_sid: String, root_sid: String) {
        if !self.replaying_sessions.contains_key(&child_sid) {
            self.replaying_subagents.insert(child_sid, root_sid);
        }
    }
}

/// Filters and slims remote agent JSON-RPC / JSONL traffic before sending it over SSH.
pub(crate) struct AgentProxy {
    protocol: AgentProtocol,
    state: Arc<Mutex<ProxyState>>,
}

impl AgentProxy {
    pub(crate) fn new(protocol: AgentProtocol) -> Self {
        Self {
            protocol,
            state: Arc::new(Mutex::new(ProxyState::default())),
        }
    }

    /// Tracks client-to-agent requests so subsequent history replay messages can be slimmed.
    pub(crate) fn observe_client_line(&self, line: &str) {
        match self.protocol {
            AgentProtocol::Acp => {
                if !line.contains("\"session/load\"")
                    && !line.contains("\"session/resume\"")
                    && !line.contains("\"_session/read\"")
                {
                    return;
                }
            }
            AgentProtocol::PiRpc => {
                if !line.contains("\"get_messages\"") {
                    return;
                }
            }
        }

        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let Some(obj) = value.as_object() else {
            return;
        };

        match self.protocol {
            AgentProtocol::Acp => {
                let method = obj.get("method").and_then(Value::as_str);
                if !matches!(
                    method,
                    Some("session/load" | "session/resume" | "_session/read")
                ) {
                    return;
                }
                let Some(id_val) = obj.get("id").filter(|v| !v.is_null()) else {
                    return;
                };
                let Some(sid) = obj
                    .get("params")
                    .and_then(|p| p.get("sessionId"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                else {
                    return;
                };
                let id_key = rpc_id_key(id_val);
                self.state.lock().unwrap().begin_acp_load(id_key, sid);
            }
            AgentProtocol::PiRpc => {
                if obj.get("type").and_then(Value::as_str) != Some("get_messages") {
                    return;
                }
                if let Some(id_val) = obj.get("id").filter(|v| !v.is_null()) {
                    let id_key = rpc_id_key(id_val);
                    self.state
                        .lock()
                        .unwrap()
                        .pending_get_messages
                        .insert(id_key);
                }
            }
        }
    }

    /// Filters a single line emitted by the agent process, returning `None` to drop the line.
    pub(crate) fn filter_agent_line(&self, line: String) -> Option<String> {
        {
            let state = self.state.lock().unwrap();
            match self.protocol {
                AgentProtocol::Acp => {
                    if !state.has_acp_replay() && line.len() <= MAX_LIVE_TOOL_PAYLOAD_BYTES {
                        return Some(line);
                    }
                }
                AgentProtocol::PiRpc => {
                    if !state.has_pi_get_messages()
                        && line.len() <= MAX_LIVE_TOOL_PAYLOAD_BYTES
                        && !line.contains("\"get_messages\"")
                    {
                        return Some(line);
                    }
                }
            }
        }

        let Ok(mut value) = serde_json::from_str::<Value>(&line) else {
            return Some(line);
        };

        let outcome = match self.protocol {
            AgentProtocol::Acp => self.filter_acp_value(&mut value),
            AgentProtocol::PiRpc => self.filter_pi_value(&mut value),
        };

        match outcome {
            FilterOutcome::Drop => None,
            FilterOutcome::PassThrough => Some(line),
            FilterOutcome::Modified => serde_json::to_string(&value).ok().or(Some(line)),
        }
    }

    fn filter_acp_value(&self, value: &mut Value) -> FilterOutcome {
        let Some(obj) = value.as_object_mut() else {
            return FilterOutcome::PassThrough;
        };

        if let Some(id_val) = obj.get("id").filter(|v| !v.is_null())
            && obj.get("method").is_none()
        {
            let id_key = rpc_id_key(id_val);
            self.state.lock().unwrap().finish_acp_load(&id_key);
            return FilterOutcome::PassThrough;
        }

        if obj.get("method").and_then(Value::as_str) != Some("session/update") {
            return FilterOutcome::PassThrough;
        }
        let Some(params) = obj.get_mut("params").and_then(Value::as_object_mut) else {
            return FilterOutcome::PassThrough;
        };

        let msg_sid = params
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let replay_root = {
            let state = self.state.lock().unwrap();
            msg_sid
                .as_deref()
                .and_then(|sid| state.replay_root_for(sid))
        };

        let update_val = if params.contains_key("update") {
            params.get_mut("update")
        } else {
            None
        };
        let update_obj = match update_val {
            Some(Value::Object(map)) => map,
            Some(_) => return FilterOutcome::PassThrough,
            None => params,
        };

        let Some(kind) = update_obj
            .get("sessionUpdate")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
        else {
            return FilterOutcome::PassThrough;
        };

        if let Some(root_sid) = &replay_root
            && kind == "subagent_update"
        {
            if let Some(child_sid) = update_obj
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
            {
                self.state
                    .lock()
                    .unwrap()
                    .register_subagent(child_sid, root_sid.clone());
            }
            return FilterOutcome::PassThrough;
        }

        let modified = if replay_root.is_some() {
            match kind.as_str() {
                "agent_thought_chunk" => {
                    if has_non_empty_str(update_obj, "cursorId") {
                        update_obj.remove("content").is_some()
                    } else {
                        return FilterOutcome::Drop;
                    }
                }
                "tool_call" | "tool_call_update" => {
                    match slim_acp_history_tool_update(update_obj, &kind) {
                        Some(changed) => changed,
                        None => return FilterOutcome::Drop,
                    }
                }
                "user_message_chunk" | "agent_message_chunk" => update_obj
                    .get_mut("content")
                    .is_some_and(strip_embedded_images_in_acp_content),
                "session_message" | "session_message_chunk" => {
                    slim_acp_session_message_update(update_obj)
                }
                _ => false,
            }
        } else if matches!(kind.as_str(), "tool_call" | "tool_call_update") {
            truncate_acp_live_tool_update(update_obj)
        } else {
            false
        };

        if modified {
            FilterOutcome::Modified
        } else {
            FilterOutcome::PassThrough
        }
    }

    fn filter_pi_value(&self, value: &mut Value) -> FilterOutcome {
        let Some(obj) = value.as_object_mut() else {
            return FilterOutcome::PassThrough;
        };
        let record_type = obj
            .get("type")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);

        let modified = match record_type.as_deref() {
            Some("response") => {
                let matched_pending = obj
                    .get("id")
                    .filter(|v| !v.is_null())
                    .map(rpc_id_key)
                    .is_some_and(|key| {
                        self.state.lock().unwrap().pending_get_messages.remove(&key)
                    });
                let is_get_messages =
                    obj.get("command").and_then(Value::as_str) == Some("get_messages");
                if (matched_pending || is_get_messages)
                    && let Some(messages) = obj
                        .get_mut("data")
                        .and_then(|d| d.get_mut("messages"))
                        .and_then(Value::as_array_mut)
                {
                    let mut changed = false;
                    for msg in messages {
                        changed |= slim_pi_history_message(msg);
                    }
                    changed
                } else {
                    false
                }
            }
            Some("tool_execution_update") => obj
                .get_mut("partialResult")
                .is_some_and(|val| truncate_live_payload_value(val, MAX_LIVE_TOOL_PAYLOAD_BYTES)),
            Some("tool_execution_end") => obj
                .get_mut("result")
                .is_some_and(|val| truncate_live_payload_value(val, MAX_LIVE_TOOL_PAYLOAD_BYTES)),
            Some("tool_execution_start") => obj
                .get_mut("args")
                .is_some_and(|val| truncate_live_payload_value(val, MAX_LIVE_TOOL_PAYLOAD_BYTES)),
            Some("message_end") => obj.get_mut("message").is_some_and(truncate_pi_live_message),
            _ => false,
        };

        if modified {
            FilterOutcome::Modified
        } else {
            FilterOutcome::PassThrough
        }
    }
}

enum FilterOutcome {
    PassThrough,
    Modified,
    Drop,
}

/// Runs an agent process with stdin/stdout filtered through `AgentProxy` (and `AgyAcpBridge` for ACP).
pub(crate) fn run_stdio_proxy(
    mut command: Command,
    protocol: AgentProtocol,
    launch_args: &[String],
    launch_env: &BTreeMap<String, String>,
) -> Result<()> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());

    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt as _;
        // SAFETY: `prctl(PR_SET_PDEATHSIG, SIGKILL)` is async-signal-safe and ensures the
        // remote agent dies if `stroll-remote` terminates unexpectedly.
        unsafe {
            command.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                Ok(())
            });
        }
    }

    let mut child = command.spawn().with_context(|| {
        format!(
            "Could not start {} in the remote login shell environment",
            command.get_program().to_string_lossy()
        )
    })?;

    let child_stdin = child.stdin.take().expect("piped child stdin");
    let child_stdout = child.stdout.take().expect("piped child stdout");
    let proxy = Arc::new(AgentProxy::new(protocol));
    let out = Arc::new(Mutex::new(BufWriter::new(io::stdout())));
    let bridge = (protocol == AgentProtocol::Acp).then(|| {
        let live_proxy = Arc::clone(&proxy);
        let live_out = Arc::clone(&out);
        Arc::new(AgyAcpBridge::new(
            launch_args,
            launch_env,
            Box::new(move |line| {
                if let Some(filtered) = live_proxy.filter_agent_line(line)
                    && let Ok(mut writer) = live_out.lock()
                {
                    _ = write_lf_line(&mut *writer, &filtered);
                }
            }),
        ))
    });

    let stdin_proxy = Arc::clone(&proxy);
    let stdin_bridge = bridge.clone();
    thread::Builder::new()
        .name("stroll-remote-agent-stdin".into())
        .spawn(move || {
            let mut input = BufReader::new(io::stdin().lock());
            let mut writer = BufWriter::new(child_stdin);
            let mut buf = Vec::with_capacity(4096);
            loop {
                buf.clear();
                match input.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let line_end = trimmed_eol_len(&buf);
                        if line_end > 0
                            && let Ok(text) = std::str::from_utf8(&buf[..line_end])
                        {
                            stdin_proxy.observe_client_line(text);
                            if let Some(bridge) = &stdin_bridge {
                                bridge.observe_client_line(text);
                            }
                        }
                        if writer.write_all(&buf).is_err() || writer.flush().is_err() {
                            break;
                        }
                    }
                }
            }
        })?;

    let mut reader = BufReader::new(child_stdout);
    let mut buf = Vec::with_capacity(8192);

    while let Some(line) = read_lf_record(&mut reader, &mut buf)? {
        if line.is_empty() {
            continue;
        }
        let lines = if let Some(bridge) = &bridge {
            bridge.process_agent_line(line)
        } else {
            vec![line]
        };
        for processed in lines {
            if let Some(filtered) = proxy.filter_agent_line(processed) {
                let write_res = out
                    .lock()
                    .map_err(|_| io::Error::other("stdout lock poisoned"))
                    .and_then(|mut writer| write_lf_line(&mut *writer, &filtered));
                if write_res.is_err() {
                    if let Some(bridge) = &bridge {
                        bridge.shutdown();
                    }
                    _ = child.kill();
                    _ = child.wait();
                    return Ok(());
                }
            }
        }
    }

    if let Some(bridge) = &bridge {
        bridge.shutdown();
    }

    let status = child.wait()?;
    ensure!(status.success(), "The agent process exited unsuccessfully");
    Ok(())
}

fn rpc_id_key(id: &Value) -> String {
    match id {
        Value::String(s) => format!("s:{s}"),
        Value::Number(n) => format!("n:{n}"),
        other => other.to_string(),
    }
}

fn has_non_empty_str(map: &Map<String, Value>, key: &str) -> bool {
    map.get(key)
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

fn trimmed_eol_len(buf: &[u8]) -> usize {
    let mut len = buf.len();
    if len > 0 && buf[len - 1] == b'\n' {
        len -= 1;
    }
    if len > 0 && buf[len - 1] == b'\r' {
        len -= 1;
    }
    len
}

fn read_lf_record(input: &mut impl BufRead, buf: &mut Vec<u8>) -> Result<Option<String>> {
    buf.clear();
    let bytes = input.read_until(b'\n', buf)?;
    if bytes == 0 {
        return Ok(None);
    }
    ensure!(
        buf.len() <= MAX_PROXY_LINE_BYTES,
        "Agent record exceeded size limit"
    );
    let end = trimmed_eol_len(buf);
    buf.truncate(end);
    match String::from_utf8(std::mem::take(buf)) {
        Ok(line) => Ok(Some(line)),
        Err(error) => {
            *buf = error.into_bytes();
            bail!("Agent emitted invalid UTF-8 on stdout");
        }
    }
}

fn write_lf_line(output: &mut impl Write, line: &str) -> io::Result<()> {
    output.write_all(line.as_bytes())?;
    output.write_all(b"\n")?;
    output.flush()
}

fn truncate_utf8_bytes(text: &str, max_bytes: usize) -> Option<String> {
    if text.len() <= max_bytes {
        return None;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let total_kb = (text.len() as f64 / 1024.0).max(0.1);
    Some(format!(
        "{}\n… ({total_kb:.1} KB truncated in remote transport)",
        &text[..end]
    ))
}

fn truncate_string_in_place(text: &mut String, max_bytes: usize) -> bool {
    if let Some(truncated) = truncate_utf8_bytes(text, max_bytes) {
        *text = truncated;
        true
    } else {
        false
    }
}

fn truncate_live_payload_value(value: &mut Value, max_bytes: usize) -> bool {
    match value {
        Value::String(text) => truncate_string_in_place(text, max_bytes),
        Value::Array(items) => {
            let mut changed = false;
            for item in items {
                changed |= truncate_live_payload_value(item, max_bytes);
            }
            changed
        }
        Value::Object(map) => {
            if map.get("type").and_then(Value::as_str) == Some("image")
                && map
                    .get("data")
                    .and_then(Value::as_str)
                    .is_some_and(|data| data.len() > max_bytes)
            {
                *value = json!({ "type": "text", "text": LIVE_IMAGE_OMITTED });
                return true;
            }
            let mut changed = false;
            for (_, v) in map.iter_mut() {
                changed |= truncate_live_payload_value(v, max_bytes);
            }
            changed
        }
        _ => false,
    }
}

fn strip_embedded_images_in_acp_content(value: &mut Value) -> bool {
    match value {
        Value::Object(map) => {
            if map.get("type").and_then(Value::as_str) == Some("image") {
                *value = json!({ "type": "text", "text": HISTORY_IMAGE_OMITTED });
                return true;
            }
            let mut changed = false;
            for (_, v) in map.iter_mut() {
                changed |= strip_embedded_images_in_acp_content(v);
            }
            changed
        }
        Value::Array(items) => {
            let mut changed = false;
            for item in items {
                changed |= strip_embedded_images_in_acp_content(item);
            }
            changed
        }
        _ => false,
    }
}

fn slim_summary_input(raw_input: &Value) -> Option<Value> {
    let map = raw_input.as_object()?;
    let mut out = Map::new();
    for &key in SUMMARY_INPUT_KEYS {
        let Some(val) = map.get(key) else {
            continue;
        };
        match val {
            Value::String(s) => {
                let mut cloned = s.clone();
                truncate_string_in_place(&mut cloned, MAX_HISTORY_SUMMARY_BYTES);
                out.insert(key.to_owned(), Value::String(cloned));
            }
            Value::Array(arr) if key == "paths" => {
                let items: Vec<Value> = arr
                    .iter()
                    .take(32)
                    .filter_map(|item| {
                        let mut s = item.as_str()?.to_owned();
                        truncate_string_in_place(&mut s, MAX_HISTORY_SUMMARY_BYTES);
                        Some(Value::String(s))
                    })
                    .collect();
                if !items.is_empty() {
                    out.insert(key.to_owned(), Value::Array(items));
                }
            }
            Value::Number(_) | Value::Bool(_) => {
                out.insert(key.to_owned(), val.clone());
            }
            _ => {}
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

fn extract_error_snippet(content: Option<&Value>, raw_output: Option<&Value>) -> Option<String> {
    fn from_value(value: &Value) -> Option<String> {
        match value {
            Value::String(s) => {
                let trimmed = s.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            }
            Value::Array(items) => {
                for item in items {
                    if let Some(found) = from_value(item) {
                        return Some(found);
                    }
                }
                None
            }
            Value::Object(map) => {
                for key in ["error", "message", "text", "output", "stderr", "content"] {
                    if let Some(inner) = map.get(key)
                        && let Some(found) = from_value(inner)
                    {
                        return Some(found);
                    }
                }
                None
            }
            _ => None,
        }
    }

    let mut snippet = content
        .and_then(from_value)
        .or_else(|| raw_output.and_then(from_value))?;
    truncate_string_in_place(&mut snippet, MAX_HISTORY_SUMMARY_BYTES);
    Some(snippet)
}

/// Returns `None` to drop empty intermediate `tool_call_update` chunks during history replay,
/// or `Some(modified)` otherwise.
fn slim_acp_history_tool_update(update: &mut Map<String, Value>, kind: &str) -> Option<bool> {
    let is_error = matches!(
        update.get("status").and_then(Value::as_str),
        Some("failed" | "error")
    );
    let error_snippet = if is_error {
        extract_error_snippet(update.get("content"), update.get("rawOutput"))
    } else {
        None
    };

    let mut modified = false;

    if update.remove("rawOutput").is_some() {
        modified = true;
    }
    if let Some(snippet) = error_snippet {
        update.insert("rawOutput".into(), Value::String(snippet));
        modified = true;
    }

    if let Some(content) = update.get_mut("content") {
        let kept_items = match content {
            Value::Array(items) => {
                let orig_len = items.len();
                items.retain(|item| {
                    matches!(
                        item.get("type").and_then(Value::as_str),
                        Some("session" | "terminal")
                    )
                });
                for item in items.iter_mut() {
                    modified |= truncate_live_payload_value(item, MAX_HISTORY_SUMMARY_BYTES);
                }
                if items.len() != orig_len {
                    modified = true;
                }
                !items.is_empty()
            }
            _ => false,
        };
        if !kept_items {
            update.remove("content");
            modified = true;
        }
    }

    if let Some(raw_input) = update.get("rawInput") {
        match slim_summary_input(raw_input) {
            Some(slimmed) => {
                if &slimmed != raw_input {
                    update.insert("rawInput".into(), slimmed);
                    modified = true;
                }
            }
            None => {
                update.remove("rawInput");
                modified = true;
            }
        }
    }

    if kind == "tool_call_update" {
        let has_locations = update
            .get("locations")
            .and_then(Value::as_array)
            .is_some_and(|locs| !locs.is_empty());
        let keeps_anything = has_non_empty_str(update, "title")
            || has_non_empty_str(update, "kind")
            || has_non_empty_str(update, "status")
            || has_locations
            || update.contains_key("content")
            || update.contains_key("rawInput")
            || update.contains_key("rawOutput")
            || has_non_empty_str(update, "cursorId")
            || has_non_empty_str(update, "messageId");
        if !keeps_anything {
            return None;
        }
    }

    Some(modified)
}

fn slim_acp_session_message_update(update: &mut Map<String, Value>) -> bool {
    let mut modified = false;
    if let Some(content) = update.get_mut("content") {
        modified |= strip_embedded_images_in_acp_content(content);
    }
    for (key, value) in update.iter_mut() {
        if key != "content" {
            modified |= truncate_live_payload_value(value, MAX_LIVE_TOOL_PAYLOAD_BYTES);
        }
    }
    modified
}

fn truncate_acp_live_tool_update(update: &mut Map<String, Value>) -> bool {
    let mut modified = false;
    for key in ["content", "rawOutput", "rawInput"] {
        if let Some(value) = update.get_mut(key) {
            modified |= truncate_live_payload_value(value, MAX_LIVE_TOOL_PAYLOAD_BYTES);
        }
    }
    modified
}

fn slim_pi_history_message(message: &mut Value) -> bool {
    let Some(obj) = message.as_object_mut() else {
        return false;
    };
    let role = obj
        .get("role")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    match role.as_deref() {
        Some("user") => obj
            .get_mut("content")
            .is_some_and(strip_embedded_images_in_pi_content),
        Some("assistant") => {
            let Some(blocks) = obj.get_mut("content").and_then(Value::as_array_mut) else {
                return false;
            };
            let mut modified = false;
            let orig_len = blocks.len();
            blocks.retain(|block| block.get("type").and_then(Value::as_str) != Some("thinking"));
            if blocks.len() != orig_len {
                modified = true;
            }
            for block in blocks.iter_mut() {
                let Some(block_obj) = block.as_object_mut() else {
                    continue;
                };
                if block_obj.get("type").and_then(Value::as_str) == Some("toolCall") {
                    if let Some(args) = block_obj.get("arguments") {
                        let slimmed = slim_summary_input(args).unwrap_or_else(|| json!({}));
                        if &slimmed != args {
                            block_obj.insert("arguments".into(), slimmed);
                            modified = true;
                        }
                    }
                } else {
                    modified |= strip_embedded_images_in_pi_content(block);
                }
            }
            modified
        }
        Some("toolResult") => {
            let is_error = obj.get("isError").and_then(Value::as_bool).unwrap_or(false);
            let Some(content) = obj.get_mut("content") else {
                return false;
            };
            if is_error {
                let mut modified = strip_embedded_images_in_pi_content(content);
                modified |= truncate_live_payload_value(content, MAX_HISTORY_SUMMARY_BYTES);
                modified
            } else if content.as_array().is_none_or(|a| !a.is_empty()) {
                *content = Value::Array(Vec::new());
                true
            } else {
                false
            }
        }
        Some("bashExecution") => {
            if let Some(Value::String(output)) = obj.get_mut("output")
                && !output.is_empty()
                && output != HISTORY_BASH_OMITTED
            {
                *output = HISTORY_BASH_OMITTED.to_owned();
                true
            } else {
                false
            }
        }
        Some(_) => {
            let mut modified = false;
            for (key, value) in obj.iter_mut() {
                if key != "role" {
                    modified |= truncate_live_payload_value(value, MAX_LIVE_TOOL_PAYLOAD_BYTES);
                }
            }
            modified
        }
        None => false,
    }
}

fn strip_embedded_images_in_pi_content(value: &mut Value) -> bool {
    match value {
        Value::Object(map) => {
            if map.get("type").and_then(Value::as_str) == Some("image") {
                *value = json!({ "type": "text", "text": HISTORY_IMAGE_OMITTED });
                return true;
            }
            let mut changed = false;
            for (_, v) in map.iter_mut() {
                changed |= strip_embedded_images_in_pi_content(v);
            }
            changed
        }
        Value::Array(items) => {
            let mut changed = false;
            for item in items {
                changed |= strip_embedded_images_in_pi_content(item);
            }
            changed
        }
        _ => false,
    }
}

fn truncate_pi_live_message(message: &mut Value) -> bool {
    let Some(obj) = message.as_object_mut() else {
        return false;
    };
    let role = obj
        .get("role")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    match role.as_deref() {
        Some("toolResult") => obj
            .get_mut("content")
            .is_some_and(|val| truncate_live_payload_value(val, MAX_LIVE_TOOL_PAYLOAD_BYTES)),
        Some("bashExecution") => {
            if let Some(Value::String(output)) = obj.get_mut("output") {
                truncate_string_in_place(output, MAX_LIVE_TOOL_PAYLOAD_BYTES)
            } else {
                false
            }
        }
        Some("assistant") => {
            let Some(blocks) = obj.get_mut("content").and_then(Value::as_array_mut) else {
                return false;
            };
            let mut modified = false;
            for block in blocks {
                if let Some(block_obj) = block.as_object_mut()
                    && block_obj.get("type").and_then(Value::as_str) == Some("toolCall")
                    && let Some(args) = block_obj.get_mut("arguments")
                {
                    modified |= truncate_live_payload_value(args, MAX_LIVE_TOOL_PAYLOAD_BYTES);
                }
            }
            modified
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acp_proxy_slims_history_replay_and_preserves_live_streaming() {
        let proxy = AgentProxy::new(AgentProtocol::Acp);

        // Start session/load for main session `s1`.
        proxy.observe_client_line(
            &json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "session/load",
                "params": { "sessionId": "s1", "cwd": "/repo", "mcpServers": [] }
            })
            .to_string(),
        );

        // 1. Plain thought chunk during replay is dropped.
        let thought = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s1",
                "update": {
                    "sessionUpdate": "agent_thought_chunk",
                    "content": { "type": "text", "text": "long internal reasoning" }
                }
            }
        })
        .to_string();
        assert!(proxy.filter_agent_line(thought).is_none());

        // 2. Thought chunk with cursorId preserves cursorId while stripping text.
        let thought_with_cursor = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s1",
                "update": {
                    "sessionUpdate": "agent_thought_chunk",
                    "cursorId": "cur-1",
                    "content": { "type": "text", "text": "secret reasoning" }
                }
            }
        })
        .to_string();
        let out_cursor: Value =
            serde_json::from_str(&proxy.filter_agent_line(thought_with_cursor).unwrap()).unwrap();
        assert_eq!(out_cursor["params"]["update"]["cursorId"], "cur-1");
        assert!(out_cursor["params"]["update"].get("content").is_none());

        // 3. Completed tool call during replay strips rawOutput, bulky content, and file-body rawInput.
        let huge_body = "x".repeat(40_000);
        let replay_tool = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s1",
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "tc-1",
                    "title": "Edit File",
                    "kind": "edit",
                    "status": "completed",
                    "locations": [{ "path": "src/lib.rs", "line": 12 }],
                    "rawInput": {
                        "path": "src/lib.rs",
                        "content": huge_body,
                        "oldText": "a",
                        "newText": "b"
                    },
                    "content": [
                        { "type": "diff", "path": "src/lib.rs", "oldText": "a", "newText": huge_body },
                        { "type": "session", "sessionId": "sub-1" }
                    ],
                    "rawOutput": huge_body
                }
            }
        })
        .to_string();
        let out_tool: Value =
            serde_json::from_str(&proxy.filter_agent_line(replay_tool).unwrap()).unwrap();
        let upd = &out_tool["params"]["update"];
        assert!(upd.get("rawOutput").is_none());
        assert_eq!(upd["rawInput"], json!({ "path": "src/lib.rs" }));
        assert_eq!(
            upd["content"],
            json!([{ "type": "session", "sessionId": "sub-1" }])
        );

        // 4. Empty intermediate tool_call_update during replay is dropped.
        let empty_tool_update = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s1",
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "tc-1",
                    "rawOutput": "giant chunk"
                }
            }
        })
        .to_string();
        assert!(proxy.filter_agent_line(empty_tool_update).is_none());

        // 5. Failed tool call during replay keeps <= 512 B error snippet.
        let long_err = "E".repeat(1200);
        let failed_tool = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s1",
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "tc-2",
                    "status": "failed",
                    "rawOutput": { "error": long_err }
                }
            }
        })
        .to_string();
        let out_failed: Value =
            serde_json::from_str(&proxy.filter_agent_line(failed_tool).unwrap()).unwrap();
        let snippet = out_failed["params"]["update"]["rawOutput"]
            .as_str()
            .unwrap();
        assert!(snippet.len() < 600);
        assert!(snippet.contains("truncated in remote transport"));

        // 6. User / agent message chunks keep text intact and omit images.
        let user_msg = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s1",
                "update": {
                    "sessionUpdate": "user_message_chunk",
                    "content": [
                        { "type": "text", "text": "look at this" },
                        { "type": "image", "data": "AAAA", "mimeType": "image/png" }
                    ]
                }
            }
        })
        .to_string();
        let out_user: Value =
            serde_json::from_str(&proxy.filter_agent_line(user_msg).unwrap()).unwrap();
        assert_eq!(
            out_user["params"]["update"]["content"][0]["text"],
            "look at this"
        );
        assert_eq!(
            out_user["params"]["update"]["content"][1]["text"],
            HISTORY_IMAGE_OMITTED
        );

        // 7. Subagent registered during replay is also slimmed.
        let sub_reg = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s1",
                "update": {
                    "sessionUpdate": "subagent_update",
                    "sessionId": "sub-1",
                    "state": "completed"
                }
            }
        })
        .to_string();
        assert!(proxy.filter_agent_line(sub_reg).is_some());
        let sub_thought = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sub-1",
                "update": {
                    "sessionUpdate": "agent_thought_chunk",
                    "content": { "type": "text", "text": "subagent thinking" }
                }
            }
        })
        .to_string();
        assert!(proxy.filter_agent_line(sub_thought).is_none());

        // Finish session/load -> replay state clears.
        let load_resp = json!({
            "jsonrpc": "2.0",
            "id": 10,
            "result": { "sessionId": "s1" }
        })
        .to_string();
        assert!(proxy.filter_agent_line(load_resp).is_some());

        // 8. Live streaming keeps thinking intact and truncates oversized tool output to ~16 KB.
        let live_thought = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s1",
                "update": {
                    "sessionUpdate": "agent_thought_chunk",
                    "content": { "type": "text", "text": "live reasoning" }
                }
            }
        })
        .to_string();
        assert!(proxy.filter_agent_line(live_thought.clone()).is_some());

        let live_tool = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s1",
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "tc-live",
                    "status": "completed",
                    "rawOutput": "Z".repeat(40_000)
                }
            }
        })
        .to_string();
        let out_live_tool: Value =
            serde_json::from_str(&proxy.filter_agent_line(live_tool).unwrap()).unwrap();
        let raw_out = out_live_tool["params"]["update"]["rawOutput"]
            .as_str()
            .unwrap();
        assert!(raw_out.len() < 17_000);
        assert!(raw_out.contains("truncated in remote transport"));

        // 9. _session/read also triggers replay slimming and cleans up on response.
        proxy.observe_client_line(
            &json!({
                "jsonrpc": "2.0",
                "id": "read-1",
                "method": "_session/read",
                "params": { "sessionId": "s-ro" }
            })
            .to_string(),
        );
        let ro_thought = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s-ro",
                "update": {
                    "sessionUpdate": "agent_thought_chunk",
                    "content": { "type": "text", "text": "read-only thinking" }
                }
            }
        })
        .to_string();
        assert!(proxy.filter_agent_line(ro_thought).is_none());
        let ro_resp = json!({
            "jsonrpc": "2.0",
            "id": "read-1",
            "result": {}
        })
        .to_string();
        assert!(proxy.filter_agent_line(ro_resp).is_some());
        assert!(!proxy.state.lock().unwrap().has_acp_replay());
    }

    #[test]
    fn pi_proxy_slims_get_messages_and_truncates_live_events() {
        let proxy = AgentProxy::new(AgentProtocol::PiRpc);
        proxy.observe_client_line(&json!({ "id": "req-1", "type": "get_messages" }).to_string());

        let huge_output = "O".repeat(40_000);
        let get_messages_resp = json!({
            "id": "req-1",
            "type": "response",
            "command": "get_messages",
            "success": true,
            "data": {
                "messages": [
                    {
                        "role": "user",
                        "content": [
                            { "type": "text", "text": "hello pi" },
                            { "type": "image", "data": "BBBB", "mimeType": "image/png" }
                        ]
                    },
                    {
                        "role": "assistant",
                        "content": [
                            { "type": "thinking", "thinking": "deep thoughts" },
                            { "type": "text", "text": "answer text" },
                            {
                                "type": "toolCall",
                                "id": "call-1",
                                "name": "write",
                                "arguments": { "path": "src/main.rs", "content": huge_output }
                            }
                        ]
                    },
                    {
                        "role": "toolResult",
                        "toolCallId": "call-1",
                        "isError": false,
                        "content": [{ "type": "text", "text": huge_output }]
                    },
                    {
                        "role": "toolResult",
                        "toolCallId": "call-2",
                        "isError": true,
                        "content": [{ "type": "text", "text": "F".repeat(1200) }]
                    },
                    {
                        "role": "bashExecution",
                        "command": "cargo test",
                        "output": huge_output,
                        "exitCode": 0,
                        "cancelled": false
                    }
                ]
            }
        })
        .to_string();

        let out: Value =
            serde_json::from_str(&proxy.filter_agent_line(get_messages_resp).unwrap()).unwrap();
        let msgs = out["data"]["messages"].as_array().unwrap();
        assert_eq!(msgs[0]["content"][0]["text"], "hello pi");
        assert_eq!(msgs[0]["content"][1]["text"], HISTORY_IMAGE_OMITTED);

        let assistant_blocks = msgs[1]["content"].as_array().unwrap();
        assert_eq!(assistant_blocks.len(), 2);
        assert_eq!(assistant_blocks[0]["type"], "text");
        assert_eq!(
            assistant_blocks[1]["arguments"],
            json!({ "path": "src/main.rs" })
        );

        assert_eq!(msgs[2]["content"], json!([]));
        let err_text = msgs[3]["content"][0]["text"].as_str().unwrap();
        assert!(err_text.len() < 600);
        assert!(err_text.contains("truncated in remote transport"));

        assert_eq!(msgs[4]["command"], "cargo test");
        assert_eq!(msgs[4]["output"], HISTORY_BASH_OMITTED);
        assert!(!proxy.state.lock().unwrap().has_pi_get_messages());

        // Live tool_execution_end truncates >16KB output while live thinking passes through.
        let live_thinking = json!({
            "type": "message_update",
            "assistantMessageEvent": { "type": "thinking_delta", "delta": "live thinking" }
        })
        .to_string();
        assert_eq!(
            proxy.filter_agent_line(live_thinking.clone()).as_deref(),
            Some(live_thinking.as_str())
        );

        let live_tool_end = json!({
            "type": "tool_execution_end",
            "toolCallId": "call-live",
            "toolName": "bash",
            "result": { "content": [{ "type": "text", "text": huge_output }] },
            "isError": false
        })
        .to_string();
        let out_live: Value =
            serde_json::from_str(&proxy.filter_agent_line(live_tool_end).unwrap()).unwrap();
        let text = out_live["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.len() < 17_000);
        assert!(text.contains("truncated in remote transport"));
    }

    #[test]
    fn truncate_utf8_bytes_respects_multibyte_boundaries() {
        let s = "你好世界🚀".repeat(5_000);
        let truncated = truncate_utf8_bytes(&s, MAX_LIVE_TOOL_PAYLOAD_BYTES).unwrap();
        assert!(truncated.contains("truncated in remote transport"));
    }

    #[test]
    fn agy_bridge_and_agent_proxy_pipeline_preserves_plan_and_slims_subagent_history() {
        use std::fs;
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();
        let data_dir = dir.path();
        let root_sid = "remote-root";
        let child_sid = "remote-child";
        let child_log = data_dir
            .join("brain")
            .join(child_sid)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        let root_log = data_dir
            .join("brain")
            .join(root_sid)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        fs::create_dir_all(child_log.parent().unwrap()).unwrap();
        fs::create_dir_all(root_log.parent().unwrap()).unwrap();

        let child_uri = url::Url::from_file_path(&child_log).unwrap();
        let root_lines = [
            json!({
                "step_index": 0,
                "type": "PLANNER_RESPONSE",
                "tool_calls": [{
                    "name": "invoke_subagent",
                    "args": { "Role": "\"Remote Worker\"" }
                }]
            }),
            json!({
                "step_index": 1,
                "type": "GENERIC",
                "status": "DONE",
                "content": format!("Created the following subagent:\n{{\"conversationId\": \"{child_sid}\", \"logAbsoluteUri\": \"{child_uri}\"}}")
            }),
        ];
        fs::write(
            &root_log,
            root_lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )
        .unwrap();

        let huge_output = "R".repeat(8_000);
        let child_lines = [
            json!({
                "step_index": 0,
                "type": "PLANNER_RESPONSE",
                "tool_calls": [{
                    "name": "read_file",
                    "args": { "Path": "\"/remote/src/main.rs\"" }
                }]
            }),
            json!({
                "step_index": 1,
                "type": "GENERIC",
                "status": "DONE",
                "content": format!("Created At: t\nCompleted At: t\n{huge_output}")
            }),
        ];
        fs::write(
            &child_log,
            child_lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )
        .unwrap();

        let launch_args = vec![
            "acp".to_owned(),
            "--app-data-dir".to_owned(),
            data_dir.to_string_lossy().into_owned(),
        ];
        let bridge = AgyAcpBridge::new(&launch_args, &BTreeMap::new(), Box::new(|_| {}));
        let proxy = AgentProxy::new(AgentProtocol::Acp);

        let init_req = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#;
        proxy.observe_client_line(init_req);
        bridge.observe_client_line(init_req);
        let init_resp = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": { "_meta": { "antigravity": { "tier": true } } },
                "agentInfo": { "name": "Antigravity ACP Server", "version": "1.6.1" }
            }
        })
        .to_string();
        for l in bridge.process_agent_line(init_resp) {
            _ = proxy.filter_agent_line(l);
        }

        let load_req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/load",
            "params": { "sessionId": root_sid }
        })
        .to_string();
        proxy.observe_client_line(&load_req);
        bridge.observe_client_line(&load_req);

        let steps_line = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": root_sid,
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "steps-remote-1",
                    "name": "update_steps",
                    "rawInput": { "steps": [{ "title": "Inspect remote", "status": "done" }] }
                }
            }
        })
        .to_string();
        let mut emitted = Vec::new();
        for l in bridge.process_agent_line(steps_line) {
            if let Some(filtered) = proxy.filter_agent_line(l) {
                emitted.push(serde_json::from_str::<Value>(&filtered).unwrap());
            }
        }
        let load_resp = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "result": { "sessionId": root_sid }
        })
        .to_string();
        for l in bridge.process_agent_line(load_resp) {
            if let Some(filtered) = proxy.filter_agent_line(l) {
                emitted.push(serde_json::from_str::<Value>(&filtered).unwrap());
            }
        }

        // Plan passes through intact.
        assert!(emitted.iter().any(|v| {
            v["params"]["update"]["sessionUpdate"] == "plan"
                && v["params"]["update"]["entries"][0]["status"] == "completed"
        }));
        // Subagent update registers child and passes through.
        assert!(emitted.iter().any(|v| {
            v["params"]["update"]["sessionUpdate"] == "subagent_update"
                && v["params"]["update"]["sessionId"] == child_sid
        }));
        // Child tool output is slimmed during replay by AgentProxy.
        let child_tool_upd = emitted
            .iter()
            .find(|v| {
                v["params"]["sessionId"] == child_sid
                    && v["params"]["update"]["sessionUpdate"] == "tool_call_update"
            })
            .expect("child tool_call_update should pass through");
        assert!(
            child_tool_upd["params"]["update"]
                .get("rawOutput")
                .is_none()
        );
        assert!(!proxy.state.lock().unwrap().has_acp_replay());
        bridge.shutdown();
    }
}

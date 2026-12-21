use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    thread,
    time::Duration,
};

use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value, json};

const MAX_SUPPRESSED_STEP_IDS: usize = 2048;
const MAX_SUBAGENT_NESTING_DEPTH: usize = 8;
const MAX_CHILD_TOOL_OUTPUT_BYTES: usize = 64 * 1024;
const ACTIVE_POLL_INTERVAL: Duration = Duration::from_millis(400);
const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(2000);
const DB_BUSY_TIMEOUT: Duration = Duration::from_millis(200);
const CREATED_SUBAGENT_MARKER: &str = "Created the following subagent:";

/// Resolves the Antigravity CLI data directory from launch arguments and environment.
pub(crate) fn resolve_agy_data_dir(
    args: &[String],
    env: Option<&BTreeMap<String, String>>,
) -> Option<PathBuf> {
    let mut gemini_dir = ".gemini".to_owned();
    let mut app_data_dir = "antigravity-cli".to_owned();

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if let Some(val) = match_flag_value(args, &mut i, arg, &["gemini-dir", "gemini_dir"]) {
            if !val.trim().is_empty() {
                gemini_dir = val.trim().to_owned();
            }
        } else if let Some(val) =
            match_flag_value(args, &mut i, arg, &["app-data-dir", "app_data_dir"])
            && !val.trim().is_empty()
        {
            app_data_dir = val.trim().to_owned();
        }
        i += 1;
    }

    let app_path = Path::new(&app_data_dir);
    if app_path.is_absolute() {
        return Some(app_path.to_path_buf());
    }

    let gemini_path = Path::new(&gemini_dir);
    if gemini_path.is_absolute() {
        return Some(gemini_path.join(app_path));
    }

    let home = lookup_home_dir(env)?;
    Some(home.join(gemini_path).join(app_path))
}

fn match_flag_value<'a>(
    args: &'a [String],
    idx: &mut usize,
    arg: &'a str,
    names: &[&str],
) -> Option<&'a str> {
    let stripped = arg.strip_prefix("--").or_else(|| arg.strip_prefix('-'))?;
    for &name in names {
        if stripped == name {
            if let Some(next) = args.get(*idx + 1) {
                *idx += 1;
                return Some(next.as_str());
            }
            return None;
        }
        if let Some(rest) = stripped.strip_prefix(name)
            && let Some(val) = rest.strip_prefix('=')
        {
            return Some(val);
        }
    }
    None
}

fn lookup_home_dir(env: Option<&BTreeMap<String, String>>) -> Option<PathBuf> {
    if let Some(map) = env {
        if let Some(home) = map.get("HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(home));
        }
        #[cfg(windows)]
        if let Some(profile) = map.get("USERPROFILE").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(profile));
        }
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(home));
    }
    #[cfg(windows)]
    if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(profile));
    }
    dirs::home_dir()
}

/// Returns `true` if an ACP `initialize` response identifies Antigravity's ACP server.
pub(crate) fn is_antigravity_init_response(response: &Value) -> bool {
    let Some(result) = response.get("result") else {
        return false;
    };
    let meta_flag = result
        .get("agentCapabilities")
        .and_then(|c| c.get("_meta"))
        .and_then(|m| m.get("antigravity"))
        .is_some_and(|v| !matches!(v, Value::Null | Value::Bool(false)));
    if meta_flag {
        return true;
    }
    result
        .get("agentInfo")
        .and_then(|i| i.get("name"))
        .and_then(Value::as_str)
        .is_some_and(|name| name.to_ascii_lowercase().contains("antigravity"))
}

/// Returns `true` when an ACP `tool_call` / `tool_call_update` payload represents `update_steps`.
pub(crate) fn is_update_steps_tool(update: &Value) -> bool {
    if update.get("name").and_then(Value::as_str) == Some("update_steps") {
        return true;
    }
    update.get("title").and_then(Value::as_str) == Some("Run update_steps")
        && update
            .get("rawInput")
            .or_else(|| update.get("args"))
            .and_then(|v| v.get("steps"))
            .is_some()
}

/// Parses Antigravity `update_steps` entries into normalized ACP `plan` entry JSON objects.
pub(crate) fn parse_update_steps_entries(update: &Value) -> Option<Vec<Value>> {
    let raw = update
        .get("rawInput")
        .or_else(|| update.get("args"))
        .and_then(|v| v.get("steps"))?;
    let owned_steps;
    let steps = match raw {
        Value::Array(arr) => arr.as_slice(),
        Value::String(s) => {
            owned_steps = serde_json::from_str::<Vec<Value>>(s).ok()?;
            owned_steps.as_slice()
        }
        _ => return None,
    };

    let mut out = Vec::with_capacity(steps.len());
    for step in steps {
        let Some(obj) = step.as_object() else {
            continue;
        };
        let content = obj
            .get("title")
            .or_else(|| obj.get("content"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(content) = content else {
            continue;
        };
        let status = normalize_step_status(
            obj.get("status")
                .and_then(Value::as_str)
                .unwrap_or("pending"),
        );
        out.push(json!({
            "content": content,
            "status": status,
        }));
    }
    Some(out)
}

/// Normalizes an Antigravity or ACP plan entry status string.
pub(crate) fn normalize_step_status(status: &str) -> &'static str {
    match status.trim().to_ascii_lowercase().as_str() {
        "done" | "completed" => "completed",
        "in_progress" => "in_progress",
        "skipped" => "skipped",
        "failed" => "failed",
        _ => "pending",
    }
}

fn format_plan_notification(session_id: &str, entries: Vec<Value>) -> String {
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": session_id,
            "update": {
                "sessionUpdate": "plan",
                "entries": entries,
            }
        }
    })
    .to_string()
}

fn format_session_update(session_id: &str, update: Value) -> String {
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": session_id,
            "update": update,
        }
    })
    .to_string()
}

fn rpc_id_key(id: &Value) -> String {
    match id {
        Value::String(s) => format!("s:{s}"),
        Value::Number(n) => format!("n:{n}"),
        other => other.to_string(),
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum SubagentWireState {
    Unknown,
    Running,
    Idle { stop_reason: Option<String> },
}

impl SubagentWireState {
    fn is_running(&self) -> bool {
        matches!(self, Self::Running)
    }

    fn to_json(&self) -> Value {
        match self {
            Self::Unknown => json!({ "state": "unknown" }),
            Self::Running => json!({ "state": "running" }),
            Self::Idle {
                stop_reason: Some(reason),
            } => json!({
                "state": "idle",
                "stopReason": reason,
            }),
            Self::Idle { stop_reason: None } => json!({ "state": "idle" }),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SubagentSnapshot {
    title: Option<String>,
    description: Option<String>,
    cwd: Option<String>,
    state: SubagentWireState,
}

#[derive(Clone, Debug)]
struct DbSummaryRow {
    conversation_id: String,
    parent_conversation_id: String,
    agent_name: String,
    title: String,
    status: String,
    killed: bool,
    not_fully_idle: bool,
}

impl DbSummaryRow {
    fn wire_state(&self) -> SubagentWireState {
        if self.killed {
            return SubagentWireState::Idle {
                stop_reason: Some("cancelled".into()),
            };
        }
        if self.status == "CASCADE_RUN_STATUS_RUNNING" || self.not_fully_idle {
            return SubagentWireState::Running;
        }
        if self.status == "CASCADE_RUN_STATUS_IDLE" {
            return SubagentWireState::Idle {
                stop_reason: Some("end_turn".into()),
            };
        }
        SubagentWireState::Unknown
    }
}

#[derive(Clone, Debug, Default)]
struct SubagentMeta {
    role: Option<String>,
    type_name: Option<String>,
    log_path: Option<PathBuf>,
    cwd: Option<String>,
    killed_by_parent: bool,
}

#[derive(Clone, Debug)]
struct PendingTranscriptTool {
    tool_call_id: String,
    name: String,
    role: Option<String>,
    type_name: Option<String>,
    killed_ids: Vec<String>,
    skipped: bool,
}

#[derive(Clone, Debug)]
struct TranscriptCursor {
    path: PathBuf,
    offset: u64,
    pending_tools: VecDeque<PendingTranscriptTool>,
    last_model: Option<String>,
    inferred_state: SubagentWireState,
    last_plan_entries: Option<Vec<Value>>,
    emitted_msg_steps: HashSet<u64>,
    discovered_meta: HashMap<String, SubagentMeta>,
}

impl TranscriptCursor {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            offset: 0,
            pending_tools: VecDeque::new(),
            last_model: None,
            inferred_state: SubagentWireState::Unknown,
            last_plan_entries: None,
            emitted_msg_steps: HashSet::new(),
            discovered_meta: HashMap::new(),
        }
    }

    fn read_new_lines(&mut self) -> Vec<String> {
        let Ok(mut file) = File::open(&self.path) else {
            return Vec::new();
        };
        let Ok(meta) = file.metadata() else {
            return Vec::new();
        };
        let len = meta.len();
        if len < self.offset {
            // File was truncated or replaced; re-read from start.
            self.offset = 0;
            self.pending_tools.clear();
            self.last_model = None;
            self.emitted_msg_steps.clear();
        }
        if len == self.offset {
            return Vec::new();
        }
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return Vec::new();
        }
        let mut buf = Vec::new();
        if file.read_to_end(&mut buf).is_err() {
            return Vec::new();
        }
        let Some(last_nl) = buf.iter().rposition(|&b| b == b'\n') else {
            // Wait until the trailing line is newline-terminated.
            return Vec::new();
        };
        let complete = &buf[..=last_nl];
        self.offset += complete.len() as u64;

        let mut lines = Vec::new();
        for slice in complete.split(|&b| b == b'\n') {
            let trimmed = slice.strip_suffix(b"\r").unwrap_or(slice);
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(text) = std::str::from_utf8(trimmed) {
                lines.push(text.to_owned());
            }
        }
        lines
    }
}

struct RootTracking {
    root_sid: String,
    parent_cursor: TranscriptCursor,
    child_cursors: HashMap<String, TranscriptCursor>,
    child_parents: HashMap<String, String>,
    child_order: Vec<String>,
    last_emitted_children: HashMap<String, SubagentSnapshot>,
    killed_ids: HashSet<String>,
    active_prompts: usize,
    loading: bool,
    replay_emitted_plan: bool,
    replay_subagent_queue: VecDeque<String>,
    replay_emitted_children: HashSet<String>,
    buffered_parent_messages: Vec<(u64, String, String)>,
}

impl RootTracking {
    fn new(root_sid: String, data_dir: &Path) -> Self {
        let parent_path = default_transcript_path(data_dir, &root_sid);
        Self {
            root_sid,
            parent_cursor: TranscriptCursor::new(parent_path),
            child_cursors: HashMap::new(),
            child_parents: HashMap::new(),
            child_order: Vec::new(),
            last_emitted_children: HashMap::new(),
            killed_ids: HashSet::new(),
            active_prompts: 0,
            loading: false,
            replay_emitted_plan: false,
            replay_subagent_queue: VecDeque::new(),
            replay_emitted_children: HashSet::new(),
            buffered_parent_messages: Vec::new(),
        }
    }

    fn has_running_child(&self) -> bool {
        self.last_emitted_children
            .values()
            .any(|snap| snap.state.is_running())
    }
}

enum PendingClientReq {
    Initialize,
    NewSession,
    LoadSession(String),
    Prompt(String),
    CloseSession(String),
}

struct SuppressedStepIds {
    set: HashSet<String>,
    order: VecDeque<String>,
}

impl SuppressedStepIds {
    fn new() -> Self {
        Self {
            set: HashSet::new(),
            order: VecDeque::new(),
        }
    }

    fn insert(&mut self, id: String) {
        if self.set.insert(id.clone()) {
            self.order.push_back(id);
            while self.order.len() > MAX_SUPPRESSED_STEP_IDS {
                if let Some(oldest) = self.order.pop_front() {
                    self.set.remove(&oldest);
                }
            }
        }
    }

    fn contains(&self, id: &str) -> bool {
        self.set.contains(id)
    }
}

struct BridgeState {
    data_dir: Option<PathBuf>,
    active: bool,
    stopped: bool,
    poll_now: bool,
    pending_reqs: HashMap<String, PendingClientReq>,
    suppressed_step_ids: SuppressedStepIds,
    roots: HashMap<String, RootTracking>,
}

impl BridgeState {
    fn new(data_dir: Option<PathBuf>) -> Self {
        Self {
            data_dir,
            active: false,
            stopped: false,
            poll_now: false,
            pending_reqs: HashMap::new(),
            suppressed_step_ids: SuppressedStepIds::new(),
            roots: HashMap::new(),
        }
    }

    fn any_busy(&self) -> bool {
        self.roots
            .values()
            .any(|root| root.active_prompts > 0 || root.has_running_child())
    }

    fn has_live_roots(&self) -> bool {
        self.roots.values().any(|root| !root.loading)
    }
}

type LiveLineCallback = Arc<dyn Fn(String) + Send + Sync>;

/// Co-located Antigravity ACP bridge translating `update_steps` into `plan` notifications
/// and synthesizing read-only ACP `subagent_update` / subagent `session/update` notifications
/// from Antigravity's `conversation_summaries.db` and `transcript.jsonl` logs.
pub(crate) struct AgyAcpBridge {
    shared: Arc<(Mutex<BridgeState>, Condvar)>,
    on_live_line: LiveLineCallback,
    poller: Mutex<Option<thread::JoinHandle<()>>>,
}

impl AgyAcpBridge {
    pub(crate) fn new(
        args: &[String],
        env: &BTreeMap<String, String>,
        on_live_line: Box<dyn Fn(String) + Send + Sync>,
    ) -> Self {
        let data_dir = resolve_agy_data_dir(args, Some(env));
        Self {
            shared: Arc::new((Mutex::new(BridgeState::new(data_dir)), Condvar::new())),
            on_live_line: Arc::from(on_live_line),
            poller: Mutex::new(None),
        }
    }

    #[cfg(test)]
    fn new_with_data_dir(
        data_dir: PathBuf,
        on_live_line: Box<dyn Fn(String) + Send + Sync>,
    ) -> Self {
        Self {
            shared: Arc::new((Mutex::new(BridgeState::new(Some(data_dir))), Condvar::new())),
            on_live_line: Arc::from(on_live_line),
            poller: Mutex::new(None),
        }
    }

    /// Inspects an outgoing client JSON-RPC line to track RPC lifecycles and session state.
    pub(crate) fn observe_client_line(&self, line: &str) {
        if !line.contains("\"initialize\"")
            && !line.contains("\"session/new\"")
            && !line.contains("\"session/load\"")
            && !line.contains("\"session/resume\"")
            && !line.contains("\"_session/read\"")
            && !line.contains("\"session/prompt\"")
            && !line.contains("\"session/close\"")
        {
            return;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let Some(obj) = value.as_object() else {
            return;
        };
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            return;
        };
        let Some(id_val) = obj.get("id").filter(|v| !v.is_null()) else {
            return;
        };
        let id_key = rpc_id_key(id_val);
        let session_id = obj
            .get("params")
            .and_then(|p| p.get("sessionId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let (lock, cvar) = &*self.shared;
        let mut state = lock.lock().unwrap();
        match method {
            "initialize" => {
                state
                    .pending_reqs
                    .insert(id_key, PendingClientReq::Initialize);
            }
            "session/new" => {
                state
                    .pending_reqs
                    .insert(id_key, PendingClientReq::NewSession);
            }
            "session/load" | "session/resume" | "_session/read" => {
                if let Some(sid) = session_id {
                    state
                        .pending_reqs
                        .insert(id_key, PendingClientReq::LoadSession(sid.clone()));
                    if state.active
                        && let Some(data_dir) = state.data_dir.clone()
                    {
                        prepare_replay_for_root(&mut state, &data_dir, &sid);
                    }
                }
            }
            "session/prompt" => {
                if let Some(sid) = session_id {
                    state
                        .pending_reqs
                        .insert(id_key, PendingClientReq::Prompt(sid.clone()));
                    if state.active
                        && let Some(root) = state.roots.get_mut(&sid)
                    {
                        root.active_prompts += 1;
                        state.poll_now = true;
                        cvar.notify_one();
                    }
                }
            }
            "session/close" => {
                if let Some(sid) = session_id {
                    state
                        .pending_reqs
                        .insert(id_key, PendingClientReq::CloseSession(sid.clone()));
                    state.roots.remove(&sid);
                    cvar.notify_one();
                }
            }
            _ => {}
        }
    }

    /// Transforms an incoming agent JSON-RPC line, returning zero, one, or multiple lines.
    pub(crate) fn process_agent_line(&self, line: String) -> Vec<String> {
        let maybe_interesting = line.contains("\"session/update\"") || line.contains("\"id\"");
        if !maybe_interesting {
            return vec![line];
        }
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            return vec![line];
        };
        let Some(obj) = value.as_object() else {
            return vec![line];
        };

        let method = obj.get("method").and_then(Value::as_str);
        if method.is_none()
            && let Some(id_val) = obj.get("id").filter(|v| !v.is_null())
        {
            return self.handle_response(rpc_id_key(id_val), &value, line);
        }

        if method == Some("session/update") {
            return self.handle_session_update_notification(&value, line);
        }

        vec![line]
    }

    fn handle_response(&self, id_key: String, value: &Value, line: String) -> Vec<String> {
        let mut should_start_poller = false;
        let mut prefix_lines = Vec::new();
        let mut wake_poller = false;

        {
            let (lock, cvar) = &*self.shared;
            let mut state = lock.lock().unwrap();
            let Some(req) = state.pending_reqs.remove(&id_key) else {
                return vec![line];
            };
            match req {
                PendingClientReq::Initialize => {
                    if is_antigravity_init_response(value) && state.data_dir.is_some() {
                        state.active = true;
                        should_start_poller = true;
                    }
                }
                PendingClientReq::NewSession => {
                    if state.active
                        && let Some(data_dir) = state.data_dir.clone()
                        && let Some(sid) = value
                            .get("result")
                            .and_then(|r| r.get("sessionId"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    {
                        state
                            .roots
                            .insert(sid.to_owned(), RootTracking::new(sid.to_owned(), &data_dir));
                        state.poll_now = true;
                        wake_poller = true;
                    }
                }
                PendingClientReq::LoadSession(sid) => {
                    if state.active
                        && value.get("error").is_none()
                        && let Some(data_dir) = state.data_dir.clone()
                    {
                        if !state.roots.contains_key(&sid) {
                            prepare_replay_for_root(&mut state, &data_dir, &sid);
                        }
                        if let Some(root) = state.roots.get_mut(&sid) {
                            prefix_lines = sync_root_and_collect(root, &data_dir, true);
                            root.loading = false;
                            root.replay_subagent_queue.clear();
                            root.replay_emitted_children.clear();
                        }
                        wake_poller = true;
                    } else if let Some(root) = state.roots.get_mut(&sid) {
                        root.loading = false;
                    }
                }
                PendingClientReq::Prompt(sid) => {
                    if state.active
                        && let Some(data_dir) = state.data_dir.clone()
                        && let Some(root) = state.roots.get_mut(&sid)
                    {
                        root.active_prompts = root.active_prompts.saturating_sub(1);
                        prefix_lines = sync_root_and_collect(root, &data_dir, false);
                        wake_poller = true;
                    }
                }
                PendingClientReq::CloseSession(sid) => {
                    state.roots.remove(&sid);
                    wake_poller = true;
                }
            }
            if wake_poller {
                cvar.notify_one();
            }
        }

        if should_start_poller {
            self.ensure_poller_started();
        }

        if prefix_lines.is_empty() {
            vec![line]
        } else {
            prefix_lines.push(line);
            prefix_lines
        }
    }

    fn handle_session_update_notification(&self, value: &Value, line: String) -> Vec<String> {
        let Some(params) = value.get("params").and_then(Value::as_object) else {
            return vec![line];
        };
        let sid = params
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let update = params.get("update").unwrap_or(value);
        let Some(kind) = update.get("sessionUpdate").and_then(Value::as_str) else {
            return vec![line];
        };

        let (lock, cvar) = &*self.shared;
        let mut state = lock.lock().unwrap();
        if !state.active {
            return vec![line];
        }

        let Some(sid) = sid else {
            return vec![line];
        };

        if matches!(kind, "tool_call" | "tool_call_update") {
            let tool_call_id = update
                .get("toolCallId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let is_steps = is_update_steps_tool(update)
                || tool_call_id.is_some_and(|id| state.suppressed_step_ids.contains(id));

            if is_steps {
                if let Some(id) = tool_call_id {
                    state.suppressed_step_ids.insert(id.to_owned());
                }
                if let Some(entries) = parse_update_steps_entries(update) {
                    if let Some(root) = state.roots.get_mut(sid)
                        && root.loading
                    {
                        root.replay_emitted_plan = true;
                    }
                    return vec![format_plan_notification(sid, entries)];
                }
                return Vec::new();
            }

            let tool_name = update.get("name").and_then(Value::as_str);
            if tool_name == Some("invoke_subagent") {
                if let Some(root) = state.roots.get_mut(sid)
                    && root.loading
                {
                    if kind == "tool_call" {
                        let requested_role = update
                            .get("rawInput")
                            .or_else(|| update.get("args"))
                            .and_then(|v| v.get("Role"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        if let Some(child_sid) = pop_matching_replay_child(root, requested_role)
                            && let Some(snap) = root.last_emitted_children.get(&child_sid)
                        {
                            let parent_of_child = root
                                .child_parents
                                .get(&child_sid)
                                .cloned()
                                .unwrap_or_else(|| sid.to_owned());
                            let update_line =
                                format_subagent_update(&parent_of_child, &child_sid, snap);
                            root.replay_emitted_children.insert(child_sid);
                            return vec![line, update_line];
                        }
                    }
                } else {
                    state.poll_now = true;
                    cvar.notify_one();
                }
            } else if matches!(tool_name, Some("send_message" | "manage_subagents")) {
                state.poll_now = true;
                cvar.notify_one();
            }
        } else if kind == "plan"
            && let Some(root) = state.roots.get_mut(sid)
            && root.loading
        {
            root.replay_emitted_plan = true;
        }

        vec![line]
    }

    fn ensure_poller_started(&self) {
        let mut guard = self.poller.lock().unwrap();
        if guard.is_some() {
            return;
        }
        let shared = Arc::clone(&self.shared);
        let on_live_line = Arc::clone(&self.on_live_line);
        let handle = thread::Builder::new()
            .name("agy-acp-bridge".into())
            .spawn(move || poller_loop(shared, on_live_line))
            .ok();
        *guard = handle;
    }

    /// Stops and joins the background polling thread cleanly.
    pub(crate) fn shutdown(&self) {
        {
            let (lock, cvar) = &*self.shared;
            let mut state = lock.lock().unwrap();
            if state.stopped {
                return;
            }
            state.stopped = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.poller.lock().unwrap().take() {
            _ = handle.join();
        }
    }
}

impl Drop for AgyAcpBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn poller_loop(shared: Arc<(Mutex<BridgeState>, Condvar)>, on_live_line: LiveLineCallback) {
    let (lock, cvar) = &*shared;
    loop {
        let emitted = {
            let mut state = lock.lock().unwrap();
            if state.stopped {
                return;
            }
            if !state.active || !state.has_live_roots() {
                state = cvar.wait(state).unwrap();
                if state.stopped {
                    return;
                }
                continue;
            }
            if state.poll_now {
                state.poll_now = false;
            } else {
                let timeout = if state.any_busy() {
                    ACTIVE_POLL_INTERVAL
                } else {
                    IDLE_POLL_INTERVAL
                };
                let (guard, _wait_result) = cvar.wait_timeout(state, timeout).unwrap();
                state = guard;
                if state.stopped {
                    return;
                }
                state.poll_now = false;
            }
            let Some(data_dir) = state.data_dir.clone() else {
                continue;
            };
            let mut out = Vec::new();
            for root in state.roots.values_mut() {
                if root.loading {
                    continue;
                }
                out.extend(sync_root_and_collect(root, &data_dir, false));
            }
            out
        };

        for line in emitted {
            on_live_line(line);
        }
    }
}

fn prepare_replay_for_root(state: &mut BridgeState, data_dir: &Path, root_sid: &str) {
    let mut root = RootTracking::new(root_sid.to_owned(), data_dir);
    root.loading = true;
    root.replay_emitted_plan = false;
    // Pre-scan parent transcript + DB to know the chronological list of subagents and their
    // titles before replay notifications stream by.
    let db_rows = query_descendant_summaries(data_dir, root_sid);
    let _ = scan_parent_transcript(&mut root, data_dir, false);
    merge_db_rows(&mut root, &db_rows, data_dir);
    // Walk discovered children once to gather any nested grandchildren order for DB merging,
    // without consuming child cursors yet (they flush in `LoadSession` response).
    for child_sid in root.child_order.clone() {
        let snap = build_subagent_snapshot(&root, &child_sid, &db_rows);
        root.last_emitted_children.insert(child_sid.clone(), snap);
        if root.child_parents.get(&child_sid).map(String::as_str) == Some(root_sid) {
            root.replay_subagent_queue.push_back(child_sid);
        }
    }
    state.roots.insert(root_sid.to_owned(), root);
}

fn pop_matching_replay_child(
    root: &mut RootTracking,
    requested_role: Option<&str>,
) -> Option<String> {
    if let Some(role) = requested_role {
        let pos = root.replay_subagent_queue.iter().position(|cid| {
            root.parent_cursor
                .discovered_meta
                .get(cid)
                .and_then(|m| m.role.as_deref())
                == Some(role)
        });
        if let Some(idx) = pos {
            return root.replay_subagent_queue.remove(idx);
        }
    }
    root.replay_subagent_queue.pop_front()
}

fn sync_root_and_collect(
    root: &mut RootTracking,
    data_dir: &Path,
    is_replay_flush: bool,
) -> Vec<String> {
    let mut emitted = Vec::new();
    let db_rows = query_descendant_summaries(data_dir, &root.root_sid);

    // 1. Advance parent transcript cursor (discovers children, kill commands, and subagent replies).
    let parent_messages = scan_parent_transcript(root, data_dir, true);

    // 2. Merge DB rows (adds any children missing from transcript and supplies authoritative state).
    merge_db_rows(root, &db_rows, data_dir);

    // 3. Emit `subagent_update` for all known children BEFORE any child `session/update`s.
    //    Also process child transcripts to discover grandchildren and emit child updates.
    let mut idx = 0;
    while idx < root.child_order.len() {
        let child_sid = root.child_order[idx].clone();
        let parent_sid = root
            .child_parents
            .get(&child_sid)
            .cloned()
            .unwrap_or_else(|| root.root_sid.clone());

        // Advance child transcript cursor first so its inferred state & grandchildren are fresh.
        let child_updates = scan_child_transcript(root, data_dir, &child_sid, &parent_sid);
        merge_db_rows(root, &db_rows, data_dir);

        let snap = build_subagent_snapshot(root, &child_sid, &db_rows);
        let was_known = root.last_emitted_children.contains_key(&child_sid);
        let is_idle_now = matches!(snap.state, SubagentWireState::Idle { .. });
        let needs_subagent_update = if is_replay_flush {
            !root.replay_emitted_children.contains(&child_sid)
                || root.last_emitted_children.get(&child_sid) != Some(&snap)
        } else {
            root.last_emitted_children.get(&child_sid) != Some(&snap)
        };
        if is_replay_flush {
            if needs_subagent_update {
                emitted.push(format_subagent_update(&parent_sid, &child_sid, &snap));
                root.last_emitted_children.insert(child_sid.clone(), snap);
                root.replay_emitted_children.insert(child_sid.clone());
            }
            emitted.extend(child_updates);
        } else if !was_known && is_idle_now && !child_updates.is_empty() {
            let running_snap = SubagentSnapshot {
                title: snap.title.clone(),
                description: snap.description.clone(),
                cwd: snap.cwd.clone(),
                state: SubagentWireState::Running,
            };
            emitted.push(format_subagent_update(
                &parent_sid,
                &child_sid,
                &running_snap,
            ));
            emitted.extend(child_updates);
            emitted.push(format_subagent_update(&parent_sid, &child_sid, &snap));
            root.last_emitted_children.insert(child_sid.clone(), snap);
        } else if was_known && is_idle_now {
            emitted.extend(child_updates);
            if needs_subagent_update {
                emitted.push(format_subagent_update(&parent_sid, &child_sid, &snap));
                root.last_emitted_children.insert(child_sid.clone(), snap);
            }
        } else {
            if needs_subagent_update {
                emitted.push(format_subagent_update(&parent_sid, &child_sid, &snap));
                root.last_emitted_children.insert(child_sid.clone(), snap);
            }
            emitted.extend(child_updates);
        }
        idx += 1;
    }

    // 4. Emit any newly discovered parent `session_message`s from known child subagents.
    emitted.extend(parent_messages);

    // 5. On replay flush, ensure latest parent `plan` is emitted if replay didn't emit one.
    if is_replay_flush
        && !root.replay_emitted_plan
        && let Some(entries) = root.parent_cursor.last_plan_entries.clone()
    {
        emitted.push(format_plan_notification(&root.root_sid, entries));
        root.replay_emitted_plan = true;
    }

    emitted
}

fn scan_parent_transcript(
    root: &mut RootTracking,
    data_dir: &Path,
    emit_session_messages: bool,
) -> Vec<String> {
    let lines = root.parent_cursor.read_new_lines();
    let mut parent_msgs = Vec::new();
    let root_sid = root.root_sid.clone();

    for line in lines {
        let Ok(entry) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let entry_type = entry.get("type").and_then(Value::as_str).unwrap_or("");
        let step_index = entry.get("step_index").and_then(Value::as_u64).unwrap_or(0);

        match entry_type {
            "PLANNER_RESPONSE" => {
                if let Some(tool_calls) = entry.get("tool_calls").and_then(Value::as_array) {
                    for (k, tc) in tool_calls.iter().enumerate() {
                        let name = tc.get("name").and_then(Value::as_str).unwrap_or("");
                        let decoded_args = tc
                            .get("args")
                            .map(decode_transcript_tool_args)
                            .unwrap_or(Value::Null);
                        if name == "update_steps" {
                            if let Some(entries) = parse_update_steps_entries(
                                &json!({ "name": "update_steps", "rawInput": decoded_args }),
                            ) {
                                root.parent_cursor.last_plan_entries = Some(entries);
                            }
                        }
                        let role = (name == "invoke_subagent")
                            .then(|| non_empty_str(&decoded_args, "Role"))
                            .flatten();
                        let type_name = (name == "invoke_subagent")
                            .then(|| non_empty_str(&decoded_args, "TypeName"))
                            .flatten();
                        let killed_ids = if name == "manage_subagents"
                            && decoded_args.get("Action").and_then(Value::as_str) == Some("kill")
                        {
                            extract_string_array(&decoded_args, "ConversationIds")
                        } else {
                            Vec::new()
                        };
                        root.parent_cursor
                            .pending_tools
                            .push_back(PendingTranscriptTool {
                                tool_call_id: format!("agy-p-{step_index}-{k}"),
                                name: name.to_owned(),
                                role,
                                type_name,
                                killed_ids,
                                skipped: false,
                            });
                    }
                }
            }
            "GENERIC" => {
                let pending = root.parent_cursor.pending_tools.pop_front();
                let content = entry.get("content").and_then(Value::as_str).unwrap_or("");
                if let Some(tool) = pending.as_ref()
                    && !tool.killed_ids.is_empty()
                {
                    for kid in &tool.killed_ids {
                        root.killed_ids.insert(kid.clone());
                        if let Some(meta) = root.parent_cursor.discovered_meta.get_mut(kid) {
                            meta.killed_by_parent = true;
                        }
                    }
                }
                if let Some((child_sid, log_path, cwd)) = parse_subagent_creation_output(content) {
                    let meta = root
                        .parent_cursor
                        .discovered_meta
                        .entry(child_sid.clone())
                        .or_default();
                    if let Some(tool) = pending {
                        if meta.role.is_none() {
                            meta.role = tool.role;
                        }
                        if meta.type_name.is_none() {
                            meta.type_name = tool.type_name;
                        }
                    }
                    if meta.log_path.is_none() {
                        meta.log_path = log_path;
                    }
                    if meta.cwd.is_none() {
                        meta.cwd = cwd;
                    }
                    let cursor_path = meta
                        .log_path
                        .clone()
                        .unwrap_or_else(|| default_transcript_path(data_dir, &child_sid));
                    register_child(root, &child_sid, &root_sid, cursor_path);
                }
            }
            "SYSTEM_MESSAGE" => {
                let content = entry.get("content").and_then(Value::as_str).unwrap_or("");
                if let Some((sender, body)) = parse_system_message(content)
                    && sender != "system"
                {
                    if emit_session_messages {
                        if root.child_parents.contains_key(&sender)
                            && root.parent_cursor.emitted_msg_steps.insert(step_index)
                        {
                            parent_msgs.push(format_session_update(
                                &root_sid,
                                json!({
                                    "sessionUpdate": "session_message",
                                    "messageId": format!("agy-msg-{root_sid}-{step_index}"),
                                    "senderSessionId": sender,
                                    "recipientSessionId": root_sid,
                                    "content": {
                                        "type": "text",
                                        "text": body,
                                    }
                                }),
                            ));
                        }
                    } else {
                        root.buffered_parent_messages
                            .push((step_index, sender, body));
                    }
                }
            }
            _ => {}
        }
    }

    if emit_session_messages {
        let buffered = std::mem::take(&mut root.buffered_parent_messages);
        let mut flushed_buf = Vec::new();
        for (step_index, sender, body) in buffered {
            if root.child_parents.contains_key(&sender)
                && root.parent_cursor.emitted_msg_steps.insert(step_index)
            {
                flushed_buf.push(format_session_update(
                    &root_sid,
                    json!({
                        "sessionUpdate": "session_message",
                        "messageId": format!("agy-msg-{root_sid}-{step_index}"),
                        "senderSessionId": sender,
                        "recipientSessionId": root_sid,
                        "content": {
                            "type": "text",
                            "text": body,
                        }
                    }),
                ));
            }
        }
        flushed_buf.extend(parent_msgs);
        return flushed_buf;
    }

    parent_msgs
}

fn scan_child_transcript(
    root: &mut RootTracking,
    data_dir: &Path,
    child_sid: &str,
    parent_sid: &str,
) -> Vec<String> {
    let lines = match root.child_cursors.get_mut(child_sid) {
        Some(cursor) => cursor.read_new_lines(),
        None => return Vec::new(),
    };
    if lines.is_empty() {
        return Vec::new();
    }

    let mut emitted = Vec::new();
    let mut newly_discovered: Vec<(
        String,
        PathBuf,
        Option<String>,
        Option<String>,
        Option<String>,
    )> = Vec::new();
    let mut killed_grandchildren = Vec::new();

    if let Some(cursor) = root.child_cursors.get_mut(child_sid) {
        for line in lines {
            let Ok(entry) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let entry_type = entry.get("type").and_then(Value::as_str).unwrap_or("");
            let status_str = entry.get("status").and_then(Value::as_str).unwrap_or("");
            let step_index = entry.get("step_index").and_then(Value::as_u64).unwrap_or(0);

            match entry_type {
                "SYSTEM_MESSAGE" => {
                    cursor.inferred_state = SubagentWireState::Running;
                    let content = entry.get("content").and_then(Value::as_str).unwrap_or("");
                    if let Some((sender, body)) = parse_system_message(content)
                        && sender != "system"
                        && cursor.emitted_msg_steps.insert(step_index)
                    {
                        emitted.push(format_session_update(
                            child_sid,
                            json!({
                                "sessionUpdate": "session_message",
                                "messageId": format!("agy-msg-{child_sid}-{step_index}"),
                                "senderSessionId": sender,
                                "recipientSessionId": child_sid,
                                "content": {
                                    "type": "text",
                                    "text": body,
                                }
                            }),
                        ));
                    }
                }
                "PLANNER_RESPONSE" => {
                    if let Some(model) = non_empty_str(&entry, "model")
                        && cursor.last_model.as_deref() != Some(model.as_str())
                    {
                        cursor.last_model = Some(model.clone());
                        emitted.push(format_session_update(
                            child_sid,
                            json!({
                                "sessionUpdate": "config_option_update",
                                "configOptions": [{
                                    "id": "model",
                                    "category": "model",
                                    "currentValue": model,
                                }]
                            }),
                        ));
                    }

                    if let Some(thinking) = entry
                        .get("thinking")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        emitted.push(format_session_update(
                            child_sid,
                            json!({
                                "sessionUpdate": "agent_thought_chunk",
                                "content": {
                                    "type": "text",
                                    "text": thinking,
                                }
                            }),
                        ));
                    }

                    let tool_calls = entry.get("tool_calls").and_then(Value::as_array);
                    let has_tools = tool_calls.is_some_and(|t| !t.is_empty());
                    if let Some(tcs) = tool_calls {
                        for (k, tc) in tcs.iter().enumerate() {
                            let name = tc.get("name").and_then(Value::as_str).unwrap_or("tool");
                            let decoded_args = tc
                                .get("args")
                                .map(decode_transcript_tool_args)
                                .unwrap_or(Value::Null);
                            let tool_call_id = format!("agy-{child_sid}-{step_index}-{k}");

                            if name == "update_steps" {
                                if let Some(entries) = parse_update_steps_entries(
                                    &json!({ "name": "update_steps", "rawInput": decoded_args }),
                                ) {
                                    cursor.last_plan_entries = Some(entries.clone());
                                    emitted.push(format_plan_notification(child_sid, entries));
                                }
                                cursor.pending_tools.push_back(PendingTranscriptTool {
                                    tool_call_id,
                                    name: name.to_owned(),
                                    role: None,
                                    type_name: None,
                                    killed_ids: Vec::new(),
                                    skipped: true,
                                });
                                continue;
                            }

                            let role = (name == "invoke_subagent")
                                .then(|| non_empty_str(&decoded_args, "Role"))
                                .flatten();
                            let type_name = (name == "invoke_subagent")
                                .then(|| non_empty_str(&decoded_args, "TypeName"))
                                .flatten();
                            let killed_ids = if name == "manage_subagents"
                                && decoded_args.get("Action").and_then(Value::as_str)
                                    == Some("kill")
                            {
                                extract_string_array(&decoded_args, "ConversationIds")
                            } else {
                                Vec::new()
                            };

                            let mut tc_update = json!({
                                "sessionUpdate": "tool_call",
                                "toolCallId": tool_call_id,
                                "name": name,
                                "title": format_tool_title(name, &decoded_args),
                                "kind": infer_tool_kind(name),
                                "status": "in_progress",
                                "rawInput": decoded_args,
                            });
                            if let Some(locs) = extract_tool_locations(&decoded_args)
                                && let Some(map) = tc_update.as_object_mut()
                            {
                                map.insert("locations".into(), locs);
                            }
                            emitted.push(format_session_update(child_sid, tc_update));

                            cursor.pending_tools.push_back(PendingTranscriptTool {
                                tool_call_id,
                                name: name.to_owned(),
                                role,
                                type_name,
                                killed_ids,
                                skipped: false,
                            });
                        }
                    }

                    if let Some(text) = entry
                        .get("content")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        emitted.push(format_session_update(
                            child_sid,
                            json!({
                                "sessionUpdate": "agent_message_chunk",
                                "content": {
                                    "type": "text",
                                    "text": text,
                                }
                            }),
                        ));
                    }

                    let input_tokens = entry.get("input_tokens").and_then(Value::as_u64);
                    let output_tokens = entry.get("output_tokens").and_then(Value::as_u64);
                    let cache_read = entry.get("cache_read_tokens").and_then(Value::as_u64);
                    if input_tokens.is_some() || output_tokens.is_some() || cache_read.is_some() {
                        let inp = input_tokens.unwrap_or(0);
                        let out = output_tokens.unwrap_or(0);
                        let cached = cache_read.unwrap_or(0);
                        emitted.push(format_session_update(
                            child_sid,
                            json!({
                                "sessionUpdate": "usage_update",
                                "inputTokens": inp,
                                "outputTokens": out,
                                "cachedReadTokens": cached,
                                "used": inp.saturating_add(cached),
                            }),
                        ));
                    }

                    cursor.inferred_state = if has_tools || status_str != "DONE" {
                        SubagentWireState::Running
                    } else {
                        SubagentWireState::Idle {
                            stop_reason: Some("end_turn".into()),
                        }
                    };
                }
                "GENERIC" => {
                    cursor.inferred_state = SubagentWireState::Running;
                    let content = entry.get("content").and_then(Value::as_str).unwrap_or("");
                    let pending = cursor.pending_tools.pop_front();

                    if let Some(tool) = pending.as_ref()
                        && !tool.killed_ids.is_empty()
                    {
                        killed_grandchildren.extend(tool.killed_ids.iter().cloned());
                    }
                    if let Some((grandchild_sid, log_path, cwd)) =
                        parse_subagent_creation_output(content)
                    {
                        let role = pending.as_ref().and_then(|t| t.role.clone());
                        let type_name = pending.as_ref().and_then(|t| t.type_name.clone());
                        let path = log_path
                            .unwrap_or_else(|| default_transcript_path(data_dir, &grandchild_sid));
                        newly_discovered.push((grandchild_sid, path, cwd, role, type_name));
                    }

                    if let Some(tool) = pending
                        && !tool.skipped
                    {
                        let mapped_status = match status_str {
                            "ERROR" | "FAILED" => "failed",
                            "RUNNING" => "in_progress",
                            _ => "completed",
                        };
                        let cleaned = strip_generic_timestamps(content);
                        let output_text = truncate_utf8(cleaned, MAX_CHILD_TOOL_OUTPUT_BYTES);
                        emitted.push(format_session_update(
                            child_sid,
                            json!({
                                "sessionUpdate": "tool_call_update",
                                "toolCallId": tool.tool_call_id,
                                "name": tool.name,
                                "status": mapped_status,
                                "rawOutput": output_text,
                            }),
                        ));
                    }
                }
                "ERROR_MESSAGE" => {
                    let content = entry
                        .get("content")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if let Some(msg) = content {
                        emitted.push(format_session_update(
                            child_sid,
                            json!({
                                "sessionUpdate": "notice",
                                "description": msg,
                                "severity": "error",
                            }),
                        ));
                    }
                }
                _ => {}
            }
        }
    }

    for kid in killed_grandchildren {
        root.killed_ids.insert(kid.clone());
        if let Some(meta) = root.parent_cursor.discovered_meta.get_mut(&kid) {
            meta.killed_by_parent = true;
        }
    }

    for (grandchild_sid, path, cwd, role, type_name) in newly_discovered {
        let meta = root
            .parent_cursor
            .discovered_meta
            .entry(grandchild_sid.clone())
            .or_default();
        if meta.role.is_none() {
            meta.role = role;
        }
        if meta.type_name.is_none() {
            meta.type_name = type_name;
        }
        if meta.cwd.is_none() {
            meta.cwd = cwd;
        }
        if meta.log_path.is_none() {
            meta.log_path = Some(path.clone());
        }
        register_child(root, &grandchild_sid, child_sid, path);
    }

    let _ = parent_sid;
    emitted
}

fn register_child(
    root: &mut RootTracking,
    child_sid: &str,
    parent_sid: &str,
    cursor_path: PathBuf,
) {
    if !root.child_parents.contains_key(child_sid) {
        root.child_parents
            .insert(child_sid.to_owned(), parent_sid.to_owned());
        root.child_order.push(child_sid.to_owned());
    }
    root.child_cursors
        .entry(child_sid.to_owned())
        .or_insert_with(|| TranscriptCursor::new(cursor_path));
}

fn merge_db_rows(root: &mut RootTracking, db_rows: &[DbSummaryRow], data_dir: &Path) {
    for row in db_rows {
        let cursor_path = root
            .parent_cursor
            .discovered_meta
            .get(&row.conversation_id)
            .and_then(|m| m.log_path.clone())
            .unwrap_or_else(|| default_transcript_path(data_dir, &row.conversation_id));
        register_child(
            root,
            &row.conversation_id,
            &row.parent_conversation_id,
            cursor_path,
        );
    }
}

fn build_subagent_snapshot(
    root: &RootTracking,
    child_sid: &str,
    db_rows: &[DbSummaryRow],
) -> SubagentSnapshot {
    let meta = root.parent_cursor.discovered_meta.get(child_sid);
    let db_row = db_rows.iter().find(|r| r.conversation_id == child_sid);

    let role = meta
        .and_then(|m| m.role.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let type_name = meta
        .and_then(|m| m.type_name.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let agent_name = db_row
        .map(|r| r.agent_name.trim())
        .filter(|s| !s.is_empty());
    let db_title = db_row.map(|r| r.title.trim()).filter(|s| !s.is_empty());

    let title = role
        .or(agent_name)
        .or(type_name)
        .or(db_title)
        .unwrap_or(child_sid)
        .to_owned();

    let description = type_name
        .or(agent_name)
        .filter(|d| *d != title)
        .map(ToOwned::to_owned);

    let cwd = meta.and_then(|m| m.cwd.clone());

    let db_state = db_row.map(DbSummaryRow::wire_state);
    let state = match db_state {
        Some(s) if s != SubagentWireState::Unknown => s,
        _ => {
            if root.killed_ids.contains(child_sid) || meta.is_some_and(|m| m.killed_by_parent) {
                SubagentWireState::Idle {
                    stop_reason: Some("cancelled".into()),
                }
            } else {
                root.child_cursors
                    .get(child_sid)
                    .map(|c| c.inferred_state.clone())
                    .unwrap_or(SubagentWireState::Unknown)
            }
        }
    };

    SubagentSnapshot {
        title: Some(title),
        description,
        cwd,
        state,
    }
}

fn format_subagent_update(parent_sid: &str, child_sid: &str, snap: &SubagentSnapshot) -> String {
    let mut update = json!({
        "sessionUpdate": "subagent_update",
        "sessionId": child_sid,
        "capabilities": {
            "cancel": false,
            "prompt": false,
        },
        "state": snap.state.to_json(),
    });
    if let Some(obj) = update.as_object_mut() {
        if let Some(title) = &snap.title {
            obj.insert("title".into(), Value::String(title.clone()));
        }
        if let Some(desc) = &snap.description {
            obj.insert("description".into(), Value::String(desc.clone()));
        }
        if let Some(cwd) = &snap.cwd {
            obj.insert("cwd".into(), Value::String(cwd.clone()));
        }
    }
    format_session_update(parent_sid, update)
}

fn default_transcript_path(data_dir: &Path, sid: &str) -> PathBuf {
    data_dir
        .join("brain")
        .join(sid)
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl")
}

fn query_descendant_summaries(data_dir: &Path, root_sid: &str) -> Vec<DbSummaryRow> {
    let db_path = data_dir.join("conversation_summaries.db");
    if !db_path.is_file() {
        return Vec::new();
    }
    let Ok(conn) = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return Vec::new();
    };
    _ = conn.busy_timeout(DB_BUSY_TIMEOUT);

    let sql = "
        WITH RECURSIVE descendants(conversation_id, parent_conversation_id, agent_name, title, status, killed, not_fully_idle, last_modified_time, rel_depth) AS (
            SELECT conversation_id, parent_conversation_id, agent_name, title, status, killed, not_fully_idle, last_modified_time, 1
            FROM conversation_summaries
            WHERE parent_conversation_id = ?1
            UNION ALL
            SELECT s.conversation_id, s.parent_conversation_id, s.agent_name, s.title, s.status, s.killed, s.not_fully_idle, s.last_modified_time, d.rel_depth + 1
            FROM conversation_summaries s
            JOIN descendants d ON s.parent_conversation_id = d.conversation_id
            WHERE d.rel_depth < ?2
        )
        SELECT conversation_id, parent_conversation_id, agent_name, title, status, killed, not_fully_idle
        FROM descendants
        ORDER BY rel_depth ASC, last_modified_time ASC, conversation_id ASC
    ";

    let Ok(mut stmt) = conn.prepare(sql) else {
        return Vec::new();
    };
    let rows = stmt.query_map(
        rusqlite::params![root_sid, MAX_SUBAGENT_NESTING_DEPTH as i64],
        |row| {
            let killed: i64 = row.get(5).unwrap_or(0);
            let not_fully_idle: i64 = row.get(6).unwrap_or(0);
            Ok(DbSummaryRow {
                conversation_id: row.get::<_, String>(0).unwrap_or_default(),
                parent_conversation_id: row.get::<_, String>(1).unwrap_or_default(),
                agent_name: row.get::<_, String>(2).unwrap_or_default(),
                title: row.get::<_, String>(3).unwrap_or_default(),
                status: row.get::<_, String>(4).unwrap_or_default(),
                killed: killed != 0,
                not_fully_idle: not_fully_idle != 0,
            })
        },
    );
    let Ok(rows) = rows else {
        return Vec::new();
    };
    rows.filter_map(Result::ok)
        .filter(|r| !r.conversation_id.is_empty())
        .collect()
}

/// Decodes Antigravity `transcript.jsonl` tool call args where each object value is often a
/// JSON-encoded string (e.g. `{"Path": "\"/foo\"", "EndLine": "120"}`).
pub(crate) fn decode_transcript_tool_args(raw_args: &Value) -> Value {
    let Some(obj) = raw_args.as_object() else {
        return raw_args.clone();
    };
    let mut out = Map::with_capacity(obj.len());
    for (k, v) in obj {
        let decoded = match v {
            Value::String(s) => serde_json::from_str::<Value>(s).unwrap_or_else(|_| v.clone()),
            other => other.clone(),
        };
        out.insert(k.clone(), decoded);
    }
    Value::Object(out)
}

fn strip_generic_timestamps(content: &str) -> &str {
    let mut rest = content;
    for prefix in ["Created At:", "Completed At:"] {
        if rest.starts_with(prefix) {
            if let Some(nl) = rest.find('\n') {
                rest = &rest[nl + 1..];
            } else {
                return "";
            }
        }
    }
    rest
}

fn parse_subagent_creation_output(
    content: &str,
) -> Option<(String, Option<PathBuf>, Option<String>)> {
    let idx = content.find(CREATED_SUBAGENT_MARKER)?;
    let after = &content[idx + CREATED_SUBAGENT_MARKER.len()..];
    let start = after.find('{')?;
    let json_slice = extract_balanced_json_object(&after[start..])?;
    let parsed: Value = serde_json::from_str(json_slice).ok()?;
    let sid = non_empty_str(&parsed, "conversationId")?;
    let log_path = non_empty_str(&parsed, "logAbsoluteUri").and_then(|uri| {
        if let Ok(url) = url::Url::parse(&uri) {
            url.to_file_path().ok()
        } else {
            Some(PathBuf::from(uri))
        }
    });
    let cwd = parsed
        .get("workspaceUris")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_str)
        .and_then(|uri| {
            if let Ok(url) = url::Url::parse(uri) {
                url.to_file_path()
                    .ok()
                    .map(|p| p.to_string_lossy().into_owned())
            } else {
                Some(uri.to_owned())
            }
        });
    Some((sid, log_path, cwd))
}

fn extract_balanced_json_object(s: &str) -> Option<&str> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (i, ch) in s.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&s[..=i]);
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_system_message(content: &str) -> Option<(String, String)> {
    let marker = "[Message]";
    let start = content.find(marker)?;
    let line = &content[start + marker.len()..];
    let sender_idx = line.find("sender=")?;
    let after_sender = &line[sender_idx + "sender=".len()..];
    let sender_end = after_sender
        .find(|c: char| c.is_whitespace())
        .unwrap_or(after_sender.len());
    let sender = after_sender[..sender_end].trim();
    if sender.is_empty() {
        return None;
    }

    let content_idx = line.find("content=")?;
    let mut body = &line[content_idx + "content=".len()..];
    if let Some(end_tag) = body.rfind("</SYSTEM_MESSAGE>") {
        body = &body[..end_tag];
    }
    let body = body.trim();
    if body.is_empty() {
        return None;
    }
    Some((sender.to_owned(), body.to_owned()))
}

fn non_empty_str(val: &Value, key: &str) -> Option<String> {
    val.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn extract_string_array(val: &Value, key: &str) -> Vec<String> {
    val.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn infer_tool_kind(name: &str) -> &'static str {
    match name {
        "read_file" => "read",
        "edit_file" | "write_file" => "edit",
        "run_command" => "execute",
        "search_web" => "search",
        _ => "other",
    }
}

fn format_tool_title(name: &str, args: &Value) -> String {
    match name {
        "read_file" | "edit_file" | "write_file" => {
            if let Some(path) = non_empty_str(args, "Path").or_else(|| non_empty_str(args, "path"))
            {
                let label = Path::new(&path)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&path);
                let verb = match name {
                    "read_file" => "File",
                    "edit_file" => "Edit",
                    _ => "Write",
                };
                return format!("{verb} {label}");
            }
        }
        "run_command" => {
            if let Some(summary) = non_empty_str(args, "toolSummary") {
                return summary;
            }
            if let Some(cmd) = non_empty_str(args, "CommandLine") {
                return truncate_utf8(&cmd, 80);
            }
        }
        "search_web" => {
            if let Some(query) = non_empty_str(args, "query") {
                return format!("Search {}", truncate_utf8(&query, 64));
            }
        }
        _ => {}
    }
    format!("Run {name}")
}

fn extract_tool_locations(args: &Value) -> Option<Value> {
    let path = non_empty_str(args, "Path").or_else(|| non_empty_str(args, "path"))?;
    let mut loc = json!({ "path": path });
    if let Some(line) = args
        .get("StartLine")
        .and_then(Value::as_u64)
        .filter(|l| *l > 0)
        && let Some(obj) = loc.as_object_mut()
    {
        obj.insert("line".into(), json!(line));
    }
    Some(json!([loc]))
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn write_test_db(data_dir: &Path) -> Connection {
        let db_path = data_dir.join("conversation_summaries.db");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                preview TEXT NOT NULL DEFAULT '',
                step_count INTEGER NOT NULL DEFAULT 0,
                last_modified_time TEXT NOT NULL DEFAULT '',
                workspace_uris TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT '',
                source TEXT NOT NULL DEFAULT '',
                project_id TEXT NOT NULL DEFAULT '',
                agent_name TEXT NOT NULL DEFAULT '',
                parent_conversation_id TEXT NOT NULL DEFAULT '',
                nesting_depth INTEGER NOT NULL DEFAULT 0,
                battle_id TEXT NOT NULL DEFAULT '',
                winning_conversation_id TEXT NOT NULL DEFAULT '',
                not_fully_idle INTEGER NOT NULL DEFAULT 0,
                killed INTEGER NOT NULL DEFAULT 0,
                last_user_input_time TEXT NOT NULL DEFAULT '',
                last_user_input_step_index INTEGER NOT NULL DEFAULT -1,
                app_data_dir TEXT NOT NULL DEFAULT '',
                raw_summary BLOB,
                group_id TEXT NOT NULL DEFAULT ''
            );",
        )
        .unwrap();
        conn
    }

    fn write_transcript(data_dir: &Path, sid: &str, lines: &[Value]) -> PathBuf {
        let path = default_transcript_path(data_dir, sid);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut content = String::new();
        for l in lines {
            content.push_str(&l.to_string());
            content.push('\n');
        }
        fs::write(&path, content).unwrap();
        path
    }

    fn append_transcript(path: &Path, line: &Value) {
        use std::io::Write;
        let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
        writeln!(file, "{}", line).unwrap();
        file.flush().unwrap();
    }

    fn agy_init_response(id: u64) -> String {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "_meta": { "antigravity": { "tier": true } }
                },
                "agentInfo": { "name": "Antigravity ACP Server", "version": "1.6.1" }
            }
        })
        .to_string()
    }

    #[test]
    fn resolve_agy_data_dir_handles_flags_and_defaults() {
        let mut env = BTreeMap::new();
        env.insert("HOME".into(), "/home/tester".into());

        assert_eq!(
            resolve_agy_data_dir(&["acp".into()], Some(&env)),
            Some(PathBuf::from("/home/tester/.gemini/antigravity-cli"))
        );
        assert_eq!(
            resolve_agy_data_dir(
                &[
                    "acp".into(),
                    "--gemini-dir".into(),
                    ".mygem".into(),
                    "--app_data_dir=custom-cli".into(),
                ],
                Some(&env)
            ),
            Some(PathBuf::from("/home/tester/.mygem/custom-cli"))
        );
        assert_eq!(
            resolve_agy_data_dir(&["acp".into(), "--gemini-dir=/opt/gem".into()], Some(&env)),
            Some(PathBuf::from("/opt/gem/antigravity-cli"))
        );
        assert_eq!(
            resolve_agy_data_dir(
                &[
                    "acp".into(),
                    "--app-data-dir".into(),
                    "/tmp/agy-data".into()
                ],
                Some(&env)
            ),
            Some(PathBuf::from("/tmp/agy-data"))
        );
    }

    #[test]
    fn update_steps_is_converted_to_plan_and_followup_suppressed() {
        let dir = TempDir::new().unwrap();
        let bridge = AgyAcpBridge::new_with_data_dir(dir.path().to_path_buf(), Box::new(|_| {}));

        bridge.observe_client_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
        bridge.process_agent_line(agy_init_response(1));

        let step_call = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "root-1",
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "call-steps-1",
                    "name": "update_steps",
                    "title": "Run update_steps",
                    "status": "completed",
                    "rawInput": {
                        "steps": [
                            { "title": "First", "status": "done" },
                            { "title": "Second", "status": "in_progress" },
                            { "title": "Third", "status": "pending" },
                            { "title": "Fourth", "status": "skipped" },
                            { "title": "Fifth", "status": "failed" }
                        ]
                    }
                }
            }
        })
        .to_string();
        let out = bridge.process_agent_line(step_call);
        assert_eq!(out.len(), 1);
        let parsed: Value = serde_json::from_str(&out[0]).unwrap();
        assert_eq!(parsed["params"]["sessionId"], "root-1");
        assert_eq!(parsed["params"]["update"]["sessionUpdate"], "plan");
        let entries = parsed["params"]["update"]["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 5);
        assert_eq!(
            entries[0],
            json!({"content": "First", "status": "completed"})
        );
        assert_eq!(
            entries[1],
            json!({"content": "Second", "status": "in_progress"})
        );
        assert_eq!(entries[2], json!({"content": "Third", "status": "pending"}));
        assert_eq!(
            entries[3],
            json!({"content": "Fourth", "status": "skipped"})
        );
        assert_eq!(entries[4], json!({"content": "Fifth", "status": "failed"}));

        let followup = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "root-1",
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "call-steps-1",
                    "status": "completed"
                }
            }
        })
        .to_string();
        assert!(bridge.process_agent_line(followup).is_empty());
        bridge.shutdown();
    }

    #[test]
    fn non_antigravity_server_remains_passive() {
        let dir = TempDir::new().unwrap();
        let bridge = AgyAcpBridge::new_with_data_dir(dir.path().to_path_buf(), Box::new(|_| {}));
        bridge.observe_client_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
        bridge.process_agent_line(
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": {
                    "protocolVersion": 1,
                    "agentInfo": { "name": "codex-acp", "version": "0.1" }
                }
            })
            .to_string(),
        );
        let raw = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s1",
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "t1",
                    "name": "update_steps",
                    "rawInput": { "steps": [{ "title": "Keep me", "status": "pending" }] }
                }
            }
        })
        .to_string();
        assert_eq!(bridge.process_agent_line(raw.clone()), vec![raw]);
        bridge.shutdown();
    }

    #[test]
    fn replay_emits_chronological_subagents_grandchildren_messages_and_child_updates() {
        let dir = TempDir::new().unwrap();
        let data_dir = dir.path();
        let conn = write_test_db(data_dir);
        let root_sid = "root-1";
        let child_sid = "child-1";
        let grand_sid = "grand-1";

        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, parent_conversation_id, agent_name, title, status, killed, not_fully_idle, nesting_depth, last_modified_time)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, 1, '2026-12-21T01:00:00Z')",
            rusqlite::params![child_sid, root_sid, "researcher", "", "CASCADE_RUN_STATUS_IDLE"],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, parent_conversation_id, agent_name, title, status, killed, not_fully_idle, nesting_depth, last_modified_time)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, 2, '2026-12-21T01:01:00Z')",
            rusqlite::params![grand_sid, child_sid, "checker", "Check detail", "CASCADE_RUN_STATUS_IDLE"],
        )
        .unwrap();

        let child_log = default_transcript_path(data_dir, child_sid);
        let grand_log = default_transcript_path(data_dir, grand_sid);
        let child_uri = url::Url::from_file_path(&child_log).unwrap();
        let grand_uri = url::Url::from_file_path(&grand_log).unwrap();

        write_transcript(
            data_dir,
            root_sid,
            &[
                json!({
                    "step_index": 1,
                    "type": "PLANNER_RESPONSE",
                    "tool_calls": [{
                        "name": "invoke_subagent",
                        "args": { "Role": "\"Code Researcher\"", "TypeName": "\"research\"" }
                    }]
                }),
                json!({
                    "step_index": 2,
                    "type": "GENERIC",
                    "status": "DONE",
                    "content": format!("Created At: t1\nCompleted At: t2\nCreated the following subagent:\n{{\n  \"conversationId\": \"{child_sid}\",\n  \"logAbsoluteUri\": \"{child_uri}\",\n  \"workspaceUris\": [\"file:///repo\"]\n}}")
                }),
                json!({
                    "step_index": 3,
                    "type": "SYSTEM_MESSAGE",
                    "content": "<SYSTEM_MESSAGE>\n[Message] timestamp=t sender=system priority=LOW content=ignore notice\n</SYSTEM_MESSAGE>"
                }),
                json!({
                    "step_index": 4,
                    "type": "SYSTEM_MESSAGE",
                    "content": format!("<SYSTEM_MESSAGE>\n[Message] timestamp=t sender={child_sid} priority=HIGH content=Research finished.\n</SYSTEM_MESSAGE>")
                }),
            ],
        );

        write_transcript(
            data_dir,
            child_sid,
            &[
                json!({
                    "step_index": 0,
                    "type": "SYSTEM_MESSAGE",
                    "content": format!("<SYSTEM_MESSAGE>\n[Message] timestamp=t sender={root_sid} priority=HIGH content=Inspect src/lib.rs\n</SYSTEM_MESSAGE>")
                }),
                json!({
                    "step_index": 1,
                    "type": "PLANNER_RESPONSE",
                    "model": "gemini-4-neon-high",
                    "thinking": "Let me read it.",
                    "input_tokens": 100,
                    "output_tokens": 20,
                    "cache_read_tokens": 50,
                    "tool_calls": [
                        {
                            "name": "update_steps",
                            "args": { "steps": "[{\"title\":\"Read file\",\"status\":\"done\"}]" }
                        },
                        {
                            "name": "read_file",
                            "args": { "Path": "\"/repo/src/lib.rs\"", "StartLine": "1" }
                        },
                        {
                            "name": "invoke_subagent",
                            "args": { "Role": "\"Detail Checker\"", "TypeName": "\"research\"" }
                        }
                    ]
                }),
                json!({
                    "step_index": 2,
                    "type": "GENERIC",
                    "status": "DONE",
                    "content": "Created At: t\nCompleted At: t\nOK"
                }),
                json!({
                    "step_index": 3,
                    "type": "GENERIC",
                    "status": "DONE",
                    "content": "Created At: t\nCompleted At: t\npub fn hello() {}"
                }),
                json!({
                    "step_index": 4,
                    "type": "GENERIC",
                    "status": "DONE",
                    "content": format!("Created At: t\nCompleted At: t\nCreated the following subagent:\n{{\n  \"conversationId\": \"{grand_sid}\",\n  \"logAbsoluteUri\": \"{grand_uri}\"\n}}")
                }),
            ],
        );

        write_transcript(
            data_dir,
            grand_sid,
            &[json!({
                "step_index": 0,
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "content": "All good."
            })],
        );

        let bridge = AgyAcpBridge::new_with_data_dir(data_dir.to_path_buf(), Box::new(|_| {}));
        bridge.observe_client_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
        bridge.process_agent_line(agy_init_response(1));

        bridge.observe_client_line(
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "session/load",
                "params": { "sessionId": root_sid }
            })
            .to_string(),
        );

        let invoke_line = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": root_sid,
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "inv-1",
                    "name": "invoke_subagent",
                    "rawInput": { "Role": "Code Researcher" }
                }
            }
        })
        .to_string();
        let inv_out = bridge.process_agent_line(invoke_line);
        assert_eq!(inv_out.len(), 2);
        let sub_upd: Value = serde_json::from_str(&inv_out[1]).unwrap();
        assert_eq!(sub_upd["params"]["sessionId"], root_sid);
        assert_eq!(
            sub_upd["params"]["update"]["sessionUpdate"],
            "subagent_update"
        );
        assert_eq!(sub_upd["params"]["update"]["sessionId"], child_sid);
        assert_eq!(sub_upd["params"]["update"]["title"], "Code Researcher");
        assert_eq!(sub_upd["params"]["update"]["cwd"], "/repo");
        assert_eq!(
            sub_upd["params"]["update"]["capabilities"],
            json!({"cancel": false, "prompt": false})
        );

        let load_resp = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "result": { "sessionId": root_sid }
        })
        .to_string();
        let flushed = bridge.process_agent_line(load_resp);
        assert!(flushed.last().unwrap().contains("\"id\":2"));

        let parsed: Vec<Value> = flushed
            .iter()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();

        // Child updates include session_message from parent, model config, thought, plan, decoded tool_call + stripped output, usage.
        assert!(parsed.iter().any(|v| {
            v["params"]["sessionId"] == child_sid
                && v["params"]["update"]["sessionUpdate"] == "session_message"
                && v["params"]["update"]["senderSessionId"] == root_sid
        }));
        assert!(parsed.iter().any(|v| {
            v["params"]["sessionId"] == child_sid
                && v["params"]["update"]["sessionUpdate"] == "config_option_update"
        }));
        assert!(parsed.iter().any(|v| {
            v["params"]["sessionId"] == child_sid
                && v["params"]["update"]["sessionUpdate"] == "agent_thought_chunk"
        }));
        assert!(parsed.iter().any(|v| {
            v["params"]["sessionId"] == child_sid
                && v["params"]["update"]["sessionUpdate"] == "plan"
                && v["params"]["update"]["entries"][0]["status"] == "completed"
        }));
        assert!(parsed.iter().any(|v| {
            v["params"]["sessionId"] == child_sid
                && v["params"]["update"]["sessionUpdate"] == "tool_call"
                && v["params"]["update"]["rawInput"]["Path"] == "/repo/src/lib.rs"
                && v["params"]["update"]["rawInput"]["StartLine"] == 1
        }));
        assert!(parsed.iter().any(|v| {
            v["params"]["sessionId"] == child_sid
                && v["params"]["update"]["sessionUpdate"] == "tool_call_update"
                && v["params"]["update"]["rawOutput"] == "pub fn hello() {}"
        }));
        assert!(parsed.iter().any(|v| {
            v["params"]["sessionId"] == child_sid
                && v["params"]["update"]["sessionUpdate"] == "usage_update"
                && v["params"]["update"]["used"] == 150
        }));

        // Grandchild subagent_update appears on child_sid before grandchild messages.
        let gc_sub_idx = parsed
            .iter()
            .position(|v| {
                v["params"]["sessionId"] == child_sid
                    && v["params"]["update"]["sessionUpdate"] == "subagent_update"
                    && v["params"]["update"]["sessionId"] == grand_sid
            })
            .expect("grandchild subagent_update");
        let gc_msg_idx = parsed
            .iter()
            .position(|v| {
                v["params"]["sessionId"] == grand_sid
                    && v["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
            })
            .expect("grandchild message");
        assert!(gc_sub_idx < gc_msg_idx);

        // Parent receives subagent reply session_message, NOT sender=system.
        assert!(parsed.iter().any(|v| {
            v["params"]["sessionId"] == root_sid
                && v["params"]["update"]["sessionUpdate"] == "session_message"
                && v["params"]["update"]["senderSessionId"] == child_sid
        }));
        assert!(!parsed.iter().any(|v| {
            v["params"]["update"]["sessionUpdate"] == "session_message"
                && v["params"]["update"]["senderSessionId"] == "system"
        }));

        bridge.shutdown();
    }

    #[test]
    fn live_polling_streams_new_steps_and_db_transitions_and_killed_state() {
        let dir = TempDir::new().unwrap();
        let data_dir = dir.path();
        let conn = write_test_db(data_dir);
        let root_sid = "root-live";
        let child_sid = "child-live";
        let child_path = write_transcript(data_dir, child_sid, &[]);
        let child_uri = url::Url::from_file_path(&child_path).unwrap();
        write_transcript(
            data_dir,
            root_sid,
            &[
                json!({
                    "step_index": 0,
                    "type": "PLANNER_RESPONSE",
                    "tool_calls": [{
                        "name": "invoke_subagent",
                        "args": { "Role": "\"Live Worker\"" }
                    }]
                }),
                json!({
                    "step_index": 1,
                    "type": "GENERIC",
                    "status": "DONE",
                    "content": format!("Created the following subagent:\n{{\"conversationId\": \"{child_sid}\", \"logAbsoluteUri\": \"{child_uri}\"}}")
                }),
            ],
        );

        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, parent_conversation_id, agent_name, title, status, killed, not_fully_idle, nesting_depth, last_modified_time)
             VALUES (?1, ?2, 'worker', '', 'CASCADE_RUN_STATUS_RUNNING', 0, 1, 1, '2026-12-21T02:00:00Z')",
            rusqlite::params![child_sid, root_sid],
        )
        .unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        let bridge = AgyAcpBridge::new_with_data_dir(
            data_dir.to_path_buf(),
            Box::new(move |line| {
                _ = tx.send(line);
            }),
        );
        bridge.observe_client_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
        bridge.process_agent_line(agy_init_response(1));
        bridge
            .observe_client_line(r#"{"jsonrpc":"2.0","id":2,"method":"session/new","params":{}}"#);
        bridge.process_agent_line(
            json!({"jsonrpc": "2.0", "id": 2, "result": {"sessionId": root_sid}}).to_string(),
        );

        let mut collected = Vec::new();
        let wait_until = |pred: &dyn Fn(&[Value]) -> bool, collected: &mut Vec<Value>| {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !pred(collected) && std::time::Instant::now() < deadline {
                if let Ok(line) = rx.recv_timeout(Duration::from_millis(100))
                    && let Ok(val) = serde_json::from_str::<Value>(&line)
                {
                    collected.push(val);
                }
            }
            assert!(
                pred(collected),
                "timed out waiting for expected event; got {collected:?}"
            );
        };

        wait_until(
            &|evs| {
                evs.iter().any(|v| {
                    v["params"]["update"]["sessionUpdate"] == "subagent_update"
                        && v["params"]["update"]["sessionId"] == child_sid
                        && v["params"]["update"]["state"]["state"] == "running"
                })
            },
            &mut collected,
        );

        append_transcript(
            &child_path,
            &json!({
                "step_index": 0,
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "content": "Working on it."
            }),
        );
        wait_until(
            &|evs| {
                evs.iter().any(|v| {
                    v["params"]["sessionId"] == child_sid
                        && v["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
                        && v["params"]["update"]["content"]["text"] == "Working on it."
                })
            },
            &mut collected,
        );

        conn.execute(
            "UPDATE conversation_summaries SET status = 'CASCADE_RUN_STATUS_IDLE', not_fully_idle = 0, killed = 1 WHERE conversation_id = ?1",
            rusqlite::params![child_sid],
        )
        .unwrap();
        wait_until(
            &|evs| {
                evs.iter().any(|v| {
                    v["params"]["update"]["sessionUpdate"] == "subagent_update"
                        && v["params"]["update"]["sessionId"] == child_sid
                        && v["params"]["update"]["state"]["state"] == "idle"
                        && v["params"]["update"]["state"]["stopReason"] == "cancelled"
                })
            },
            &mut collected,
        );

        bridge.shutdown();
    }

    #[test]
    fn missing_or_corrupted_db_falls_back_to_transcript() {
        let dir = TempDir::new().unwrap();
        let data_dir = dir.path();
        fs::write(data_dir.join("conversation_summaries.db"), b"not sqlite").unwrap();
        let root_sid = "root-nodb";
        let child_sid = "child-nodb";
        let child_path = write_transcript(
            data_dir,
            child_sid,
            &[json!({
                "step_index": 0,
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "content": "Done without DB."
            })],
        );
        let child_uri = url::Url::from_file_path(&child_path).unwrap();
        write_transcript(
            data_dir,
            root_sid,
            &[
                json!({
                    "step_index": 0,
                    "type": "PLANNER_RESPONSE",
                    "tool_calls": [{
                        "name": "invoke_subagent",
                        "args": { "Role": "\"Fallback Worker\"" }
                    }]
                }),
                json!({
                    "step_index": 1,
                    "type": "GENERIC",
                    "status": "DONE",
                    "content": format!("Created the following subagent:\n{{\"conversationId\": \"{child_sid}\", \"logAbsoluteUri\": \"{child_uri}\"}}")
                }),
            ],
        );

        let bridge = AgyAcpBridge::new_with_data_dir(data_dir.to_path_buf(), Box::new(|_| {}));
        bridge.observe_client_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
        bridge.process_agent_line(agy_init_response(1));
        bridge.observe_client_line(
            &json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":root_sid}})
                .to_string(),
        );
        let flushed = bridge.process_agent_line(
            json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":root_sid}}).to_string(),
        );
        let parsed: Vec<Value> = flushed
            .iter()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert!(parsed.iter().any(|v| {
            v["params"]["update"]["sessionUpdate"] == "subagent_update"
                && v["params"]["update"]["sessionId"] == child_sid
                && v["params"]["update"]["title"] == "Fallback Worker"
                && v["params"]["update"]["state"]["state"] == "idle"
        }));
        bridge.shutdown();
    }

    #[test]
    fn live_sync_orders_child_updates_before_idle_subagent_update() {
        let dir = TempDir::new().unwrap();
        let data_dir = dir.path();
        let conn = write_test_db(data_dir);
        let root_sid = "root-order";
        let child_running = "child-order-run";
        let child_instant_idle = "child-order-idle";

        let run_path = write_transcript(data_dir, child_running, &[]);
        let run_uri = url::Url::from_file_path(&run_path).unwrap();
        let idle_path = write_transcript(
            data_dir,
            child_instant_idle,
            &[json!({
                "step_index": 0,
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "content": "Instant result."
            })],
        );
        let idle_uri = url::Url::from_file_path(&idle_path).unwrap();

        let root_path = write_transcript(
            data_dir,
            root_sid,
            &[
                json!({
                    "step_index": 0,
                    "type": "PLANNER_RESPONSE",
                    "tool_calls": [{
                        "name": "invoke_subagent",
                        "args": { "Role": "\"Running First\"" }
                    }]
                }),
                json!({
                    "step_index": 1,
                    "type": "GENERIC",
                    "status": "DONE",
                    "content": format!("Created the following subagent:\n{{\"conversationId\": \"{child_running}\", \"logAbsoluteUri\": \"{run_uri}\"}}")
                }),
            ],
        );
        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, parent_conversation_id, agent_name, title, status, killed, not_fully_idle, nesting_depth, last_modified_time)
             VALUES (?1, ?2, 'worker', '', 'CASCADE_RUN_STATUS_RUNNING', 0, 1, 1, '2026-12-21T04:00:00Z')",
            rusqlite::params![child_running, root_sid],
        )
        .unwrap();

        let mut root = RootTracking::new(root_sid.to_owned(), data_dir);
        let initial: Vec<Value> = sync_root_and_collect(&mut root, data_dir, false)
            .into_iter()
            .map(|l| serde_json::from_str(&l).unwrap())
            .collect();
        assert!(initial.iter().any(|v| {
            v["params"]["update"]["sessionUpdate"] == "subagent_update"
                && v["params"]["update"]["sessionId"] == child_running
                && v["params"]["update"]["state"]["state"] == "running"
        }));

        // In a single poll cycle: running child appends final message AND turns IDLE;
        // a brand-new child appears already IDLE with transcript lines.
        append_transcript(
            &run_path,
            &json!({
                "step_index": 0,
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "content": "Final reply."
            }),
        );
        conn.execute(
            "UPDATE conversation_summaries SET status = 'CASCADE_RUN_STATUS_IDLE', not_fully_idle = 0 WHERE conversation_id = ?1",
            rusqlite::params![child_running],
        )
        .unwrap();
        append_transcript(
            &root_path,
            &json!({
                "step_index": 2,
                "type": "PLANNER_RESPONSE",
                "tool_calls": [{
                    "name": "invoke_subagent",
                    "args": { "Role": "\"Instant Done\"" }
                }]
            }),
        );
        append_transcript(
            &root_path,
            &json!({
                "step_index": 3,
                "type": "GENERIC",
                "status": "DONE",
                "content": format!("Created the following subagent:\n{{\"conversationId\": \"{child_instant_idle}\", \"logAbsoluteUri\": \"{idle_uri}\"}}")
            }),
        );
        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, parent_conversation_id, agent_name, title, status, killed, not_fully_idle, nesting_depth, last_modified_time)
             VALUES (?1, ?2, 'worker', '', 'CASCADE_RUN_STATUS_IDLE', 0, 0, 1, '2026-12-21T04:01:00Z')",
            rusqlite::params![child_instant_idle, root_sid],
        )
        .unwrap();

        let emitted: Vec<Value> = sync_root_and_collect(&mut root, data_dir, false)
            .into_iter()
            .map(|l| serde_json::from_str(&l).unwrap())
            .collect();

        let run_msg_idx = emitted
            .iter()
            .position(|v| {
                v["params"]["sessionId"] == child_running
                    && v["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
            })
            .expect("final message for running->idle child");
        let run_idle_idx = emitted
            .iter()
            .position(|v| {
                v["params"]["update"]["sessionUpdate"] == "subagent_update"
                    && v["params"]["update"]["sessionId"] == child_running
                    && v["params"]["update"]["state"]["state"] == "idle"
            })
            .expect("idle update for running->idle child");
        assert!(run_msg_idx < run_idle_idx);

        let idle_start_idx = emitted
            .iter()
            .position(|v| {
                v["params"]["update"]["sessionUpdate"] == "subagent_update"
                    && v["params"]["update"]["sessionId"] == child_instant_idle
                    && v["params"]["update"]["state"]["state"] == "running"
            })
            .expect("initial running update for instant-idle child");
        let idle_msg_idx = emitted
            .iter()
            .position(|v| {
                v["params"]["sessionId"] == child_instant_idle
                    && v["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
            })
            .expect("message for instant-idle child");
        let idle_end_idx = emitted
            .iter()
            .position(|v| {
                v["params"]["update"]["sessionUpdate"] == "subagent_update"
                    && v["params"]["update"]["sessionId"] == child_instant_idle
                    && v["params"]["update"]["state"]["state"] == "idle"
            })
            .expect("final idle update for instant-idle child");
        assert!(idle_start_idx < idle_msg_idx && idle_msg_idx < idle_end_idx);
    }

    #[test]
    fn replay_invoke_subagent_only_pops_queue_on_initial_tool_call() {
        let dir = TempDir::new().unwrap();
        let data_dir = dir.path();
        let root_sid = "root-replay-guard";
        let child_a = "child-a";
        let child_b = "child-b";
        let uri_a = url::Url::from_file_path(default_transcript_path(data_dir, child_a)).unwrap();
        let uri_b = url::Url::from_file_path(default_transcript_path(data_dir, child_b)).unwrap();
        write_transcript(
            data_dir,
            root_sid,
            &[
                json!({
                    "step_index": 0,
                    "type": "PLANNER_RESPONSE",
                    "tool_calls": [
                        { "name": "invoke_subagent", "args": { "Role": "\"Alpha\"" } },
                        { "name": "invoke_subagent", "args": { "Role": "\"Beta\"" } }
                    ]
                }),
                json!({
                    "step_index": 1,
                    "type": "GENERIC",
                    "status": "DONE",
                    "content": format!("Created the following subagent:\n{{\"conversationId\": \"{child_a}\", \"logAbsoluteUri\": \"{uri_a}\"}}")
                }),
                json!({
                    "step_index": 2,
                    "type": "GENERIC",
                    "status": "DONE",
                    "content": format!("Created the following subagent:\n{{\"conversationId\": \"{child_b}\", \"logAbsoluteUri\": \"{uri_b}\"}}")
                }),
            ],
        );

        let bridge = AgyAcpBridge::new_with_data_dir(data_dir.to_path_buf(), Box::new(|_| {}));
        bridge.observe_client_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
        bridge.process_agent_line(agy_init_response(1));
        bridge.observe_client_line(
            &json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":root_sid}})
                .to_string(),
        );

        let call_a = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": root_sid,
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "inv-a",
                    "name": "invoke_subagent",
                    "rawInput": { "Role": "Alpha" }
                }
            }
        })
        .to_string();
        assert_eq!(bridge.process_agent_line(call_a).len(), 2);

        let update_a = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": root_sid,
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "inv-a",
                    "name": "invoke_subagent",
                    "status": "completed"
                }
            }
        })
        .to_string();
        // Follow-up tool_call_update must NOT pop child_b from the queue.
        assert_eq!(bridge.process_agent_line(update_a).len(), 1);

        let call_b = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": root_sid,
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "inv-b",
                    "name": "invoke_subagent",
                    "rawInput": { "Role": "Beta" }
                }
            }
        })
        .to_string();
        let out_b = bridge.process_agent_line(call_b);
        assert_eq!(out_b.len(), 2);
        let sub_b: Value = serde_json::from_str(&out_b[1]).unwrap();
        assert_eq!(sub_b["params"]["update"]["sessionId"], child_b);
        bridge.shutdown();
    }
}

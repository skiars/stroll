use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::Read as _,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    AgentEndpoint, AgentLaunch, AgentSessionSummary, agy_bridge,
    pi::{normalize_repo_path, resolve_repo_root},
    protocol::{
        AgentCapabilities, AgentCommand, AgentCommandInfo, AgentConfigChoice, AgentConfigOption,
        AgentDriver, AgentEvent, AgentImage, AgentModeInfo, AgentModelInfo, AgentPlanEntry,
        AgentRunState, AgentSessionSnapshot, AgentUsage, AssistantBlock, ForkMessage, FormField,
        FormFieldKind, FormOption, InteractionRequest, InteractionResponse, NotifyLevel,
        PermissionOption, PermissionOptionKind, SubagentCapabilities, SubagentInfo, SubagentState,
        ToolCallStatus, TranscriptItem, merge_agent_usage, reconcile_usage_on_model_change,
    },
    transport::{Transport, TransportEvent},
};

const ACP_PROTOCOL_VERSION: u32 = 1;
const REPLAY_LIVE_PREVIEW_DELAY: Duration = Duration::from_millis(250);
const REPLAY_LIVE_PREVIEW_INTERVAL: Duration = Duration::from_millis(100);

/// JSON-RPC 2.0 request envelope for the Agent Client Protocol.
#[allow(dead_code)]
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct JsonRpcRequest {
    pub jsonrpc: String,
    pub id: Value,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

/// JSON-RPC 2.0 notification envelope for the Agent Client Protocol.
#[allow(dead_code)]
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct JsonRpcNotification {
    pub jsonrpc: String,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

/// JSON-RPC 2.0 error payload.
#[allow(dead_code)]
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// JSON-RPC 2.0 response envelope.
#[allow(dead_code)]
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct JsonRpcResponse {
    pub jsonrpc: String,
    pub id: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

/// Filesystem capability flags advertised by the ACP client.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AcpFsCapabilities {
    #[serde(default)]
    pub read_text_file: bool,
    #[serde(default)]
    pub write_text_file: bool,
}

/// Client session capability flags advertised during ACP initialization.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AcpClientSessionCapabilities {
    #[serde(default)]
    pub cursors: Value,
    #[serde(default)]
    pub compaction: Value,
    #[serde(default)]
    pub notices: Value,
}

/// Elicitation capabilities advertised by the client during ACP initialization.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AcpElicitationCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<Value>,
}

/// Client capability flags advertised during ACP initialization.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AcpClientCapabilities {
    #[serde(default)]
    pub fs: AcpFsCapabilities,
    #[serde(default)]
    pub terminal: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<AcpClientSessionCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagents: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elicitation: Option<AcpElicitationCapabilities>,
}

/// Client metadata advertised during ACP initialization.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AcpClientInfo {
    pub name: String,
    pub title: String,
    pub version: String,
}

/// ACP `initialize` handshake parameters.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AcpInitializeParams {
    pub protocol_version: u32,
    #[serde(default)]
    pub client_capabilities: AcpClientCapabilities,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_info: Option<AcpClientInfo>,
}

/// Session capability flags reported by an ACP server.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AcpSessionCapabilities {
    #[serde(default)]
    pub list: Option<Value>,
    #[serde(default)]
    pub fork: Option<Value>,
    #[serde(default)]
    pub title: Option<Value>,
    #[serde(default)]
    pub rewind: Option<Value>,
    #[serde(default)]
    pub delete: Option<Value>,
    #[serde(default)]
    pub close: Option<Value>,
    #[serde(default, rename = "_meta")]
    pub meta: Option<Value>,
}

/// Agent metadata advertised during ACP initialization.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AcpAgentInfo {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
}

/// ACP `initialize` handshake result.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AcpInitializeResult {
    pub protocol_version: u32,
    #[serde(default)]
    pub agent_capabilities: AcpCapabilities,
    #[serde(default)]
    pub agent_info: Option<AcpAgentInfo>,
    #[serde(default)]
    pub auth_methods: Vec<Value>,
    #[serde(default, rename = "_meta")]
    pub meta: Option<Value>,
}

/// Agent capability flags reported by an ACP server.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AcpCapabilities {
    #[serde(default)]
    pub load_session: bool,
    #[serde(default)]
    pub prompt_capabilities: AcpPromptCapabilities,
    #[serde(default)]
    pub session_capabilities: AcpSessionCapabilities,
    #[serde(default, rename = "_meta")]
    pub meta: Option<Value>,
}

/// Prompt content modalities accepted by an ACP agent.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AcpPromptCapabilities {
    #[serde(default)]
    pub image: bool,
    #[serde(default)]
    pub audio: bool,
    #[serde(default)]
    pub embedded_context: bool,
}

enum HostInput {
    AttachSlot {
        slot_id: u64,
        events: async_channel::Sender<AgentEvent>,
        repo_root: PathBuf,
        cwd: String,
        initial_session_id: Option<String>,
        ack: mpsc::SyncSender<bool>,
    },
    SlotCommand {
        slot_id: u64,
        command: AgentCommand,
    },
    ShutdownSlot {
        slot_id: u64,
    },
    DropSlot {
        slot_id: u64,
    },
    Drain,
    ShutdownAll,
    CliDeleteFinished {
        slot_id: u64,
        session_id: String,
        error: Option<String>,
    },
    SyntheticAgentLine(String),
    Transport(TransportEvent),
}

const MAX_EMPTY_SESSION_LIST_PAGES: usize = 8;

enum PendingRpc {
    Initialize,
    NewSession,
    LoadSession {
        requested_id: String,
        initial_restore: bool,
        previous_session_id: Option<String>,
    },
    Prompt {
        session_id: String,
        prompt_text: String,
        is_compaction: bool,
        optimistic_user_id: Option<String>,
        optimistic_turn_entry_id: Option<String>,
        started_at: Instant,
    },
    SubagentPrompt {
        session_id: String,
        prompt_text: String,
        optimistic_user_id: Option<String>,
        started_at: Instant,
    },
    SetModel {
        model_id: String,
        provider: String,
    },
    SetThinkingLevel {
        level: String,
    },
    SetMode {
        mode_id: String,
    },
    SetConfigOption,
    SetSessionTitle {
        title: String,
    },
    ForkSession,
    ForkViaNew {
        restored_text: String,
    },
    RewindToMessage {
        turn_idx: usize,
        transcript_index: usize,
        restored_text: String,
        prev_cursor_id: Option<String>,
        prev_message_id: Option<String>,
    },
    ForkAtMessage {
        turn_idx: usize,
        transcript_index: usize,
        restored_text: String,
        prev_cursor_id: Option<String>,
        prev_message_id: Option<String>,
    },
    ListSessions {
        append: bool,
        empty_pages_skipped: usize,
        seen_cursors: Vec<String>,
    },
    ReadSession {
        requested_id: String,
    },
    DeleteSession {
        session_id: String,
    },
    CloseBeforeCliDelete {
        slot_id: u64,
        session_id: String,
        repo_root: PathBuf,
        cwd: String,
    },
    CloseSession,
}

/// Endpoint identity key distinguishing local execution from each remote SSH destination.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) enum AcpEndpointKey {
    Local,
    Remote {
        user: Option<String>,
        host: String,
        port: Option<u16>,
    },
}

impl AcpEndpointKey {
    pub(crate) fn from_endpoint(endpoint: &AgentEndpoint) -> Self {
        match endpoint {
            AgentEndpoint::Local => Self::Local,
            AgentEndpoint::Remote(ssh) => {
                let target = ssh.target();
                let (user, host) = target
                    .host
                    .rsplit_once('@')
                    .map_or((None, target.host.as_str()), |(u, h)| {
                        (Some(u.to_owned()), h)
                    });
                Self::Remote {
                    user,
                    host: host.to_owned(),
                    port: target.port,
                }
            }
        }
    }
}

/// Cache key identifying a shareable ACP host process across repositories/worktrees.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct AcpPoolKey {
    pub endpoint: AcpEndpointKey,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

impl AcpPoolKey {
    pub(crate) fn from_launch(endpoint: &AgentEndpoint, launch: &AgentLaunch) -> Self {
        Self {
            endpoint: AcpEndpointKey::from_endpoint(endpoint),
            command: launch.profile.command.clone(),
            args: super::launch_args(launch),
            env: launch.profile.env.clone(),
        }
    }
}

#[derive(Clone)]
struct PoolCleanup {
    hosts: Weak<Mutex<HashMap<AcpPoolKey, Arc<AcpHost>>>>,
    key: AcpPoolKey,
    host_id: u64,
}

struct InitialSlotConfig {
    slot_id: u64,
    events: async_channel::Sender<AgentEvent>,
    repo_root: PathBuf,
    cwd: String,
    initial_session_id: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum SessionDeleteMode {
    #[default]
    None,
    NativeRpc,
    AgyCli,
}

#[derive(Clone, Debug, Default)]
struct HostCapabilities {
    load_session: bool,
    supports_list_sessions: bool,
    supports_session_fork: bool,
    supports_jetbrains_fork: bool,
    supports_set_title: bool,
    supports_rewind: bool,
    supports_image_prompt: bool,
    supports_compaction: bool,
    session_delete_mode: SessionDeleteMode,
    supports_session_close: bool,
    supports_session_read: bool,
}

impl HostCapabilities {
    fn supports_session_delete(&self) -> bool {
        !matches!(self.session_delete_mode, SessionDeleteMode::None)
    }
}

/// Shared pool of warm, multiplexed ACP host processes keyed by endpoint and profile launch settings.
#[derive(Clone, Default)]
pub(crate) struct AcpProcessPool {
    hosts: Arc<Mutex<HashMap<AcpPoolKey, Arc<AcpHost>>>>,
    next_host_id: Arc<AtomicU64>,
}

#[allow(dead_code)]
impl AcpProcessPool {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn start_session(
        &self,
        endpoint: AgentEndpoint,
        launch: AgentLaunch,
    ) -> Result<AcpDriver> {
        let launch = match &endpoint {
            AgentEndpoint::Local => launch,
            AgentEndpoint::Remote(_) => super::normalize_remote_launch(launch),
        };
        let key = AcpPoolKey::from_launch(&endpoint, &launch);
        let repo_root = resolve_repo_root(&endpoint, &launch);
        let cwd = resolve_launch_cwd(&endpoint, &launch);
        let initial_session_id = launch
            .session_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .filter(|s| !s.trim().is_empty());

        loop {
            let mut hosts = self.hosts.lock().unwrap();
            if let Some(host) = hosts.get(&key).cloned() {
                drop(hosts);
                if let Ok(driver) =
                    host.attach_slot(repo_root.clone(), cwd.clone(), initial_session_id.clone())
                {
                    return Ok(driver);
                }
                let mut hosts = self.hosts.lock().unwrap();
                hosts_remove_if_same(&mut hosts, &key, host.id);
                continue;
            }

            let host_id = self.next_host_id.fetch_add(1, Ordering::Relaxed) + 1;
            let (event_tx, event_rx) = async_channel::unbounded();
            let host = AcpHost::spawn(
                host_id,
                &endpoint,
                &launch,
                true,
                Some(PoolCleanup {
                    hosts: Arc::downgrade(&self.hosts),
                    key: key.clone(),
                    host_id,
                }),
                InitialSlotConfig {
                    slot_id: 1,
                    events: event_tx,
                    repo_root,
                    cwd,
                    initial_session_id,
                },
            )?;
            hosts.insert(key, Arc::clone(&host));
            return Ok(AcpDriver::new(1, host, event_rx));
        }
    }

    pub(crate) fn invalidate_matching(&self, predicate: impl Fn(&AcpPoolKey) -> bool) {
        let removed: Vec<Arc<AcpHost>> = {
            let mut hosts = self.hosts.lock().unwrap();
            let keys: Vec<AcpPoolKey> = hosts.keys().filter(|k| predicate(k)).cloned().collect();
            keys.into_iter().filter_map(|k| hosts.remove(&k)).collect()
        };
        for host in removed {
            host.drain();
        }
    }

    pub(crate) fn invalidate_for_profile(&self, profile: &super::AgentProfile) {
        self.invalidate_matching(|key| {
            key.command == profile.command && key.args == profile.args && key.env == profile.env
        });
    }

    pub(crate) fn shutdown_all(&self) {
        let removed: Vec<Arc<AcpHost>> = {
            let mut hosts = self.hosts.lock().unwrap();
            hosts.drain().map(|(_, host)| host).collect()
        };
        for host in &removed {
            host.shutdown_all();
        }
        for host in &removed {
            host.join();
        }
    }
}

fn hosts_remove_if_same(
    hosts: &mut HashMap<AcpPoolKey, Arc<AcpHost>>,
    key: &AcpPoolKey,
    host_id: u64,
) -> bool {
    if hosts.get(key).is_some_and(|cur| cur.id == host_id) {
        hosts.remove(key);
        true
    } else {
        false
    }
}

/// Multiplexed ACP host process owning a single subprocess and routing RPCs across session slots.
pub(crate) struct AcpHost {
    id: u64,
    inputs: Sender<HostInput>,
    alive: Arc<AtomicBool>,
    draining: Arc<AtomicBool>,
    next_slot_id: AtomicU64,
    join_handle: Mutex<Option<thread::JoinHandle<()>>>,
}

impl AcpHost {
    fn spawn(
        id: u64,
        endpoint: &AgentEndpoint,
        launch: &AgentLaunch,
        pooled: bool,
        pool_cleanup: Option<PoolCleanup>,
        initial_slot: InitialSlotConfig,
    ) -> Result<Arc<Self>> {
        let mut command = match endpoint {
            AgentEndpoint::Local => {
                let env = crate::process::shell_environment();
                let mut cmd = crate::process::background_with_env(
                    &launch.profile.command,
                    env.as_deref(),
                    Some(&launch.profile.env),
                );
                cmd.args(super::launch_args(launch));
                let spawn_dir = if pooled {
                    dirs::home_dir()
                        .filter(|p| p.is_dir())
                        .unwrap_or_else(|| launch.cwd.clone())
                } else {
                    launch.cwd.clone()
                };
                cmd.current_dir(spawn_dir);
                cmd
            }
            AgentEndpoint::Remote(ssh) => ssh.agent_command(launch)?,
        };

        let (input_tx, input_rx) = mpsc::channel::<HostInput>();
        let (transport_tx, transport_rx) = mpsc::channel::<TransportEvent>();

        let transport = Transport::start(&mut command, transport_tx)
            .with_context(|| format!("Could not start ACP profile '{}'", launch.profile.id))?;

        let forward_tx = input_tx.clone();
        thread::Builder::new()
            .name("acp-transport-bridge".into())
            .spawn(move || {
                while let Ok(event) = transport_rx.recv() {
                    if forward_tx.send(HostInput::Transport(event)).is_err() {
                        break;
                    }
                }
            })?;

        let alive = Arc::new(AtomicBool::new(true));
        let draining = Arc::new(AtomicBool::new(!pooled));
        let next_slot_id = AtomicU64::new(initial_slot.slot_id);

        let loop_alive = Arc::clone(&alive);
        let loop_draining = Arc::clone(&draining);
        let loop_endpoint = endpoint.clone();
        let loop_launch = launch.clone();
        let loop_inputs = input_tx.clone();
        let thread_name = if pooled {
            "acp-pooled-host"
        } else {
            "acp-session"
        };
        let join_handle = thread::Builder::new()
            .name(thread_name.into())
            .spawn(move || {
                let mut host_loop = AcpHostLoop::new(
                    transport,
                    loop_endpoint,
                    loop_launch,
                    loop_inputs,
                    pooled,
                    loop_alive,
                    loop_draining,
                    pool_cleanup,
                    initial_slot,
                );
                host_loop.run(input_rx);
            })?;

        Ok(Arc::new(Self {
            id,
            inputs: input_tx,
            alive,
            draining,
            next_slot_id,
            join_handle: Mutex::new(Some(join_handle)),
        }))
    }

    fn attach_slot(
        self: &Arc<Self>,
        repo_root: PathBuf,
        cwd: String,
        initial_session_id: Option<String>,
    ) -> Result<AcpDriver> {
        if !self.alive.load(Ordering::Acquire) || self.draining.load(Ordering::Acquire) {
            anyhow::bail!("ACP host is no longer accepting sessions");
        }
        let slot_id = self.next_slot_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (event_tx, event_rx) = async_channel::unbounded();
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        self.inputs
            .send(HostInput::AttachSlot {
                slot_id,
                events: event_tx,
                repo_root,
                cwd,
                initial_session_id,
                ack: ack_tx,
            })
            .map_err(|_| anyhow::anyhow!("ACP host event loop stopped"))?;
        match ack_rx.recv() {
            Ok(true) => Ok(AcpDriver::new(slot_id, Arc::clone(self), event_rx)),
            Ok(false) | Err(_) => anyhow::bail!("ACP host rejected new session slot"),
        }
    }

    fn drain(&self) {
        self.draining.store(true, Ordering::Release);
        _ = self.inputs.send(HostInput::Drain);
    }

    fn shutdown_all(&self) {
        self.draining.store(true, Ordering::Release);
        self.alive.store(false, Ordering::Release);
        _ = self.inputs.send(HostInput::ShutdownAll);
    }

    fn join(&self) {
        if let Some(handle) = self.join_handle.lock().unwrap().take() {
            _ = handle.join();
        }
    }
}

impl Drop for AcpHost {
    fn drop(&mut self) {
        self.draining.store(true, Ordering::Release);
        _ = self.inputs.send(HostInput::Drain);
    }
}

struct StreamingAssistant {
    id: String,
    blocks: Vec<AssistantBlock>,
    usage: Option<AgentUsage>,
}

#[derive(Clone, Debug)]
struct AcpUserTurn {
    entry_id: String,
    transcript_index: usize,
    text: String,
    is_first: bool,
    prev_cursor_id: Option<String>,
    prev_message_id: Option<String>,
    user_message_id: Option<String>,
    before_cursor_id: Option<String>,
    before_cursor_rewindable: bool,
}

#[derive(Default)]
struct ReplayState {
    requested_session_id: String,
    messages: Vec<TranscriptItem>,
    pending_user_text: String,
    pending_user_message_id: Option<String>,
    pending_user_timestamp_ms: Option<u64>,
    pending_assistant: Option<Vec<AssistantBlock>>,
    pending_assistant_message_id: Option<String>,
    pending_assistant_timestamp_ms: Option<u64>,
    pending_assistant_duration_ms: Option<u64>,
    latest_cursor_id: Option<String>,
    last_assistant_message_id: Option<String>,
    user_turns: Vec<AcpUserTurn>,
    title: Option<String>,
    last_usage: Option<AgentUsage>,
    pending_before_cursor_id: Option<String>,
    pending_before_cursor_msg_id: Option<String>,
    pending_before_cursor_rewindable: bool,
    available_commands: Option<Vec<AgentCommandInfo>>,
    plan_entries: Vec<AgentPlanEntry>,
    config_options: Option<Value>,
    current_mode_id: Option<String>,
    session_messages: HashMap<String, usize>,
    subagents: BTreeMap<String, ReplaySubagentState>,
    subagent_order: Vec<String>,
    allow_live_preview: bool,
    first_update_at: Option<Instant>,
    live_preview_active: bool,
    preview_dirty: bool,
    last_preview_emitted_at: Option<Instant>,
    plan_dirty: bool,
    usage_dirty: bool,
    title_dirty: bool,
    subagents_dirty: bool,
}

impl ReplayState {
    fn note_update(&mut self, kind: &str, is_subagent: bool, now: Instant) {
        if !self.allow_live_preview {
            return;
        }
        let is_visible_update = is_subagent
            || !matches!(
                kind,
                "cursor_update"
                    | "available_commands_update"
                    | "config_option_update"
                    | "config_options_update"
                    | "current_mode_update"
            );
        if is_visible_update {
            self.first_update_at.get_or_insert(now);
            self.preview_dirty = true;
        }
        match kind {
            "plan" => self.plan_dirty = true,
            "usage_update" => self.usage_dirty = true,
            "session_info_update" => self.title_dirty = true,
            "subagent_update" => self.subagents_dirty = true,
            _ => {}
        }
        if is_subagent {
            self.subagents_dirty = true;
        }
    }

    fn next_preview_deadline(&self) -> Option<Instant> {
        if !self.allow_live_preview {
            return None;
        }
        if !self.live_preview_active {
            return self.first_update_at.map(|t| t + REPLAY_LIVE_PREVIEW_DELAY);
        }
        if self.preview_dirty
            || self.plan_dirty
            || self.usage_dirty
            || self.title_dirty
            || self.subagents_dirty
        {
            return Some(
                self.last_preview_emitted_at
                    .map_or_else(Instant::now, |t| t + REPLAY_LIVE_PREVIEW_INTERVAL),
            );
        }
        None
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct ConfigOptionsApplyResult {
    applied: bool,
    found_model: bool,
    found_thinking: bool,
    found_mode: bool,
}

enum DeferredConfigCommand {
    SetThinkingLevel { level: String },
    SetConfigOption { config_id: String, value: String },
}

#[derive(Default)]
struct ReplayedSessionState {
    messages: Vec<TranscriptItem>,
    title: Option<String>,
    usage: Option<AgentUsage>,
    commands: Option<Vec<AgentCommandInfo>>,
    plan: Vec<AgentPlanEntry>,
    config_options: Option<Value>,
    current_mode_id: Option<String>,
}

struct ReplaySubagentState {
    info: SubagentInfo,
    messages: Vec<TranscriptItem>,
    pending_user_text: String,
    pending_assistant: Option<Vec<AssistantBlock>>,
    plan_entries: Vec<AgentPlanEntry>,
    last_usage: Option<AgentUsage>,
    session_messages: HashMap<String, usize>,
}

impl ReplaySubagentState {
    fn new(session_id: String, parent_session_id: String) -> Self {
        Self {
            info: SubagentInfo {
                session_id,
                parent_session_id,
                ..Default::default()
            },
            messages: Vec::new(),
            pending_user_text: String::new(),
            pending_assistant: None,
            plan_entries: Vec::new(),
            last_usage: None,
            session_messages: HashMap::new(),
        }
    }
}

struct AcpSubagentSlot {
    info: SubagentInfo,
    transcript: Vec<TranscriptItem>,
    streaming_assistant: Option<StreamingAssistant>,
    plan_entries: Vec<AgentPlanEntry>,
    last_usage: Option<AgentUsage>,
    is_streaming: bool,
    session_messages: HashMap<String, usize>,
}

impl AcpSubagentSlot {
    fn new(info: SubagentInfo) -> Self {
        Self {
            is_streaming: info.state.is_active(),
            info,
            transcript: Vec::new(),
            streaming_assistant: None,
            plan_entries: Vec::new(),
            last_usage: None,
            session_messages: HashMap::new(),
        }
    }
}

struct PendingPermission {
    rpc_id: Value,
    options: Vec<PermissionOption>,
    session_id: Option<String>,
}

struct PendingElicitation {
    rpc_id: Value,
    session_id: Option<String>,
}

/// Agent Client Protocol (ACP) JSON-RPC 2.0 driver implementing `AgentDriver`.
pub(crate) struct AcpDriver {
    slot_id: u64,
    host: Arc<AcpHost>,
    events: async_channel::Receiver<AgentEvent>,
}

impl AcpDriver {
    fn new(slot_id: u64, host: Arc<AcpHost>, events: async_channel::Receiver<AgentEvent>) -> Self {
        Self {
            slot_id,
            host,
            events,
        }
    }

    pub(crate) fn capabilities_spec() -> AgentCapabilities {
        AgentCapabilities {
            supports_steering: false,
            supports_follow_up: false,
            supports_model_selection: true,
            supports_thinking_level: true,
            supports_session_switching: true,
            supports_extension_ui: true,
            supports_compaction: false,
            supports_bash: false,
            supports_fork: false,
            supports_session_fork: false,
            supports_session_rename: false,
            supports_modes: false,
            supports_session_delete: false,
            supports_session_close: false,
            supports_session_read: false,
            supports_in_place_rewind: false,
        }
    }

    pub(crate) fn start(endpoint: AgentEndpoint, launch: AgentLaunch) -> Result<Self> {
        let launch = match &endpoint {
            AgentEndpoint::Local => launch,
            AgentEndpoint::Remote(_) => super::normalize_remote_launch(launch),
        };
        let repo_root = resolve_repo_root(&endpoint, &launch);
        let cwd = resolve_launch_cwd(&endpoint, &launch);
        let initial_session_id = launch
            .session_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .filter(|s| !s.trim().is_empty());

        let (event_tx, event_rx) = async_channel::unbounded();
        let host = AcpHost::spawn(
            0,
            &endpoint,
            &launch,
            false,
            None,
            InitialSlotConfig {
                slot_id: 1,
                events: event_tx,
                repo_root,
                cwd,
                initial_session_id,
            },
        )?;
        Ok(Self::new(1, host, event_rx))
    }
}

impl Drop for AcpDriver {
    fn drop(&mut self) {
        _ = self.host.inputs.send(HostInput::DropSlot {
            slot_id: self.slot_id,
        });
    }
}

impl AgentDriver for AcpDriver {
    fn capabilities(&self) -> AgentCapabilities {
        Self::capabilities_spec()
    }

    fn send(&self, command: AgentCommand) -> Result<()> {
        let input = if matches!(command, AgentCommand::Shutdown) {
            HostInput::ShutdownSlot {
                slot_id: self.slot_id,
            }
        } else {
            HostInput::SlotCommand {
                slot_id: self.slot_id,
                command,
            }
        };
        self.host
            .inputs
            .send(input)
            .context("The ACP agent session has stopped")
    }

    fn events(&self) -> async_channel::Receiver<AgentEvent> {
        self.events.clone()
    }
}

fn resolve_launch_cwd(endpoint: &AgentEndpoint, launch: &AgentLaunch) -> String {
    let path = match endpoint {
        AgentEndpoint::Local => launch.cwd.clone(),
        AgentEndpoint::Remote(_) => crate::remote::SshTarget::parse(&launch.cwd)
            .ok()
            .flatten()
            .map_or_else(|| launch.cwd.clone(), |target| target.path),
    };
    path.to_string_lossy().into_owned()
}

struct RpcMessenger {
    transport: Transport,
    agy_bridge: Option<Arc<agy_bridge::AgyAcpBridge>>,
    pending: HashMap<u64, (Option<u64>, PendingRpc)>,
    next_request_id: u64,
}

impl RpcMessenger {
    fn new(transport: Transport, agy_bridge: Option<Arc<agy_bridge::AgyAcpBridge>>) -> Self {
        Self {
            transport,
            agy_bridge,
            pending: HashMap::new(),
            next_request_id: 1,
        }
    }

    fn next_req_id(&mut self) -> u64 {
        let id = self.next_request_id;
        self.next_request_id += 1;
        id
    }

    fn has_pending_close(&self) -> bool {
        self.pending.values().any(|(_, kind)| {
            matches!(
                kind,
                PendingRpc::CloseSession | PendingRpc::CloseBeforeCliDelete { .. }
            )
        })
    }

    fn send_rpc_request(
        &mut self,
        slot_id: Option<u64>,
        kind: PendingRpc,
        method: &str,
        params: Value,
        error_sink: Option<&async_channel::Sender<AgentEvent>>,
    ) -> bool {
        let id = self.next_req_id();
        let request = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: json!(id),
            method: method.into(),
            params: Some(params),
        };
        self.pending.insert(id, (slot_id, kind));
        match serde_json::to_string(&request) {
            Ok(encoded) => {
                if let Some(bridge) = &self.agy_bridge {
                    bridge.observe_client_line(&encoded);
                }
                if let Err(error) = self.transport.send(encoded) {
                    self.pending.remove(&id);
                    if let Some(sink) = error_sink {
                        _ = sink.send_blocking(AgentEvent::Error(format!("{error:#}")));
                    }
                    return false;
                }
                true
            }
            Err(error) => {
                self.pending.remove(&id);
                if let Some(sink) = error_sink {
                    _ = sink.send_blocking(AgentEvent::Error(format!(
                        "Failed to encode ACP request '{method}': {error}"
                    )));
                }
                false
            }
        }
    }

    fn send_rpc_notification(
        &self,
        method: &str,
        params: Value,
        error_sink: Option<&async_channel::Sender<AgentEvent>>,
    ) {
        let notification = JsonRpcNotification {
            jsonrpc: "2.0".into(),
            method: method.into(),
            params: Some(params),
        };
        self.send_raw_json(json!(notification), error_sink);
    }

    fn send_raw_json(
        &self,
        payload: Value,
        error_sink: Option<&async_channel::Sender<AgentEvent>>,
    ) {
        match serde_json::to_string(&payload) {
            Ok(encoded) => {
                if let Some(bridge) = &self.agy_bridge {
                    bridge.observe_client_line(&encoded);
                }
                if let Err(error) = self.transport.send(encoded)
                    && let Some(sink) = error_sink
                {
                    _ = sink.send_blocking(AgentEvent::Error(format!("{error:#}")));
                }
            }
            Err(error) => {
                if let Some(sink) = error_sink {
                    _ = sink.send_blocking(AgentEvent::Error(format!(
                        "Failed to encode ACP payload: {error}"
                    )));
                }
            }
        }
    }
}

struct AcpHostLoop {
    rpc: RpcMessenger,
    agy_bridge: Option<Arc<agy_bridge::AgyAcpBridge>>,
    endpoint: AgentEndpoint,
    launch: AgentLaunch,
    host_inputs: Sender<HostInput>,
    alive: Arc<AtomicBool>,
    draining_flag: Arc<AtomicBool>,
    draining: bool,
    pool_cleanup: Option<PoolCleanup>,
    caps: HostCapabilities,
    initialized: bool,
    next_interaction_seq: u64,
    deleted_session_ids: HashSet<String>,
    slots: BTreeMap<u64, AcpSessionSlot>,
}

impl AcpHostLoop {
    #[allow(clippy::too_many_arguments)]
    fn new(
        transport: Transport,
        endpoint: AgentEndpoint,
        launch: AgentLaunch,
        host_inputs: Sender<HostInput>,
        pooled: bool,
        alive: Arc<AtomicBool>,
        draining_flag: Arc<AtomicBool>,
        pool_cleanup: Option<PoolCleanup>,
        initial_slot: InitialSlotConfig,
    ) -> Self {
        let agy_bridge = matches!(endpoint, AgentEndpoint::Local).then(|| {
            let live_inputs = host_inputs.clone();
            Arc::new(agy_bridge::AgyAcpBridge::new(
                &super::launch_args(&launch),
                &launch.profile.env,
                Box::new(move |line| {
                    _ = live_inputs.send(HostInput::SyntheticAgentLine(line));
                }),
            ))
        });
        let mut slots = BTreeMap::new();
        slots.insert(
            initial_slot.slot_id,
            AcpSessionSlot::new(
                initial_slot.slot_id,
                initial_slot.events,
                initial_slot.repo_root,
                initial_slot.cwd,
                initial_slot.initial_session_id,
            ),
        );
        Self {
            rpc: RpcMessenger::new(transport, agy_bridge.clone()),
            agy_bridge,
            endpoint,
            launch,
            host_inputs,
            alive,
            draining_flag,
            draining: !pooled,
            pool_cleanup,
            caps: HostCapabilities::default(),
            initialized: false,
            next_interaction_seq: 1,
            deleted_session_ids: HashSet::new(),
            slots,
        }
    }

    fn shutdown_agy_bridge(&self) {
        if let Some(bridge) = &self.agy_bridge {
            bridge.shutdown();
        }
    }

    fn run(&mut self, inputs: mpsc::Receiver<HostInput>) {
        if self.send_initialize() {
            self.shutdown_agy_bridge();
            self.alive.store(false, Ordering::Release);
            self.remove_from_pool();
            self.rpc.transport.close_stdin();
            return;
        }

        loop {
            let input = if let Some(deadline) = self.next_replay_preview_deadline() {
                let timeout = deadline.saturating_duration_since(Instant::now());
                match inputs.recv_timeout(timeout) {
                    Ok(input) => input,
                    Err(RecvTimeoutError::Timeout) => {
                        self.flush_due_replay_previews(Instant::now());
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            } else {
                match inputs.recv() {
                    Ok(input) => input,
                    Err(_) => break,
                }
            };
            match input {
                HostInput::AttachSlot {
                    slot_id,
                    events,
                    repo_root,
                    cwd,
                    initial_session_id,
                    ack,
                } => {
                    if self.draining || !self.alive.load(Ordering::Acquire) {
                        _ = ack.send(false);
                        continue;
                    }
                    self.slots.insert(
                        slot_id,
                        AcpSessionSlot::new(slot_id, events, repo_root, cwd, initial_session_id),
                    );
                    _ = ack.send(true);
                    if self.initialized {
                        self.begin_slot_session(slot_id);
                    }
                }
                HostInput::SlotCommand { slot_id, command } => {
                    if self.caps.session_delete_mode == SessionDeleteMode::AgyCli
                        && let AgentCommand::DeleteSession { path } = command
                    {
                        self.handle_delete_session_via_agy_cli(slot_id, path);
                    } else if let Some(slot) = self.slots.get_mut(&slot_id) {
                        slot.handle_command(command, &mut self.rpc, &self.caps, self.initialized);
                    }
                }
                HostInput::CliDeleteFinished {
                    slot_id,
                    session_id,
                    error,
                } => {
                    if error.is_none() {
                        self.deleted_session_ids.insert(session_id.clone());
                    }
                    if let Some(slot) = self.slots.get(&slot_id) {
                        slot.emit(AgentEvent::SessionDeleted { session_id, error });
                    }
                }
                HostInput::ShutdownSlot { slot_id } | HostInput::DropSlot { slot_id } => {
                    self.close_slot(slot_id);
                    if self.draining && self.slots.is_empty() {
                        self.drain_close_sessions_and_exit(&inputs);
                        return;
                    }
                }
                HostInput::Drain => {
                    self.draining = true;
                    self.draining_flag.store(true, Ordering::Release);
                    if self.slots.is_empty() {
                        self.drain_close_sessions_and_exit(&inputs);
                        return;
                    }
                }
                HostInput::ShutdownAll => {
                    self.draining = true;
                    self.draining_flag.store(true, Ordering::Release);
                    self.alive.store(false, Ordering::Release);
                    self.remove_from_pool();
                    let slot_ids: Vec<u64> = self.slots.keys().copied().collect();
                    for slot_id in slot_ids {
                        self.close_slot(slot_id);
                    }
                    self.drain_close_sessions_and_exit(&inputs);
                    return;
                }
                HostInput::SyntheticAgentLine(line) => {
                    if self.handle_line(&line) {
                        self.shutdown_agy_bridge();
                        self.alive.store(false, Ordering::Release);
                        self.remove_from_pool();
                        self.rpc.transport.close_stdin();
                        return;
                    }
                    self.flush_due_replay_previews(Instant::now());
                }
                HostInput::Transport(TransportEvent::Line(line)) => {
                    let lines = if let Some(bridge) = &self.agy_bridge {
                        bridge.process_agent_line(line)
                    } else {
                        vec![line]
                    };
                    for processed in lines {
                        if self.handle_line(&processed) {
                            self.shutdown_agy_bridge();
                            self.alive.store(false, Ordering::Release);
                            self.remove_from_pool();
                            self.rpc.transport.close_stdin();
                            return;
                        }
                    }
                    self.flush_due_replay_previews(Instant::now());
                }
                HostInput::Transport(TransportEvent::Disconnected(error)) => {
                    self.shutdown_agy_bridge();
                    self.handle_disconnect(error);
                    return;
                }
            }
        }

        self.shutdown_agy_bridge();
        self.alive.store(false, Ordering::Release);
        self.remove_from_pool();
        self.rpc.transport.close_stdin();
    }

    fn remove_from_pool(&self) {
        if let Some(cleanup) = &self.pool_cleanup
            && let Some(hosts) = cleanup.hosts.upgrade()
        {
            let mut hosts = hosts.lock().unwrap();
            hosts_remove_if_same(&mut hosts, &cleanup.key, cleanup.host_id);
        }
    }

    fn next_replay_preview_deadline(&self) -> Option<Instant> {
        self.slots
            .values()
            .filter_map(|slot| {
                slot.replay_buffer
                    .as_ref()
                    .and_then(ReplayState::next_preview_deadline)
            })
            .min()
    }

    fn flush_due_replay_previews(&mut self, now: Instant) {
        for slot in self.slots.values_mut() {
            slot.emit_replay_live_preview(now, false);
        }
    }

    fn close_slot(&mut self, slot_id: u64) {
        self.slots.remove(&slot_id);
    }

    fn drain_close_sessions_and_exit(&mut self, inputs: &mpsc::Receiver<HostInput>) {
        self.shutdown_agy_bridge();
        self.alive.store(false, Ordering::Release);
        self.remove_from_pool();

        if self.rpc.has_pending_close() {
            let deadline = Instant::now() + Duration::from_millis(300);
            while self.rpc.has_pending_close() {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                if remaining.is_zero() {
                    break;
                }
                match inputs.recv_timeout(remaining) {
                    Ok(HostInput::Transport(TransportEvent::Line(line))) => {
                        _ = self.handle_line(&line);
                    }
                    Ok(HostInput::SyntheticAgentLine(_)) => {}
                    Ok(HostInput::Transport(TransportEvent::Disconnected(_))) => break,
                    Ok(HostInput::AttachSlot { ack, .. }) => {
                        _ = ack.send(false);
                    }
                    Ok(
                        HostInput::SlotCommand { .. }
                        | HostInput::ShutdownSlot { .. }
                        | HostInput::DropSlot { .. }
                        | HostInput::Drain
                        | HostInput::ShutdownAll
                        | HostInput::CliDeleteFinished { .. },
                    ) => {}
                    Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
                }
            }
        }

        self.rpc.transport.close_stdin();
    }

    fn handle_disconnect(&mut self, error: Option<String>) {
        self.alive.store(false, Ordering::Release);
        self.remove_from_pool();
        let stderr_tail = self.rpc.transport.stderr_tail();
        let detail = error.map(|err| {
            if stderr_tail.is_empty() {
                err
            } else {
                format!("{err}\n{stderr_tail}")
            }
        });
        for slot in self.slots.values_mut() {
            slot.pending_permissions.clear();
            slot.pending_elicitations.clear();
            if let Some(detail) = &detail {
                slot.emit(AgentEvent::RunStateChanged(AgentRunState::Failed(
                    detail.clone(),
                )));
                slot.emit(AgentEvent::Error(detail.clone()));
            } else {
                slot.emit(AgentEvent::RunStateChanged(AgentRunState::Closed));
            }
            slot.emit(AgentEvent::Exited {
                stderr_tail: stderr_tail.clone(),
            });
        }
        self.slots.clear();
    }

    fn send_initialize(&mut self) -> bool {
        let params = AcpInitializeParams {
            protocol_version: ACP_PROTOCOL_VERSION,
            client_capabilities: AcpClientCapabilities {
                fs: AcpFsCapabilities {
                    read_text_file: false,
                    write_text_file: false,
                },
                terminal: false,
                session: Some(AcpClientSessionCapabilities {
                    cursors: json!({}),
                    compaction: json!({}),
                    notices: json!({}),
                }),
                subagents: Some(json!({})),
                elicitation: Some(AcpElicitationCapabilities {
                    form: Some(json!({})),
                    url: None,
                }),
            },
            client_info: Some(AcpClientInfo {
                name: "stroll".into(),
                title: "Stroll".into(),
                version: env!("CARGO_PKG_VERSION").into(),
            }),
        };
        match serde_json::to_value(params) {
            Ok(value) => {
                self.rpc
                    .send_rpc_request(None, PendingRpc::Initialize, "initialize", value, None);
                false
            }
            Err(error) => {
                let msg = format!("Failed to serialize ACP initialize params: {error}");
                self.fail_all_slots(&msg);
                true
            }
        }
    }

    fn fail_all_slots(&mut self, msg: &str) {
        let stderr_tail = self.rpc.transport.stderr_tail();
        for slot in self.slots.values_mut() {
            slot.pending_permissions.clear();
            slot.pending_elicitations.clear();
            slot.emit(AgentEvent::RunStateChanged(AgentRunState::Failed(
                msg.to_owned(),
            )));
            slot.emit(AgentEvent::Error(msg.to_owned()));
            slot.emit(AgentEvent::Exited {
                stderr_tail: stderr_tail.clone(),
            });
        }
        self.slots.clear();
    }

    fn begin_slot_session(&mut self, slot_id: u64) {
        let Some(slot) = self.slots.get_mut(&slot_id) else {
            return;
        };
        slot.emit(AgentEvent::CapabilitiesUpdated(
            slot.current_capabilities(&self.caps),
        ));

        if slot.pending_list_sessions {
            slot.pending_list_sessions = false;
            slot.handle_command(
                AgentCommand::ListSessions,
                &mut self.rpc,
                &self.caps,
                self.initialized,
            );
        }

        if let Some(session_id) = slot.initial_session_id.take()
            && self.caps.load_session
        {
            slot.send_load_session(session_id, true, None, &mut self.rpc);
        } else {
            slot.send_new_session(&mut self.rpc);
        }
    }

    fn handle_line(&mut self, line: &str) -> bool {
        let message: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(error) => {
                let err_msg = format!("Invalid JSON from ACP agent stdout: {error}");
                for slot in self.slots.values() {
                    slot.emit(AgentEvent::Error(err_msg.clone()));
                }
                return false;
            }
        };

        let method = message.get("method").and_then(Value::as_str);
        let id = message.get("id").filter(|value| !value.is_null());

        match (method, id) {
            (Some(method), Some(rpc_id)) => {
                self.handle_agent_request(rpc_id.clone(), method, message.get("params"), line);
                false
            }
            (Some(method), None) => {
                self.handle_agent_notification(method, message.get("params"));
                false
            }
            (None, Some(rpc_id)) => self.handle_rpc_response(rpc_id, &message),
            (None, None) => false,
        }
    }

    fn handle_agent_request(
        &mut self,
        rpc_id: Value,
        method: &str,
        params: Option<&Value>,
        raw_line: &str,
    ) {
        if method == "elicitation/create" {
            self.handle_elicitation_create(rpc_id, raw_line);
            return;
        }
        if method == "session/request_permission" {
            let params = params.unwrap_or(&Value::Null);
            let tool_call = params.get("toolCall").unwrap_or(&Value::Null);
            let title = tool_call
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    tool_call
                        .get("kind")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or("Permission requested")
                .to_owned();

            let mut parsed_options = Vec::new();
            if let Some(options) = params.get("options").and_then(Value::as_array) {
                for opt in options {
                    let Some(option_id) = opt
                        .get("optionId")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let label = opt
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(option_id)
                        .to_owned();
                    let kind = match opt.get("kind").and_then(Value::as_str) {
                        Some("allow_once") => PermissionOptionKind::AllowOnce,
                        Some("allow_always") => PermissionOptionKind::AllowAlways,
                        Some("reject_once") => PermissionOptionKind::RejectOnce,
                        Some("reject_always") => PermissionOptionKind::RejectAlways,
                        _ => PermissionOptionKind::Other,
                    };
                    parsed_options.push(PermissionOption {
                        id: option_id.to_owned(),
                        label,
                        kind,
                    });
                }
            }

            let msg_sid = params.get("sessionId").and_then(Value::as_str);
            let target_slot_id = if let Some(sid) = msg_sid {
                self.slots
                    .iter()
                    .find_map(|(&slot_id, slot)| slot.owns_session(sid).then_some(slot_id))
            } else if self.slots.len() == 1 {
                self.slots.keys().next().copied()
            } else {
                None
            };

            let Some(slot_id) = target_slot_id.filter(|_| !parsed_options.is_empty()) else {
                self.rpc.send_raw_json(
                    json!({
                        "jsonrpc": "2.0",
                        "id": rpc_id,
                        "result": {
                            "outcome": { "outcome": "cancelled" },
                        },
                    }),
                    None,
                );
                return;
            };

            let interaction_id = format!("perm-{}", self.next_interaction_seq);
            self.next_interaction_seq += 1;

            let slot = self.slots.get_mut(&slot_id).expect("verified slot_id");
            let detail = extract_permission_detail(tool_call.get("rawInput"));
            let locations = extract_acp_repo_paths(tool_call, &slot.repo_root);
            let (source_session_id, source_session_title) = msg_sid
                .and_then(|sid| slot.subagents.get(sid))
                .map(|sub| {
                    (
                        Some(sub.info.session_id.clone()),
                        Some(subagent_display_title(&sub.info)),
                    )
                })
                .unwrap_or((None, None));
            slot.pending_permissions.insert(
                interaction_id.clone(),
                PendingPermission {
                    rpc_id,
                    options: parsed_options.clone(),
                    session_id: msg_sid.map(ToOwned::to_owned),
                },
            );
            if slot
                .replay_buffer
                .as_ref()
                .is_some_and(|replay| replay.allow_live_preview)
            {
                slot.emit_replay_live_preview(Instant::now(), true);
            }
            slot.emit(AgentEvent::InteractionRequested(
                InteractionRequest::Permission {
                    id: interaction_id,
                    title,
                    detail,
                    locations,
                    options: parsed_options,
                    source_session_id,
                    source_session_title,
                },
            ));
            return;
        }

        // Unknown Agent -> Client JSON-RPC requests must receive -32601 so the agent never deadlocks.
        self.rpc.send_raw_json(
            json!({
                "jsonrpc": "2.0",
                "id": rpc_id,
                "error": {
                    "code": -32601,
                    "message": format!("Method not found: {method}"),
                },
            }),
            None,
        );
    }

    fn handle_elicitation_create(&mut self, rpc_id: Value, raw_line: &str) {
        let envelope: ElicitationCreateEnvelope = match serde_json::from_str(raw_line) {
            Ok(env) => env,
            Err(error) => {
                self.rpc.send_raw_json(
                    json!({
                        "jsonrpc": "2.0",
                        "id": rpc_id,
                        "error": {
                            "code": -32602,
                            "message": format!("Invalid elicitation params: {error}"),
                        },
                    }),
                    None,
                );
                return;
            }
        };

        let params = envelope.params.unwrap_or_default();
        let mode_ok = match params.mode.as_deref() {
            Some("form") => true,
            None => params.requested_schema.is_some(),
            Some(_) => false,
        };
        if !mode_ok {
            self.rpc.send_raw_json(
                json!({
                    "jsonrpc": "2.0",
                    "id": rpc_id,
                    "error": {
                        "code": -32602,
                        "message": "Unsupported elicitation mode",
                    },
                }),
                None,
            );
            return;
        }

        let schema = params.requested_schema.unwrap_or_default();
        let title = schema.title.as_deref().and_then(trimmed_non_empty);
        let description = schema.description.as_deref().and_then(trimmed_non_empty);
        let message = params
            .message
            .as_deref()
            .and_then(trimmed_non_empty)
            .or_else(|| title.clone())
            .unwrap_or_else(|| "Input requested".to_owned());
        let required_set: HashSet<String> = schema.required.into_iter().collect();
        let fields: Vec<FormField> = schema
            .properties
            .map(|p| p.0)
            .unwrap_or_default()
            .into_iter()
            .map(|(name, prop_schema)| {
                let required = required_set.contains(&name);
                parse_form_field(name, &prop_schema, required)
            })
            .collect();

        let msg_sid = params
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let target_slot_id = if let Some(sid) = msg_sid {
            self.slots
                .iter()
                .find_map(|(&slot_id, slot)| slot.owns_session(sid).then_some(slot_id))
        } else if self.slots.len() == 1 {
            self.slots.keys().next().copied()
        } else {
            None
        };

        let Some(slot_id) = target_slot_id else {
            self.rpc.send_raw_json(
                json!({
                    "jsonrpc": "2.0",
                    "id": rpc_id,
                    "result": {
                        "action": "cancel",
                    },
                }),
                None,
            );
            return;
        };

        let interaction_id = format!("elicit-{}", self.next_interaction_seq);
        self.next_interaction_seq += 1;

        let slot = self.slots.get_mut(&slot_id).expect("verified slot_id");
        let (source_session_id, source_session_title) = msg_sid
            .and_then(|sid| slot.subagents.get(sid))
            .map(|sub| {
                (
                    Some(sub.info.session_id.clone()),
                    Some(subagent_display_title(&sub.info)),
                )
            })
            .unwrap_or((None, None));
        slot.pending_elicitations.insert(
            interaction_id.clone(),
            PendingElicitation {
                rpc_id,
                session_id: msg_sid.map(ToOwned::to_owned),
            },
        );
        slot.emit(AgentEvent::InteractionRequested(InteractionRequest::Form {
            id: interaction_id,
            title,
            message,
            description,
            fields,
            source_session_id,
            source_session_title,
        }));
    }

    fn handle_agent_notification(&mut self, method: &str, params: Option<&Value>) {
        if method != "session/update" {
            return;
        }
        let Some(params) = params else {
            return;
        };

        let msg_sid = params.get("sessionId").and_then(Value::as_str);
        let target_slot_ids: Vec<u64> = if let Some(msg_sid) = msg_sid {
            let mut matched: Vec<u64> = self
                .slots
                .iter()
                .filter_map(|(&slot_id, slot)| slot.owns_session(msg_sid).then_some(slot_id))
                .collect();
            if matched.is_empty() {
                let awaiting_new: Vec<u64> = self
                    .slots
                    .iter()
                    .filter_map(|(&slot_id, slot)| {
                        (slot.replay_buffer.is_none()
                            && slot.session_id.is_none()
                            && self.rpc.pending.values().any(|(sid, kind)| {
                                *sid == Some(slot_id)
                                    && matches!(
                                        kind,
                                        PendingRpc::NewSession | PendingRpc::ForkViaNew { .. }
                                    )
                            }))
                        .then_some(slot_id)
                    })
                    .collect();
                if awaiting_new.len() == 1 {
                    matched = awaiting_new;
                }
            }
            matched
        } else if self.slots.len() == 1 {
            self.slots.keys().copied().collect()
        } else {
            Vec::new()
        };

        for slot_id in target_slot_ids {
            if let Some(slot) = self.slots.get_mut(&slot_id) {
                slot.handle_session_update(msg_sid, params, &self.caps);
            }
        }
    }

    fn handle_rpc_response(&mut self, rpc_id: &Value, message: &Value) -> bool {
        let Some(numeric_id) = rpc_id
            .as_u64()
            .or_else(|| rpc_id.as_str().and_then(|s| s.parse::<u64>().ok()))
        else {
            return false;
        };
        let Some((slot_id_opt, kind)) = self.rpc.pending.remove(&numeric_id) else {
            return false;
        };

        let error = message
            .get("error")
            .and_then(|err| serde_json::from_value::<JsonRpcError>(err.clone()).ok());
        let result = message.get("result");

        let Some(slot_id) = slot_id_opt else {
            match kind {
                PendingRpc::Initialize => {
                    if let Some(err) = error {
                        let msg = format_rpc_error("ACP initialize failed", &err);
                        self.fail_all_slots(&msg);
                        return true;
                    }
                    let init = result
                        .cloned()
                        .and_then(|val| serde_json::from_value::<AcpInitializeResult>(val).ok())
                        .unwrap_or_default();
                    let sc = &init.agent_capabilities.session_capabilities;
                    let meta_sources = [
                        sc.meta.as_ref(),
                        init.agent_capabilities.meta.as_ref(),
                        init.meta.as_ref(),
                    ];

                    let native_delete = capability_enabled(sc.delete.as_ref());
                    let session_delete_mode = if native_delete {
                        SessionDeleteMode::NativeRpc
                    } else if is_antigravity_acp_server(&init, &meta_sources)
                        && profile_eligible_for_agy_cli_delete(&self.launch.profile)
                    {
                        SessionDeleteMode::AgyCli
                    } else {
                        SessionDeleteMode::None
                    };

                    self.caps = HostCapabilities {
                        load_session: init.agent_capabilities.load_session,
                        supports_list_sessions: capability_enabled(sc.list.as_ref()),
                        supports_session_fork: capability_enabled(sc.fork.as_ref()),
                        supports_jetbrains_fork: has_meta_capability(
                            &meta_sources,
                            &["jetbrains", "air", "fork"],
                        ),
                        supports_set_title: capability_enabled(sc.title.as_ref()),
                        supports_rewind: capability_enabled(sc.rewind.as_ref())
                            || has_meta_capability(&meta_sources, &["rewind"])
                            || has_meta_capability(&meta_sources, &["jetbrains", "air", "rewind"]),
                        supports_image_prompt: init.agent_capabilities.prompt_capabilities.image,
                        supports_compaction: false,
                        session_delete_mode,
                        supports_session_close: capability_enabled(sc.close.as_ref()),
                        supports_session_read: has_meta_bool(
                            &meta_sources,
                            &["sessionRead", "supported"],
                        ),
                    };
                    self.initialized = true;

                    let slot_ids: Vec<u64> = self.slots.keys().copied().collect();
                    for slot_id in slot_ids {
                        self.begin_slot_session(slot_id);
                    }
                }
                PendingRpc::CloseBeforeCliDelete {
                    slot_id,
                    session_id,
                    repo_root,
                    cwd,
                } => {
                    self.spawn_agy_cli_delete(slot_id, session_id, repo_root, cwd);
                }
                PendingRpc::CloseSession => {}
                _ => {}
            }
            return false;
        };

        if let Some(slot) = self.slots.get_mut(&slot_id) {
            slot.handle_rpc_response(
                kind,
                result,
                error,
                &mut self.rpc,
                &self.caps,
                &self.deleted_session_ids,
            );
        }
        false
    }

    fn handle_delete_session_via_agy_cli(&mut self, slot_id: u64, path: PathBuf) {
        let session_id = path.to_string_lossy().trim().to_owned();
        if session_id.is_empty() {
            return;
        }
        if session_id.contains('\0') || session_id.contains(char::is_control) {
            if let Some(slot) = self.slots.get(&slot_id) {
                slot.emit(AgentEvent::SessionDeleted {
                    session_id,
                    error: Some("Invalid Antigravity session ID".into()),
                });
            }
            return;
        }
        let Some((repo_root, cwd)) = self
            .slots
            .get(&slot_id)
            .map(|slot| (slot.repo_root.clone(), slot.cwd.clone()))
        else {
            return;
        };

        let mut was_open = false;
        for slot in self.slots.values_mut() {
            if slot.session_id.as_deref() == Some(session_id.as_str()) {
                slot.session_id = None;
                was_open = true;
            }
        }

        if was_open && self.caps.supports_session_close {
            let sent = self.rpc.send_rpc_request(
                None,
                PendingRpc::CloseBeforeCliDelete {
                    slot_id,
                    session_id: session_id.clone(),
                    repo_root: repo_root.clone(),
                    cwd: cwd.clone(),
                },
                "session/close",
                json!({ "sessionId": session_id.clone() }),
                None,
            );
            if sent {
                return;
            }
        }

        self.spawn_agy_cli_delete(slot_id, session_id, repo_root, cwd);
    }

    fn spawn_agy_cli_delete(
        &self,
        slot_id: u64,
        session_id: String,
        repo_root: PathBuf,
        cwd: String,
    ) {
        let endpoint = self.endpoint.clone();
        let launch = self.launch.clone();
        let host_inputs = self.host_inputs.clone();
        let sid_for_thread = session_id.clone();
        let spawned = thread::Builder::new()
            .name("acp-agy-delete".into())
            .spawn(move || {
                let error =
                    run_agy_cli_delete(&endpoint, &launch, &repo_root, &cwd, &sid_for_thread).err();
                _ = host_inputs.send(HostInput::CliDeleteFinished {
                    slot_id,
                    session_id: sid_for_thread,
                    error,
                });
            });
        if let Err(err) = spawned
            && let Some(slot) = self.slots.get(&slot_id)
        {
            slot.emit(AgentEvent::SessionDeleted {
                session_id,
                error: Some(format!(
                    "Failed to start Antigravity session cleanup: {err}"
                )),
            });
        }
    }
}

struct AcpSessionSlot {
    slot_id: u64,
    events: async_channel::Sender<AgentEvent>,
    repo_root: PathBuf,
    cwd: String,
    initial_session_id: Option<String>,
    next_message_seq: u64,
    supports_compaction: bool,
    is_ready: bool,
    is_streaming: bool,
    is_compacting: bool,
    pending_list_sessions: bool,
    list_sessions_in_flight: bool,
    new_session_in_flight: bool,
    fresh_session_created_at: Option<(String, u64)>,
    session_id: Option<String>,
    session_name: Option<String>,
    model_config_id: Option<String>,
    thinking_config_id: Option<String>,
    mode_config_id: Option<String>,
    models: Vec<AgentModelInfo>,
    current_model: Option<AgentModelInfo>,
    thinking_levels: Vec<String>,
    thinking_level_choices: Vec<AgentConfigChoice>,
    current_thinking_level: Option<String>,
    modes: Vec<AgentModeInfo>,
    current_mode_id: Option<String>,
    extra_config_options: Vec<AgentConfigOption>,
    in_flight_set_model: usize,
    deferred_after_model_switch: Vec<DeferredConfigCommand>,
    transcript: Vec<TranscriptItem>,
    streaming_assistant: Option<StreamingAssistant>,
    last_usage: Option<AgentUsage>,
    replay_buffer: Option<ReplayState>,
    pending_permissions: HashMap<String, PendingPermission>,
    pending_elicitations: HashMap<String, PendingElicitation>,
    latest_cursor_id: Option<String>,
    last_assistant_message_id: Option<String>,
    user_turns: Vec<AcpUserTurn>,
    active_prompt_turn_idx: Option<usize>,
    available_commands: Vec<AgentCommandInfo>,
    active_compaction_summaries: HashMap<String, String>,
    read_only_session_id: Option<String>,
    session_messages: HashMap<String, usize>,
    subagents: BTreeMap<String, AcpSubagentSlot>,
    subagent_order: Vec<String>,
    suppressed_step_tool_ids: HashSet<String>,
}

impl AcpSessionSlot {
    fn new(
        slot_id: u64,
        events: async_channel::Sender<AgentEvent>,
        repo_root: PathBuf,
        cwd: String,
        initial_session_id: Option<String>,
    ) -> Self {
        Self {
            slot_id,
            events,
            repo_root,
            cwd,
            initial_session_id,
            next_message_seq: 1,
            supports_compaction: false,
            is_ready: false,
            is_streaming: false,
            is_compacting: false,
            pending_list_sessions: false,
            list_sessions_in_flight: false,
            new_session_in_flight: false,
            fresh_session_created_at: None,
            session_id: None,
            session_name: None,
            model_config_id: None,
            thinking_config_id: None,
            mode_config_id: None,
            models: Vec::new(),
            current_model: None,
            thinking_levels: Vec::new(),
            thinking_level_choices: Vec::new(),
            current_thinking_level: None,
            modes: Vec::new(),
            current_mode_id: None,
            extra_config_options: Vec::new(),
            in_flight_set_model: 0,
            deferred_after_model_switch: Vec::new(),
            transcript: Vec::new(),
            streaming_assistant: None,
            last_usage: None,
            replay_buffer: None,
            pending_permissions: HashMap::new(),
            pending_elicitations: HashMap::new(),
            latest_cursor_id: None,
            last_assistant_message_id: None,
            user_turns: Vec::new(),
            active_prompt_turn_idx: None,
            available_commands: Vec::new(),
            active_compaction_summaries: HashMap::new(),
            read_only_session_id: None,
            session_messages: HashMap::new(),
            subagents: BTreeMap::new(),
            subagent_order: Vec::new(),
            suppressed_step_tool_ids: HashSet::new(),
        }
    }

    fn owns_session(&self, session_id: &str) -> bool {
        if let Some(replay) = &self.replay_buffer {
            replay.requested_session_id == session_id || replay.subagents.contains_key(session_id)
        } else {
            self.session_id.as_deref() == Some(session_id)
                || self.read_only_session_id.as_deref() == Some(session_id)
                || self.subagents.contains_key(session_id)
        }
    }

    fn emit(&self, event: AgentEvent) {
        _ = self.events.send_blocking(event);
    }

    fn next_msg_id(&mut self) -> String {
        alloc_msg_id(&mut self.next_message_seq)
    }

    fn close_previous_session_if_needed(
        &self,
        previous_session_id: Option<String>,
        current_session_id: Option<&str>,
        rpc: &mut RpcMessenger,
        caps: &HostCapabilities,
    ) {
        if caps.supports_session_close
            && !self.is_streaming
            && let Some(prev_sid) = previous_session_id
            && !prev_sid.is_empty()
            && Some(prev_sid.as_str()) != current_session_id
        {
            rpc.send_rpc_request(
                None,
                PendingRpc::CloseSession,
                "session/close",
                json!({ "sessionId": prev_sid }),
                Some(&self.events),
            );
        }
    }

    fn send_new_session(&mut self, rpc: &mut RpcMessenger) {
        self.new_session_in_flight = true;
        self.replay_buffer = None;
        rpc.send_rpc_request(
            Some(self.slot_id),
            PendingRpc::NewSession,
            "session/new",
            json!({
                "cwd": self.cwd,
                "mcpServers": [],
            }),
            Some(&self.events),
        );
    }

    fn send_load_session(
        &mut self,
        session_id: String,
        initial_restore: bool,
        previous_session_id: Option<String>,
        rpc: &mut RpcMessenger,
    ) {
        self.replay_buffer = Some(ReplayState {
            requested_session_id: session_id.clone(),
            allow_live_preview: true,
            ..Default::default()
        });
        rpc.send_rpc_request(
            Some(self.slot_id),
            PendingRpc::LoadSession {
                requested_id: session_id.clone(),
                initial_restore,
                previous_session_id,
            },
            "session/load",
            json!({
                "sessionId": session_id,
                "cwd": self.cwd,
                "mcpServers": [],
            }),
            Some(&self.events),
        );
    }

    fn current_capabilities(&self, host_caps: &HostCapabilities) -> AgentCapabilities {
        let mut caps = AcpDriver::capabilities_spec();
        caps.supports_fork = true;
        caps.supports_compaction = self.supports_compaction || host_caps.supports_compaction;
        caps.supports_session_fork = host_caps.supports_session_fork;
        caps.supports_session_rename = host_caps.supports_set_title;
        caps.supports_model_selection = !self.models.is_empty() || self.model_config_id.is_some();
        caps.supports_thinking_level = self.thinking_config_id.is_some()
            && (!self.thinking_levels.is_empty() || !self.thinking_level_choices.is_empty());
        caps.supports_modes = !self.modes.is_empty() || self.mode_config_id.is_some();
        caps.supports_session_delete = host_caps.supports_session_delete();
        caps.supports_session_close = host_caps.supports_session_close;
        caps.supports_session_read = host_caps.supports_session_read;
        caps.supports_in_place_rewind = host_caps.supports_rewind;
        caps
    }

    fn is_turn_fork_eligible(&self, turn: &AcpUserTurn, caps: &HostCapabilities) -> bool {
        if turn.is_first {
            return true;
        }
        (caps.supports_rewind
            && (turn.user_message_id.is_some() || turn.before_cursor_id.is_some()))
            || (caps.supports_session_fork
                && (turn.before_cursor_id.is_some() || turn.prev_cursor_id.is_some()))
            || ((caps.supports_session_fork || caps.supports_jetbrains_fork)
                && turn.prev_message_id.is_some())
    }

    fn eligible_fork_messages(&self, caps: &HostCapabilities) -> Vec<ForkMessage> {
        self.user_turns
            .iter()
            .filter(|turn| self.is_turn_fork_eligible(turn, caps))
            .map(|turn| ForkMessage {
                entry_id: turn.entry_id.clone(),
                text: turn.text.clone(),
            })
            .collect()
    }

    fn current_snapshot(&self) -> AgentSessionSnapshot {
        AgentSessionSnapshot {
            session_id: self.session_id.clone(),
            session_file: None,
            session_name: self.session_name.clone(),
            model: self.current_model.clone(),
            thinking_level: self.current_thinking_level.clone(),
            is_streaming: self.is_streaming,
            is_compacting: self.is_compacting,
            auto_compaction_enabled: false,
            message_count: self.transcript.len(),
            pending_message_count: 0,
        }
    }

    fn send_prompt_request(
        &mut self,
        text: String,
        images: Vec<AgentImage>,
        is_compaction: bool,
        rpc: &mut RpcMessenger,
        caps: &HostCapabilities,
    ) {
        if self
            .replay_buffer
            .as_ref()
            .is_some_and(|replay| replay.allow_live_preview)
        {
            let error = "Session is still loading; please wait or stop the active turn.".to_owned();
            if is_compaction {
                self.emit(AgentEvent::CompactionEnded {
                    reason: "manual".into(),
                    summary: None,
                    aborted: false,
                    will_retry: false,
                    error_message: Some(error.clone()),
                });
            } else {
                self.emit(AgentEvent::PromptRejected {
                    message: text,
                    error: error.clone(),
                });
            }
            self.emit(AgentEvent::Error(error));
            return;
        }
        let Some(session_id) = self.session_id.clone() else {
            let error = "ACP session is not initialized yet".to_owned();
            if is_compaction {
                self.emit(AgentEvent::CompactionEnded {
                    reason: "manual".into(),
                    summary: None,
                    aborted: false,
                    will_retry: false,
                    error_message: Some(error.clone()),
                });
            } else {
                self.emit(AgentEvent::PromptRejected {
                    message: text,
                    error: error.clone(),
                });
            }
            self.emit(AgentEvent::Error(error));
            return;
        };

        if !images.is_empty() && !caps.supports_image_prompt {
            let error = "This ACP agent does not support image attachments.".to_owned();
            self.emit(AgentEvent::PromptRejected {
                message: text,
                error: error.clone(),
            });
            self.emit(AgentEvent::Error(error));
            return;
        }

        let image_count = images.len();
        let mut prompt = Vec::new();
        if !text.is_empty() || image_count == 0 {
            prompt.push(json!({
                "type": "text",
                "text": text,
            }));
        }
        for img in images {
            prompt.push(json!({
                "type": "image",
                "data": img.data,
                "mimeType": img.mime_type,
            }));
        }

        let display_text = if image_count == 0 {
            text.clone()
        } else {
            let marker = if image_count == 1 {
                "[1 image attached]".to_owned()
            } else {
                format!("[{image_count} images attached]")
            };
            if text.trim().is_empty() {
                marker
            } else {
                format!("{text}\n{marker}")
            }
        };

        if is_compaction {
            self.is_compacting = true;
            self.emit(AgentEvent::RunStateChanged(AgentRunState::Compacting));
            self.emit(AgentEvent::CompactionStarted {
                reason: "manual".into(),
            });
        }

        let transcript_index = self.transcript.len();
        let is_first = self.user_turns.is_empty();
        let turn_idx = self.user_turns.len();
        let entry_id = format!("acp-turn-{turn_idx}");
        self.user_turns.push(AcpUserTurn {
            entry_id: entry_id.clone(),
            transcript_index,
            text: text.clone(),
            is_first,
            prev_cursor_id: self.latest_cursor_id.clone(),
            prev_message_id: self.last_assistant_message_id.clone(),
            user_message_id: None,
            before_cursor_id: None,
            before_cursor_rewindable: false,
        });
        self.active_prompt_turn_idx = Some(turn_idx);

        let user_id = self.next_msg_id();
        let user_item = TranscriptItem::User {
            id: user_id.clone(),
            text: display_text,
            timestamp_ms: Some(current_unix_ms()),
        };
        self.transcript.push(user_item.clone());
        self.emit(AgentEvent::MessageStarted { item: user_item });
        self.is_streaming = true;
        if !is_compaction {
            self.emit(AgentEvent::RunStateChanged(AgentRunState::Streaming));
        }

        rpc.send_rpc_request(
            Some(self.slot_id),
            PendingRpc::Prompt {
                session_id: session_id.clone(),
                prompt_text: text,
                is_compaction,
                optimistic_user_id: Some(user_id),
                optimistic_turn_entry_id: Some(entry_id),
                started_at: Instant::now(),
            },
            "session/prompt",
            json!({
                "sessionId": session_id,
                "prompt": prompt,
            }),
            Some(&self.events),
        );
    }

    fn handle_command(
        &mut self,
        command: AgentCommand,
        rpc: &mut RpcMessenger,
        caps: &HostCapabilities,
        initialized: bool,
    ) {
        match command {
            AgentCommand::Prompt { text, images, .. } => {
                self.send_prompt_request(text, images, false, rpc, caps);
            }
            AgentCommand::Compact {
                custom_instructions,
            } => {
                let text = match custom_instructions
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(trimmed) => format!("/compact {trimmed}"),
                    None => "/compact".to_owned(),
                };
                self.send_prompt_request(text, Vec::new(), true, rpc, caps);
            }
            AgentCommand::Abort => {
                self.cancel_all_pending_permissions(rpc);
                let target_session_id = self
                    .replay_buffer
                    .as_ref()
                    .filter(|replay| replay.allow_live_preview)
                    .map(|replay| replay.requested_session_id.as_str())
                    .or(self.session_id.as_deref());
                if let Some(session_id) = target_session_id {
                    rpc.send_rpc_notification(
                        "session/cancel",
                        json!({ "sessionId": session_id }),
                        Some(&self.events),
                    );
                }
            }
            AgentCommand::NewSession => {
                self.cancel_all_pending_permissions(rpc);
                let was_streaming = self.is_streaming;
                let previous_session_id = self.session_id.clone();
                self.reset_conversation_state(caps);
                if !was_streaming {
                    self.close_previous_session_if_needed(previous_session_id, None, rpc, caps);
                }
                self.emit(AgentEvent::PlanUpdated(Vec::new()));
                self.send_new_session(rpc);
            }
            AgentCommand::SwitchSession { path } => {
                self.cancel_all_pending_permissions(rpc);
                if !caps.load_session {
                    let msg =
                        "This ACP agent does not support loading existing sessions".to_owned();
                    self.emit(AgentEvent::SwitchSessionAborted {
                        error: Some(msg.clone()),
                    });
                    self.emit(AgentEvent::RunStateChanged(AgentRunState::Failed(
                        msg.clone(),
                    )));
                    self.emit(AgentEvent::Error(msg));
                    return;
                }
                let previous_session_id = self.session_id.clone();
                let session_id = path.to_string_lossy().into_owned();
                self.send_load_session(session_id, false, previous_session_id, rpc);
            }
            AgentCommand::SetModel { provider, model_id } => {
                let Some(session_id) = self.session_id.clone() else {
                    return;
                };
                self.deferred_after_model_switch.clear();
                let sent = if let Some(config_id) = self.model_config_id.clone() {
                    rpc.send_rpc_request(
                        Some(self.slot_id),
                        PendingRpc::SetModel {
                            model_id: model_id.clone(),
                            provider,
                        },
                        "session/set_config_option",
                        json!({
                            "sessionId": session_id,
                            "configId": config_id,
                            "value": model_id,
                        }),
                        Some(&self.events),
                    )
                } else {
                    rpc.send_rpc_request(
                        Some(self.slot_id),
                        PendingRpc::SetModel {
                            model_id: model_id.clone(),
                            provider,
                        },
                        "session/set_model",
                        json!({
                            "sessionId": session_id,
                            "modelId": model_id,
                        }),
                        Some(&self.events),
                    )
                };
                if sent {
                    self.in_flight_set_model += 1;
                }
            }
            AgentCommand::SetThinkingLevel { level } => {
                let Some(session_id) = self.session_id.clone() else {
                    return;
                };
                if self.in_flight_set_model > 0 {
                    if let Some(slot) = self
                        .deferred_after_model_switch
                        .iter_mut()
                        .find(|cmd| matches!(cmd, DeferredConfigCommand::SetThinkingLevel { .. }))
                    {
                        *slot = DeferredConfigCommand::SetThinkingLevel { level };
                    } else {
                        self.deferred_after_model_switch
                            .push(DeferredConfigCommand::SetThinkingLevel { level });
                    }
                    return;
                }
                if let Some(config_id) = self.thinking_config_id.clone() {
                    rpc.send_rpc_request(
                        Some(self.slot_id),
                        PendingRpc::SetThinkingLevel {
                            level: level.clone(),
                        },
                        "session/set_config_option",
                        json!({
                            "sessionId": session_id,
                            "configId": config_id,
                            "value": level,
                        }),
                        Some(&self.events),
                    );
                } else {
                    self.emit_config_updates(caps);
                }
            }
            AgentCommand::SetMode { mode_id } => {
                let Some(session_id) = self.session_id.clone() else {
                    return;
                };
                if let Some(config_id) = self.mode_config_id.clone() {
                    rpc.send_rpc_request(
                        Some(self.slot_id),
                        PendingRpc::SetMode {
                            mode_id: mode_id.clone(),
                        },
                        "session/set_config_option",
                        json!({
                            "sessionId": session_id,
                            "configId": config_id,
                            "value": mode_id,
                        }),
                        Some(&self.events),
                    );
                } else {
                    rpc.send_rpc_request(
                        Some(self.slot_id),
                        PendingRpc::SetMode {
                            mode_id: mode_id.clone(),
                        },
                        "session/set_mode",
                        json!({
                            "sessionId": session_id,
                            "modeId": mode_id,
                        }),
                        Some(&self.events),
                    );
                }
            }
            AgentCommand::SetConfigOption { config_id, value } => {
                let Some(session_id) = self.session_id.clone() else {
                    return;
                };
                if self.in_flight_set_model > 0 {
                    if let Some(slot) = self.deferred_after_model_switch.iter_mut().find(|cmd| {
                        matches!(
                            cmd,
                            DeferredConfigCommand::SetConfigOption { config_id: id, .. } if id == &config_id
                        )
                    }) {
                        *slot = DeferredConfigCommand::SetConfigOption { config_id, value };
                    } else {
                        self.deferred_after_model_switch
                            .push(DeferredConfigCommand::SetConfigOption { config_id, value });
                    }
                    return;
                }
                rpc.send_rpc_request(
                    Some(self.slot_id),
                    PendingRpc::SetConfigOption,
                    "session/set_config_option",
                    json!({
                        "sessionId": session_id,
                        "configId": config_id,
                        "value": value,
                    }),
                    Some(&self.events),
                );
            }
            AgentCommand::RespondInteraction(response) => {
                self.handle_interaction_response(response, rpc);
            }
            AgentCommand::ListSessions => {
                if !initialized || self.new_session_in_flight {
                    self.pending_list_sessions = true;
                    return;
                }
                if !caps.supports_list_sessions {
                    self.emit(AgentEvent::SessionsListed {
                        sessions: Vec::new(),
                        next_cursor: None,
                        append: false,
                    });
                    return;
                }
                if self.list_sessions_in_flight {
                    self.pending_list_sessions = true;
                    return;
                }
                self.list_sessions_in_flight = true;
                rpc.send_rpc_request(
                    Some(self.slot_id),
                    PendingRpc::ListSessions {
                        append: false,
                        empty_pages_skipped: 0,
                        seen_cursors: Vec::new(),
                    },
                    "session/list",
                    json!({ "cwd": self.cwd }),
                    Some(&self.events),
                );
            }
            AgentCommand::ListSessionsMore { cursor } => {
                let cursor = cursor.trim().to_owned();
                if !initialized || !caps.supports_list_sessions || cursor.is_empty() {
                    self.emit(AgentEvent::SessionsListed {
                        sessions: Vec::new(),
                        next_cursor: None,
                        append: true,
                    });
                    return;
                }
                rpc.send_rpc_request(
                    Some(self.slot_id),
                    PendingRpc::ListSessions {
                        append: true,
                        empty_pages_skipped: 0,
                        seen_cursors: vec![cursor.clone()],
                    },
                    "session/list",
                    json!({
                        "cwd": self.cwd,
                        "cursor": cursor,
                    }),
                    Some(&self.events),
                );
            }
            AgentCommand::SetSessionName { name } => {
                if caps.supports_set_title
                    && let Some(session_id) = self.session_id.clone()
                {
                    rpc.send_rpc_request(
                        Some(self.slot_id),
                        PendingRpc::SetSessionTitle {
                            title: name.clone(),
                        },
                        "session/set_title",
                        json!({
                            "sessionId": session_id,
                            "title": name,
                        }),
                        Some(&self.events),
                    );
                } else {
                    self.session_name = Some(name.clone());
                    self.emit(AgentEvent::SessionInfoChanged {
                        name: Some(name),
                        session_id: self.session_id.clone(),
                        session_file: None,
                    });
                }
            }
            AgentCommand::ForkSession => {
                let Some(session_id) = self
                    .read_only_session_id
                    .clone()
                    .or_else(|| self.session_id.clone())
                else {
                    return;
                };
                rpc.send_rpc_request(
                    Some(self.slot_id),
                    PendingRpc::ForkSession,
                    "session/fork",
                    json!({
                        "sessionId": session_id,
                        "cwd": self.cwd,
                        "mcpServers": [],
                    }),
                    Some(&self.events),
                );
            }
            AgentCommand::ReadSession { session_id } => {
                let trimmed = session_id.trim().to_owned();
                if trimmed.is_empty() {
                    return;
                }
                self.read_only_session_id = Some(trimmed.clone());
                self.replay_buffer = Some(ReplayState {
                    requested_session_id: trimmed.clone(),
                    ..Default::default()
                });
                rpc.send_rpc_request(
                    Some(self.slot_id),
                    PendingRpc::ReadSession {
                        requested_id: trimmed.clone(),
                    },
                    "_session/read",
                    json!({
                        "sessionId": trimmed,
                        "cwd": self.cwd,
                    }),
                    Some(&self.events),
                );
            }
            AgentCommand::DeleteSession { path } => {
                let session_id = path.to_string_lossy().trim().to_owned();
                if session_id.is_empty() {
                    return;
                }
                if caps.session_delete_mode != SessionDeleteMode::NativeRpc {
                    self.emit(AgentEvent::SessionDeleted {
                        session_id,
                        error: Some("This ACP agent does not support deleting sessions".into()),
                    });
                    return;
                }
                rpc.send_rpc_request(
                    Some(self.slot_id),
                    PendingRpc::DeleteSession {
                        session_id: session_id.clone(),
                    },
                    "session/delete",
                    json!({ "sessionId": session_id }),
                    Some(&self.events),
                );
            }
            AgentCommand::CloseSession { session_id } => {
                let trimmed = session_id.trim().to_owned();
                if caps.supports_session_close && !trimmed.is_empty() {
                    if self.session_id.as_deref() == Some(trimmed.as_str()) {
                        self.session_id = None;
                    }
                    rpc.send_rpc_request(
                        None,
                        PendingRpc::CloseSession,
                        "session/close",
                        json!({ "sessionId": trimmed }),
                        Some(&self.events),
                    );
                }
            }
            AgentCommand::CancelSubagent { session_id } => {
                let trimmed = session_id.trim().to_owned();
                if !trimmed.is_empty() {
                    self.cancel_subagent_pending_permissions(&trimmed, rpc);
                    rpc.send_rpc_notification(
                        "session/cancel",
                        json!({ "sessionId": trimmed }),
                        Some(&self.events),
                    );
                }
            }
            AgentCommand::PromptSubagent {
                session_id,
                text,
                images,
            } => {
                self.send_subagent_prompt_request(session_id, text, images, rpc, caps);
            }
            AgentCommand::Fork { entry_id } => {
                self.handle_fork_at_message(&entry_id, rpc, caps);
            }
            AgentCommand::RefreshState => {
                if self.is_ready {
                    let mut messages = self.transcript.clone();
                    if let Some(assistant) = &self.streaming_assistant {
                        messages.push(TranscriptItem::Assistant {
                            id: assistant.id.clone(),
                            blocks: assistant.blocks.clone(),
                            model: self.current_model.as_ref().map(|m| m.id.clone()),
                            provider: self
                                .current_model
                                .as_ref()
                                .map(|m| m.provider.clone())
                                .filter(|p| !p.is_empty()),
                            usage: assistant.usage.clone(),
                            stop_reason: None,
                            error_message: None,
                            streaming: true,
                            timestamp_ms: None,
                            duration_ms: None,
                        });
                    }
                    self.emit(AgentEvent::Ready {
                        state: self.current_snapshot(),
                        models: self.models.clone(),
                        thinking_levels: self.thinking_levels.clone(),
                        messages,
                    });
                    self.emit(AgentEvent::ThinkingLevelChoicesUpdated(
                        self.thinking_level_choices.clone(),
                    ));
                    if let Some(usage) = &self.last_usage {
                        self.emit(AgentEvent::UsageUpdated(usage.clone()));
                    }
                    self.emit(AgentEvent::ModesUpdated {
                        modes: self.modes.clone(),
                        current_mode_id: self.current_mode_id.clone(),
                    });
                    self.emit(AgentEvent::ConfigOptionsUpdated(
                        self.extra_config_options.clone(),
                    ));
                    self.emit(AgentEvent::CapabilitiesUpdated(
                        self.current_capabilities(caps),
                    ));
                    if !self.available_commands.is_empty() {
                        self.emit(AgentEvent::AvailableCommandsUpdated(
                            self.available_commands.clone(),
                        ));
                    }
                    self.emit(AgentEvent::ForkMessagesUpdated(
                        self.eligible_fork_messages(caps),
                    ));
                    self.emit_subagent_histories();
                }
            }
            AgentCommand::SetAutoCompaction { .. }
            | AgentCommand::SetAutoRetry { .. }
            | AgentCommand::AbortRetry
            | AgentCommand::ClearQueue
            | AgentCommand::Shutdown => {}
        }
    }

    fn handle_fork_at_message(
        &mut self,
        entry_id: &str,
        rpc: &mut RpcMessenger,
        caps: &HostCapabilities,
    ) {
        let Some(turn_idx) = self
            .user_turns
            .iter()
            .position(|turn| turn.entry_id == entry_id)
        else {
            let msg = format!("Cannot fork at unknown message '{entry_id}'");
            self.emit(AgentEvent::ForkFailed { error: msg.clone() });
            self.emit(AgentEvent::Error(msg));
            return;
        };
        let turn = self.user_turns[turn_idx].clone();
        if turn.is_first {
            rpc.send_rpc_request(
                Some(self.slot_id),
                PendingRpc::ForkViaNew {
                    restored_text: turn.text,
                },
                "session/new",
                json!({
                    "cwd": self.cwd,
                    "mcpServers": [],
                }),
                Some(&self.events),
            );
            return;
        }

        let Some(session_id) = self.session_id.clone() else {
            let msg = "ACP session is not initialized yet".to_owned();
            self.emit(AgentEvent::ForkFailed { error: msg.clone() });
            self.emit(AgentEvent::Error(msg));
            return;
        };
        if caps.supports_rewind
            && (turn.before_cursor_id.is_some() || turn.user_message_id.is_some())
        {
            if let Some(cid) = turn
                .before_cursor_id
                .clone()
                .filter(|_| turn.before_cursor_rewindable || turn.user_message_id.is_none())
            {
                rpc.send_rpc_request(
                    Some(self.slot_id),
                    PendingRpc::RewindToMessage {
                        turn_idx,
                        transcript_index: turn.transcript_index,
                        restored_text: turn.text,
                        prev_cursor_id: turn.prev_cursor_id,
                        prev_message_id: turn.prev_message_id,
                    },
                    "_session/rewind",
                    json!({
                        "sessionId": session_id,
                        "cursorId": cid,
                    }),
                    Some(&self.events),
                );
                return;
            } else if let Some(message_id) = turn.user_message_id.clone() {
                rpc.send_rpc_request(
                    Some(self.slot_id),
                    PendingRpc::RewindToMessage {
                        turn_idx,
                        transcript_index: turn.transcript_index,
                        restored_text: turn.text,
                        prev_cursor_id: turn.prev_cursor_id,
                        prev_message_id: turn.prev_message_id,
                    },
                    "_session/rewind",
                    json!({
                        "sessionId": session_id,
                        "messageId": message_id,
                    }),
                    Some(&self.events),
                );
                return;
            }
        }

        if caps.supports_session_fork
            && let Some(cursor_id) = turn
                .before_cursor_id
                .clone()
                .or_else(|| turn.prev_cursor_id.clone())
        {
            rpc.send_rpc_request(
                Some(self.slot_id),
                PendingRpc::ForkAtMessage {
                    turn_idx,
                    transcript_index: turn.transcript_index,
                    restored_text: turn.text,
                    prev_cursor_id: turn.prev_cursor_id,
                    prev_message_id: turn.prev_message_id,
                },
                "session/fork",
                json!({
                    "sessionId": session_id,
                    "cwd": self.cwd,
                    "mcpServers": [],
                    "cursorId": cursor_id,
                }),
                Some(&self.events),
            );
            return;
        }

        if (caps.supports_session_fork || caps.supports_jetbrains_fork)
            && let Some(message_id) = turn.prev_message_id.clone()
        {
            let fork_meta = json!({
                "version": 1,
                "inclusive": true,
                "messageId": message_id,
            });
            rpc.send_rpc_request(
                Some(self.slot_id),
                PendingRpc::ForkAtMessage {
                    turn_idx,
                    transcript_index: turn.transcript_index,
                    restored_text: turn.text,
                    prev_cursor_id: turn.prev_cursor_id,
                    prev_message_id: turn.prev_message_id,
                },
                "session/fork",
                json!({
                    "sessionId": session_id,
                    "cwd": self.cwd,
                    "mcpServers": [],
                    "_meta": {
                        "jetbrains.air.fork": fork_meta.clone(),
                        "jetbrains": {
                            "air": {
                                "fork": fork_meta,
                            }
                        }
                    }
                }),
                Some(&self.events),
            );
            return;
        }

        let msg = "This ACP session does not support forking at that message".to_owned();
        self.emit(AgentEvent::ForkFailed { error: msg.clone() });
        self.emit(AgentEvent::Error(msg));
    }

    fn reset_conversation_state(&mut self, caps: &HostCapabilities) {
        self.is_ready = false;
        self.session_id = None;
        self.transcript.clear();
        self.streaming_assistant = None;
        self.last_usage = None;
        self.is_streaming = false;
        self.is_compacting = false;
        self.supports_compaction = caps.supports_compaction;
        self.available_commands.clear();
        self.active_compaction_summaries.clear();
        self.read_only_session_id = None;
        self.fresh_session_created_at = None;
        self.session_name = None;
        self.replay_buffer = None;
        self.latest_cursor_id = None;
        self.last_assistant_message_id = None;
        self.user_turns.clear();
        self.active_prompt_turn_idx = None;
        self.session_messages.clear();
        self.subagents.clear();
        self.subagent_order.clear();
        self.suppressed_step_tool_ids.clear();
    }

    fn cancel_subagent_pending_permissions(&mut self, session_id: &str, rpc: &RpcMessenger) {
        let matching_keys: Vec<String> = self
            .pending_permissions
            .iter()
            .filter_map(|(key, entry)| {
                entry
                    .session_id
                    .as_deref()
                    .filter(|perm_sid| {
                        is_subagent_or_descendant(&self.subagents, perm_sid, session_id)
                    })
                    .map(|_| key.clone())
            })
            .collect();
        for key in matching_keys {
            if let Some(entry) = self.pending_permissions.remove(&key) {
                rpc.send_raw_json(
                    json!({
                        "jsonrpc": "2.0",
                        "id": entry.rpc_id,
                        "result": {
                            "outcome": { "outcome": "cancelled" },
                        },
                    }),
                    None,
                );
            }
        }

        let matching_elicitations: Vec<String> = self
            .pending_elicitations
            .iter()
            .filter_map(|(key, entry)| {
                entry
                    .session_id
                    .as_deref()
                    .filter(|elicit_sid| {
                        is_subagent_or_descendant(&self.subagents, elicit_sid, session_id)
                    })
                    .map(|_| key.clone())
            })
            .collect();
        for key in matching_elicitations {
            if let Some(entry) = self.pending_elicitations.remove(&key) {
                rpc.send_raw_json(
                    json!({
                        "jsonrpc": "2.0",
                        "id": entry.rpc_id,
                        "result": {
                            "action": "cancel",
                        },
                    }),
                    None,
                );
            }
        }
    }

    fn emit_subagent_histories(&self) {
        for sid in &self.subagent_order {
            let Some(sub) = self.subagents.get(sid) else {
                continue;
            };
            let mut messages = sub.transcript.clone();
            if let Some(assistant) = &sub.streaming_assistant {
                messages.push(TranscriptItem::Assistant {
                    id: assistant.id.clone(),
                    blocks: assistant.blocks.clone(),
                    model: sub.info.model.as_ref().map(|m| m.id.clone()),
                    provider: sub
                        .info
                        .model
                        .as_ref()
                        .map(|m| m.provider.clone())
                        .filter(|p| !p.is_empty()),
                    usage: assistant.usage.clone(),
                    stop_reason: None,
                    error_message: None,
                    streaming: true,
                    timestamp_ms: None,
                    duration_ms: None,
                });
            }
            self.emit(AgentEvent::SubagentHistoryLoaded {
                info: sub.info.clone(),
                messages,
                plan: sub.plan_entries.clone(),
                usage: sub.last_usage.clone(),
            });
        }
    }

    fn send_subagent_prompt_request(
        &mut self,
        session_id: String,
        text: String,
        images: Vec<AgentImage>,
        rpc: &mut RpcMessenger,
        caps: &HostCapabilities,
    ) {
        let trimmed_sid = session_id.trim().to_owned();
        let Some(sub) = self.subagents.get(&trimmed_sid) else {
            let error = format!("Subagent session '{trimmed_sid}' was not found.");
            self.emit(AgentEvent::SubagentEvent {
                session_id: trimmed_sid,
                event: Box::new(AgentEvent::PromptRejected {
                    message: text,
                    error: error.clone(),
                }),
            });
            self.emit(AgentEvent::Error(error));
            return;
        };
        if !sub.info.capabilities.can_prompt {
            let error = "This subagent session does not accept direct prompts.".to_owned();
            self.emit(AgentEvent::SubagentEvent {
                session_id: trimmed_sid,
                event: Box::new(AgentEvent::PromptRejected {
                    message: text,
                    error: error.clone(),
                }),
            });
            self.emit(AgentEvent::Error(error));
            return;
        }
        if !images.is_empty() && !caps.supports_image_prompt {
            let error = "This ACP agent does not support image attachments.".to_owned();
            self.emit(AgentEvent::SubagentEvent {
                session_id: trimmed_sid,
                event: Box::new(AgentEvent::PromptRejected {
                    message: text,
                    error: error.clone(),
                }),
            });
            self.emit(AgentEvent::Error(error));
            return;
        }

        let image_count = images.len();
        let mut prompt = Vec::new();
        if !text.is_empty() || image_count == 0 {
            prompt.push(json!({
                "type": "text",
                "text": text,
            }));
        }
        for img in images {
            prompt.push(json!({
                "type": "image",
                "data": img.data,
                "mimeType": img.mime_type,
            }));
        }
        let display_text = if image_count == 0 {
            text.clone()
        } else {
            let marker = if image_count == 1 {
                "[1 image attached]".to_owned()
            } else {
                format!("[{image_count} images attached]")
            };
            if text.trim().is_empty() {
                marker
            } else {
                format!("{text}\n{marker}")
            }
        };

        let user_id = self.next_msg_id();
        let user_item = TranscriptItem::User {
            id: user_id.clone(),
            text: display_text,
            timestamp_ms: Some(current_unix_ms()),
        };
        let sub = self
            .subagents
            .get_mut(&trimmed_sid)
            .expect("verified subagent exists");
        sub.transcript.push(user_item.clone());
        sub.is_streaming = true;
        sub.info.state = SubagentState::Running;
        let updated_info = sub.info.clone();

        self.emit(AgentEvent::SubagentUpdated(updated_info));
        self.emit(AgentEvent::SubagentEvent {
            session_id: trimmed_sid.clone(),
            event: Box::new(AgentEvent::MessageStarted { item: user_item }),
        });
        self.emit(AgentEvent::SubagentEvent {
            session_id: trimmed_sid.clone(),
            event: Box::new(AgentEvent::RunStateChanged(AgentRunState::Streaming)),
        });

        rpc.send_rpc_request(
            Some(self.slot_id),
            PendingRpc::SubagentPrompt {
                session_id: trimmed_sid.clone(),
                prompt_text: text,
                optimistic_user_id: Some(user_id),
                started_at: Instant::now(),
            },
            "session/prompt",
            json!({
                "sessionId": trimmed_sid,
                "prompt": prompt,
            }),
            Some(&self.events),
        );
    }

    fn handle_interaction_response(&mut self, response: InteractionResponse, rpc: &RpcMessenger) {
        match response {
            InteractionResponse::Value { id, value } => {
                let Some(pending) = self.pending_permissions.remove(&id) else {
                    return;
                };
                let outcome = pending
                    .options
                    .iter()
                    .find(|opt| opt.id == value || opt.label == value)
                    .map(|opt| {
                        json!({
                            "outcome": "selected",
                            "optionId": opt.id,
                        })
                    })
                    .unwrap_or_else(|| json!({ "outcome": "cancelled" }));
                rpc.send_raw_json(
                    json!({
                        "jsonrpc": "2.0",
                        "id": pending.rpc_id,
                        "result": { "outcome": outcome },
                    }),
                    Some(&self.events),
                );
            }
            InteractionResponse::Confirm { id, confirmed } => {
                let Some(pending) = self.pending_permissions.remove(&id) else {
                    return;
                };
                let outcome = if confirmed {
                    pending
                        .options
                        .iter()
                        .find(|opt| {
                            matches!(
                                opt.kind,
                                PermissionOptionKind::AllowOnce | PermissionOptionKind::AllowAlways
                            )
                        })
                        .or_else(|| pending.options.first())
                        .map(|opt| {
                            json!({
                                "outcome": "selected",
                                "optionId": opt.id,
                            })
                        })
                        .unwrap_or_else(|| json!({ "outcome": "cancelled" }))
                } else {
                    json!({ "outcome": "cancelled" })
                };
                rpc.send_raw_json(
                    json!({
                        "jsonrpc": "2.0",
                        "id": pending.rpc_id,
                        "result": { "outcome": outcome },
                    }),
                    Some(&self.events),
                );
            }
            InteractionResponse::FormAccept { id, content } => {
                let Some(pending) = self.pending_elicitations.remove(&id) else {
                    return;
                };
                rpc.send_raw_json(
                    json!({
                        "jsonrpc": "2.0",
                        "id": pending.rpc_id,
                        "result": {
                            "action": "accept",
                            "content": content,
                        },
                    }),
                    Some(&self.events),
                );
            }
            InteractionResponse::FormDecline { id } => {
                let Some(pending) = self.pending_elicitations.remove(&id) else {
                    return;
                };
                rpc.send_raw_json(
                    json!({
                        "jsonrpc": "2.0",
                        "id": pending.rpc_id,
                        "result": {
                            "action": "decline",
                        },
                    }),
                    Some(&self.events),
                );
            }
            InteractionResponse::Cancel { id } => {
                if let Some(pending) = self.pending_permissions.remove(&id) {
                    rpc.send_raw_json(
                        json!({
                            "jsonrpc": "2.0",
                            "id": pending.rpc_id,
                            "result": {
                                "outcome": { "outcome": "cancelled" },
                            },
                        }),
                        Some(&self.events),
                    );
                    return;
                }
                if let Some(pending) = self.pending_elicitations.remove(&id) {
                    rpc.send_raw_json(
                        json!({
                            "jsonrpc": "2.0",
                            "id": pending.rpc_id,
                            "result": {
                                "action": "cancel",
                            },
                        }),
                        Some(&self.events),
                    );
                }
            }
        }
    }

    fn cancel_all_pending_permissions(&mut self, rpc: &RpcMessenger) {
        let pending: Vec<PendingPermission> =
            self.pending_permissions.drain().map(|(_, p)| p).collect();
        for entry in pending {
            rpc.send_raw_json(
                json!({
                    "jsonrpc": "2.0",
                    "id": entry.rpc_id,
                    "result": {
                        "outcome": { "outcome": "cancelled" },
                    },
                }),
                None,
            );
        }
        let elicitations: Vec<PendingElicitation> =
            self.pending_elicitations.drain().map(|(_, e)| e).collect();
        for entry in elicitations {
            rpc.send_raw_json(
                json!({
                    "jsonrpc": "2.0",
                    "id": entry.rpc_id,
                    "result": {
                        "action": "cancel",
                    },
                }),
                None,
            );
        }
    }

    fn handle_rpc_response(
        &mut self,
        kind: PendingRpc,
        result: Option<&Value>,
        error: Option<JsonRpcError>,
        rpc: &mut RpcMessenger,
        caps: &HostCapabilities,
        deleted_session_ids: &HashSet<String>,
    ) {
        match kind {
            PendingRpc::Initialize
            | PendingRpc::CloseSession
            | PendingRpc::CloseBeforeCliDelete { .. } => {}
            PendingRpc::NewSession => {
                self.new_session_in_flight = false;
                if let Some(err) = error {
                    let msg = format_session_start_error("session/new", &err);
                    self.emit(AgentEvent::RunStateChanged(AgentRunState::Failed(
                        msg.clone(),
                    )));
                    self.emit(AgentEvent::Error(msg));
                    if self.pending_list_sessions {
                        self.pending_list_sessions = false;
                        self.handle_command(AgentCommand::ListSessions, rpc, caps, true);
                    }
                    return;
                }
                let result = result.unwrap_or(&Value::Null);
                let session_id = result
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if session_id.is_empty() {
                    let msg = "ACP session/new response omitted sessionId".to_owned();
                    self.emit(AgentEvent::RunStateChanged(AgentRunState::Failed(
                        msg.clone(),
                    )));
                    self.emit(AgentEvent::Error(msg));
                    if self.pending_list_sessions {
                        self.pending_list_sessions = false;
                        self.handle_command(AgentCommand::ListSessions, rpc, caps, true);
                    }
                    return;
                }
                self.user_turns.clear();
                self.latest_cursor_id = None;
                self.last_assistant_message_id = None;
                self.active_prompt_turn_idx = None;
                self.fresh_session_created_at = Some((session_id.clone(), current_unix_ms()));
                self.finish_session_start(session_id, result, Vec::new(), None, None, rpc, caps);
            }
            PendingRpc::LoadSession {
                requested_id,
                initial_restore,
                previous_session_id,
            } => {
                if let Some(err) = error {
                    let was_live_preview = self
                        .replay_buffer
                        .take()
                        .is_some_and(|replay| replay.live_preview_active);
                    if initial_restore && is_session_not_found_error(&err) {
                        self.emit(AgentEvent::Notification {
                            message: "Previous session was not found; started a new session."
                                .into(),
                            level: NotifyLevel::Info,
                        });
                        self.send_new_session(rpc);
                        return;
                    }
                    let msg = format_session_start_error("session/load", &err);
                    if is_occupied_session_error(&err) {
                        let prev = previous_session_id.or_else(|| self.session_id.take());
                        self.session_id = None;
                        self.close_previous_session_if_needed(
                            prev,
                            Some(requested_id.as_str()),
                            rpc,
                            caps,
                        );
                        self.read_only_session_id = Some(requested_id.clone());
                        self.emit(AgentEvent::SessionOccupied {
                            session_id: requested_id,
                            message: msg,
                            can_read: caps.supports_session_read,
                        });
                        return;
                    }
                    if !initial_restore {
                        if was_live_preview {
                            self.emit(AgentEvent::RunStateChanged(AgentRunState::Idle));
                        }
                        self.emit(AgentEvent::SwitchSessionAborted {
                            error: Some(msg.clone()),
                        });
                        self.emit(AgentEvent::Error(msg));
                        return;
                    }
                    self.emit(AgentEvent::RunStateChanged(AgentRunState::Failed(
                        msg.clone(),
                    )));
                    self.emit(AgentEvent::Error(msg));
                    return;
                }
                let result = result.unwrap_or(&Value::Null);
                let session_id = result
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or(requested_id);
                let saved_replay = self.replay_buffer.take();
                self.reset_conversation_state(caps);
                self.emit(AgentEvent::PlanUpdated(Vec::new()));
                self.replay_buffer = saved_replay;
                let replayed = self.take_replayed_state();
                if let Some(title) = replayed.title {
                    self.session_name = Some(title);
                }
                if let Some(cmds) = replayed.commands {
                    self.supports_compaction = cmds.iter().any(|cmd| {
                        cmd.name
                            .trim()
                            .trim_start_matches('/')
                            .eq_ignore_ascii_case("compact")
                    });
                    self.available_commands = cmds;
                }
                self.finish_session_start(
                    session_id.clone(),
                    result,
                    replayed.messages,
                    replayed.config_options,
                    replayed.current_mode_id,
                    rpc,
                    caps,
                );
                if !replayed.plan.is_empty() {
                    self.emit(AgentEvent::PlanUpdated(replayed.plan));
                }
                if !self.available_commands.is_empty() {
                    self.emit(AgentEvent::AvailableCommandsUpdated(
                        self.available_commands.clone(),
                    ));
                }
                if let Some(usage) = replayed.usage {
                    self.last_usage = Some(usage.clone());
                    self.emit(AgentEvent::UsageUpdated(usage));
                }
                self.close_previous_session_if_needed(
                    previous_session_id,
                    Some(session_id.as_str()),
                    rpc,
                    caps,
                );
            }
            PendingRpc::Prompt {
                session_id,
                prompt_text,
                is_compaction,
                optimistic_user_id,
                optimistic_turn_entry_id,
                started_at,
            } => {
                if self.session_id.as_deref() != Some(session_id.as_str()) {
                    return;
                }
                self.is_streaming = false;
                let elapsed_ms = started_at.elapsed().as_millis() as u64;
                if let Some(err) = error {
                    self.active_prompt_turn_idx = None;
                    let msg = format_rpc_error("ACP prompt failed", &err);
                    if let Some(mut assistant) = self.streaming_assistant.take() {
                        settle_unfinished_tool_calls(&mut assistant.blocks, true);
                        let item = TranscriptItem::Assistant {
                            id: assistant.id,
                            blocks: assistant.blocks,
                            model: self.current_model.as_ref().map(|m| m.id.clone()),
                            provider: self
                                .current_model
                                .as_ref()
                                .map(|m| m.provider.clone())
                                .filter(|p| !p.is_empty()),
                            usage: assistant.usage,
                            stop_reason: Some("error".into()),
                            error_message: Some(msg.clone()),
                            streaming: false,
                            timestamp_ms: Some(current_unix_ms()),
                            duration_ms: Some(elapsed_ms),
                        };
                        self.transcript.push(item.clone());
                        self.emit(AgentEvent::MessageEnded { item });
                    } else if !is_compaction {
                        if let Some(user_id) = optimistic_user_id
                            && matches!(
                                self.transcript.last(),
                                Some(TranscriptItem::User { id, .. }) if id == &user_id
                            )
                        {
                            self.transcript.pop();
                            self.emit(AgentEvent::TranscriptReplaced(self.transcript.clone()));
                        }
                        if let Some(turn_entry_id) = optimistic_turn_entry_id
                            && self
                                .user_turns
                                .last()
                                .is_some_and(|turn| turn.entry_id == turn_entry_id)
                        {
                            self.user_turns.pop();
                        }
                        self.emit(AgentEvent::PromptRejected {
                            message: prompt_text,
                            error: msg.clone(),
                        });
                    }
                    if self.is_compacting {
                        self.is_compacting = false;
                        self.active_compaction_summaries.clear();
                        self.emit(AgentEvent::CompactionEnded {
                            reason: "manual".into(),
                            summary: None,
                            aborted: true,
                            will_retry: false,
                            error_message: Some(msg.clone()),
                        });
                    }
                    self.emit(AgentEvent::Error(msg));
                    self.emit(AgentEvent::AgentSettled { aborted: false });
                    self.emit(AgentEvent::RunStateChanged(AgentRunState::Idle));
                    self.emit(AgentEvent::ForkMessagesUpdated(
                        self.eligible_fork_messages(caps),
                    ));
                    return;
                }

                let result = result.unwrap_or(&Value::Null);
                let user_message_id = result
                    .get("userMessageId")
                    .or_else(|| result.get("messageId"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                if let Some(turn_idx) = self.active_prompt_turn_idx.take()
                    && let Some(mid) = user_message_id
                    && let Some(turn) = self.user_turns.get_mut(turn_idx)
                    && turn.user_message_id.is_none()
                {
                    turn.user_message_id = Some(mid);
                }

                let stop_reason = result
                    .get("stopReason")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                let aborted = stop_reason.as_deref() == Some("cancelled");
                let response_usage = result.get("usage").and_then(parse_acp_usage);
                if let Some(mut assistant) = self.streaming_assistant.take() {
                    settle_unfinished_tool_calls(&mut assistant.blocks, aborted);
                    let usage = match (assistant.usage, response_usage.clone()) {
                        (Some(prev), Some(next)) => Some(merge_agent_usage(Some(&prev), next)),
                        (prev, next) => next.or(prev),
                    };
                    let item = TranscriptItem::Assistant {
                        id: assistant.id,
                        blocks: assistant.blocks,
                        model: self.current_model.as_ref().map(|m| m.id.clone()),
                        provider: self
                            .current_model
                            .as_ref()
                            .map(|m| m.provider.clone())
                            .filter(|p| !p.is_empty()),
                        usage,
                        stop_reason: stop_reason.clone(),
                        error_message: None,
                        streaming: false,
                        timestamp_ms: Some(current_unix_ms()),
                        duration_ms: extract_acp_duration_ms(result).or(Some(elapsed_ms)),
                    };
                    self.transcript.push(item.clone());
                    self.emit(AgentEvent::MessageEnded { item });
                }
                if let Some(usage) = response_usage {
                    let merged = merge_agent_usage(self.last_usage.as_ref(), usage);
                    self.last_usage = Some(merged.clone());
                    self.emit(AgentEvent::UsageUpdated(merged));
                }
                if self.is_compacting {
                    self.is_compacting = false;
                    self.active_compaction_summaries.clear();
                    self.emit(AgentEvent::CompactionEnded {
                        reason: "manual".into(),
                        summary: None,
                        aborted,
                        will_retry: false,
                        error_message: None,
                    });
                }
                self.emit(AgentEvent::AgentSettled { aborted });
                self.emit(AgentEvent::RunStateChanged(AgentRunState::Idle));
                self.emit(AgentEvent::ForkMessagesUpdated(
                    self.eligible_fork_messages(caps),
                ));
            }
            PendingRpc::SubagentPrompt {
                session_id,
                prompt_text,
                optimistic_user_id,
                started_at,
            } => {
                let mut pending_events = Vec::new();
                let elapsed_ms = started_at.elapsed().as_millis() as u64;
                {
                    let Some(sub) = self.subagents.get_mut(&session_id) else {
                        return;
                    };
                    sub.is_streaming = false;
                    if let Some(err) = error {
                        let msg = format_rpc_error("ACP subagent prompt failed", &err);
                        if let Some(mut assistant) = sub.streaming_assistant.take() {
                            settle_unfinished_tool_calls(&mut assistant.blocks, true);
                            let item = TranscriptItem::Assistant {
                                id: assistant.id,
                                blocks: assistant.blocks,
                                model: sub.info.model.as_ref().map(|m| m.id.clone()),
                                provider: sub
                                    .info
                                    .model
                                    .as_ref()
                                    .map(|m| m.provider.clone())
                                    .filter(|p| !p.is_empty()),
                                usage: assistant.usage,
                                stop_reason: Some("error".into()),
                                error_message: Some(msg.clone()),
                                streaming: false,
                                timestamp_ms: Some(current_unix_ms()),
                                duration_ms: Some(elapsed_ms),
                            };
                            sub.transcript.push(item.clone());
                            pending_events.push(AgentEvent::SubagentEvent {
                                session_id: session_id.clone(),
                                event: Box::new(AgentEvent::MessageEnded { item }),
                            });
                        } else if let Some(user_id) = optimistic_user_id {
                            if matches!(
                                sub.transcript.last(),
                                Some(TranscriptItem::User { id, .. }) if id == &user_id
                            ) {
                                sub.transcript.pop();
                                let replaced = sub.transcript.clone();
                                pending_events.push(AgentEvent::SubagentEvent {
                                    session_id: session_id.clone(),
                                    event: Box::new(AgentEvent::TranscriptReplaced(replaced)),
                                });
                            }
                            pending_events.push(AgentEvent::SubagentEvent {
                                session_id: session_id.clone(),
                                event: Box::new(AgentEvent::PromptRejected {
                                    message: prompt_text,
                                    error: msg.clone(),
                                }),
                            });
                        }
                        sub.info.state = SubagentState::Idle {
                            stop_reason: Some("error".into()),
                            error_message: Some(msg.clone()),
                        };
                        let info = sub.info.clone();
                        pending_events.push(AgentEvent::SubagentUpdated(info));
                        pending_events.push(AgentEvent::SubagentEvent {
                            session_id: session_id.clone(),
                            event: Box::new(AgentEvent::Error(msg)),
                        });
                        pending_events.push(AgentEvent::SubagentEvent {
                            session_id: session_id.clone(),
                            event: Box::new(AgentEvent::AgentSettled { aborted: false }),
                        });
                        pending_events.push(AgentEvent::SubagentEvent {
                            session_id,
                            event: Box::new(AgentEvent::RunStateChanged(AgentRunState::Idle)),
                        });
                    } else {
                        let result = result.unwrap_or(&Value::Null);
                        let stop_reason = result
                            .get("stopReason")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned);
                        let aborted = stop_reason.as_deref() == Some("cancelled");
                        let response_usage = result.get("usage").and_then(parse_acp_usage);
                        if let Some(mut assistant) = sub.streaming_assistant.take() {
                            settle_unfinished_tool_calls(&mut assistant.blocks, aborted);
                            let usage = match (assistant.usage, response_usage.clone()) {
                                (Some(prev), Some(next)) => {
                                    Some(merge_agent_usage(Some(&prev), next))
                                }
                                (prev, next) => next.or(prev),
                            };
                            let item = TranscriptItem::Assistant {
                                id: assistant.id,
                                blocks: assistant.blocks,
                                model: sub.info.model.as_ref().map(|m| m.id.clone()),
                                provider: sub
                                    .info
                                    .model
                                    .as_ref()
                                    .map(|m| m.provider.clone())
                                    .filter(|p| !p.is_empty()),
                                usage,
                                stop_reason: stop_reason.clone(),
                                error_message: None,
                                streaming: false,
                                timestamp_ms: Some(current_unix_ms()),
                                duration_ms: extract_acp_duration_ms(result).or(Some(elapsed_ms)),
                            };
                            sub.transcript.push(item.clone());
                            pending_events.push(AgentEvent::SubagentEvent {
                                session_id: session_id.clone(),
                                event: Box::new(AgentEvent::MessageEnded { item }),
                            });
                        }
                        if let Some(usage) = response_usage {
                            let merged = merge_agent_usage(sub.last_usage.as_ref(), usage);
                            sub.last_usage = Some(merged.clone());
                            pending_events.push(AgentEvent::SubagentEvent {
                                session_id: session_id.clone(),
                                event: Box::new(AgentEvent::UsageUpdated(merged)),
                            });
                        }
                        sub.info.state = SubagentState::Idle {
                            stop_reason,
                            error_message: None,
                        };
                        let info = sub.info.clone();
                        pending_events.push(AgentEvent::SubagentUpdated(info));
                        pending_events.push(AgentEvent::SubagentEvent {
                            session_id: session_id.clone(),
                            event: Box::new(AgentEvent::AgentSettled { aborted }),
                        });
                        pending_events.push(AgentEvent::SubagentEvent {
                            session_id,
                            event: Box::new(AgentEvent::RunStateChanged(AgentRunState::Idle)),
                        });
                    }
                }
                for event in pending_events {
                    self.emit(event);
                }
            }
            PendingRpc::SetModel { model_id, provider } => {
                self.in_flight_set_model = self.in_flight_set_model.saturating_sub(1);
                if let Some(err) = error {
                    self.deferred_after_model_switch.clear();
                    self.emit(AgentEvent::Error(format_rpc_error(
                        "Failed to set ACP model",
                        &err,
                    )));
                    self.emit_config_updates(caps);
                    return;
                }
                let prev_model = self.current_model.clone();
                let cfg = result
                    .and_then(|r| r.get("configOptions"))
                    .map(|options| self.apply_config_options(options))
                    .unwrap_or_default();
                if !cfg.found_model {
                    self.current_model = self
                        .models
                        .iter()
                        .find(|m| m.id == model_id)
                        .cloned()
                        .or_else(|| {
                            Some(AgentModelInfo {
                                provider,
                                id: model_id.clone(),
                                name: Some(model_id),
                                reasoning: None,
                                context_window: None,
                            })
                        });
                }
                reconcile_usage_on_model_change(
                    &mut self.last_usage,
                    prev_model.as_ref(),
                    self.current_model.as_ref(),
                );
                if cfg.applied {
                    self.emit_config_updates(caps);
                } else {
                    self.emit(AgentEvent::ModelChanged {
                        model: self.current_model.clone(),
                    });
                }
                if self.in_flight_set_model == 0 {
                    self.flush_deferred_after_model_switch(rpc, caps);
                }
            }
            PendingRpc::SetThinkingLevel { level } => {
                if let Some(err) = error {
                    self.emit(AgentEvent::Error(format_rpc_error(
                        "Failed to set ACP thinking level",
                        &err,
                    )));
                    self.emit_config_updates(caps);
                    return;
                }
                let cfg = result
                    .and_then(|r| r.get("configOptions"))
                    .map(|options| self.apply_config_options(options))
                    .unwrap_or_default();
                if !cfg.found_thinking {
                    self.current_thinking_level = Some(level.clone());
                }
                if cfg.applied {
                    self.emit_config_updates(caps);
                } else {
                    let final_level = self.current_thinking_level.clone().or(Some(level));
                    self.emit(AgentEvent::ThinkingLevelChanged { level: final_level });
                }
            }
            PendingRpc::SetMode { mode_id } => {
                if let Some(err) = error {
                    self.emit(AgentEvent::Error(format_rpc_error(
                        "Failed to set ACP mode",
                        &err,
                    )));
                    self.emit_config_updates(caps);
                    return;
                }
                let cfg = result
                    .and_then(|r| r.get("configOptions"))
                    .map(|options| self.apply_config_options(options))
                    .unwrap_or_default();
                if !cfg.found_mode || self.current_mode_id.is_none() {
                    self.current_mode_id = Some(mode_id);
                }
                if cfg.applied {
                    self.emit_config_updates(caps);
                }
                if let Some(current) = &self.current_mode_id {
                    self.emit(AgentEvent::ModeChanged {
                        mode_id: current.clone(),
                    });
                }
            }
            PendingRpc::SetConfigOption => {
                if let Some(err) = error {
                    self.emit(AgentEvent::Error(format_rpc_error(
                        "Failed to set ACP config option",
                        &err,
                    )));
                    self.emit_config_updates(caps);
                    return;
                }
                if let Some(options) = result.and_then(|r| r.get("configOptions")) {
                    let prev_model = self.current_model.clone();
                    self.apply_config_options(options);
                    reconcile_usage_on_model_change(
                        &mut self.last_usage,
                        prev_model.as_ref(),
                        self.current_model.as_ref(),
                    );
                    self.emit_config_updates(caps);
                }
            }
            PendingRpc::SetSessionTitle { title } => {
                if let Some(err) = error {
                    self.emit(AgentEvent::Error(format_rpc_error(
                        "Failed to rename ACP session",
                        &err,
                    )));
                    return;
                }
                self.session_name = Some(title.clone());
                self.emit(AgentEvent::SessionInfoChanged {
                    name: Some(title),
                    session_id: self.session_id.clone(),
                    session_file: None,
                });
            }
            PendingRpc::ForkSession => {
                if let Some(err) = error {
                    let msg = format_rpc_error("Failed to fork ACP session", &err);
                    self.emit(AgentEvent::ForkFailed { error: msg.clone() });
                    self.emit(AgentEvent::Error(msg));
                    return;
                }
                let result = result.unwrap_or(&Value::Null);
                let Some(new_sid) = result
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                else {
                    let msg = "ACP session/fork response omitted sessionId".to_owned();
                    self.emit(AgentEvent::ForkFailed { error: msg.clone() });
                    self.emit(AgentEvent::Error(msg));
                    return;
                };
                let previous_session_id = self.session_id.clone();
                self.session_id = Some(new_sid.clone());
                self.read_only_session_id = None;
                self.is_ready = true;
                self.session_name = None;
                self.clear_session_config_state();
                self.apply_session_payload(result);
                self.close_previous_session_if_needed(
                    previous_session_id,
                    Some(new_sid.as_str()),
                    rpc,
                    caps,
                );
                self.emit(AgentEvent::SessionForked {
                    session_id: new_sid.clone(),
                    session_name: None,
                });
                self.emit(AgentEvent::SessionInfoChanged {
                    name: None,
                    session_id: Some(new_sid),
                    session_file: None,
                });
                self.emit_config_updates(caps);
            }
            PendingRpc::ForkViaNew { restored_text } => {
                if let Some(err) = error {
                    let msg = format_rpc_error("Failed to fork ACP session", &err);
                    self.emit(AgentEvent::ForkFailed { error: msg.clone() });
                    self.emit(AgentEvent::Error(msg));
                    return;
                }
                let result = result.unwrap_or(&Value::Null);
                let Some(new_sid) = result
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                else {
                    let msg = "ACP session/new response omitted sessionId".to_owned();
                    self.emit(AgentEvent::ForkFailed { error: msg.clone() });
                    self.emit(AgentEvent::Error(msg));
                    return;
                };
                let previous_session_id = self.session_id.clone();
                self.session_id = Some(new_sid.clone());
                self.read_only_session_id = None;
                self.session_name = None;
                self.transcript.clear();
                self.user_turns.clear();
                self.latest_cursor_id = None;
                self.last_assistant_message_id = None;
                self.streaming_assistant = None;
                self.active_prompt_turn_idx = None;
                self.clear_session_config_state();
                self.apply_session_payload(result);
                self.close_previous_session_if_needed(
                    previous_session_id,
                    Some(new_sid.as_str()),
                    rpc,
                    caps,
                );
                self.emit(AgentEvent::TranscriptReplaced(Vec::new()));
                self.emit(AgentEvent::ForkMessagesUpdated(Vec::new()));
                self.emit(AgentEvent::Forked { restored_text });
                self.emit(AgentEvent::SessionInfoChanged {
                    name: None,
                    session_id: Some(new_sid),
                    session_file: None,
                });
                self.emit_config_updates(caps);
            }
            PendingRpc::RewindToMessage {
                turn_idx,
                transcript_index,
                restored_text,
                prev_cursor_id,
                prev_message_id,
            } => {
                if let Some(err) = error {
                    let msg = format_rpc_error("Failed to rewind ACP session", &err);
                    self.emit(AgentEvent::ForkFailed { error: msg.clone() });
                    self.emit(AgentEvent::Error(msg));
                    return;
                }
                self.transcript.truncate(transcript_index);
                self.user_turns.truncate(turn_idx);
                self.latest_cursor_id = prev_cursor_id;
                self.last_assistant_message_id = prev_message_id;
                self.streaming_assistant = None;
                self.active_prompt_turn_idx = None;
                self.emit(AgentEvent::TranscriptReplaced(self.transcript.clone()));
                self.emit(AgentEvent::ForkMessagesUpdated(
                    self.eligible_fork_messages(caps),
                ));
                self.emit(AgentEvent::Forked { restored_text });
            }
            PendingRpc::ForkAtMessage {
                turn_idx,
                transcript_index,
                restored_text,
                prev_cursor_id,
                prev_message_id,
            } => {
                if let Some(err) = error {
                    let msg = format_rpc_error("Failed to fork ACP session", &err);
                    self.emit(AgentEvent::ForkFailed { error: msg.clone() });
                    self.emit(AgentEvent::Error(msg));
                    return;
                }
                let result = result.unwrap_or(&Value::Null);
                let Some(new_sid) = result
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                else {
                    let msg = "ACP session/fork response omitted sessionId".to_owned();
                    self.emit(AgentEvent::ForkFailed { error: msg.clone() });
                    self.emit(AgentEvent::Error(msg));
                    return;
                };
                let previous_session_id = self.session_id.clone();
                self.session_id = Some(new_sid.clone());
                self.read_only_session_id = None;
                self.session_name = None;
                self.transcript.truncate(transcript_index);
                self.user_turns.truncate(turn_idx);
                self.latest_cursor_id = prev_cursor_id;
                self.last_assistant_message_id = prev_message_id;
                self.streaming_assistant = None;
                self.active_prompt_turn_idx = None;
                self.clear_session_config_state();
                self.apply_session_payload(result);
                self.close_previous_session_if_needed(
                    previous_session_id,
                    Some(new_sid.as_str()),
                    rpc,
                    caps,
                );
                self.emit(AgentEvent::SessionInfoChanged {
                    name: None,
                    session_id: Some(new_sid),
                    session_file: None,
                });
                self.emit(AgentEvent::TranscriptReplaced(self.transcript.clone()));
                self.emit(AgentEvent::ForkMessagesUpdated(
                    self.eligible_fork_messages(caps),
                ));
                self.emit(AgentEvent::Forked { restored_text });
                self.emit_config_updates(caps);
            }
            PendingRpc::ListSessions {
                append,
                empty_pages_skipped,
                mut seen_cursors,
            } => {
                if let Some(err) = error {
                    if !append {
                        self.list_sessions_in_flight = false;
                    }
                    if err.code != -32601 {
                        self.emit(AgentEvent::Error(format_rpc_error(
                            "Failed to list ACP sessions",
                            &err,
                        )));
                    }
                    self.emit(AgentEvent::SessionsListed {
                        sessions: Vec::new(),
                        next_cursor: None,
                        append,
                    });
                    if !append && self.pending_list_sessions && !self.new_session_in_flight {
                        self.pending_list_sessions = false;
                        self.handle_command(AgentCommand::ListSessions, rpc, caps, true);
                    }
                    return;
                }
                let mut sessions = result.map(parse_session_list).unwrap_or_default();
                sessions.retain(|s| !deleted_session_ids.contains(&s.id));
                if !append
                    && let Some((fresh_id, created_at_ms)) = self.fresh_session_created_at.as_ref()
                {
                    let max_existing_ts =
                        sessions.iter().map(|s| s.updated_at_ms).max().unwrap_or(0);
                    if let Some(pos) = sessions.iter().position(|s| s.id == *fresh_id) {
                        if sessions[pos].cwd.as_os_str().is_empty() && !self.cwd.is_empty() {
                            sessions[pos].cwd = PathBuf::from(&self.cwd);
                        }
                        if sessions[pos].updated_at_ms == 0 {
                            if max_existing_ts > 0 {
                                sessions[pos].updated_at_ms =
                                    (*created_at_ms).max(max_existing_ts.saturating_add(1));
                                sessions.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms));
                            } else if pos > 0 {
                                let fresh = sessions.remove(pos);
                                sessions.insert(0, fresh);
                            }
                        }
                    }
                }
                let mut next_cursor = result
                    .and_then(|r| r.get("nextCursor"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                if next_cursor
                    .as_ref()
                    .is_some_and(|c| seen_cursors.iter().any(|prev| prev == c))
                {
                    next_cursor = None;
                }
                if sessions.is_empty()
                    && let Some(cursor) = next_cursor.clone()
                    && empty_pages_skipped < MAX_EMPTY_SESSION_LIST_PAGES
                {
                    seen_cursors.push(cursor.clone());
                    rpc.send_rpc_request(
                        Some(self.slot_id),
                        PendingRpc::ListSessions {
                            append,
                            empty_pages_skipped: empty_pages_skipped + 1,
                            seen_cursors,
                        },
                        "session/list",
                        json!({
                            "cwd": self.cwd,
                            "cursor": cursor,
                        }),
                        Some(&self.events),
                    );
                    return;
                }
                if !append {
                    self.list_sessions_in_flight = false;
                }
                self.emit(AgentEvent::SessionsListed {
                    sessions,
                    next_cursor,
                    append,
                });
                if !append && self.pending_list_sessions && !self.new_session_in_flight {
                    self.pending_list_sessions = false;
                    self.handle_command(AgentCommand::ListSessions, rpc, caps, true);
                }
            }
            PendingRpc::ReadSession { requested_id } => {
                let replay = self.replay_buffer.take();
                if let Some(err) = error {
                    self.emit(AgentEvent::Error(format_rpc_error(
                        "Failed to read ACP session",
                        &err,
                    )));
                    return;
                }
                let mut replay = replay.unwrap_or_else(|| ReplayState {
                    requested_session_id: requested_id.clone(),
                    ..Default::default()
                });
                flush_replay_user(&mut replay, &mut self.next_message_seq);
                flush_replay_assistant(
                    &mut replay,
                    &mut self.next_message_seq,
                    &self.current_model,
                );
                let result = result.unwrap_or(&Value::Null);
                let session_id = result
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or(requested_id);
                let title = replay.title.or_else(|| {
                    result
                        .get("title")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                });
                let result_usage = result.get("usage").and_then(parse_acp_usage);
                let usage = match (replay.last_usage, result_usage) {
                    (Some(prev), Some(next)) => Some(merge_agent_usage(Some(&prev), next)),
                    (prev, next) => next.or(prev),
                };
                self.emit(AgentEvent::SessionReadOnlyLoaded {
                    session_id,
                    title,
                    messages: replay.messages,
                    usage,
                });
            }
            PendingRpc::DeleteSession { session_id } => {
                self.emit(AgentEvent::SessionDeleted {
                    session_id,
                    error: error
                        .as_ref()
                        .map(|e| format_rpc_error("Failed to delete ACP session", e)),
                });
            }
        }
    }

    fn clear_session_config_state(&mut self) {
        self.model_config_id = None;
        self.thinking_config_id = None;
        self.mode_config_id = None;
        self.models.clear();
        self.current_model = None;
        self.thinking_levels.clear();
        self.thinking_level_choices.clear();
        self.current_thinking_level = None;
        self.modes.clear();
        self.current_mode_id = None;
        self.extra_config_options.clear();
        self.in_flight_set_model = 0;
        self.deferred_after_model_switch.clear();
    }

    fn flush_deferred_after_model_switch(
        &mut self,
        rpc: &mut RpcMessenger,
        caps: &HostCapabilities,
    ) {
        let Some(session_id) = self.session_id.clone() else {
            self.deferred_after_model_switch.clear();
            return;
        };
        let deferred = std::mem::take(&mut self.deferred_after_model_switch);
        for cmd in deferred {
            match cmd {
                DeferredConfigCommand::SetThinkingLevel { level } => {
                    let Some(config_id) = self.thinking_config_id.clone() else {
                        continue;
                    };
                    let valid = self.thinking_levels.is_empty()
                        || self.thinking_levels.iter().any(|l| l == &level);
                    if !valid || self.current_thinking_level.as_deref() == Some(level.as_str()) {
                        continue;
                    }
                    rpc.send_rpc_request(
                        Some(self.slot_id),
                        PendingRpc::SetThinkingLevel {
                            level: level.clone(),
                        },
                        "session/set_config_option",
                        json!({
                            "sessionId": session_id,
                            "configId": config_id,
                            "value": level,
                        }),
                        Some(&self.events),
                    );
                }
                DeferredConfigCommand::SetConfigOption { config_id, value } => {
                    let Some(opt) = self.extra_config_options.iter().find(|o| o.id == config_id)
                    else {
                        continue;
                    };
                    let valid =
                        opt.options.is_empty() || opt.options.iter().any(|c| c.value == value);
                    if !valid || opt.current_value == value {
                        continue;
                    }
                    rpc.send_rpc_request(
                        Some(self.slot_id),
                        PendingRpc::SetConfigOption,
                        "session/set_config_option",
                        json!({
                            "sessionId": session_id,
                            "configId": config_id,
                            "value": value,
                        }),
                        Some(&self.events),
                    );
                }
            }
        }
        let _ = caps;
    }

    fn finish_session_start(
        &mut self,
        session_id: String,
        result: &Value,
        replayed_messages: Vec<TranscriptItem>,
        replay_config_options: Option<Value>,
        replay_current_mode_id: Option<String>,
        rpc: &mut RpcMessenger,
        caps: &HostCapabilities,
    ) {
        self.session_id = Some(session_id);
        self.is_ready = true;
        self.is_streaming = false;
        self.clear_session_config_state();
        self.last_usage = None;

        self.apply_session_payload(result);
        if result.get("configOptions").is_none()
            && let Some(options) = replay_config_options
        {
            self.apply_config_options(&options);
        }
        if self.current_mode_id.is_none()
            && let Some(mode_id) = replay_current_mode_id
        {
            self.current_mode_id = Some(mode_id);
        }

        self.transcript = replayed_messages.clone();
        self.emit(AgentEvent::Ready {
            state: self.current_snapshot(),
            models: self.models.clone(),
            thinking_levels: self.thinking_levels.clone(),
            messages: replayed_messages,
        });
        self.emit(AgentEvent::ThinkingLevelChoicesUpdated(
            self.thinking_level_choices.clone(),
        ));
        self.emit(AgentEvent::RunStateChanged(AgentRunState::Idle));
        self.emit(AgentEvent::ModesUpdated {
            modes: self.modes.clone(),
            current_mode_id: self.current_mode_id.clone(),
        });
        self.emit(AgentEvent::ConfigOptionsUpdated(
            self.extra_config_options.clone(),
        ));
        self.emit(AgentEvent::CapabilitiesUpdated(
            self.current_capabilities(caps),
        ));
        self.emit(AgentEvent::ForkMessagesUpdated(
            self.eligible_fork_messages(caps),
        ));
        self.emit_subagent_histories();

        if self.pending_list_sessions {
            self.pending_list_sessions = false;
            self.handle_command(AgentCommand::ListSessions, rpc, caps, true);
        }
    }

    fn apply_session_payload(&mut self, result: &Value) {
        let cfg = result
            .get("configOptions")
            .map(|options| self.apply_config_options(options))
            .unwrap_or_default();
        if (!cfg.found_mode || self.modes.is_empty())
            && let Some(modes_obj) = result.get("modes")
        {
            self.apply_legacy_modes(modes_obj);
        }
        if (!cfg.found_model || self.models.is_empty())
            && let Some(models_obj) = result.get("models")
        {
            self.apply_legacy_models(models_obj);
        }
    }

    fn emit_config_updates(&self, caps: &HostCapabilities) {
        self.emit(AgentEvent::ModelChanged {
            model: self.current_model.clone(),
        });
        self.emit(AgentEvent::ThinkingLevelChanged {
            level: self.current_thinking_level.clone(),
        });
        if let Some(mode_id) = &self.current_mode_id {
            self.emit(AgentEvent::ModeChanged {
                mode_id: mode_id.clone(),
            });
        }
        self.emit(AgentEvent::ModelsUpdated(self.models.clone()));
        self.emit(AgentEvent::ThinkingLevelsUpdated(
            self.thinking_levels.clone(),
        ));
        self.emit(AgentEvent::ThinkingLevelChoicesUpdated(
            self.thinking_level_choices.clone(),
        ));
        self.emit(AgentEvent::ModesUpdated {
            modes: self.modes.clone(),
            current_mode_id: self.current_mode_id.clone(),
        });
        self.emit(AgentEvent::ConfigOptionsUpdated(
            self.extra_config_options.clone(),
        ));
        self.emit(AgentEvent::CapabilitiesUpdated(
            self.current_capabilities(caps),
        ));
    }

    fn emit_replay_live_preview(&mut self, now: Instant, force: bool) {
        let model_id = self.current_model.as_ref().map(|m| m.id.clone());
        let provider = self
            .current_model
            .as_ref()
            .map(|m| m.provider.clone())
            .filter(|p| !p.is_empty());
        let (
            was_active,
            preview_messages,
            plan_to_emit,
            usage_to_emit,
            title_to_emit,
            subagents_to_emit,
        ) = {
            let Some(replay) = self.replay_buffer.as_mut() else {
                return;
            };
            if !replay.allow_live_preview {
                return;
            }
            if !force && !replay.next_preview_deadline().is_some_and(|d| now >= d) {
                return;
            }
            let was_active = replay.live_preview_active;
            let mut preview_messages = replay.messages.clone();
            if !replay.pending_user_text.is_empty() {
                preview_messages.push(TranscriptItem::User {
                    id: "acp-replay-preview-user".into(),
                    text: replay.pending_user_text.clone(),
                    timestamp_ms: None,
                });
            }
            if let Some(blocks) = &replay.pending_assistant
                && !blocks.is_empty()
            {
                preview_messages.push(TranscriptItem::Assistant {
                    id: "acp-replay-preview-assistant".into(),
                    blocks: blocks.clone(),
                    model: model_id,
                    provider,
                    usage: None,
                    stop_reason: None,
                    error_message: None,
                    streaming: true,
                    timestamp_ms: None,
                    duration_ms: None,
                });
            }
            let plan_to_emit = replay.plan_dirty.then(|| replay.plan_entries.clone());
            let usage_to_emit = if replay.usage_dirty {
                replay.last_usage.clone()
            } else {
                None
            };
            let title_to_emit = if replay.title_dirty {
                replay
                    .title
                    .clone()
                    .map(|name| (name, replay.requested_session_id.clone()))
            } else {
                None
            };
            let subagents_to_emit = if replay.subagents_dirty {
                replay
                    .subagent_order
                    .iter()
                    .filter_map(|sid| {
                        let sub = replay.subagents.get(sid)?;
                        let mut messages = sub.messages.clone();
                        if !sub.pending_user_text.is_empty() {
                            messages.push(TranscriptItem::User {
                                id: format!("acp-replay-preview-sub-user-{sid}"),
                                text: sub.pending_user_text.clone(),
                                timestamp_ms: None,
                            });
                        }
                        if let Some(blocks) = &sub.pending_assistant
                            && !blocks.is_empty()
                        {
                            messages.push(TranscriptItem::Assistant {
                                id: format!("acp-replay-preview-sub-assistant-{sid}"),
                                blocks: blocks.clone(),
                                model: sub.info.model.as_ref().map(|m| m.id.clone()),
                                provider: sub
                                    .info
                                    .model
                                    .as_ref()
                                    .map(|m| m.provider.clone())
                                    .filter(|p| !p.is_empty()),
                                usage: None,
                                stop_reason: None,
                                error_message: None,
                                streaming: true,
                                timestamp_ms: None,
                                duration_ms: None,
                            });
                        }
                        Some((
                            sub.info.clone(),
                            messages,
                            sub.plan_entries.clone(),
                            sub.last_usage.clone(),
                        ))
                    })
                    .collect()
            } else {
                Vec::new()
            };
            replay.live_preview_active = true;
            replay.preview_dirty = false;
            replay.plan_dirty = false;
            replay.usage_dirty = false;
            replay.title_dirty = false;
            replay.subagents_dirty = false;
            replay.last_preview_emitted_at = Some(now);
            (
                was_active,
                preview_messages,
                plan_to_emit,
                usage_to_emit,
                title_to_emit,
                subagents_to_emit,
            )
        };

        if !was_active {
            self.emit(AgentEvent::RunStateChanged(AgentRunState::Streaming));
        }
        if !preview_messages.is_empty() || was_active {
            self.emit(AgentEvent::TranscriptReplaced(preview_messages));
        }
        if let Some(plan) = plan_to_emit {
            self.emit(AgentEvent::PlanUpdated(plan));
        }
        if let Some(usage) = usage_to_emit {
            self.emit(AgentEvent::UsageUpdated(usage));
        }
        if let Some((name, sid)) = title_to_emit {
            self.emit(AgentEvent::SessionInfoChanged {
                name: Some(name),
                session_id: Some(sid),
                session_file: None,
            });
        }
        for (info, messages, plan, usage) in subagents_to_emit {
            self.emit(AgentEvent::SubagentHistoryLoaded {
                info,
                messages,
                plan,
                usage,
            });
        }
    }

    fn take_replayed_state(&mut self) -> ReplayedSessionState {
        let Some(mut replay) = self.replay_buffer.take() else {
            self.user_turns.clear();
            self.latest_cursor_id = None;
            self.last_assistant_message_id = None;
            self.session_messages.clear();
            self.subagents.clear();
            self.subagent_order.clear();
            return ReplayedSessionState::default();
        };
        flush_replay_user(&mut replay, &mut self.next_message_seq);
        flush_replay_assistant(&mut replay, &mut self.next_message_seq, &self.current_model);
        self.user_turns = replay.user_turns;
        self.latest_cursor_id = replay.latest_cursor_id;
        self.last_assistant_message_id = replay.last_assistant_message_id;
        self.session_messages = replay.session_messages;
        self.subagent_order = replay.subagent_order;
        for (sid, mut sub_replay) in replay.subagents {
            let sub_model = sub_replay.info.model.clone();
            flush_subagent_replay_user(&mut sub_replay, &mut self.next_message_seq);
            flush_subagent_replay_assistant(
                &mut sub_replay,
                &mut self.next_message_seq,
                &sub_model,
            );
            let mut slot = AcpSubagentSlot::new(sub_replay.info);
            slot.transcript = sub_replay.messages;
            slot.plan_entries = sub_replay.plan_entries;
            slot.last_usage = sub_replay.last_usage;
            slot.session_messages = sub_replay.session_messages;
            self.subagents.insert(sid, slot);
        }
        ReplayedSessionState {
            messages: replay.messages,
            title: replay.title,
            usage: replay.last_usage,
            commands: replay.available_commands,
            plan: replay.plan_entries,
            config_options: replay.config_options,
            current_mode_id: replay.current_mode_id,
        }
    }

    fn handle_session_update(
        &mut self,
        msg_sid: Option<&str>,
        params: &Value,
        caps: &HostCapabilities,
    ) {
        let update = params.get("update").unwrap_or(params);
        let Some(kind) = update.get("sessionUpdate").and_then(Value::as_str) else {
            return;
        };

        if let Some(sid) = msg_sid {
            if self
                .replay_buffer
                .as_ref()
                .is_some_and(|replay| replay.subagents.contains_key(sid))
            {
                if let Some(replay) = self.replay_buffer.as_mut() {
                    replay.note_update(kind, true, Instant::now());
                }
                self.handle_replay_subagent_update(sid, update, kind);
                return;
            }
            if self.replay_buffer.is_none() && self.subagents.contains_key(sid) {
                self.handle_live_subagent_update(sid, update, kind);
                return;
            }
        }
        if let Some(replay) = self.replay_buffer.as_mut() {
            replay.note_update(kind, false, Instant::now());
        }

        let msg_id = update
            .get("messageId")
            .or_else(|| params.get("messageId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let cursor_id = if kind == "cursor_update" {
            update.get("cursorId").or_else(|| update.get("cursor"))
        } else {
            update.get("cursorId")
        }
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

        if let Some(cid) = cursor_id {
            let anchor = update.get("anchor");
            let anchor_pos = anchor
                .and_then(|a| a.get("position"))
                .and_then(Value::as_str);
            let anchor_msg_id = anchor
                .and_then(|a| a.get("messageId"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let is_before_cursor = anchor_pos == Some("before") || cid.starts_with("before:");
            let rewindable =
                capability_enabled(update.get("capabilities").and_then(|c| c.get("rewind")));

            if is_before_cursor {
                if let Some(replay) = self.replay_buffer.as_mut() {
                    if let Some(mid) = anchor_msg_id
                        && let Some(turn) = replay
                            .user_turns
                            .iter_mut()
                            .rev()
                            .find(|t| t.user_message_id.as_deref() == Some(mid))
                    {
                        turn.before_cursor_id = Some(cid);
                        turn.before_cursor_rewindable = rewindable;
                    } else if anchor_msg_id.is_some()
                        || !replay.pending_user_text.is_empty()
                        || replay.user_turns.is_empty()
                    {
                        replay.pending_before_cursor_id = Some(cid);
                        replay.pending_before_cursor_msg_id = anchor_msg_id.map(ToOwned::to_owned);
                        replay.pending_before_cursor_rewindable = rewindable;
                    } else if let Some(turn) = replay.user_turns.last_mut() {
                        turn.before_cursor_id = Some(cid);
                        turn.before_cursor_rewindable = rewindable;
                    }
                } else {
                    let target_idx = anchor_msg_id
                        .and_then(|mid| {
                            self.user_turns
                                .iter()
                                .rposition(|t| t.user_message_id.as_deref() == Some(mid))
                        })
                        .or(self.active_prompt_turn_idx)
                        .or_else(|| self.user_turns.len().checked_sub(1));
                    if let Some(turn) = target_idx.and_then(|idx| self.user_turns.get_mut(idx)) {
                        turn.before_cursor_id = Some(cid);
                        turn.before_cursor_rewindable = rewindable;
                    }
                }
            } else if let Some(replay) = self.replay_buffer.as_mut() {
                replay.latest_cursor_id = Some(cid);
            } else {
                self.latest_cursor_id = Some(cid);
            }
        }

        match kind {
            "user_message_chunk" => {
                let text = update
                    .get("content")
                    .map(extract_acp_content_text)
                    .unwrap_or_default();
                if let Some(replay) = self.replay_buffer.as_mut() {
                    flush_replay_assistant(replay, &mut self.next_message_seq, &self.current_model);
                    replay.pending_user_text.push_str(&text);
                    if replay.pending_user_message_id.is_none() {
                        replay.pending_user_message_id = msg_id;
                    }
                    if replay.pending_user_timestamp_ms.is_none() {
                        replay.pending_user_timestamp_ms = extract_acp_timestamp_ms(update);
                    }
                } else if let Some(mid) = msg_id
                    && let Some(turn_idx) = self.active_prompt_turn_idx
                    && let Some(turn) = self.user_turns.get_mut(turn_idx)
                    && turn.user_message_id.is_none()
                {
                    turn.user_message_id = Some(mid);
                }
            }
            "agent_message_chunk" => {
                let text = update
                    .get("content")
                    .map(extract_acp_content_text)
                    .unwrap_or_default();
                if let Some(replay) = self.replay_buffer.as_mut() {
                    flush_replay_user(replay, &mut self.next_message_seq);
                    if let Some(mid) = msg_id {
                        replay.pending_assistant_message_id = Some(mid);
                    }
                    if replay.pending_assistant_timestamp_ms.is_none() {
                        replay.pending_assistant_timestamp_ms = extract_acp_timestamp_ms(update);
                    }
                    if replay.pending_assistant_duration_ms.is_none() {
                        replay.pending_assistant_duration_ms = extract_acp_duration_ms(update);
                    }
                    let blocks = replay.pending_assistant.get_or_insert_with(Vec::new);
                    append_text_block(blocks, &text);
                } else {
                    if let Some(mid) = msg_id {
                        self.last_assistant_message_id = Some(mid);
                    }
                    self.ensure_streaming_assistant();
                    if let Some(assistant) = self.streaming_assistant.as_mut() {
                        append_text_block(&mut assistant.blocks, &text);
                        let event = AgentEvent::MessageUpdated {
                            id: assistant.id.clone(),
                            blocks: assistant.blocks.clone(),
                            usage: assistant.usage.clone(),
                        };
                        self.emit(event);
                    }
                }
            }
            "agent_thought_chunk" => {
                let text = update
                    .get("content")
                    .map(extract_acp_content_text)
                    .unwrap_or_default();
                if let Some(replay) = self.replay_buffer.as_mut() {
                    flush_replay_user(replay, &mut self.next_message_seq);
                    if let Some(mid) = msg_id {
                        replay.pending_assistant_message_id = Some(mid);
                    }
                    if replay.pending_assistant_timestamp_ms.is_none() {
                        replay.pending_assistant_timestamp_ms = extract_acp_timestamp_ms(update);
                    }
                    if replay.pending_assistant_duration_ms.is_none() {
                        replay.pending_assistant_duration_ms = extract_acp_duration_ms(update);
                    }
                    let blocks = replay.pending_assistant.get_or_insert_with(Vec::new);
                    append_thinking_block(blocks, &text);
                } else {
                    if let Some(mid) = msg_id {
                        self.last_assistant_message_id = Some(mid);
                    }
                    self.ensure_streaming_assistant();
                    if let Some(assistant) = self.streaming_assistant.as_mut() {
                        append_thinking_block(&mut assistant.blocks, &text);
                        let event = AgentEvent::MessageUpdated {
                            id: assistant.id.clone(),
                            blocks: assistant.blocks.clone(),
                            usage: assistant.usage.clone(),
                        };
                        self.emit(event);
                    }
                }
            }
            "tool_call" => {
                self.handle_tool_call_update(update, true, msg_id);
            }
            "tool_call_update" => {
                self.handle_tool_call_update(update, false, msg_id);
            }
            "config_option_update" | "config_options_update" => {
                if let Some(options) = update.get("configOptions") {
                    if let Some(replay) = self.replay_buffer.as_mut() {
                        replay.config_options = Some(options.clone());
                        return;
                    }
                    let prev_model = self.current_model.clone();
                    self.apply_config_options(options);
                    reconcile_usage_on_model_change(
                        &mut self.last_usage,
                        prev_model.as_ref(),
                        self.current_model.as_ref(),
                    );
                    self.emit_config_updates(caps);
                }
            }
            "current_mode_update" => {
                if let Some(mode_id) = update
                    .get("currentModeId")
                    .or_else(|| update.get("modeId"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if let Some(replay) = self.replay_buffer.as_mut() {
                        replay.current_mode_id = Some(mode_id.to_owned());
                        return;
                    }
                    self.current_mode_id = Some(mode_id.to_owned());
                    self.emit(AgentEvent::ModeChanged {
                        mode_id: mode_id.to_owned(),
                    });
                }
            }
            "available_commands_update" => {
                let commands = parse_available_commands(update);
                if let Some(replay) = self.replay_buffer.as_mut() {
                    replay.available_commands = Some(commands);
                    return;
                }
                self.available_commands = commands.clone();
                let has_compact = commands.iter().any(|cmd| {
                    cmd.name
                        .trim()
                        .trim_start_matches('/')
                        .eq_ignore_ascii_case("compact")
                });
                self.emit(AgentEvent::AvailableCommandsUpdated(commands));
                if has_compact {
                    self.supports_compaction = true;
                    self.emit(AgentEvent::CapabilitiesUpdated(
                        self.current_capabilities(caps),
                    ));
                } else if self.supports_compaction {
                    self.supports_compaction = false;
                    self.emit(AgentEvent::CapabilitiesUpdated(
                        self.current_capabilities(caps),
                    ));
                }
            }
            "compaction_summary_chunk" => {
                let compaction_id = update
                    .get("compactionId")
                    .or_else(|| update.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let chunk = update
                    .get("content")
                    .or_else(|| update.get("delta"))
                    .or_else(|| update.get("text"))
                    .map(extract_acp_content_text)
                    .unwrap_or_default();
                if !chunk.is_empty() {
                    self.active_compaction_summaries
                        .entry(compaction_id)
                        .or_default()
                        .push_str(&chunk);
                }
            }
            "compaction_update" => {
                let compaction_id = update
                    .get("compactionId")
                    .or_else(|| update.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let status = update
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                let summary_from_update = update
                    .get("summary")
                    .or_else(|| update.get("content"))
                    .map(extract_acp_content_text)
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty());
                let error_message = update
                    .get("error")
                    .and_then(|e| {
                        e.as_str().map(ToOwned::to_owned).or_else(|| {
                            e.get("message")
                                .and_then(Value::as_str)
                                .map(ToOwned::to_owned)
                        })
                    })
                    .filter(|s| !s.trim().is_empty());
                let tokens_before = update
                    .get("tokensBefore")
                    .or_else(|| update.get("tokens_before"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);

                if let Some(replay) = self.replay_buffer.as_mut() {
                    match status.as_str() {
                        "completed" => {
                            flush_replay_user(replay, &mut self.next_message_seq);
                            flush_replay_assistant(
                                replay,
                                &mut self.next_message_seq,
                                &self.current_model,
                            );
                            let buffered = self.active_compaction_summaries.remove(&compaction_id);
                            let summary = merge_compaction_summary(buffered, summary_from_update);
                            replay.messages.push(TranscriptItem::CompactionSummary {
                                id: alloc_msg_id(&mut self.next_message_seq),
                                summary,
                                tokens_before,
                                timestamp_ms: None,
                            });
                        }
                        "cancelled" | "failed" => {
                            self.active_compaction_summaries.remove(&compaction_id);
                        }
                        _ => {}
                    }
                } else {
                    match status.as_str() {
                        "in_progress" => {
                            self.is_compacting = true;
                            self.emit(AgentEvent::RunStateChanged(AgentRunState::Compacting));
                            self.emit(AgentEvent::CompactionStarted {
                                reason: "manual".into(),
                            });
                        }
                        "completed" => {
                            self.is_compacting = false;
                            let buffered = self.active_compaction_summaries.remove(&compaction_id);
                            let summary = merge_compaction_summary(buffered, summary_from_update);
                            let item = TranscriptItem::CompactionSummary {
                                id: self.next_msg_id(),
                                summary: summary.clone(),
                                tokens_before,
                                timestamp_ms: None,
                            };
                            self.transcript.push(item.clone());
                            self.emit(AgentEvent::MessageStarted { item });
                            self.emit(AgentEvent::CompactionEnded {
                                reason: "manual".into(),
                                summary: (!summary.is_empty()).then_some(summary),
                                aborted: false,
                                will_retry: false,
                                error_message: None,
                            });
                            let next_state = if self.is_streaming {
                                AgentRunState::Streaming
                            } else {
                                AgentRunState::Idle
                            };
                            self.emit(AgentEvent::RunStateChanged(next_state));
                        }
                        "cancelled" => {
                            self.is_compacting = false;
                            self.active_compaction_summaries.remove(&compaction_id);
                            self.emit(AgentEvent::CompactionEnded {
                                reason: "manual".into(),
                                summary: None,
                                aborted: true,
                                will_retry: false,
                                error_message: None,
                            });
                            let next_state = if self.is_streaming {
                                AgentRunState::Streaming
                            } else {
                                AgentRunState::Idle
                            };
                            self.emit(AgentEvent::RunStateChanged(next_state));
                        }
                        "failed" => {
                            self.is_compacting = false;
                            self.active_compaction_summaries.remove(&compaction_id);
                            self.emit(AgentEvent::CompactionEnded {
                                reason: "manual".into(),
                                summary: None,
                                aborted: false,
                                will_retry: false,
                                error_message,
                            });
                            let next_state = if self.is_streaming {
                                AgentRunState::Streaming
                            } else {
                                AgentRunState::Idle
                            };
                            self.emit(AgentEvent::RunStateChanged(next_state));
                        }
                        _ => {}
                    }
                }
            }
            "notice" => {
                let title = update
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("");
                let description = update
                    .get("description")
                    .or_else(|| update.get("message"))
                    .or_else(|| update.get("content"))
                    .map(extract_acp_content_text)
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty());
                let _severity = update.get("severity").and_then(Value::as_str);
                let is_compaction_notice = title.to_ascii_lowercase().contains("compact")
                    || description
                        .as_deref()
                        .is_some_and(|d| d.to_ascii_lowercase().contains("compact"));

                let item = if is_compaction_notice {
                    let summary = description.unwrap_or_else(|| title.to_owned());
                    Some(TranscriptItem::CompactionSummary {
                        id: alloc_msg_id(&mut self.next_message_seq),
                        summary,
                        tokens_before: 0,
                        timestamp_ms: None,
                    })
                } else {
                    let msg = match (title.is_empty(), description) {
                        (false, Some(desc)) => format!("{title}: {desc}"),
                        (false, None) => title.to_owned(),
                        (true, Some(desc)) => desc,
                        (true, None) => String::new(),
                    };
                    (!msg.is_empty()).then(|| TranscriptItem::SystemNotice {
                        id: alloc_msg_id(&mut self.next_message_seq),
                        message: msg,
                    })
                };

                if let Some(item) = item {
                    if let Some(replay) = self.replay_buffer.as_mut() {
                        flush_replay_user(replay, &mut self.next_message_seq);
                        flush_replay_assistant(
                            replay,
                            &mut self.next_message_seq,
                            &self.current_model,
                        );
                        replay.messages.push(item);
                    } else {
                        self.transcript.push(item.clone());
                        self.emit(AgentEvent::MessageStarted { item });
                    }
                }
            }
            "plan" => {
                let entries = parse_plan_entries(update);
                if let Some(replay) = self.replay_buffer.as_mut() {
                    replay.plan_entries = entries;
                } else {
                    self.emit(AgentEvent::PlanUpdated(entries));
                }
            }
            "subagent_update" => {
                let parent_sid = msg_sid
                    .map(ToOwned::to_owned)
                    .or_else(|| {
                        self.replay_buffer
                            .as_ref()
                            .map(|r| r.requested_session_id.clone())
                    })
                    .or_else(|| self.session_id.clone())
                    .unwrap_or_default();
                self.handle_subagent_update(&parent_sid, update);
            }
            "session_message" | "session_message_chunk" => {
                let is_chunk = kind == "session_message_chunk";
                let enclosing_sid = msg_sid
                    .map(ToOwned::to_owned)
                    .or_else(|| {
                        self.replay_buffer
                            .as_ref()
                            .map(|r| r.requested_session_id.clone())
                    })
                    .or_else(|| self.session_id.clone())
                    .unwrap_or_default();
                let message_id = non_empty_str_field(update, "messageId");
                if let Some(replay) = self.replay_buffer.as_mut() {
                    let enclosing_parent_sid = replay
                        .subagents
                        .get(&enclosing_sid)
                        .map(|s| s.info.parent_session_id.clone());
                    let peer_title_map: HashMap<String, String> = replay
                        .subagents
                        .iter()
                        .map(|(k, v)| (k.clone(), subagent_display_title(&v.info)))
                        .collect();
                    let lookup = |sid: &str| peer_title_map.get(sid).cloned();
                    let is_existing_top_level = message_id
                        .as_deref()
                        .is_some_and(|mid| replay.session_messages.contains_key(mid));
                    let from_parent = if is_existing_top_level {
                        true
                    } else {
                        is_incoming_from_parent_update(
                            &enclosing_sid,
                            enclosing_parent_sid.as_deref(),
                            update,
                        )
                    };
                    if from_parent {
                        if !is_existing_top_level {
                            flush_replay_user(replay, &mut self.next_message_seq);
                            flush_replay_assistant(
                                replay,
                                &mut self.next_message_seq,
                                &self.current_model,
                            );
                        }
                        apply_session_message_update(
                            &mut replay.messages,
                            &mut replay.session_messages,
                            &mut self.next_message_seq,
                            &enclosing_sid,
                            enclosing_parent_sid.as_deref(),
                            update,
                            is_chunk,
                            lookup,
                        );
                    } else {
                        let updated_pending =
                            replay.pending_assistant.as_mut().is_some_and(|blocks| {
                                update_existing_session_message_block(
                                    blocks,
                                    &enclosing_sid,
                                    enclosing_parent_sid.as_deref(),
                                    update,
                                    is_chunk,
                                    lookup,
                                )
                            });
                        if !updated_pending {
                            let updated_prior = update_existing_session_message_in_messages(
                                &mut replay.messages,
                                &enclosing_sid,
                                enclosing_parent_sid.as_deref(),
                                update,
                                is_chunk,
                                lookup,
                            )
                            .is_some();
                            if !updated_prior
                                && let Some(block) = build_session_message_block(
                                    &enclosing_sid,
                                    enclosing_parent_sid.as_deref(),
                                    update,
                                    lookup,
                                )
                            {
                                flush_replay_user(replay, &mut self.next_message_seq);
                                replay
                                    .pending_assistant
                                    .get_or_insert_with(Vec::new)
                                    .push(block);
                            }
                        }
                    }
                } else {
                    let enclosing_parent_sid = self
                        .subagents
                        .get(&enclosing_sid)
                        .map(|s| s.info.parent_session_id.clone());
                    let peer_title_map: HashMap<String, String> = self
                        .subagents
                        .iter()
                        .map(|(k, v)| (k.clone(), subagent_display_title(&v.info)))
                        .collect();
                    let lookup = |sid: &str| peer_title_map.get(sid).cloned();
                    let is_existing_top_level = message_id
                        .as_deref()
                        .is_some_and(|mid| self.session_messages.contains_key(mid));
                    let updated_streaming =
                        self.streaming_assistant.as_mut().is_some_and(|assistant| {
                            update_existing_session_message_block(
                                &mut assistant.blocks,
                                &enclosing_sid,
                                enclosing_parent_sid.as_deref(),
                                update,
                                is_chunk,
                                lookup,
                            )
                        });
                    if updated_streaming {
                        if let Some(assistant) = &self.streaming_assistant {
                            self.emit(AgentEvent::MessageUpdated {
                                id: assistant.id.clone(),
                                blocks: assistant.blocks.clone(),
                                usage: assistant.usage.clone(),
                            });
                        }
                    } else if is_existing_top_level {
                        if let Some((item, is_new)) = apply_session_message_update(
                            &mut self.transcript,
                            &mut self.session_messages,
                            &mut self.next_message_seq,
                            &enclosing_sid,
                            enclosing_parent_sid.as_deref(),
                            update,
                            is_chunk,
                            lookup,
                        ) {
                            if is_new {
                                self.emit(AgentEvent::MessageStarted { item });
                            } else {
                                self.emit(AgentEvent::MessageEnded { item });
                            }
                        }
                    } else if let Some(idx) = update_existing_session_message_in_messages(
                        &mut self.transcript,
                        &enclosing_sid,
                        enclosing_parent_sid.as_deref(),
                        update,
                        is_chunk,
                        lookup,
                    ) {
                        if let Some(TranscriptItem::Assistant {
                            id, blocks, usage, ..
                        }) = self.transcript.get(idx)
                        {
                            self.emit(AgentEvent::MessageUpdated {
                                id: id.clone(),
                                blocks: blocks.clone(),
                                usage: usage.clone(),
                            });
                        }
                    } else if is_incoming_from_parent_update(
                        &enclosing_sid,
                        enclosing_parent_sid.as_deref(),
                        update,
                    ) {
                        if let Some((item, is_new)) = apply_session_message_update(
                            &mut self.transcript,
                            &mut self.session_messages,
                            &mut self.next_message_seq,
                            &enclosing_sid,
                            enclosing_parent_sid.as_deref(),
                            update,
                            is_chunk,
                            lookup,
                        ) {
                            if is_new {
                                self.emit(AgentEvent::MessageStarted { item });
                            } else {
                                self.emit(AgentEvent::MessageEnded { item });
                            }
                        }
                    } else if self.streaming_assistant.is_some() || self.is_streaming {
                        if let Some(block) = build_session_message_block(
                            &enclosing_sid,
                            enclosing_parent_sid.as_deref(),
                            update,
                            lookup,
                        ) {
                            self.ensure_streaming_assistant();
                            if let Some(assistant) = self.streaming_assistant.as_mut() {
                                assistant.blocks.push(block);
                                let id = assistant.id.clone();
                                let blocks = assistant.blocks.clone();
                                let usage = assistant.usage.clone();
                                self.emit(AgentEvent::MessageUpdated { id, blocks, usage });
                            }
                        }
                    } else if let Some((item, is_new)) = apply_session_message_update(
                        &mut self.transcript,
                        &mut self.session_messages,
                        &mut self.next_message_seq,
                        &enclosing_sid,
                        enclosing_parent_sid.as_deref(),
                        update,
                        is_chunk,
                        lookup,
                    ) {
                        if is_new {
                            self.emit(AgentEvent::MessageStarted { item });
                        } else {
                            self.emit(AgentEvent::MessageEnded { item });
                        }
                    }
                }
            }
            "cursor_update" => {}
            "session_info_update" => {
                let title = update
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                if let Some(title_val) = title {
                    if let Some(replay) = self.replay_buffer.as_mut() {
                        replay.title = Some(title_val);
                    } else {
                        self.session_name = Some(title_val.clone());
                        self.emit(AgentEvent::SessionInfoChanged {
                            name: Some(title_val),
                            session_id: self.session_id.clone(),
                            session_file: None,
                        });
                    }
                }
            }
            "usage_update" => {
                if let Some(usage) = parse_acp_usage(update) {
                    if let Some(replay) = self.replay_buffer.as_mut() {
                        replay.last_usage =
                            Some(merge_agent_usage(replay.last_usage.as_ref(), usage));
                    } else {
                        let merged = merge_agent_usage(self.last_usage.as_ref(), usage.clone());
                        self.last_usage = Some(merged.clone());
                        if let Some(assistant) = self.streaming_assistant.as_mut() {
                            assistant.usage =
                                Some(merge_agent_usage(assistant.usage.as_ref(), usage));
                        }
                        self.emit(AgentEvent::UsageUpdated(merged));
                    }
                }
            }
            _ => {}
        }
    }

    fn ensure_streaming_assistant(&mut self) {
        if !self.is_streaming {
            self.is_streaming = true;
            self.emit(AgentEvent::RunStateChanged(AgentRunState::Streaming));
        }
        if self.streaming_assistant.is_some() {
            return;
        }
        let id = self.next_msg_id();
        let model = self.current_model.as_ref().map(|m| m.id.clone());
        let provider = self
            .current_model
            .as_ref()
            .map(|m| m.provider.clone())
            .filter(|p| !p.is_empty());
        self.streaming_assistant = Some(StreamingAssistant {
            id: id.clone(),
            blocks: Vec::new(),
            usage: None,
        });
        self.emit(AgentEvent::MessageStarted {
            item: TranscriptItem::Assistant {
                id,
                blocks: Vec::new(),
                model,
                provider,
                usage: None,
                stop_reason: None,
                error_message: None,
                streaming: true,
                timestamp_ms: None,
                duration_ms: None,
            },
        });
    }

    fn handle_tool_call_update(
        &mut self,
        update: &Value,
        is_initial: bool,
        msg_id: Option<String>,
    ) {
        let Some(tool_call_id) = update
            .get("toolCallId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
        else {
            return;
        };

        if agy_bridge::is_update_steps_tool(update)
            || self.suppressed_step_tool_ids.contains(&tool_call_id)
        {
            self.suppressed_step_tool_ids.insert(tool_call_id);
            if let Some(entries) = parse_update_steps_plan_entries(update) {
                if let Some(replay) = self.replay_buffer.as_mut() {
                    replay.plan_entries = entries;
                    replay.plan_dirty = replay.allow_live_preview;
                } else {
                    self.emit(AgentEvent::PlanUpdated(entries));
                }
            }
            return;
        }

        let title = update
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let kind = update
            .get("kind")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let status_str = update.get("status").and_then(Value::as_str);
        let raw_input = update.get("rawInput").cloned();
        let location_line = update
            .get("locations")
            .and_then(Value::as_array)
            .and_then(|locs| locs.first())
            .and_then(|loc| loc.get("line"))
            .and_then(Value::as_u64)
            .filter(|line| *line > 0);
        let extracted_paths = extract_acp_repo_paths(update, &self.repo_root);
        let output_text = format_acp_tool_output(update.get("content"), update.get("rawOutput"));

        if let Some(replay) = self.replay_buffer.as_mut() {
            flush_replay_user(replay, &mut self.next_message_seq);
            if let Some(mid) = msg_id {
                replay.pending_assistant_message_id = Some(mid);
            }
            let blocks = replay.pending_assistant.get_or_insert_with(Vec::new);
            upsert_tool_call_block(
                blocks,
                &tool_call_id,
                title,
                kind,
                status_str,
                raw_input,
                location_line,
                extracted_paths,
                output_text,
            );
            return;
        }

        if let Some(mid) = msg_id {
            self.last_assistant_message_id = Some(mid);
        }
        self.ensure_streaming_assistant();
        let Some(assistant) = self.streaming_assistant.as_mut() else {
            return;
        };

        let existed = assistant
            .blocks
            .iter()
            .any(|b| matches!(b, AssistantBlock::ToolCall { id, .. } if id == &tool_call_id));
        let updated_snapshot = upsert_tool_call_block(
            &mut assistant.blocks,
            &tool_call_id,
            title,
            kind,
            status_str,
            raw_input,
            location_line,
            extracted_paths,
            output_text.clone(),
        );

        let assistant_id = assistant.id.clone();
        let blocks = assistant.blocks.clone();
        let usage = assistant.usage.clone();

        self.emit(AgentEvent::MessageUpdated {
            id: assistant_id,
            blocks,
            usage,
        });

        let (tool_name, args, repo_paths, status, partial_output, final_output, is_error) =
            updated_snapshot;

        if is_initial || !existed {
            self.emit(AgentEvent::ToolExecutionStarted {
                tool_call_id: tool_call_id.clone(),
                tool_name: tool_name.clone(),
                args,
                repo_paths,
            });
        }

        match status {
            ToolCallStatus::Completed | ToolCallStatus::Error => {
                self.emit(AgentEvent::ToolExecutionEnded {
                    tool_call_id,
                    tool_name,
                    output: final_output.or(partial_output),
                    is_error,
                    duration_ms: None,
                });
            }
            ToolCallStatus::Running | ToolCallStatus::StreamingArgs => {
                if !is_initial || output_text.is_some() {
                    self.emit(AgentEvent::ToolExecutionUpdated {
                        tool_call_id,
                        tool_name,
                        partial_output,
                    });
                }
            }
        }
    }

    fn handle_subagent_update(&mut self, parent_sid: &str, update: &Value) {
        let Some(child_sid) = update
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
        else {
            return;
        };

        if let Some(replay) = self.replay_buffer.as_mut() {
            let is_new = !replay.subagents.contains_key(&child_sid);
            if is_new {
                replay.subagent_order.push(child_sid.clone());
            }
            let sub = replay
                .subagents
                .entry(child_sid.clone())
                .or_insert_with(|| {
                    ReplaySubagentState::new(child_sid.clone(), parent_sid.to_owned())
                });
            if sub.info.parent_session_id.is_empty() && !parent_sid.is_empty() {
                sub.info.parent_session_id = parent_sid.to_owned();
            }
            apply_subagent_update_patch(&mut sub.info, update);
            let info = sub.info.clone();

            if parent_sid == replay.requested_session_id {
                flush_replay_user(replay, &mut self.next_message_seq);
                upsert_parent_inline_subagent(
                    &mut replay.pending_assistant,
                    &mut replay.messages,
                    &mut self.next_message_seq,
                    &info,
                );
            } else if let Some(parent_sub) = replay.subagents.get_mut(parent_sid) {
                flush_subagent_replay_user(parent_sub, &mut self.next_message_seq);
                upsert_parent_inline_subagent(
                    &mut parent_sub.pending_assistant,
                    &mut parent_sub.messages,
                    &mut self.next_message_seq,
                    &info,
                );
            }
            return;
        }

        let is_new = !self.subagents.contains_key(&child_sid);
        if is_new {
            self.subagent_order.push(child_sid.clone());
        }
        let mut settled_event: Option<(bool, Option<String>)> = None;
        let mut became_running = false;
        let info = {
            let sub = self.subagents.entry(child_sid.clone()).or_insert_with(|| {
                AcpSubagentSlot::new(SubagentInfo {
                    session_id: child_sid.clone(),
                    parent_session_id: parent_sid.to_owned(),
                    ..Default::default()
                })
            });
            if sub.info.parent_session_id.is_empty() && !parent_sid.is_empty() {
                sub.info.parent_session_id = parent_sid.to_owned();
            }
            let was_active = sub.is_streaming || sub.info.state.is_active();
            apply_subagent_update_patch(&mut sub.info, update);
            match &sub.info.state {
                SubagentState::Running | SubagentState::RequiresAction => {
                    if !sub.is_streaming && matches!(sub.info.state, SubagentState::Running) {
                        became_running = true;
                    }
                    sub.is_streaming = true;
                }
                SubagentState::Idle {
                    stop_reason,
                    error_message,
                } => {
                    let aborted = stop_reason.as_deref() == Some("cancelled");
                    sub.is_streaming = false;
                    if let Some(mut assistant) = sub.streaming_assistant.take() {
                        settle_unfinished_tool_calls(&mut assistant.blocks, aborted);
                        let item = TranscriptItem::Assistant {
                            id: assistant.id,
                            blocks: assistant.blocks,
                            model: sub.info.model.as_ref().map(|m| m.id.clone()),
                            provider: sub
                                .info
                                .model
                                .as_ref()
                                .map(|m| m.provider.clone())
                                .filter(|p| !p.is_empty()),
                            usage: assistant.usage,
                            stop_reason: stop_reason.clone(),
                            error_message: error_message.clone(),
                            streaming: false,
                            timestamp_ms: None,
                            duration_ms: None,
                        };
                        sub.transcript.push(item.clone());
                        self.events
                            .send_blocking(AgentEvent::SubagentEvent {
                                session_id: child_sid.clone(),
                                event: Box::new(AgentEvent::MessageEnded { item }),
                            })
                            .ok();
                    }
                    if was_active || stop_reason.is_some() || error_message.is_some() {
                        settled_event = Some((aborted, error_message.clone()));
                    }
                }
                SubagentState::Unknown => {
                    sub.is_streaming = false;
                }
            }
            sub.info.clone()
        };

        if let Some((aborted, error_message)) = settled_event {
            if let Some(err) = error_message {
                self.emit(AgentEvent::SubagentEvent {
                    session_id: child_sid.clone(),
                    event: Box::new(AgentEvent::Error(err)),
                });
            }
            self.emit(AgentEvent::SubagentEvent {
                session_id: child_sid.clone(),
                event: Box::new(AgentEvent::AgentSettled { aborted }),
            });
            self.emit(AgentEvent::SubagentEvent {
                session_id: child_sid.clone(),
                event: Box::new(AgentEvent::RunStateChanged(AgentRunState::Idle)),
            });
        } else if became_running {
            self.emit(AgentEvent::SubagentEvent {
                session_id: child_sid.clone(),
                event: Box::new(AgentEvent::RunStateChanged(AgentRunState::Streaming)),
            });
        }

        if self.session_id.as_deref() == Some(parent_sid) || parent_sid.is_empty() {
            let mut streaming_blocks = self.streaming_assistant.as_mut().map(|a| &mut a.blocks);
            let action = upsert_live_parent_inline_subagent(
                streaming_blocks.as_deref_mut(),
                &mut self.transcript,
                &mut self.next_message_seq,
                &info,
            );
            match action {
                InlineSubagentSync::StreamingAssistantUpdated => {
                    if let Some(assistant) = &self.streaming_assistant {
                        self.emit(AgentEvent::MessageUpdated {
                            id: assistant.id.clone(),
                            blocks: assistant.blocks.clone(),
                            usage: assistant.usage.clone(),
                        });
                    }
                }
                InlineSubagentSync::CardStarted(item) => {
                    self.emit(AgentEvent::MessageStarted { item });
                }
                InlineSubagentSync::UpdatedInTranscript => {}
            }
        } else if let Some(parent_sub) = self.subagents.get_mut(parent_sid) {
            let mut streaming_blocks = parent_sub
                .streaming_assistant
                .as_mut()
                .map(|a| &mut a.blocks);
            let action = upsert_live_parent_inline_subagent(
                streaming_blocks.as_deref_mut(),
                &mut parent_sub.transcript,
                &mut self.next_message_seq,
                &info,
            );
            let parent_event = match action {
                InlineSubagentSync::StreamingAssistantUpdated => parent_sub
                    .streaming_assistant
                    .as_ref()
                    .map(|assistant| AgentEvent::SubagentEvent {
                        session_id: parent_sid.to_owned(),
                        event: Box::new(AgentEvent::MessageUpdated {
                            id: assistant.id.clone(),
                            blocks: assistant.blocks.clone(),
                            usage: assistant.usage.clone(),
                        }),
                    }),
                InlineSubagentSync::CardStarted(item) => Some(AgentEvent::SubagentEvent {
                    session_id: parent_sid.to_owned(),
                    event: Box::new(AgentEvent::MessageStarted { item }),
                }),
                InlineSubagentSync::UpdatedInTranscript => None,
            };
            if let Some(ev) = parent_event {
                self.emit(ev);
            }
        }

        self.emit(AgentEvent::SubagentUpdated(info));
    }

    fn handle_replay_subagent_update(&mut self, sid: &str, update: &Value, kind: &str) {
        if kind == "subagent_update" {
            self.handle_subagent_update(sid, update);
            return;
        }
        let Some(replay) = self.replay_buffer.as_mut() else {
            return;
        };
        let (enclosing_parent_sid, peer_title_map) =
            if matches!(kind, "session_message" | "session_message_chunk") {
                let parent = replay
                    .subagents
                    .get(sid)
                    .map(|s| s.info.parent_session_id.clone());
                let titles: HashMap<String, String> = replay
                    .subagents
                    .iter()
                    .map(|(k, v)| (k.clone(), subagent_display_title(&v.info)))
                    .collect();
                (parent, titles)
            } else {
                (None, HashMap::new())
            };
        let Some(sub) = replay.subagents.get_mut(sid) else {
            return;
        };
        match kind {
            "user_message_chunk" => {
                let text = update
                    .get("content")
                    .map(extract_acp_content_text)
                    .unwrap_or_default();
                let model = sub.info.model.clone();
                flush_subagent_replay_assistant(sub, &mut self.next_message_seq, &model);
                sub.pending_user_text.push_str(&text);
            }
            "agent_message_chunk" => {
                let text = update
                    .get("content")
                    .map(extract_acp_content_text)
                    .unwrap_or_default();
                flush_subagent_replay_user(sub, &mut self.next_message_seq);
                let blocks = sub.pending_assistant.get_or_insert_with(Vec::new);
                append_text_block(blocks, &text);
            }
            "agent_thought_chunk" => {
                let text = update
                    .get("content")
                    .map(extract_acp_content_text)
                    .unwrap_or_default();
                flush_subagent_replay_user(sub, &mut self.next_message_seq);
                let blocks = sub.pending_assistant.get_or_insert_with(Vec::new);
                append_thinking_block(blocks, &text);
            }
            "tool_call" | "tool_call_update" => {
                let Some(tool_call_id) = update
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                else {
                    return;
                };
                if agy_bridge::is_update_steps_tool(update)
                    || self.suppressed_step_tool_ids.contains(&tool_call_id)
                {
                    self.suppressed_step_tool_ids.insert(tool_call_id);
                    if let Some(entries) = parse_update_steps_plan_entries(update) {
                        sub.plan_entries = entries;
                    }
                    return;
                }
                let title = non_empty_str_field(update, "title");
                let tool_kind = non_empty_str_field(update, "kind");
                let status_str = update.get("status").and_then(Value::as_str);
                let raw_input = update.get("rawInput").cloned();
                let location_line = update
                    .get("locations")
                    .and_then(Value::as_array)
                    .and_then(|locs| locs.first())
                    .and_then(|loc| loc.get("line"))
                    .and_then(Value::as_u64)
                    .filter(|line| *line > 0);
                let extracted_paths = extract_acp_repo_paths(update, &self.repo_root);
                let output_text =
                    format_acp_tool_output(update.get("content"), update.get("rawOutput"));
                flush_subagent_replay_user(sub, &mut self.next_message_seq);
                let blocks = sub.pending_assistant.get_or_insert_with(Vec::new);
                upsert_tool_call_block(
                    blocks,
                    &tool_call_id,
                    title,
                    tool_kind,
                    status_str,
                    raw_input,
                    location_line,
                    extracted_paths,
                    output_text,
                );
            }
            "session_message" | "session_message_chunk" => {
                let is_chunk = kind == "session_message_chunk";
                let lookup = |peer_sid: &str| peer_title_map.get(peer_sid).cloned();
                let is_existing_top_level = non_empty_str_field(update, "messageId")
                    .is_some_and(|mid| sub.session_messages.contains_key(&mid));
                let from_parent = if is_existing_top_level {
                    true
                } else {
                    is_incoming_from_parent_update(sid, enclosing_parent_sid.as_deref(), update)
                };
                if from_parent {
                    if !is_existing_top_level {
                        flush_subagent_replay_user(sub, &mut self.next_message_seq);
                        let model = sub.info.model.clone();
                        flush_subagent_replay_assistant(sub, &mut self.next_message_seq, &model);
                    }
                    apply_session_message_update(
                        &mut sub.messages,
                        &mut sub.session_messages,
                        &mut self.next_message_seq,
                        sid,
                        enclosing_parent_sid.as_deref(),
                        update,
                        is_chunk,
                        lookup,
                    );
                } else {
                    let updated_pending = sub.pending_assistant.as_mut().is_some_and(|blocks| {
                        update_existing_session_message_block(
                            blocks,
                            sid,
                            enclosing_parent_sid.as_deref(),
                            update,
                            is_chunk,
                            lookup,
                        )
                    });
                    if !updated_pending {
                        let updated_prior = update_existing_session_message_in_messages(
                            &mut sub.messages,
                            sid,
                            enclosing_parent_sid.as_deref(),
                            update,
                            is_chunk,
                            lookup,
                        )
                        .is_some();
                        if !updated_prior
                            && let Some(block) = build_session_message_block(
                                sid,
                                enclosing_parent_sid.as_deref(),
                                update,
                                lookup,
                            )
                        {
                            flush_subagent_replay_user(sub, &mut self.next_message_seq);
                            sub.pending_assistant
                                .get_or_insert_with(Vec::new)
                                .push(block);
                        }
                    }
                }
            }
            "plan" => {
                sub.plan_entries = parse_plan_entries(update);
            }
            "session_info_update" => {
                if let Some(title) = non_empty_str_field(update, "title") {
                    sub.info.title = Some(title);
                }
            }
            "config_option_update" | "config_options_update" => {
                if let Some(options) = update.get("configOptions") {
                    apply_subagent_config_options(&mut sub.info, options);
                }
            }
            "usage_update" => {
                if let Some(usage) = parse_acp_usage(update) {
                    sub.last_usage = Some(merge_agent_usage(sub.last_usage.as_ref(), usage));
                }
            }
            "state_update" => {
                if let Some(obj) = update.as_object() {
                    sub.info.state = parse_subagent_state(obj);
                }
            }
            "notice" => {
                if let Some(item) = parse_acp_notice_item(update, &mut self.next_message_seq) {
                    flush_subagent_replay_user(sub, &mut self.next_message_seq);
                    let model = sub.info.model.clone();
                    flush_subagent_replay_assistant(sub, &mut self.next_message_seq, &model);
                    sub.messages.push(item);
                }
            }
            _ => {}
        }
    }

    fn handle_live_subagent_update(&mut self, sid: &str, update: &Value, kind: &str) {
        if kind == "subagent_update" {
            self.handle_subagent_update(sid, update);
            return;
        }
        let mut emitted: Vec<AgentEvent> = Vec::new();
        let mut updated_info: Option<SubagentInfo> = None;

        let (enclosing_parent_sid, peer_title_map) =
            if matches!(kind, "session_message" | "session_message_chunk") {
                let parent = self
                    .subagents
                    .get(sid)
                    .map(|s| s.info.parent_session_id.clone());
                let titles: HashMap<String, String> = self
                    .subagents
                    .iter()
                    .map(|(k, v)| (k.clone(), subagent_display_title(&v.info)))
                    .collect();
                (parent, titles)
            } else {
                (None, HashMap::new())
            };

        {
            let Some(sub) = self.subagents.get_mut(sid) else {
                return;
            };
            match kind {
                "agent_message_chunk" => {
                    let text = update
                        .get("content")
                        .map(extract_acp_content_text)
                        .unwrap_or_default();
                    ensure_subagent_streaming_assistant(
                        sub,
                        &mut self.next_message_seq,
                        &mut emitted,
                    );
                    if let Some(assistant) = sub.streaming_assistant.as_mut() {
                        append_text_block(&mut assistant.blocks, &text);
                        emitted.push(AgentEvent::MessageUpdated {
                            id: assistant.id.clone(),
                            blocks: assistant.blocks.clone(),
                            usage: assistant.usage.clone(),
                        });
                    }
                }
                "agent_thought_chunk" => {
                    let text = update
                        .get("content")
                        .map(extract_acp_content_text)
                        .unwrap_or_default();
                    ensure_subagent_streaming_assistant(
                        sub,
                        &mut self.next_message_seq,
                        &mut emitted,
                    );
                    if let Some(assistant) = sub.streaming_assistant.as_mut() {
                        append_thinking_block(&mut assistant.blocks, &text);
                        emitted.push(AgentEvent::MessageUpdated {
                            id: assistant.id.clone(),
                            blocks: assistant.blocks.clone(),
                            usage: assistant.usage.clone(),
                        });
                    }
                }
                "tool_call" | "tool_call_update" => {
                    let is_initial = kind == "tool_call";
                    let Some(tool_call_id) = update
                        .get("toolCallId")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                    else {
                        return;
                    };
                    if agy_bridge::is_update_steps_tool(update)
                        || self.suppressed_step_tool_ids.contains(&tool_call_id)
                    {
                        self.suppressed_step_tool_ids.insert(tool_call_id);
                        if let Some(entries) = parse_update_steps_plan_entries(update) {
                            sub.plan_entries = entries.clone();
                            emitted.push(AgentEvent::PlanUpdated(entries));
                        }
                        return;
                    }
                    let title = non_empty_str_field(update, "title");
                    let tool_kind = non_empty_str_field(update, "kind");
                    let status_str = update.get("status").and_then(Value::as_str);
                    let raw_input = update.get("rawInput").cloned();
                    let location_line = update
                        .get("locations")
                        .and_then(Value::as_array)
                        .and_then(|locs| locs.first())
                        .and_then(|loc| loc.get("line"))
                        .and_then(Value::as_u64)
                        .filter(|line| *line > 0);
                    let extracted_paths = extract_acp_repo_paths(update, &self.repo_root);
                    let output_text =
                        format_acp_tool_output(update.get("content"), update.get("rawOutput"));

                    ensure_subagent_streaming_assistant(
                        sub,
                        &mut self.next_message_seq,
                        &mut emitted,
                    );
                    if let Some(assistant) = sub.streaming_assistant.as_mut() {
                        let existed = assistant.blocks.iter().any(
                            |b| matches!(b, AssistantBlock::ToolCall { id, .. } if id == &tool_call_id),
                        );
                        let (
                            tool_name,
                            args,
                            repo_paths,
                            status,
                            partial_output,
                            final_output,
                            is_error,
                        ) = upsert_tool_call_block(
                            &mut assistant.blocks,
                            &tool_call_id,
                            title,
                            tool_kind,
                            status_str,
                            raw_input,
                            location_line,
                            extracted_paths,
                            output_text.clone(),
                        );
                        emitted.push(AgentEvent::MessageUpdated {
                            id: assistant.id.clone(),
                            blocks: assistant.blocks.clone(),
                            usage: assistant.usage.clone(),
                        });
                        if is_initial || !existed {
                            emitted.push(AgentEvent::ToolExecutionStarted {
                                tool_call_id: tool_call_id.clone(),
                                tool_name: tool_name.clone(),
                                args,
                                repo_paths,
                            });
                        }
                        match status {
                            ToolCallStatus::Completed | ToolCallStatus::Error => {
                                emitted.push(AgentEvent::ToolExecutionEnded {
                                    tool_call_id,
                                    tool_name,
                                    output: final_output.or(partial_output),
                                    is_error,
                                    duration_ms: None,
                                });
                            }
                            ToolCallStatus::Running | ToolCallStatus::StreamingArgs => {
                                if !is_initial || output_text.is_some() {
                                    emitted.push(AgentEvent::ToolExecutionUpdated {
                                        tool_call_id,
                                        tool_name,
                                        partial_output,
                                    });
                                }
                            }
                        }
                    }
                }
                "session_message" | "session_message_chunk" => {
                    let is_chunk = kind == "session_message_chunk";
                    let lookup = |peer_sid: &str| peer_title_map.get(peer_sid).cloned();
                    let is_existing_top_level = non_empty_str_field(update, "messageId")
                        .is_some_and(|mid| sub.session_messages.contains_key(&mid));
                    let updated_streaming =
                        sub.streaming_assistant.as_mut().is_some_and(|assistant| {
                            update_existing_session_message_block(
                                &mut assistant.blocks,
                                sid,
                                enclosing_parent_sid.as_deref(),
                                update,
                                is_chunk,
                                lookup,
                            )
                        });
                    if updated_streaming {
                        if let Some(assistant) = &sub.streaming_assistant {
                            emitted.push(AgentEvent::MessageUpdated {
                                id: assistant.id.clone(),
                                blocks: assistant.blocks.clone(),
                                usage: assistant.usage.clone(),
                            });
                        }
                    } else if is_existing_top_level {
                        if let Some((item, is_new)) = apply_session_message_update(
                            &mut sub.transcript,
                            &mut sub.session_messages,
                            &mut self.next_message_seq,
                            sid,
                            enclosing_parent_sid.as_deref(),
                            update,
                            is_chunk,
                            lookup,
                        ) {
                            if is_new {
                                emitted.push(AgentEvent::MessageStarted { item });
                            } else {
                                emitted.push(AgentEvent::MessageEnded { item });
                            }
                        }
                    } else if let Some(idx) = update_existing_session_message_in_messages(
                        &mut sub.transcript,
                        sid,
                        enclosing_parent_sid.as_deref(),
                        update,
                        is_chunk,
                        lookup,
                    ) {
                        if let Some(TranscriptItem::Assistant {
                            id, blocks, usage, ..
                        }) = sub.transcript.get(idx)
                        {
                            emitted.push(AgentEvent::MessageUpdated {
                                id: id.clone(),
                                blocks: blocks.clone(),
                                usage: usage.clone(),
                            });
                        }
                    } else if is_incoming_from_parent_update(
                        sid,
                        enclosing_parent_sid.as_deref(),
                        update,
                    ) {
                        flush_subagent_streaming_assistant(sub, &mut emitted);
                        if let Some((item, is_new)) = apply_session_message_update(
                            &mut sub.transcript,
                            &mut sub.session_messages,
                            &mut self.next_message_seq,
                            sid,
                            enclosing_parent_sid.as_deref(),
                            update,
                            is_chunk,
                            lookup,
                        ) {
                            if is_new {
                                emitted.push(AgentEvent::MessageStarted { item });
                            } else {
                                emitted.push(AgentEvent::MessageEnded { item });
                            }
                        }
                    } else if sub.streaming_assistant.is_some() || sub.is_streaming {
                        if let Some(block) = build_session_message_block(
                            sid,
                            enclosing_parent_sid.as_deref(),
                            update,
                            lookup,
                        ) {
                            ensure_subagent_streaming_assistant(
                                sub,
                                &mut self.next_message_seq,
                                &mut emitted,
                            );
                            if let Some(assistant) = sub.streaming_assistant.as_mut() {
                                assistant.blocks.push(block);
                                emitted.push(AgentEvent::MessageUpdated {
                                    id: assistant.id.clone(),
                                    blocks: assistant.blocks.clone(),
                                    usage: assistant.usage.clone(),
                                });
                            }
                        }
                    } else if let Some((item, is_new)) = apply_session_message_update(
                        &mut sub.transcript,
                        &mut sub.session_messages,
                        &mut self.next_message_seq,
                        sid,
                        enclosing_parent_sid.as_deref(),
                        update,
                        is_chunk,
                        lookup,
                    ) {
                        if is_new {
                            emitted.push(AgentEvent::MessageStarted { item });
                        } else {
                            emitted.push(AgentEvent::MessageEnded { item });
                        }
                    }
                }
                "plan" => {
                    let entries = parse_plan_entries(update);
                    sub.plan_entries = entries.clone();
                    emitted.push(AgentEvent::PlanUpdated(entries));
                }
                "session_info_update" => {
                    if let Some(title) = non_empty_str_field(update, "title") {
                        sub.info.title = Some(title.clone());
                        updated_info = Some(sub.info.clone());
                        emitted.push(AgentEvent::SessionInfoChanged {
                            name: Some(title),
                            session_id: Some(sid.to_owned()),
                            session_file: None,
                        });
                    }
                }
                "config_option_update" | "config_options_update" => {
                    if let Some(options) = update.get("configOptions") {
                        let prev_model = sub.info.model.clone();
                        if apply_subagent_config_options(&mut sub.info, options) {
                            reconcile_usage_on_model_change(
                                &mut sub.last_usage,
                                prev_model.as_ref(),
                                sub.info.model.as_ref(),
                            );
                            updated_info = Some(sub.info.clone());
                        }
                    }
                }
                "usage_update" => {
                    if let Some(usage) = parse_acp_usage(update) {
                        let merged = merge_agent_usage(sub.last_usage.as_ref(), usage.clone());
                        sub.last_usage = Some(merged.clone());
                        if let Some(assistant) = sub.streaming_assistant.as_mut() {
                            assistant.usage =
                                Some(merge_agent_usage(assistant.usage.as_ref(), usage));
                        }
                        emitted.push(AgentEvent::UsageUpdated(merged));
                    }
                }
                "state_update" => {
                    if let Some(obj) = update.as_object() {
                        let next_state = parse_subagent_state(obj);
                        sub.info.state = next_state.clone();
                        updated_info = Some(sub.info.clone());
                        match next_state {
                            SubagentState::Running | SubagentState::RequiresAction => {
                                if !sub.is_streaming && matches!(next_state, SubagentState::Running)
                                {
                                    sub.is_streaming = true;
                                    emitted.push(AgentEvent::RunStateChanged(
                                        AgentRunState::Streaming,
                                    ));
                                } else {
                                    sub.is_streaming = true;
                                }
                            }
                            SubagentState::Idle {
                                stop_reason,
                                error_message,
                            } => {
                                let aborted = stop_reason.as_deref() == Some("cancelled");
                                sub.is_streaming = false;
                                if let Some(mut assistant) = sub.streaming_assistant.take() {
                                    settle_unfinished_tool_calls(&mut assistant.blocks, aborted);
                                    let item = TranscriptItem::Assistant {
                                        id: assistant.id,
                                        blocks: assistant.blocks,
                                        model: sub.info.model.as_ref().map(|m| m.id.clone()),
                                        provider: sub
                                            .info
                                            .model
                                            .as_ref()
                                            .map(|m| m.provider.clone())
                                            .filter(|p| !p.is_empty()),
                                        usage: assistant.usage,
                                        stop_reason,
                                        error_message: error_message.clone(),
                                        streaming: false,
                                        timestamp_ms: None,
                                        duration_ms: None,
                                    };
                                    sub.transcript.push(item.clone());
                                    emitted.push(AgentEvent::MessageEnded { item });
                                }
                                if let Some(err) = error_message {
                                    emitted.push(AgentEvent::Error(err));
                                }
                                emitted.push(AgentEvent::AgentSettled { aborted });
                                emitted.push(AgentEvent::RunStateChanged(AgentRunState::Idle));
                            }
                            SubagentState::Unknown => {
                                sub.is_streaming = false;
                            }
                        }
                    }
                }
                "notice" => {
                    if let Some(item) = parse_acp_notice_item(update, &mut self.next_message_seq) {
                        sub.transcript.push(item.clone());
                        emitted.push(AgentEvent::MessageStarted { item });
                    }
                }
                _ => {}
            }
        }

        if let Some(info) = updated_info {
            self.emit(AgentEvent::SubagentUpdated(info));
        }
        for event in emitted {
            self.emit(AgentEvent::SubagentEvent {
                session_id: sid.to_owned(),
                event: Box::new(event),
            });
        }
    }

    fn apply_config_options(&mut self, value: &Value) -> ConfigOptionsApplyResult {
        let Some(options_array) = value.as_array() else {
            return ConfigOptionsApplyResult::default();
        };
        let had_model_config = self.model_config_id.is_some();
        let had_mode_config = self.mode_config_id.is_some();
        let mut found_model = false;
        let mut found_thinking = false;
        let mut found_mode = false;
        self.extra_config_options.clear();

        for option in options_array {
            let Some(id) = option.get("id").and_then(Value::as_str) else {
                continue;
            };
            let category = option.get("category").and_then(Value::as_str);
            let current_value = option
                .get("currentValue")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let choices = option.get("options");

            if category == Some("model") || id == "model" {
                found_model = true;
                self.model_config_id = Some(id.to_owned());
                let parsed_models = parse_config_models(choices);
                self.models = parsed_models;
                self.current_model = current_value.map(|val| {
                    self.models
                        .iter()
                        .find(|m| m.id == val)
                        .cloned()
                        .unwrap_or_else(|| AgentModelInfo {
                            provider: String::new(),
                            id: val.clone(),
                            name: Some(val),
                            reasoning: None,
                            context_window: None,
                        })
                });
            } else if category == Some("thought_level")
                || matches!(id, "thought_level" | "reasoning_effort" | "thinking_level")
            {
                found_thinking = true;
                self.thinking_config_id = Some(id.to_owned());
                self.thinking_level_choices = parse_config_choices(choices);
                self.thinking_levels = self
                    .thinking_level_choices
                    .iter()
                    .map(|c| c.value.clone())
                    .collect();
                self.current_thinking_level = current_value;
            } else if category == Some("mode") || id == "mode" {
                found_mode = true;
                self.mode_config_id = Some(id.to_owned());
                self.modes = parse_config_modes(choices);
                self.current_mode_id = current_value;
            } else {
                let name = option
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(id)
                    .to_owned();
                let description = option
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                self.extra_config_options.push(AgentConfigOption {
                    id: id.to_owned(),
                    name,
                    category: category
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned),
                    description,
                    current_value: current_value.unwrap_or_default(),
                    options: parse_config_choices(choices),
                });
            }
        }

        if !found_thinking {
            self.thinking_config_id = None;
            self.thinking_levels.clear();
            self.thinking_level_choices.clear();
            self.current_thinking_level = None;
        }
        if !found_mode && had_mode_config {
            self.mode_config_id = None;
            self.modes.clear();
            self.current_mode_id = None;
        }
        if !found_model && had_model_config {
            self.model_config_id = None;
            self.models.clear();
            self.current_model = None;
        }

        ConfigOptionsApplyResult {
            applied: true,
            found_model,
            found_thinking,
            found_mode,
        }
    }

    fn apply_legacy_modes(&mut self, modes_obj: &Value) {
        let available = modes_obj
            .get("availableModes")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let id = item
                            .get("id")
                            .or_else(|| item.get("modeId"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())?
                            .to_owned();
                        let name = item
                            .get("name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(&id)
                            .to_owned();
                        let description = item
                            .get("description")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned);
                        Some(AgentModeInfo {
                            id,
                            name,
                            description,
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        self.modes = available;
        self.current_mode_id = modes_obj
            .get("currentModeId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
    }

    fn apply_legacy_models(&mut self, models_obj: &Value) {
        let available = models_obj
            .get("availableModels")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let id = item
                            .get("modelId")
                            .or_else(|| item.get("id"))
                            .and_then(Value::as_str)?
                            .to_owned();
                        let name = item
                            .get("name")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned)
                            .or_else(|| Some(id.clone()));
                        let provider = item
                            .get("provider")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        Some(AgentModelInfo {
                            provider,
                            id,
                            name,
                            reasoning: None,
                            context_window: None,
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        self.models = available;

        self.current_model = models_obj
            .get("currentModelId")
            .and_then(Value::as_str)
            .map(|current_id| {
                self.models
                    .iter()
                    .find(|m| m.id == current_id)
                    .cloned()
                    .unwrap_or_else(|| AgentModelInfo {
                        provider: String::new(),
                        id: current_id.to_owned(),
                        name: Some(current_id.to_owned()),
                        reasoning: None,
                        context_window: None,
                    })
            });
    }
}

fn alloc_msg_id(seq: &mut u64) -> String {
    let id = format!("acp-msg-{}", *seq);
    *seq += 1;
    id
}

fn non_empty_str_field(obj: &Value, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn subagent_display_title(info: &SubagentInfo) -> String {
    info.title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            info.description
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| info.session_id.clone())
}

fn is_subagent_or_descendant(
    subagents: &BTreeMap<String, AcpSubagentSlot>,
    candidate_sid: &str,
    ancestor_sid: &str,
) -> bool {
    let mut current = candidate_sid;
    let mut depth = 0usize;
    while depth <= subagents.len() {
        if current == ancestor_sid {
            return true;
        }
        let Some(slot) = subagents.get(current) else {
            return false;
        };
        if slot.info.parent_session_id.is_empty() || slot.info.parent_session_id == current {
            return false;
        }
        current = &slot.info.parent_session_id;
        depth += 1;
    }
    false
}

fn apply_subagent_update_patch(info: &mut SubagentInfo, update: &Value) {
    let Some(obj) = update.as_object() else {
        return;
    };
    if let Some(val) = obj.get("title") {
        info.title = match val {
            Value::Null => None,
            Value::String(s) => {
                let t = s.trim();
                (!t.is_empty()).then(|| t.to_owned())
            }
            _ => info.title.clone(),
        };
    }
    if let Some(val) = obj.get("description") {
        info.description = match val {
            Value::Null => None,
            Value::String(s) => {
                let t = s.trim();
                (!t.is_empty()).then(|| t.to_owned())
            }
            _ => info.description.clone(),
        };
    }
    if let Some(val) = obj.get("cwd") {
        info.cwd = match val {
            Value::Null => None,
            Value::String(s) => {
                let t = s.trim();
                (!t.is_empty()).then(|| PathBuf::from(t))
            }
            _ => info.cwd.clone(),
        };
    }
    if let Some(val) = obj.get("capabilities") {
        info.capabilities = match val {
            Value::Null => SubagentCapabilities::default(),
            Value::Object(caps) => SubagentCapabilities {
                can_cancel: capability_enabled(caps.get("cancel")),
                can_prompt: capability_enabled(caps.get("prompt")),
            },
            _ => info.capabilities.clone(),
        };
    }
    if let Some(val) = obj.get("state") {
        info.state = match val {
            Value::Null => SubagentState::Unknown,
            Value::Object(state_obj) => parse_subagent_state(state_obj),
            _ => info.state.clone(),
        };
    }
}

fn parse_subagent_state(state_obj: &serde_json::Map<String, Value>) -> SubagentState {
    match state_obj.get("state").and_then(Value::as_str) {
        Some("running") => SubagentState::Running,
        Some("requires_action") => SubagentState::RequiresAction,
        Some("idle") => {
            let stop_reason = state_obj
                .get("stopReason")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let error_message = state_obj
                .get("error")
                .and_then(|err| {
                    err.as_str().map(ToOwned::to_owned).or_else(|| {
                        err.get("message")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned)
                    })
                })
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            SubagentState::Idle {
                stop_reason,
                error_message,
            }
        }
        _ => SubagentState::Unknown,
    }
}

fn apply_subagent_config_options(info: &mut SubagentInfo, value: &Value) -> bool {
    let Some(options_array) = value.as_array() else {
        return false;
    };
    let mut changed = false;
    let mut found_thinking = false;
    for option in options_array {
        let Some(id) = option.get("id").and_then(Value::as_str) else {
            continue;
        };
        let category = option.get("category").and_then(Value::as_str);
        let current_value = option
            .get("currentValue")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let choices = option.get("options");

        if category == Some("model") || id == "model" {
            let parsed_models = parse_config_models(choices);
            let next_model = current_value.map(|val| {
                parsed_models
                    .into_iter()
                    .find(|m| m.id == val)
                    .unwrap_or_else(|| AgentModelInfo {
                        provider: String::new(),
                        id: val.clone(),
                        name: Some(val),
                        reasoning: None,
                        context_window: None,
                    })
            });
            if info.model != next_model {
                info.model = next_model;
                changed = true;
            }
        } else if category == Some("thought_level")
            || matches!(id, "thought_level" | "reasoning_effort" | "thinking_level")
        {
            found_thinking = true;
            if info.thinking_level != current_value {
                info.thinking_level = current_value;
                changed = true;
            }
        }
    }
    if !found_thinking && info.thinking_level.is_some() {
        info.thinking_level = None;
        changed = true;
    }
    changed
}

fn ensure_subagent_streaming_assistant(
    sub: &mut AcpSubagentSlot,
    seq: &mut u64,
    emitted: &mut Vec<AgentEvent>,
) {
    if !sub.is_streaming {
        sub.is_streaming = true;
        emitted.push(AgentEvent::RunStateChanged(AgentRunState::Streaming));
    }
    if sub.streaming_assistant.is_some() {
        return;
    }
    let id = alloc_msg_id(seq);
    let model = sub.info.model.as_ref().map(|m| m.id.clone());
    let provider = sub
        .info
        .model
        .as_ref()
        .map(|m| m.provider.clone())
        .filter(|p| !p.is_empty());
    sub.streaming_assistant = Some(StreamingAssistant {
        id: id.clone(),
        blocks: Vec::new(),
        usage: None,
    });
    emitted.push(AgentEvent::MessageStarted {
        item: TranscriptItem::Assistant {
            id,
            blocks: Vec::new(),
            model,
            provider,
            usage: None,
            stop_reason: None,
            error_message: None,
            streaming: true,
            timestamp_ms: None,
            duration_ms: None,
        },
    });
}

enum InlineSubagentSync {
    StreamingAssistantUpdated,
    CardStarted(TranscriptItem),
    UpdatedInTranscript,
}

fn update_existing_inline_subagent(
    transcript: &mut [TranscriptItem],
    info: &SubagentInfo,
    title: &str,
) -> bool {
    for item in transcript.iter_mut().rev() {
        match item {
            TranscriptItem::Assistant { blocks, .. } => {
                for block in blocks.iter_mut().rev() {
                    if let AssistantBlock::Subagent {
                        session_id,
                        title: block_title,
                        description,
                        state,
                        can_cancel,
                        ..
                    } = block
                        && session_id == &info.session_id
                    {
                        *block_title = title.to_owned();
                        *description = info.description.clone();
                        *state = info.state.clone();
                        *can_cancel = info.capabilities.can_cancel;
                        return true;
                    }
                }
            }
            TranscriptItem::SubagentCard {
                session_id,
                title: card_title,
                description,
                state,
                can_cancel,
                ..
            } if session_id == &info.session_id => {
                *card_title = title.to_owned();
                *description = info.description.clone();
                *state = info.state.clone();
                *can_cancel = info.capabilities.can_cancel;
                return true;
            }
            _ => {}
        }
    }
    false
}

fn upsert_parent_inline_subagent(
    pending_assistant: &mut Option<Vec<AssistantBlock>>,
    messages: &mut Vec<TranscriptItem>,
    seq: &mut u64,
    info: &SubagentInfo,
) {
    let title = subagent_display_title(info);
    if let Some(blocks) = pending_assistant.as_mut() {
        for block in blocks.iter_mut().rev() {
            if let AssistantBlock::Subagent {
                session_id,
                title: block_title,
                description,
                state,
                can_cancel,
                ..
            } = block
                && session_id == &info.session_id
            {
                *block_title = title;
                *description = info.description.clone();
                *state = info.state.clone();
                *can_cancel = info.capabilities.can_cancel;
                return;
            }
        }
        blocks.push(AssistantBlock::Subagent {
            session_id: info.session_id.clone(),
            title,
            description: info.description.clone(),
            state: info.state.clone(),
            can_cancel: info.capabilities.can_cancel,
            latest_activity: None,
        });
        return;
    }
    if update_existing_inline_subagent(messages, info, &title) {
        return;
    }
    messages.push(TranscriptItem::SubagentCard {
        id: alloc_msg_id(seq),
        session_id: info.session_id.clone(),
        title,
        description: info.description.clone(),
        state: info.state.clone(),
        can_cancel: info.capabilities.can_cancel,
        latest_activity: None,
        timestamp_ms: None,
    });
}

fn upsert_live_parent_inline_subagent(
    streaming_blocks: Option<&mut Vec<AssistantBlock>>,
    transcript: &mut Vec<TranscriptItem>,
    seq: &mut u64,
    info: &SubagentInfo,
) -> InlineSubagentSync {
    let title = subagent_display_title(info);
    if let Some(blocks) = streaming_blocks {
        for block in blocks.iter_mut().rev() {
            if let AssistantBlock::Subagent {
                session_id,
                title: block_title,
                description,
                state,
                can_cancel,
                ..
            } = block
                && session_id == &info.session_id
            {
                *block_title = title;
                *description = info.description.clone();
                *state = info.state.clone();
                *can_cancel = info.capabilities.can_cancel;
                return InlineSubagentSync::StreamingAssistantUpdated;
            }
        }
        if !info.state.is_active() && update_existing_inline_subagent(transcript, info, &title) {
            return InlineSubagentSync::UpdatedInTranscript;
        }
        blocks.push(AssistantBlock::Subagent {
            session_id: info.session_id.clone(),
            title,
            description: info.description.clone(),
            state: info.state.clone(),
            can_cancel: info.capabilities.can_cancel,
            latest_activity: None,
        });
        return InlineSubagentSync::StreamingAssistantUpdated;
    }
    if update_existing_inline_subagent(transcript, info, &title) {
        return InlineSubagentSync::UpdatedInTranscript;
    }
    let item = TranscriptItem::SubagentCard {
        id: alloc_msg_id(seq),
        session_id: info.session_id.clone(),
        title,
        description: info.description.clone(),
        state: info.state.clone(),
        can_cancel: info.capabilities.can_cancel,
        latest_activity: None,
        timestamp_ms: None,
    };
    transcript.push(item.clone());
    InlineSubagentSync::CardStarted(item)
}

fn flush_subagent_streaming_assistant(sub: &mut AcpSubagentSlot, emitted: &mut Vec<AgentEvent>) {
    let Some(mut assistant) = sub.streaming_assistant.take() else {
        return;
    };
    settle_unfinished_tool_calls(&mut assistant.blocks, false);
    let item = TranscriptItem::Assistant {
        id: assistant.id,
        blocks: assistant.blocks,
        model: sub.info.model.as_ref().map(|m| m.id.clone()),
        provider: sub
            .info
            .model
            .as_ref()
            .map(|m| m.provider.clone())
            .filter(|p| !p.is_empty()),
        usage: assistant.usage,
        stop_reason: None,
        error_message: None,
        streaming: false,
        timestamp_ms: None,
        duration_ms: None,
    };
    sub.transcript.push(item.clone());
    emitted.push(AgentEvent::MessageEnded { item });
}

fn is_incoming_from_parent_update(
    enclosing_sid: &str,
    enclosing_parent_sid: Option<&str>,
    update: &Value,
) -> bool {
    let sender_session_id = non_empty_str_field(update, "senderSessionId");
    let recipient_session_id = non_empty_str_field(update, "recipientSessionId");
    let incoming = compute_session_message_incoming(
        enclosing_sid,
        sender_session_id.as_deref(),
        recipient_session_id.as_deref(),
    );
    compute_session_message_from_parent(
        incoming,
        enclosing_parent_sid,
        sender_session_id.as_deref(),
    )
}

fn compute_session_message_from_parent(
    incoming: bool,
    enclosing_parent_sid: Option<&str>,
    sender_session_id: Option<&str>,
) -> bool {
    if !incoming {
        return false;
    }
    match enclosing_parent_sid {
        Some(parent_sid) => match sender_session_id {
            Some(sender) => !parent_sid.is_empty() && sender == parent_sid,
            None => true,
        },
        None => false,
    }
}

fn classify_session_message(
    enclosing_sid: &str,
    enclosing_parent_sid: Option<&str>,
    sender_session_id: Option<&str>,
    recipient_session_id: Option<&str>,
    peer_title_lookup: impl Fn(&str) -> Option<String>,
) -> (bool, bool, Option<String>) {
    let incoming =
        compute_session_message_incoming(enclosing_sid, sender_session_id, recipient_session_id);
    let from_parent =
        compute_session_message_from_parent(incoming, enclosing_parent_sid, sender_session_id);
    let peer_sid = if incoming {
        sender_session_id
    } else {
        recipient_session_id
    };
    let peer_title = peer_sid.and_then(peer_title_lookup);
    (incoming, from_parent, peer_title)
}

fn build_session_message_block(
    enclosing_sid: &str,
    enclosing_parent_sid: Option<&str>,
    update: &Value,
    peer_title_lookup: impl Fn(&str) -> Option<String>,
) -> Option<AssistantBlock> {
    let message_id = non_empty_str_field(update, "messageId")?;
    let text = update
        .get("content")
        .map(extract_acp_content_text)
        .unwrap_or_default();
    let sender_session_id = non_empty_str_field(update, "senderSessionId");
    let recipient_session_id = non_empty_str_field(update, "recipientSessionId");
    let (incoming, from_parent, peer_title) = classify_session_message(
        enclosing_sid,
        enclosing_parent_sid,
        sender_session_id.as_deref(),
        recipient_session_id.as_deref(),
        peer_title_lookup,
    );
    Some(AssistantBlock::SessionMessage {
        message_id,
        sender_session_id,
        recipient_session_id,
        incoming,
        from_parent,
        peer_title,
        text,
    })
}

fn update_existing_session_message_block(
    blocks: &mut [AssistantBlock],
    enclosing_sid: &str,
    enclosing_parent_sid: Option<&str>,
    update: &Value,
    is_chunk: bool,
    peer_title_lookup: impl Fn(&str) -> Option<String>,
) -> bool {
    let Some(target_mid) = non_empty_str_field(update, "messageId") else {
        return false;
    };
    let content_text = update
        .get("content")
        .map(extract_acp_content_text)
        .unwrap_or_default();
    for block in blocks.iter_mut().rev() {
        if let AssistantBlock::SessionMessage {
            message_id,
            sender_session_id,
            recipient_session_id,
            incoming,
            from_parent,
            peer_title,
            text,
        } = block
            && message_id == &target_mid
        {
            if let Some(obj) = update.as_object() {
                if let Some(val) = obj.get("senderSessionId") {
                    *sender_session_id = val
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);
                }
                if let Some(val) = obj.get("recipientSessionId") {
                    *recipient_session_id = val
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);
                }
                let (next_incoming, next_from_parent, next_peer_title) = classify_session_message(
                    enclosing_sid,
                    enclosing_parent_sid,
                    sender_session_id.as_deref(),
                    recipient_session_id.as_deref(),
                    peer_title_lookup,
                );
                *incoming = next_incoming;
                *from_parent = next_from_parent;
                if next_peer_title.is_some() {
                    *peer_title = next_peer_title;
                }
                if is_chunk {
                    text.push_str(&content_text);
                } else if let Some(val) = obj.get("content") {
                    if val.is_null() {
                        text.clear();
                    } else {
                        *text = content_text;
                    }
                }
            }
            return true;
        }
    }
    false
}

fn update_existing_session_message_in_messages(
    messages: &mut [TranscriptItem],
    enclosing_sid: &str,
    enclosing_parent_sid: Option<&str>,
    update: &Value,
    is_chunk: bool,
    peer_title_lookup: impl Fn(&str) -> Option<String>,
) -> Option<usize> {
    for (idx, item) in messages.iter_mut().enumerate().rev() {
        if let TranscriptItem::Assistant { blocks, .. } = item
            && update_existing_session_message_block(
                blocks,
                enclosing_sid,
                enclosing_parent_sid,
                update,
                is_chunk,
                &peer_title_lookup,
            )
        {
            return Some(idx);
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn apply_session_message_update(
    messages: &mut Vec<TranscriptItem>,
    index_map: &mut HashMap<String, usize>,
    seq: &mut u64,
    enclosing_sid: &str,
    enclosing_parent_sid: Option<&str>,
    update: &Value,
    is_chunk: bool,
    peer_title_lookup: impl Fn(&str) -> Option<String>,
) -> Option<(TranscriptItem, bool)> {
    let message_id = non_empty_str_field(update, "messageId")?;
    let content_text = update
        .get("content")
        .map(extract_acp_content_text)
        .unwrap_or_default();

    if let Some(&idx) = index_map.get(&message_id)
        && let Some(TranscriptItem::SessionMessage {
            sender_session_id,
            recipient_session_id,
            incoming,
            from_parent,
            peer_title,
            text,
            ..
        }) = messages.get_mut(idx)
    {
        if let Some(obj) = update.as_object() {
            if let Some(val) = obj.get("senderSessionId") {
                *sender_session_id = val
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
            }
            if let Some(val) = obj.get("recipientSessionId") {
                *recipient_session_id = val
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
            }
            let (next_incoming, next_from_parent, next_peer_title) = classify_session_message(
                enclosing_sid,
                enclosing_parent_sid,
                sender_session_id.as_deref(),
                recipient_session_id.as_deref(),
                peer_title_lookup,
            );
            *incoming = next_incoming;
            *from_parent = next_from_parent;
            if next_peer_title.is_some() {
                *peer_title = next_peer_title;
            }
            if is_chunk {
                text.push_str(&content_text);
            } else if let Some(val) = obj.get("content") {
                if val.is_null() {
                    text.clear();
                } else {
                    *text = content_text;
                }
            }
        }
        return messages.get(idx).cloned().map(|item| (item, false));
    }

    let sender_session_id = non_empty_str_field(update, "senderSessionId");
    let recipient_session_id = non_empty_str_field(update, "recipientSessionId");
    let (incoming, from_parent, peer_title) = classify_session_message(
        enclosing_sid,
        enclosing_parent_sid,
        sender_session_id.as_deref(),
        recipient_session_id.as_deref(),
        peer_title_lookup,
    );
    let item = TranscriptItem::SessionMessage {
        id: alloc_msg_id(seq),
        message_id: message_id.clone(),
        sender_session_id,
        recipient_session_id,
        incoming,
        from_parent,
        peer_title,
        text: content_text,
        timestamp_ms: None,
    };
    let idx = messages.len();
    messages.push(item.clone());
    index_map.insert(message_id, idx);
    Some((item, true))
}

fn compute_session_message_incoming(
    enclosing_sid: &str,
    sender_session_id: Option<&str>,
    recipient_session_id: Option<&str>,
) -> bool {
    if !enclosing_sid.is_empty() && recipient_session_id == Some(enclosing_sid) {
        return true;
    }
    if !enclosing_sid.is_empty()
        && let Some(sender) = sender_session_id
        && sender != enclosing_sid
    {
        return true;
    }
    false
}

fn parse_acp_notice_item(update: &Value, seq: &mut u64) -> Option<TranscriptItem> {
    let title = update
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("");
    let description = update
        .get("description")
        .or_else(|| update.get("message"))
        .or_else(|| update.get("content"))
        .map(extract_acp_content_text)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let msg = match (title.is_empty(), description) {
        (false, Some(desc)) => format!("{title}: {desc}"),
        (false, None) => title.to_owned(),
        (true, Some(desc)) => desc,
        (true, None) => String::new(),
    };
    (!msg.is_empty()).then(|| TranscriptItem::SystemNotice {
        id: alloc_msg_id(seq),
        message: msg,
    })
}

fn flush_subagent_replay_user(replay: &mut ReplaySubagentState, seq: &mut u64) {
    if replay.pending_user_text.is_empty() {
        return;
    }
    let text = std::mem::take(&mut replay.pending_user_text);
    replay.messages.push(TranscriptItem::User {
        id: alloc_msg_id(seq),
        text,
        timestamp_ms: None,
    });
}

fn flush_subagent_replay_assistant(
    replay: &mut ReplaySubagentState,
    seq: &mut u64,
    current_model: &Option<AgentModelInfo>,
) {
    let Some(mut blocks) = replay.pending_assistant.take() else {
        return;
    };
    if blocks.is_empty() {
        return;
    }
    settle_unfinished_tool_calls(&mut blocks, false);
    replay.messages.push(TranscriptItem::Assistant {
        id: alloc_msg_id(seq),
        blocks,
        model: current_model.as_ref().map(|m| m.id.clone()),
        provider: current_model
            .as_ref()
            .map(|m| m.provider.clone())
            .filter(|p| !p.is_empty()),
        usage: None,
        stop_reason: None,
        error_message: None,
        streaming: false,
        timestamp_ms: None,
        duration_ms: None,
    });
}

fn flush_replay_user(replay: &mut ReplayState, seq: &mut u64) {
    if replay.pending_user_text.is_empty() {
        return;
    }
    let text = std::mem::take(&mut replay.pending_user_text);
    let user_message_id = replay.pending_user_message_id.take();
    let timestamp_ms = replay.pending_user_timestamp_ms.take();
    let before_cursor_id = if replay.pending_before_cursor_msg_id.is_none()
        || replay.pending_before_cursor_msg_id == user_message_id
    {
        replay.pending_before_cursor_msg_id = None;
        replay.pending_before_cursor_id.take()
    } else {
        None
    };
    let before_cursor_rewindable = if before_cursor_id.is_some() {
        std::mem::take(&mut replay.pending_before_cursor_rewindable)
    } else {
        false
    };
    let transcript_index = replay.messages.len();
    let is_first = replay.user_turns.is_empty();
    let entry_id = format!("acp-turn-{}", replay.user_turns.len());
    replay.user_turns.push(AcpUserTurn {
        entry_id,
        transcript_index,
        text: text.clone(),
        is_first,
        prev_cursor_id: replay.latest_cursor_id.clone(),
        prev_message_id: replay.last_assistant_message_id.clone(),
        user_message_id,
        before_cursor_id,
        before_cursor_rewindable,
    });
    replay.messages.push(TranscriptItem::User {
        id: alloc_msg_id(seq),
        text,
        timestamp_ms,
    });
}

fn flush_replay_assistant(
    replay: &mut ReplayState,
    seq: &mut u64,
    current_model: &Option<AgentModelInfo>,
) {
    if let Some(mid) = replay.pending_assistant_message_id.take() {
        replay.last_assistant_message_id = Some(mid);
    }
    let timestamp_ms = replay.pending_assistant_timestamp_ms.take();
    let duration_ms = replay.pending_assistant_duration_ms.take();
    let Some(mut blocks) = replay.pending_assistant.take() else {
        return;
    };
    if blocks.is_empty() {
        return;
    }
    settle_unfinished_tool_calls(&mut blocks, false);
    replay.messages.push(TranscriptItem::Assistant {
        id: alloc_msg_id(seq),
        blocks,
        model: current_model.as_ref().map(|m| m.id.clone()),
        provider: current_model
            .as_ref()
            .map(|m| m.provider.clone())
            .filter(|p| !p.is_empty()),
        usage: None,
        stop_reason: None,
        error_message: None,
        streaming: false,
        timestamp_ms,
        duration_ms,
    });
}

fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn parse_acp_timestamp_value(val: &Value) -> Option<u64> {
    if let Some(ms) = val.as_u64() {
        return Some(ms);
    }
    val.as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.timestamp_millis().max(0) as u64)
}

fn extract_acp_timestamp_ms(val: &Value) -> Option<u64> {
    let meta = val.get("_meta");
    val.get("timestamp")
        .or_else(|| val.get("timestampMs"))
        .or_else(|| meta.and_then(|m| m.get("timestamp")))
        .or_else(|| meta.and_then(|m| m.get("timestampMs")))
        .and_then(parse_acp_timestamp_value)
}

fn extract_acp_duration_ms(val: &Value) -> Option<u64> {
    let meta = val.get("_meta");
    val.get("durationMs")
        .or_else(|| meta.and_then(|m| m.get("durationMs")))
        .and_then(Value::as_u64)
}

fn settle_unfinished_tool_calls(blocks: &mut [AssistantBlock], aborted: bool) {
    for block in blocks {
        if let AssistantBlock::ToolCall {
            status,
            output,
            is_error,
            ..
        } = block
            && matches!(
                status,
                ToolCallStatus::Running | ToolCallStatus::StreamingArgs
            )
        {
            if aborted {
                *status = ToolCallStatus::Error;
                *is_error = true;
                if output.is_none() {
                    *output = Some("Cancelled".into());
                }
            } else {
                *status = ToolCallStatus::Completed;
            }
        }
    }
}

fn merge_compaction_summary(buffered: Option<String>, summary: Option<String>) -> String {
    match (buffered, summary) {
        (Some(b), Some(s)) => {
            if b.is_empty() || s.starts_with(&b) {
                s
            } else if s.is_empty() || b.ends_with(&s) {
                b
            } else {
                format!("{b}{s}")
            }
        }
        (None, Some(s)) => s,
        (Some(b), None) => b,
        (None, None) => String::new(),
    }
}

fn append_text_block(blocks: &mut Vec<AssistantBlock>, delta: &str) {
    if delta.is_empty() {
        return;
    }
    if let Some(AssistantBlock::Text { text }) = blocks.last_mut() {
        text.push_str(delta);
    } else {
        blocks.push(AssistantBlock::Text {
            text: delta.to_owned(),
        });
    }
}

fn append_thinking_block(blocks: &mut Vec<AssistantBlock>, delta: &str) {
    if delta.is_empty() {
        return;
    }
    if let Some(AssistantBlock::Thinking { thinking, .. }) = blocks.last_mut() {
        thinking.push_str(delta);
    } else {
        blocks.push(AssistantBlock::Thinking {
            thinking: delta.to_owned(),
            redacted: false,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn upsert_tool_call_block(
    blocks: &mut Vec<AssistantBlock>,
    tool_call_id: &str,
    title: Option<String>,
    kind: Option<String>,
    status_str: Option<&str>,
    raw_input: Option<Value>,
    location_line: Option<u64>,
    extracted_paths: Vec<String>,
    output_text: Option<String>,
) -> (
    String,
    Value,
    Vec<String>,
    ToolCallStatus,
    Option<String>,
    Option<String>,
    bool,
) {
    let mapped_status = status_str.map(|status| match status {
        "completed" => ToolCallStatus::Completed,
        "failed" => ToolCallStatus::Error,
        _ => ToolCallStatus::Running,
    });

    if let Some(AssistantBlock::ToolCall {
        name,
        arguments,
        arguments_raw,
        status,
        partial_output,
        output,
        is_error,
        repo_paths,
        ..
    }) = blocks
        .iter_mut()
        .find(|b| matches!(b, AssistantBlock::ToolCall { id, .. } if id == tool_call_id))
    {
        if let Some(next_name) = title.or(kind) {
            *name = next_name;
        }
        if let Some(next_args) = raw_input.filter(|v| !v.is_null()) {
            *arguments_raw = serde_json::to_string(&next_args).unwrap_or_default();
            *arguments = next_args;
        }
        if let Some(line) = location_line {
            if arguments.is_null() {
                *arguments = json!({ "line": line });
                *arguments_raw = serde_json::to_string(arguments).unwrap_or_default();
            } else if let Some(map) = arguments.as_object_mut()
                && !map.contains_key("line")
            {
                map.insert("line".into(), json!(line));
                *arguments_raw = serde_json::to_string(arguments).unwrap_or_default();
            }
        }
        for path in extracted_paths {
            if !repo_paths.contains(&path) {
                repo_paths.push(path);
            }
        }
        if let Some(next_status) = mapped_status {
            *status = next_status;
            *is_error = next_status == ToolCallStatus::Error;
        }
        match *status {
            ToolCallStatus::Completed | ToolCallStatus::Error => {
                if let Some(text) = output_text {
                    *output = Some(text);
                } else if output.is_none() {
                    *output = partial_output.clone();
                }
            }
            ToolCallStatus::Running | ToolCallStatus::StreamingArgs => {
                if let Some(text) = output_text {
                    *partial_output = Some(text);
                }
            }
        }
        return (
            name.clone(),
            arguments.clone(),
            repo_paths.clone(),
            *status,
            partial_output.clone(),
            output.clone(),
            *is_error,
        );
    }

    let name = title.or(kind).unwrap_or_else(|| "tool".into());
    let mut arguments = raw_input.unwrap_or(Value::Null);
    if let Some(line) = location_line {
        if arguments.is_null() {
            arguments = json!({ "line": line });
        } else if let Some(map) = arguments.as_object_mut() {
            map.entry("line").or_insert_with(|| json!(line));
        }
    }
    let arguments_raw = if arguments.is_null() {
        String::new()
    } else {
        serde_json::to_string(&arguments).unwrap_or_default()
    };
    let status = mapped_status.unwrap_or(ToolCallStatus::Running);
    let is_error = status == ToolCallStatus::Error;
    let (partial_output, output) = match status {
        ToolCallStatus::Completed | ToolCallStatus::Error => (None, output_text),
        ToolCallStatus::Running | ToolCallStatus::StreamingArgs => (output_text, None),
    };
    blocks.push(AssistantBlock::ToolCall {
        id: tool_call_id.to_owned(),
        name: name.clone(),
        arguments: arguments.clone(),
        arguments_raw,
        status,
        partial_output: partial_output.clone(),
        output: output.clone(),
        is_error,
        duration_ms: None,
        repo_paths: extracted_paths.clone(),
    });
    (
        name,
        arguments,
        extracted_paths,
        status,
        partial_output,
        output,
        is_error,
    )
}

fn parse_config_models(choices: Option<&Value>) -> Vec<AgentModelInfo> {
    let Some(items) = choices.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        if let Some(nested) = item.get("options").and_then(Value::as_array) {
            let group_provider = item
                .get("group")
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            for sub in nested {
                if let Some(model) = parse_config_model_entry(sub, &group_provider) {
                    out.push(model);
                }
            }
        } else if let Some(model) = parse_config_model_entry(item, "") {
            out.push(model);
        }
    }
    out
}

fn parse_config_model_entry(item: &Value, default_provider: &str) -> Option<AgentModelInfo> {
    let id = item.get("value").and_then(Value::as_str)?.to_owned();
    let name = item
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| Some(id.clone()));
    let provider = item
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or(default_provider)
        .to_owned();
    Some(AgentModelInfo {
        provider,
        id,
        name,
        reasoning: None,
        context_window: None,
    })
}

fn is_custom_agy_dir_flag(arg: &str) -> bool {
    let trimmed = arg.trim();
    if !trimmed.starts_with('-') {
        return false;
    }
    let name = trimmed.trim_start_matches('-');
    ["app-data-dir", "app_data_dir", "gemini-dir", "gemini_dir"]
        .iter()
        .any(|flag| name == *flag || name.starts_with(&format!("{flag}=")))
}

pub(super) fn profile_eligible_for_agy_cli_delete(profile: &super::AgentProfile) -> bool {
    let command = profile.command.trim();
    let Some(file_name) = Path::new(command).file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    if !file_name.eq_ignore_ascii_case("agy") && !file_name.eq_ignore_ascii_case("agy.exe") {
        return false;
    }
    !profile.args.iter().any(|arg| is_custom_agy_dir_flag(arg))
}

fn is_antigravity_acp_server(init: &AcpInitializeResult, meta_sources: &[Option<&Value>]) -> bool {
    has_meta_capability(meta_sources, &["antigravity"])
        || init
            .agent_info
            .as_ref()
            .is_some_and(|info| info.name.to_ascii_lowercase().contains("antigravity"))
}

pub(super) fn is_agy_conversation_not_found(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    lower.contains("conversation") && lower.contains("not found")
}

fn run_agy_cli_delete(
    endpoint: &AgentEndpoint,
    base_launch: &AgentLaunch,
    repo_root: &Path,
    cwd: &str,
    session_id: &str,
) -> std::result::Result<(), String> {
    const DELETE_TIMEOUT: Duration = Duration::from_secs(15);

    let mut cmd = match endpoint {
        AgentEndpoint::Local => {
            let env = crate::process::shell_environment();
            let mut cmd = crate::process::background_with_env(
                &base_launch.profile.command,
                env.as_deref(),
                Some(&base_launch.profile.env),
            );
            cmd.args(["conversations", "clean", "-y", "--", session_id]);
            if let Some(dir) = dirs::home_dir()
                .filter(|p| p.is_dir())
                .or_else(|| base_launch.cwd.is_dir().then(|| base_launch.cwd.clone()))
            {
                cmd.current_dir(dir);
            }
            cmd
        }
        AgentEndpoint::Remote(ssh) => {
            let mut clean_launch = base_launch.clone();
            clean_launch.session_path = None;
            if !repo_root.as_os_str().is_empty() {
                clean_launch.repository = repo_root.to_path_buf();
            }
            if !cwd.is_empty() {
                clean_launch.cwd = PathBuf::from(cwd);
            }
            clean_launch.profile.args = vec![
                "conversations".into(),
                "clean".into(),
                "-y".into(),
                "--".into(),
                session_id.to_owned(),
            ];
            ssh.agent_command(&clean_launch)
                .map_err(|err| format!("Failed to prepare remote Antigravity cleanup: {err:#}"))?
        }
    };

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|err| format!("Failed to run Antigravity session cleanup: {err}"))?;
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();

    let (status, stdout_bytes, stderr_bytes) = thread::scope(|scope| {
        let out_handle = scope.spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut out) = stdout.take() {
                _ = out.read_to_end(&mut buf);
            }
            buf
        });
        let err_handle = scope.spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut err) = stderr.take() {
                _ = err.read_to_end(&mut buf);
            }
            buf
        });

        let deadline = Instant::now() + DELETE_TIMEOUT;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) => {
                    if Instant::now() >= deadline {
                        _ = child.kill();
                        _ = child.wait();
                        break Err("Timed out deleting Antigravity session".to_owned());
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                Err(err) => {
                    _ = child.kill();
                    _ = child.wait();
                    break Err(format!(
                        "Failed waiting for Antigravity session cleanup: {err}"
                    ));
                }
            }
        };
        let stdout_bytes = out_handle.join().unwrap_or_default();
        let stderr_bytes = err_handle.join().unwrap_or_default();
        (status, stdout_bytes, stderr_bytes)
    });

    let status = status?;
    if status.success() {
        return Ok(());
    }

    let stderr_text = String::from_utf8_lossy(&stderr_bytes).trim().to_owned();
    let stdout_text = String::from_utf8_lossy(&stdout_bytes).trim().to_owned();
    let combined = match (stderr_text.is_empty(), stdout_text.is_empty()) {
        (false, false) => format!("{stderr_text}\n{stdout_text}"),
        (false, true) => stderr_text,
        (true, false) => stdout_text,
        (true, true) => String::new(),
    };
    if is_agy_conversation_not_found(&combined) {
        return Ok(());
    }
    let detail = if combined.is_empty() {
        status.to_string()
    } else {
        combined
    };
    Err(format!("Failed to delete Antigravity session: {detail}"))
}

fn capability_enabled(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(_) => true,
    }
}

fn has_meta_capability(meta_sources: &[Option<&Value>], parts: &[&str]) -> bool {
    let dotted = parts.join(".");
    for meta in meta_sources.iter().flatten() {
        if capability_enabled(meta.get(&dotted)) {
            return true;
        }
        let mut cur = *meta;
        let mut matched = true;
        for part in parts {
            let Some(next) = cur.get(*part) else {
                matched = false;
                break;
            };
            cur = next;
        }
        if matched && capability_enabled(Some(cur)) {
            return true;
        }
    }
    false
}

fn has_meta_bool(meta_sources: &[Option<&Value>], parts: &[&str]) -> bool {
    let dotted = parts.join(".");
    for meta in meta_sources.iter().flatten() {
        if meta.get(&dotted).and_then(Value::as_bool) == Some(true) {
            return true;
        }
        let mut cur = *meta;
        let mut matched = true;
        for part in parts {
            let Some(next) = cur.get(*part) else {
                matched = false;
                break;
            };
            cur = next;
        }
        if matched && cur.as_bool() == Some(true) {
            return true;
        }
    }
    false
}

fn extract_permission_detail(raw_input: Option<&Value>) -> Option<String> {
    let raw = raw_input?;
    if raw.is_null() {
        return None;
    }
    let text = if let Some(map) = raw.as_object() {
        if map.is_empty() {
            return None;
        }
        let preferred = ["command", "cmd", "description", "path", "file_path"]
            .iter()
            .find_map(|key| {
                map.get(*key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
            });
        match preferred {
            Some(val) => val,
            None => serde_json::to_string(raw).ok()?,
        }
    } else if let Some(arr) = raw.as_array() {
        if arr.is_empty() {
            return None;
        }
        serde_json::to_string(raw).ok()?
    } else if let Some(s) = raw.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return None;
        }
        trimmed.to_owned()
    } else {
        raw.to_string()
    };

    const MAX_DETAIL_CHARS: usize = 512;
    let mut chars = text.chars();
    let snippet: String = chars.by_ref().take(MAX_DETAIL_CHARS).collect();
    if chars.next().is_some() {
        Some(format!("{snippet}..."))
    } else {
        Some(snippet)
    }
}

fn parse_config_modes(choices: Option<&Value>) -> Vec<AgentModeInfo> {
    parse_config_choices(choices)
        .into_iter()
        .map(|choice| AgentModeInfo {
            id: choice.value,
            name: choice.name,
            description: choice.description,
        })
        .collect()
}

fn parse_config_choices(choices: Option<&Value>) -> Vec<AgentConfigChoice> {
    let Some(items) = choices.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        if let Some(nested) = item.get("options").and_then(Value::as_array) {
            for sub in nested {
                if let Some(choice) = parse_config_choice_entry(sub) {
                    out.push(choice);
                }
            }
        } else if let Some(choice) = parse_config_choice_entry(item) {
            out.push(choice);
        }
    }
    out
}

fn parse_config_choice_entry(item: &Value) -> Option<AgentConfigChoice> {
    let value = item
        .get("value")
        .or_else(|| item.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let name = item
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&value)
        .to_owned();
    let description = item
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    Some(AgentConfigChoice {
        value,
        name,
        description,
    })
}

fn parse_available_commands(update: &Value) -> Vec<AgentCommandInfo> {
    let Some(items) = update.get("availableCommands").and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let raw_name = item.get("name").and_then(Value::as_str)?.trim();
            let name = raw_name.strip_prefix('/').unwrap_or(raw_name).trim();
            if name.is_empty() {
                return None;
            }
            let description = item
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            let input_hint = item
                .get("input")
                .and_then(|input| input.get("hint"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let is_skill = raw_name.starts_with("skill:")
                || name.starts_with("skill:")
                || item.get("type").and_then(Value::as_str) == Some("skill")
                || item.get("category").and_then(Value::as_str) == Some("skill")
                || item
                    .get("_meta")
                    .and_then(|meta| meta.get("skill"))
                    .and_then(Value::as_bool)
                    == Some(true);
            Some(AgentCommandInfo {
                name: name.to_owned(),
                description,
                input_hint,
                is_skill,
            })
        })
        .collect()
}

fn parse_update_steps_plan_entries(update: &Value) -> Option<Vec<AgentPlanEntry>> {
    let entries = agy_bridge::parse_update_steps_entries(update)?;
    Some(
        entries
            .into_iter()
            .filter_map(|entry| {
                let content = entry
                    .get("content")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())?
                    .to_owned();
                let status = agy_bridge::normalize_step_status(
                    entry
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("pending"),
                )
                .to_owned();
                Some(AgentPlanEntry {
                    content,
                    status,
                    priority: None,
                })
            })
            .collect(),
    )
}

fn parse_plan_entries(update: &Value) -> Vec<AgentPlanEntry> {
    let Some(items) = update.get("entries").and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|entry| {
            let content = entry
                .get("content")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?
                .to_owned();
            let status = agy_bridge::normalize_step_status(
                entry
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("pending"),
            )
            .to_owned();
            let priority = entry
                .get("priority")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            Some(AgentPlanEntry {
                content,
                status,
                priority,
            })
        })
        .collect()
}

fn extract_acp_content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Object(obj) => {
            let block_type = obj.get("type").and_then(Value::as_str);
            if matches!(block_type, None | Some("text"))
                && let Some(text) = obj.get("text").and_then(Value::as_str)
            {
                return text.to_owned();
            }
            if block_type == Some("content")
                && let Some(inner) = obj.get("content")
            {
                return extract_acp_content_text(inner);
            }
            if block_type == Some("resource")
                && let Some(text) = obj
                    .get("resource")
                    .and_then(|r| r.get("text"))
                    .and_then(Value::as_str)
            {
                return text.to_owned();
            }
            String::new()
        }
        Value::Array(items) => items
            .iter()
            .map(extract_acp_content_text)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

pub(crate) fn extract_acp_repo_paths(update: &Value, repo_root: &Path) -> Vec<String> {
    const INPUT_PATH_KEYS: &[&str] = &[
        "path",
        "Path",
        "file_path",
        "filePath",
        "target_file",
        "target",
        "file",
    ];
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    if let Some(locations) = update.get("locations").and_then(Value::as_array) {
        for loc in locations {
            if let Some(candidate) = loc.get("path").and_then(Value::as_str)
                && let Some(normalized) = normalize_repo_path(candidate, repo_root)
                && seen.insert(normalized.clone())
            {
                out.push(normalized);
            }
        }
    }

    if let Some(raw_input) = update.get("rawInput").and_then(Value::as_object) {
        for key in INPUT_PATH_KEYS {
            if let Some(candidate) = raw_input.get(*key).and_then(Value::as_str)
                && let Some(normalized) = normalize_repo_path(candidate, repo_root)
                && seen.insert(normalized.clone())
            {
                out.push(normalized);
            }
        }
        if let Some(paths) = raw_input.get("paths").and_then(Value::as_array) {
            for item in paths {
                if let Some(candidate) = item.as_str()
                    && let Some(normalized) = normalize_repo_path(candidate, repo_root)
                    && seen.insert(normalized.clone())
                {
                    out.push(normalized);
                }
            }
        }
    }

    out
}

fn format_acp_tool_output(content: Option<&Value>, raw_output: Option<&Value>) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(content) = content {
        match content {
            Value::Array(items) => {
                for item in items {
                    if let Some(formatted) = format_acp_tool_content_item(item) {
                        parts.push(formatted);
                    }
                }
            }
            Value::Object(_) => {
                if let Some(formatted) = format_acp_tool_content_item(content) {
                    parts.push(formatted);
                }
            }
            Value::String(text) if !text.is_empty() => parts.push(text.clone()),
            _ => {}
        }
    }

    if !parts.is_empty() {
        return Some(parts.join("\n"));
    }

    let raw = raw_output?;
    match raw {
        Value::Null => None,
        Value::String(text) => (!text.is_empty()).then(|| text.clone()),
        Value::Object(map) => {
            for key in ["output", "stdout", "text", "content", "message"] {
                if let Some(val) = map.get(key) {
                    if let Some(text) = val.as_str() {
                        if !text.is_empty() {
                            return Some(text.to_owned());
                        }
                    } else {
                        let extracted = extract_acp_content_text(val);
                        if !extracted.is_empty() {
                            return Some(extracted);
                        }
                    }
                }
            }
            serde_json::to_string_pretty(raw).ok()
        }
        Value::Array(_) => {
            let extracted = extract_acp_content_text(raw);
            if !extracted.is_empty() {
                Some(extracted)
            } else {
                serde_json::to_string_pretty(raw).ok()
            }
        }
        other => Some(other.to_string()),
    }
}

fn format_acp_tool_content_item(item: &Value) -> Option<String> {
    let item_type = item.get("type").and_then(Value::as_str);
    match item_type {
        Some("content") => {
            let inner = item.get("content")?;
            let text = extract_acp_content_text(inner);
            (!text.is_empty()).then_some(text)
        }
        Some("text") | None => {
            let text = extract_acp_content_text(item);
            (!text.is_empty()).then_some(text)
        }
        Some("diff") => {
            let path = item.get("path").and_then(Value::as_str).unwrap_or("");
            let old_text = item.get("oldText").and_then(Value::as_str).unwrap_or("");
            let new_text = item.get("newText").and_then(Value::as_str).unwrap_or("");
            let mut out = String::new();
            if !path.is_empty() {
                out.push_str(&format!("--- a/{path}\n+++ b/{path}\n"));
            }
            for line in old_text.lines() {
                out.push_str("- ");
                out.push_str(line);
                out.push('\n');
            }
            for line in new_text.lines() {
                out.push_str("+ ");
                out.push_str(line);
                out.push('\n');
            }
            let trimmed = out.trim_end().to_owned();
            (!trimmed.is_empty()).then_some(trimmed)
        }
        Some("terminal") => {
            let terminal_id = item
                .get("terminalId")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            Some(format!("[terminal: {terminal_id}]"))
        }
        Some("session") => {
            let session_id = item
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?;
            Some(format!("[subagent: {session_id}]"))
        }
        _ => None,
    }
}

pub(super) fn parse_acp_usage(value: &Value) -> Option<AgentUsage> {
    if !value.is_object() {
        return None;
    }
    let input = value
        .get("inputTokens")
        .or_else(|| value.get("input"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output = value
        .get("outputTokens")
        .or_else(|| value.get("output"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let thought_tokens = value
        .get("thoughtTokens")
        .or_else(|| value.get("thought"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_read = value
        .get("cachedReadTokens")
        .or_else(|| value.get("cacheRead"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_write = value
        .get("cachedWriteTokens")
        .or_else(|| value.get("cacheWrite"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total_tokens = value
        .get("totalTokens")
        .or_else(|| value.get("total"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let used = value.get("used").and_then(Value::as_u64);
    let size = value.get("size").and_then(Value::as_u64).filter(|s| *s > 0);
    let context_percent = match (used, size) {
        (Some(u), Some(s)) => Some((u as f64 / s as f64) * 100.0),
        _ => None,
    };
    let cost_total = value
        .get("cost")
        .and_then(|c| c.get("amount").or_else(|| c.get("total")))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);

    if input == 0
        && output == 0
        && thought_tokens == 0
        && cache_read == 0
        && cache_write == 0
        && total_tokens == 0
        && used.is_none()
        && size.is_none()
        && cost_total == 0.0
    {
        return None;
    }

    Some(AgentUsage {
        input,
        output,
        thought_tokens,
        cache_read,
        cache_write,
        total_tokens,
        cost_total,
        context_tokens: used,
        context_window: size,
        context_percent,
    })
}

fn parse_session_timestamp_ms(value: Option<&Value>) -> Option<u64> {
    let value = value?;
    if let Some(ms) = value.as_u64() {
        return (ms > 0).then_some(ms);
    }
    value
        .as_str()
        .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
        .map(|dt| dt.timestamp_millis().max(0) as u64)
        .filter(|ms| *ms > 0)
}

fn parse_session_list(result: &Value) -> Vec<AgentSessionSummary> {
    let Some(sessions) = result.get("sessions").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut summaries = Vec::new();
    for entry in sessions {
        let Some(session_id) = entry
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let cwd = entry
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_default();
        let title = entry
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Untitled session")
            .to_owned();
        let updated_at_ms = parse_session_timestamp_ms(entry.get("updatedAt"))
            .or_else(|| parse_session_timestamp_ms(entry.get("createdAt")))
            .unwrap_or(0);
        summaries.push(AgentSessionSummary {
            id: session_id.to_owned(),
            path: PathBuf::from(session_id),
            cwd,
            title,
            updated_at_ms,
            message_count: 0,
            worktree_name: None,
            is_main_worktree: true,
        });
    }
    if summaries.iter().any(|s| s.updated_at_ms > 0) {
        summaries.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms));
    }
    summaries
}

fn rpc_error_detail(err: &JsonRpcError) -> Option<&str> {
    let data = err.data.as_ref()?;
    match data {
        Value::String(s) => Some(s.trim()).filter(|s| !s.is_empty()),
        Value::Object(map) => ["details", "detail", "message", "error"]
            .iter()
            .find_map(|key| map.get(*key).and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        _ => None,
    }
}

fn error_text_matches(err: &JsonRpcError, mut predicate: impl FnMut(&str) -> bool) -> bool {
    if predicate(&err.message.to_ascii_lowercase()) {
        return true;
    }
    rpc_error_detail(err).is_some_and(|detail| predicate(&detail.to_ascii_lowercase()))
}

fn is_session_not_found_error(err: &JsonRpcError) -> bool {
    err.code == -32002
        || error_text_matches(err, |lower| {
            lower.contains("not found")
                || lower.contains("does not exist")
                || lower.contains("no rollout found")
        })
}

fn is_occupied_session_error(err: &JsonRpcError) -> bool {
    if err
        .data
        .as_ref()
        .and_then(|d| d.get("reason"))
        .and_then(Value::as_str)
        == Some("thread_active_writer")
    {
        return true;
    }
    error_text_matches(err, |lower| {
        lower.contains("already has an active writer")
            || lower.contains("in use by another codex client")
    })
}

fn format_rpc_error(prefix: &str, err: &JsonRpcError) -> String {
    match rpc_error_detail(err) {
        Some(detail) if !detail.eq_ignore_ascii_case(err.message.trim()) => {
            format!("{prefix}: {}: {detail} (code {})", err.message, err.code)
        }
        _ => format!("{prefix}: {} (code {})", err.message, err.code),
    }
}

fn format_session_start_error(method: &str, err: &JsonRpcError) -> String {
    let is_auth = err.code == -32000
        || error_text_matches(err, |lower| {
            lower.contains("auth")
                || lower.contains("login")
                || lower.contains("unauthorized")
                || lower.contains("credential")
        });
    if is_auth {
        let detail_suffix = match rpc_error_detail(err) {
            Some(detail) if !detail.eq_ignore_ascii_case(err.message.trim()) => {
                format!(": {detail}")
            }
            _ => String::new(),
        };
        format!(
            "ACP {method} requires authentication. Sign in with your CLI (`agy`, `agy acp --login`, or `codex login`) and retry. ({}{detail_suffix})",
            err.message
        )
    } else {
        format_rpc_error(&format!("ACP {method} failed"), err)
    }
}

struct OrderedProperties(Vec<(String, Value)>);

impl<'de> serde::Deserialize<'de> for OrderedProperties {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct OrderedPropertiesVisitor;

        impl<'de> serde::de::Visitor<'de> for OrderedPropertiesVisitor {
            type Value = OrderedProperties;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON object of schema properties")
            }

            fn visit_map<M>(self, mut map: M) -> std::result::Result<Self::Value, M::Error>
            where
                M: serde::de::MapAccess<'de>,
            {
                let mut entries = Vec::with_capacity(map.size_hint().unwrap_or(0));
                while let Some((key, value)) = map.next_entry::<String, Value>()? {
                    entries.push((key, value));
                }
                Ok(OrderedProperties(entries))
            }
        }

        deserializer.deserialize_map(OrderedPropertiesVisitor)
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ElicitationRequestedSchema {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    required: Vec<String>,
    #[serde(default)]
    properties: Option<OrderedProperties>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ElicitationCreateParams {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    requested_schema: Option<ElicitationRequestedSchema>,
}

#[derive(Deserialize)]
struct ElicitationCreateEnvelope {
    #[serde(default)]
    params: Option<ElicitationCreateParams>,
}

fn trimmed_non_empty(s: &str) -> Option<String> {
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn parse_schema_options(schema: &Value) -> Vec<FormOption> {
    if let Some(items) = schema
        .get("oneOf")
        .or_else(|| schema.get("anyOf"))
        .and_then(Value::as_array)
    {
        return items
            .iter()
            .filter_map(|item| {
                let value = item.get("const").and_then(Value::as_str)?;
                let label = item
                    .get("title")
                    .and_then(Value::as_str)
                    .and_then(trimmed_non_empty)
                    .unwrap_or_else(|| value.to_owned());
                let description = item
                    .get("description")
                    .and_then(Value::as_str)
                    .and_then(trimmed_non_empty);
                Some(FormOption {
                    value: value.to_owned(),
                    label,
                    description,
                })
            })
            .collect();
    }

    if let Some(enum_values) = schema.get("enum").and_then(Value::as_array) {
        let enum_names = schema.get("enumNames").and_then(Value::as_array);
        return enum_values
            .iter()
            .enumerate()
            .filter_map(|(idx, val)| {
                let value = val.as_str()?;
                let label = enum_names
                    .and_then(|names| names.get(idx))
                    .and_then(Value::as_str)
                    .and_then(trimmed_non_empty)
                    .unwrap_or_else(|| value.to_owned());
                Some(FormOption {
                    value: value.to_owned(),
                    label,
                    description: None,
                })
            })
            .collect();
    }

    Vec::new()
}

fn parse_form_field(name: String, prop_schema: &Value, required: bool) -> FormField {
    let title = prop_schema
        .get("title")
        .and_then(Value::as_str)
        .and_then(trimmed_non_empty)
        .unwrap_or_else(|| name.clone());
    let description = prop_schema
        .get("description")
        .and_then(Value::as_str)
        .and_then(trimmed_non_empty);
    let secret = prop_schema
        .get("_meta")
        .and_then(|meta| meta.get("codex"))
        .and_then(|codex| codex.get("isSecret"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let ty = prop_schema
        .get("type")
        .and_then(Value::as_str)
        .map(str::trim);

    let make_text_kind = || FormFieldKind::Text {
        default: prop_schema
            .get("default")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        min_length: prop_schema
            .get("minLength")
            .and_then(Value::as_u64)
            .map(|n| n as usize),
        max_length: prop_schema
            .get("maxLength")
            .and_then(Value::as_u64)
            .map(|n| n as usize),
        format: prop_schema
            .get("format")
            .and_then(Value::as_str)
            .and_then(trimmed_non_empty),
        secret,
    };

    let kind = if ty == Some("array")
        && let Some(items) = prop_schema.get("items")
    {
        let options = parse_schema_options(items);
        let default = prop_schema
            .get("default")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let min_items = prop_schema
            .get("minItems")
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        let max_items = prop_schema
            .get("maxItems")
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        FormFieldKind::MultiSelect {
            options,
            default,
            min_items,
            max_items,
        }
    } else if matches!(ty, None | Some("string")) {
        let options = parse_schema_options(prop_schema);
        if !options.is_empty() {
            let default = prop_schema
                .get("default")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            FormFieldKind::SingleSelect { options, default }
        } else {
            make_text_kind()
        }
    } else if ty == Some("boolean") {
        FormFieldKind::Boolean {
            default: prop_schema.get("default").and_then(Value::as_bool),
        }
    } else if matches!(ty, Some("integer") | Some("number")) {
        FormFieldKind::Number {
            integer: ty == Some("integer"),
            default: prop_schema.get("default").and_then(Value::as_f64),
            minimum: prop_schema.get("minimum").and_then(Value::as_f64),
            maximum: prop_schema.get("maximum").and_then(Value::as_f64),
        }
    } else {
        make_text_kind()
    };

    FormField {
        name,
        title,
        description,
        required,
        kind,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rpc_err(code: i64, message: &str, data: Option<Value>) -> JsonRpcError {
        JsonRpcError {
            code,
            message: message.to_owned(),
            data,
        }
    }

    #[test]
    fn session_not_found_matches_codex_missing_rollout_and_standard_errors() {
        let codex_err = rpc_err(
            -32603,
            "Internal error",
            Some(json!({
                "details": "no rollout found for thread id 01a286e5-8b3a-78a3-b949-975f5aeac136"
            })),
        );
        assert!(is_session_not_found_error(&codex_err));

        assert!(is_session_not_found_error(&rpc_err(
            -32002,
            "Resource error",
            None,
        )));
        assert!(is_session_not_found_error(&rpc_err(
            -32603,
            "Session not found",
            None,
        )));
        assert!(is_session_not_found_error(&rpc_err(
            -32603,
            "Internal error",
            Some(json!({ "details": "thread does not exist" })),
        )));
        assert!(!is_session_not_found_error(&rpc_err(
            -32603,
            "Internal error",
            Some(json!({ "details": "database lock timeout" })),
        )));
    }

    #[test]
    fn format_rpc_error_includes_distinct_data_details_without_duplication() {
        let with_details = rpc_err(
            -32603,
            "Internal error",
            Some(json!({
                "details": "no rollout found for thread id 01a286e5-8b3a-78a3-b949-975f5aeac136"
            })),
        );
        assert_eq!(
            format_rpc_error("ACP session/load failed", &with_details),
            "ACP session/load failed: Internal error: no rollout found for thread id 01a286e5-8b3a-78a3-b949-975f5aeac136 (code -32603)"
        );

        let with_string_data = rpc_err(
            -32603,
            "Internal error",
            Some(json!("backend process crashed")),
        );
        assert_eq!(
            format_rpc_error("ACP prompt failed", &with_string_data),
            "ACP prompt failed: Internal error: backend process crashed (code -32603)"
        );

        let duplicate_detail = rpc_err(
            -32603,
            "Internal error",
            Some(json!({ "details": "internal error" })),
        );
        assert_eq!(
            format_rpc_error("ACP prompt failed", &duplicate_detail),
            "ACP prompt failed: Internal error (code -32603)"
        );

        let without_detail_field = rpc_err(
            -32002,
            "Session already has an active writer",
            Some(json!({ "reason": "thread_active_writer" })),
        );
        assert_eq!(
            format_rpc_error("ACP session/load failed", &without_detail_field),
            "ACP session/load failed: Session already has an active writer (code -32002)"
        );
        assert_eq!(
            format_rpc_error(
                "ACP prompt failed",
                &rpc_err(-32603, "Internal error", None)
            ),
            "ACP prompt failed: Internal error (code -32603)"
        );
    }

    #[test]
    fn format_session_start_error_detects_auth_in_details_and_formats_detail() {
        let auth_in_details = rpc_err(
            -32603,
            "Internal error",
            Some(json!({ "details": "codex login required" })),
        );
        assert_eq!(
            format_session_start_error("session/new", &auth_in_details),
            "ACP session/new requires authentication. Sign in with your CLI (`agy`, `agy acp --login`, or `codex login`) and retry. (Internal error: codex login required)"
        );
    }

    #[test]
    fn extract_permission_detail_truncates_at_512_chars() {
        let exact = "a".repeat(512);
        let exact_input = json!({ "command": exact });
        assert_eq!(extract_permission_detail(Some(&exact_input)), Some(exact));

        let long = "b".repeat(600);
        let long_input = json!({ "command": long });
        let expected = format!("{}...", "b".repeat(512));
        assert_eq!(extract_permission_detail(Some(&long_input)), Some(expected));
    }
}

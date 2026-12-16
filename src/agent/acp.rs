use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::mpsc::{self, Sender},
    thread,
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    AgentEndpoint, AgentLaunch, AgentSessionSummary,
    pi::{normalize_repo_path, resolve_repo_root},
    protocol::{
        AgentCapabilities, AgentCommand, AgentCommandInfo, AgentConfigChoice, AgentConfigOption,
        AgentDriver, AgentEvent, AgentImage, AgentModeInfo, AgentModelInfo, AgentPlanEntry,
        AgentRunState, AgentSessionSnapshot, AgentUsage, AssistantBlock, ForkMessage,
        InteractionRequest, InteractionResponse, NotifyLevel, PermissionOption,
        PermissionOptionKind, ToolCallStatus, TranscriptItem,
    },
    transport::{Transport, TransportEvent},
};

const ACP_PROTOCOL_VERSION: u32 = 1;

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

/// ACP `initialize` handshake result.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AcpInitializeResult {
    pub protocol_version: u32,
    #[serde(default)]
    pub agent_capabilities: AcpCapabilities,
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

enum SessionInput {
    Command(AgentCommand),
    Transport(TransportEvent),
    Stop,
}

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
    },
    ReadSession {
        requested_id: String,
    },
    DeleteSession {
        session_id: String,
    },
    CloseSession,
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
    pending_assistant: Option<Vec<AssistantBlock>>,
    pending_assistant_message_id: Option<String>,
    latest_cursor_id: Option<String>,
    last_assistant_message_id: Option<String>,
    user_turns: Vec<AcpUserTurn>,
    title: Option<String>,
    last_usage: Option<AgentUsage>,
    pending_before_cursor_id: Option<String>,
    pending_before_cursor_msg_id: Option<String>,
    pending_before_cursor_rewindable: bool,
    available_commands: Option<Vec<AgentCommandInfo>>,
}

struct PendingPermission {
    rpc_id: Value,
    options: Vec<PermissionOption>,
}

/// Agent Client Protocol (ACP) JSON-RPC 2.0 driver implementing `AgentDriver`.
pub(crate) struct AcpDriver {
    inputs: Sender<SessionInput>,
    events: async_channel::Receiver<AgentEvent>,
}

impl AcpDriver {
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
        let mut command = match &endpoint {
            AgentEndpoint::Local => {
                let env = crate::process::shell_environment();
                let mut cmd = crate::process::background_with_env(
                    &launch.profile.command,
                    env.as_deref(),
                    Some(&launch.profile.env),
                );
                cmd.args(super::launch_args(&launch));
                cmd.current_dir(&launch.cwd);
                cmd
            }
            AgentEndpoint::Remote(ssh) => ssh.agent_command(&launch)?,
        };

        let repo_root = resolve_repo_root(&endpoint, &launch);
        let cwd = resolve_launch_cwd(&endpoint, &launch);
        let initial_session_id = launch
            .session_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .filter(|s| !s.trim().is_empty());

        let (input_tx, input_rx) = mpsc::channel::<SessionInput>();
        let (transport_tx, transport_rx) = mpsc::channel::<TransportEvent>();

        let transport = Transport::start(&mut command, transport_tx)
            .with_context(|| format!("Could not start ACP profile '{}'", launch.profile.id))?;

        let forward_tx = input_tx.clone();
        thread::Builder::new()
            .name("acp-transport-bridge".into())
            .spawn(move || {
                while let Ok(event) = transport_rx.recv() {
                    if forward_tx.send(SessionInput::Transport(event)).is_err() {
                        break;
                    }
                }
            })?;

        let (event_tx, event_rx) = async_channel::unbounded();
        let session_tx = input_tx.clone();
        thread::Builder::new()
            .name("acp-session".into())
            .spawn(move || {
                let mut session =
                    AcpSession::new(transport, event_tx, repo_root, cwd, initial_session_id);
                session.run(input_rx);
            })?;

        Ok(Self {
            inputs: session_tx,
            events: event_rx,
        })
    }
}

impl Drop for AcpDriver {
    fn drop(&mut self) {
        _ = self.inputs.send(SessionInput::Stop);
    }
}

impl AgentDriver for AcpDriver {
    fn capabilities(&self) -> AgentCapabilities {
        Self::capabilities_spec()
    }

    fn send(&self, command: AgentCommand) -> Result<()> {
        self.inputs
            .send(SessionInput::Command(command))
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

struct AcpSession {
    transport: Transport,
    events: async_channel::Sender<AgentEvent>,
    repo_root: PathBuf,
    cwd: String,
    initial_session_id: Option<String>,
    pending: HashMap<u64, PendingRpc>,
    next_request_id: u64,
    next_message_seq: u64,
    next_interaction_seq: u64,
    load_session: bool,
    supports_list_sessions: bool,
    supports_session_fork: bool,
    supports_jetbrains_fork: bool,
    supports_set_title: bool,
    supports_rewind: bool,
    supports_image_prompt: bool,
    supports_compaction: bool,
    supports_session_delete: bool,
    supports_session_close: bool,
    supports_session_read: bool,
    initialized: bool,
    is_ready: bool,
    is_streaming: bool,
    is_compacting: bool,
    pending_list_sessions: bool,
    list_sessions_in_flight: bool,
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
    transcript: Vec<TranscriptItem>,
    streaming_assistant: Option<StreamingAssistant>,
    last_usage: Option<AgentUsage>,
    replay_buffer: Option<ReplayState>,
    pending_permissions: HashMap<String, PendingPermission>,
    latest_cursor_id: Option<String>,
    last_assistant_message_id: Option<String>,
    user_turns: Vec<AcpUserTurn>,
    active_prompt_turn_idx: Option<usize>,
    available_commands: Vec<AgentCommandInfo>,
    active_compaction_summaries: HashMap<String, String>,
    read_only_session_id: Option<String>,
}

impl AcpSession {
    fn new(
        transport: Transport,
        events: async_channel::Sender<AgentEvent>,
        repo_root: PathBuf,
        cwd: String,
        initial_session_id: Option<String>,
    ) -> Self {
        Self {
            transport,
            events,
            repo_root,
            cwd,
            initial_session_id,
            pending: HashMap::new(),
            next_request_id: 1,
            next_message_seq: 1,
            next_interaction_seq: 1,
            load_session: false,
            supports_list_sessions: false,
            supports_session_fork: false,
            supports_jetbrains_fork: false,
            supports_set_title: false,
            supports_rewind: false,
            supports_image_prompt: false,
            supports_compaction: false,
            supports_session_delete: false,
            supports_session_close: false,
            supports_session_read: false,
            initialized: false,
            is_ready: false,
            is_streaming: false,
            is_compacting: false,
            pending_list_sessions: false,
            list_sessions_in_flight: false,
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
            transcript: Vec::new(),
            streaming_assistant: None,
            last_usage: None,
            replay_buffer: None,
            pending_permissions: HashMap::new(),
            latest_cursor_id: None,
            last_assistant_message_id: None,
            user_turns: Vec::new(),
            active_prompt_turn_idx: None,
            available_commands: Vec::new(),
            active_compaction_summaries: HashMap::new(),
            read_only_session_id: None,
        }
    }

    fn run(&mut self, inputs: mpsc::Receiver<SessionInput>) {
        self.send_initialize();

        while let Ok(input) = inputs.recv() {
            match input {
                SessionInput::Command(command) => {
                    if matches!(command, AgentCommand::Shutdown) {
                        self.cancel_all_pending_permissions();
                        self.transport.close_stdin();
                        break;
                    }
                    self.handle_command(command);
                }
                SessionInput::Transport(TransportEvent::Line(line)) => {
                    self.handle_line(&line);
                }
                SessionInput::Transport(TransportEvent::Disconnected(error)) => {
                    self.pending_permissions.clear();
                    let stderr_tail = self.transport.stderr_tail();
                    if let Some(error) = error {
                        let detail = if stderr_tail.is_empty() {
                            error
                        } else {
                            format!("{error}\n{stderr_tail}")
                        };
                        self.emit(AgentEvent::RunStateChanged(AgentRunState::Failed(
                            detail.clone(),
                        )));
                        self.emit(AgentEvent::Error(detail));
                    } else {
                        self.emit(AgentEvent::RunStateChanged(AgentRunState::Closed));
                    }
                    self.emit(AgentEvent::Exited { stderr_tail });
                    return;
                }
                SessionInput::Stop => {
                    self.cancel_all_pending_permissions();
                    self.transport.close_stdin();
                    return;
                }
            }
        }
    }

    fn emit(&self, event: AgentEvent) {
        _ = self.events.send_blocking(event);
    }

    fn next_req_id(&mut self) -> u64 {
        let id = self.next_request_id;
        self.next_request_id += 1;
        id
    }

    fn next_msg_id(&mut self) -> String {
        alloc_msg_id(&mut self.next_message_seq)
    }

    fn send_rpc_request(&mut self, kind: PendingRpc, method: &str, params: Value) {
        let id = self.next_req_id();
        let request = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: json!(id),
            method: method.into(),
            params: Some(params),
        };
        self.pending.insert(id, kind);
        match serde_json::to_string(&request) {
            Ok(encoded) => {
                if let Err(error) = self.transport.send(encoded) {
                    self.pending.remove(&id);
                    self.emit(AgentEvent::Error(format!("{error:#}")));
                }
            }
            Err(error) => {
                self.pending.remove(&id);
                self.emit(AgentEvent::Error(format!(
                    "Failed to encode ACP request '{method}': {error}"
                )));
            }
        }
    }

    fn send_rpc_notification(&self, method: &str, params: Value) {
        let notification = JsonRpcNotification {
            jsonrpc: "2.0".into(),
            method: method.into(),
            params: Some(params),
        };
        self.send_raw_json(json!(notification));
    }

    fn send_raw_json(&self, payload: Value) {
        match serde_json::to_string(&payload) {
            Ok(encoded) => {
                if let Err(error) = self.transport.send(encoded) {
                    self.emit(AgentEvent::Error(format!("{error:#}")));
                }
            }
            Err(error) => {
                self.emit(AgentEvent::Error(format!(
                    "Failed to encode ACP payload: {error}"
                )));
            }
        }
    }

    fn send_initialize(&mut self) {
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
            },
            client_info: Some(AcpClientInfo {
                name: "stroll".into(),
                title: "Stroll".into(),
                version: env!("CARGO_PKG_VERSION").into(),
            }),
        };
        match serde_json::to_value(params) {
            Ok(value) => self.send_rpc_request(PendingRpc::Initialize, "initialize", value),
            Err(error) => {
                let msg = format!("Failed to serialize ACP initialize params: {error}");
                self.emit(AgentEvent::RunStateChanged(AgentRunState::Failed(
                    msg.clone(),
                )));
                self.emit(AgentEvent::Error(msg));
            }
        }
    }

    fn send_new_session(&mut self) {
        self.replay_buffer = None;
        self.send_rpc_request(
            PendingRpc::NewSession,
            "session/new",
            json!({
                "cwd": self.cwd,
                "mcpServers": [],
            }),
        );
    }

    fn send_load_session(
        &mut self,
        session_id: String,
        initial_restore: bool,
        previous_session_id: Option<String>,
    ) {
        self.replay_buffer = Some(ReplayState {
            requested_session_id: session_id.clone(),
            ..Default::default()
        });
        self.send_rpc_request(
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
        );
    }

    fn current_capabilities(&self) -> AgentCapabilities {
        let mut caps = AcpDriver::capabilities_spec();
        caps.supports_fork = true;
        caps.supports_compaction = self.supports_compaction;
        caps.supports_session_fork = self.supports_session_fork;
        caps.supports_session_rename = self.supports_set_title;
        caps.supports_modes = !self.modes.is_empty() || self.mode_config_id.is_some();
        caps.supports_session_delete = self.supports_session_delete;
        caps.supports_session_close = self.supports_session_close;
        caps.supports_session_read = self.supports_session_read;
        caps.supports_in_place_rewind = self.supports_rewind;
        caps
    }

    fn is_turn_fork_eligible(&self, turn: &AcpUserTurn) -> bool {
        if turn.is_first {
            return true;
        }
        (self.supports_rewind
            && (turn.user_message_id.is_some() || turn.before_cursor_id.is_some()))
            || (self.supports_session_fork
                && (turn.before_cursor_id.is_some() || turn.prev_cursor_id.is_some()))
            || ((self.supports_session_fork || self.supports_jetbrains_fork)
                && turn.prev_message_id.is_some())
    }

    fn eligible_fork_messages(&self) -> Vec<ForkMessage> {
        self.user_turns
            .iter()
            .filter(|turn| self.is_turn_fork_eligible(turn))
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

    fn send_prompt_request(&mut self, text: String, images: Vec<AgentImage>, is_compaction: bool) {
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

        let mut prompt = vec![json!({
            "type": "text",
            "text": text,
        })];
        if self.supports_image_prompt {
            for img in images {
                prompt.push(json!({
                    "type": "image",
                    "data": img.data,
                    "mimeType": img.mime_type,
                }));
            }
        }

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
            entry_id,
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

        let user_item = TranscriptItem::User {
            id: self.next_msg_id(),
            text: text.clone(),
            timestamp_ms: None,
        };
        self.transcript.push(user_item.clone());
        self.emit(AgentEvent::MessageStarted { item: user_item });
        self.is_streaming = true;
        if !is_compaction {
            self.emit(AgentEvent::RunStateChanged(AgentRunState::Streaming));
        }

        self.send_rpc_request(
            PendingRpc::Prompt {
                session_id: session_id.clone(),
                prompt_text: text,
                is_compaction,
            },
            "session/prompt",
            json!({
                "sessionId": session_id,
                "prompt": prompt,
            }),
        );
    }

    fn handle_command(&mut self, command: AgentCommand) {
        match command {
            AgentCommand::Prompt { text, images, .. } => {
                self.send_prompt_request(text, images, false);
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
                self.send_prompt_request(text, Vec::new(), true);
            }
            AgentCommand::Abort => {
                self.cancel_all_pending_permissions();
                if let Some(session_id) = &self.session_id {
                    self.send_rpc_notification(
                        "session/cancel",
                        json!({ "sessionId": session_id }),
                    );
                }
            }
            AgentCommand::NewSession => {
                self.cancel_all_pending_permissions();
                self.reset_conversation_state();
                self.emit(AgentEvent::PlanUpdated(Vec::new()));
                self.send_new_session();
            }
            AgentCommand::SwitchSession { path } => {
                self.cancel_all_pending_permissions();
                if !self.load_session {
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
                self.send_load_session(session_id, false, previous_session_id);
            }
            AgentCommand::SetModel { provider, model_id } => {
                let Some(session_id) = self.session_id.clone() else {
                    return;
                };
                if let Some(config_id) = self.model_config_id.clone() {
                    self.send_rpc_request(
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
                    );
                } else {
                    self.send_rpc_request(
                        PendingRpc::SetModel {
                            model_id: model_id.clone(),
                            provider,
                        },
                        "session/set_model",
                        json!({
                            "sessionId": session_id,
                            "modelId": model_id,
                        }),
                    );
                }
            }
            AgentCommand::SetThinkingLevel { level } => {
                let Some(session_id) = self.session_id.clone() else {
                    return;
                };
                if let Some(config_id) = self.thinking_config_id.clone() {
                    self.send_rpc_request(
                        PendingRpc::SetThinkingLevel {
                            level: level.clone(),
                        },
                        "session/set_config_option",
                        json!({
                            "sessionId": session_id,
                            "configId": config_id,
                            "value": level,
                        }),
                    );
                }
            }
            AgentCommand::SetMode { mode_id } => {
                let Some(session_id) = self.session_id.clone() else {
                    return;
                };
                if let Some(config_id) = self.mode_config_id.clone() {
                    self.send_rpc_request(
                        PendingRpc::SetMode {
                            mode_id: mode_id.clone(),
                        },
                        "session/set_config_option",
                        json!({
                            "sessionId": session_id,
                            "configId": config_id,
                            "value": mode_id,
                        }),
                    );
                } else {
                    self.send_rpc_request(
                        PendingRpc::SetMode {
                            mode_id: mode_id.clone(),
                        },
                        "session/set_mode",
                        json!({
                            "sessionId": session_id,
                            "modeId": mode_id,
                        }),
                    );
                }
            }
            AgentCommand::SetConfigOption { config_id, value } => {
                let Some(session_id) = self.session_id.clone() else {
                    return;
                };
                self.send_rpc_request(
                    PendingRpc::SetConfigOption,
                    "session/set_config_option",
                    json!({
                        "sessionId": session_id,
                        "configId": config_id,
                        "value": value,
                    }),
                );
            }
            AgentCommand::RespondInteraction(response) => {
                self.handle_interaction_response(response);
            }
            AgentCommand::ListSessions => {
                if !self.initialized {
                    self.pending_list_sessions = true;
                    return;
                }
                if !self.supports_list_sessions {
                    self.emit(AgentEvent::SessionsListed {
                        sessions: Vec::new(),
                        next_cursor: None,
                        append: false,
                    });
                    return;
                }
                if self.list_sessions_in_flight {
                    return;
                }
                self.list_sessions_in_flight = true;
                self.send_rpc_request(
                    PendingRpc::ListSessions { append: false },
                    "session/list",
                    json!({ "cwd": self.cwd }),
                );
            }
            AgentCommand::ListSessionsMore { cursor } => {
                if !self.initialized || !self.supports_list_sessions || cursor.trim().is_empty() {
                    return;
                }
                self.send_rpc_request(
                    PendingRpc::ListSessions { append: true },
                    "session/list",
                    json!({
                        "cwd": self.cwd,
                        "cursor": cursor,
                    }),
                );
            }
            AgentCommand::SetSessionName { name } => {
                if self.supports_set_title
                    && let Some(session_id) = self.session_id.clone()
                {
                    self.send_rpc_request(
                        PendingRpc::SetSessionTitle {
                            title: name.clone(),
                        },
                        "session/set_title",
                        json!({
                            "sessionId": session_id,
                            "title": name,
                        }),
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
                self.send_rpc_request(
                    PendingRpc::ForkSession,
                    "session/fork",
                    json!({
                        "sessionId": session_id,
                        "cwd": self.cwd,
                        "mcpServers": [],
                    }),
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
                self.send_rpc_request(
                    PendingRpc::ReadSession {
                        requested_id: trimmed.clone(),
                    },
                    "_session/read",
                    json!({
                        "sessionId": trimmed,
                        "cwd": self.cwd,
                    }),
                );
            }
            AgentCommand::DeleteSession { path } => {
                let session_id = path.to_string_lossy().trim().to_owned();
                if session_id.is_empty() {
                    return;
                }
                if !self.supports_session_delete {
                    self.emit(AgentEvent::SessionDeleted {
                        session_id,
                        error: Some("This ACP agent does not support deleting sessions".into()),
                    });
                    return;
                }
                self.send_rpc_request(
                    PendingRpc::DeleteSession {
                        session_id: session_id.clone(),
                    },
                    "session/delete",
                    json!({ "sessionId": session_id }),
                );
            }
            AgentCommand::CloseSession { session_id } => {
                let trimmed = session_id.trim().to_owned();
                if self.supports_session_close && !trimmed.is_empty() {
                    if self.session_id.as_deref() == Some(trimmed.as_str()) {
                        self.session_id = None;
                    }
                    self.send_rpc_request(
                        PendingRpc::CloseSession,
                        "session/close",
                        json!({ "sessionId": trimmed }),
                    );
                }
            }
            AgentCommand::Fork { entry_id } => {
                self.handle_fork_at_message(&entry_id);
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
                    self.emit(AgentEvent::CapabilitiesUpdated(self.current_capabilities()));
                    if !self.available_commands.is_empty() {
                        self.emit(AgentEvent::AvailableCommandsUpdated(
                            self.available_commands.clone(),
                        ));
                    }
                    self.emit(AgentEvent::ForkMessagesUpdated(
                        self.eligible_fork_messages(),
                    ));
                }
            }
            AgentCommand::SetAutoCompaction { .. }
            | AgentCommand::SetAutoRetry { .. }
            | AgentCommand::AbortRetry
            | AgentCommand::Shutdown => {}
        }
    }

    fn handle_fork_at_message(&mut self, entry_id: &str) {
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
            self.send_rpc_request(
                PendingRpc::ForkViaNew {
                    restored_text: turn.text,
                },
                "session/new",
                json!({
                    "cwd": self.cwd,
                    "mcpServers": [],
                }),
            );
            return;
        }

        let Some(session_id) = self.session_id.clone() else {
            let msg = "ACP session is not initialized yet".to_owned();
            self.emit(AgentEvent::ForkFailed { error: msg.clone() });
            self.emit(AgentEvent::Error(msg));
            return;
        };
        if self.supports_rewind
            && (turn.before_cursor_id.is_some() || turn.user_message_id.is_some())
        {
            if let Some(cid) = turn
                .before_cursor_id
                .clone()
                .filter(|_| turn.before_cursor_rewindable || turn.user_message_id.is_none())
            {
                self.send_rpc_request(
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
                );
                return;
            } else if let Some(message_id) = turn.user_message_id.clone() {
                self.send_rpc_request(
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
                );
                return;
            }
        }

        if self.supports_session_fork
            && let Some(cursor_id) = turn
                .before_cursor_id
                .clone()
                .or_else(|| turn.prev_cursor_id.clone())
        {
            self.send_rpc_request(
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
            );
            return;
        }

        if (self.supports_session_fork || self.supports_jetbrains_fork)
            && let Some(message_id) = turn.prev_message_id.clone()
        {
            self.send_rpc_request(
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
                        "jetbrains.air.fork": {
                            "version": 1,
                            "inclusive": true,
                            "messageId": message_id,
                        }
                    }
                }),
            );
            return;
        }

        let msg = "This ACP session does not support forking at that message".to_owned();
        self.emit(AgentEvent::ForkFailed { error: msg.clone() });
        self.emit(AgentEvent::Error(msg));
    }

    fn reset_conversation_state(&mut self) {
        self.is_ready = false;
        self.session_id = None;
        self.transcript.clear();
        self.streaming_assistant = None;
        self.last_usage = None;
        self.is_streaming = false;
        self.is_compacting = false;
        self.supports_compaction = false;
        self.available_commands.clear();
        self.active_compaction_summaries.clear();
        self.read_only_session_id = None;
        self.session_name = None;
        self.replay_buffer = None;
        self.latest_cursor_id = None;
        self.last_assistant_message_id = None;
        self.user_turns.clear();
        self.active_prompt_turn_idx = None;
    }

    fn handle_interaction_response(&mut self, response: InteractionResponse) {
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
                self.send_raw_json(json!({
                    "jsonrpc": "2.0",
                    "id": pending.rpc_id,
                    "result": { "outcome": outcome },
                }));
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
                self.send_raw_json(json!({
                    "jsonrpc": "2.0",
                    "id": pending.rpc_id,
                    "result": { "outcome": outcome },
                }));
            }
            InteractionResponse::Cancel { id } => {
                let Some(pending) = self.pending_permissions.remove(&id) else {
                    return;
                };
                self.send_raw_json(json!({
                    "jsonrpc": "2.0",
                    "id": pending.rpc_id,
                    "result": {
                        "outcome": { "outcome": "cancelled" },
                    },
                }));
            }
        }
    }

    fn cancel_all_pending_permissions(&mut self) {
        let pending: Vec<PendingPermission> =
            self.pending_permissions.drain().map(|(_, p)| p).collect();
        for entry in pending {
            self.send_raw_json(json!({
                "jsonrpc": "2.0",
                "id": entry.rpc_id,
                "result": {
                    "outcome": { "outcome": "cancelled" },
                },
            }));
        }
    }

    fn handle_line(&mut self, line: &str) {
        let message: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(error) => {
                self.emit(AgentEvent::Error(format!(
                    "Invalid JSON from ACP agent stdout: {error}"
                )));
                return;
            }
        };

        let method = message.get("method").and_then(Value::as_str);
        let id = message.get("id").filter(|value| !value.is_null());

        match (method, id) {
            (Some(method), Some(rpc_id)) => {
                self.handle_agent_request(rpc_id.clone(), method, message.get("params"));
            }
            (Some(method), None) => {
                self.handle_agent_notification(method, message.get("params"));
            }
            (None, Some(rpc_id)) => {
                self.handle_rpc_response(rpc_id, &message);
            }
            (None, None) => {}
        }
    }

    fn handle_agent_request(&mut self, rpc_id: Value, method: &str, params: Option<&Value>) {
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

            if parsed_options.is_empty() {
                self.send_raw_json(json!({
                    "jsonrpc": "2.0",
                    "id": rpc_id,
                    "result": {
                        "outcome": { "outcome": "cancelled" },
                    },
                }));
                return;
            }

            let detail = extract_permission_detail(tool_call.get("rawInput"));
            let locations = extract_acp_repo_paths(tool_call, &self.repo_root);
            let interaction_id = format!("perm-{}", self.next_interaction_seq);
            self.next_interaction_seq += 1;
            self.pending_permissions.insert(
                interaction_id.clone(),
                PendingPermission {
                    rpc_id,
                    options: parsed_options.clone(),
                },
            );
            self.emit(AgentEvent::InteractionRequested(
                InteractionRequest::Permission {
                    id: interaction_id,
                    title,
                    detail,
                    locations,
                    options: parsed_options,
                },
            ));
            return;
        }

        // Unknown Agent -> Client JSON-RPC requests must receive -32601 so the agent never deadlocks.
        self.send_raw_json(json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "error": {
                "code": -32601,
                "message": format!("Method not found: {method}"),
            },
        }));
    }

    fn handle_rpc_response(&mut self, rpc_id: &Value, message: &Value) {
        let Some(numeric_id) = rpc_id
            .as_u64()
            .or_else(|| rpc_id.as_str().and_then(|s| s.parse::<u64>().ok()))
        else {
            return;
        };
        let Some(kind) = self.pending.remove(&numeric_id) else {
            return;
        };

        let error = message
            .get("error")
            .and_then(|err| serde_json::from_value::<JsonRpcError>(err.clone()).ok());
        let result = message.get("result");

        match kind {
            PendingRpc::Initialize => {
                if let Some(err) = error {
                    let msg = format_rpc_error("ACP initialize failed", &err);
                    self.emit(AgentEvent::RunStateChanged(AgentRunState::Failed(
                        msg.clone(),
                    )));
                    self.emit(AgentEvent::Error(msg));
                    return;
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

                self.load_session = init.agent_capabilities.load_session;
                self.supports_list_sessions = capability_enabled(sc.list.as_ref());
                self.supports_session_fork = capability_enabled(sc.fork.as_ref());
                self.supports_jetbrains_fork =
                    has_meta_capability(&meta_sources, &["jetbrains", "air", "fork"]);
                self.supports_set_title = capability_enabled(sc.title.as_ref());
                self.supports_rewind = capability_enabled(sc.rewind.as_ref())
                    || has_meta_capability(&meta_sources, &["rewind"])
                    || has_meta_capability(&meta_sources, &["jetbrains", "air", "rewind"]);
                self.supports_image_prompt = init.agent_capabilities.prompt_capabilities.image;
                self.supports_session_delete = capability_enabled(sc.delete.as_ref());
                self.supports_session_close = capability_enabled(sc.close.as_ref());
                self.supports_session_read =
                    has_meta_bool(&meta_sources, &["sessionRead", "supported"]);
                self.initialized = true;

                self.emit(AgentEvent::CapabilitiesUpdated(self.current_capabilities()));

                if self.pending_list_sessions {
                    self.pending_list_sessions = false;
                    self.handle_command(AgentCommand::ListSessions);
                }

                if let Some(session_id) = self.initial_session_id.take()
                    && self.load_session
                {
                    self.send_load_session(session_id, true, None);
                } else {
                    self.send_new_session();
                }
            }
            PendingRpc::NewSession => {
                if let Some(err) = error {
                    let msg = format_session_start_error("session/new", &err);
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
                    .unwrap_or_default()
                    .to_owned();
                if session_id.is_empty() {
                    let msg = "ACP session/new response omitted sessionId".to_owned();
                    self.emit(AgentEvent::RunStateChanged(AgentRunState::Failed(
                        msg.clone(),
                    )));
                    self.emit(AgentEvent::Error(msg));
                    return;
                }
                self.user_turns.clear();
                self.latest_cursor_id = None;
                self.last_assistant_message_id = None;
                self.active_prompt_turn_idx = None;
                self.finish_session_start(session_id, result, Vec::new());
            }
            PendingRpc::LoadSession {
                requested_id,
                initial_restore,
                previous_session_id,
            } => {
                if let Some(err) = error {
                    self.replay_buffer = None;
                    let lower = err.message.to_ascii_lowercase();
                    let is_not_found = err.code == -32002
                        || lower.contains("not found")
                        || lower.contains("does not exist");
                    if initial_restore && is_not_found {
                        self.emit(AgentEvent::Notification {
                            message: "Previous session was not found; started a new session."
                                .into(),
                            level: NotifyLevel::Info,
                        });
                        self.send_new_session();
                        return;
                    }
                    let msg = format_session_start_error("session/load", &err);
                    if is_occupied_session_error(&err) {
                        self.read_only_session_id = Some(requested_id.clone());
                        self.emit(AgentEvent::SessionOccupied {
                            session_id: requested_id,
                            message: msg,
                            can_read: self.supports_session_read,
                        });
                        return;
                    }
                    if !initial_restore {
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
                self.reset_conversation_state();
                self.emit(AgentEvent::PlanUpdated(Vec::new()));
                self.replay_buffer = saved_replay;
                let (replayed, replay_title, replay_usage, replay_commands) =
                    self.take_replayed_state();
                if let Some(title) = replay_title {
                    self.session_name = Some(title);
                }
                if let Some(cmds) = replay_commands {
                    self.supports_compaction = cmds.iter().any(|cmd| {
                        cmd.name
                            .trim()
                            .trim_start_matches('/')
                            .eq_ignore_ascii_case("compact")
                    });
                    self.available_commands = cmds;
                }
                self.finish_session_start(session_id.clone(), result, replayed);
                if !self.available_commands.is_empty() {
                    self.emit(AgentEvent::AvailableCommandsUpdated(
                        self.available_commands.clone(),
                    ));
                }
                if let Some(usage) = replay_usage {
                    self.last_usage = Some(usage.clone());
                    self.emit(AgentEvent::UsageUpdated(usage));
                }
                if let Some(prev_sid) = previous_session_id
                    && prev_sid != session_id
                    && self.supports_session_close
                {
                    self.send_rpc_request(
                        PendingRpc::CloseSession,
                        "session/close",
                        json!({ "sessionId": prev_sid }),
                    );
                }
            }
            PendingRpc::Prompt {
                session_id,
                prompt_text,
                is_compaction,
            } => {
                if self.session_id.as_deref() != Some(session_id.as_str()) {
                    return;
                }
                self.is_streaming = false;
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
                            timestamp_ms: None,
                        };
                        self.transcript.push(item.clone());
                        self.emit(AgentEvent::MessageEnded { item });
                    } else if !is_compaction {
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
                        self.eligible_fork_messages(),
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
                    let usage = response_usage.clone().or(assistant.usage);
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
                        timestamp_ms: None,
                    };
                    self.transcript.push(item.clone());
                    self.emit(AgentEvent::MessageEnded { item });
                }
                if let Some(usage) = response_usage {
                    self.last_usage = Some(usage.clone());
                    self.emit(AgentEvent::UsageUpdated(usage));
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
                    self.eligible_fork_messages(),
                ));
            }
            PendingRpc::SetModel { model_id, provider } => {
                if let Some(err) = error {
                    self.emit(AgentEvent::Error(format_rpc_error(
                        "Failed to set ACP model",
                        &err,
                    )));
                    return;
                }
                let mut config_updated = false;
                if let Some(options) = result.and_then(|r| r.get("configOptions")) {
                    config_updated = self.apply_config_options(options);
                }
                if !config_updated {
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
                if config_updated {
                    self.emit_config_updates();
                } else {
                    self.emit(AgentEvent::ModelChanged {
                        model: self.current_model.clone(),
                    });
                }
            }
            PendingRpc::SetThinkingLevel { level } => {
                if let Some(err) = error {
                    self.emit(AgentEvent::Error(format_rpc_error(
                        "Failed to set ACP thinking level",
                        &err,
                    )));
                    return;
                }
                let mut config_updated = false;
                if let Some(options) = result.and_then(|r| r.get("configOptions")) {
                    config_updated = self.apply_config_options(options);
                }
                if !config_updated {
                    self.current_thinking_level = Some(level.clone());
                }
                if config_updated {
                    self.emit_config_updates();
                } else {
                    let final_level = self.current_thinking_level.clone().unwrap_or(level);
                    self.emit(AgentEvent::ThinkingLevelChanged { level: final_level });
                }
            }
            PendingRpc::SetMode { mode_id } => {
                if let Some(err) = error {
                    self.emit(AgentEvent::Error(format_rpc_error(
                        "Failed to set ACP mode",
                        &err,
                    )));
                    return;
                }
                let mut config_updated = false;
                if let Some(options) = result.and_then(|r| r.get("configOptions")) {
                    config_updated = self.apply_config_options(options);
                }
                if !config_updated || self.current_mode_id.is_none() {
                    self.current_mode_id = Some(mode_id);
                }
                if config_updated {
                    self.emit_config_updates();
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
                    return;
                }
                if let Some(options) = result.and_then(|r| r.get("configOptions")) {
                    self.apply_config_options(options);
                    self.emit_config_updates();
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
                self.session_id = Some(new_sid.clone());
                self.read_only_session_id = None;
                self.is_ready = true;
                self.session_name = None;
                self.apply_session_payload(result);
                self.emit(AgentEvent::SessionForked {
                    session_id: new_sid.clone(),
                    session_name: None,
                });
                self.emit(AgentEvent::SessionInfoChanged {
                    name: None,
                    session_id: Some(new_sid),
                    session_file: None,
                });
                self.emit_config_updates();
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
                self.session_id = Some(new_sid.clone());
                self.read_only_session_id = None;
                self.session_name = None;
                self.transcript.clear();
                self.user_turns.clear();
                self.latest_cursor_id = None;
                self.last_assistant_message_id = None;
                self.streaming_assistant = None;
                self.active_prompt_turn_idx = None;
                self.apply_session_payload(result);
                self.emit(AgentEvent::TranscriptReplaced(Vec::new()));
                self.emit(AgentEvent::ForkMessagesUpdated(Vec::new()));
                self.emit(AgentEvent::Forked { restored_text });
                self.emit(AgentEvent::SessionInfoChanged {
                    name: None,
                    session_id: Some(new_sid),
                    session_file: None,
                });
                self.emit_config_updates();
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
                    self.eligible_fork_messages(),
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
                self.session_id = Some(new_sid.clone());
                self.read_only_session_id = None;
                self.session_name = None;
                self.transcript.truncate(transcript_index);
                self.user_turns.truncate(turn_idx);
                self.latest_cursor_id = prev_cursor_id;
                self.last_assistant_message_id = prev_message_id;
                self.streaming_assistant = None;
                self.active_prompt_turn_idx = None;
                self.apply_session_payload(result);
                self.emit(AgentEvent::SessionInfoChanged {
                    name: None,
                    session_id: Some(new_sid),
                    session_file: None,
                });
                self.emit(AgentEvent::TranscriptReplaced(self.transcript.clone()));
                self.emit(AgentEvent::ForkMessagesUpdated(
                    self.eligible_fork_messages(),
                ));
                self.emit(AgentEvent::Forked { restored_text });
                self.emit_config_updates();
            }
            PendingRpc::ListSessions { append } => {
                if !append {
                    self.list_sessions_in_flight = false;
                }
                if let Some(err) = error {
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
                    return;
                }
                let sessions = result.map(parse_session_list).unwrap_or_default();
                let next_cursor = result
                    .and_then(|r| r.get("nextCursor"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                self.emit(AgentEvent::SessionsListed {
                    sessions,
                    next_cursor,
                    append,
                });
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
                let usage = replay
                    .last_usage
                    .or_else(|| result.get("usage").and_then(parse_acp_usage));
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
            PendingRpc::CloseSession => {}
        }
    }

    fn finish_session_start(
        &mut self,
        session_id: String,
        result: &Value,
        replayed_messages: Vec<TranscriptItem>,
    ) {
        self.session_id = Some(session_id);
        self.is_ready = true;
        self.is_streaming = false;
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
        self.last_usage = None;

        self.apply_session_payload(result);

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
        self.emit(AgentEvent::CapabilitiesUpdated(self.current_capabilities()));
        self.emit(AgentEvent::ForkMessagesUpdated(
            self.eligible_fork_messages(),
        ));

        if self.pending_list_sessions {
            self.pending_list_sessions = false;
            self.handle_command(AgentCommand::ListSessions);
        }
    }

    fn apply_session_payload(&mut self, result: &Value) {
        if let Some(modes_obj) = result.get("modes") {
            self.apply_legacy_modes(modes_obj);
        }
        let mut parsed_model_from_config = false;
        if let Some(config_options) = result.get("configOptions") {
            parsed_model_from_config = self.apply_config_options(config_options);
        }
        if (!parsed_model_from_config || self.models.is_empty())
            && let Some(models_obj) = result.get("models")
        {
            self.apply_legacy_models(models_obj);
        }
    }

    fn emit_config_updates(&self) {
        self.emit(AgentEvent::ModelsUpdated(self.models.clone()));
        self.emit(AgentEvent::ModelChanged {
            model: self.current_model.clone(),
        });
        self.emit(AgentEvent::ThinkingLevelsUpdated(
            self.thinking_levels.clone(),
        ));
        self.emit(AgentEvent::ThinkingLevelChoicesUpdated(
            self.thinking_level_choices.clone(),
        ));
        if let Some(level) = &self.current_thinking_level {
            self.emit(AgentEvent::ThinkingLevelChanged {
                level: level.clone(),
            });
        }
        self.emit(AgentEvent::ModesUpdated {
            modes: self.modes.clone(),
            current_mode_id: self.current_mode_id.clone(),
        });
        self.emit(AgentEvent::ConfigOptionsUpdated(
            self.extra_config_options.clone(),
        ));
        self.emit(AgentEvent::CapabilitiesUpdated(self.current_capabilities()));
    }

    fn take_replayed_state(
        &mut self,
    ) -> (
        Vec<TranscriptItem>,
        Option<String>,
        Option<AgentUsage>,
        Option<Vec<AgentCommandInfo>>,
    ) {
        let Some(mut replay) = self.replay_buffer.take() else {
            self.user_turns.clear();
            self.latest_cursor_id = None;
            self.last_assistant_message_id = None;
            return (Vec::new(), None, None, None);
        };
        flush_replay_user(&mut replay, &mut self.next_message_seq);
        flush_replay_assistant(&mut replay, &mut self.next_message_seq, &self.current_model);
        self.user_turns = replay.user_turns;
        self.latest_cursor_id = replay.latest_cursor_id;
        self.last_assistant_message_id = replay.last_assistant_message_id;
        (
            replay.messages,
            replay.title,
            replay.last_usage,
            replay.available_commands,
        )
    }

    fn handle_agent_notification(&mut self, method: &str, params: Option<&Value>) {
        if method != "session/update" {
            return;
        }
        let Some(params) = params else {
            return;
        };
        if let Some(msg_sid) = params.get("sessionId").and_then(Value::as_str) {
            if let Some(replay) = &self.replay_buffer {
                if msg_sid != replay.requested_session_id {
                    return;
                }
            } else if let Some(active_sid) = self.session_id.as_deref()
                && msg_sid != active_sid
            {
                return;
            }
        }

        let update = params.get("update").unwrap_or(params);
        let Some(kind) = update.get("sessionUpdate").and_then(Value::as_str) else {
            return;
        };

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
                    self.apply_config_options(options);
                    self.emit_config_updates();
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
                    self.emit(AgentEvent::CapabilitiesUpdated(self.current_capabilities()));
                } else if self.supports_compaction {
                    self.supports_compaction = false;
                    self.emit(AgentEvent::CapabilitiesUpdated(self.current_capabilities()));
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
                self.emit(AgentEvent::PlanUpdated(entries));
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
                        replay.last_usage = Some(usage);
                    } else {
                        self.last_usage = Some(usage.clone());
                        if let Some(assistant) = self.streaming_assistant.as_mut() {
                            assistant.usage = Some(usage.clone());
                        }
                        self.emit(AgentEvent::UsageUpdated(usage));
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

    fn apply_config_options(&mut self, value: &Value) -> bool {
        let Some(options_array) = value.as_array() else {
            return false;
        };
        let mut found_model = false;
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
                self.thinking_config_id = Some(id.to_owned());
                self.thinking_level_choices = parse_config_choices(choices);
                self.thinking_levels = self
                    .thinking_level_choices
                    .iter()
                    .map(|c| c.value.clone())
                    .collect();
                self.current_thinking_level = current_value;
            } else if category == Some("mode") || id == "mode" {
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

        found_model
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

fn flush_replay_user(replay: &mut ReplayState, seq: &mut u64) {
    if replay.pending_user_text.is_empty() {
        return;
    }
    let text = std::mem::take(&mut replay.pending_user_text);
    let user_message_id = replay.pending_user_message_id.take();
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
        timestamp_ms: None,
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
    });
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

    const MAX_DETAIL_CHARS: usize = 240;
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
            let status = entry
                .get("status")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("pending")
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
        _ => None,
    }
}

fn parse_acp_usage(value: &Value) -> Option<AgentUsage> {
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
        cache_read,
        cache_write,
        total_tokens,
        cost_total,
        context_tokens: used,
        context_window: size,
        context_percent,
    })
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
        let updated_at_ms = entry
            .get("updatedAt")
            .and_then(Value::as_str)
            .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
            .map_or(0, |dt| dt.timestamp_millis().max(0) as u64);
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
    summaries.sort_by(|a, b| {
        b.updated_at_ms
            .cmp(&a.updated_at_ms)
            .then_with(|| a.id.cmp(&b.id))
    });
    summaries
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
    let lower = err.message.to_ascii_lowercase();
    lower.contains("already has an active writer")
        || lower.contains("in use by another codex client")
}

fn format_rpc_error(prefix: &str, err: &JsonRpcError) -> String {
    format!("{prefix}: {} (code {})", err.message, err.code)
}

fn format_session_start_error(method: &str, err: &JsonRpcError) -> String {
    let lower = err.message.to_ascii_lowercase();
    let is_auth = err.code == -32000
        || lower.contains("auth")
        || lower.contains("login")
        || lower.contains("unauthorized")
        || lower.contains("credential");
    if is_auth {
        format!(
            "ACP {method} requires authentication. Sign in with your CLI (`agy`, `agy acp --login`, or `codex login`) and retry. ({})",
            err.message
        )
    } else {
        format_rpc_error(&format!("ACP {method} failed"), err)
    }
}

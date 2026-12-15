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
        AgentCapabilities, AgentCommand, AgentDriver, AgentEvent, AgentModelInfo, AgentRunState,
        AgentSessionSnapshot, AgentUsage, AssistantBlock, InteractionRequest, InteractionResponse,
        ToolCallStatus, TranscriptItem,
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

/// Client capability flags advertised during ACP initialization.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AcpClientCapabilities {
    #[serde(default)]
    pub fs: AcpFsCapabilities,
    #[serde(default)]
    pub terminal: bool,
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
    LoadSession { requested_id: String },
    Prompt,
    SetModel { model_id: String, provider: String },
    SetThinkingLevel { level: String },
    ListSessions,
}

struct StreamingAssistant {
    id: String,
    blocks: Vec<AssistantBlock>,
    usage: Option<AgentUsage>,
}

#[derive(Default)]
struct ReplayState {
    messages: Vec<TranscriptItem>,
    pending_user_text: String,
    pending_assistant: Option<Vec<AssistantBlock>>,
}

struct PendingPermission {
    rpc_id: Value,
    options: Vec<(String, String)>,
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
        }
    }

    pub(crate) fn start(endpoint: AgentEndpoint, launch: AgentLaunch) -> Result<Self> {
        let mut command = match &endpoint {
            AgentEndpoint::Local => {
                let mut cmd = crate::process::background(&launch.profile.command);
                cmd.args(super::launch_args(&launch));
                cmd.current_dir(&launch.cwd);
                if !launch.profile.env.is_empty() {
                    cmd.envs(&launch.profile.env);
                }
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
    supports_image_prompt: bool,
    is_ready: bool,
    is_streaming: bool,
    pending_list_sessions: bool,
    session_id: Option<String>,
    session_name: Option<String>,
    model_config_id: Option<String>,
    thinking_config_id: Option<String>,
    models: Vec<AgentModelInfo>,
    current_model: Option<AgentModelInfo>,
    thinking_levels: Vec<String>,
    current_thinking_level: Option<String>,
    transcript: Vec<TranscriptItem>,
    streaming_assistant: Option<StreamingAssistant>,
    replay_buffer: Option<ReplayState>,
    pending_permissions: HashMap<String, PendingPermission>,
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
            supports_image_prompt: false,
            is_ready: false,
            is_streaming: false,
            pending_list_sessions: false,
            session_id: None,
            session_name: None,
            model_config_id: None,
            thinking_config_id: None,
            models: Vec::new(),
            current_model: None,
            thinking_levels: Vec::new(),
            current_thinking_level: None,
            transcript: Vec::new(),
            streaming_assistant: None,
            replay_buffer: None,
            pending_permissions: HashMap::new(),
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

    fn send_load_session(&mut self, session_id: String) {
        self.replay_buffer = Some(ReplayState::default());
        self.send_rpc_request(
            PendingRpc::LoadSession {
                requested_id: session_id.clone(),
            },
            "session/load",
            json!({
                "sessionId": session_id,
                "cwd": self.cwd,
                "mcpServers": [],
            }),
        );
    }

    fn current_snapshot(&self) -> AgentSessionSnapshot {
        AgentSessionSnapshot {
            session_id: self.session_id.clone(),
            session_file: None,
            session_name: self.session_name.clone(),
            model: self.current_model.clone(),
            thinking_level: self.current_thinking_level.clone(),
            is_streaming: self.is_streaming,
            is_compacting: false,
            auto_compaction_enabled: false,
            message_count: self.transcript.len(),
            pending_message_count: 0,
        }
    }

    fn handle_command(&mut self, command: AgentCommand) {
        match command {
            AgentCommand::Prompt { text, images, .. } => {
                let Some(session_id) = self.session_id.clone() else {
                    self.emit(AgentEvent::Error(
                        "ACP session is not initialized yet".into(),
                    ));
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

                let user_item = TranscriptItem::User {
                    id: self.next_msg_id(),
                    text,
                    timestamp_ms: None,
                };
                self.transcript.push(user_item.clone());
                self.emit(AgentEvent::MessageStarted { item: user_item });
                self.is_streaming = true;
                self.emit(AgentEvent::RunStateChanged(AgentRunState::Streaming));

                self.send_rpc_request(
                    PendingRpc::Prompt,
                    "session/prompt",
                    json!({
                        "sessionId": session_id,
                        "prompt": prompt,
                    }),
                );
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
                self.send_new_session();
            }
            AgentCommand::SwitchSession { path } => {
                self.cancel_all_pending_permissions();
                if !self.load_session {
                    let msg =
                        "This ACP agent does not support loading existing sessions".to_owned();
                    self.emit(AgentEvent::RunStateChanged(AgentRunState::Failed(
                        msg.clone(),
                    )));
                    self.emit(AgentEvent::Error(msg));
                    return;
                }
                self.reset_conversation_state();
                let session_id = path.to_string_lossy().into_owned();
                self.send_load_session(session_id);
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
            AgentCommand::RespondInteraction(response) => {
                self.handle_interaction_response(response);
            }
            AgentCommand::ListSessions => {
                if !self.is_ready {
                    self.pending_list_sessions = true;
                    return;
                }
                if !self.supports_list_sessions {
                    self.emit(AgentEvent::SessionsListed(Vec::new()));
                    return;
                }
                self.send_rpc_request(
                    PendingRpc::ListSessions,
                    "session/list",
                    json!({ "cwd": self.cwd }),
                );
            }
            AgentCommand::RefreshState => {
                if self.is_ready {
                    self.emit(AgentEvent::Ready {
                        state: self.current_snapshot(),
                        models: self.models.clone(),
                        thinking_levels: self.thinking_levels.clone(),
                        messages: self.transcript.clone(),
                    });
                }
            }
            AgentCommand::Compact { .. }
            | AgentCommand::SetAutoCompaction { .. }
            | AgentCommand::SetAutoRetry { .. }
            | AgentCommand::AbortRetry
            | AgentCommand::SetSessionName { .. }
            | AgentCommand::Fork { .. }
            | AgentCommand::Shutdown => {}
        }
    }

    fn reset_conversation_state(&mut self) {
        self.is_ready = false;
        self.session_id = None;
        self.transcript.clear();
        self.streaming_assistant = None;
        self.is_streaming = false;
        self.session_name = None;
        self.replay_buffer = None;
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
                    .find(|(label, _)| *label == value)
                    .map(|(_, option_id)| {
                        json!({
                            "outcome": "selected",
                            "optionId": option_id,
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
                        .first()
                        .map(|(_, option_id)| {
                            json!({
                                "outcome": "selected",
                                "optionId": option_id,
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

            let mut option_pairs = Vec::new();
            let mut labels = Vec::new();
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
                    labels.push(label.clone());
                    option_pairs.push((label, option_id.to_owned()));
                }
            }

            if option_pairs.is_empty() {
                self.send_raw_json(json!({
                    "jsonrpc": "2.0",
                    "id": rpc_id,
                    "result": {
                        "outcome": { "outcome": "cancelled" },
                    },
                }));
                return;
            }

            let interaction_id = format!("perm-{}", self.next_interaction_seq);
            self.next_interaction_seq += 1;
            self.pending_permissions.insert(
                interaction_id.clone(),
                PendingPermission {
                    rpc_id,
                    options: option_pairs,
                },
            );
            self.emit(AgentEvent::InteractionRequested(
                InteractionRequest::Select {
                    id: interaction_id,
                    title,
                    options: labels,
                    timeout_ms: None,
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
                self.load_session = init.agent_capabilities.load_session;
                self.supports_list_sessions =
                    init.agent_capabilities.session_capabilities.list.is_some();
                self.supports_image_prompt = init.agent_capabilities.prompt_capabilities.image;

                if let Some(session_id) = self.initial_session_id.take()
                    && self.load_session
                {
                    self.send_load_session(session_id);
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
                self.finish_session_start(session_id, result, Vec::new());
            }
            PendingRpc::LoadSession { requested_id } => {
                if let Some(err) = error {
                    self.replay_buffer = None;
                    let msg = format_session_start_error("session/load", &err);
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
                let replayed = self.take_replayed_messages();
                self.finish_session_start(session_id, result, replayed);
            }
            PendingRpc::Prompt => {
                self.is_streaming = false;
                if let Some(err) = error {
                    let msg = format_rpc_error("ACP prompt failed", &err);
                    if let Some(assistant) = self.streaming_assistant.take() {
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
                    }
                    self.emit(AgentEvent::Error(msg));
                    self.emit(AgentEvent::AgentSettled { aborted: false });
                    self.emit(AgentEvent::RunStateChanged(AgentRunState::Idle));
                    return;
                }

                let result = result.unwrap_or(&Value::Null);
                let stop_reason = result
                    .get("stopReason")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                let response_usage = result.get("usage").and_then(parse_acp_usage);
                if let Some(assistant) = self.streaming_assistant.take() {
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
                    self.emit(AgentEvent::UsageUpdated(usage));
                }
                let aborted = stop_reason.as_deref() == Some("cancelled");
                self.emit(AgentEvent::AgentSettled { aborted });
                self.emit(AgentEvent::RunStateChanged(AgentRunState::Idle));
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
                    self.emit(AgentEvent::ModelsUpdated(self.models.clone()));
                    self.emit(AgentEvent::ThinkingLevelsUpdated(
                        self.thinking_levels.clone(),
                    ));
                    if let Some(level) = &self.current_thinking_level {
                        self.emit(AgentEvent::ThinkingLevelChanged {
                            level: level.clone(),
                        });
                    }
                }
                self.emit(AgentEvent::ModelChanged {
                    model: self.current_model.clone(),
                });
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
                    self.emit(AgentEvent::ModelsUpdated(self.models.clone()));
                    self.emit(AgentEvent::ModelChanged {
                        model: self.current_model.clone(),
                    });
                    self.emit(AgentEvent::ThinkingLevelsUpdated(
                        self.thinking_levels.clone(),
                    ));
                }
                let final_level = self.current_thinking_level.clone().unwrap_or(level);
                self.emit(AgentEvent::ThinkingLevelChanged { level: final_level });
            }
            PendingRpc::ListSessions => {
                if let Some(err) = error {
                    if err.code != -32601 {
                        self.emit(AgentEvent::Error(format_rpc_error(
                            "Failed to list ACP sessions",
                            &err,
                        )));
                    }
                    self.emit(AgentEvent::SessionsListed(Vec::new()));
                    return;
                }
                let summaries = result
                    .map(|r| parse_session_list(r, &self.cwd))
                    .unwrap_or_default();
                self.emit(AgentEvent::SessionsListed(summaries));
            }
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
        self.models.clear();
        self.current_model = None;
        self.thinking_levels.clear();
        self.current_thinking_level = None;

        let mut parsed_model_from_config = false;
        if let Some(config_options) = result.get("configOptions") {
            parsed_model_from_config = self.apply_config_options(config_options);
        }
        if (!parsed_model_from_config || self.models.is_empty())
            && let Some(models_obj) = result.get("models")
        {
            self.apply_legacy_models(models_obj);
        }

        self.transcript = replayed_messages.clone();
        self.emit(AgentEvent::Ready {
            state: self.current_snapshot(),
            models: self.models.clone(),
            thinking_levels: self.thinking_levels.clone(),
            messages: replayed_messages,
        });
        self.emit(AgentEvent::RunStateChanged(AgentRunState::Idle));

        if self.pending_list_sessions {
            self.pending_list_sessions = false;
            self.handle_command(AgentCommand::ListSessions);
        }
    }

    fn take_replayed_messages(&mut self) -> Vec<TranscriptItem> {
        let Some(mut replay) = self.replay_buffer.take() else {
            return Vec::new();
        };
        flush_replay_user(&mut replay, &mut self.next_message_seq);
        flush_replay_assistant(&mut replay, &mut self.next_message_seq, &self.current_model);
        replay.messages
    }

    fn handle_agent_notification(&mut self, method: &str, params: Option<&Value>) {
        if method != "session/update" {
            return;
        }
        let Some(params) = params else {
            return;
        };
        if self.replay_buffer.is_none()
            && let (Some(active_sid), Some(msg_sid)) = (
                self.session_id.as_deref(),
                params.get("sessionId").and_then(Value::as_str),
            )
            && msg_sid != active_sid
        {
            return;
        }

        let update = params.get("update").unwrap_or(params);
        let Some(kind) = update.get("sessionUpdate").and_then(Value::as_str) else {
            return;
        };

        match kind {
            "user_message_chunk" => {
                let text = update
                    .get("content")
                    .map(extract_acp_content_text)
                    .unwrap_or_default();
                if let Some(replay) = self.replay_buffer.as_mut() {
                    flush_replay_assistant(replay, &mut self.next_message_seq, &self.current_model);
                    replay.pending_user_text.push_str(&text);
                }
            }
            "agent_message_chunk" => {
                let text = update
                    .get("content")
                    .map(extract_acp_content_text)
                    .unwrap_or_default();
                if let Some(replay) = self.replay_buffer.as_mut() {
                    flush_replay_user(replay, &mut self.next_message_seq);
                    let blocks = replay.pending_assistant.get_or_insert_with(Vec::new);
                    append_text_block(blocks, &text);
                } else {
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
                    let blocks = replay.pending_assistant.get_or_insert_with(Vec::new);
                    append_thinking_block(blocks, &text);
                } else {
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
                self.handle_tool_call_update(update, true);
            }
            "tool_call_update" => {
                self.handle_tool_call_update(update, false);
            }
            "config_option_update" | "config_options_update" => {
                if let Some(options) = update.get("configOptions") {
                    self.apply_config_options(options);
                    self.emit(AgentEvent::ModelsUpdated(self.models.clone()));
                    self.emit(AgentEvent::ModelChanged {
                        model: self.current_model.clone(),
                    });
                    self.emit(AgentEvent::ThinkingLevelsUpdated(
                        self.thinking_levels.clone(),
                    ));
                    if let Some(level) = &self.current_thinking_level {
                        self.emit(AgentEvent::ThinkingLevelChanged {
                            level: level.clone(),
                        });
                    }
                }
            }
            "session_info_update" => {
                let title = update
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                if title.is_some() {
                    self.session_name = title.clone();
                    self.emit(AgentEvent::SessionInfoChanged {
                        name: title,
                        session_id: self.session_id.clone(),
                        session_file: None,
                    });
                }
            }
            "usage_update" => {
                if let Some(usage) = parse_acp_usage(update) {
                    if let Some(assistant) = self.streaming_assistant.as_mut() {
                        assistant.usage = Some(usage.clone());
                    }
                    self.emit(AgentEvent::UsageUpdated(usage));
                }
            }
            _ => {}
        }
    }

    fn ensure_streaming_assistant(&mut self) {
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

    fn handle_tool_call_update(&mut self, update: &Value, is_initial: bool) {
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
        let extracted_paths = extract_acp_repo_paths(update, &self.repo_root);
        let output_text = format_acp_tool_output(update.get("content"), update.get("rawOutput"));

        if let Some(replay) = self.replay_buffer.as_mut() {
            flush_replay_user(replay, &mut self.next_message_seq);
            let blocks = replay.pending_assistant.get_or_insert_with(Vec::new);
            upsert_tool_call_block(
                blocks,
                &tool_call_id,
                title,
                kind,
                status_str,
                raw_input,
                extracted_paths,
                output_text,
            );
            return;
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
                self.thinking_levels = parse_config_values(choices);
                self.current_thinking_level = current_value;
            }
        }

        found_model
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
    let Some(blocks) = replay.pending_assistant.take() else {
        return;
    };
    if blocks.is_empty() {
        return;
    }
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
    let arguments = raw_input.unwrap_or(Value::Null);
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

fn parse_config_values(choices: Option<&Value>) -> Vec<String> {
    let Some(items) = choices.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        if let Some(nested) = item.get("options").and_then(Value::as_array) {
            for sub in nested {
                if let Some(val) = sub.get("value").and_then(Value::as_str) {
                    out.push(val.to_owned());
                }
            }
        } else if let Some(val) = item.get("value").and_then(Value::as_str) {
            out.push(val.to_owned());
        }
    }
    out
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

fn extract_acp_repo_paths(update: &Value, repo_root: &Path) -> Vec<String> {
    const INPUT_PATH_KEYS: &[&str] = &[
        "path",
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

fn parse_session_list(result: &Value, default_cwd: &str) -> Vec<AgentSessionSummary> {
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
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(default_cwd));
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

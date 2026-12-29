use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Component, Path, PathBuf},
    sync::mpsc::{self, Sender},
    thread,
    time::Instant,
};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::{
    AgentEndpoint, AgentLaunch,
    protocol::{
        AgentCapabilities, AgentCommand, AgentCommandInfo, AgentDriver, AgentEvent, AgentModelInfo,
        AgentRunState, AgentSessionSnapshot, AgentUsage, AssistantBlock, DeliveryMode,
        ExtensionStatus, ExtensionWidget, ForkMessage, InteractionRequest, InteractionResponse,
        NotifyLevel, ToolCallStatus, TranscriptItem, WidgetPlacement,
    },
    transport::{Transport, TransportEvent},
};

const STARTUP_COMMANDS: usize = 5;

#[allow(dead_code)]
enum SessionInput {
    Command(AgentCommand),
    Transport {
        transport_id: u64,
        event: TransportEvent,
    },
    Stop,
}

#[derive(Clone, Debug)]
enum PendingKind {
    StartupState,
    StartupMessages,
    StartupModels,
    StartupThinkingLevels,
    StartupStats,
    RefreshState,
    RefreshMessages,
    RefreshModels,
    RefreshThinkingLevels,
    RefreshStats,
    Prompt { message: String },
    ClearQueue,
    ClearQueueForAbort,
    Abort,
    SwitchSession,
    NewSession,
    SetModel,
    SetThinkingLevel { level: String },
    ForkMessages,
    Fork,
    Compact,
    Commands,
    Generic { command: &'static str },
}

#[derive(Default)]
struct StartupAccumulator {
    remaining: usize,
    state: Option<AgentSessionSnapshot>,
    messages: Option<Vec<TranscriptItem>>,
    models: Option<Vec<AgentModelInfo>>,
    thinking_levels: Option<Vec<String>>,
    usage: Option<AgentUsage>,
}

struct StreamingAssistant {
    id: String,
    blocks: Vec<AssistantBlock>,
    usage: Option<AgentUsage>,
}

/// Pi 1.10.0 RPC protocol driver (`pi --mode rpc`).
#[allow(dead_code)]
pub(crate) struct PiDriver {
    inputs: Sender<SessionInput>,
    events: async_channel::Receiver<AgentEvent>,
}

impl PiDriver {
    pub(crate) fn capabilities_spec() -> AgentCapabilities {
        AgentCapabilities {
            supports_steering: true,
            supports_follow_up: true,
            supports_model_selection: true,
            supports_thinking_level: true,
            supports_session_switching: true,
            supports_extension_ui: true,
            supports_compaction: true,
            supports_bash: true,
            supports_fork: true,
            supports_session_fork: false,
            supports_session_rename: true,
            supports_modes: false,
            supports_session_delete: true,
            supports_session_close: false,
            supports_session_read: false,
            supports_in_place_rewind: false,
        }
    }

    pub(crate) fn start(endpoint: AgentEndpoint, launch: AgentLaunch) -> Result<Self> {
        let repo_root = resolve_repo_root(&endpoint, &launch);
        let (input_tx, input_rx) = mpsc::channel::<SessionInput>();
        let initial_transport_id = 1;
        let transport = spawn_pi_transport(&endpoint, &launch, &input_tx, initial_transport_id)?;

        let initial_fallback = launch.session_path.is_some().then(|| {
            let mut fallback_launch = launch;
            fallback_launch.session_path = None;
            (endpoint, fallback_launch, input_tx.clone())
        });

        let (event_tx, event_rx) = async_channel::unbounded();
        let session_tx = input_tx;
        thread::Builder::new()
            .name("pi-rpc-session".into())
            .spawn(move || {
                let mut session = PiSession::new(
                    transport,
                    initial_transport_id,
                    event_tx,
                    repo_root,
                    initial_fallback,
                );
                session.run(input_rx);
            })?;

        Ok(Self {
            inputs: session_tx,
            events: event_rx,
        })
    }
}

impl Drop for PiDriver {
    fn drop(&mut self) {
        _ = self.inputs.send(SessionInput::Stop);
    }
}

impl AgentDriver for PiDriver {
    fn capabilities(&self) -> AgentCapabilities {
        Self::capabilities_spec()
    }

    fn send(&self, command: AgentCommand) -> Result<()> {
        self.inputs
            .send(SessionInput::Command(command))
            .context("The Pi agent session has stopped")
    }

    fn events(&self) -> async_channel::Receiver<AgentEvent> {
        self.events.clone()
    }
}

fn spawn_pi_transport(
    endpoint: &AgentEndpoint,
    launch: &AgentLaunch,
    input_tx: &Sender<SessionInput>,
    transport_id: u64,
) -> Result<Transport> {
    let mut command = match endpoint {
        AgentEndpoint::Local => {
            let env = crate::process::shell_environment();
            let mut cmd = crate::process::background_with_env(
                &launch.profile.command,
                env.as_deref(),
                Some(&launch.profile.env),
            );
            cmd.args(super::launch_args(launch));
            cmd.current_dir(&launch.cwd);
            cmd
        }
        AgentEndpoint::Remote(ssh) => ssh.agent_command(launch)?,
    };

    let (transport_tx, transport_rx) = mpsc::channel::<TransportEvent>();
    let transport = Transport::start(&mut command, transport_tx)
        .with_context(|| format!("Could not start agent profile '{}'", launch.profile.id))?;

    let forward_tx = input_tx.clone();
    thread::Builder::new()
        .name("pi-transport-bridge".into())
        .spawn(move || {
            while let Ok(event) = transport_rx.recv() {
                if forward_tx
                    .send(SessionInput::Transport {
                        transport_id,
                        event,
                    })
                    .is_err()
                {
                    break;
                }
            }
        })?;

    Ok(transport)
}

fn is_pi_missing_session_error(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    lower.contains("enoent")
        || lower.contains("no such file")
        || lower.contains("not found")
        || lower.contains("does not exist")
        || lower.contains("cannot find")
}

pub(crate) fn resolve_repo_root(endpoint: &AgentEndpoint, launch: &AgentLaunch) -> PathBuf {
    match endpoint {
        AgentEndpoint::Local => launch.repository.clone(),
        AgentEndpoint::Remote(_ssh) => crate::remote::SshTarget::parse(&launch.repository)
            .ok()
            .flatten()
            .map_or_else(|| launch.repository.clone(), |target| target.path),
    }
}

struct PiSession {
    transport: Transport,
    transport_id: u64,
    events: async_channel::Sender<AgentEvent>,
    repo_root: PathBuf,
    initial_fallback: Option<(AgentEndpoint, AgentLaunch, Sender<SessionInput>)>,
    pending: HashMap<String, PendingKind>,
    next_request_id: u64,
    next_message_seq: u64,
    startup: Option<StartupAccumulator>,
    startup_refresh_in_flight: bool,
    is_streaming: bool,
    is_compacting: bool,
    turn_started_at: Option<Instant>,
    streaming_assistant: Option<StreamingAssistant>,
    pending_non_assistant_ids: VecDeque<(String, String)>,
    pending_ui_requests: HashSet<String>,
}

impl PiSession {
    fn new(
        transport: Transport,
        transport_id: u64,
        events: async_channel::Sender<AgentEvent>,
        repo_root: PathBuf,
        initial_fallback: Option<(AgentEndpoint, AgentLaunch, Sender<SessionInput>)>,
    ) -> Self {
        Self {
            transport,
            transport_id,
            events,
            repo_root,
            initial_fallback,
            pending: HashMap::new(),
            next_request_id: 1,
            next_message_seq: 1,
            startup: Some(StartupAccumulator {
                remaining: STARTUP_COMMANDS,
                ..Default::default()
            }),
            startup_refresh_in_flight: true,
            is_streaming: false,
            is_compacting: false,
            turn_started_at: None,
            streaming_assistant: None,
            pending_non_assistant_ids: VecDeque::new(),
            pending_ui_requests: HashSet::new(),
        }
    }

    fn try_initial_missing_session_fallback(&mut self, detail: &str) -> bool {
        if self.startup.is_none() || !is_pi_missing_session_error(detail) {
            return false;
        }
        let Some((endpoint, fallback_launch, input_tx)) = self.initial_fallback.take() else {
            return false;
        };
        let next_transport_id = self.transport_id + 1;
        let Ok(new_transport) =
            spawn_pi_transport(&endpoint, &fallback_launch, &input_tx, next_transport_id)
        else {
            return false;
        };

        self.transport = new_transport;
        self.transport_id = next_transport_id;
        self.pending.clear();
        self.startup = Some(StartupAccumulator {
            remaining: STARTUP_COMMANDS,
            ..Default::default()
        });
        self.startup_refresh_in_flight = true;
        self.is_streaming = false;
        self.is_compacting = false;
        self.turn_started_at = None;
        self.streaming_assistant = None;
        self.pending_non_assistant_ids.clear();
        self.pending_ui_requests.clear();
        self.emit(AgentEvent::Notification {
            message: "Previous session was not found; started a new session.".into(),
            level: NotifyLevel::Info,
        });
        self.send_startup_handshake();
        true
    }

    fn run(&mut self, inputs: mpsc::Receiver<SessionInput>) {
        self.send_startup_handshake();

        while let Ok(input) = inputs.recv() {
            match input {
                SessionInput::Command(command) => {
                    if matches!(command, AgentCommand::Shutdown) {
                        self.transport.close_stdin();
                        break;
                    }
                    self.handle_command(command);
                }
                SessionInput::Transport {
                    transport_id,
                    event: TransportEvent::Line(line),
                } => {
                    if transport_id != self.transport_id {
                        continue;
                    }
                    self.handle_line(&line);
                }
                SessionInput::Transport {
                    transport_id,
                    event: TransportEvent::Disconnected(error),
                } => {
                    if transport_id != self.transport_id {
                        continue;
                    }
                    let stderr_tail = self.transport.stderr_tail();
                    if let Some(error) = error {
                        let detail = if stderr_tail.is_empty() {
                            error
                        } else {
                            format!("{error}\n{stderr_tail}")
                        };
                        if self.try_initial_missing_session_fallback(&detail) {
                            continue;
                        }
                        self.emit(AgentEvent::RunStateChanged(AgentRunState::Failed(
                            detail.clone(),
                        )));
                        self.emit(AgentEvent::Error(detail));
                    } else {
                        if !stderr_tail.is_empty()
                            && self.try_initial_missing_session_fallback(&stderr_tail)
                        {
                            continue;
                        }
                        self.emit(AgentEvent::RunStateChanged(AgentRunState::Closed));
                    }
                    self.emit(AgentEvent::Exited { stderr_tail });
                    return;
                }
                SessionInput::Stop => {
                    self.transport.close_stdin();
                    return;
                }
            }
        }
    }

    fn emit(&self, event: AgentEvent) {
        _ = self.events.send_blocking(event);
    }

    fn next_req_id(&mut self) -> String {
        let id = format!("req-{}", self.next_request_id);
        self.next_request_id += 1;
        id
    }

    fn next_msg_id(&mut self) -> String {
        let id = format!("msg-{}", self.next_message_seq);
        self.next_message_seq += 1;
        id
    }

    fn send_rpc(&mut self, kind: PendingKind, mut payload: Value) {
        let id = self.next_req_id();
        if let Some(object) = payload.as_object_mut() {
            object.insert("id".into(), Value::String(id.clone()));
        }
        self.pending.insert(id.clone(), kind);
        match serde_json::to_string(&payload) {
            Ok(encoded) => {
                if let Err(error) = self.transport.send(encoded) {
                    self.pending.remove(&id);
                    self.emit(AgentEvent::Error(format!("{error:#}")));
                }
            }
            Err(error) => {
                self.pending.remove(&id);
                self.emit(AgentEvent::Error(format!(
                    "Failed to encode Pi command: {error}"
                )));
            }
        }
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
                    "Failed to encode Pi payload: {error}"
                )));
            }
        }
    }

    fn send_startup_handshake(&mut self) {
        self.send_rpc(PendingKind::StartupState, json!({ "type": "get_state" }));
        self.send_rpc(
            PendingKind::StartupMessages,
            json!({ "type": "get_messages" }),
        );
        self.send_rpc(
            PendingKind::StartupModels,
            json!({ "type": "get_available_models" }),
        );
        self.send_rpc(
            PendingKind::StartupThinkingLevels,
            json!({ "type": "get_available_thinking_levels" }),
        );
        self.send_rpc(
            PendingKind::StartupStats,
            json!({ "type": "get_session_stats" }),
        );
    }

    fn handle_command(&mut self, command: AgentCommand) {
        match command {
            AgentCommand::Prompt {
                text,
                delivery,
                images,
            } => {
                let mut payload = serde_json::Map::new();
                payload.insert("type".into(), json!("prompt"));
                payload.insert("message".into(), json!(text));
                if !images.is_empty() {
                    let encoded_images: Vec<Value> = images
                        .into_iter()
                        .map(|img| {
                            json!({
                                "type": "image",
                                "data": img.data,
                                "mimeType": img.mime_type,
                            })
                        })
                        .collect();
                    payload.insert("images".into(), Value::Array(encoded_images));
                }
                match delivery {
                    DeliveryMode::Steer => {
                        payload.insert("streamingBehavior".into(), json!("steer"));
                    }
                    DeliveryMode::FollowUp => {
                        payload.insert("streamingBehavior".into(), json!("followUp"));
                    }
                    DeliveryMode::Normal => {
                        if self.is_streaming && !text.trim_start().starts_with('/') {
                            payload.insert("streamingBehavior".into(), json!("steer"));
                        }
                    }
                }
                self.send_rpc(
                    PendingKind::Prompt { message: text },
                    Value::Object(payload),
                );
            }
            AgentCommand::Abort => {
                self.cancel_pending_ui_requests();
                self.send_rpc(
                    PendingKind::ClearQueueForAbort,
                    json!({ "type": "clear_queue" }),
                );
            }
            AgentCommand::ClearQueue => {
                self.send_rpc(PendingKind::ClearQueue, json!({ "type": "clear_queue" }));
            }
            AgentCommand::SwitchSession { path } => {
                self.cancel_pending_ui_requests();
                self.send_rpc(
                    PendingKind::SwitchSession,
                    json!({
                        "type": "switch_session",
                        "sessionPath": path,
                    }),
                );
            }
            AgentCommand::NewSession => {
                self.cancel_pending_ui_requests();
                self.send_rpc(PendingKind::NewSession, json!({ "type": "new_session" }));
            }
            AgentCommand::SetModel { provider, model_id } => {
                self.send_rpc(
                    PendingKind::SetModel,
                    json!({
                        "type": "set_model",
                        "provider": provider,
                        "modelId": model_id,
                    }),
                );
            }
            AgentCommand::SetThinkingLevel { level } => {
                self.send_rpc(
                    PendingKind::SetThinkingLevel {
                        level: level.clone(),
                    },
                    json!({
                        "type": "set_thinking_level",
                        "level": level,
                    }),
                );
            }
            AgentCommand::RespondInteraction(response) => {
                let id = match &response {
                    InteractionResponse::Value { id, .. }
                    | InteractionResponse::Confirm { id, .. }
                    | InteractionResponse::Cancel { id }
                    | InteractionResponse::FormAccept { id, .. }
                    | InteractionResponse::FormDecline { id } => id.as_str(),
                };
                self.pending_ui_requests.remove(id);
                let payload = match response {
                    InteractionResponse::Value { id, value } => json!({
                        "type": "extension_ui_response",
                        "id": id,
                        "value": value,
                    }),
                    InteractionResponse::Confirm { id, confirmed } => json!({
                        "type": "extension_ui_response",
                        "id": id,
                        "confirmed": confirmed,
                    }),
                    InteractionResponse::Cancel { id }
                    | InteractionResponse::FormAccept { id, .. }
                    | InteractionResponse::FormDecline { id } => json!({
                        "type": "extension_ui_response",
                        "id": id,
                        "cancelled": true,
                    }),
                };
                self.send_raw_json(payload);
            }
            AgentCommand::Compact {
                custom_instructions,
            } => {
                let mut payload = serde_json::Map::new();
                payload.insert("type".into(), json!("compact"));
                if let Some(instructions) = custom_instructions {
                    payload.insert("customInstructions".into(), json!(instructions));
                }
                self.send_rpc(PendingKind::Compact, Value::Object(payload));
            }
            AgentCommand::SetAutoCompaction { enabled } => {
                self.send_rpc(
                    PendingKind::Generic {
                        command: "set_auto_compaction",
                    },
                    json!({
                        "type": "set_auto_compaction",
                        "enabled": enabled,
                    }),
                );
            }
            AgentCommand::SetAutoRetry { enabled } => {
                self.send_rpc(
                    PendingKind::Generic {
                        command: "set_auto_retry",
                    },
                    json!({
                        "type": "set_auto_retry",
                        "enabled": enabled,
                    }),
                );
            }
            AgentCommand::AbortRetry => {
                self.send_rpc(
                    PendingKind::Generic {
                        command: "abort_retry",
                    },
                    json!({ "type": "abort_retry" }),
                );
            }
            AgentCommand::SetSessionName { name } => {
                self.send_rpc(
                    PendingKind::Generic {
                        command: "set_session_name",
                    },
                    json!({
                        "type": "set_session_name",
                        "name": name,
                    }),
                );
            }
            AgentCommand::Fork { entry_id } => {
                self.send_rpc(
                    PendingKind::Fork,
                    json!({
                        "type": "fork",
                        "entryId": entry_id,
                    }),
                );
            }
            AgentCommand::RefreshState => {
                if self.startup_refresh_in_flight {
                    return;
                }
                self.send_rpc(PendingKind::RefreshState, json!({ "type": "get_state" }));
                self.send_rpc(
                    PendingKind::RefreshMessages,
                    json!({ "type": "get_messages" }),
                );
                self.send_rpc(
                    PendingKind::RefreshModels,
                    json!({ "type": "get_available_models" }),
                );
                self.send_rpc(
                    PendingKind::RefreshThinkingLevels,
                    json!({ "type": "get_available_thinking_levels" }),
                );
                self.send_rpc(
                    PendingKind::RefreshStats,
                    json!({ "type": "get_session_stats" }),
                );
                self.send_rpc(
                    PendingKind::ForkMessages,
                    json!({ "type": "get_fork_messages" }),
                );
            }
            AgentCommand::ListSessions
            | AgentCommand::ListSessionsMore { .. }
            | AgentCommand::DeleteSession { .. }
            | AgentCommand::CloseSession { .. }
            | AgentCommand::ReadSession { .. }
            | AgentCommand::CancelSubagent { .. }
            | AgentCommand::PromptSubagent { .. }
            | AgentCommand::SetMode { .. }
            | AgentCommand::SetConfigOption { .. }
            | AgentCommand::ForkSession
            | AgentCommand::Shutdown => {}
        }
    }

    fn handle_line(&mut self, line: &str) {
        let record: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(error) => {
                self.emit(AgentEvent::Error(format!(
                    "Invalid JSON from Pi RPC stdout: {error}"
                )));
                return;
            }
        };

        let Some(record_type) = record.get("type").and_then(Value::as_str) else {
            return;
        };

        match record_type {
            "response" => self.handle_response(&record),
            "agent_start" => {
                self.is_streaming = true;
                self.turn_started_at = Some(Instant::now());
                self.emit(AgentEvent::RunStateChanged(AgentRunState::Streaming));
            }
            "agent_end" => {
                let will_retry = record
                    .get("willRetry")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if !will_retry {
                    self.flush_unfinished_streaming_assistant(false);
                }
            }
            "agent_settled" => {
                self.is_streaming = false;
                let aborted = record
                    .get("aborted")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.flush_unfinished_streaming_assistant(aborted);
                self.turn_started_at = None;
                self.emit(AgentEvent::AgentSettled { aborted });
                self.emit(AgentEvent::RunStateChanged(AgentRunState::Idle));
                self.send_rpc(
                    PendingKind::ForkMessages,
                    json!({ "type": "get_fork_messages" }),
                );
            }
            "message_start" => self.handle_message_start(&record),
            "message_update" => self.handle_message_update(&record),
            "message_end" => self.handle_message_end(&record),
            "tool_execution_start" => self.handle_tool_start(&record),
            "tool_execution_update" => self.handle_tool_update(&record),
            "tool_execution_end" => self.handle_tool_end(&record),
            "queue_update" => {
                let steering = string_array(record.get("steering"));
                let follow_up = string_array(record.get("followUp"));
                self.emit(AgentEvent::QueueUpdated {
                    steering,
                    follow_up,
                });
            }
            "session_info_changed" => {
                let name = record
                    .get("name")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                self.emit(AgentEvent::SessionInfoChanged {
                    name,
                    session_id: None,
                    session_file: None,
                });
            }
            "thinking_level_changed" => {
                if let Some(level) = record.get("level").and_then(Value::as_str) {
                    self.emit(AgentEvent::ThinkingLevelChanged {
                        level: Some(level.to_owned()),
                    });
                }
            }
            "compaction_start" => {
                self.is_compacting = true;
                let reason = record
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("manual")
                    .to_owned();
                self.emit(AgentEvent::RunStateChanged(AgentRunState::Compacting));
                self.emit(AgentEvent::CompactionStarted { reason });
            }
            "compaction_end" => {
                self.is_compacting = false;
                let reason = record
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("manual")
                    .to_owned();
                let summary = record
                    .get("result")
                    .and_then(|res| res.get("summary"))
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                let aborted = record
                    .get("aborted")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let will_retry = record
                    .get("willRetry")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let error_message = record
                    .get("errorMessage")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                self.emit(AgentEvent::CompactionEnded {
                    reason,
                    summary,
                    aborted,
                    will_retry,
                    error_message,
                });
                if !will_retry {
                    let next_state = if self.is_streaming {
                        AgentRunState::Streaming
                    } else {
                        AgentRunState::Idle
                    };
                    self.emit(AgentEvent::RunStateChanged(next_state));
                    self.send_rpc(
                        PendingKind::RefreshStats,
                        json!({ "type": "get_session_stats" }),
                    );
                }
            }
            "auto_retry_start" => {
                let attempt = record.get("attempt").and_then(Value::as_u64).unwrap_or(1) as u32;
                let max_attempts = record
                    .get("maxAttempts")
                    .and_then(Value::as_u64)
                    .unwrap_or(1) as u32;
                let delay_ms = record.get("delayMs").and_then(Value::as_u64).unwrap_or(0);
                let error_message = record
                    .get("errorMessage")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                self.emit(AgentEvent::RunStateChanged(AgentRunState::Retrying {
                    attempt,
                    max_attempts,
                    delay_ms,
                    error_message: error_message.clone(),
                }));
                self.emit(AgentEvent::AutoRetryStarted {
                    attempt,
                    max_attempts,
                    delay_ms,
                    error_message,
                });
            }
            "auto_retry_end" => {
                let success = record
                    .get("success")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let attempt = record.get("attempt").and_then(Value::as_u64).unwrap_or(0) as u32;
                let final_error = record
                    .get("finalError")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                self.emit(AgentEvent::AutoRetryEnded {
                    success,
                    attempt,
                    final_error,
                });
            }
            "extension_ui_request" => self.handle_extension_ui_request(&record),
            "extension_error" => {
                let error = record
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("Extension error");
                self.emit(AgentEvent::Error(error.to_owned()));
            }
            _ => {}
        }
    }

    fn handle_response(&mut self, record: &Value) {
        let success = record
            .get("success")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let id = record.get("id").and_then(Value::as_str);
        let Some(kind) = id.and_then(|id| self.pending.remove(id)) else {
            if !success && let Some(error) = record.get("error").and_then(Value::as_str) {
                self.emit(AgentEvent::Error(error.to_owned()));
            }
            return;
        };

        let data = record.get("data");
        let error = record
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("Pi RPC command failed");

        match kind {
            PendingKind::StartupState => {
                if !success && self.try_initial_missing_session_fallback(error) {
                    return;
                }
                let snapshot = if success {
                    data.map(parse_state_snapshot).unwrap_or_default()
                } else {
                    self.emit(AgentEvent::Error(error.to_owned()));
                    AgentSessionSnapshot::default()
                };
                self.is_streaming = snapshot.is_streaming;
                self.is_compacting = snapshot.is_compacting;
                if let Some(startup) = &mut self.startup {
                    startup.state = Some(snapshot);
                    startup.remaining = startup.remaining.saturating_sub(1);
                }
                self.maybe_finish_startup();
            }
            PendingKind::StartupMessages => {
                let messages = if success {
                    data.map(|d| self.parse_messages_response(d))
                        .unwrap_or_default()
                } else {
                    self.emit(AgentEvent::Error(error.to_owned()));
                    Vec::new()
                };
                if let Some(startup) = &mut self.startup {
                    startup.messages = Some(messages);
                    startup.remaining = startup.remaining.saturating_sub(1);
                }
                self.maybe_finish_startup();
            }
            PendingKind::StartupModels => {
                let models = if success {
                    data.map(parse_models_response).unwrap_or_default()
                } else {
                    Vec::new()
                };
                if let Some(startup) = &mut self.startup {
                    startup.models = Some(models);
                    startup.remaining = startup.remaining.saturating_sub(1);
                }
                self.maybe_finish_startup();
            }
            PendingKind::StartupThinkingLevels => {
                let levels = if success {
                    data.map(|d| string_array(d.get("levels")))
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                if let Some(startup) = &mut self.startup {
                    startup.thinking_levels = Some(levels);
                    startup.remaining = startup.remaining.saturating_sub(1);
                }
                self.maybe_finish_startup();
            }
            PendingKind::StartupStats => {
                let usage = if success {
                    data.and_then(parse_session_stats_usage)
                } else {
                    None
                };
                if let Some(startup) = &mut self.startup {
                    startup.usage = usage;
                    startup.remaining = startup.remaining.saturating_sub(1);
                }
                self.maybe_finish_startup();
            }
            PendingKind::RefreshState => {
                if !success {
                    self.emit(AgentEvent::Error(error.to_owned()));
                    return;
                }
                if let Some(data) = data {
                    let snapshot = parse_state_snapshot(data);
                    self.is_streaming = snapshot.is_streaming;
                    self.is_compacting = snapshot.is_compacting;
                    self.emit(AgentEvent::SessionInfoChanged {
                        name: snapshot.session_name,
                        session_id: snapshot.session_id,
                        session_file: snapshot.session_file,
                    });
                    self.emit(AgentEvent::ModelChanged {
                        model: snapshot.model,
                    });
                    self.emit(AgentEvent::ThinkingLevelChanged {
                        level: snapshot.thinking_level,
                    });
                    self.emit(AgentEvent::RunStateChanged(run_state_from_flags(
                        snapshot.is_streaming,
                        snapshot.is_compacting,
                    )));
                }
            }
            PendingKind::RefreshMessages => {
                if !success {
                    self.emit(AgentEvent::Error(error.to_owned()));
                    return;
                }
                if let Some(data) = data {
                    let mut messages = self.parse_messages_response(data);
                    if self.is_streaming
                        && let Some(streaming) = &self.streaming_assistant
                    {
                        match messages.last_mut() {
                            Some(TranscriptItem::Assistant {
                                id,
                                blocks,
                                usage,
                                streaming: item_streaming,
                                ..
                            }) => {
                                *id = streaming.id.clone();
                                *item_streaming = true;
                                if blocks.is_empty() && !streaming.blocks.is_empty() {
                                    *blocks = streaming.blocks.clone();
                                }
                                if usage.is_none() {
                                    *usage = streaming.usage.clone();
                                }
                            }
                            _ => {
                                messages.push(TranscriptItem::Assistant {
                                    id: streaming.id.clone(),
                                    blocks: streaming.blocks.clone(),
                                    model: None,
                                    provider: None,
                                    usage: streaming.usage.clone(),
                                    stop_reason: None,
                                    error_message: None,
                                    streaming: true,
                                    timestamp_ms: None,
                                    duration_ms: None,
                                });
                            }
                        }
                    }
                    self.emit(AgentEvent::TranscriptReplaced(messages));
                }
            }
            PendingKind::RefreshModels => {
                if success && let Some(data) = data {
                    let models = parse_models_response(data);
                    self.emit(AgentEvent::ModelsUpdated(models));
                }
            }
            PendingKind::RefreshThinkingLevels => {
                if success && let Some(data) = data {
                    let levels = string_array(data.get("levels"));
                    self.emit(AgentEvent::ThinkingLevelsUpdated(levels));
                }
            }
            PendingKind::RefreshStats => {
                if success && let Some(usage) = data.and_then(parse_session_stats_usage) {
                    self.emit(AgentEvent::UsageUpdated(usage));
                }
            }
            PendingKind::Prompt { message } => {
                if !success {
                    self.emit(AgentEvent::PromptRejected {
                        message,
                        error: error.to_owned(),
                    });
                    self.emit(AgentEvent::Error(error.to_owned()));
                    return;
                }
                let disposition = data
                    .and_then(|d| d.get("disposition"))
                    .and_then(Value::as_str);
                match disposition {
                    Some("handled") => {
                        self.emit(AgentEvent::PromptHandled { message });
                    }
                    Some("started") => {
                        self.is_streaming = true;
                        self.emit(AgentEvent::RunStateChanged(AgentRunState::Streaming));
                    }
                    _ => {}
                }
            }
            PendingKind::ClearQueue => {
                if success {
                    let (steering, follow_up) = data
                        .map(|d| {
                            (
                                string_array(d.get("steering")),
                                string_array(d.get("followUp")),
                            )
                        })
                        .unwrap_or_default();
                    self.emit(AgentEvent::QueueClearedRestored {
                        steering,
                        follow_up,
                    });
                } else {
                    self.emit(AgentEvent::Error(error.to_owned()));
                }
            }
            PendingKind::ClearQueueForAbort => {
                if success && let Some(data) = data {
                    let steering = string_array(data.get("steering"));
                    let follow_up = string_array(data.get("followUp"));
                    if !steering.is_empty() || !follow_up.is_empty() {
                        self.emit(AgentEvent::QueueClearedRestored {
                            steering,
                            follow_up,
                        });
                    }
                }
                self.send_rpc(PendingKind::Abort, json!({ "type": "abort" }));
            }
            PendingKind::Abort => {
                if !success {
                    self.emit(AgentEvent::Error(error.to_owned()));
                }
            }
            PendingKind::SwitchSession => {
                if !success {
                    self.emit(AgentEvent::SwitchSessionAborted {
                        error: Some(error.to_owned()),
                    });
                    self.emit(AgentEvent::Error(error.to_owned()));
                    self.handle_command(AgentCommand::RefreshState);
                    return;
                }
                let cancelled = data
                    .and_then(|d| d.get("cancelled"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if cancelled {
                    self.emit(AgentEvent::SwitchSessionAborted { error: None });
                }
                self.handle_command(AgentCommand::RefreshState);
            }
            PendingKind::NewSession => {
                if !success {
                    self.emit(AgentEvent::RunStateChanged(AgentRunState::Failed(
                        error.to_owned(),
                    )));
                    self.emit(AgentEvent::Error(error.to_owned()));
                    return;
                }
                let cancelled = data
                    .and_then(|d| d.get("cancelled"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if !cancelled {
                    self.emit(AgentEvent::TranscriptReplaced(Vec::new()));
                }
                self.handle_command(AgentCommand::RefreshState);
            }
            PendingKind::SetModel => {
                if !success {
                    self.emit(AgentEvent::Error(error.to_owned()));
                    return;
                }
                let model = data.and_then(parse_model_info);
                self.emit(AgentEvent::ModelChanged { model });
                self.send_rpc(
                    PendingKind::RefreshThinkingLevels,
                    json!({ "type": "get_available_thinking_levels" }),
                );
            }
            PendingKind::SetThinkingLevel { level } => {
                if !success {
                    self.emit(AgentEvent::Error(error.to_owned()));
                    return;
                }
                self.emit(AgentEvent::ThinkingLevelChanged { level: Some(level) });
            }
            PendingKind::ForkMessages => {
                if success && let Some(data) = data {
                    let messages = parse_fork_messages_response(data);
                    self.emit(AgentEvent::ForkMessagesUpdated(messages));
                }
            }
            PendingKind::Fork => {
                if !success {
                    self.emit(AgentEvent::ForkFailed {
                        error: error.to_owned(),
                    });
                    self.emit(AgentEvent::Error(error.to_owned()));
                    return;
                }
                let cancelled = data
                    .and_then(|d| d.get("cancelled"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if cancelled {
                    self.emit(AgentEvent::ForkFailed {
                        error: String::new(),
                    });
                } else {
                    let restored_text = data
                        .and_then(|d| d.get("text").and_then(Value::as_str).or_else(|| d.as_str()))
                        .unwrap_or_default()
                        .to_owned();
                    self.emit(AgentEvent::Forked { restored_text });
                    self.handle_command(AgentCommand::RefreshState);
                }
            }
            PendingKind::Compact => {
                if !success {
                    self.emit(AgentEvent::Error(error.to_owned()));
                    if self.is_compacting {
                        self.is_compacting = false;
                        self.emit(AgentEvent::CompactionEnded {
                            reason: "manual".into(),
                            summary: None,
                            aborted: error.to_ascii_lowercase().contains("cancel"),
                            will_retry: false,
                            error_message: Some(error.to_owned()),
                        });
                        let next_state = if self.is_streaming {
                            AgentRunState::Streaming
                        } else {
                            AgentRunState::Idle
                        };
                        self.emit(AgentEvent::RunStateChanged(next_state));
                    }
                }
            }
            PendingKind::Generic { command } => {
                if !success {
                    self.emit(AgentEvent::Error(format!("{command}: {error}")));
                }
            }
            PendingKind::Commands => {
                if success && let Some(data) = data {
                    let commands = parse_commands_response(data);
                    self.emit(AgentEvent::AvailableCommandsUpdated(commands));
                }
            }
        }
    }

    fn maybe_finish_startup(&mut self) {
        let ready_to_emit = self
            .startup
            .as_ref()
            .is_some_and(|startup| startup.remaining == 0);
        if !ready_to_emit {
            return;
        }
        let startup = self.startup.take().unwrap();
        self.startup_refresh_in_flight = false;
        self.initial_fallback = None;
        let state = startup.state.unwrap_or_default();
        let run_state = run_state_from_flags(state.is_streaming, state.is_compacting);
        let usage = startup.usage;
        self.emit(AgentEvent::Ready {
            state,
            models: startup.models.unwrap_or_default(),
            thinking_levels: startup.thinking_levels.unwrap_or_default(),
            messages: startup.messages.unwrap_or_default(),
        });
        self.emit(AgentEvent::RunStateChanged(run_state));
        if let Some(usage) = usage {
            self.emit(AgentEvent::UsageUpdated(usage));
        }
        self.send_rpc(
            PendingKind::ForkMessages,
            json!({ "type": "get_fork_messages" }),
        );
        self.send_rpc(PendingKind::Commands, json!({ "type": "get_commands" }));
    }

    fn handle_message_start(&mut self, record: &Value) {
        let Some(message) = record.get("message") else {
            return;
        };
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        if role == "assistant" {
            let id = self.next_msg_id();
            let item = parse_agent_message(message, &id, true, &self.repo_root);
            if let Some(TranscriptItem::Assistant {
                ref blocks,
                ref usage,
                ..
            }) = item
            {
                self.streaming_assistant = Some(StreamingAssistant {
                    id: id.clone(),
                    blocks: blocks.clone(),
                    usage: usage.clone(),
                });
            }
            if let Some(item) = item {
                self.emit(AgentEvent::MessageStarted { item });
            }
        } else {
            let id = self.next_msg_id();
            if let Some(item) = parse_agent_message(message, &id, false, &self.repo_root) {
                self.pending_non_assistant_ids
                    .push_back((role.to_owned(), id));
                self.emit(AgentEvent::MessageStarted { item });
            }
        }
    }

    fn handle_message_update(&mut self, record: &Value) {
        let Some(event) = record.get("assistantMessageEvent") else {
            return;
        };
        let Some(event_type) = event.get("type").and_then(Value::as_str) else {
            return;
        };

        if self.streaming_assistant.is_none() {
            let id = self.next_msg_id();
            self.streaming_assistant = Some(StreamingAssistant {
                id,
                blocks: Vec::new(),
                usage: None,
            });
        }

        let usage_update = record.get("usage").and_then(parse_usage);
        let assistant = self.streaming_assistant.as_mut().unwrap();
        if let Some(usage) = usage_update {
            assistant.usage = Some(usage);
        }

        let content_index = event
            .get("contentIndex")
            .and_then(Value::as_u64)
            .map(|idx| idx as usize);

        match event_type {
            "text_start" => {
                if let Some(idx) = content_index {
                    ensure_block_slot(&mut assistant.blocks, idx, || AssistantBlock::Text {
                        text: String::new(),
                    });
                }
            }
            "text_delta" => {
                if let Some(idx) = content_index
                    && let Some(delta) = event.get("delta").and_then(Value::as_str)
                {
                    let slot =
                        ensure_block_slot(&mut assistant.blocks, idx, || AssistantBlock::Text {
                            text: String::new(),
                        });
                    if let AssistantBlock::Text { text } = slot {
                        text.push_str(delta);
                    }
                }
            }
            "text_end" => {
                if let Some(idx) = content_index
                    && let Some(content) = event.get("content").and_then(Value::as_str)
                {
                    let slot =
                        ensure_block_slot(&mut assistant.blocks, idx, || AssistantBlock::Text {
                            text: String::new(),
                        });
                    *slot = AssistantBlock::Text {
                        text: content.to_owned(),
                    };
                }
            }
            "thinking_start" => {
                if let Some(idx) = content_index {
                    ensure_block_slot(&mut assistant.blocks, idx, || AssistantBlock::Thinking {
                        thinking: String::new(),
                        redacted: false,
                    });
                }
            }
            "thinking_delta" => {
                if let Some(idx) = content_index
                    && let Some(delta) = event.get("delta").and_then(Value::as_str)
                {
                    let slot = ensure_block_slot(&mut assistant.blocks, idx, || {
                        AssistantBlock::Thinking {
                            thinking: String::new(),
                            redacted: false,
                        }
                    });
                    if let AssistantBlock::Thinking { thinking, .. } = slot {
                        thinking.push_str(delta);
                    }
                }
            }
            "thinking_end" => {
                if let Some(idx) = content_index
                    && let Some(content) = event.get("content").and_then(Value::as_str)
                {
                    let slot = ensure_block_slot(&mut assistant.blocks, idx, || {
                        AssistantBlock::Thinking {
                            thinking: String::new(),
                            redacted: false,
                        }
                    });
                    *slot = AssistantBlock::Thinking {
                        thinking: content.to_owned(),
                        redacted: false,
                    };
                }
            }
            "toolcall_start" => {
                if let Some(idx) = content_index {
                    let id = event
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let name = event
                        .get("toolName")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let slot = ensure_block_slot(&mut assistant.blocks, idx, || {
                        empty_tool_call_block(id.clone(), name.clone())
                    });
                    *slot = empty_tool_call_block(id, name);
                }
            }
            "toolcall_delta" => {
                if let Some(idx) = content_index
                    && let Some(delta) = event.get("delta").and_then(Value::as_str)
                {
                    let slot = ensure_block_slot(&mut assistant.blocks, idx, || {
                        empty_tool_call_block(String::new(), String::new())
                    });
                    if let AssistantBlock::ToolCall { arguments_raw, .. } = slot {
                        arguments_raw.push_str(delta);
                    }
                }
            }
            "toolcall_end" => {
                if let Some(idx) = content_index
                    && let Some(tool_call) = event.get("toolCall")
                {
                    let id = tool_call
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let name = tool_call
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let arguments = tool_call.get("arguments").cloned().unwrap_or(Value::Null);
                    let arguments_raw = serde_json::to_string(&arguments).unwrap_or_default();
                    let repo_paths = extract_repo_paths(&arguments, &self.repo_root);
                    let slot = ensure_block_slot(&mut assistant.blocks, idx, || {
                        empty_tool_call_block(id.clone(), name.clone())
                    });
                    *slot = AssistantBlock::ToolCall {
                        id,
                        name,
                        arguments,
                        arguments_raw,
                        status: ToolCallStatus::StreamingArgs,
                        partial_output: None,
                        output: None,
                        is_error: false,
                        duration_ms: None,
                        repo_paths,
                    };
                }
            }
            _ => {}
        }

        let event = AgentEvent::MessageUpdated {
            id: assistant.id.clone(),
            blocks: assistant.blocks.clone(),
            usage: assistant.usage.clone(),
        };
        self.emit(event);
    }

    fn flush_unfinished_streaming_assistant(&mut self, aborted: bool) {
        let Some(mut assistant) = self.streaming_assistant.take() else {
            return;
        };
        settle_unfinished_tool_calls(&mut assistant.blocks, aborted);
        self.emit(AgentEvent::MessageUpdated {
            id: assistant.id.clone(),
            blocks: assistant.blocks.clone(),
            usage: assistant.usage.clone(),
        });
        self.emit(AgentEvent::MessageEnded {
            item: TranscriptItem::Assistant {
                id: assistant.id,
                blocks: assistant.blocks,
                model: None,
                provider: None,
                usage: assistant.usage,
                stop_reason: aborted.then(|| "aborted".to_owned()),
                error_message: None,
                streaming: false,
                timestamp_ms: None,
                duration_ms: self
                    .turn_started_at
                    .map(|started| started.elapsed().as_millis() as u64),
            },
        });
    }

    fn handle_message_end(&mut self, record: &Value) {
        let Some(message) = record.get("message") else {
            return;
        };
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        let prev_streaming = if role == "assistant" {
            self.streaming_assistant.take()
        } else {
            None
        };
        let id = prev_streaming
            .as_ref()
            .map(|assistant| assistant.id.clone())
            .unwrap_or_else(|| {
                if role != "assistant"
                    && let Some(pos) = self
                        .pending_non_assistant_ids
                        .iter()
                        .position(|(pending_role, _)| pending_role == role)
                {
                    self.pending_non_assistant_ids.remove(pos).unwrap().1
                } else {
                    self.next_msg_id()
                }
            });
        if let Some(mut item) = parse_agent_message(message, &id, false, &self.repo_root) {
            if let TranscriptItem::Assistant {
                ref mut blocks,
                ref stop_reason,
                ref usage,
                ref mut duration_ms,
                ..
            } = item
            {
                if duration_ms.is_none() {
                    *duration_ms = self
                        .turn_started_at
                        .map(|started| started.elapsed().as_millis() as u64);
                }
                let aborted = matches!(
                    stop_reason.as_deref(),
                    Some("aborted" | "cancelled" | "error")
                );
                if let Some(prev) = prev_streaming {
                    for block in blocks.iter_mut() {
                        if let AssistantBlock::ToolCall {
                            id: call_id,
                            status,
                            partial_output,
                            output,
                            is_error,
                            duration_ms,
                            ..
                        } = block
                            && let Some(AssistantBlock::ToolCall {
                                status: prev_status,
                                partial_output: prev_partial,
                                output: prev_output,
                                is_error: prev_err,
                                duration_ms: prev_dur,
                                ..
                            }) = prev.blocks.iter().find(|b| {
                                matches!(b, AssistantBlock::ToolCall { id: prev_id, .. } if prev_id == call_id)
                            })
                        {
                            *status = *prev_status;
                            *partial_output = prev_partial.clone();
                            *output = prev_output.clone();
                            *is_error = *prev_err;
                            *duration_ms = *prev_dur;
                        }
                    }
                }
                settle_unfinished_tool_calls(blocks, aborted);
                if let Some(usage) = usage {
                    self.emit(AgentEvent::UsageUpdated(usage.clone()));
                }
            }
            self.emit(AgentEvent::MessageEnded { item });
        }
    }

    fn update_streaming_tool_call(
        &mut self,
        tool_call_id: &str,
        mut f: impl FnMut(&mut AssistantBlock),
    ) {
        let Some(assistant) = self.streaming_assistant.as_mut() else {
            return;
        };
        for block in &mut assistant.blocks {
            if let AssistantBlock::ToolCall { id, .. } = block
                && id == tool_call_id
            {
                f(block);
                return;
            }
        }
    }

    fn handle_tool_start(&mut self, record: &Value) {
        let tool_call_id = record
            .get("toolCallId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let tool_name = record
            .get("toolName")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let args = record.get("args").cloned().unwrap_or(Value::Null);
        let repo_paths = extract_repo_paths(&args, &self.repo_root);
        self.update_streaming_tool_call(&tool_call_id, |block| {
            if let AssistantBlock::ToolCall {
                arguments,
                status,
                repo_paths: existing_paths,
                ..
            } = block
            {
                *arguments = args.clone();
                *status = ToolCallStatus::Running;
                if !repo_paths.is_empty() {
                    *existing_paths = repo_paths.clone();
                }
            }
        });
        self.emit(AgentEvent::ToolExecutionStarted {
            tool_call_id,
            tool_name,
            args,
            repo_paths,
        });
    }

    fn handle_tool_update(&mut self, record: &Value) {
        let tool_call_id = record
            .get("toolCallId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let tool_name = record
            .get("toolName")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let partial_output = record
            .get("partialResult")
            .and_then(extract_tool_result_text);
        self.update_streaming_tool_call(&tool_call_id, |block| {
            if let AssistantBlock::ToolCall {
                status,
                partial_output: existing_partial,
                ..
            } = block
            {
                *status = ToolCallStatus::Running;
                *existing_partial = partial_output.clone();
            }
        });
        self.emit(AgentEvent::ToolExecutionUpdated {
            tool_call_id,
            tool_name,
            partial_output,
        });
    }

    fn handle_tool_end(&mut self, record: &Value) {
        let tool_call_id = record
            .get("toolCallId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let tool_name = record
            .get("toolName")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let output = record.get("result").and_then(extract_tool_result_text);
        let is_error = record
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let duration_ms = record.get("durationMs").and_then(Value::as_u64);
        self.update_streaming_tool_call(&tool_call_id, |block| {
            if let AssistantBlock::ToolCall {
                status,
                output: existing_output,
                is_error: existing_err,
                duration_ms: existing_dur,
                ..
            } = block
            {
                *status = if is_error {
                    ToolCallStatus::Error
                } else {
                    ToolCallStatus::Completed
                };
                *existing_output = output.clone();
                *existing_err = is_error;
                *existing_dur = duration_ms;
            }
        });
        self.emit(AgentEvent::ToolExecutionEnded {
            tool_call_id,
            tool_name,
            output,
            is_error,
            duration_ms,
        });
    }

    fn cancel_pending_ui_requests(&mut self) {
        let ids: Vec<String> = self.pending_ui_requests.drain().collect();
        for id in ids {
            self.send_raw_json(json!({
                "type": "extension_ui_response",
                "id": id,
                "cancelled": true,
            }));
        }
    }

    fn handle_extension_ui_request(&mut self, record: &Value) {
        let id = record
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let Some(method) = record.get("method").and_then(Value::as_str) else {
            return;
        };
        let timeout_ms = record.get("timeout").and_then(Value::as_u64);

        match method {
            "select" => {
                if !id.is_empty() {
                    self.pending_ui_requests.insert(id.clone());
                }
                let title = record
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let options = string_array(record.get("options"));
                self.emit(AgentEvent::InteractionRequested(
                    InteractionRequest::Select {
                        id,
                        title,
                        options,
                        timeout_ms,
                    },
                ));
            }
            "confirm" => {
                if !id.is_empty() {
                    self.pending_ui_requests.insert(id.clone());
                }
                let title = record
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let message = record
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                self.emit(AgentEvent::InteractionRequested(
                    InteractionRequest::Confirm {
                        id,
                        title,
                        message,
                        timeout_ms,
                    },
                ));
            }
            "input" => {
                if !id.is_empty() {
                    self.pending_ui_requests.insert(id.clone());
                }
                let title = record
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let placeholder = record
                    .get("placeholder")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                self.emit(AgentEvent::InteractionRequested(
                    InteractionRequest::Input {
                        id,
                        title,
                        placeholder,
                        timeout_ms,
                    },
                ));
            }
            "editor" => {
                if !id.is_empty() {
                    self.pending_ui_requests.insert(id.clone());
                }
                let title = record
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let prefill = record
                    .get("prefill")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                self.emit(AgentEvent::InteractionRequested(
                    InteractionRequest::Editor {
                        id,
                        title,
                        prefill,
                        timeout_ms,
                    },
                ));
            }
            "notify" => {
                let message = record
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let level = match record.get("notifyType").and_then(Value::as_str) {
                    Some("warning") => NotifyLevel::Warning,
                    Some("error") => NotifyLevel::Error,
                    _ => NotifyLevel::Info,
                };
                self.emit(AgentEvent::Notification { message, level });
            }
            "setStatus" => {
                let key = record
                    .get("statusKey")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let text = record
                    .get("statusText")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                self.emit(AgentEvent::StatusUpdated(ExtensionStatus { key, text }));
            }
            "setWidget" => {
                let key = record
                    .get("widgetKey")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let widget = record
                    .get("widgetLines")
                    .and_then(Value::as_array)
                    .map(|lines| {
                        let lines = lines
                            .iter()
                            .filter_map(Value::as_str)
                            .map(ToOwned::to_owned)
                            .collect();
                        let placement = match record.get("widgetPlacement").and_then(Value::as_str)
                        {
                            Some("belowEditor") => WidgetPlacement::BelowEditor,
                            _ => WidgetPlacement::AboveEditor,
                        };
                        ExtensionWidget {
                            key: key.clone(),
                            lines,
                            placement,
                        }
                    });
                self.emit(AgentEvent::WidgetUpdated { key, widget });
            }
            "setTitle" => {
                if let Some(title) = record.get("title").and_then(Value::as_str) {
                    self.emit(AgentEvent::TitleChanged(title.to_owned()));
                }
            }
            "set_editor_text" => {
                if let Some(text) = record.get("text").and_then(Value::as_str) {
                    self.emit(AgentEvent::EditorTextRequested(text.to_owned()));
                }
            }
            _ => {}
        }
    }

    fn parse_messages_response(&mut self, data: &Value) -> Vec<TranscriptItem> {
        let Some(messages) = data.get("messages").and_then(Value::as_array) else {
            return Vec::new();
        };
        let mut items = Vec::new();
        for message in messages {
            if message.get("role").and_then(Value::as_str) == Some("toolResult") {
                apply_tool_result_to_items(&mut items, message);
                continue;
            }
            let id = self.next_msg_id();
            if let Some(item) = parse_agent_message(message, &id, false, &self.repo_root) {
                items.push(item);
            }
        }
        items
    }
}

fn run_state_from_flags(is_streaming: bool, is_compacting: bool) -> AgentRunState {
    if is_compacting {
        AgentRunState::Compacting
    } else if is_streaming {
        AgentRunState::Streaming
    } else {
        AgentRunState::Idle
    }
}

fn ensure_block_slot<F>(
    blocks: &mut Vec<AssistantBlock>,
    index: usize,
    make_default: F,
) -> &mut AssistantBlock
where
    F: Fn() -> AssistantBlock,
{
    while blocks.len() <= index {
        blocks.push(make_default());
    }
    &mut blocks[index]
}

fn empty_tool_call_block(id: String, name: String) -> AssistantBlock {
    AssistantBlock::ToolCall {
        id,
        name,
        arguments: Value::Null,
        arguments_raw: String::new(),
        status: ToolCallStatus::StreamingArgs,
        partial_output: None,
        output: None,
        is_error: false,
        duration_ms: None,
        repo_paths: Vec::new(),
    }
}

fn parse_state_snapshot(data: &Value) -> AgentSessionSnapshot {
    AgentSessionSnapshot {
        session_id: data
            .get("sessionId")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        session_file: data
            .get("sessionFile")
            .and_then(Value::as_str)
            .map(PathBuf::from),
        session_name: data
            .get("sessionName")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        model: data.get("model").and_then(parse_model_info),
        thinking_level: data
            .get("thinkingLevel")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        is_streaming: data
            .get("isStreaming")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        is_compacting: data
            .get("isCompacting")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        auto_compaction_enabled: data
            .get("autoCompactionEnabled")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        message_count: data
            .get("messageCount")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize,
        pending_message_count: data
            .get("pendingMessageCount")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize,
    }
}

fn parse_fork_messages_response(data: &Value) -> Vec<ForkMessage> {
    let Some(entries) = data
        .get("messages")
        .and_then(Value::as_array)
        .or_else(|| data.as_array())
    else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|entry| {
            let entry_id = entry.get("entryId").and_then(Value::as_str)?.trim();
            if entry_id.is_empty() {
                return None;
            }
            let text = entry
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            Some(ForkMessage {
                entry_id: entry_id.to_owned(),
                text,
            })
        })
        .collect()
}

fn apply_tool_result_to_items(items: &mut [TranscriptItem], message: &Value) {
    let Some(tool_call_id) = message
        .get("toolCallId")
        .or_else(|| message.get("tool_call_id"))
        .and_then(Value::as_str)
    else {
        return;
    };
    let output = extract_tool_result_text(message);
    let is_error = message
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    for item in items.iter_mut().rev() {
        let TranscriptItem::Assistant { blocks, .. } = item else {
            continue;
        };
        for block in blocks.iter_mut() {
            if let AssistantBlock::ToolCall {
                id,
                status,
                output: existing_output,
                is_error: existing_err,
                ..
            } = block
                && id == tool_call_id
            {
                *status = if is_error {
                    ToolCallStatus::Error
                } else {
                    ToolCallStatus::Completed
                };
                if output.is_some() {
                    *existing_output = output;
                }
                *existing_err = is_error;
                return;
            }
        }
    }
}

fn parse_commands_response(data: &Value) -> Vec<AgentCommandInfo> {
    let Some(commands) = data.get("commands").and_then(Value::as_array) else {
        return Vec::new();
    };
    commands
        .iter()
        .filter_map(|item| {
            let raw_name = item.get("name").and_then(Value::as_str)?.trim();
            let name = raw_name.strip_prefix('/').unwrap_or(raw_name).trim();
            if name.is_empty() {
                return None;
            }
            let source = item.get("source").and_then(Value::as_str).unwrap_or("");
            let is_skill = source == "skill" || name.starts_with("skill:");
            let description = item
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            Some(AgentCommandInfo {
                name: name.to_owned(),
                description,
                input_hint: None,
                is_skill,
            })
        })
        .collect()
}

fn parse_models_response(data: &Value) -> Vec<AgentModelInfo> {
    data.get("models")
        .and_then(Value::as_array)
        .map(|models| models.iter().filter_map(parse_model_info).collect())
        .unwrap_or_default()
}

fn parse_model_info(value: &Value) -> Option<AgentModelInfo> {
    let provider = value.get("provider")?.as_str()?.to_owned();
    let id = value.get("id")?.as_str()?.to_owned();
    Some(AgentModelInfo {
        provider,
        id,
        name: value
            .get("name")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        reasoning: value.get("reasoning").and_then(Value::as_bool),
        context_window: value.get("contextWindow").and_then(Value::as_u64),
    })
}

fn parse_usage(value: &Value) -> Option<AgentUsage> {
    if !value.is_object() {
        return None;
    }
    Some(AgentUsage {
        input: value.get("input").and_then(Value::as_u64).unwrap_or(0),
        output: value.get("output").and_then(Value::as_u64).unwrap_or(0),
        thought_tokens: 0,
        cache_read: value.get("cacheRead").and_then(Value::as_u64).unwrap_or(0),
        cache_write: value.get("cacheWrite").and_then(Value::as_u64).unwrap_or(0),
        total_tokens: value
            .get("totalTokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        cost_total: value
            .get("cost")
            .and_then(|cost| cost.get("total"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
        context_tokens: None,
        context_window: None,
        context_percent: None,
    })
}

fn parse_session_stats_usage(data: &Value) -> Option<AgentUsage> {
    let tokens = data.get("tokens")?;
    let context_usage = data.get("contextUsage");
    Some(AgentUsage {
        input: tokens.get("input").and_then(Value::as_u64).unwrap_or(0),
        output: tokens.get("output").and_then(Value::as_u64).unwrap_or(0),
        thought_tokens: 0,
        cache_read: tokens.get("cacheRead").and_then(Value::as_u64).unwrap_or(0),
        cache_write: tokens
            .get("cacheWrite")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        total_tokens: tokens.get("total").and_then(Value::as_u64).unwrap_or(0),
        cost_total: data.get("cost").and_then(Value::as_f64).unwrap_or(0.0),
        context_tokens: context_usage
            .and_then(|cu| cu.get("tokens"))
            .and_then(Value::as_u64),
        context_window: context_usage
            .and_then(|cu| cu.get("contextWindow"))
            .and_then(Value::as_u64),
        context_percent: context_usage
            .and_then(|cu| cu.get("percent"))
            .and_then(Value::as_f64),
    })
}

pub(crate) fn parse_agent_message(
    message: &Value,
    id: &str,
    streaming: bool,
    repo_root: &Path,
) -> Option<TranscriptItem> {
    let role = message.get("role")?.as_str()?;
    let timestamp_ms = message.get("timestamp").and_then(Value::as_u64);

    match role {
        "user" => {
            let text = extract_text_content(message.get("content")?);
            Some(TranscriptItem::User {
                id: id.to_owned(),
                text,
                timestamp_ms,
            })
        }
        "assistant" => {
            let mut blocks = Vec::new();
            if let Some(content) = message.get("content").and_then(Value::as_array) {
                for block in content {
                    match block.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            let text = block
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned();
                            blocks.push(AssistantBlock::Text { text });
                        }
                        Some("thinking") => {
                            let thinking = block
                                .get("thinking")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned();
                            let redacted = block
                                .get("redacted")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            blocks.push(AssistantBlock::Thinking { thinking, redacted });
                        }
                        Some("toolCall") => {
                            let tool_id = block
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned();
                            let name = block
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned();
                            let arguments = block.get("arguments").cloned().unwrap_or(Value::Null);
                            let arguments_raw =
                                serde_json::to_string(&arguments).unwrap_or_default();
                            let repo_paths = extract_repo_paths(&arguments, repo_root);
                            blocks.push(AssistantBlock::ToolCall {
                                id: tool_id,
                                name,
                                arguments,
                                arguments_raw,
                                status: if streaming {
                                    ToolCallStatus::Running
                                } else {
                                    ToolCallStatus::Completed
                                },
                                partial_output: None,
                                output: None,
                                is_error: false,
                                duration_ms: None,
                                repo_paths,
                            });
                        }
                        _ => {}
                    }
                }
            }
            Some(TranscriptItem::Assistant {
                id: id.to_owned(),
                blocks,
                model: message
                    .get("model")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                provider: message
                    .get("provider")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                usage: message.get("usage").and_then(parse_usage),
                stop_reason: message
                    .get("stopReason")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                error_message: message
                    .get("errorMessage")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                streaming,
                timestamp_ms,
                duration_ms: None,
            })
        }
        "compactionSummary" => Some(TranscriptItem::CompactionSummary {
            id: id.to_owned(),
            summary: message
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            tokens_before: message
                .get("tokensBefore")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            timestamp_ms,
        }),
        "branchSummary" => Some(TranscriptItem::BranchSummary {
            id: id.to_owned(),
            summary: message
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            timestamp_ms,
        }),
        "bashExecution" => Some(TranscriptItem::BashExecution {
            id: id.to_owned(),
            command: message
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            output: message
                .get("output")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            exit_code: message
                .get("exitCode")
                .and_then(Value::as_i64)
                .map(|code| code as i32),
            cancelled: message
                .get("cancelled")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            timestamp_ms,
        }),
        "custom" => {
            if message.get("display").and_then(Value::as_bool) == Some(false) {
                return None;
            }
            Some(TranscriptItem::Custom {
                id: id.to_owned(),
                custom_type: message
                    .get("customType")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                content: message
                    .get("content")
                    .map(extract_text_content)
                    .unwrap_or_default(),
                timestamp_ms,
            })
        }
        "system" | "toolResult" => None,
        _ => None,
    }
}

fn extract_text_content(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| {
                (block.get("type").and_then(Value::as_str) == Some("text"))
                    .then(|| block.get("text").and_then(Value::as_str))
                    .flatten()
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn extract_tool_result_text(result: &Value) -> Option<String> {
    let content = result.get("content")?;
    let text = extract_text_content(content);
    (!text.is_empty()).then_some(text)
}

fn string_array(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Normalizes a candidate file path against `repo_root` into a clean repository-relative
/// POSIX string, returning `None` if the path escapes `repo_root`.
pub(crate) fn normalize_repo_path(candidate: &str, repo_root: &Path) -> Option<String> {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_scheme = trimmed.strip_prefix("file://").unwrap_or(trimmed);
    let path = Path::new(without_scheme);

    if path.is_absolute() {
        let relative = path.strip_prefix(repo_root).ok()?;
        return normalize_relative_components(relative);
    }

    normalize_relative_components(path)
}

fn normalize_relative_components(path: &Path) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => {
                parts.push(part.to_string_lossy().into_owned());
            }
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if parts.is_empty() {
        Some(".".into())
    } else {
        Some(parts.join("/"))
    }
}

/// Extracts normalized repo-relative paths from common tool argument fields.
pub(crate) fn extract_repo_paths(args: &Value, repo_root: &Path) -> Vec<String> {
    const PATH_KEYS: &[&str] = &[
        "path",
        "file_path",
        "filePath",
        "target",
        "file",
        "directory",
        "dir",
        "cwd",
    ];
    let Some(object) = args.as_object() else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for key in PATH_KEYS {
        if let Some(candidate) = object.get(*key).and_then(Value::as_str)
            && let Some(normalized) = normalize_repo_path(candidate, repo_root)
            && seen.insert(normalized.clone())
        {
            out.push(normalized);
        }
    }
    if let Some(items) = object.get("paths").and_then(Value::as_array) {
        for item in items {
            if let Some(candidate) = item.as_str()
                && let Some(normalized) = normalize_repo_path(candidate, repo_root)
                && seen.insert(normalized.clone())
            {
                out.push(normalized);
            }
        }
    }
    out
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

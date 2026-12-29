#![allow(dead_code)]

use std::path::PathBuf;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Feature flags exposed by an active agent driver.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct AgentCapabilities {
    pub supports_steering: bool,
    pub supports_follow_up: bool,
    pub supports_model_selection: bool,
    pub supports_thinking_level: bool,
    pub supports_session_switching: bool,
    pub supports_extension_ui: bool,
    pub supports_compaction: bool,
    pub supports_bash: bool,
    pub supports_fork: bool,
    pub supports_session_fork: bool,
    pub supports_session_rename: bool,
    pub supports_modes: bool,
    pub supports_session_delete: bool,
    pub supports_session_close: bool,
    pub supports_session_read: bool,
    pub supports_in_place_rewind: bool,
}

/// Slash command or skill advertised by an agent or discovered locally.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct AgentCommandInfo {
    pub name: String,
    pub description: String,
    pub input_hint: Option<String>,
    pub is_skill: bool,
}

/// Capabilities advertised by an ACP agent for a specific subagent session.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SubagentCapabilities {
    pub can_cancel: bool,
    pub can_prompt: bool,
}

/// Foreground execution state of an ACP subagent session.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum SubagentState {
    #[default]
    Unknown,
    Running,
    RequiresAction,
    Idle {
        stop_reason: Option<String>,
        error_message: Option<String>,
    },
}

impl SubagentState {
    pub(crate) fn is_active(&self) -> bool {
        matches!(self, Self::Running | Self::RequiresAction)
    }

    pub(crate) fn needs_attention(&self) -> bool {
        matches!(
            self,
            Self::RequiresAction
                | Self::Idle {
                    error_message: Some(_),
                    ..
                }
        )
    }
}

/// Metadata and latest state for a child subagent session.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SubagentInfo {
    pub session_id: String,
    pub parent_session_id: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub cwd: Option<PathBuf>,
    pub state: SubagentState,
    pub capabilities: SubagentCapabilities,
    pub model: Option<AgentModelInfo>,
    pub thinking_level: Option<String>,
}

/// Operating mode advertised by an ACP agent.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct AgentModeInfo {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
}

/// Selectable value for an ACP session configuration option.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct AgentConfigChoice {
    pub value: String,
    pub name: String,
    pub description: Option<String>,
}

/// Extra session configuration option advertised by an ACP agent.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct AgentConfigOption {
    pub id: String,
    pub name: String,
    pub category: Option<String>,
    pub description: Option<String>,
    pub current_value: String,
    pub options: Vec<AgentConfigChoice>,
}

/// Task plan entry published by an ACP agent.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct AgentPlanEntry {
    pub content: String,
    pub status: String,
    pub priority: Option<String>,
}

/// Semantic kind of an ACP permission option.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum PermissionOptionKind {
    #[default]
    Other,
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
}

/// Selectable option in an ACP `session/request_permission` prompt.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct PermissionOption {
    pub id: String,
    pub label: String,
    pub kind: PermissionOptionKind,
}

/// User message entry eligible as a fork/branch target in a session tree.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ForkMessage {
    pub entry_id: String,
    pub text: String,
}

/// High-level execution state of an agent session.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum AgentRunState {
    #[default]
    Starting,
    Idle,
    Streaming,
    Compacting,
    Retrying {
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
        error_message: String,
    },
    Closed,
    Failed(String),
}

/// Prompt delivery behavior while an agent run may already be active.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum DeliveryMode {
    #[default]
    Normal,
    Steer,
    FollowUp,
}

/// Model metadata reported by the agent backend.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AgentModelInfo {
    pub provider: String,
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub reasoning: Option<bool>,
    #[serde(default)]
    pub context_window: Option<u64>,
}

/// Token and cost usage summary for a message or session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AgentUsage {
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub thought_tokens: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub cache_write: u64,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default)]
    pub cost_total: f64,
    #[serde(default)]
    pub context_tokens: Option<u64>,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub context_percent: Option<f64>,
}

impl AgentUsage {
    pub(crate) fn has_token_breakdown(&self) -> bool {
        self.input > 0
            || self.output > 0
            || self.thought_tokens > 0
            || self.cache_read > 0
            || self.cache_write > 0
            || self.total_tokens > 0
    }
}

pub(crate) fn merge_agent_usage(prev: Option<&AgentUsage>, usage: AgentUsage) -> AgentUsage {
    let (input, output, thought_tokens, cache_read, cache_write, total_tokens) =
        if usage.has_token_breakdown() {
            (
                usage.input,
                usage.output,
                usage.thought_tokens,
                usage.cache_read,
                usage.cache_write,
                usage.total_tokens,
            )
        } else if let Some(p) = prev {
            (
                p.input,
                p.output,
                p.thought_tokens,
                p.cache_read,
                p.cache_write,
                p.total_tokens,
            )
        } else {
            (0, 0, 0, 0, 0, 0)
        };
    let cost_total = if usage.cost_total > 0.0 {
        usage.cost_total
    } else {
        prev.map(|p| p.cost_total).unwrap_or(0.0)
    };
    let context_tokens = usage
        .context_tokens
        .or_else(|| prev.and_then(|p| p.context_tokens));
    let context_window = usage
        .context_window
        .filter(|w| *w > 0)
        .or_else(|| prev.and_then(|p| p.context_window).filter(|w| *w > 0));
    let recomputed = match (context_tokens, context_window) {
        (Some(used), Some(window)) if window > 0 => Some((used as f64 / window as f64) * 100.0),
        _ => None,
    };
    let context_percent = if usage.context_percent.is_some() {
        usage.context_percent
    } else if usage.context_tokens.is_some() || usage.context_window.is_some() {
        recomputed
    } else {
        prev.and_then(|p| p.context_percent).or(recomputed)
    };

    AgentUsage {
        input,
        output,
        thought_tokens,
        cache_read,
        cache_write,
        total_tokens,
        cost_total,
        context_tokens,
        context_window,
        context_percent,
    }
}

pub(crate) fn reconcile_usage_on_model_change(
    usage: &mut Option<AgentUsage>,
    prev_model: Option<&AgentModelInfo>,
    next_model: Option<&AgentModelInfo>,
) {
    let changed = matches!(
        (prev_model, next_model),
        (Some(p), Some(n)) if p.id != n.id || p.provider != n.provider
    );
    if !changed {
        return;
    }
    if let Some(u) = usage.as_mut() {
        u.context_window = next_model.and_then(|m| m.context_window).filter(|w| *w > 0);
        u.context_percent = match (u.context_tokens, u.context_window) {
            (Some(used), Some(window)) => Some((used as f64 / window as f64) * 100.0),
            _ => None,
        };
    }
}

/// Current session state snapshot returned on handshake or state refresh.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct AgentSessionSnapshot {
    pub session_id: Option<String>,
    pub session_file: Option<PathBuf>,
    pub session_name: Option<String>,
    pub model: Option<AgentModelInfo>,
    pub thinking_level: Option<String>,
    pub is_streaming: bool,
    pub is_compacting: bool,
    pub auto_compaction_enabled: bool,
    pub message_count: usize,
    pub pending_message_count: usize,
}

/// Lifecycle state of an assistant tool call.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ToolCallStatus {
    #[default]
    StreamingArgs,
    Running,
    Completed,
    Error,
}

/// Content block inside an assistant turn.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum AssistantBlock {
    Text {
        text: String,
    },
    Thinking {
        thinking: String,
        redacted: bool,
    },
    ToolCall {
        id: String,
        name: String,
        arguments: Value,
        arguments_raw: String,
        status: ToolCallStatus,
        partial_output: Option<String>,
        output: Option<String>,
        is_error: bool,
        duration_ms: Option<u64>,
        repo_paths: Vec<String>,
    },
    Subagent {
        session_id: String,
        title: String,
        description: Option<String>,
        state: SubagentState,
        can_cancel: bool,
        latest_activity: Option<String>,
    },
    SessionMessage {
        message_id: String,
        sender_session_id: Option<String>,
        recipient_session_id: Option<String>,
        incoming: bool,
        from_parent: bool,
        peer_title: Option<String>,
        text: String,
    },
}

/// Normalized conversation transcript item.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TranscriptItem {
    User {
        id: String,
        text: String,
        timestamp_ms: Option<u64>,
    },
    Assistant {
        id: String,
        blocks: Vec<AssistantBlock>,
        model: Option<String>,
        provider: Option<String>,
        usage: Option<AgentUsage>,
        stop_reason: Option<String>,
        error_message: Option<String>,
        streaming: bool,
        timestamp_ms: Option<u64>,
        duration_ms: Option<u64>,
    },
    CompactionSummary {
        id: String,
        summary: String,
        tokens_before: u64,
        timestamp_ms: Option<u64>,
    },
    BranchSummary {
        id: String,
        summary: String,
        timestamp_ms: Option<u64>,
    },
    BashExecution {
        id: String,
        command: String,
        output: String,
        exit_code: Option<i32>,
        cancelled: bool,
        timestamp_ms: Option<u64>,
    },
    Custom {
        id: String,
        custom_type: String,
        content: String,
        timestamp_ms: Option<u64>,
    },
    SystemNotice {
        id: String,
        message: String,
    },
    SubagentCard {
        id: String,
        session_id: String,
        title: String,
        description: Option<String>,
        state: SubagentState,
        can_cancel: bool,
        latest_activity: Option<String>,
        timestamp_ms: Option<u64>,
    },
    SessionMessage {
        id: String,
        message_id: String,
        sender_session_id: Option<String>,
        recipient_session_id: Option<String>,
        incoming: bool,
        from_parent: bool,
        peer_title: Option<String>,
        text: String,
        timestamp_ms: Option<u64>,
    },
}

/// Selectable option in a structured `InteractionRequest::Form` field.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FormOption {
    pub value: String,
    pub label: String,
    pub description: Option<String>,
}

/// Typed field kind for a structured `InteractionRequest::Form` prompt.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum FormFieldKind {
    SingleSelect {
        options: Vec<FormOption>,
        default: Option<String>,
    },
    MultiSelect {
        options: Vec<FormOption>,
        default: Vec<String>,
        min_items: Option<usize>,
        max_items: Option<usize>,
    },
    Text {
        default: Option<String>,
        min_length: Option<usize>,
        max_length: Option<usize>,
        format: Option<String>,
        secret: bool,
    },
    Number {
        integer: bool,
        default: Option<f64>,
        minimum: Option<f64>,
        maximum: Option<f64>,
    },
    Boolean {
        default: Option<bool>,
    },
}

/// Single field inside an `InteractionRequest::Form`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FormField {
    pub name: String,
    pub title: String,
    pub description: Option<String>,
    pub required: bool,
    pub kind: FormFieldKind,
}

/// Interactive dialog request initiated by an agent extension.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum InteractionRequest {
    Select {
        id: String,
        title: String,
        options: Vec<String>,
        timeout_ms: Option<u64>,
    },
    Confirm {
        id: String,
        title: String,
        message: String,
        timeout_ms: Option<u64>,
    },
    Input {
        id: String,
        title: String,
        placeholder: Option<String>,
        timeout_ms: Option<u64>,
    },
    Editor {
        id: String,
        title: String,
        prefill: Option<String>,
        timeout_ms: Option<u64>,
    },
    Permission {
        id: String,
        title: String,
        detail: Option<String>,
        locations: Vec<String>,
        options: Vec<PermissionOption>,
        source_session_id: Option<String>,
        source_session_title: Option<String>,
    },
    Form {
        id: String,
        title: Option<String>,
        message: String,
        description: Option<String>,
        fields: Vec<FormField>,
        source_session_id: Option<String>,
        source_session_title: Option<String>,
    },
}

/// Client response to an `InteractionRequest`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum InteractionResponse {
    Value {
        id: String,
        value: String,
    },
    Confirm {
        id: String,
        confirmed: bool,
    },
    Cancel {
        id: String,
    },
    FormAccept {
        id: String,
        content: serde_json::Map<String, Value>,
    },
    FormDecline {
        id: String,
    },
}

/// Placement hint for extension widgets.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum WidgetPlacement {
    #[default]
    AboveEditor,
    BelowEditor,
}

/// Multi-line text widget published by an extension.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ExtensionWidget {
    pub key: String,
    pub lines: Vec<String>,
    pub placement: WidgetPlacement,
}

/// Status bar entry published or cleared by an extension.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ExtensionStatus {
    pub key: String,
    pub text: Option<String>,
}

/// Severity level for fire-and-forget extension notifications.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum NotifyLevel {
    #[default]
    Info,
    Warning,
    Error,
}

/// Base64-encoded image attachment for prompts.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AgentImage {
    pub data: String,
    pub mime_type: String,
}

/// Commands accepted by an `AgentDriver`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum AgentCommand {
    Prompt {
        text: String,
        delivery: DeliveryMode,
        images: Vec<AgentImage>,
    },
    Abort,
    ClearQueue,
    SwitchSession {
        path: PathBuf,
    },
    NewSession,
    SetModel {
        provider: String,
        model_id: String,
    },
    SetThinkingLevel {
        level: String,
    },
    SetMode {
        mode_id: String,
    },
    SetConfigOption {
        config_id: String,
        value: String,
    },
    RespondInteraction(InteractionResponse),
    Compact {
        custom_instructions: Option<String>,
    },
    SetAutoCompaction {
        enabled: bool,
    },
    SetAutoRetry {
        enabled: bool,
    },
    AbortRetry,
    SetSessionName {
        name: String,
    },
    ForkSession,
    Fork {
        entry_id: String,
    },
    ListSessions,
    ListSessionsMore {
        cursor: String,
    },
    DeleteSession {
        path: PathBuf,
    },
    CloseSession {
        session_id: String,
    },
    ReadSession {
        session_id: String,
    },
    CancelSubagent {
        session_id: String,
    },
    PromptSubagent {
        session_id: String,
        text: String,
        images: Vec<AgentImage>,
    },
    RefreshState,
    Shutdown,
}

/// Normalized events emitted by an `AgentDriver`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum AgentEvent {
    Ready {
        state: AgentSessionSnapshot,
        models: Vec<AgentModelInfo>,
        thinking_levels: Vec<String>,
        messages: Vec<TranscriptItem>,
    },
    RunStateChanged(AgentRunState),
    TranscriptReplaced(Vec<TranscriptItem>),
    MessageStarted {
        item: TranscriptItem,
    },
    MessageUpdated {
        id: String,
        blocks: Vec<AssistantBlock>,
        usage: Option<AgentUsage>,
    },
    MessageEnded {
        item: TranscriptItem,
    },
    ToolExecutionStarted {
        tool_call_id: String,
        tool_name: String,
        args: Value,
        repo_paths: Vec<String>,
    },
    ToolExecutionUpdated {
        tool_call_id: String,
        tool_name: String,
        partial_output: Option<String>,
    },
    ToolExecutionEnded {
        tool_call_id: String,
        tool_name: String,
        output: Option<String>,
        is_error: bool,
        duration_ms: Option<u64>,
    },
    QueueUpdated {
        steering: Vec<String>,
        follow_up: Vec<String>,
    },
    PromptHandled {
        message: String,
    },
    PromptRejected {
        message: String,
        error: String,
    },
    QueueClearedRestored {
        steering: Vec<String>,
        follow_up: Vec<String>,
    },
    SessionInfoChanged {
        name: Option<String>,
        session_id: Option<String>,
        session_file: Option<PathBuf>,
    },
    ModelChanged {
        model: Option<AgentModelInfo>,
    },
    ThinkingLevelChanged {
        level: Option<String>,
    },
    ModelsUpdated(Vec<AgentModelInfo>),
    ThinkingLevelsUpdated(Vec<String>),
    ThinkingLevelChoicesUpdated(Vec<AgentConfigChoice>),
    ForkMessagesUpdated(Vec<ForkMessage>),
    Forked {
        restored_text: String,
    },
    UsageUpdated(AgentUsage),
    CompactionStarted {
        reason: String,
    },
    CompactionEnded {
        reason: String,
        summary: Option<String>,
        aborted: bool,
        will_retry: bool,
        error_message: Option<String>,
    },
    AutoRetryStarted {
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
        error_message: String,
    },
    AutoRetryEnded {
        success: bool,
        attempt: u32,
        final_error: Option<String>,
    },
    AgentSettled {
        aborted: bool,
    },
    InteractionRequested(InteractionRequest),
    Notification {
        message: String,
        level: NotifyLevel,
    },
    StatusUpdated(ExtensionStatus),
    WidgetUpdated {
        key: String,
        widget: Option<ExtensionWidget>,
    },
    TitleChanged(String),
    EditorTextRequested(String),
    CapabilitiesUpdated(AgentCapabilities),
    AvailableCommandsUpdated(Vec<AgentCommandInfo>),
    ModesUpdated {
        modes: Vec<AgentModeInfo>,
        current_mode_id: Option<String>,
    },
    ModeChanged {
        mode_id: String,
    },
    ConfigOptionsUpdated(Vec<AgentConfigOption>),
    PlanUpdated(Vec<AgentPlanEntry>),
    SessionForked {
        session_id: String,
        session_name: Option<String>,
    },
    SwitchSessionAborted {
        error: Option<String>,
    },
    SessionsListed {
        sessions: Vec<super::AgentSessionSummary>,
        next_cursor: Option<String>,
        append: bool,
    },
    SessionOccupied {
        session_id: String,
        message: String,
        can_read: bool,
    },
    SessionReadOnlyLoaded {
        session_id: String,
        title: Option<String>,
        messages: Vec<TranscriptItem>,
        usage: Option<AgentUsage>,
    },
    SessionDeleted {
        session_id: String,
        error: Option<String>,
    },
    ForkFailed {
        error: String,
    },
    SubagentUpdated(SubagentInfo),
    SubagentHistoryLoaded {
        info: SubagentInfo,
        messages: Vec<TranscriptItem>,
        plan: Vec<AgentPlanEntry>,
        usage: Option<AgentUsage>,
    },
    SubagentEvent {
        session_id: String,
        event: Box<AgentEvent>,
    },
    Error(String),
    Exited {
        stderr_tail: String,
    },
}

/// Backend-agnostic interface implemented by Pi RPC and ACP drivers.
pub(crate) trait AgentDriver: Send + Sync {
    fn capabilities(&self) -> AgentCapabilities;
    fn send(&self, command: AgentCommand) -> Result<()>;
    fn events(&self) -> async_channel::Receiver<AgentEvent>;
}

mod composer;
mod search;
mod session_manager;
mod sessions;
mod thread;
mod transcript_view;

#[cfg(test)]
mod tests;

use std::{
    cell::{Cell, OnceCell},
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant, UNIX_EPOCH},
};

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    InteractiveElementExt as _, Placement, PopupMotion, PopupMotionKind, StyledExt, WindowExt as _,
    h_flex,
    input::{InputEvent, InputState, RopeExt as _, TextareaState},
    tooltip::{ManagedTooltipExt as _, TooltipRequest},
    v_flex,
};
use gpui_kit_assets::IconName;
use rust_i18n::t;

use base64::Engine as _;

use crate::{
    agent::{
        AgentEndpoint, AgentLaunch, AgentProbeResult, AgentProfile, AgentProtocol,
        AgentSessionHandle, AgentSessionSummary, AgentSettings, ProjectAgentHub,
        protocol::{
            AgentCapabilities, AgentCommand, AgentCommandInfo, AgentConfigChoice,
            AgentConfigOption, AgentEvent, AgentImage, AgentModeInfo, AgentModelInfo,
            AgentPlanEntry, AgentRunState, AgentSessionSnapshot, AgentUsage, AssistantBlock,
            DeliveryMode, ExtensionWidget, ForkMessage, FormField, FormFieldKind,
            InteractionRequest, InteractionResponse, NotifyLevel, SubagentInfo, SubagentState,
            ToolCallStatus, TranscriptItem, merge_agent_usage, reconcile_usage_on_model_change,
        },
        session_index::{
            AgentSessionIndex, IndexedSessionRecord, SessionIndexStats, apply_turn_timings,
            endpoint_key_for_endpoint, endpoint_key_for_repository, extract_turn_timings,
            fallback_title_from_transcript,
        },
    },
    session::{
        AgentComposerDraft, AgentDraftAttachment, AgentProfilePreferences, RightInspectorLayout,
        RightInspectorTab,
    },
};

pub(super) const SESSION_PICKER_MIN_VISIBLE_ROWS: usize = 8;
pub(super) const SESSION_PICKER_MAX_AUTO_LOAD_PAGES: usize = 4;
pub(super) const SESSION_SEARCH_MAX_AUTO_LOAD_PAGES: usize = 50;
pub(super) const SESSION_SEARCH_RESULT_LIMIT: usize = 250;

use super::{
    FileOpen, Palette, SourcePosition, Workspace, WorkspaceView, file_name, file_tabs::TabDrag,
    flash_editor_range, pane_resize_handle, toast, tree_transfer::TreeDrag,
};
use transcript_view::{AgentTranscriptView, TRANSCRIPT_OVERDRAW};

gpui::actions!(
    workspace,
    [
        ToggleAgentPanel,
        NewAgentSession,
        ManageAgentSessions,
        FocusAgentComposer,
        FindInAgent,
        SendSelectionToAgent,
        SendActiveFileToAgent,
        SendLeanGoalToAgent
    ]
);

pub(super) const DEFAULT_AGENT_WIDTH: f32 = 360.0;
pub(super) const MIN_AGENT_WIDTH: f32 = 280.0;
pub(super) const MAX_AGENT_VIEWPORT_FRACTION: f32 = 0.60;
pub(super) const EDITOR_COMFORT_WIDTH: f32 = 420.0;
pub(super) const EXPANDED_CONTENT_FRACTION: f32 = 0.55;

pub(super) const DEFAULT_AGENT_LEAN_SPLIT: f32 = 0.42;
pub(super) const MIN_AGENT_LEAN_SPLIT: f32 = 0.25;
pub(super) const MAX_AGENT_LEAN_SPLIT: f32 = 0.75;

const DIVIDER_HIT_PADDING: Pixels = px(5.);

#[derive(Default)]
pub(in crate::workspace) struct AgentRuntime {
    hub: ProjectAgentHub,
    quit_hook_registered: bool,
}

impl Global for AgentRuntime {}

impl AgentRuntime {
    pub(in crate::workspace) fn ensure(cx: &mut App) {
        if !cx.has_global::<Self>() {
            cx.set_global(Self::default());
        }
        let need_hook = !cx.global::<Self>().quit_hook_registered;
        if need_hook {
            cx.global_mut::<Self>().quit_hook_registered = true;
            cx.on_app_quit(|cx| {
                if let Some(hub) = cx.try_global::<Self>().map(|runtime| runtime.hub.clone()) {
                    hub.shutdown_pooled_processes();
                }
                async {}
            })
            .detach();
        }
    }

    pub(in crate::workspace) fn hub(cx: &mut App) -> ProjectAgentHub {
        Self::ensure(cx);
        cx.global::<Self>().hub.clone()
    }
}

const PREF_MODEL: u8 = 1 << 0;
const PREF_THINKING: u8 = 1 << 1;
const PREF_MODE: u8 = 1 << 2;
const PREF_CONFIG: u8 = 1 << 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum BackgroundSessionIndicator {
    Attention,
    Running,
    Unread,
    Idle,
}

/// UI-facing state for a single ACP child subagent session.
#[derive(Clone, Debug)]
pub(crate) struct SubagentViewState {
    pub(crate) info: SubagentInfo,
    pub(crate) run_state: AgentRunState,
    pub(crate) transcript: Vec<TranscriptItem>,
    pub(crate) plan_entries: Vec<AgentPlanEntry>,
    pub(crate) plan_collapsed: bool,
    pub(crate) usage: Option<AgentUsage>,
    pub(crate) last_error: Option<String>,
    pub(crate) tool_repo_paths: HashMap<String, Vec<String>>,
    pub(crate) prompt_in_flight: bool,
    pub(crate) abort_in_flight: bool,
    pub(crate) has_unread_output: bool,
    pub(crate) latest_activity: Option<String>,
    pub(crate) draft_text: String,
    pub(crate) draft_attachments: Vec<ContextAttachment>,
}

impl SubagentViewState {
    pub(crate) fn from_info(info: SubagentInfo) -> Self {
        let run_state = match info.state {
            SubagentState::Running | SubagentState::RequiresAction => AgentRunState::Streaming,
            _ => AgentRunState::Idle,
        };
        Self {
            info,
            run_state,
            transcript: Vec::new(),
            plan_entries: Vec::new(),
            plan_collapsed: false,
            usage: None,
            last_error: None,
            tool_repo_paths: HashMap::new(),
            prompt_in_flight: false,
            abort_in_flight: false,
            has_unread_output: false,
            latest_activity: None,
            draft_text: String::new(),
            draft_attachments: Vec::new(),
        }
    }

    pub(crate) fn display_title(&self) -> String {
        self.info
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| {
                self.info
                    .description
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_else(|| self.info.session_id.clone())
    }

    pub(crate) fn is_active(&self) -> bool {
        self.info.state.is_active()
            || self.prompt_in_flight
            || matches!(
                self.run_state,
                AgentRunState::Streaming
                    | AgentRunState::Compacting
                    | AgentRunState::Retrying { .. }
            )
    }

    pub(crate) fn needs_attention(&self) -> bool {
        self.info.state.needs_attention()
            || self.last_error.is_some()
            || matches!(self.run_state, AgentRunState::Failed(_))
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct PendingPrefRollbacks {
    pub(crate) error_seen: bool,
    pub(crate) model: Option<(String, Option<String>, Option<String>, String, String)>,
    pub(crate) thinking_level: Option<(String, Option<String>, String)>,
    pub(crate) mode_id: Option<(String, Option<String>, String)>,
    pub(crate) config_options: HashMap<String, (String, Option<String>, String)>,
}

impl PendingPrefRollbacks {
    fn is_empty(&self) -> bool {
        self.model.is_none()
            && self.thinking_level.is_none()
            && self.mode_id.is_none()
            && self.config_options.is_empty()
    }

    fn clear(&mut self) {
        self.error_seen = false;
        self.model = None;
        self.thinking_level = None;
        self.mode_id = None;
        self.config_options.clear();
    }

    fn mark_error(&mut self) {
        if !self.is_empty() {
            self.error_seen = true;
        }
    }

    fn clear_error_if_empty(&mut self) {
        if self.is_empty() {
            self.error_seen = false;
        }
    }
}

enum PrefRestoreOp {
    Model {
        profile_id: String,
        provider: Option<String>,
        model_id: Option<String>,
    },
    ThinkingLevel {
        profile_id: String,
        level: Option<String>,
    },
    ModeId {
        profile_id: String,
        mode_id: Option<String>,
    },
    ConfigOption {
        profile_id: String,
        config_id: String,
        value: Option<String>,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct IdleSwitchBackup {
    pub(crate) capabilities: AgentCapabilities,
    pub(crate) run_state: AgentRunState,
    pub(crate) snapshot: AgentSessionSnapshot,
    pub(crate) transcript: Vec<TranscriptItem>,
    pub(crate) last_error: Option<String>,
    pub(crate) agent_session_path: Option<PathBuf>,
    pub(crate) active_session_key: Option<PathBuf>,
    pub(crate) fork_messages: Vec<ForkMessage>,
    pub(crate) models: Vec<AgentModelInfo>,
    pub(crate) thinking_levels: Vec<String>,
    pub(crate) thinking_level_choices: Vec<AgentConfigChoice>,
    pub(crate) available_commands: Vec<AgentCommandInfo>,
    pub(crate) modes: Vec<AgentModeInfo>,
    pub(crate) current_mode_id: Option<String>,
    pub(crate) config_options: Vec<AgentConfigOption>,
    pub(crate) plan_entries: Vec<AgentPlanEntry>,
    pub(crate) plan_collapsed: bool,
    pub(crate) usage: Option<AgentUsage>,
    pub(crate) extension_statuses: BTreeMap<String, String>,
    pub(crate) extension_widgets: BTreeMap<String, ExtensionWidget>,
    pub(crate) title_override: Option<String>,
    pub(crate) tool_repo_paths: HashMap<String, Vec<String>>,
    pub(crate) applied_prefs_mask: u8,
    pub(crate) pref_model_in_flight: bool,
    pub(crate) pending_pref_rollbacks: PendingPrefRollbacks,
    pub(crate) subagents: BTreeMap<String, SubagentViewState>,
    pub(crate) subagent_order: Vec<String>,
    pub(crate) focused_subagent_id: Option<String>,
    pub(crate) subagents_strip_collapsed: bool,
    pub(crate) session_is_fresh_empty_acp: bool,
}

#[derive(Clone, Default)]
pub(crate) struct AgentFormDraft {
    pub(crate) single_select: HashMap<String, String>,
    pub(crate) multi_select: HashMap<String, HashSet<String>>,
    pub(crate) booleans: HashMap<String, bool>,
    pub(crate) text_values: HashMap<String, String>,
}

pub(crate) struct AgentInteractionFormState {
    pub(crate) single_select: HashMap<String, String>,
    pub(crate) multi_select: HashMap<String, HashSet<String>>,
    pub(crate) booleans: HashMap<String, bool>,
    pub(crate) text_inputs: HashMap<String, Entity<InputState>>,
    #[allow(dead_code)]
    pub(crate) text_input_subs: Vec<Subscription>,
    pub(crate) validation_error: Option<String>,
}

pub(crate) struct BackgroundAgentSession {
    pub(crate) handle: AgentSessionHandle,
    pub(crate) event_task: Task<()>,
    pub(crate) session_key: Option<PathBuf>,
    pub(crate) last_active_at: Instant,
    pub(crate) has_unread_output: bool,
    pub(crate) draft_text: String,
    pub(crate) draft_attachments: Vec<ContextAttachment>,
    pub(crate) applied_prefs_mask: u8,
    pub(crate) pref_model_in_flight: bool,
    pub(crate) pending_pref_rollbacks: PendingPrefRollbacks,
    pub(crate) abort_in_flight: bool,
    pub(crate) prompt_in_flight: bool,
    pub(crate) session_loading: bool,
    pub(crate) last_submitted_draft: Option<(String, Vec<ContextAttachment>)>,
    pub(crate) pending_edit: Option<PendingMessageEdit>,
    pub(crate) pending_edit_cleanup: Option<PendingEditCleanup>,
    pub(crate) idle_switch_backup: Option<IdleSwitchBackup>,
    pub(crate) run_state: AgentRunState,
    pub(crate) capabilities: AgentCapabilities,
    pub(crate) snapshot: AgentSessionSnapshot,
    pub(crate) models: Vec<AgentModelInfo>,
    pub(crate) thinking_levels: Vec<String>,
    pub(crate) thinking_level_choices: Vec<AgentConfigChoice>,
    pub(crate) available_commands: Vec<AgentCommandInfo>,
    pub(crate) modes: Vec<AgentModeInfo>,
    pub(crate) current_mode_id: Option<String>,
    pub(crate) config_options: Vec<AgentConfigOption>,
    pub(crate) plan_entries: Vec<AgentPlanEntry>,
    pub(crate) plan_collapsed: bool,
    pub(crate) transcript: Vec<TranscriptItem>,
    pub(crate) steering_queue: Vec<String>,
    pub(crate) follow_up_queue: Vec<String>,
    pub(crate) local_queued_prompts: Vec<QueuedPrompt>,
    pub(crate) pending_immediate_prompt: Option<QueuedPrompt>,
    pub(crate) usage: Option<AgentUsage>,
    pub(crate) fork_messages: Vec<ForkMessage>,
    pub(crate) pending_interaction: Option<InteractionRequest>,
    pub(crate) pending_interaction_queue: VecDeque<InteractionRequest>,
    pub(crate) interaction_form_draft: Option<(String, AgentFormDraft)>,
    pub(crate) interaction_deadline: Option<Instant>,
    pub(crate) interaction_timeout_task: Task<()>,
    pub(crate) extension_statuses: BTreeMap<String, String>,
    pub(crate) extension_widgets: BTreeMap<String, ExtensionWidget>,
    pub(crate) last_error: Option<String>,
    pub(crate) title_override: Option<String>,
    pub(crate) tool_repo_paths: HashMap<String, Vec<String>>,
    pub(crate) prompt_history: Vec<String>,
    pub(crate) subagents: BTreeMap<String, SubagentViewState>,
    pub(crate) subagent_order: Vec<String>,
    pub(crate) focused_subagent_id: Option<String>,
    pub(crate) subagents_strip_collapsed: bool,
    pub(crate) main_draft_text: String,
    pub(crate) main_draft_attachments: Vec<ContextAttachment>,
    pub(crate) session_is_fresh_empty_acp: bool,
}

impl BackgroundAgentSession {
    pub(crate) fn is_streaming_or_active(&self) -> bool {
        self.snapshot.is_streaming
            || self.prompt_in_flight
            || matches!(
                self.run_state,
                AgentRunState::Streaming
                    | AgentRunState::Compacting
                    | AgentRunState::Retrying { .. }
            )
    }

    pub(crate) fn needs_attention(&self) -> bool {
        self.pending_interaction.is_some()
            || !self.pending_interaction_queue.is_empty()
            || matches!(self.run_state, AgentRunState::Failed(_))
            || self.subagents.values().any(|s| s.needs_attention())
    }

    pub(crate) fn matches_session_key(&self, key: &Path) -> bool {
        self.session_key.as_deref() == Some(key)
            || self.snapshot.session_file.as_deref() == Some(key)
            || self
                .snapshot
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some_and(|id| Path::new(id) == key)
    }

    #[allow(dead_code)]
    pub(crate) fn indicator(&self) -> BackgroundSessionIndicator {
        if self.needs_attention() {
            BackgroundSessionIndicator::Attention
        } else if self.is_streaming_or_active() {
            BackgroundSessionIndicator::Running
        } else if self.has_unread_output {
            BackgroundSessionIndicator::Unread
        } else {
            BackgroundSessionIndicator::Idle
        }
    }
}

#[derive(Clone)]
struct RightRailWidthDivider {
    offset: Rc<Cell<Pixels>>,
}

impl Render for RightRailWidthDivider {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[derive(Clone)]
struct StackedSplitDivider {
    offset: Rc<Cell<Pixels>>,
}

impl Render for StackedSplitDivider {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Locally queued user prompt waiting for agent readiness or turn completion.
#[derive(Clone, Debug)]
pub(crate) struct QueuedPrompt {
    pub(crate) text: String,
    pub(crate) raw_text: String,
    pub(crate) attachments: Vec<ContextAttachment>,
    pub(crate) images: Vec<AgentImage>,
}

impl PartialEq for QueuedPrompt {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text && self.images == other.images
    }
}

impl QueuedPrompt {
    pub(super) fn preview_text(&self) -> String {
        let raw_collapsed = collapse_whitespace(&self.raw_text);
        if !raw_collapsed.is_empty() {
            return raw_collapsed;
        }
        if !self.attachments.is_empty() {
            return self
                .attachments
                .iter()
                .map(ContextAttachment::chip_label)
                .collect::<Vec<_>>()
                .join(", ");
        }
        if !self.images.is_empty() {
            return t!("agent.clipboard_image").into_owned();
        }
        collapse_whitespace(&self.text)
    }

    pub(super) fn full_tooltip_text(&self) -> String {
        let body = if !self.raw_text.trim().is_empty() {
            self.raw_text.trim().to_owned()
        } else {
            self.text.trim().to_owned()
        };
        if self.attachments.is_empty() {
            return body;
        }
        let att_labels = self
            .attachments
            .iter()
            .map(ContextAttachment::chip_label)
            .collect::<Vec<_>>()
            .join(", ");
        if body.is_empty() {
            att_labels
        } else {
            format!("{body}\n[{att_labels}]")
        }
    }

    pub(super) fn attachment_count(&self) -> usize {
        if !self.attachments.is_empty() {
            self.attachments.len()
        } else {
            self.images.len()
        }
    }
}

pub(super) fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn send_now_shortcut_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌘+Enter"
    } else {
        "Ctrl+Enter"
    }
}

impl std::fmt::Display for QueuedPrompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if !self.text.trim().is_empty() {
            f.write_str(&self.text)
        } else if !self.images.is_empty() {
            write!(f, "{}", t!("agent.clipboard_image"))
        } else {
            Ok(())
        }
    }
}

impl PartialEq<&str> for QueuedPrompt {
    fn eq(&self, other: &&str) -> bool {
        self.text == *other && self.images.is_empty()
    }
}

/// Context attachment chip staged in the Agent composer.
#[derive(Clone, Debug)]
pub(crate) enum ContextAttachment {
    File {
        path: String,
    },
    Selection {
        path: String,
        start_line: u32,
        end_line: u32,
        text: String,
    },
    LeanGoal {
        path: String,
        line: u32,
        state_text: String,
    },
    Image {
        id: u64,
        label: String,
        mime_type: String,
        base64_data: String,
        thumbnail: Option<Arc<RenderImage>>,
    },
}

impl PartialEq for ContextAttachment {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::File { path: a }, Self::File { path: b }) => a == b,
            (
                Self::Selection {
                    path: pa,
                    start_line: sa,
                    end_line: ea,
                    text: ta,
                },
                Self::Selection {
                    path: pb,
                    start_line: sb,
                    end_line: eb,
                    text: tb,
                },
            ) => pa == pb && sa == sb && ea == eb && ta == tb,
            (
                Self::LeanGoal {
                    path: pa,
                    line: la,
                    state_text: sa,
                },
                Self::LeanGoal {
                    path: pb,
                    line: lb,
                    state_text: sb,
                },
            ) => pa == pb && la == lb && sa == sb,
            (
                Self::Image {
                    id: ia,
                    mime_type: ma,
                    base64_data: da,
                    ..
                },
                Self::Image {
                    id: ib,
                    mime_type: mb,
                    base64_data: db,
                    ..
                },
            ) => ia == ib && ma == mb && da == db,
            _ => false,
        }
    }
}

impl Eq for ContextAttachment {}

impl ContextAttachment {
    fn to_draft_attachment(&self) -> Option<AgentDraftAttachment> {
        match self {
            Self::File { path } => Some(AgentDraftAttachment::File { path: path.clone() }),
            Self::Selection {
                path,
                start_line,
                end_line,
                text,
            } => Some(AgentDraftAttachment::Selection {
                path: path.clone(),
                start_line: *start_line,
                end_line: *end_line,
                text: text.clone(),
            }),
            Self::LeanGoal {
                path,
                line,
                state_text,
            } => Some(AgentDraftAttachment::LeanGoal {
                path: path.clone(),
                line: *line,
                state_text: state_text.clone(),
            }),
            Self::Image { .. } => None,
        }
    }

    fn from_draft_attachment(att: AgentDraftAttachment) -> Self {
        match att {
            AgentDraftAttachment::File { path } => Self::File { path },
            AgentDraftAttachment::Selection {
                path,
                start_line,
                end_line,
                text,
            } => Self::Selection {
                path,
                start_line,
                end_line,
                text,
            },
            AgentDraftAttachment::LeanGoal {
                path,
                line,
                state_text,
            } => Self::LeanGoal {
                path,
                line,
                state_text,
            },
        }
    }

    pub(crate) fn chip_label(&self) -> String {
        match self {
            Self::File { path } => file_name(Path::new(path)).to_owned(),
            Self::Selection {
                path,
                start_line,
                end_line,
                ..
            } => {
                let name = file_name(Path::new(path));
                if start_line == end_line {
                    format!("{name}:{start_line}")
                } else {
                    format!("{name}:{start_line}-{end_line}")
                }
            }
            Self::LeanGoal { path, line, .. } => {
                format!("{}:{line}", file_name(Path::new(path)))
            }
            Self::Image { label, .. } => label.clone(),
        }
    }

    pub(crate) fn path(&self) -> &str {
        match self {
            Self::File { path } | Self::Selection { path, .. } | Self::LeanGoal { path, .. } => {
                path
            }
            Self::Image { .. } => "",
        }
    }

    pub(crate) fn line(&self) -> Option<u32> {
        match self {
            Self::File { .. } | Self::Image { .. } => None,
            Self::Selection { start_line, .. } => Some(*start_line),
            Self::LeanGoal { line, .. } => Some(*line),
        }
    }

    fn format_for_prompt(&self) -> Option<String> {
        match self {
            Self::File { path } => Some(format!("[Context File: {path}]")),
            Self::Selection {
                path,
                start_line,
                end_line,
                text,
            } => Some(format!(
                "[Context Selection: {path}:{start_line}-{end_line}]\n```\n{text}\n```"
            )),
            Self::LeanGoal {
                path,
                line,
                state_text,
            } => Some(format!(
                "[Context Lean Goal: {path}:{line}]\n```lean-goal\n{state_text}\n```"
            )),
            Self::Image { .. } => None,
        }
    }
}

/// Trigger character for inline composer completion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompletionTrigger {
    File,
    Command,
    Skill,
}

/// Active `@file`, `/command`, or `$skill` completion query inside the Agent composer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ComposerCompletionState {
    pub(crate) trigger: CompletionTrigger,
    pub(crate) replace_range: std::ops::Range<usize>,
    pub(crate) query: String,
    pub(crate) selected_index: usize,
}

/// Read-only view of an agent session currently occupied by another process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReadOnlyAgentSession {
    pub(crate) session_id: String,
    pub(crate) reason: String,
    pub(crate) can_rpc_read: bool,
    pub(crate) can_fork: bool,
    pub(crate) refreshing: bool,
}

/// Payload queued while waiting on `Fork` for an in-place message edit resubmit.
#[derive(Clone, Debug, Default)]
pub(crate) struct PendingEditSubmission {
    pub(crate) text: String,
    pub(crate) images: Vec<AgentImage>,
}

/// Deferred in-place message edit state (zero RPC on enter/cancel; fork+send+cleanup on submit).
#[derive(Clone, Debug)]
pub(crate) struct PendingMessageEdit {
    pub(crate) entry_id: String,
    pub(crate) target_item_idx: usize,
    pub(crate) original_session_file: Option<PathBuf>,
    pub(crate) original_session_name: Option<String>,
    pub(crate) previous_draft: String,
    pub(crate) previous_attachments: Vec<ContextAttachment>,
    pub(crate) submitting: Option<PendingEditSubmission>,
}

/// Deferred cleanup of the original session when an edit fork reports the new session key asynchronously.
#[derive(Clone, Debug)]
pub(crate) struct PendingEditCleanup {
    pub(crate) original_session_file: Option<PathBuf>,
    pub(crate) original_session_name: Option<String>,
}

/// Workspace-owned state for the coding Agent UI and `ProjectAgentHub`.
pub(in crate::workspace) struct AgentPanelState {
    pub(crate) hub: ProjectAgentHub,
    pub(crate) active_handle: Option<AgentSessionHandle>,
    pub(crate) run_state: AgentRunState,
    pub(crate) capabilities: AgentCapabilities,
    pub(crate) snapshot: AgentSessionSnapshot,
    pub(crate) models: Vec<AgentModelInfo>,
    pub(crate) thinking_levels: Vec<String>,
    pub(crate) thinking_level_choices: Vec<AgentConfigChoice>,
    pub(crate) available_commands: Vec<AgentCommandInfo>,
    pub(crate) local_skills: Vec<AgentCommandInfo>,
    pub(crate) skills_project_key: Option<PathBuf>,
    pub(crate) modes: Vec<AgentModeInfo>,
    pub(crate) current_mode_id: Option<String>,
    pub(crate) config_options: Vec<AgentConfigOption>,
    pub(crate) plan_entries: Vec<AgentPlanEntry>,
    pub(crate) plan_collapsed: bool,
    pub(crate) transcript: Vec<TranscriptItem>,
    pub(crate) steering_queue: Vec<String>,
    pub(crate) follow_up_queue: Vec<String>,
    pub(crate) local_queued_prompts: Vec<QueuedPrompt>,
    pub(crate) pending_immediate_prompt: Option<QueuedPrompt>,
    pub(crate) usage: Option<AgentUsage>,
    pub(crate) fork_messages: Vec<ForkMessage>,
    pub(crate) pending_interaction: Option<InteractionRequest>,
    pub(crate) pending_interaction_queue: VecDeque<InteractionRequest>,
    pub(crate) interaction_input: Option<Entity<InputState>>,
    pub(crate) interaction_input_sub: Option<Subscription>,
    pub(crate) interaction_form: Option<AgentInteractionFormState>,
    pub(crate) interaction_deadline: Option<Instant>,
    pub(crate) interaction_focus: FocusHandle,
    pub(crate) panel_focus: FocusHandle,
    pub(crate) transcript_focus: FocusHandle,
    pub(crate) extension_statuses: BTreeMap<String, String>,
    pub(crate) extension_widgets: BTreeMap<String, ExtensionWidget>,
    pub(crate) last_error: Option<String>,
    pub(crate) title_override: Option<String>,
    pub(crate) renaming_session: bool,
    pub(crate) session_rename_input: Entity<InputState>,
    pub(crate) session_loading: bool,

    pub(crate) probes: Vec<AgentProbeResult>,
    pub(crate) probe_error: Option<String>,
    pub(crate) probing: bool,
    pub(crate) remote_unsupported: bool,
    pub(crate) remote_disconnected: bool,
    pub(crate) remote_agent_config: Option<crate::agent::RemoteAgentConfig>,
    pub(crate) probed_project_key: Option<PathBuf>,
    pub(crate) probed_remote: Option<bool>,

    pub(crate) sessions: Vec<AgentSessionSummary>,
    pub(crate) sessions_loading: bool,
    pub(crate) sessions_loading_more: bool,
    pub(crate) sessions_next_cursor: Option<String>,
    pub(crate) sessions_auto_load_pages: usize,
    pub(crate) sessions_show_all_projects: bool,
    pub(crate) sessions_last_fetched: Option<Instant>,
    pub(crate) sessions_error: Option<String>,
    pub(crate) picker_worktree_count: usize,
    pub(crate) picker_worktree_roots: Vec<(PathBuf, Option<String>, bool)>,
    pub(crate) session_picker_open: bool,
    pub(crate) session_picker_selected: Option<usize>,
    pub(crate) session_picker_pinned_key: Option<String>,
    pub(crate) session_picker_pending_scroll_sync: bool,
    pub(crate) session_picker_scroll: ScrollHandle,
    pub(crate) session_picker_keyboard_preview: sessions::SessionPickerKeyboardPreview,
    pub(crate) session_filter: Entity<InputState>,

    pub(crate) indexed_sessions: HashMap<String, IndexedSessionRecord>,
    pub(crate) indexed_catalog: Vec<IndexedSessionRecord>,
    pub(crate) session_search_results: Option<Vec<IndexedSessionRecord>>,
    pub(crate) session_search_query_applied: String,
    pub(crate) session_search_generation: u64,
    pub(crate) session_index_stats: SessionIndexStats,
    pub(crate) sessions_indexing: bool,

    pub(crate) session_manager_open: bool,
    pub(crate) session_manager_motion: Option<PopupMotion>,
    pub(crate) session_manager_filter: Entity<InputState>,
    pub(crate) session_manager_scroll: ScrollHandle,
    pub(crate) session_manager_preview_scroll: ScrollHandle,
    pub(crate) session_manager_highlighted: Option<usize>,
    pub(crate) session_manager_pinned_key: Option<String>,
    pub(crate) session_manager_pending_scroll_sync: bool,
    pub(crate) session_manager_selected_ids: BTreeSet<String>,
    pub(crate) session_manager_last_checked_idx: Option<usize>,
    pub(crate) session_manager_confirm_batch_delete: bool,
    pub(crate) session_manager_show_all_projects: bool,
    pub(crate) session_manager_focus: FocusHandle,
    pub(crate) session_manager_preview_views: Option<(
        String,
        Vec<(String, Entity<gpui_component::text::TextViewState>)>,
    )>,

    pub(crate) pending_acp_delete_queue: VecDeque<PathBuf>,
    pub(crate) acp_delete_in_flight: bool,
    pub(crate) acp_delete_batch_had_work: bool,

    pub(crate) file_picker_open: bool,
    pub(crate) file_picker_selected: usize,
    pub(crate) file_picker_scroll: ScrollHandle,
    pub(crate) file_picker_filter: Entity<InputState>,

    pub(crate) composer_input: Entity<TextareaState>,
    pub(crate) attachments: Vec<ContextAttachment>,
    pub(crate) next_image_attachment_id: u64,
    pub(crate) pending_edit: Option<PendingMessageEdit>,
    pub(crate) pending_edit_cleanup: Option<PendingEditCleanup>,
    pub(crate) read_only_session: Option<ReadOnlyAgentSession>,
    pub(crate) pending_fork_read_only_backup: Option<ReadOnlyAgentSession>,
    pub(crate) pending_delete_session: Option<(PathBuf, Instant)>,
    pub(crate) completion: Option<ComposerCompletionState>,
    pub(crate) suppress_next_completion_update: bool,
    pub(crate) completion_scroll: ScrollHandle,
    pub(in crate::workspace::agent_panel) completion_file_cache:
        std::cell::RefCell<Option<composer::CompletionFileCache>>,
    pub(in crate::workspace::agent_panel) file_picker_cache:
        std::cell::RefCell<Option<composer::FilePickerCache>>,
    pub(crate) interaction_selected: usize,

    pub(crate) tool_repo_paths: HashMap<String, Vec<String>>,
    pub(crate) header_view: Entity<thread::AgentHeaderView>,
    pub(crate) transcript_view: Entity<AgentTranscriptView>,
    pub(crate) bottom_chrome_view: Entity<thread::AgentBottomChromeView>,
    pub(crate) pending_deeplink: Option<(Option<String>, Option<String>)>,

    pub(crate) width_drag: Option<f32>,
    pub(crate) lean_split_drag: Option<f32>,
    pub(crate) pending_flash: Option<(PathBuf, u32)>,
    pub(crate) previous_focus: Option<FocusHandle>,
    pub(crate) background_sessions: HashMap<u64, BackgroundAgentSession>,
    pub(crate) active_session_key: Option<PathBuf>,
    pub(crate) usage_popover_open: bool,
    pub(crate) abort_in_flight: bool,
    pub(crate) prompt_in_flight: bool,
    pub(crate) applied_prefs_mask: u8,
    pub(crate) pref_model_in_flight: bool,
    pub(crate) pending_pref_rollbacks: PendingPrefRollbacks,
    pub(crate) last_submitted_draft: Option<(String, Vec<ContextAttachment>)>,
    pub(crate) prompt_history: Vec<String>,
    pub(crate) prompt_history_cursor: Option<usize>,
    pub(crate) prompt_history_draft: String,
    pub(crate) profile_prefs_cache: HashMap<String, AgentProfilePreferences>,
    pub(crate) idle_switch_backup: Option<IdleSwitchBackup>,
    pub(crate) subagents: BTreeMap<String, SubagentViewState>,
    pub(crate) subagent_order: Vec<String>,
    pub(crate) focused_subagent_id: Option<String>,
    pub(crate) subagents_strip_collapsed: bool,
    pub(crate) main_draft_text: String,
    pub(crate) main_draft_attachments: Vec<ContextAttachment>,
    pub(crate) session_is_fresh_empty_acp: bool,
    pub(crate) last_worktree_key: Option<Vec<u8>>,

    event_task: Task<()>,
    probe_task: Task<()>,
    sessions_task: Task<()>,
    session_index_task: Task<()>,
    session_search_task: Task<()>,
    worktree_roots_task: Task<()>,
    skills_task: Task<()>,
    pending_delete_timer: Task<()>,
    read_only_load_task: Task<()>,
    interaction_timeout_task: Task<()>,
    _subscriptions: Vec<Subscription>,
    #[cfg(test)]
    pub(crate) test_sessions_env: Option<HashMap<std::ffi::OsString, std::ffi::OsString>>,
}

impl AgentPanelState {
    pub(in crate::workspace) fn new(
        font_size: Pixels,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let session_filter =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("agent.search_sessions")));
        let session_manager_filter = cx
            .new(|cx| InputState::new(window, cx).placeholder(t!("agent.session_manager_search")));
        let file_picker_filter =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("agent.search_files")));
        let session_rename_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("agent.rename_placeholder")));
        let composer_input = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx)
                .auto_grow(1, 6)
                .submit_on_enter(true)
                .line_commands()
                .placeholder(t!("agent.composer_placeholder"));
            if let Some(handler) = crate::workspace::markdown_editing::newline_edit_handler() {
                state.set_newline_edit_handler(handler);
            }
            state
        });

        let filter_sub = cx.subscribe(&session_filter, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.agent_panel.session_picker_pinned_key = None;
                this.agent_panel.session_picker_pending_scroll_sync = false;
                this.agent_panel.session_picker_keyboard_preview.clear();
                this.agent_panel
                    .session_picker_scroll
                    .set_offset(point(px(0.), px(0.)));
                let has_query = !this
                    .agent_panel
                    .session_filter
                    .read(cx)
                    .value()
                    .trim()
                    .is_empty();
                this.agent_panel.session_picker_selected = if has_query { Some(0) } else { None };
                this.agent_panel.sessions_auto_load_pages = 0;
                this.run_agent_session_search(cx);
                this.maybe_auto_load_more_agent_sessions(cx);
                this.sync_session_picker_selection(cx);
                cx.notify();
            }
        });
        let manager_filter_sub = cx.subscribe(
            &session_manager_filter,
            |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.agent_panel.session_manager_pinned_key = None;
                    this.agent_panel.session_manager_pending_scroll_sync = false;
                    this.agent_panel
                        .session_manager_scroll
                        .set_offset(point(px(0.), px(0.)));
                    let has_query = !this
                        .agent_panel
                        .session_manager_filter
                        .read(cx)
                        .value()
                        .trim()
                        .is_empty();
                    this.agent_panel.session_manager_highlighted =
                        if has_query { Some(0) } else { None };
                    this.agent_panel.session_manager_confirm_batch_delete = false;
                    this.agent_panel.sessions_auto_load_pages = 0;
                    this.run_agent_session_search(cx);
                    this.maybe_auto_load_more_agent_sessions(cx);
                    this.sync_session_manager_selection(cx);
                    cx.notify();
                }
            },
        );
        let file_filter_sub =
            cx.subscribe(&file_picker_filter, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.agent_panel.file_picker_selected = 0;
                    cx.notify();
                }
            });
        let rename_sub = cx.subscribe_in(
            &session_rename_input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    this.commit_rename_agent_session(window, cx);
                }
                InputEvent::Blur => {
                    if this.agent_panel.renaming_session {
                        this.cancel_rename_agent_session(window, cx);
                    }
                }
                _ => {}
            },
        );
        let composer_sub = cx.subscribe_in(
            &composer_input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    if let Some(idx) = this.agent_panel.prompt_history_cursor
                        && this
                            .agent_panel
                            .prompt_history
                            .get(idx)
                            .is_none_or(|entry| {
                                entry.as_str()
                                    != this.agent_panel.composer_input.read(cx).value().as_ref()
                            })
                    {
                        this.agent_panel.prompt_history_cursor = None;
                        this.agent_panel.prompt_history_draft.clear();
                    }
                    if !std::mem::take(&mut this.agent_panel.suppress_next_completion_update) {
                        this.update_composer_completion(window, cx);
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { secondary, shift } => {
                    if !*shift {
                        if *secondary && this.agent_panel.is_streaming_or_active() {
                            this.send_agent_prompt_immediately(window, cx);
                        } else {
                            let delivery = if this.agent_panel.is_streaming_or_active() {
                                DeliveryMode::Steer
                            } else {
                                DeliveryMode::Normal
                            };
                            this.send_agent_prompt(delivery, window, cx);
                        }
                    }
                }
                InputEvent::Focus => {
                    cx.notify();
                }
                InputEvent::Blur => {
                    this.agent_panel.completion = None;
                    cx.notify();
                }
                _ => {}
            },
        );

        let transcript_list = ListState::new(0, ListAlignment::Top, TRANSCRIPT_OVERDRAW)
            .with_width_independent_heights();
        let workspace_weak = cx.weak_entity();
        let header_view = cx.new(|_| thread::AgentHeaderView(workspace_weak.clone()));
        let bottom_chrome_view =
            cx.new(|_| thread::AgentBottomChromeView::new(workspace_weak.clone()));
        let transcript_view =
            cx.new(|cx| AgentTranscriptView::new(workspace_weak, transcript_list, font_size, cx));

        Self {
            hub: AgentRuntime::hub(cx),
            active_handle: None,
            run_state: AgentRunState::Idle,
            capabilities: AgentCapabilities::default(),
            snapshot: AgentSessionSnapshot::default(),
            models: Vec::new(),
            thinking_levels: Vec::new(),
            thinking_level_choices: Vec::new(),
            available_commands: Vec::new(),
            local_skills: Vec::new(),
            skills_project_key: None,
            modes: Vec::new(),
            current_mode_id: None,
            config_options: Vec::new(),
            plan_entries: Vec::new(),
            plan_collapsed: false,
            transcript: Vec::new(),
            steering_queue: Vec::new(),
            follow_up_queue: Vec::new(),
            local_queued_prompts: Vec::new(),
            pending_immediate_prompt: None,
            usage: None,
            fork_messages: Vec::new(),
            pending_interaction: None,
            pending_interaction_queue: VecDeque::new(),
            interaction_input: None,
            interaction_input_sub: None,
            interaction_form: None,
            interaction_deadline: None,
            interaction_focus: cx.focus_handle(),
            panel_focus: cx.focus_handle(),
            transcript_focus: cx.focus_handle(),
            extension_statuses: BTreeMap::new(),
            extension_widgets: BTreeMap::new(),
            last_error: None,
            title_override: None,
            renaming_session: false,
            session_rename_input,
            session_loading: false,
            probes: Vec::new(),
            probe_error: None,
            probing: false,
            remote_unsupported: false,
            remote_disconnected: false,
            remote_agent_config: None,
            probed_project_key: None,
            probed_remote: None,
            sessions: Vec::new(),
            sessions_loading: false,
            sessions_loading_more: false,
            sessions_next_cursor: None,
            sessions_auto_load_pages: 0,
            sessions_show_all_projects: false,
            sessions_last_fetched: None,
            sessions_error: None,
            picker_worktree_count: 1,
            picker_worktree_roots: Vec::new(),
            session_picker_open: false,
            session_picker_selected: None,
            session_picker_pinned_key: None,
            session_picker_pending_scroll_sync: false,
            session_picker_scroll: ScrollHandle::new(),
            session_picker_keyboard_preview: sessions::SessionPickerKeyboardPreview::default(),
            session_filter,
            indexed_sessions: HashMap::new(),
            indexed_catalog: Vec::new(),
            session_search_results: None,
            session_search_query_applied: String::new(),
            session_search_generation: 0,
            session_index_stats: SessionIndexStats::default(),
            sessions_indexing: false,
            session_manager_open: false,
            session_manager_motion: None,
            session_manager_filter,
            session_manager_scroll: ScrollHandle::new(),
            session_manager_preview_scroll: ScrollHandle::new(),
            session_manager_highlighted: None,
            session_manager_pinned_key: None,
            session_manager_pending_scroll_sync: false,
            session_manager_selected_ids: BTreeSet::new(),
            session_manager_last_checked_idx: None,
            session_manager_confirm_batch_delete: false,
            session_manager_show_all_projects: false,
            session_manager_focus: cx.focus_handle(),
            session_manager_preview_views: None,
            pending_acp_delete_queue: VecDeque::new(),
            acp_delete_in_flight: false,
            acp_delete_batch_had_work: false,
            file_picker_open: false,
            file_picker_selected: 0,
            file_picker_scroll: ScrollHandle::new(),
            file_picker_filter,
            composer_input,
            attachments: Vec::new(),
            next_image_attachment_id: 1,
            pending_edit: None,
            pending_edit_cleanup: None,
            read_only_session: None,
            pending_fork_read_only_backup: None,
            pending_delete_session: None,
            completion: None,
            suppress_next_completion_update: false,
            completion_scroll: ScrollHandle::new(),
            completion_file_cache: std::cell::RefCell::new(None),
            file_picker_cache: std::cell::RefCell::new(None),
            interaction_selected: 0,
            tool_repo_paths: HashMap::new(),
            header_view,
            transcript_view,
            bottom_chrome_view,
            pending_deeplink: None,
            width_drag: None,
            lean_split_drag: None,
            pending_flash: None,
            previous_focus: None,
            background_sessions: HashMap::new(),
            active_session_key: None,
            usage_popover_open: false,
            abort_in_flight: false,
            prompt_in_flight: false,
            applied_prefs_mask: 0,
            pref_model_in_flight: false,
            pending_pref_rollbacks: PendingPrefRollbacks::default(),
            last_submitted_draft: None,
            prompt_history: Vec::new(),
            prompt_history_cursor: None,
            prompt_history_draft: String::new(),
            profile_prefs_cache: HashMap::new(),
            idle_switch_backup: None,
            subagents: BTreeMap::new(),
            subagent_order: Vec::new(),
            focused_subagent_id: None,
            subagents_strip_collapsed: false,
            main_draft_text: String::new(),
            main_draft_attachments: Vec::new(),
            session_is_fresh_empty_acp: false,
            last_worktree_key: None,
            event_task: Task::ready(()),
            probe_task: Task::ready(()),
            sessions_task: Task::ready(()),
            session_index_task: Task::ready(()),
            session_search_task: Task::ready(()),
            worktree_roots_task: Task::ready(()),
            skills_task: Task::ready(()),
            pending_delete_timer: Task::ready(()),
            read_only_load_task: Task::ready(()),
            interaction_timeout_task: Task::ready(()),
            _subscriptions: vec![
                filter_sub,
                manager_filter_sub,
                file_filter_sub,
                rename_sub,
                composer_sub,
            ],
            #[cfg(test)]
            test_sessions_env: None,
        }
    }

    pub(crate) fn focused_subagent(&self) -> Option<&SubagentViewState> {
        self.focused_subagent_id
            .as_deref()
            .and_then(|sid| self.subagents.get(sid))
    }

    pub(crate) fn is_composer_read_only(&self) -> bool {
        self.read_only_session.is_some()
            || self.pending_fork_read_only_backup.is_some()
            || self
                .focused_subagent()
                .is_some_and(|sub| !sub.info.capabilities.can_prompt)
    }

    pub(crate) fn is_streaming_or_active(&self) -> bool {
        self.snapshot.is_streaming
            || self.prompt_in_flight
            || matches!(
                self.run_state,
                AgentRunState::Streaming
                    | AgentRunState::Compacting
                    | AgentRunState::Retrying { .. }
            )
    }

    pub(crate) fn has_active_or_unsent(&self, cx: &App) -> bool {
        self.is_streaming_or_active()
            || self.subagents.values().any(|s| s.is_active())
            || matches!(self.run_state, AgentRunState::Starting)
            || self.session_loading
            || self.pending_interaction.is_some()
            || !self.pending_interaction_queue.is_empty()
            || !self.local_queued_prompts.is_empty()
            || self.pending_immediate_prompt.is_some()
            || self
                .pending_edit
                .as_ref()
                .is_some_and(|e| e.submitting.is_some())
            || !self.composer_input.read(cx).value().trim().is_empty()
            || !self.attachments.is_empty()
            || !self.main_draft_text.trim().is_empty()
            || !self.main_draft_attachments.is_empty()
    }

    pub(crate) fn needs_attention(&self) -> bool {
        self.pending_interaction.is_some()
            || !self.pending_interaction_queue.is_empty()
            || matches!(self.run_state, AgentRunState::Failed(_))
            || self.subagents.values().any(|s| s.needs_attention())
    }

    pub(crate) fn any_session_running(&self) -> bool {
        self.is_streaming_or_active()
            || self.subagents.values().any(|s| s.is_active())
            || self.background_sessions.values().any(|bg| {
                bg.is_streaming_or_active() || bg.subagents.values().any(|s| s.is_active())
            })
    }

    pub(crate) fn any_session_needs_attention(&self) -> bool {
        self.needs_attention()
            || self
                .background_sessions
                .values()
                .any(|bg| bg.needs_attention())
    }

    #[allow(dead_code)]
    pub(crate) fn total_pending_interactions(&self) -> usize {
        (if self.pending_interaction.is_some() {
            1
        } else {
            0
        }) + self.pending_interaction_queue.len()
    }

    pub(crate) fn clear_active_interaction(&mut self) {
        self.pending_interaction = None;
        self.interaction_input = None;
        self.interaction_input_sub = None;
        self.interaction_form = None;
        self.interaction_deadline = None;
        self.interaction_timeout_task = Task::ready(());
        self.interaction_selected = 0;
    }

    fn reset_session_view_state(&mut self, cx: &mut Context<Workspace>) {
        self.run_state = AgentRunState::Idle;
        self.capabilities = AgentCapabilities::default();
        self.snapshot = AgentSessionSnapshot::default();
        self.models.clear();
        self.thinking_levels.clear();
        self.thinking_level_choices.clear();
        self.available_commands.clear();
        self.modes.clear();
        self.current_mode_id = None;
        self.config_options.clear();
        self.plan_entries.clear();
        self.plan_collapsed = false;
        self.transcript.clear();
        self.steering_queue.clear();
        self.follow_up_queue.clear();
        self.local_queued_prompts.clear();
        self.pending_immediate_prompt = None;
        self.usage = None;
        self.fork_messages.clear();
        self.clear_active_interaction();
        self.pending_interaction_queue.clear();
        self.extension_statuses.clear();
        self.extension_widgets.clear();
        self.last_error = None;
        self.title_override = None;
        self.renaming_session = false;
        self.session_loading = false;
        self.pending_edit = None;
        self.pending_edit_cleanup = None;
        self.read_only_session = None;
        self.pending_fork_read_only_backup = None;
        self.pending_delete_session = None;
        self.pending_delete_timer = Task::ready(());
        self.read_only_load_task = Task::ready(());
        self.completion = None;
        self.completion_file_cache.borrow_mut().take();
        self.file_picker_open = false;
        self.file_picker_cache.borrow_mut().take();
        self.tool_repo_paths.clear();
        self.active_session_key = None;
        self.usage_popover_open = false;
        self.abort_in_flight = false;
        self.prompt_in_flight = false;
        self.applied_prefs_mask = 0;
        self.pref_model_in_flight = false;
        self.pending_pref_rollbacks.clear();
        self.last_submitted_draft = None;
        self.prompt_history.clear();
        self.prompt_history_cursor = None;
        self.prompt_history_draft.clear();
        self.idle_switch_backup = None;
        self.subagents.clear();
        self.subagent_order.clear();
        self.focused_subagent_id = None;
        self.subagents_strip_collapsed = false;
        self.main_draft_text.clear();
        self.main_draft_attachments.clear();
        self.session_is_fresh_empty_acp = false;
        self.transcript_view.update(cx, |view, cx| {
            view.set_streaming(false, cx);
            view.set_editing_from(None, cx);
            view.reset_all(&[], None, cx);
        });
    }

    pub(crate) fn request_scroll_to_bottom(&self, force: bool, cx: &mut Context<Workspace>) {
        if force {
            self.transcript_view
                .update(cx, |view, cx| view.scroll_to_bottom(cx));
        }
    }

    pub(crate) fn record_prompt_history(&mut self, entry: &str) {
        let trimmed = entry.trim();
        if !trimmed.is_empty() && self.prompt_history.last().map(String::as_str) != Some(trimmed) {
            self.prompt_history.push(trimmed.to_owned());
        }
        self.prompt_history_cursor = None;
        self.prompt_history_draft.clear();
    }
}

impl Drop for AgentPanelState {
    fn drop(&mut self) {
        if let Some(handle) = self.active_handle.take() {
            _ = handle.driver.send(AgentCommand::Shutdown);
            self.hub.remove(handle.id);
        }
        for (id, bg) in self.background_sessions.drain() {
            _ = bg.handle.driver.send(AgentCommand::Shutdown);
            self.hub.remove(id);
        }
    }
}

pub(super) fn attach_agent_path_hover(
    trigger: Stateful<Div>,
    workspace: WeakEntity<Workspace>,
    repository: Option<Arc<crate::repository::Repository>>,
    path: String,
    line: Option<u32>,
    placement: Placement,
) -> Stateful<Div> {
    let menu_ws = workspace.clone();
    let menu_path = path.clone();
    trigger
        .on_aux_click(move |event, window, cx| {
            if event.is_right_click() {
                cx.stop_propagation();
                show_agent_repo_path_context_menu(
                    menu_ws.clone(),
                    menu_path.clone(),
                    line,
                    event.position(),
                    window,
                    cx,
                );
            }
        })
        .managed_interactive_tooltip(move |bounds, _, _| {
            let target = match line {
                Some(line) => format!("{path}#L{line}"),
                None => path.clone(),
            };
            let source = crate::docs::link_preview::LinkPreviewSource::for_agent(
                repository.clone(),
                workspace.clone(),
            );
            let target_shared = SharedString::from(target);
            let view = OnceCell::new();
            Some(
                TooltipRequest::new(bounds, move |window, cx| {
                    view.get_or_init(|| source.agent_link_tooltip_view(&target_shared, window, cx))
                        .clone()
                })
                .with_placement(placement),
            )
        })
}

pub(crate) fn clamp_agent_width(
    desired: f32,
    viewport_width: Pixels,
    tree_width: Option<Pixels>,
) -> f32 {
    let viewport = f32::from(viewport_width).max(MIN_AGENT_WIDTH);
    let content_width = (viewport - tree_width.map_or(0.0, f32::from)).max(MIN_AGENT_WIDTH);
    let max_by_viewport = viewport * MAX_AGENT_VIEWPORT_FRACTION;
    let max_by_comfort = (content_width - EDITOR_COMFORT_WIDTH).max(MIN_AGENT_WIDTH);
    let max_width = max_by_viewport.min(max_by_comfort).max(MIN_AGENT_WIDTH);
    desired.clamp(MIN_AGENT_WIDTH, max_width)
}

pub(crate) fn expanded_agent_width(viewport_width: Pixels, tree_width: Option<Pixels>) -> f32 {
    let viewport = f32::from(viewport_width).max(MIN_AGENT_WIDTH);
    let content_width = (viewport - tree_width.map_or(0.0, f32::from)).max(MIN_AGENT_WIDTH);
    let max_width = (viewport * MAX_AGENT_VIEWPORT_FRACTION).max(MIN_AGENT_WIDTH);
    (content_width * EXPANDED_CONTENT_FRACTION)
        .max(DEFAULT_AGENT_WIDTH)
        .min(max_width)
}

impl Workspace {
    pub(in crate::workspace) fn agent_panel_open(&self) -> bool {
        !self.standalone_state.standalone
            && self.repository.is_some()
            && self.session.agent_open == Some(true)
    }

    pub(in crate::workspace) fn agent_rail_width(&self, window: &Window) -> Pixels {
        let viewport = window.viewport_size().width;
        let tree_width = self.visible_file_tree_width(viewport);
        if self.agent_panel.width_drag.is_none() && self.session.agent_expanded == Some(true) {
            return px(expanded_agent_width(viewport, tree_width));
        }
        let desired = self
            .agent_panel
            .width_drag
            .or(self.session.agent_width)
            .unwrap_or(DEFAULT_AGENT_WIDTH);
        px(clamp_agent_width(desired, viewport, tree_width))
    }

    pub(in crate::workspace) fn agent_lean_split_fraction(&self) -> f32 {
        self.agent_panel
            .lean_split_drag
            .or(self.session.agent_lean_split)
            .unwrap_or(DEFAULT_AGENT_LEAN_SPLIT)
            .clamp(MIN_AGENT_LEAN_SPLIT, MAX_AGENT_LEAN_SPLIT)
    }

    pub(in crate::workspace) fn set_agent_rail_width(
        &mut self,
        desired: f32,
        viewport_width: Pixels,
        tree_width: Option<Pixels>,
    ) {
        let clamped = clamp_agent_width(desired, viewport_width, tree_width);
        let value = ((clamped - DEFAULT_AGENT_WIDTH).abs() > 0.5).then_some(clamped);
        if self.session.agent_width != value || self.session.agent_expanded.is_some() {
            self.session.agent_width = value;
            self.session.agent_expanded = None;
            self.window_session.session_revision += 1;
        }
    }

    pub(in crate::workspace) fn set_agent_lean_split_fraction(&mut self, fraction: f32) {
        let clamped = fraction.clamp(MIN_AGENT_LEAN_SPLIT, MAX_AGENT_LEAN_SPLIT);
        let value = ((clamped - DEFAULT_AGENT_LEAN_SPLIT).abs() > 0.0001).then_some(clamped);
        if self.session.agent_lean_split != value {
            self.session.agent_lean_split = value;
            self.window_session.session_revision += 1;
        }
    }

    pub(in crate::workspace) fn finish_agent_resize(
        &mut self,
        event: &MouseUpEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if event.button != MouseButton::Left {
            return;
        }
        let mut changed = false;
        if let Some(width) = self.agent_panel.width_drag.take() {
            let viewport = window.viewport_size().width;
            let tree_width = self.visible_file_tree_width(viewport);
            self.set_agent_rail_width(width, viewport, tree_width);
            changed = true;
        }
        if let Some(fraction) = self.agent_panel.lean_split_drag.take() {
            self.set_agent_lean_split_fraction(fraction);
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    fn remote_agent_config(&self) -> Option<&crate::agent::RemoteAgentConfig> {
        let repo = self.repository.as_ref()?;
        if repo.ssh.is_none() {
            return None;
        }
        self.agent_panel
            .remote_agent_config
            .as_ref()
            .or(repo.remote_agent_config.as_ref())
    }

    pub(in crate::workspace) fn effective_agent_settings(&self) -> AgentSettings {
        let local = &self.config.current().agent;
        match self.remote_agent_config() {
            Some(remote) => local.for_remote(remote),
            None => local.clone(),
        }
    }

    fn invalidate_acp_pool_for_profiles(
        &self,
        endpoint_key: &crate::agent::acp::AcpEndpointKey,
        profiles: &[AgentProfile],
    ) {
        let acp_configs: Vec<_> = profiles
            .iter()
            .filter(|profile| profile.protocol == AgentProtocol::Acp)
            .map(|profile| (&profile.command, &profile.args, &profile.env))
            .collect();
        self.agent_panel.hub.acp_pool().invalidate_matching(|key| {
            key.endpoint == *endpoint_key
                && !acp_configs.iter().any(|(cmd, args, env)| {
                    key.command == **cmd && key.args == **args && key.env == **env
                })
        });
    }

    pub(in crate::workspace) fn active_agent_profile(&self) -> AgentProfile {
        let settings = self.effective_agent_settings();
        self.session
            .agent_profile
            .as_deref()
            .and_then(|id| settings.profile(id))
            .unwrap_or_else(|| settings.default_profile())
    }

    pub(in crate::workspace) fn agent_panel_focused(&self, window: &Window, cx: &App) -> bool {
        self.agent_panel_open()
            && (self.agent_panel.panel_focus.contains_focused(window, cx)
                || self
                    .agent_panel
                    .session_filter
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
                || self
                    .agent_panel
                    .file_picker_filter
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window))
    }

    pub(in crate::workspace) fn agent_panel_composing(&self, cx: &App) -> bool {
        self.agent_panel.composer_input.read(cx).is_composing()
            || self.agent_panel.session_filter.read(cx).is_composing()
            || self.agent_panel.file_picker_filter.read(cx).is_composing()
            || self
                .agent_panel
                .session_rename_input
                .read(cx)
                .is_composing()
            || self
                .agent_panel
                .transcript_view
                .read(cx)
                .search_is_composing(cx)
            || self
                .agent_panel
                .interaction_input
                .as_ref()
                .is_some_and(|input| input.read(cx).is_composing())
            || self
                .agent_panel
                .interaction_form
                .as_ref()
                .is_some_and(|form| {
                    form.text_inputs
                        .values()
                        .any(|input| input.read(cx).is_composing())
                })
    }

    pub(in crate::workspace) fn agent_panel_has_modal_overlay(&self, cx: &App) -> bool {
        self.agent_panel_composing(cx)
            || self.agent_panel.session_picker_open
            || self.agent_panel.session_manager_open
            || self.agent_panel.file_picker_open
            || self.agent_panel.renaming_session
            || self.agent_panel.completion.is_some()
            || self.agent_panel.usage_popover_open
    }

    pub(in crate::workspace) fn agent_panel_text_input_focused(
        &self,
        window: &Window,
        cx: &App,
    ) -> bool {
        self.agent_panel
            .composer_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
            || self
                .agent_panel
                .session_filter
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .agent_panel
                .session_manager_filter
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .agent_panel
                .file_picker_filter
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .agent_panel
                .session_rename_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .agent_panel
                .transcript_view
                .read(cx)
                .search_has_focus(window, cx)
            || self
                .agent_panel
                .interaction_input
                .as_ref()
                .is_some_and(|input| input.read(cx).focus_handle(cx).is_focused(window))
            || self
                .agent_panel
                .interaction_form
                .as_ref()
                .is_some_and(|form| {
                    form.text_inputs
                        .values()
                        .any(|input| input.read(cx).focus_handle(cx).is_focused(window))
                })
    }

    pub(in crate::workspace) fn agent_transcript_focused(&self, window: &Window, cx: &App) -> bool {
        self.agent_panel_open()
            && !self.agent_panel_text_input_focused(window, cx)
            && !self.agent_panel.interaction_focus.is_focused(window)
            && !self.agent_panel_has_modal_overlay(cx)
            && self.agent_panel.panel_focus.contains_focused(window, cx)
    }

    pub(in crate::workspace) fn open_agent_find(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.agent_panel_open()
            || self.agent_panel.session_picker_open
            || self.agent_panel.session_manager_open
            || self.agent_panel.file_picker_open
        {
            return;
        }
        let history = self.agent_find_history();
        let view = self.agent_panel.transcript_view.clone();
        view.update(cx, |tv, cx| tv.set_find_history(history, cx));
        AgentTranscriptView::open_find(&view, window, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn step_agent_find_match(
        &mut self,
        previous: bool,
        cx: &mut Context<Self>,
    ) {
        let view = self.agent_panel.transcript_view.clone();
        AgentTranscriptView::step_find_match(&view, previous, cx);
    }

    pub(in crate::workspace) fn focus_agent_transcript(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_panel.transcript_focus.focus(window, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn focus_agent_interaction(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.agent_panel.pending_interaction.is_none() {
            return false;
        }
        if let Some(input) = self.agent_panel.interaction_input.clone() {
            input.update(cx, |state, cx| {
                state.focus(window, cx);
            });
        } else if let Some(first_input) =
            self.agent_panel
                .pending_interaction
                .as_ref()
                .and_then(|req| match req {
                    InteractionRequest::Form { fields, .. } => fields.first().and_then(|field| {
                        matches!(
                            field.kind,
                            FormFieldKind::Text { .. } | FormFieldKind::Number { .. }
                        )
                        .then(|| {
                            self.agent_panel
                                .interaction_form
                                .as_ref()
                                .and_then(|form| form.text_inputs.get(&field.name).cloned())
                        })
                        .flatten()
                    }),
                    _ => None,
                })
        {
            first_input.update(cx, |state, cx| {
                state.focus(window, cx);
            });
        } else {
            self.agent_panel.interaction_focus.focus(window, cx);
        }
        cx.notify();
        true
    }

    pub(in crate::workspace) fn focus_open_agent_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.agent_panel_open() {
            return;
        }
        if self.session.agent_lean_layout == Some(RightInspectorLayout::Tabbed)
            && self.session.agent_lean_active_tab != Some(RightInspectorTab::Agent)
        {
            self.session.agent_lean_active_tab = Some(RightInspectorTab::Agent);
            self.window_session.session_revision += 1;
        }
        if self.focus_agent_interaction(window, cx) {
            return;
        }
        if self.agent_panel.is_composer_read_only() {
            self.focus_agent_transcript(window, cx);
            return;
        }
        self.focus_agent_composer(window, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn toggle_agent_panel_action(
        &mut self,
        _: &ToggleAgentPanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.repository_overlay_open()
            || self.tab_bar.confirming_close
            || window.has_active_dialog(cx)
        {
            return;
        }
        self.toggle_agent_panel(window, cx);
    }

    pub(in crate::workspace) fn toggle_agent_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.standalone_state.standalone || self.repository.is_none() {
            return;
        }
        let opening = !self.agent_panel_open();
        if opening {
            if let Some(prev) = window
                .focused(cx)
                .filter(|_| !self.agent_panel_focused(window, cx))
            {
                self.agent_panel.previous_focus = Some(prev);
            }
            self.session.agent_open = Some(true);
            self.window_session.session_revision += 1;
            if self.session.agent_lean_layout == Some(RightInspectorLayout::Tabbed) {
                self.session.agent_lean_active_tab = Some(RightInspectorTab::Agent);
            }
            self.ensure_agent_started(window, cx);
            self.focus_open_agent_panel(window, cx);
        } else {
            let should_restore_focus =
                self.agent_panel_focused(window, cx) || window.focused(cx).is_none();
            let previous = self.agent_panel.previous_focus.take();
            self.session.agent_open = Some(false);
            self.window_session.session_revision += 1;
            self.agent_panel.session_picker_open = false;
            self.agent_panel.file_picker_open = false;
            self.agent_panel.completion = None;
            self.agent_panel.renaming_session = false;
            if should_restore_focus {
                self.focus_workspace_content(previous, window, cx);
            }
        }
        super::app_menu::sync_app_menus(cx);
        cx.notify();
    }

    pub(in crate::workspace) fn new_agent_session_action(
        &mut self,
        _: &NewAgentSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_agent_panel_and_focus(window, cx);
        self.start_new_agent_session(window, cx);
    }

    pub(in crate::workspace) fn manage_agent_sessions_action(
        &mut self,
        _: &ManageAgentSessions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_agent_session_manager(window, cx);
    }

    pub(in crate::workspace) fn focus_agent_composer_action(
        &mut self,
        _: &FocusAgentComposer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_agent_panel_and_focus(window, cx);
    }

    pub(in crate::workspace) fn send_selection_to_agent_action(
        &mut self,
        _: &SendSelectionToAgent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.attach_active_selection_to_agent(true, window, cx);
    }

    pub(in crate::workspace) fn send_active_file_to_agent_action(
        &mut self,
        _: &SendActiveFileToAgent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.active_file() else {
            return;
        };
        if super::untitled::is_untitled(&file.path) {
            return;
        }
        let path = file.path.clone();
        self.attach_path_to_agent(&path, true, window, cx);
    }

    pub(in crate::workspace) fn send_lean_goal_to_agent_action(
        &mut self,
        _: &SendLeanGoalToAgent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((path, line, text)) = self.live_lean_goal_for_agent() else {
            return;
        };
        self.send_lean_goal_to_agent(path, line, text, window, cx);
    }

    pub(in crate::workspace) fn open_agent_panel_and_focus(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.standalone_state.standalone || self.repository.is_none() {
            return;
        }
        if self.session.agent_open != Some(true) {
            if let Some(prev) = window
                .focused(cx)
                .filter(|_| !self.agent_panel_focused(window, cx))
            {
                self.agent_panel.previous_focus = Some(prev);
            }
            self.session.agent_open = Some(true);
            self.window_session.session_revision += 1;
        }
        if self.session.agent_lean_layout == Some(RightInspectorLayout::Tabbed) {
            self.session.agent_lean_active_tab = Some(RightInspectorTab::Agent);
        }
        self.ensure_agent_started(window, cx);
        self.focus_open_agent_panel(window, cx);
        super::app_menu::sync_app_menus(cx);
        cx.notify();
    }

    pub(in crate::workspace) fn focus_agent_composer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.agent_panel.composer_input.clone();
        input.update(cx, |state, cx| {
            state.focus(window, cx);
        });
    }

    pub(in crate::workspace) fn send_lean_goal_to_agent(
        &mut self,
        path: PathBuf,
        line_1_based: u32,
        state_text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rel_path = self.agent_display_path(&path);
        let attachment = ContextAttachment::LeanGoal {
            path: rel_path,
            line: line_1_based,
            state_text,
        };
        if !self.agent_panel.attachments.contains(&attachment) {
            self.agent_panel.attachments.push(attachment);
        }
        self.open_agent_panel_and_focus(window, cx);
    }

    fn active_editor_selection_details(
        &self,
        cx: &App,
    ) -> Option<(PathBuf, String, u32, u32, String, bool)> {
        let file = self.active_file()?;
        let file_path = file.path.clone();
        let path = self.agent_display_path(&file_path);
        let editor = file.editor.read(cx);
        let vim_visual = self.config.current().keyboard.vim_mode && file.vim.mode().visual();
        let (start_line, end_line, selected_text) = if vim_visual {
            file.vim.selection_for_agent(editor)?
        } else {
            let range = editor.selected_range();
            if range.is_empty() {
                return None;
            }
            let text = editor.text();
            let selected_text = text.slice(range.start..range.end).to_string();
            let start_pos = text.offset_to_position(range.start);
            let end_pos = text.offset_to_position(range.end);
            let adjusted_end = if end_pos.character == 0 && range.end > range.start {
                let before = text
                    .slice(range.start..range.end)
                    .to_string()
                    .trim_end_matches(['\r', '\n'])
                    .len();
                text.offset_to_position(range.start + before)
            } else {
                end_pos
            };
            (start_pos.line + 1, adjusted_end.line + 1, selected_text)
        };
        Some((
            file_path,
            path,
            start_line,
            end_line,
            selected_text,
            vim_visual,
        ))
    }

    pub(super) fn active_file_mention_target(&self, cx: &App) -> Option<(String, Option<String>)> {
        if self.view == WorkspaceView::Docs
            && let Some(doc) = &self.doc
        {
            return Some((self.agent_display_path(&doc.read(cx).path), None));
        }
        if let Some(file) = self.active_file() {
            let path = self.agent_display_path(&file.path);
            let with_line = if let Some((_, _, start_line, end_line, _, _)) =
                self.active_editor_selection_details(cx)
            {
                if start_line == end_line {
                    format!("{path}:{start_line}")
                } else {
                    format!("{path}:{start_line}-{end_line}")
                }
            } else {
                let line = file.editor.read(cx).cursor_position().line + 1;
                format!("{path}:{line}")
            };
            return Some((path, Some(with_line)));
        }
        self.doc
            .as_ref()
            .map(|doc| (self.agent_display_path(&doc.read(cx).path), None))
    }

    pub(in crate::workspace) fn attach_active_selection_to_agent(
        &mut self,
        open_and_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((file_path, path, start_line, end_line, selected_text, vim_visual)) =
            self.active_editor_selection_details(cx)
        else {
            return;
        };
        let attachment = ContextAttachment::Selection {
            path,
            start_line,
            end_line,
            text: selected_text,
        };
        if !self.agent_panel.attachments.contains(&attachment) {
            self.agent_panel.attachments.push(attachment);
        }
        if vim_visual && let Some(file) = self.files.get_mut(&file_path) {
            file.vim.exit_visual(&file.editor, cx);
        }
        if open_and_focus {
            self.open_agent_panel_and_focus(window, cx);
        } else {
            self.focus_open_agent_panel(window, cx);
            cx.notify();
        }
    }

    pub(crate) fn attach_path_to_agent(
        &mut self,
        path: &Path,
        open_and_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.standalone_state.standalone || self.repository.is_none() {
            return;
        }
        let mut display = self.agent_display_path(path);
        if display.is_empty() {
            return;
        }
        if self
            .repository
            .as_ref()
            .is_some_and(|repo| repo.children.contains_key(path))
            && !display.ends_with('/')
        {
            display.push('/');
        }
        let attachment = ContextAttachment::File { path: display };
        if !self.agent_panel.attachments.contains(&attachment) {
            self.agent_panel.attachments.push(attachment);
        }
        if open_and_focus {
            self.open_agent_panel_and_focus(window, cx);
        } else {
            self.focus_agent_composer(window, cx);
            cx.notify();
        }
    }

    pub(in crate::workspace) fn active_editor_has_selection(&self, cx: &App) -> bool {
        let vim_mode = self.config.current().keyboard.vim_mode;
        self.active_file().is_some_and(|file| {
            !file.editor.read(cx).selected_range().is_empty()
                || (vim_mode && file.vim.mode().visual())
        })
    }

    pub(super) fn accepts_agent_drop(&self) -> bool {
        self.agent_panel_open()
            && !self.agent_panel.is_composer_read_only()
            && self.accepts_file_drop()
    }

    pub(super) fn accepts_agent_tree_drag(&self, drag: &TreeDrag) -> bool {
        self.accepts_agent_drop()
            && self
                .repository
                .as_ref()
                .is_some_and(|repo| Arc::ptr_eq(repo, &drag.repo) || repo.same_worktree(&drag.repo))
    }

    pub(super) fn accepts_agent_tab_drag(&self, drag: &TabDrag, entity_id: EntityId) -> bool {
        self.accepts_agent_drop()
            && drag
                .agent_source_in(self, entity_id)
                .is_some_and(|(repo, _)| match (repo, &self.repository) {
                    (Some(source), Some(current)) => source.same_worktree(current),
                    (None, None) => true,
                    _ => false,
                })
    }

    pub(super) fn drop_tree_path_in_agent(
        &mut self,
        drag: &TreeDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.accepts_agent_tree_drag(drag) {
            return;
        }
        let paths: Vec<String> = drag
            .entries
            .iter()
            .filter_map(|entry| {
                let mut display = self.agent_display_path(&entry.path);
                if display.is_empty() {
                    return None;
                }
                if (entry.directory || drag.repo.children.contains_key(&entry.path))
                    && !display.ends_with('/')
                {
                    display.push('/');
                }
                Some(display)
            })
            .collect();
        if paths.is_empty() {
            return;
        }
        self.insert_agent_path(paths.join(" "), window, cx);
    }

    pub(super) fn drop_tab_path_in_agent(
        &mut self,
        drag: &TabDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entity_id = cx.entity_id();
        if !self.accepts_agent_tab_drag(drag, entity_id) {
            return;
        }
        let Some((_, path)) = drag.agent_source_in(self, entity_id) else {
            return;
        };
        let display = self.agent_display_path(path);
        self.insert_agent_path(display, window, cx);
    }

    pub(in crate::workspace) fn agent_composer_accepts_image_paste(
        &self,
        window: &Window,
        cx: &App,
    ) -> bool {
        self.agent_panel_open()
            && !self.agent_panel.is_composer_read_only()
            && self
                .agent_panel
                .composer_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
    }

    pub(in crate::workspace) fn attach_clipboard_image_to_agent(
        &mut self,
        image: Image,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.agent_panel_open() || self.agent_panel.is_composer_read_only() {
            return;
        }
        let virtual_path = PathBuf::from(format!("clipboard.{}", image.format.extension()));
        self.attach_image_bytes_to_agent(
            t!("agent.clipboard_image").into_owned(),
            image.format.mime_type().to_owned(),
            &virtual_path,
            &image.bytes,
            window,
            cx,
        );
    }

    fn attach_image_bytes_to_agent(
        &mut self,
        label: String,
        mime_type: String,
        path_hint: &Path,
        bytes: &[u8],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let base64_data = base64::engine::general_purpose::STANDARD.encode(bytes);
        let scale = window.scale_factor();
        let max_w = (super::image_preview::THUMBNAIL_SIZE.width.as_f32() * scale).ceil() as u32;
        let max_h = (super::image_preview::THUMBNAIL_SIZE.height.as_f32() * scale).ceil() as u32;
        let thumbnail = super::image_preview::decode_preview(
            path_hint,
            bytes,
            cx.svg_renderer(),
            max_w.max(64),
            max_h.max(64),
        )
        .ok()
        .map(|decoded| decoded.image);
        let id = self.agent_panel.next_image_attachment_id;
        self.agent_panel.next_image_attachment_id += 1;
        self.agent_panel.attachments.push(ContextAttachment::Image {
            id,
            label,
            mime_type,
            base64_data,
            thumbnail,
        });
        self.focus_agent_composer(window, cx);
        cx.notify();
    }

    pub(super) fn drop_external_paths_in_agent(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.accepts_agent_drop() || paths.paths().is_empty() {
            return;
        }
        let repo = self.repository.clone();
        let is_remote = repo.as_ref().is_some_and(|repo| repo.ssh.is_some());
        let mut seen = std::collections::BTreeSet::new();
        for original in paths.paths() {
            let resolved = match &repo {
                Some(repo) if repo.ssh.is_none() => repo
                    .local_file_key(original)
                    .or_else(|_| crate::repository::canonical_local_file(original)),
                _ => crate::repository::canonical_local_file(original),
            };
            let path = resolved.unwrap_or_else(|_| crate::paths::simplified(original));
            if is_remote
                && path.is_absolute()
                && crate::image_viewer::is_image(original)
                && let Some(fmt) = crate::image_viewer::format(original)
                && fmt != gpui::ImageFormat::Svg
                && let Ok(bytes) = std::fs::read(original)
            {
                let key = crate::paths::display(&path);
                if seen.insert(key) {
                    self.attach_image_bytes_to_agent(
                        file_name(original).to_owned(),
                        fmt.mime_type().to_owned(),
                        original,
                        &bytes,
                        window,
                        cx,
                    );
                }
                continue;
            }
            let mut display = if path.is_absolute() {
                crate::paths::display(&path)
            } else {
                self.agent_display_path(&path)
            };
            if original.is_dir() && !display.ends_with('/') {
                display.push('/');
            }
            if seen.insert(display.clone()) {
                self.insert_agent_path(display, window, cx);
            }
        }
    }

    pub(super) fn insert_agent_path(
        &mut self,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = path.trim().trim_start_matches("./").to_owned();
        if path.is_empty() {
            return;
        }
        let (value, range) = {
            let state = self.agent_panel.composer_input.read(cx);
            (state.value().to_string(), state.selected_range())
        };
        let start = range.start.min(value.len());
        let end = range.end.min(value.len()).max(start);
        let need_leading_space = value[..start]
            .chars()
            .next_back()
            .is_some_and(|ch| !ch.is_whitespace());
        let need_trailing_space = !value[end..].chars().next().is_some_and(char::is_whitespace);
        let mut insertion = String::new();
        if need_leading_space {
            insertion.push(' ');
        }
        insertion.push_str(&path);
        if need_trailing_space {
            insertion.push(' ');
        }
        self.agent_panel.suppress_next_completion_update = true;
        self.agent_panel.composer_input.update(cx, |input, cx| {
            input.edit_ranges(&[(start..end, insertion)], window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    pub(in crate::workspace) fn agent_display_path(&self, path: &Path) -> String {
        if let Some(repo) = &self.repository
            && let Ok(rel) = path.strip_prefix(&repo.root)
        {
            return rel.to_string_lossy().into_owned();
        }
        path.to_string_lossy().into_owned()
    }

    pub(in crate::workspace) fn on_agent_repository_changed(
        &mut self,
        previous_common_dir: Option<&Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.repository.clone() else {
            self.agent_panel.event_task = Task::ready(());
            self.agent_panel.probe_task = Task::ready(());
            self.agent_panel.sessions_task = Task::ready(());
            self.agent_panel.worktree_roots_task = Task::ready(());
            self.agent_panel.skills_task = Task::ready(());
            if let Some(handle) = self.agent_panel.active_handle.take() {
                _ = handle.driver.send(AgentCommand::Shutdown);
                self.agent_panel.hub.remove(handle.id);
            }
            self.shutdown_all_background_sessions();
            self.agent_panel.reset_session_view_state(cx);
            self.agent_panel.probes.clear();
            self.agent_panel.sessions.clear();
            self.agent_panel.sessions_next_cursor = None;
            self.agent_panel.sessions_auto_load_pages = 0;
            self.agent_panel.sessions_loading_more = false;
            self.agent_panel.sessions_last_fetched = None;
            self.agent_panel.picker_worktree_roots.clear();
            self.agent_panel.completion_file_cache.borrow_mut().take();
            self.agent_panel.file_picker_cache.borrow_mut().take();
            self.agent_panel.local_skills.clear();
            self.agent_panel.skills_project_key = None;
            self.agent_panel.probed_project_key = None;
            self.agent_panel.probed_remote = None;
            self.agent_panel.remote_unsupported = false;
            self.agent_panel.remote_disconnected = false;
            self.agent_panel.remote_agent_config = None;
            self.agent_panel.last_worktree_key = None;
            self.agent_panel.attachments.clear();
            if !self.agent_panel.composer_input.read(cx).value().is_empty() {
                self.agent_panel.suppress_next_completion_update = true;
                self.agent_panel.composer_input.update(cx, |state, cx| {
                    state.set_value("", window, cx);
                });
            }
            self.agent_panel.completion = None;
            let default_langs =
                crate::language::resources::LanguageResources::installed().code_languages();
            let find_history = self.agent_find_history();
            self.agent_panel.transcript_view.update(cx, |view, cx| {
                view.set_code_languages(default_langs, cx);
                view.set_repository(None, cx);
                view.set_find_history(find_history, cx);
            });
            return;
        };

        let code_languages = repo.language_resources().code_languages();
        let find_history = self.agent_find_history();
        self.agent_panel.transcript_view.update(cx, |view, cx| {
            view.set_code_languages(code_languages, cx);
            view.set_repository(Some(repo.clone()), cx);
            view.set_find_history(find_history, cx);
        });

        let project_key = ProjectAgentHub::project_key(&repo);
        let same_project = previous_common_dir == Some(project_key.as_path());
        let is_remote = repo.ssh.is_some();
        let worktree_changed =
            self.agent_panel.last_worktree_key.as_deref() != Some(repo.storage_key());
        self.agent_panel.last_worktree_key = Some(repo.storage_key().to_vec());

        if !same_project
            || self
                .agent_panel
                .probed_remote
                .is_some_and(|was_remote| was_remote != is_remote)
        {
            let had_active = self.agent_panel.active_handle.is_some();
            self.agent_panel.probe_task = Task::ready(());
            self.agent_panel.sessions_task = Task::ready(());
            self.agent_panel.worktree_roots_task = Task::ready(());
            self.agent_panel.skills_task = Task::ready(());
            self.stash_active_session(cx);
            if had_active {
                self.agent_panel.attachments.clear();
                self.agent_panel.composer_input.update(cx, |state, cx| {
                    state.set_value("", window, cx);
                });
            }
            self.agent_panel.reset_session_view_state(cx);
            self.agent_panel.probes.clear();
            self.agent_panel.probe_error = None;
            self.agent_panel.sessions.clear();
            self.agent_panel.sessions_next_cursor = None;
            self.agent_panel.sessions_auto_load_pages = 0;
            self.agent_panel.sessions_loading_more = false;
            self.agent_panel.sessions_last_fetched = None;
            self.agent_panel.picker_worktree_roots.clear();
            self.agent_panel.sessions_error = None;
            self.agent_panel.completion_file_cache.borrow_mut().take();
            self.agent_panel.file_picker_cache.borrow_mut().take();
            self.agent_panel.local_skills.clear();
            self.agent_panel.skills_project_key = None;
            self.agent_panel.probed_project_key = None;
            self.agent_panel.probed_remote = None;
            if !self.agent_panel_open() {
                let slot = self.session.agent_session_path.clone();
                self.restore_agent_draft_for_slot(slot.as_deref(), window, cx);
            }
        }

        if let Some(ssh) = &repo.ssh {
            self.agent_panel.remote_unsupported = !ssh.supports_agent();
            self.agent_panel.remote_disconnected = ssh.failure().is_some();
            self.agent_panel.remote_agent_config = repo.remote_agent_config.clone();
        } else {
            self.agent_panel.remote_unsupported = false;
            self.agent_panel.remote_disconnected = false;
            self.agent_panel.remote_agent_config = None;
        }

        if same_project && self.agent_panel.active_handle.is_none() {
            let active_profile_id = self.active_agent_profile().id;
            if let Some(bg_id) = self.latest_background_session_for_profile(&active_profile_id) {
                self.restore_background_session(bg_id, window, cx);
            } else if worktree_changed && !self.agent_panel_open() {
                let slot = self.session.agent_session_path.clone();
                self.restore_agent_draft_for_slot(slot.as_deref(), window, cx);
            }
        } else if same_project
            && worktree_changed
            && self.agent_panel.focused_subagent_id.is_none()
            && self.agent_panel.pending_edit.is_none()
            && self.agent_panel.read_only_session.is_none()
        {
            let slot = self.active_agent_draft_slot().map(PathBuf::from);
            self.restore_agent_draft_for_slot(slot.as_deref(), window, cx);
        }

        if let Some((profile_id, session_id)) = self.agent_panel.pending_deeplink.take() {
            self.open_agent_deeplink(profile_id, session_id, window, cx);
        } else if self.agent_panel_open() {
            self.ensure_agent_started(window, cx);
        }
    }

    pub(in crate::workspace) fn on_agent_config_changed(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.effective_agent_settings();
        let profiles = settings.effective_profiles();
        let endpoint_key = self
            .repository
            .as_ref()
            .map(|repo| {
                crate::agent::acp::AcpEndpointKey::from_endpoint(&AgentEndpoint::from_repository(
                    repo,
                ))
            })
            .unwrap_or(crate::agent::acp::AcpEndpointKey::Local);
        self.invalidate_acp_pool_for_profiles(&endpoint_key, &profiles);

        let selected_deleted = self
            .session
            .agent_profile
            .as_deref()
            .is_some_and(|id| !profiles.iter().any(|profile| profile.id == id));
        if selected_deleted {
            let default_id = settings.default_profile().id;
            let had_active = self.agent_panel.active_handle.is_some();
            if !self.agent_panel.session_is_fresh_empty_acp
                && let Some(current_profile_id) = self
                    .agent_panel
                    .active_handle
                    .as_ref()
                    .map(|handle| handle.profile.id.clone())
                && let Some(key) = self.current_active_session_key()
                && self.session.agent_last_sessions.get(&current_profile_id) != Some(&key)
            {
                self.session
                    .agent_last_sessions
                    .insert(current_profile_id, key);
            }
            if self
                .agent_panel
                .pending_edit
                .as_ref()
                .is_none_or(|e| e.submitting.is_none())
            {
                self.discard_pending_edit_preserving_original(None, window, cx);
            }
            self.sync_active_agent_draft_to_session(cx);
            self.stash_active_session(cx);
            self.agent_panel.read_only_session = None;
            self.agent_panel.read_only_load_task = Task::ready(());
            self.session.agent_profile = Some(default_id.clone());
            self.clear_agent_session_cache_state();
            self.window_session.session_revision += 1;
            if let Some(bg_id) = self.latest_background_session_for_profile(&default_id) {
                self.restore_background_session(bg_id, window, cx);
                self.refresh_agent_sessions(window, cx);
            } else {
                let last_session = self.restorable_last_session_for_profile(&default_id);
                self.session.agent_session_path = last_session.clone();
                if had_active || self.agent_panel_open() {
                    if had_active {
                        self.agent_panel.attachments.clear();
                        self.agent_panel.composer_input.update(cx, |state, cx| {
                            state.set_value("", window, cx);
                        });
                    }
                    self.spawn_agent_session_preserving_background(last_session, window, cx);
                }
            }
            cx.notify();
        } else {
            let configured = self.active_agent_profile();
            let active_changed = self
                .agent_panel
                .active_handle
                .as_ref()
                .is_some_and(|handle| {
                    handle.profile.id != configured.id
                        || handle.profile.protocol != configured.protocol
                        || handle.profile.command != configured.command
                        || handle.profile.args != configured.args
                        || handle.profile.env != configured.env
                });
            if active_changed
                && !self.agent_panel.has_active_or_unsent(cx)
                && self.agent_panel.transcript.is_empty()
                && self.agent_panel.pending_edit.is_none()
            {
                if let Some(old) = self.agent_panel.active_handle.take() {
                    self.agent_panel.event_task = Task::ready(());
                    _ = old.driver.send(AgentCommand::Shutdown);
                    self.agent_panel.hub.remove(old.id);
                }
                self.agent_panel.reset_session_view_state(cx);
                if self.agent_panel_open() && self.repository.is_some() {
                    let is_remote = self.repository.as_ref().is_some_and(|r| r.ssh.is_some());
                    let session_path = self.restorable_agent_session_path(is_remote);
                    self.spawn_agent_session(session_path, window, cx);
                }
                cx.notify();
            }
        }

        self.agent_panel.probed_project_key = None;
        if self.agent_panel_open() {
            self.refresh_agent_probes(window, cx);
        }
    }

    pub(in crate::workspace) fn ensure_agent_started(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.repository.clone() else {
            return;
        };

        if let Some(ssh) = &repo.ssh {
            self.agent_panel.remote_unsupported = !ssh.supports_agent();
            self.agent_panel.remote_disconnected = ssh.failure().is_some();
            if self.agent_panel.remote_unsupported || self.agent_panel.remote_disconnected {
                self.agent_panel.probing = false;
                cx.notify();
                return;
            }
        } else {
            self.agent_panel.remote_unsupported = false;
            self.agent_panel.remote_disconnected = false;
        }

        let project_key = ProjectAgentHub::project_key(&repo);
        let is_remote = repo.ssh.is_some();
        let needs_probe = self.agent_panel.probed_project_key.as_deref()
            != Some(project_key.as_path())
            || self.agent_panel.probed_remote != Some(is_remote)
            || self.agent_panel.probes.is_empty();

        if self.agent_panel.active_handle.is_none() {
            let active_profile_id = self.active_agent_profile().id;
            if let Some(bg_id) = self.latest_background_session_for_profile(&active_profile_id) {
                self.restore_background_session(bg_id, window, cx);
            }
        }

        if needs_probe && !self.agent_panel.probing {
            self.refresh_agent_probes(window, cx);
        }
        if self.agent_panel.active_handle.is_none() {
            let active_profile = self.active_agent_profile();
            let shell_env = crate::process::try_shell_environment();
            let can_fast_start = !is_remote
                && crate::agent::discovery::resolve_executable(
                    &active_profile.command,
                    shell_env.as_deref(),
                    &active_profile.env,
                )
                .is_some();
            if can_fast_start
                || (!needs_probe
                    && !self.agent_panel.probing
                    && self.active_profile_probe_available())
            {
                let session_path = self.restorable_agent_session_path(is_remote);
                self.spawn_agent_session(session_path, window, cx);
            } else if self.agent_panel.composer_input.read(cx).value().is_empty()
                && self.agent_panel.attachments.is_empty()
            {
                let slot = self.session.agent_session_path.clone();
                self.restore_agent_draft_for_slot(slot.as_deref(), window, cx);
            }
        }

        if self.agent_panel.sessions.is_empty() && !self.agent_panel.sessions_loading {
            self.refresh_agent_sessions(window, cx);
        }

        self.ensure_locator_catalog_warm(window, cx);

        if self.agent_panel.skills_project_key.as_deref() != Some(repo.root.as_path()) {
            self.refresh_agent_local_skills(window, cx);
        }
    }

    fn restorable_agent_session_path(&mut self, is_remote: bool) -> Option<PathBuf> {
        let path = self.session.agent_session_path.clone()?;
        if is_remote || self.active_agent_profile().protocol == AgentProtocol::Acp || path.is_file()
        {
            Some(path)
        } else {
            self.session.agent_session_path = None;
            self.window_session.session_revision += 1;
            None
        }
    }

    fn restorable_last_session_for_profile(&mut self, profile_id: &str) -> Option<PathBuf> {
        let is_remote = self.repository.as_ref().is_some_and(|r| r.ssh.is_some());
        let last_session = self.session.agent_last_sessions.get(profile_id).cloned()?;
        if !is_remote
            && self.active_agent_profile().protocol == AgentProtocol::PiRpc
            && !last_session.is_file()
        {
            self.session.agent_last_sessions.remove(profile_id);
            None
        } else {
            Some(last_session)
        }
    }

    fn active_profile_probe_available(&self) -> bool {
        let active_id = self.active_agent_profile().id;
        self.agent_panel
            .probes
            .iter()
            .find(|probe| probe.profile_id == active_id)
            .is_some_and(|probe| probe.available)
    }

    pub(in crate::workspace) fn refresh_agent_local_skills(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.repository.clone() else {
            return;
        };
        let root_key = repo.root.clone();
        self.agent_panel.skills_project_key = Some(root_key.clone());
        if repo.ssh.is_some() {
            self.agent_panel.local_skills.clear();
            return;
        }
        self.agent_panel.skills_task = cx.spawn_in(window, async move |workspace, cx| {
            let skills = cx
                .background_spawn(
                    async move { crate::agent::discovery::scan_local_skills(&repo.root) },
                )
                .await;
            _ = workspace.update(cx, |this, cx| {
                if this.repository.as_ref().is_some_and(|r| r.root == root_key) {
                    this.agent_panel.local_skills = skills;
                    cx.notify();
                }
            });
        });
    }

    pub(in crate::workspace) fn refresh_agent_probes(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.repository.clone() else {
            return;
        };
        if let Some(ssh) = &repo.ssh {
            self.agent_panel.remote_unsupported = !ssh.supports_agent();
            self.agent_panel.remote_disconnected = ssh.failure().is_some();
            if self.agent_panel.remote_unsupported || self.agent_panel.remote_disconnected {
                self.agent_panel.probing = false;
                cx.notify();
                return;
            }
        }
        let endpoint = AgentEndpoint::from_repository(&repo);
        let endpoint_key = crate::agent::acp::AcpEndpointKey::from_endpoint(&endpoint);
        let local_agent_settings = self.config.current().agent.clone();
        let fallback_remote_config = self.remote_agent_config().cloned();
        let project_key = ProjectAgentHub::project_key(&repo);
        let is_remote = repo.ssh.is_some();

        self.agent_panel.probing = true;
        self.agent_panel.probe_error = None;
        self.agent_panel.probe_task = cx.spawn_in(window, async move |workspace, cx| {
            let (refreshed_remote_config, result) = cx
                .background_spawn(async move {
                    let remote_config = match &endpoint {
                        AgentEndpoint::Remote(ssh) => match ssh.remote_agent_config() {
                            Ok(config) => config,
                            Err(_) => fallback_remote_config,
                        },
                        AgentEndpoint::Local => None,
                    };
                    let settings = match &remote_config {
                        Some(remote) => local_agent_settings.for_remote(remote),
                        None => local_agent_settings,
                    };
                    let profiles = settings.effective_profiles();
                    (remote_config, endpoint.probe_profiles(&profiles))
                })
                .await;
            _ = workspace.update_in(cx, |this, window, cx| {
                let same_repo = this.repository.as_ref().is_some_and(|repo| {
                    ProjectAgentHub::project_key(repo) == project_key
                        && repo.ssh.is_some() == is_remote
                });
                if !same_repo {
                    return;
                }
                this.agent_panel.probing = false;
                this.agent_panel.probed_project_key = Some(project_key);
                this.agent_panel.probed_remote = Some(is_remote);
                if is_remote && this.agent_panel.remote_agent_config != refreshed_remote_config {
                    this.agent_panel.remote_agent_config = refreshed_remote_config;
                    let profiles = this.effective_agent_settings().effective_profiles();
                    this.invalidate_acp_pool_for_profiles(&endpoint_key, &profiles);
                }
                match result {
                    Ok(probes) => {
                        this.agent_panel.probes = probes;
                        this.agent_panel.probe_error = None;
                        if this.agent_panel.active_handle.is_none()
                            && this.agent_panel_open()
                            && this.active_profile_probe_available()
                        {
                            let session_path = this.restorable_agent_session_path(is_remote);
                            this.spawn_agent_session(session_path, window, cx);
                        }
                    }
                    Err(error) => {
                        this.agent_panel.probes.clear();
                        this.agent_panel.probe_error = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        });
    }

    fn clear_agent_session_cache_state(&mut self) {
        self.agent_panel.sessions.clear();
        self.agent_panel.sessions_next_cursor = None;
        self.agent_panel.sessions_auto_load_pages = 0;
        self.agent_panel.sessions_loading_more = false;
        self.agent_panel.sessions_last_fetched = None;
        self.agent_panel.sessions_error = None;
        self.agent_panel.indexed_sessions.clear();
        self.agent_panel.indexed_catalog.clear();
        self.agent_panel.session_search_results = None;
        self.agent_panel.session_search_query_applied.clear();
        self.agent_panel.session_search_generation =
            self.agent_panel.session_search_generation.wrapping_add(1);
        self.agent_panel.session_index_stats = SessionIndexStats::default();
        self.agent_panel.sessions_indexing = false;
        self.agent_panel.session_index_task = Task::ready(());
        self.agent_panel.session_search_task = Task::ready(());
        self.agent_panel.session_picker_selected = None;
        self.agent_panel.session_picker_pinned_key = None;
        self.agent_panel.session_picker_pending_scroll_sync = false;
        self.agent_panel
            .session_picker_scroll
            .set_offset(point(px(0.), px(0.)));
        self.agent_panel.session_manager_selected_ids.clear();
        self.agent_panel.session_manager_last_checked_idx = None;
        self.agent_panel.session_manager_confirm_batch_delete = false;
        self.agent_panel.session_manager_highlighted = None;
        self.agent_panel.session_manager_pinned_key = None;
        self.agent_panel.session_manager_pending_scroll_sync = false;
        self.agent_panel
            .session_manager_scroll
            .set_offset(point(px(0.), px(0.)));
        self.agent_panel.pending_acp_delete_queue.clear();
        self.agent_panel.acp_delete_in_flight = false;
        self.agent_panel.acp_delete_batch_had_work = false;
    }

    pub(super) fn active_endpoint_key(&self) -> String {
        self.repository
            .as_deref()
            .map(endpoint_key_for_repository)
            .unwrap_or_else(|| "local".to_owned())
    }

    fn is_local_codex_profile(&self) -> bool {
        self.repository.as_ref().is_none_or(|r| r.ssh.is_none()) && {
            let p = self.active_agent_profile();
            p.id == "codex" || p.command.contains("codex")
        }
    }

    fn active_session_search_query(&self, cx: &App) -> String {
        if self.agent_panel.session_manager_open {
            self.agent_panel
                .session_manager_filter
                .read(cx)
                .value()
                .trim()
                .to_owned()
        } else if self.agent_panel.session_picker_open {
            self.agent_panel
                .session_filter
                .read(cx)
                .value()
                .trim()
                .to_owned()
        } else {
            String::new()
        }
    }

    pub(super) fn run_agent_session_search(&mut self, cx: &mut Context<Self>) {
        let query = self.active_session_search_query(cx);
        if query.is_empty() {
            self.agent_panel.session_search_results = None;
            self.agent_panel.session_search_query_applied.clear();
            self.agent_panel.session_search_generation =
                self.agent_panel.session_search_generation.wrapping_add(1);
            self.agent_panel.session_search_task = Task::ready(());
            return;
        }
        self.agent_panel.session_search_generation =
            self.agent_panel.session_search_generation.wrapping_add(1);
        let generation = self.agent_panel.session_search_generation;
        let endpoint_key = self.active_endpoint_key();
        let profile_id = self.active_agent_profile().id;
        let index = self.store.agent_session_index();
        let query_bg = query.clone();
        self.agent_panel.session_search_task = cx.spawn(async move |workspace, cx| {
            let result = cx
                .background_spawn(async move {
                    let hits = index.query_sessions(
                        &endpoint_key,
                        &profile_id,
                        &query_bg,
                        SESSION_SEARCH_RESULT_LIMIT,
                    )?;
                    let stats = index.index_stats(&endpoint_key, &profile_id)?;
                    Ok::<_, anyhow::Error>((hits, stats))
                })
                .await;
            _ = workspace.update(cx, |this, cx| {
                if this.agent_panel.session_search_generation != generation {
                    return;
                }
                if let Ok((hits, stats)) = result {
                    for rec in &hits {
                        this.agent_panel
                            .indexed_sessions
                            .insert(rec.summary.id.clone(), rec.clone());
                    }
                    this.agent_panel.session_search_results = Some(hits);
                    this.agent_panel.session_search_query_applied = query;
                    this.agent_panel.session_index_stats = stats;
                    cx.notify();
                }
            });
        });
    }

    fn apply_indexed_catalog(
        &mut self,
        recent: Vec<IndexedSessionRecord>,
        stats: SessionIndexStats,
        cx: &mut Context<Self>,
    ) {
        for rec in &recent {
            self.agent_panel
                .indexed_sessions
                .insert(rec.summary.id.clone(), rec.clone());
        }
        self.agent_panel.indexed_catalog = recent;
        self.agent_panel.session_index_stats = stats;
        if !self.active_session_search_query(cx).is_empty() {
            self.run_agent_session_search(cx);
        }
        self.sync_session_picker_selection(cx);
        self.sync_session_manager_selection(cx);
        self.reconcile_open_session_list_scrolls(cx);
    }

    fn refresh_acp_session_index(&mut self, cx: &mut Context<Self>) {
        let endpoint_key = self.active_endpoint_key();
        let profile = self.active_agent_profile();
        let profile_id = profile.id.clone();
        let is_local_codex = self.is_local_codex_profile();
        let index = self.store.agent_session_index();
        #[cfg(test)]
        let test_env = self.agent_panel.test_sessions_env.clone();

        #[cfg(test)]
        let should_scan_codex = is_local_codex && test_env.is_some();
        #[cfg(not(test))]
        let should_scan_codex = is_local_codex;

        self.agent_panel.sessions_indexing = should_scan_codex;
        self.agent_panel.session_index_task = cx.spawn(async move |workspace, cx| {
            if !should_scan_codex {
                let result = cx
                    .background_spawn(async move {
                        let recent = index.load_recent_sessions(&endpoint_key, &profile_id, 500)?;
                        let stats = index.index_stats(&endpoint_key, &profile_id)?;
                        Ok::<_, anyhow::Error>((profile_id, recent, stats))
                    })
                    .await;
                _ = workspace.update(cx, |this, cx| {
                    this.agent_panel.sessions_indexing = false;
                    if let Ok((expected_profile_id, recent, stats)) = result
                        && this.active_agent_profile().id == expected_profile_id
                    {
                        this.apply_indexed_catalog(recent, stats, cx);
                    }
                    cx.notify();
                });
                return;
            }

            loop {
                let step_index = index.clone();
                let step_endpoint_key = endpoint_key.clone();
                let step_profile_id = profile_id.clone();
                #[cfg(test)]
                let step_test_env = test_env.clone();
                let result = cx
                    .background_spawn(async move {
                        #[cfg(test)]
                        let (indexed, has_more) = if let Some(env) = step_test_env.as_ref() {
                            crate::agent::discovery::index_local_codex_sessions_batch(
                                &step_index,
                                &step_profile_id,
                                Some(env),
                                Some(50),
                            )?
                        } else {
                            (0, false)
                        };
                        #[cfg(not(test))]
                        let (indexed, has_more) = {
                            let env = crate::process::shell_environment();
                            crate::agent::discovery::index_local_codex_sessions_batch(
                                &step_index,
                                &step_profile_id,
                                env.as_deref(),
                                Some(50),
                            )?
                        };
                        let recent = step_index.load_recent_sessions(
                            &step_endpoint_key,
                            &step_profile_id,
                            500,
                        )?;
                        let stats = step_index.index_stats(&step_endpoint_key, &step_profile_id)?;
                        Ok::<_, anyhow::Error>((indexed, has_more, recent, stats))
                    })
                    .await;
                match result {
                    Ok((indexed, has_more, recent, stats)) => {
                        let keep_going = workspace
                            .update(cx, |this, cx| {
                                if this.active_agent_profile().id != profile.id {
                                    this.agent_panel.sessions_indexing = false;
                                    cx.notify();
                                    return false;
                                }
                                let more = has_more && indexed > 0;
                                this.agent_panel.sessions_indexing = more;
                                this.apply_indexed_catalog(recent, stats, cx);
                                cx.notify();
                                more
                            })
                            .unwrap_or(false);
                        if !keep_going {
                            break;
                        }
                    }
                    Err(_) => {
                        _ = workspace.update(cx, |this, cx| {
                            this.agent_panel.sessions_indexing = false;
                            cx.notify();
                        });
                        break;
                    }
                }
            }
        });
    }

    fn refresh_local_pi_session_index(
        &mut self,
        worktree_roots: Vec<(PathBuf, Option<String>, bool)>,
        scan_all_projects: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.repository.as_ref() else {
            return;
        };
        if !matches!(AgentEndpoint::from_repository(repo), AgentEndpoint::Local)
            || self.active_agent_profile().protocol == AgentProtocol::Acp
        {
            return;
        }
        let endpoint_key = self.active_endpoint_key();
        let profile_id = self.active_agent_profile().id;
        let index = self.store.agent_session_index();
        #[cfg(test)]
        let test_env = self.agent_panel.test_sessions_env.clone();

        #[cfg(test)]
        let should_scan_pi = test_env.is_some();
        #[cfg(not(test))]
        let should_scan_pi = true;

        self.agent_panel.sessions_indexing = should_scan_pi;
        self.agent_panel.session_index_task = cx.spawn(async move |workspace, cx| {
            let result = cx
                .background_spawn(async move {
                    if should_scan_pi {
                        #[cfg(test)]
                        if let Some(env) = test_env.as_ref() {
                            let _ = crate::agent::discovery::index_local_pi_sessions(
                                &index,
                                &profile_id,
                                &worktree_roots,
                                scan_all_projects,
                                Some(env),
                            );
                        }
                        #[cfg(not(test))]
                        {
                            let env = crate::process::shell_environment();
                            let _ = crate::agent::discovery::index_local_pi_sessions(
                                &index,
                                &profile_id,
                                &worktree_roots,
                                scan_all_projects,
                                env.as_deref(),
                            );
                        }
                    }
                    let recent = index.load_recent_sessions(&endpoint_key, &profile_id, 500)?;
                    let stats = index.index_stats(&endpoint_key, &profile_id)?;
                    Ok::<_, anyhow::Error>((profile_id, recent, stats))
                })
                .await;
            _ = workspace.update(cx, |this, cx| {
                this.agent_panel.sessions_indexing = false;
                if let Ok((expected_profile_id, recent, stats)) = result
                    && this.active_agent_profile().id == expected_profile_id
                {
                    this.apply_indexed_catalog(recent, stats, cx);
                }
                cx.notify();
            });
        });
    }

    pub(in crate::workspace::agent_panel) fn trigger_local_pi_all_projects_index(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.repository.as_ref() else {
            return;
        };
        if self.active_agent_profile().protocol != AgentProtocol::Acp
            && matches!(AgentEndpoint::from_repository(repo), AgentEndpoint::Local)
        {
            self.refresh_local_pi_session_index(
                self.agent_panel.picker_worktree_roots.clone(),
                true,
                cx,
            );
        }
    }

    fn schedule_index_transcript(
        &mut self,
        endpoint_key: String,
        profile_id: String,
        summary: AgentSessionSummary,
        transcript: Vec<TranscriptItem>,
        cx: &mut Context<Self>,
    ) {
        if transcript.is_empty() || summary.id.trim().is_empty() {
            return;
        }
        let index = self.store.agent_session_index();
        let sid = summary.id.clone();
        cx.spawn(async move |workspace, cx| {
            let result = cx
                .background_spawn(async move {
                    index.upsert_transcript(
                        &endpoint_key,
                        &profile_id,
                        &summary,
                        &transcript,
                        None,
                        None,
                        None,
                    )?;
                    let mut recs = index.get_records_for_ids(
                        &endpoint_key,
                        &profile_id,
                        std::slice::from_ref(&sid),
                    )?;
                    let stats = index.index_stats(&endpoint_key, &profile_id)?;
                    Ok::<_, anyhow::Error>((recs.remove(&sid), stats, profile_id))
                })
                .await;
            _ = workspace.update(cx, |this, cx| {
                if let Ok((Some(rec), stats, profile_id)) = result
                    && this.active_agent_profile().id == profile_id
                {
                    this.agent_panel
                        .indexed_sessions
                        .insert(rec.summary.id.clone(), rec.clone());
                    if let Some(pos) = this
                        .agent_panel
                        .indexed_catalog
                        .iter()
                        .position(|item| item.summary.id == rec.summary.id)
                    {
                        this.agent_panel.indexed_catalog[pos] = rec;
                    } else {
                        this.agent_panel.indexed_catalog.insert(0, rec);
                    }
                    this.agent_panel.session_index_stats = stats;
                    if !this.active_session_search_query(cx).is_empty() {
                        this.run_agent_session_search(cx);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn resolve_session_summary_for_index(
        &self,
        protocol: AgentProtocol,
        snapshot: &AgentSessionSnapshot,
        session_key: Option<&Path>,
        transcript: &[TranscriptItem],
        override_timestamp_ms: Option<u64>,
    ) -> Option<AgentSessionSummary> {
        let locator = resolve_session_locator(
            protocol,
            snapshot.session_file.as_ref(),
            snapshot.session_id.as_deref(),
        )
        .or_else(|| session_key.map(Path::to_path_buf))?;

        let sid = resolve_session_id_for_index(
            protocol,
            snapshot.session_file.as_ref(),
            snapshot.session_id.as_deref(),
            session_key,
        )?;

        let existing = self
            .agent_panel
            .sessions
            .iter()
            .find(|s| s.id == sid || s.path == locator)
            .or_else(|| {
                self.agent_panel
                    .indexed_sessions
                    .get(&sid)
                    .map(|r| &r.summary)
            });

        let title = snapshot
            .session_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| {
                self.session
                    .agent_session_titles
                    .get(&sid)
                    .filter(|t| !t.trim().is_empty())
                    .cloned()
            })
            .or_else(|| {
                existing
                    .map(|s| s.title.as_str())
                    .filter(|t| !t.is_empty() && *t != "Untitled session")
                    .map(ToOwned::to_owned)
            })
            .or_else(|| fallback_title_from_transcript(transcript))
            .unwrap_or_else(|| "Untitled session".into());

        let cwd = existing
            .map(|s| s.cwd.clone())
            .filter(|p| !p.as_os_str().is_empty())
            .or_else(|| self.repository.as_ref().map(|r| r.root.clone()))
            .unwrap_or_default();

        let updated_at_ms = override_timestamp_ms
            .or_else(|| existing.map(|s| s.updated_at_ms))
            .unwrap_or(0);

        let message_count = transcript
            .iter()
            .filter(|item| {
                matches!(
                    item,
                    TranscriptItem::User { .. } | TranscriptItem::Assistant { .. }
                )
            })
            .count();

        Some(AgentSessionSummary {
            id: sid,
            path: locator,
            cwd,
            title,
            updated_at_ms,
            message_count,
            worktree_name: existing.and_then(|s| s.worktree_name.clone()),
            is_main_worktree: existing.is_none_or(|s| s.is_main_worktree),
        })
    }

    fn index_active_agent_transcript(&mut self, bump_timestamp: bool, cx: &mut Context<Self>) {
        if self.agent_panel.transcript.is_empty() {
            return;
        }
        let profile = self.active_agent_profile();
        let now_ms = bump_timestamp.then(current_unix_ms);
        let Some(summary) = self.resolve_session_summary_for_index(
            profile.protocol,
            &self.agent_panel.snapshot,
            self.agent_panel.active_session_key.as_deref(),
            &self.agent_panel.transcript,
            now_ms,
        ) else {
            return;
        };
        let endpoint_key = self.active_endpoint_key();
        let transcript = self.agent_panel.transcript.clone();
        self.schedule_index_transcript(endpoint_key, profile.id, summary, transcript, cx);
    }

    fn index_background_agent_transcript(
        &mut self,
        handle_id: u64,
        bump_timestamp: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(bg) = self.agent_panel.background_sessions.get(&handle_id) else {
            return;
        };
        if bg.transcript.is_empty() {
            return;
        }
        let protocol = bg.handle.profile.protocol;
        let profile_id = bg.handle.profile.id.clone();
        let endpoint_key = endpoint_key_for_endpoint(&bg.handle.endpoint);
        let now_ms = bump_timestamp.then(current_unix_ms);
        let Some(summary) = self.resolve_session_summary_for_index(
            protocol,
            &bg.snapshot,
            bg.session_key.as_deref(),
            &bg.transcript,
            now_ms,
        ) else {
            return;
        };
        let transcript = bg.transcript.clone();
        self.schedule_index_transcript(endpoint_key, profile_id, summary, transcript, cx);
    }

    pub(in crate::workspace) fn refresh_agent_sessions(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.repository.clone() else {
            return;
        };
        if let Some(ssh) = &repo.ssh
            && (!ssh.supports_agent() || ssh.failure().is_some())
        {
            return;
        }
        if self.active_agent_profile().protocol == AgentProtocol::Acp {
            self.agent_panel.sessions_task = Task::ready(());
            if self.agent_panel.picker_worktree_roots.is_empty() {
                let repo_for_wt = repo.clone();
                let root_key = repo.root.clone();
                self.agent_panel.worktree_roots_task =
                    cx.spawn_in(window, async move |workspace, cx| {
                        let (roots, worktree_count) = cx
                            .background_spawn(async move { collect_worktree_roots(&repo_for_wt) })
                            .await;
                        _ = workspace.update(cx, |this, cx| {
                            if this.repository.as_ref().is_some_and(|r| r.root == root_key) {
                                this.agent_panel.picker_worktree_roots = roots;
                                this.agent_panel.picker_worktree_count = worktree_count;
                                cx.notify();
                            }
                        });
                    });
            }
            self.refresh_acp_session_index(cx);
            if let Some(handle) = &self.agent_panel.active_handle {
                match handle.driver.send(AgentCommand::ListSessions) {
                    Ok(()) => {
                        self.agent_panel.sessions_loading = true;
                        self.agent_panel.sessions_loading_more = false;
                        self.agent_panel.sessions_auto_load_pages = 0;
                        self.agent_panel.sessions_error = None;
                    }
                    Err(error) => {
                        self.agent_panel.sessions_loading = false;
                        self.agent_panel.sessions_loading_more = false;
                        self.agent_panel.sessions_error = Some(error.to_string());
                    }
                }
            } else {
                self.agent_panel.sessions_loading = false;
                self.agent_panel.sessions_loading_more = false;
                self.agent_panel.sessions_error = None;
            }
            return;
        }
        let endpoint = AgentEndpoint::from_repository(&repo);
        let endpoint_key = endpoint_key_for_endpoint(&endpoint);
        let profile_id = self.active_agent_profile().id;
        let prev_last_fetched = self.agent_panel.sessions_last_fetched;
        let index = self.store.agent_session_index();
        #[cfg(test)]
        let test_sessions_env = self.agent_panel.test_sessions_env.clone();
        self.agent_panel.sessions_loading = true;
        self.agent_panel.sessions_indexing = false;
        self.agent_panel.sessions_error = None;
        self.agent_panel.sessions_task = cx.spawn_in(window, async move |workspace, cx| {
            let result = cx
                .background_spawn(async move {
                    let (roots, worktree_count) = collect_worktree_roots(&repo);
                    #[cfg(test)]
                    let sessions = if let (AgentEndpoint::Local, Some(env)) =
                        (&endpoint, &test_sessions_env)
                    {
                        let list = crate::agent::discovery::list_pi_sessions(&roots, Some(env));
                        let _ = index.upsert_catalog_metadata(&endpoint_key, &profile_id, &list);
                        list
                    } else {
                        let list = endpoint.list_sessions(&roots)?;
                        let _ = index.upsert_catalog_metadata(&endpoint_key, &profile_id, &list);
                        list
                    };
                    #[cfg(not(test))]
                    let sessions = {
                        let list = endpoint.list_sessions(&roots)?;
                        let _ = index.upsert_catalog_metadata(&endpoint_key, &profile_id, &list);
                        list
                    };
                    let recent = index
                        .load_recent_sessions(&endpoint_key, &profile_id, 500)
                        .unwrap_or_default();
                    let stats = index
                        .index_stats(&endpoint_key, &profile_id)
                        .unwrap_or_default();
                    Ok::<_, anyhow::Error>((
                        profile_id,
                        matches!(endpoint, AgentEndpoint::Local),
                        sessions,
                        roots,
                        worktree_count,
                        recent,
                        stats,
                    ))
                })
                .await;
            _ = workspace.update(cx, |this, cx| {
                this.agent_panel.sessions_loading = false;
                this.agent_panel.sessions_loading_more = false;
                match result {
                    Ok((
                        expected_profile_id,
                        is_local,
                        sessions,
                        roots,
                        worktree_count,
                        recent,
                        stats,
                    )) => {
                        if this.agent_panel.sessions_last_fetched == prev_last_fetched {
                            this.agent_panel.sessions = sessions;
                            this.agent_panel.sessions_next_cursor = None;
                            this.agent_panel.sessions_auto_load_pages = 0;
                            this.agent_panel.sessions_last_fetched = Some(Instant::now());
                            this.agent_panel.picker_worktree_roots = roots.clone();
                            this.agent_panel.picker_worktree_count = worktree_count;
                            this.agent_panel.sessions_error = None;
                        }
                        this.apply_indexed_catalog(recent, stats, cx);
                        if is_local && this.active_agent_profile().id == expected_profile_id {
                            let scan_all = this.agent_panel.sessions_show_all_projects
                                || this.agent_panel.session_manager_show_all_projects
                                || this.agent_panel.session_manager_open;
                            this.refresh_local_pi_session_index(roots, scan_all, cx);
                        }
                    }
                    Err(error) => {
                        if this.agent_panel.sessions_last_fetched == prev_last_fetched {
                            this.agent_panel.sessions_error = Some(error.to_string());
                        }
                    }
                }
                this.sync_session_picker_selection(cx);
                this.sync_session_manager_selection(cx);
                this.reconcile_open_session_list_scrolls(cx);
                cx.notify();
            });
        });
    }

    fn shutdown_all_background_sessions(&mut self) {
        for (id, bg) in self.agent_panel.background_sessions.drain() {
            _ = bg.handle.driver.send(AgentCommand::Shutdown);
            self.agent_panel.hub.remove(id);
        }
    }

    fn agent_draft_slot_key(session_path: Option<&Path>) -> Option<String> {
        session_path
            .map(|p| p.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
    }

    fn active_agent_draft_slot(&self) -> Option<String> {
        if self.agent_panel.session_is_fresh_empty_acp {
            return None;
        }
        Self::agent_draft_slot_key(self.current_active_session_key().as_deref())
    }

    fn set_agent_draft_for_slot(
        &mut self,
        slot: Option<String>,
        draft: Option<AgentComposerDraft>,
    ) {
        let draft = draft.filter(|d| !d.is_empty());
        let changed = match slot {
            None => {
                if self.session.agent_new_session_draft != draft {
                    self.session.agent_new_session_draft = draft;
                    true
                } else {
                    false
                }
            }
            Some(key) => match draft {
                Some(draft) => {
                    if self.session.agent_session_drafts.get(&key) != Some(&draft) {
                        self.session.agent_session_drafts.insert(key, draft);
                        true
                    } else {
                        false
                    }
                }
                None => self.session.agent_session_drafts.remove(&key).is_some(),
            },
        };
        if changed {
            self.window_session.session_revision += 1;
        }
    }

    pub(in crate::workspace) fn sync_active_agent_draft_to_session(&mut self, cx: &App) {
        if self.repository.is_none() || self.agent_panel.read_only_session.is_some() {
            return;
        }
        let (text, attachments) = if let Some(edit) = &self.agent_panel.pending_edit {
            (edit.previous_draft.clone(), &edit.previous_attachments)
        } else if self.agent_panel.focused_subagent_id.is_some() {
            (
                self.agent_panel.main_draft_text.clone(),
                &self.agent_panel.main_draft_attachments,
            )
        } else {
            (
                self.agent_panel.composer_input.read(cx).value().to_string(),
                &self.agent_panel.attachments,
            )
        };
        let draft = AgentComposerDraft {
            text,
            attachments: attachments
                .iter()
                .filter_map(ContextAttachment::to_draft_attachment)
                .collect(),
        };
        let slot = self.active_agent_draft_slot();
        self.set_agent_draft_for_slot(slot, Some(draft));
    }

    fn restore_agent_draft_for_slot(
        &mut self,
        slot: Option<&Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = Self::agent_draft_slot_key(slot);
        let draft = match key.as_deref() {
            Some(key) => self.session.agent_session_drafts.get(key).cloned(),
            None => self.session.agent_new_session_draft.clone(),
        };
        let (text, attachments) = match draft {
            Some(draft) => (
                draft.text,
                draft
                    .attachments
                    .into_iter()
                    .map(ContextAttachment::from_draft_attachment)
                    .collect(),
            ),
            None => (String::new(), Vec::new()),
        };
        self.agent_panel.attachments = attachments;
        if self.agent_panel.composer_input.read(cx).value().as_ref() != text.as_str() {
            self.agent_panel.suppress_next_completion_update = true;
            self.agent_panel.composer_input.update(cx, |state, cx| {
                state.set_value(text, window, cx);
            });
        }
        self.agent_panel.completion = None;
    }

    fn current_active_session_key(&self) -> Option<PathBuf> {
        self.agent_panel
            .active_session_key
            .clone()
            .or_else(|| self.agent_panel.snapshot.session_file.clone())
            .or_else(|| {
                self.agent_panel
                    .snapshot
                    .session_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| self.session.agent_session_path.clone())
    }

    fn is_active_session_key(&self, key: &Path) -> bool {
        self.agent_panel.active_session_key.as_deref() == Some(key)
            || self.agent_panel.snapshot.session_file.as_deref() == Some(key)
            || self
                .agent_panel
                .snapshot
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some_and(|id| Path::new(id) == key)
    }

    fn current_project_key(&self) -> Option<PathBuf> {
        self.repository.as_deref().map(ProjectAgentHub::project_key)
    }

    fn find_background_session_id(&self, profile_id: &str, session_key: &Path) -> Option<u64> {
        let project_key = self.current_project_key();
        self.agent_panel
            .background_sessions
            .values()
            .filter(|bg| {
                bg.handle.profile.id == profile_id
                    && project_key
                        .as_deref()
                        .is_none_or(|key| bg.handle.project_key == key)
                    && bg.matches_session_key(session_key)
            })
            .max_by_key(|bg| (bg.last_active_at, bg.handle.id))
            .map(|bg| bg.handle.id)
    }

    fn latest_background_session_for_profile(&self, profile_id: &str) -> Option<u64> {
        let project_key = self.current_project_key();
        self.agent_panel
            .background_sessions
            .values()
            .filter(|bg| {
                bg.handle.profile.id == profile_id
                    && project_key
                        .as_deref()
                        .is_none_or(|key| bg.handle.project_key == key)
                    && !matches!(
                        bg.run_state,
                        AgentRunState::Closed | AgentRunState::Failed(_)
                    )
            })
            .max_by_key(|bg| (bg.last_active_at, bg.handle.id))
            .map(|bg| bg.handle.id)
    }

    fn stash_active_session(&mut self, cx: &mut Context<Self>) {
        let is_read_only = self.agent_panel.read_only_session.take().is_some()
            | self
                .agent_panel
                .pending_fork_read_only_backup
                .take()
                .is_some();
        self.agent_panel.read_only_load_task = Task::ready(());
        let Some(handle) = self.agent_panel.active_handle.take() else {
            return;
        };
        let interaction_deadline = self.agent_panel.interaction_deadline.take();
        self.agent_panel.interaction_timeout_task = Task::ready(());
        self.agent_panel.interaction_input = None;
        self.agent_panel.interaction_input_sub = None;
        let interaction_form_draft = match (
            self.agent_panel.pending_interaction.as_ref(),
            self.agent_panel.interaction_form.take(),
        ) {
            (Some(InteractionRequest::Form { id, .. }), Some(form)) => Some((
                id.clone(),
                AgentFormDraft {
                    single_select: form.single_select,
                    multi_select: form.multi_select,
                    booleans: form.booleans,
                    text_values: form
                        .text_inputs
                        .into_iter()
                        .map(|(name, input)| (name, input.read(cx).value().to_string()))
                        .collect(),
                },
            )),
            _ => None,
        };
        let has_unsent_or_active = self.agent_panel.has_active_or_unsent(cx);
        let event_task = std::mem::replace(&mut self.agent_panel.event_task, Task::ready(()));
        let draft_text = self.agent_panel.composer_input.read(cx).value().to_string();
        let draft_attachments = std::mem::take(&mut self.agent_panel.attachments);

        let keep = !is_read_only
            && !matches!(
                self.agent_panel.run_state,
                AgentRunState::Closed | AgentRunState::Failed(_)
            )
            && (!self.agent_panel.transcript.is_empty()
                || !self.agent_panel.subagents.is_empty()
                || has_unsent_or_active);

        if !keep {
            self.agent_panel.clear_active_interaction();
            self.agent_panel.pending_interaction_queue.clear();
            self.agent_panel.session_loading = false;
            self.agent_panel.prompt_in_flight = false;
            self.agent_panel.pending_edit = None;
            self.agent_panel.pending_edit_cleanup = None;
            self.agent_panel.idle_switch_backup = None;
            self.agent_panel.session_is_fresh_empty_acp = false;
            _ = handle.driver.send(AgentCommand::Shutdown);
            self.agent_panel.hub.remove(handle.id);
            return;
        }

        let focused_subagent_id = self.agent_panel.focused_subagent_id.take();
        let (root_draft_text, root_draft_attachments) = if let Some(sid) = &focused_subagent_id {
            if let Some(sub) = self.agent_panel.subagents.get_mut(sid) {
                sub.draft_text = draft_text;
                sub.draft_attachments = draft_attachments;
            }
            (
                std::mem::take(&mut self.agent_panel.main_draft_text),
                std::mem::take(&mut self.agent_panel.main_draft_attachments),
            )
        } else {
            (draft_text, draft_attachments)
        };

        let session_key = self
            .agent_panel
            .active_session_key
            .take()
            .or_else(|| self.agent_panel.snapshot.session_file.clone())
            .or_else(|| {
                self.agent_panel
                    .snapshot
                    .session_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
            });

        let pending_edit = self
            .agent_panel
            .pending_edit
            .take()
            .filter(|e| e.submitting.is_some());

        let bg = BackgroundAgentSession {
            handle,
            event_task,
            session_key,
            last_active_at: Instant::now(),
            has_unread_output: false,
            draft_text: root_draft_text.clone(),
            draft_attachments: root_draft_attachments.clone(),
            applied_prefs_mask: std::mem::take(&mut self.agent_panel.applied_prefs_mask),
            pref_model_in_flight: std::mem::take(&mut self.agent_panel.pref_model_in_flight),
            pending_pref_rollbacks: std::mem::take(&mut self.agent_panel.pending_pref_rollbacks),
            abort_in_flight: std::mem::take(&mut self.agent_panel.abort_in_flight),
            prompt_in_flight: std::mem::take(&mut self.agent_panel.prompt_in_flight),
            session_loading: std::mem::take(&mut self.agent_panel.session_loading),
            last_submitted_draft: self.agent_panel.last_submitted_draft.take(),
            pending_edit,
            pending_edit_cleanup: self.agent_panel.pending_edit_cleanup.take(),
            idle_switch_backup: self.agent_panel.idle_switch_backup.take(),
            run_state: std::mem::take(&mut self.agent_panel.run_state),
            capabilities: std::mem::take(&mut self.agent_panel.capabilities),
            snapshot: std::mem::take(&mut self.agent_panel.snapshot),
            models: std::mem::take(&mut self.agent_panel.models),
            thinking_levels: std::mem::take(&mut self.agent_panel.thinking_levels),
            thinking_level_choices: std::mem::take(&mut self.agent_panel.thinking_level_choices),
            available_commands: std::mem::take(&mut self.agent_panel.available_commands),
            modes: std::mem::take(&mut self.agent_panel.modes),
            current_mode_id: self.agent_panel.current_mode_id.take(),
            config_options: std::mem::take(&mut self.agent_panel.config_options),
            plan_entries: std::mem::take(&mut self.agent_panel.plan_entries),
            plan_collapsed: std::mem::take(&mut self.agent_panel.plan_collapsed),
            transcript: std::mem::take(&mut self.agent_panel.transcript),
            steering_queue: std::mem::take(&mut self.agent_panel.steering_queue),
            follow_up_queue: std::mem::take(&mut self.agent_panel.follow_up_queue),
            local_queued_prompts: std::mem::take(&mut self.agent_panel.local_queued_prompts),
            pending_immediate_prompt: self.agent_panel.pending_immediate_prompt.take(),
            usage: self.agent_panel.usage.take(),
            fork_messages: std::mem::take(&mut self.agent_panel.fork_messages),
            pending_interaction: self.agent_panel.pending_interaction.take(),
            pending_interaction_queue: std::mem::take(
                &mut self.agent_panel.pending_interaction_queue,
            ),
            interaction_form_draft,
            interaction_deadline,
            interaction_timeout_task: Task::ready(()),
            extension_statuses: std::mem::take(&mut self.agent_panel.extension_statuses),
            extension_widgets: std::mem::take(&mut self.agent_panel.extension_widgets),
            last_error: self.agent_panel.last_error.take(),
            title_override: self.agent_panel.title_override.take(),
            tool_repo_paths: std::mem::take(&mut self.agent_panel.tool_repo_paths),
            prompt_history: std::mem::take(&mut self.agent_panel.prompt_history),
            subagents: std::mem::take(&mut self.agent_panel.subagents),
            subagent_order: std::mem::take(&mut self.agent_panel.subagent_order),
            focused_subagent_id,
            subagents_strip_collapsed: std::mem::take(
                &mut self.agent_panel.subagents_strip_collapsed,
            ),
            main_draft_text: root_draft_text,
            main_draft_attachments: root_draft_attachments,
            session_is_fresh_empty_acp: std::mem::take(
                &mut self.agent_panel.session_is_fresh_empty_acp,
            ),
        };
        let bg_handle_id = bg.handle.id;
        let bg_timeout = bg
            .pending_interaction
            .as_ref()
            .zip(interaction_deadline)
            .map(|(req, deadline)| (interaction_request_id(req).to_owned(), deadline));
        self.agent_panel
            .background_sessions
            .insert(bg_handle_id, bg);
        if let Some((req_id, deadline)) = bg_timeout {
            let remaining = deadline
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(1));
            self.schedule_background_interaction_timeout(bg_handle_id, req_id, remaining, cx);
        }
    }

    fn restore_background_session(
        &mut self,
        handle_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self
            .agent_panel
            .background_sessions
            .contains_key(&handle_id)
        {
            return false;
        }
        if self.agent_panel.active_handle.is_some() {
            self.sync_active_agent_draft_to_session(cx);
            self.stash_active_session(cx);
        }
        let Some(bg) = self.agent_panel.background_sessions.remove(&handle_id) else {
            return false;
        };

        self.agent_panel.reset_session_view_state(cx);
        let profile_id = bg.handle.profile.id.clone();
        self.agent_panel.active_handle = Some(bg.handle);
        self.agent_panel.event_task = bg.event_task;
        self.agent_panel.active_session_key = bg.session_key;
        self.agent_panel.applied_prefs_mask = bg.applied_prefs_mask;
        self.agent_panel.pref_model_in_flight = bg.pref_model_in_flight;
        self.agent_panel.pending_pref_rollbacks = bg.pending_pref_rollbacks;
        self.agent_panel.abort_in_flight = bg.abort_in_flight;
        self.agent_panel.prompt_in_flight = bg.prompt_in_flight;
        self.agent_panel.session_loading = bg.session_loading;
        self.agent_panel.last_submitted_draft = bg.last_submitted_draft;
        self.agent_panel.pending_edit = bg.pending_edit;
        self.agent_panel.pending_edit_cleanup = bg.pending_edit_cleanup;
        self.agent_panel.idle_switch_backup = bg.idle_switch_backup;
        self.agent_panel.run_state = bg.run_state;
        self.agent_panel.capabilities = bg.capabilities;
        self.agent_panel.snapshot = bg.snapshot;
        self.agent_panel.models = bg.models;
        self.agent_panel.thinking_levels = bg.thinking_levels;
        self.agent_panel.thinking_level_choices = bg.thinking_level_choices;
        self.agent_panel.available_commands = bg.available_commands;
        self.agent_panel.modes = bg.modes;
        self.agent_panel.current_mode_id = bg.current_mode_id;
        self.agent_panel.config_options = bg.config_options;
        self.agent_panel.plan_entries = bg.plan_entries;
        self.agent_panel.plan_collapsed = bg.plan_collapsed;
        self.agent_panel.transcript = bg.transcript;
        self.agent_panel.steering_queue = bg.steering_queue;
        self.agent_panel.follow_up_queue = bg.follow_up_queue;
        self.agent_panel.local_queued_prompts = bg.local_queued_prompts;
        self.agent_panel.pending_immediate_prompt = bg.pending_immediate_prompt;
        self.agent_panel.usage = bg.usage;
        self.agent_panel.fork_messages = bg.fork_messages;
        self.agent_panel.pending_interaction_queue = bg.pending_interaction_queue;
        self.agent_panel.extension_statuses = bg.extension_statuses;
        self.agent_panel.extension_widgets = bg.extension_widgets;
        self.agent_panel.last_error = bg.last_error;
        self.agent_panel.title_override = bg.title_override;
        self.agent_panel.tool_repo_paths = bg.tool_repo_paths;
        self.agent_panel.prompt_history = bg.prompt_history;
        self.agent_panel.subagents = bg.subagents;
        self.agent_panel.subagent_order = bg.subagent_order;
        self.agent_panel.focused_subagent_id = bg.focused_subagent_id;
        self.agent_panel.subagents_strip_collapsed = bg.subagents_strip_collapsed;
        self.agent_panel.main_draft_text = bg.draft_text;
        self.agent_panel.main_draft_attachments = bg.draft_attachments;
        self.agent_panel.session_is_fresh_empty_acp = bg.session_is_fresh_empty_acp;

        let (composer_draft_text, composer_draft_attachments) = if let Some(sid) =
            self.agent_panel.focused_subagent_id.as_deref()
            && let Some(sub) = self.agent_panel.subagents.get_mut(sid)
        {
            sub.has_unread_output = false;
            (sub.draft_text.clone(), sub.draft_attachments.clone())
        } else {
            self.agent_panel.focused_subagent_id = None;
            (
                self.agent_panel.main_draft_text.clone(),
                self.agent_panel.main_draft_attachments.clone(),
            )
        };
        self.agent_panel.attachments = composer_draft_attachments;
        self.agent_panel.composer_input.update(cx, |state, cx| {
            state.set_value(composer_draft_text, window, cx);
        });

        if let Some(mut req) = bg.pending_interaction {
            if let Some(deadline) = bg.interaction_deadline {
                let remaining_ms = deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .max(1) as u64;
                set_interaction_request_timeout(&mut req, Some(remaining_ms));
            }
            let draft = bg
                .interaction_form_draft
                .filter(|(draft_id, _)| draft_id == interaction_request_id(&req))
                .map(|(_, draft)| draft);
            self.activate_pending_interaction_with_draft(req, draft, window, cx);
        } else {
            self.agent_panel.clear_active_interaction();
        }

        if let Some(sub) = self.agent_panel.focused_subagent().cloned() {
            let is_streaming = sub.is_active();
            let transcript = sub.transcript.clone();
            let err = sub.last_error.clone();
            self.agent_panel.transcript_view.update(cx, |view, cx| {
                view.set_streaming(is_streaming, cx);
                view.set_editing_from(None, cx);
                view.reset_all(&transcript, err.as_deref(), cx);
                view.sync_fork_state(&transcript, &[], false, cx);
            });
        } else {
            let is_streaming = matches!(self.agent_panel.run_state, AgentRunState::Streaming)
                || self.agent_panel.snapshot.is_streaming;
            let can_fork = self.agent_panel.capabilities.supports_fork;
            let editing_from = self
                .agent_panel
                .pending_edit
                .as_ref()
                .map(|edit| edit.target_item_idx);
            self.agent_panel.transcript_view.update(cx, |view, cx| {
                view.set_streaming(is_streaming, cx);
                view.set_editing_from(editing_from, cx);
                view.reset_all(
                    &self.agent_panel.transcript,
                    self.agent_panel.last_error.as_deref(),
                    cx,
                );
                view.sync_fork_state(
                    &self.agent_panel.transcript,
                    &self.agent_panel.fork_messages,
                    can_fork,
                    cx,
                );
            });
        }

        if self.agent_panel.session_is_fresh_empty_acp {
            if self.session.agent_session_path.is_some() {
                self.session.agent_session_path = None;
                self.window_session.session_revision += 1;
            }
        } else {
            let locator = self
                .agent_panel
                .active_session_key
                .clone()
                .or_else(|| self.agent_panel.snapshot.session_file.clone())
                .or_else(|| {
                    self.agent_panel
                        .snapshot
                        .session_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(PathBuf::from)
                });
            if self.session.agent_session_path != locator {
                self.session.agent_session_path = locator.clone();
                self.window_session.session_revision += 1;
            }
            if let Some(path) = locator
                && self.session.agent_last_sessions.get(&profile_id) != Some(&path)
            {
                self.session.agent_last_sessions.insert(profile_id, path);
                self.window_session.session_revision += 1;
            }
        }

        if self.agent_panel.focused_subagent_id.is_none() && self.agent_panel.pending_edit.is_none()
        {
            let worktree_mismatch = self
                .repository
                .as_ref()
                .zip(self.agent_panel.active_handle.as_ref())
                .is_some_and(|(repo, handle)| handle.worktree_root != repo.root);
            let in_memory_empty = self.agent_panel.composer_input.read(cx).value().is_empty()
                && self.agent_panel.attachments.is_empty();
            if worktree_mismatch || in_memory_empty {
                let slot = self.active_agent_draft_slot().map(PathBuf::from);
                self.restore_agent_draft_for_slot(slot.as_deref(), window, cx);
            }
        }

        self.sync_composer_placeholder(window, cx);
        cx.notify();
        true
    }

    pub(in crate::workspace) fn spawn_agent_session(
        &mut self,
        session_path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.spawn_agent_session_internal(session_path, false, window, cx);
    }

    pub(super) fn restart_active_agent_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_remote = self.repository.as_ref().is_some_and(|r| r.ssh.is_some());
        let path = self.restorable_agent_session_path(is_remote);
        self.spawn_agent_session(path, window, cx);
    }

    fn spawn_agent_session_preserving_background(
        &mut self,
        session_path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.spawn_agent_session_internal(session_path, true, window, cx);
    }

    fn spawn_agent_session_internal(
        &mut self,
        session_path: Option<PathBuf>,
        preserve_active_in_background: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.repository.clone() else {
            self.agent_panel.read_only_session = None;
            self.agent_panel.pending_fork_read_only_backup = None;
            self.agent_panel.read_only_load_task = Task::ready(());
            return;
        };
        if let Some(ssh) = &repo.ssh {
            self.agent_panel.remote_unsupported = !ssh.supports_agent();
            self.agent_panel.remote_disconnected = ssh.failure().is_some();
            if self.agent_panel.remote_unsupported || self.agent_panel.remote_disconnected {
                cx.notify();
                return;
            }
        }

        let profile = self.active_agent_profile();
        let endpoint = AgentEndpoint::from_repository(&repo);
        let project_key = ProjectAgentHub::project_key(&repo);
        let launch = AgentLaunch {
            repository: repo.root.clone(),
            cwd: repo.root.clone(),
            profile,
            session_path: session_path.clone(),
        };

        self.sync_active_agent_draft_to_session(cx);
        let had_active = self.agent_panel.active_handle.is_some();
        if preserve_active_in_background {
            self.stash_active_session(cx);
            if had_active {
                self.agent_panel.attachments.clear();
                self.agent_panel.composer_input.update(cx, |state, cx| {
                    state.set_value("", window, cx);
                });
            }
        } else if let Some(old) = self.agent_panel.active_handle.take() {
            self.agent_panel.event_task = Task::ready(());
            _ = old.driver.send(AgentCommand::Shutdown);
            self.agent_panel.hub.remove(old.id);
        }

        self.agent_panel.reset_session_view_state(cx);
        self.agent_panel.active_session_key = session_path.clone();
        self.restore_agent_draft_for_slot(session_path.as_deref(), window, cx);
        self.agent_panel.run_state = AgentRunState::Starting;
        self.agent_panel.session_loading = session_path.is_some();

        match self
            .agent_panel
            .hub
            .start_session(project_key, endpoint, launch)
        {
            Ok(handle) => {
                if self.session.agent_session_path != session_path {
                    self.session.agent_session_path = session_path;
                    self.window_session.session_revision += 1;
                }
                self.attach_agent_handle(handle, window, cx);
            }
            Err(error) => {
                let message = error.to_string();
                self.agent_panel.session_loading = false;
                self.agent_panel.run_state = AgentRunState::Failed(message.clone());
                self.set_agent_last_error(Some(message), cx);
                cx.notify();
            }
        }
    }

    fn attach_agent_handle(
        &mut self,
        handle: AgentSessionHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_panel.capabilities = handle.driver.capabilities();
        let events = handle.driver.events();
        let handle_id = handle.id;
        self.agent_panel.active_handle = Some(handle.clone());
        _ = handle.driver.send(AgentCommand::RefreshState);

        self.agent_panel.event_task = cx.spawn_in(window, async move |workspace, cx| {
            while let Ok(event) = events.recv().await {
                let mut batch = Vec::with_capacity(1);
                batch.push(event);
                while batch.len() < AGENT_EVENT_BATCH_LIMIT {
                    match events.try_recv() {
                        Ok(next) => batch.push(next),
                        Err(_) => break,
                    }
                }
                let batch = coalesce_agent_events(batch);
                let Ok(should_continue) = workspace.update_in(cx, |this, window, cx| {
                    if this
                        .agent_panel
                        .active_handle
                        .as_ref()
                        .is_some_and(|active| active.id == handle_id)
                    {
                        for event in batch {
                            this.apply_agent_event(event, window, cx);
                        }
                        true
                    } else if this
                        .agent_panel
                        .background_sessions
                        .contains_key(&handle_id)
                    {
                        for event in batch {
                            this.apply_background_agent_event(handle_id, event, window, cx);
                        }
                        true
                    } else {
                        false
                    }
                }) else {
                    break;
                };
                if !should_continue {
                    break;
                }
            }
        });
    }

    pub(in crate::workspace) fn start_new_agent_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_panel.session_picker_open = false;
        self.agent_panel.session_picker_selected = None;
        self.agent_panel.session_picker_pinned_key = None;
        self.agent_panel.session_picker_pending_scroll_sync = false;
        self.agent_panel
            .session_picker_scroll
            .set_offset(point(px(0.), px(0.)));
        self.agent_panel.session_manager_highlighted = None;
        self.agent_panel.session_manager_pinned_key = None;
        self.agent_panel.session_manager_pending_scroll_sync = false;
        self.agent_panel
            .session_manager_scroll
            .set_offset(point(px(0.), px(0.)));
        self.sync_active_agent_draft_to_session(cx);
        if self
            .agent_panel
            .pending_edit
            .as_ref()
            .is_none_or(|e| e.submitting.is_none())
        {
            self.discard_pending_edit_preserving_original(None, window, cx);
        }
        let has_active_or_unsent = self.agent_panel.has_active_or_unsent(cx);
        if has_active_or_unsent && self.agent_panel.active_handle.is_some() {
            self.spawn_agent_session_preserving_background(None, window, cx);
            self.refresh_agent_sessions(window, cx);
            self.focus_agent_composer(window, cx);
            return;
        }
        self.reset_or_respawn_new_agent_session(window, cx);
    }

    /// Returns the active agent handle's worktree root when it differs from the open repository root.
    pub(super) fn mismatched_agent_cwd(&self) -> Option<&Path> {
        let repo = self.repository.as_ref()?;
        let handle = self.agent_panel.active_handle.as_ref()?;
        (handle.worktree_root != repo.root).then_some(handle.worktree_root.as_path())
    }

    fn reset_or_respawn_new_agent_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let same_worktree = self
            .agent_panel
            .active_handle
            .as_ref()
            .zip(self.repository.as_ref())
            .is_some_and(|(handle, repo)| handle.worktree_root == repo.root);
        if same_worktree
            && let Some(handle) = self.agent_panel.active_handle.clone()
            && handle.driver.capabilities().supports_session_switching
            && !matches!(
                self.agent_panel.run_state,
                AgentRunState::Closed | AgentRunState::Failed(_)
            )
        {
            let prev_caps = self.agent_panel.capabilities.clone();
            self.sync_active_agent_draft_to_session(cx);
            self.agent_panel.reset_session_view_state(cx);
            self.agent_panel.capabilities = prev_caps;
            self.agent_panel.run_state = AgentRunState::Starting;
            self.session.agent_session_path = None;
            self.window_session.session_revision += 1;
            self.restore_agent_draft_for_slot(None, window, cx);
            if let Err(error) = handle.driver.send(AgentCommand::NewSession) {
                self.set_agent_last_error(Some(error.to_string()), cx);
                self.agent_panel.run_state = AgentRunState::Failed(error.to_string());
            } else {
                self.refresh_agent_sessions(window, cx);
            }
            self.focus_agent_composer(window, cx);
            cx.notify();
            return;
        }
        self.spawn_agent_session(None, window, cx);
        self.agent_panel.read_only_session = None;
        self.agent_panel.read_only_load_task = Task::ready(());
        self.refresh_agent_sessions(window, cx);
        self.focus_agent_composer(window, cx);
    }

    fn current_session_picker_index(&self, show_all_projects: bool) -> (Option<usize>, usize) {
        let (current_project, other_projects) = self.partitioned_sessions_for_query("");
        let current_count = current_project.len();
        let has_other_projects = !other_projects.is_empty();
        let show_all = show_all_projects && has_other_projects;
        let mut displayed = current_project;
        if show_all {
            displayed.extend(other_projects);
        }
        let selected = self.current_session_index_in(&displayed);
        let scroll_idx = selected.map(|idx| {
            if show_all && has_other_projects && idx >= current_count {
                idx + 1
            } else {
                idx
            }
        });
        (selected, scroll_idx.unwrap_or(0))
    }

    fn sync_session_list_scroll(handle: &ScrollHandle, selected: Option<usize>, scroll_idx: usize) {
        handle.set_offset(point(px(0.), px(0.)));
        if selected.is_some() && scroll_idx > 0 {
            handle.scroll_to_item(scroll_idx);
        }
    }

    fn reconcile_open_session_list_scrolls(&mut self, cx: &App) {
        if self.agent_panel.session_picker_open
            && self.agent_panel.session_picker_pending_scroll_sync
        {
            if self.agent_panel.session_picker_pinned_key.is_none()
                && self
                    .agent_panel
                    .session_filter
                    .read(cx)
                    .value()
                    .trim()
                    .is_empty()
            {
                let (selected, scroll_idx) =
                    self.current_session_picker_index(self.agent_panel.sessions_show_all_projects);
                Self::sync_session_list_scroll(
                    &self.agent_panel.session_picker_scroll,
                    selected,
                    scroll_idx,
                );
            }
            if !self.agent_panel.sessions_loading {
                self.agent_panel.session_picker_pending_scroll_sync = false;
            }
        }
        if self.agent_panel.session_manager_open
            && self.agent_panel.session_manager_pending_scroll_sync
        {
            if self.agent_panel.session_manager_pinned_key.is_none()
                && self
                    .agent_panel
                    .session_manager_filter
                    .read(cx)
                    .value()
                    .trim()
                    .is_empty()
            {
                let (highlighted, scroll_idx) = self.current_session_picker_index(
                    self.agent_panel.session_manager_show_all_projects,
                );
                Self::sync_session_list_scroll(
                    &self.agent_panel.session_manager_scroll,
                    highlighted,
                    scroll_idx,
                );
            }
            if !self.agent_panel.sessions_loading {
                self.agent_panel.session_manager_pending_scroll_sync = false;
            }
        }
    }

    pub(in crate::workspace) fn set_agent_session_picker_open(
        &mut self,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_panel.session_picker_open = open;
        self.agent_panel.session_picker_keyboard_preview.clear();
        if !open {
            self.agent_panel.session_picker_pending_scroll_sync = false;
            gpui_component::tooltip::hide_managed_tooltip(window, cx);
        }
        self.agent_panel.pending_delete_session = None;
        self.agent_panel.pending_delete_timer = Task::ready(());
        if open {
            self.agent_panel.completion = None;
            self.agent_panel.sessions_auto_load_pages = 0;
            self.agent_panel.session_search_results = None;
            self.agent_panel.session_search_query_applied.clear();
            self.agent_panel.session_picker_pinned_key = None;
            self.agent_panel.session_filter.update(cx, |state, cx| {
                state.set_value("", window, cx);
                state.focus(window, cx);
            });
            let (selected, scroll_idx) =
                self.current_session_picker_index(self.agent_panel.sessions_show_all_projects);
            self.agent_panel.session_picker_selected = selected;
            Self::sync_session_list_scroll(
                &self.agent_panel.session_picker_scroll,
                selected,
                scroll_idx,
            );
            self.agent_panel.session_picker_pending_scroll_sync = true;
            self.refresh_agent_sessions(window, cx);
        }
        cx.notify();
    }

    pub(in crate::workspace) fn open_agent_session_manager(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_locator(false, window, cx);
        self.agent_panel.session_picker_open = false;
        self.agent_panel.session_picker_pending_scroll_sync = false;
        self.agent_panel.session_picker_keyboard_preview.clear();
        gpui_component::tooltip::hide_managed_tooltip(window, cx);
        self.agent_panel.completion = None;
        self.agent_panel.pending_delete_session = None;
        self.agent_panel.pending_delete_timer = Task::ready(());
        self.agent_panel.session_manager_open = true;
        self.agent_panel.session_manager_confirm_batch_delete = false;
        self.agent_panel.session_manager_selected_ids.clear();
        self.agent_panel.session_manager_last_checked_idx = None;
        self.agent_panel.session_manager_pinned_key = None;
        self.agent_panel.session_manager_show_all_projects =
            self.agent_panel.sessions_show_all_projects;
        self.agent_panel.sessions_auto_load_pages = 0;
        self.agent_panel.session_search_results = None;
        self.agent_panel.session_search_query_applied.clear();
        self.agent_panel.session_manager_preview_views = None;
        let now = cx.background_executor().now();
        self.agent_panel
            .session_manager_motion
            .get_or_insert_with(|| PopupMotion::new(PopupMotionKind::Popover, now))
            .retarget(true, now);
        self.agent_panel
            .session_manager_filter
            .update(cx, |state, cx| {
                state.set_value("", window, cx);
                state.focus(window, cx);
            });
        let (highlighted, scroll_idx) =
            self.current_session_picker_index(self.agent_panel.session_manager_show_all_projects);
        self.agent_panel.session_manager_highlighted = highlighted;
        Self::sync_session_list_scroll(
            &self.agent_panel.session_manager_scroll,
            highlighted,
            scroll_idx,
        );
        self.agent_panel.session_manager_pending_scroll_sync = true;
        self.refresh_agent_sessions(window, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn close_agent_session_manager(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.agent_panel.session_manager_open {
            return;
        }
        self.agent_panel.session_manager_open = false;
        self.agent_panel.session_manager_pending_scroll_sync = false;
        self.agent_panel.session_manager_confirm_batch_delete = false;
        self.agent_panel.pending_delete_session = None;
        self.agent_panel.pending_delete_timer = Task::ready(());
        self.agent_panel.session_search_results = None;
        self.agent_panel.session_search_query_applied.clear();
        self.agent_panel.session_manager_preview_views = None;
        let now = cx.background_executor().now();
        if let Some(motion) = self.agent_panel.session_manager_motion.as_mut() {
            motion.retarget(false, now);
        }
        if self.agent_panel_open() {
            self.focus_open_agent_panel(window, cx);
        }
        cx.notify();
    }

    pub(in crate::workspace) fn load_more_agent_sessions(&mut self, cx: &mut Context<Self>) {
        if self.agent_panel.sessions_loading || self.agent_panel.sessions_loading_more {
            return;
        }
        let Some(cursor) = self.agent_panel.sessions_next_cursor.clone() else {
            return;
        };
        let Some(handle) = self.agent_panel.active_handle.clone() else {
            return;
        };
        self.agent_panel.sessions_error = None;
        if let Err(error) = handle
            .driver
            .send(AgentCommand::ListSessionsMore { cursor })
        {
            self.agent_panel.sessions_error = Some(error.to_string());
        } else {
            self.agent_panel.sessions_loading_more = true;
        }
        cx.notify();
    }

    pub(super) fn maybe_auto_load_more_agent_sessions(&mut self, cx: &mut Context<Self>) {
        let is_open = self.agent_panel.session_picker_open || self.agent_panel.session_manager_open;
        if !is_open
            || self.agent_panel.sessions_next_cursor.is_none()
            || self.agent_panel.sessions_loading
            || self.agent_panel.sessions_loading_more
            || self.agent_panel.sessions_error.is_some()
        {
            return;
        }
        let searching = !self.active_session_search_query(cx).is_empty();
        if searching {
            if self.agent_panel.sessions_auto_load_pages < SESSION_SEARCH_MAX_AUTO_LOAD_PAGES {
                self.agent_panel.sessions_auto_load_pages += 1;
                self.load_more_agent_sessions(cx);
            }
            return;
        }
        let (max_pages, min_rows) = if self.agent_panel.session_manager_open {
            (SESSION_PICKER_MAX_AUTO_LOAD_PAGES, 16)
        } else {
            (
                SESSION_PICKER_MAX_AUTO_LOAD_PAGES,
                SESSION_PICKER_MIN_VISIBLE_ROWS,
            )
        };
        let visible_count = if self.agent_panel.session_manager_open {
            self.visible_manager_session_count(cx)
        } else {
            self.visible_agent_session_count(cx)
        };
        if self.agent_panel.sessions_auto_load_pages < max_pages && visible_count < min_rows {
            self.agent_panel.sessions_auto_load_pages += 1;
            self.load_more_agent_sessions(cx);
        }
    }

    pub(in crate::workspace) fn switch_agent_session(
        &mut self,
        session_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_panel.session_picker_open = false;
        self.agent_panel.session_picker_selected = None;
        self.agent_panel.session_picker_pinned_key = None;
        self.agent_panel.session_picker_pending_scroll_sync = false;
        self.agent_panel.session_manager_highlighted = None;
        self.agent_panel.session_manager_pinned_key = None;
        self.agent_panel.session_manager_pending_scroll_sync = false;
        self.sync_active_agent_draft_to_session(cx);
        if self
            .agent_panel
            .pending_edit
            .as_ref()
            .is_none_or(|e| e.submitting.is_none())
        {
            self.discard_pending_edit_preserving_original(Some(&session_path), window, cx);
        }

        if self.agent_panel.read_only_session.is_none()
            && self.agent_panel.active_handle.is_some()
            && self.is_active_session_key(&session_path)
        {
            self.focus_agent_composer(window, cx);
            cx.notify();
            return;
        }

        let active_profile_id = self.active_agent_profile().id;
        if let Some(bg_id) = self.find_background_session_id(&active_profile_id, &session_path) {
            self.restore_background_session(bg_id, window, cx);
            self.focus_agent_composer(window, cx);
            return;
        }

        let has_active_or_unsent = self.agent_panel.has_active_or_unsent(cx);
        if has_active_or_unsent && self.agent_panel.active_handle.is_some() {
            self.spawn_agent_session_preserving_background(Some(session_path), window, cx);
            self.focus_agent_composer(window, cx);
            return;
        }

        if let Some(handle) = self.agent_panel.active_handle.clone()
            && handle.driver.capabilities().supports_session_switching
            && !matches!(
                self.agent_panel.run_state,
                AgentRunState::Closed | AgentRunState::Failed(_)
            )
        {
            let prev_caps = self.agent_panel.capabilities.clone();
            let backup = IdleSwitchBackup {
                capabilities: prev_caps.clone(),
                run_state: self.agent_panel.run_state.clone(),
                snapshot: self.agent_panel.snapshot.clone(),
                transcript: self.agent_panel.transcript.clone(),
                last_error: self.agent_panel.last_error.clone(),
                agent_session_path: self.session.agent_session_path.clone(),
                active_session_key: self.agent_panel.active_session_key.clone(),
                fork_messages: self.agent_panel.fork_messages.clone(),
                models: self.agent_panel.models.clone(),
                thinking_levels: self.agent_panel.thinking_levels.clone(),
                thinking_level_choices: self.agent_panel.thinking_level_choices.clone(),
                available_commands: self.agent_panel.available_commands.clone(),
                modes: self.agent_panel.modes.clone(),
                current_mode_id: self.agent_panel.current_mode_id.clone(),
                config_options: self.agent_panel.config_options.clone(),
                plan_entries: self.agent_panel.plan_entries.clone(),
                plan_collapsed: self.agent_panel.plan_collapsed,
                usage: self.agent_panel.usage.clone(),
                extension_statuses: self.agent_panel.extension_statuses.clone(),
                extension_widgets: self.agent_panel.extension_widgets.clone(),
                title_override: self.agent_panel.title_override.clone(),
                tool_repo_paths: self.agent_panel.tool_repo_paths.clone(),
                applied_prefs_mask: self.agent_panel.applied_prefs_mask,
                pref_model_in_flight: self.agent_panel.pref_model_in_flight,
                pending_pref_rollbacks: self.agent_panel.pending_pref_rollbacks.clone(),
                subagents: self.agent_panel.subagents.clone(),
                subagent_order: self.agent_panel.subagent_order.clone(),
                focused_subagent_id: self.agent_panel.focused_subagent_id.clone(),
                subagents_strip_collapsed: self.agent_panel.subagents_strip_collapsed,
                session_is_fresh_empty_acp: self.agent_panel.session_is_fresh_empty_acp,
            };
            self.agent_panel.reset_session_view_state(cx);
            self.agent_panel.idle_switch_backup = Some(backup);
            self.agent_panel.capabilities = prev_caps;
            self.agent_panel.run_state = AgentRunState::Starting;
            self.agent_panel.session_loading = true;
            self.agent_panel.applied_prefs_mask = 0;
            self.agent_panel.active_session_key = Some(session_path.clone());
            self.session.agent_session_path = Some(session_path.clone());
            self.window_session.session_revision += 1;
            self.restore_agent_draft_for_slot(Some(&session_path), window, cx);
            if let Err(error) = handle
                .driver
                .send(AgentCommand::SwitchSession { path: session_path })
            {
                if let Some(backup) = self.agent_panel.idle_switch_backup.take() {
                    self.agent_panel.active_session_key = backup.active_session_key;
                    if self.session.agent_session_path != backup.agent_session_path {
                        self.session.agent_session_path = backup.agent_session_path;
                        self.window_session.session_revision += 1;
                    }
                    self.agent_panel.session_is_fresh_empty_acp = backup.session_is_fresh_empty_acp;
                }
                self.agent_panel.session_loading = false;
                self.set_agent_last_error(Some(error.to_string()), cx);
                self.agent_panel.run_state = AgentRunState::Failed(error.to_string());
            }
            self.focus_agent_composer(window, cx);
            cx.notify();
            return;
        }
        self.spawn_agent_session(Some(session_path), window, cx);
        self.focus_agent_composer(window, cx);
    }

    pub(in crate::workspace) fn select_agent_profile(
        &mut self,
        profile_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_profile_id = self.active_agent_profile().id;
        if current_profile_id == profile_id {
            if self.session.agent_profile.as_deref() != Some(profile_id.as_str()) {
                self.session.agent_profile = Some(profile_id);
                self.window_session.session_revision += 1;
            }
            return;
        }
        self.sync_active_agent_draft_to_session(cx);
        if self
            .agent_panel
            .pending_edit
            .as_ref()
            .is_none_or(|e| e.submitting.is_none())
        {
            self.discard_pending_edit_preserving_original(None, window, cx);
        }
        if !self.agent_panel.session_is_fresh_empty_acp
            && let Some(key) = self.current_active_session_key()
            && self.session.agent_last_sessions.get(&current_profile_id) != Some(&key)
        {
            self.session
                .agent_last_sessions
                .insert(current_profile_id, key);
        }

        let had_active = self.agent_panel.active_handle.is_some();
        self.stash_active_session(cx);
        self.agent_panel.read_only_session = None;
        self.agent_panel.read_only_load_task = Task::ready(());
        self.session.agent_profile = Some(profile_id.clone());
        self.clear_agent_session_cache_state();
        self.window_session.session_revision += 1;

        if let Some(bg_id) = self.latest_background_session_for_profile(&profile_id) {
            self.restore_background_session(bg_id, window, cx);
            self.refresh_agent_sessions(window, cx);
        } else {
            let last_session = self.restorable_last_session_for_profile(&profile_id);
            self.session.agent_session_path = last_session.clone();
            if had_active {
                self.agent_panel.attachments.clear();
                self.agent_panel.composer_input.update(cx, |state, cx| {
                    state.set_value("", window, cx);
                });
            }
            self.spawn_agent_session_preserving_background(last_session, window, cx);
        }
        cx.notify();
    }

    pub(in crate::workspace) fn send_agent_prompt(
        &mut self,
        delivery: DeliveryMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_panel.is_composer_read_only() {
            return;
        }
        let raw_text = self.agent_panel.composer_input.read(cx).value().to_string();
        let trimmed = raw_text.trim();
        if trimmed.is_empty() && self.agent_panel.attachments.is_empty() {
            return;
        }

        if let Some(sub_sid) = self.agent_panel.focused_subagent_id.clone() {
            let Some((can_prompt, is_active)) = self
                .agent_panel
                .subagents
                .get(&sub_sid)
                .map(|sub| (sub.info.capabilities.can_prompt, sub.is_active()))
            else {
                return;
            };
            if !can_prompt || is_active {
                return;
            }
            let Some(handle) = self.agent_panel.active_handle.clone() else {
                return;
            };
            let mut parts = Vec::new();
            let mut images = Vec::new();
            for attachment in &self.agent_panel.attachments {
                if let Some(formatted) = attachment.format_for_prompt() {
                    parts.push(formatted);
                }
                if let ContextAttachment::Image {
                    mime_type,
                    base64_data,
                    ..
                } = attachment
                {
                    images.push(AgentImage {
                        data: base64_data.clone(),
                        mime_type: mime_type.clone(),
                    });
                }
            }
            if !trimmed.is_empty() {
                parts.push(trimmed.to_owned());
            }
            let message_text = parts.join("\n\n");
            let saved_draft = Some((raw_text, self.agent_panel.attachments.clone()));
            if let Some(sub) = self.agent_panel.subagents.get_mut(&sub_sid) {
                sub.last_error = None;
                sub.prompt_in_flight = true;
            }
            if let Err(error) = handle.driver.send(AgentCommand::PromptSubagent {
                session_id: sub_sid.clone(),
                text: message_text,
                images,
            }) {
                if let Some(sub) = self.agent_panel.subagents.get_mut(&sub_sid) {
                    sub.prompt_in_flight = false;
                    sub.last_error = Some(error.to_string());
                }
                self.set_agent_last_error(Some(error.to_string()), cx);
                cx.notify();
                return;
            }
            self.agent_panel.last_submitted_draft = saved_draft;
            self.agent_panel.attachments.clear();
            self.agent_panel.composer_input.update(cx, |state, cx| {
                state.set_value("", window, cx);
            });
            self.agent_panel.completion = None;
            self.agent_panel.request_scroll_to_bottom(true, cx);
            self.sync_composer_placeholder(window, cx);
            cx.notify();
            return;
        }

        if self.agent_panel.pending_edit.is_none()
            && self.agent_panel.attachments.is_empty()
            && self.try_dispatch_builtin_slash_command(trimmed, window, cx)
        {
            return;
        }

        let mut parts = Vec::new();
        let mut images = Vec::new();
        for attachment in &self.agent_panel.attachments {
            if let Some(formatted) = attachment.format_for_prompt() {
                parts.push(formatted);
            }
            if let ContextAttachment::Image {
                mime_type,
                base64_data,
                ..
            } = attachment
            {
                images.push(AgentImage {
                    data: base64_data.clone(),
                    mime_type: mime_type.clone(),
                });
            }
        }
        if !trimmed.is_empty() {
            parts.push(trimmed.to_owned());
        }
        let history_entry = trimmed.to_owned();
        let message_text = parts.join("\n\n");

        if self.agent_panel.pending_edit.is_some() {
            if let AgentRunState::Closed | AgentRunState::Failed(_) = &self.agent_panel.run_state {
                let message = match &self.agent_panel.run_state {
                    AgentRunState::Failed(err) if !err.trim().is_empty() => err.clone(),
                    _ => t!("agent.status_closed").into_owned(),
                };
                self.set_agent_last_error(Some(message), cx);
                cx.notify();
                return;
            }
            if self
                .agent_panel
                .pending_edit
                .as_ref()
                .is_some_and(|e| e.submitting.is_some())
            {
                return;
            }
            let Some(handle) = self.agent_panel.active_handle.clone() else {
                return;
            };
            let entry_id = self
                .agent_panel
                .pending_edit
                .as_ref()
                .expect("checked pending_edit.is_some()")
                .entry_id
                .clone();
            if let Some(edit) = &mut self.agent_panel.pending_edit {
                edit.submitting = Some(PendingEditSubmission {
                    text: message_text,
                    images,
                });
            }
            self.set_agent_last_error(None, cx);
            if let Err(error) = handle.driver.send(AgentCommand::Fork { entry_id }) {
                if let Some(edit) = &mut self.agent_panel.pending_edit {
                    edit.submitting = None;
                }
                self.set_agent_last_error(Some(error.to_string()), cx);
            } else {
                self.agent_panel.record_prompt_history(&history_entry);
            }
            cx.notify();
            return;
        }

        let outgoing_slot = self.active_agent_draft_slot();

        if matches!(self.agent_panel.run_state, AgentRunState::Starting) {
            self.agent_panel.record_prompt_history(&history_entry);
            self.agent_panel.local_queued_prompts.push(QueuedPrompt {
                text: message_text,
                raw_text,
                attachments: std::mem::take(&mut self.agent_panel.attachments),
                images,
            });
            self.agent_panel.composer_input.update(cx, |state, cx| {
                state.set_value("", window, cx);
            });
            self.set_agent_draft_for_slot(outgoing_slot, None);
            self.agent_panel.completion = None;
            self.set_agent_last_error(None, cx);
            cx.notify();
            return;
        }

        if let AgentRunState::Closed | AgentRunState::Failed(_) = &self.agent_panel.run_state {
            let message = match &self.agent_panel.run_state {
                AgentRunState::Failed(err) if !err.trim().is_empty() => err.clone(),
                _ => t!("agent.status_closed").into_owned(),
            };
            self.set_agent_last_error(Some(message), cx);
            cx.notify();
            return;
        }

        if self.agent_panel.is_streaming_or_active()
            && !self.agent_panel.capabilities.supports_steering
        {
            self.agent_panel.record_prompt_history(&history_entry);
            self.agent_panel.local_queued_prompts.push(QueuedPrompt {
                text: message_text,
                raw_text,
                attachments: std::mem::take(&mut self.agent_panel.attachments),
                images,
            });
            self.agent_panel.composer_input.update(cx, |state, cx| {
                state.set_value("", window, cx);
            });
            self.set_agent_draft_for_slot(outgoing_slot, None);
            self.agent_panel.completion = None;
            self.set_agent_last_error(None, cx);
            cx.notify();
            return;
        }

        if self.agent_panel.active_handle.is_none() {
            self.ensure_agent_started(window, cx);
        }
        let Some(handle) = self.agent_panel.active_handle.clone() else {
            return;
        };

        if matches!(self.agent_panel.run_state, AgentRunState::Starting) {
            self.agent_panel.record_prompt_history(&history_entry);
            self.agent_panel.local_queued_prompts.push(QueuedPrompt {
                text: message_text,
                raw_text,
                attachments: std::mem::take(&mut self.agent_panel.attachments),
                images,
            });
            self.agent_panel.composer_input.update(cx, |state, cx| {
                state.set_value("", window, cx);
            });
            self.set_agent_draft_for_slot(outgoing_slot, None);
            self.agent_panel.completion = None;
            self.set_agent_last_error(None, cx);
            cx.notify();
            return;
        }

        self.agent_panel.last_submitted_draft =
            Some((raw_text, self.agent_panel.attachments.clone()));

        if let Err(error) = handle.driver.send(AgentCommand::Prompt {
            text: message_text,
            delivery,
            images,
        }) {
            self.agent_panel.last_submitted_draft = None;
            self.set_agent_last_error(Some(error.to_string()), cx);
            cx.notify();
            return;
        }
        self.agent_panel.prompt_in_flight = true;
        self.materialize_fresh_empty_acp_session();

        self.agent_panel.record_prompt_history(&history_entry);
        self.agent_panel.attachments.clear();
        self.agent_panel.composer_input.update(cx, |state, cx| {
            state.set_value("", window, cx);
        });
        self.set_agent_draft_for_slot(outgoing_slot, None);
        self.agent_panel.completion = None;
        self.agent_panel.request_scroll_to_bottom(true, cx);
        self.sync_composer_placeholder(window, cx);
        self.set_agent_last_error(None, cx);
        cx.notify();
    }

    fn build_composer_prompt_payload(&self, raw_text: &str) -> (String, String, Vec<AgentImage>) {
        let trimmed = raw_text.trim();
        let mut parts = Vec::new();
        let mut images = Vec::new();
        for attachment in &self.agent_panel.attachments {
            if let Some(formatted) = attachment.format_for_prompt() {
                parts.push(formatted);
            }
            if let ContextAttachment::Image {
                mime_type,
                base64_data,
                ..
            } = attachment
            {
                images.push(AgentImage {
                    data: base64_data.clone(),
                    mime_type: mime_type.clone(),
                });
            }
        }
        if !trimmed.is_empty() {
            parts.push(trimmed.to_owned());
        }
        (trimmed.to_owned(), parts.join("\n\n"), images)
    }

    fn dispatch_local_queued_prompt(
        &mut self,
        prompt: QueuedPrompt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(handle) = &self.agent_panel.active_handle {
            if let Err(error) = handle.driver.send(AgentCommand::Prompt {
                text: prompt.text.clone(),
                delivery: DeliveryMode::Normal,
                images: prompt.images.clone(),
            }) {
                self.agent_panel.local_queued_prompts.insert(0, prompt);
                self.set_agent_last_error(Some(error.to_string()), cx);
                false
            } else {
                self.agent_panel.prompt_in_flight = true;
                self.materialize_fresh_empty_acp_session();
                self.agent_panel.request_scroll_to_bottom(true, cx);
                self.sync_composer_placeholder(window, cx);
                true
            }
        } else {
            self.agent_panel.local_queued_prompts.insert(0, prompt);
            false
        }
    }

    fn start_interrupt_and_send(&mut self, prompt: QueuedPrompt, cx: &mut Context<Self>) {
        if let Some(prev) = self.agent_panel.pending_immediate_prompt.replace(prompt) {
            self.agent_panel.local_queued_prompts.insert(0, prev);
        }
        if !self.agent_panel.abort_in_flight {
            let Some(handle) = self.agent_panel.active_handle.clone() else {
                if let Some(p) = self.agent_panel.pending_immediate_prompt.take() {
                    self.agent_panel.local_queued_prompts.insert(0, p);
                }
                return;
            };
            self.agent_panel.abort_in_flight = true;
            self.agent_panel.clear_active_interaction();
            self.agent_panel.pending_interaction_queue.clear();
            if let Err(error) = handle.driver.send(AgentCommand::Abort) {
                self.agent_panel.abort_in_flight = false;
                if let Some(p) = self.agent_panel.pending_immediate_prompt.take() {
                    self.agent_panel.local_queued_prompts.insert(0, p);
                }
                self.set_agent_last_error(Some(error.to_string()), cx);
            }
        }
    }

    pub(in crate::workspace) fn send_agent_prompt_immediately(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_panel.is_composer_read_only() {
            return;
        }
        if self.agent_panel.focused_subagent_id.is_some() || self.agent_panel.pending_edit.is_some()
        {
            self.send_agent_prompt(DeliveryMode::Normal, window, cx);
            return;
        }
        let raw_text = self.agent_panel.composer_input.read(cx).value().to_string();
        if raw_text.trim().is_empty() && self.agent_panel.attachments.is_empty() {
            return;
        }
        if !self.agent_panel.is_streaming_or_active() {
            self.send_agent_prompt(DeliveryMode::Normal, window, cx);
            return;
        }
        if self.agent_panel.capabilities.supports_steering {
            self.send_agent_prompt(DeliveryMode::Steer, window, cx);
            return;
        }
        let outgoing_slot = self.active_agent_draft_slot();
        let (history_entry, message_text, images) = self.build_composer_prompt_payload(&raw_text);
        let prompt = QueuedPrompt {
            text: message_text,
            raw_text,
            attachments: std::mem::take(&mut self.agent_panel.attachments),
            images,
        };
        self.agent_panel.record_prompt_history(&history_entry);
        self.agent_panel.composer_input.update(cx, |state, cx| {
            state.set_value("", window, cx);
        });
        self.set_agent_draft_for_slot(outgoing_slot, None);
        self.agent_panel.completion = None;
        self.set_agent_last_error(None, cx);
        self.start_interrupt_and_send(prompt, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn send_local_queued_prompt_immediately(
        &mut self,
        idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_panel.is_composer_read_only()
            || idx >= self.agent_panel.local_queued_prompts.len()
        {
            return;
        }
        let prompt = self.agent_panel.local_queued_prompts.remove(idx);
        if matches!(self.agent_panel.run_state, AgentRunState::Starting) {
            self.agent_panel.local_queued_prompts.insert(0, prompt);
        } else if !self.agent_panel.is_streaming_or_active() {
            self.dispatch_local_queued_prompt(prompt, window, cx);
        } else if self.agent_panel.capabilities.supports_steering {
            if let Some(handle) = &self.agent_panel.active_handle {
                if let Err(error) = handle.driver.send(AgentCommand::Prompt {
                    text: prompt.text.clone(),
                    delivery: DeliveryMode::Steer,
                    images: prompt.images.clone(),
                }) {
                    self.agent_panel.local_queued_prompts.insert(0, prompt);
                    self.set_agent_last_error(Some(error.to_string()), cx);
                }
            } else {
                self.agent_panel.local_queued_prompts.insert(0, prompt);
            }
        } else {
            self.start_interrupt_and_send(prompt, cx);
        }
        cx.notify();
    }

    pub(in crate::workspace) fn edit_local_queued_prompt(
        &mut self,
        idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_panel.is_composer_read_only()
            || idx >= self.agent_panel.local_queued_prompts.len()
        {
            return;
        }
        let prompt = self.agent_panel.local_queued_prompts.remove(idx);
        self.restore_single_queued_prompt_to_composer(prompt, window, cx);
    }

    pub(in crate::workspace) fn edit_pending_immediate_prompt(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_panel.is_composer_read_only() {
            return;
        }
        if let Some(prompt) = self.agent_panel.pending_immediate_prompt.take() {
            self.restore_single_queued_prompt_to_composer(prompt, window, cx);
        }
    }

    fn restore_single_queued_prompt_to_composer(
        &mut self,
        prompt: QueuedPrompt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut restored_atts = Vec::new();
        let restored_text = restore_queued_prompt_parts(
            prompt,
            &mut restored_atts,
            &mut self.agent_panel.next_image_attachment_id,
        );
        if !restored_atts.is_empty() {
            restored_atts.append(&mut self.agent_panel.attachments);
            self.agent_panel.attachments = restored_atts;
        }
        let current = self.agent_panel.composer_input.read(cx).value().to_string();
        let next_text = if current.trim().is_empty() {
            restored_text
        } else if restored_text.is_empty() {
            current.clone()
        } else {
            format!("{restored_text}\n{current}")
        };
        if next_text != current {
            let current_len = current.len();
            self.agent_panel.suppress_next_completion_update = true;
            self.agent_panel.composer_input.update(cx, |state, cx| {
                state.edit_ranges(&[(0..current_len, next_text)], window, cx);
            });
        }
        self.agent_panel.completion = None;
        self.focus_agent_composer(window, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn clear_remote_agent_queue(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_panel.is_composer_read_only()
            || self.agent_panel.focused_subagent_id.is_some()
        {
            return;
        }
        if self.agent_panel.steering_queue.is_empty() && self.agent_panel.follow_up_queue.is_empty()
        {
            return;
        }
        let Some(handle) = self.agent_panel.active_handle.clone() else {
            return;
        };
        if let Err(error) = handle.driver.send(AgentCommand::ClearQueue) {
            self.set_agent_last_error(Some(error.to_string()), cx);
        } else {
            self.focus_agent_composer(window, cx);
        }
        cx.notify();
    }

    pub(super) fn navigate_agent_prompt_history(
        &mut self,
        older: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.agent_panel.completion.is_some()
            || self.agent_panel.is_composer_read_only()
            || self.agent_panel.focused_subagent_id.is_some()
            || self.agent_panel.prompt_history.is_empty()
        {
            return false;
        }

        let (value, cursor, has_selection, on_first_visual_row, on_last_visual_row) = {
            let input = self.agent_panel.composer_input.read(cx);
            let value = input.value().to_string();
            let cursor = input.cursor().min(value.len());
            let selected = input.selected_range();
            (
                value,
                cursor,
                !selected.is_empty(),
                input.is_on_first_visual_row(),
                input.is_on_last_visual_row(),
            )
        };
        if older {
            if !on_first_visual_row {
                return false;
            }
            if self.agent_panel.prompt_history_cursor.is_none()
                && !value.is_empty()
                && (cursor > 0 || has_selection)
            {
                return false;
            }
        } else if self.agent_panel.prompt_history_cursor.is_none() || !on_last_visual_row {
            return false;
        }

        let history_len = self.agent_panel.prompt_history.len();
        let target = if older {
            let next_idx = match self.agent_panel.prompt_history_cursor {
                None => {
                    self.agent_panel.prompt_history_draft = value;
                    history_len - 1
                }
                Some(idx) => idx.saturating_sub(1),
            };
            self.agent_panel.prompt_history_cursor = Some(next_idx);
            self.agent_panel.prompt_history[next_idx].clone()
        } else {
            let Some(idx) = self.agent_panel.prompt_history_cursor else {
                return false;
            };
            if idx + 1 < history_len {
                let next_idx = idx + 1;
                self.agent_panel.prompt_history_cursor = Some(next_idx);
                self.agent_panel.prompt_history[next_idx].clone()
            } else {
                self.agent_panel.prompt_history_cursor = None;
                std::mem::take(&mut self.agent_panel.prompt_history_draft)
            }
        };

        let current = self.agent_panel.composer_input.read(cx).value();
        if current.as_ref() != target.as_str() {
            let current_len = current.len();
            self.agent_panel.suppress_next_completion_update = true;
            self.agent_panel.composer_input.update(cx, |input, cx| {
                input.edit_ranges(&[(0..current_len, target)], window, cx);
            });
        }
        cx.notify();
        true
    }

    pub(in crate::workspace) fn derived_session_title(&self) -> String {
        self.agent_panel
            .title_override
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                self.agent_panel
                    .snapshot
                    .session_id
                    .as_deref()
                    .and_then(|sid| self.session.agent_session_titles.get(sid))
                    .filter(|s| !s.trim().is_empty())
                    .cloned()
            })
            .or_else(|| {
                self.agent_panel
                    .snapshot
                    .session_name
                    .clone()
                    .filter(|s| !s.trim().is_empty())
            })
            .or_else(|| {
                let sid = self.agent_panel.snapshot.session_id.as_deref()?;
                self.agent_panel
                    .sessions
                    .iter()
                    .find(|s| s.id == sid)
                    .map(|s| s.title.clone())
                    .filter(|s| !s.trim().is_empty())
            })
            .or_else(|| first_user_prompt_title(&self.agent_panel.transcript))
            .unwrap_or_else(|| t!("agent.title").into_owned())
    }

    pub(in crate::workspace) fn edit_agent_from_entry(
        &mut self,
        entry_id: String,
        item_idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_panel.is_streaming_or_active()
            || self.agent_panel.is_composer_read_only()
            || self.agent_panel.focused_subagent_id.is_some()
            || self.agent_panel.active_handle.is_none()
            || self
                .agent_panel
                .pending_edit
                .as_ref()
                .is_some_and(|e| e.submitting.is_some())
        {
            return;
        }

        let text = match self.agent_panel.transcript.get(item_idx) {
            Some(TranscriptItem::User { text, .. }) => text.clone(),
            _ => self
                .agent_panel
                .fork_messages
                .iter()
                .find(|m| m.entry_id == entry_id)
                .map(|m| m.text.clone())
                .unwrap_or_default(),
        };

        if let Some(existing) = &mut self.agent_panel.pending_edit {
            existing.entry_id = entry_id;
            existing.target_item_idx = item_idx;
            existing.submitting = None;
        } else {
            let original_session_file = self.current_active_session_key();
            let original_session_name = self.agent_panel.snapshot.session_name.clone();
            let previous_draft = self.agent_panel.composer_input.read(cx).value().to_string();
            let previous_attachments = self.agent_panel.attachments.clone();
            self.agent_panel.pending_edit = Some(PendingMessageEdit {
                entry_id,
                target_item_idx: item_idx,
                original_session_file,
                original_session_name,
                previous_draft,
                previous_attachments,
                submitting: None,
            });
        }

        self.restore_prompt_into_composer(&text, window, cx);
        self.agent_panel
            .transcript_view
            .update(cx, |view, cx| view.set_editing_from(Some(item_idx), cx));
        cx.notify();
    }

    pub(in crate::workspace) fn cancel_pending_message_edit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(edit) = self.agent_panel.pending_edit.take() else {
            return;
        };
        self.agent_panel
            .transcript_view
            .update(cx, |view, cx| view.set_editing_from(None, cx));
        self.agent_panel.attachments = edit.previous_attachments;
        self.agent_panel.composer_input.update(cx, |state, cx| {
            state.set_value(edit.previous_draft, window, cx);
        });
        self.agent_panel.completion = None;
        self.focus_agent_composer(window, cx);
        cx.notify();
    }

    fn discard_pending_edit_preserving_original(
        &mut self,
        _keep_path: Option<&PathBuf>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_panel.pending_edit = None;
        self.agent_panel.pending_edit_cleanup = None;
        self.agent_panel
            .transcript_view
            .update(cx, |view, cx| view.set_editing_from(None, cx));
    }

    fn finish_edit_original_session_cleanup(
        &mut self,
        orig: Option<PathBuf>,
        orig_name: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_key = self.current_active_session_key();
        let Some(orig) = orig else {
            return;
        };
        if current_key.as_ref() == Some(&orig) {
            return;
        }
        self.agent_panel.pending_edit_cleanup = None;
        let effective_name = orig_name.filter(|n| !n.trim().is_empty()).or_else(|| {
            orig.to_str()
                .and_then(|s| self.session.agent_session_titles.get(s))
                .filter(|n| !n.trim().is_empty())
                .cloned()
        });
        if let Some(name) = effective_name {
            if let Some(handle) = &self.agent_panel.active_handle
                && handle
                    .driver
                    .send(AgentCommand::SetSessionName { name: name.clone() })
                    .is_ok()
            {
                self.agent_panel.snapshot.session_name = Some(name.clone());
            }
            if !self.agent_panel.capabilities.supports_session_rename
                && let Some(sid) = self
                    .agent_panel
                    .snapshot
                    .session_id
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
            {
                self.session
                    .agent_session_titles
                    .insert(sid.to_owned(), name);
                self.window_session.session_revision += 1;
            }
        }
        if orig.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            self.delete_agent_session_files(vec![orig], window, cx);
        } else if self.agent_panel.capabilities.supports_session_delete
            && let Some(handle) = &self.agent_panel.active_handle
        {
            _ = handle
                .driver
                .send(AgentCommand::DeleteSession { path: orig });
        }
    }

    fn maybe_run_pending_edit_cleanup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cleanup) = self.agent_panel.pending_edit_cleanup.clone() else {
            return;
        };
        let current_key = self.current_active_session_key();
        if cleanup.original_session_file.is_some() && current_key != cleanup.original_session_file {
            self.finish_edit_original_session_cleanup(
                cleanup.original_session_file,
                cleanup.original_session_name,
                window,
                cx,
            );
        }
    }

    fn delete_agent_session_files(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.repository.as_ref() else {
            return;
        };
        let endpoint = AgentEndpoint::from_repository(repo);
        self.delete_agent_session_files_for_endpoint(endpoint, paths, window, cx);
    }

    fn delete_agent_session_files_for_endpoint(
        &mut self,
        endpoint: AgentEndpoint,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths: Vec<PathBuf> = paths
            .into_iter()
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("jsonl"))
            .collect();
        if paths.is_empty() {
            return;
        }
        #[cfg(test)]
        let test_sessions_env = self.agent_panel.test_sessions_env.clone();

        cx.spawn_in(window, async move |workspace, cx| {
            cx.background_spawn(async move {
                for path in paths {
                    #[cfg(test)]
                    if let (AgentEndpoint::Local, Some(env)) = (&endpoint, &test_sessions_env) {
                        _ = crate::agent::discovery::delete_pi_session_file(&path, Some(env));
                        continue;
                    }
                    _ = endpoint.delete_session(&path);
                }
            })
            .await;
            _ = workspace.update_in(cx, |this, window, cx| {
                this.refresh_agent_sessions(window, cx);
            });
        })
        .detach();
    }

    pub(in crate::workspace) fn fork_agent_from_entry(
        &mut self,
        entry_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_panel.is_composer_read_only()
            || self.agent_panel.focused_subagent_id.is_some()
            || self.agent_panel.is_streaming_or_active()
        {
            return;
        }
        self.discard_pending_edit_preserving_original(None, window, cx);
        let Some(handle) = self.agent_panel.active_handle.clone() else {
            return;
        };
        if let Err(error) = handle.driver.send(AgentCommand::Fork { entry_id }) {
            self.set_agent_last_error(Some(error.to_string()), cx);
            cx.notify();
        } else {
            let _ = window;
        }
    }

    pub(in crate::workspace) fn restore_prompt_into_composer(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (attachments, body) = parse_prompt_with_attachments(text);
        self.agent_panel.attachments = attachments;
        self.agent_panel.composer_input.update(cx, |state, cx| {
            state.set_value(body, window, cx);
        });
        self.agent_panel.completion = None;
        self.focus_agent_composer(window, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn compact_agent_context(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.compact_agent_context_with_instructions(None, window, cx);
    }

    pub(in crate::workspace) fn compact_agent_context_with_instructions(
        &mut self,
        custom_instructions: Option<String>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_panel.is_composer_read_only()
            || self.agent_panel.focused_subagent_id.is_some()
            || self.agent_panel.is_streaming_or_active()
        {
            return;
        }
        let Some(handle) = self.agent_panel.active_handle.clone() else {
            return;
        };
        if let Err(error) = handle.driver.send(AgentCommand::Compact {
            custom_instructions: custom_instructions.filter(|s| !s.trim().is_empty()),
        }) {
            self.set_agent_last_error(Some(error.to_string()), cx);
            cx.notify();
        }
    }

    pub(in crate::workspace) fn abort_agent_retry(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(handle) = self.agent_panel.active_handle.clone() else {
            return;
        };
        if let Err(error) = handle.driver.send(AgentCommand::AbortRetry) {
            self.set_agent_last_error(Some(error.to_string()), cx);
            cx.notify();
        }
    }

    pub(in crate::workspace) fn begin_rename_agent_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_panel.active_handle.is_none() {
            return;
        }
        let current = self
            .agent_panel
            .snapshot
            .session_name
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.derived_session_title());
        self.agent_panel.renaming_session = true;
        self.agent_panel
            .session_rename_input
            .update(cx, |input, cx| {
                input.set_value(current, window, cx);
                input.focus(window, cx);
            });
        cx.notify();
    }

    pub(in crate::workspace) fn commit_rename_agent_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.agent_panel.renaming_session {
            return;
        }
        self.agent_panel.renaming_session = false;
        let name = self
            .agent_panel
            .session_rename_input
            .read(cx)
            .value()
            .trim()
            .to_owned();
        if !name.is_empty()
            && let Some(handle) = &self.agent_panel.active_handle
        {
            if let Err(error) = handle
                .driver
                .send(AgentCommand::SetSessionName { name: name.clone() })
            {
                self.set_agent_last_error(Some(error.to_string()), cx);
            } else {
                self.agent_panel.snapshot.session_name = Some(name.clone());
                if !self.agent_panel.capabilities.supports_session_rename
                    && let Some(sid) = self
                        .agent_panel
                        .snapshot
                        .session_id
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                {
                    self.session
                        .agent_session_titles
                        .insert(sid.to_owned(), name);
                    self.window_session.session_revision += 1;
                }
                self.refresh_agent_sessions(window, cx);
            }
        }
        self.focus_agent_composer(window, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn fork_current_agent_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_panel.is_composer_read_only()
            || self.agent_panel.focused_subagent_id.is_some()
            || self.agent_panel.is_streaming_or_active()
            || !self.agent_panel.capabilities.supports_session_fork
        {
            return;
        }
        self.discard_pending_edit_preserving_original(None, window, cx);
        let Some(handle) = self.agent_panel.active_handle.clone() else {
            return;
        };
        if let Err(error) = handle.driver.send(AgentCommand::ForkSession) {
            self.set_agent_last_error(Some(error.to_string()), cx);
            cx.notify();
        }
    }

    pub(in crate::workspace) fn agent_session_deeplink(&self) -> Option<String> {
        let repo = self.repository.as_ref()?;
        let session = self
            .agent_panel
            .snapshot
            .session_file
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .or_else(|| self.agent_panel.snapshot.session_id.clone())
            .or_else(|| {
                self.session
                    .agent_session_path
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
            })?;
        if session.trim().is_empty() {
            return None;
        }
        let profile = self.active_agent_profile();
        let mut url = url::Url::parse("stroll://agent").ok()?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("repo", &repo.root.to_string_lossy());
            pairs.append_pair("profile", &profile.id);
            pairs.append_pair("session", &session);
        }
        Some(url.to_string())
    }

    pub(in crate::workspace) fn agent_resume_command(&self) -> Option<String> {
        let profile = self.active_agent_profile();
        let cmd_name = Path::new(&profile.command)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&profile.command)
            .to_ascii_lowercase();
        let cmd_stem = cmd_name.strip_suffix(".exe").unwrap_or(&cmd_name);
        if profile.protocol == AgentProtocol::PiRpc || cmd_stem == "pi" {
            let file = self
                .agent_panel
                .snapshot
                .session_file
                .as_ref()
                .or(self.session.agent_session_path.as_ref())?;
            let path_str = file.to_string_lossy();
            let quoted = shlex::try_quote(&path_str).ok()?;
            return Some(format!("pi --session {quoted}"));
        }
        let sid = self
            .agent_panel
            .snapshot
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.session
                    .agent_session_path
                    .as_ref()
                    .and_then(|p| p.to_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })?;
        let quoted = shlex::try_quote(sid).ok()?;
        if cmd_stem == "agy" || profile.id == "agy" {
            Some(format!("agy --resume {quoted}"))
        } else if cmd_stem == "codex" || cmd_stem == "codex-acp" || profile.id == "codex" {
            Some(format!("codex resume {quoted}"))
        } else {
            None
        }
    }

    pub(in crate::workspace) fn open_agent_deeplink(
        &mut self,
        profile_id: Option<String>,
        session_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let profile_id = profile_id.filter(|s| !s.trim().is_empty());
        let session_id = session_id.filter(|s| !s.trim().is_empty());
        if self.repository.is_none() {
            self.agent_panel.pending_deeplink = Some((profile_id, session_id));
            return;
        }

        let target_profile =
            profile_id.filter(|id| self.effective_agent_settings().profile(id).is_some());
        let profile_changed = target_profile
            .as_deref()
            .is_some_and(|id| self.active_agent_profile().id != id);

        if profile_changed {
            if let Some(id) = target_profile {
                self.sync_active_agent_draft_to_session(cx);
                if self
                    .agent_panel
                    .pending_edit
                    .as_ref()
                    .is_none_or(|e| e.submitting.is_none())
                {
                    self.discard_pending_edit_preserving_original(None, window, cx);
                }
                let current_profile_id = self.active_agent_profile().id;
                if !self.agent_panel.session_is_fresh_empty_acp
                    && let Some(key) = self.current_active_session_key()
                    && self.session.agent_last_sessions.get(&current_profile_id) != Some(&key)
                {
                    self.session
                        .agent_last_sessions
                        .insert(current_profile_id, key);
                }
                let had_active_or_open =
                    self.agent_panel.active_handle.is_some() || self.agent_panel_open();
                let had_active = self.agent_panel.active_handle.is_some();
                self.stash_active_session(cx);
                self.session.agent_profile = Some(id.clone());
                self.agent_panel.sessions.clear();
                self.agent_panel.sessions_next_cursor = None;
                self.agent_panel.sessions_loading_more = false;
                self.agent_panel.sessions_last_fetched = None;
                self.agent_panel.sessions_error = None;
                self.window_session.session_revision += 1;

                let target_session = session_id.as_ref().map(PathBuf::from);
                if let Some(path) = target_session.as_ref()
                    && let Some(bg_id) = self.find_background_session_id(&id, path)
                {
                    self.restore_background_session(bg_id, window, cx);
                    self.refresh_agent_sessions(window, cx);
                } else if target_session.is_none()
                    && let Some(bg_id) = self.latest_background_session_for_profile(&id)
                {
                    self.restore_background_session(bg_id, window, cx);
                    self.refresh_agent_sessions(window, cx);
                } else {
                    let next_path = target_session
                        .or_else(|| self.session.agent_last_sessions.get(&id).cloned());
                    if self.session.agent_session_path != next_path {
                        self.session.agent_session_path = next_path.clone();
                        self.window_session.session_revision += 1;
                    }
                    if had_active {
                        self.agent_panel.attachments.clear();
                        self.agent_panel.composer_input.update(cx, |state, cx| {
                            state.set_value("", window, cx);
                        });
                    }
                    if had_active_or_open {
                        self.spawn_agent_session_preserving_background(next_path, window, cx);
                    }
                }
            }
        } else if let Some(sid) = session_id {
            let path = PathBuf::from(&sid);
            if self.agent_panel.active_handle.is_some() {
                self.switch_agent_session(path, window, cx);
            } else if let Some(bg_id) =
                self.find_background_session_id(&self.active_agent_profile().id, &path)
            {
                self.restore_background_session(bg_id, window, cx);
                self.refresh_agent_sessions(window, cx);
            } else if self.session.agent_session_path.as_ref() != Some(&path) {
                self.session.agent_session_path = Some(path);
                self.window_session.session_revision += 1;
            }
        }

        self.open_agent_panel_and_focus(window, cx);
    }

    pub(in crate::workspace) fn cancel_rename_agent_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_panel.renaming_session {
            self.agent_panel.renaming_session = false;
            self.focus_agent_composer(window, cx);
            cx.notify();
        }
    }

    pub(in crate::workspace) fn send_starter_prompt(
        &mut self,
        prompt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_panel.composer_input.update(cx, |state, cx| {
            state.set_value(prompt, window, cx);
        });
        self.send_agent_prompt(DeliveryMode::Normal, window, cx);
    }

    pub(in crate::workspace) fn handle_composer_escape(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_panel.completion.is_some() {
            self.agent_panel.completion = None;
            cx.notify();
            return;
        }
        if self.agent_panel.usage_popover_open {
            self.agent_panel.usage_popover_open = false;
            cx.notify();
            return;
        }
        if self.agent_panel.pending_edit.is_some() {
            self.cancel_pending_message_edit(window, cx);
            return;
        }
        if self.config.current().keyboard.vim_mode {
            self.focus_agent_transcript(window, cx);
        }
    }

    pub(in crate::workspace) fn abort_agent_run(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(sub_sid) = self.agent_panel.focused_subagent_id.clone() {
            if self
                .agent_panel
                .subagents
                .get(&sub_sid)
                .is_some_and(|sub| sub.info.capabilities.can_cancel && sub.is_active())
            {
                self.cancel_subagent(sub_sid, cx);
            }
            let _ = window;
            return;
        }
        let Some(handle) = self.agent_panel.active_handle.clone() else {
            return;
        };
        if let Some(pending) = self.agent_panel.pending_immediate_prompt.take() {
            self.agent_panel.local_queued_prompts.insert(0, pending);
        }
        self.agent_panel.abort_in_flight = true;
        self.agent_panel.clear_active_interaction();
        self.agent_panel.pending_interaction_queue.clear();
        if let Err(error) = handle.driver.send(AgentCommand::Abort) {
            self.agent_panel.abort_in_flight = false;
            self.set_agent_last_error(Some(error.to_string()), cx);
        }
        let _ = window;
        cx.notify();
    }

    pub(in crate::workspace) fn focus_subagent(
        &mut self,
        session_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.agent_panel.subagents.contains_key(&session_id) {
            return;
        }
        if self.agent_panel.focused_subagent_id.as_deref() == Some(session_id.as_str()) {
            return;
        }
        self.agent_panel.completion = None;
        self.agent_panel.usage_popover_open = false;
        if self.agent_panel.pending_edit.is_some() {
            self.cancel_pending_message_edit(window, cx);
        }

        let current_text = self.agent_panel.composer_input.read(cx).value().to_string();
        let current_atts = std::mem::take(&mut self.agent_panel.attachments);
        if let Some(prev_sid) = self.agent_panel.focused_subagent_id.take() {
            if let Some(prev_sub) = self.agent_panel.subagents.get_mut(&prev_sid) {
                prev_sub.draft_text = current_text;
                prev_sub.draft_attachments = current_atts;
            }
        } else {
            self.agent_panel.main_draft_text = current_text;
            self.agent_panel.main_draft_attachments = current_atts;
        }

        self.agent_panel.focused_subagent_id = Some(session_id.clone());
        let (draft_text, draft_atts, transcript, last_error, is_streaming, can_prompt) = {
            let sub = self
                .agent_panel
                .subagents
                .get_mut(&session_id)
                .expect("verified subagent");
            sub.has_unread_output = false;
            (
                sub.draft_text.clone(),
                sub.draft_attachments.clone(),
                sub.transcript.clone(),
                sub.last_error.clone(),
                sub.is_active(),
                sub.info.capabilities.can_prompt,
            )
        };

        if can_prompt {
            self.agent_panel.attachments = draft_atts;
            self.agent_panel.composer_input.update(cx, |state, cx| {
                state.set_value(draft_text, window, cx);
            });
        } else {
            self.agent_panel.attachments.clear();
            self.agent_panel.composer_input.update(cx, |state, cx| {
                state.set_value("", window, cx);
            });
        }

        self.agent_panel.transcript_view.update(cx, |view, cx| {
            view.set_streaming(is_streaming, cx);
            view.set_editing_from(None, cx);
            view.reset_all(&transcript, last_error.as_deref(), cx);
            view.sync_fork_state(&transcript, &[], false, cx);
        });
        self.sync_composer_placeholder(window, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn exit_subagent_view(
        &mut self,
        target_session_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(target_sid) = target_session_id
            && self.agent_panel.subagents.contains_key(&target_sid)
        {
            self.focus_subagent(target_sid, window, cx);
            return;
        }
        let Some(prev_sid) = self.agent_panel.focused_subagent_id.take() else {
            return;
        };
        self.agent_panel.completion = None;
        self.agent_panel.usage_popover_open = false;

        let current_text = self.agent_panel.composer_input.read(cx).value().to_string();
        let current_atts = std::mem::take(&mut self.agent_panel.attachments);
        if let Some(prev_sub) = self.agent_panel.subagents.get_mut(&prev_sid)
            && prev_sub.info.capabilities.can_prompt
        {
            prev_sub.draft_text = current_text;
            prev_sub.draft_attachments = current_atts;
        }

        let main_text = std::mem::take(&mut self.agent_panel.main_draft_text);
        let main_atts = std::mem::take(&mut self.agent_panel.main_draft_attachments);
        self.agent_panel.attachments = main_atts;
        self.agent_panel.composer_input.update(cx, |state, cx| {
            state.set_value(main_text, window, cx);
        });

        let is_streaming = self.agent_panel.is_streaming_or_active();
        let can_fork = self.agent_panel.capabilities.supports_fork;
        let err = self.agent_panel.last_error.as_deref();
        self.agent_panel.transcript_view.update(cx, |view, cx| {
            view.set_streaming(is_streaming, cx);
            view.set_editing_from(None, cx);
            view.reset_all(&self.agent_panel.transcript, err, cx);
            view.sync_fork_state(
                &self.agent_panel.transcript,
                &self.agent_panel.fork_messages,
                can_fork,
                cx,
            );
        });
        self.sync_composer_placeholder(window, cx);
        cx.notify();
    }

    pub(super) fn subagent_breadcrumb_chain(&self) -> Vec<(Option<String>, String)> {
        let root_title = self.derived_session_title();
        let Some(focused_sid) = self.agent_panel.focused_subagent_id.as_deref() else {
            return vec![(None, root_title)];
        };
        let mut chain: Vec<(Option<String>, String)> = Vec::new();
        let mut visited = std::collections::HashSet::new();
        let mut cur = focused_sid;
        while visited.insert(cur.to_owned()) {
            let Some(sub) = self.agent_panel.subagents.get(cur) else {
                break;
            };
            chain.push((Some(sub.info.session_id.clone()), sub.display_title()));
            if sub.info.parent_session_id.is_empty()
                || !self
                    .agent_panel
                    .subagents
                    .contains_key(&sub.info.parent_session_id)
            {
                break;
            }
            cur = &sub.info.parent_session_id;
        }
        chain.push((None, root_title));
        chain.reverse();
        chain
    }

    pub(in crate::workspace) fn cancel_subagent(
        &mut self,
        session_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(handle) = self.agent_panel.active_handle.clone() else {
            return;
        };
        if let Some(sub) = self.agent_panel.subagents.get_mut(&session_id) {
            sub.abort_in_flight = true;
        }
        self.agent_panel.pending_interaction_queue.retain(|req| {
            !interaction_belongs_to_subagent(req, &session_id, &self.agent_panel.subagents)
        });
        if self
            .agent_panel
            .pending_interaction
            .as_ref()
            .is_some_and(|req| {
                interaction_belongs_to_subagent(req, &session_id, &self.agent_panel.subagents)
            })
        {
            self.agent_panel.clear_active_interaction();
        }
        if let Err(error) = handle.driver.send(AgentCommand::CancelSubagent {
            session_id: session_id.clone(),
        }) {
            if let Some(sub) = self.agent_panel.subagents.get_mut(&session_id) {
                sub.abort_in_flight = false;
            }
            self.set_agent_last_error(Some(error.to_string()), cx);
        }
        cx.notify();
    }

    fn activate_pending_interaction(
        &mut self,
        req: InteractionRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.activate_pending_interaction_with_draft(req, None, window, cx);
    }

    fn activate_pending_interaction_with_draft(
        &mut self,
        req: InteractionRequest,
        draft: Option<AgentFormDraft>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_panel.clear_active_interaction();

        let req_id = interaction_request_id(&req).to_owned();
        let timeout_ms = interaction_request_timeout_ms(&req).filter(|ms| *ms > 0);
        let handle_id = self.agent_panel.active_handle.as_ref().map(|h| h.id);

        let should_focus = self.agent_panel_focused(window, cx)
            && !self.agent_panel_has_modal_overlay(cx)
            && !gpui_base::GlobalState::is_in_deferred_context(cx);
        match &req {
            InteractionRequest::Input { .. } | InteractionRequest::Editor { .. } => {
                let placeholder = match &req {
                    InteractionRequest::Input { placeholder, .. } => placeholder
                        .clone()
                        .unwrap_or_else(|| t!("agent.interaction_placeholder").into_owned()),
                    _ => t!("agent.interaction_placeholder").into_owned(),
                };
                let prefill = match &req {
                    InteractionRequest::Editor { prefill, .. } => {
                        prefill.clone().unwrap_or_default()
                    }
                    _ => String::new(),
                };
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(placeholder)
                        .default_value(prefill)
                });
                let enter_id = req_id.clone();
                let sub =
                    cx.subscribe_in(
                        &input,
                        window,
                        move |this, input, event: &InputEvent, window, cx| {
                            if let InputEvent::PressEnter {
                                secondary: false,
                                shift: false,
                            } = event
                                && this.agent_panel.pending_interaction.as_ref().is_some_and(
                                    |pending| interaction_request_id(pending) == enter_id,
                                )
                            {
                                let value = input.read(cx).value().to_string();
                                this.respond_agent_interaction(
                                    InteractionResponse::Value {
                                        id: enter_id.clone(),
                                        value,
                                    },
                                    window,
                                    cx,
                                );
                            }
                        },
                    );
                if should_focus {
                    input.update(cx, |state, cx| {
                        state.focus(window, cx);
                    });
                }
                self.agent_panel.interaction_input = Some(input);
                self.agent_panel.interaction_input_sub = Some(sub);
            }
            InteractionRequest::Form { fields, .. } => {
                let mut single_select = HashMap::new();
                let mut multi_select = HashMap::new();
                let mut booleans = HashMap::new();
                let mut text_inputs = HashMap::new();
                let mut text_input_subs = Vec::new();
                let mut first_text_input: Option<Entity<InputState>> = None;

                for (idx, field) in fields.iter().enumerate() {
                    match &field.kind {
                        FormFieldKind::SingleSelect { default, .. } => {
                            if let Some(val) = draft
                                .as_ref()
                                .and_then(|d| d.single_select.get(&field.name))
                                .cloned()
                                .or_else(|| default.clone())
                            {
                                single_select.insert(field.name.clone(), val);
                            }
                        }
                        FormFieldKind::MultiSelect { default, .. } => {
                            if let Some(vals) = draft
                                .as_ref()
                                .and_then(|d| d.multi_select.get(&field.name))
                                .cloned()
                            {
                                multi_select.insert(field.name.clone(), vals);
                            } else if !default.is_empty() {
                                multi_select
                                    .insert(field.name.clone(), default.iter().cloned().collect());
                            }
                        }
                        FormFieldKind::Boolean { default } => {
                            let val = draft
                                .as_ref()
                                .and_then(|d| d.booleans.get(&field.name))
                                .copied()
                                .or(*default)
                                .unwrap_or(false);
                            booleans.insert(field.name.clone(), val);
                        }
                        FormFieldKind::Text {
                            default,
                            format,
                            secret,
                            ..
                        } => {
                            let initial = draft
                                .as_ref()
                                .and_then(|d| d.text_values.get(&field.name))
                                .cloned()
                                .or_else(|| default.clone())
                                .unwrap_or_default();
                            let placeholder = format.clone().unwrap_or_else(|| {
                                t!("agent.interaction_placeholder").into_owned()
                            });
                            let masked = *secret;
                            let input = cx.new(|cx| {
                                let state = InputState::new(window, cx)
                                    .placeholder(placeholder)
                                    .default_value(initial);
                                if masked { state.masked(true) } else { state }
                            });
                            let sub = self.subscribe_form_text_input(&input, &req_id, window, cx);
                            if idx == 0 {
                                first_text_input = Some(input.clone());
                            }
                            text_inputs.insert(field.name.clone(), input);
                            text_input_subs.push(sub);
                        }
                        FormFieldKind::Number {
                            integer, default, ..
                        } => {
                            let initial = draft
                                .as_ref()
                                .and_then(|d| d.text_values.get(&field.name))
                                .cloned()
                                .or_else(|| default.map(|n| format_number_default(n, *integer)))
                                .unwrap_or_default();
                            let input = cx.new(|cx| {
                                InputState::new(window, cx)
                                    .placeholder("0")
                                    .default_value(initial)
                            });
                            let sub = self.subscribe_form_text_input(&input, &req_id, window, cx);
                            if idx == 0 {
                                first_text_input = Some(input.clone());
                            }
                            text_inputs.insert(field.name.clone(), input);
                            text_input_subs.push(sub);
                        }
                    }
                }

                self.agent_panel.interaction_form = Some(AgentInteractionFormState {
                    single_select,
                    multi_select,
                    booleans,
                    text_inputs,
                    text_input_subs,
                    validation_error: None,
                });
                if should_focus {
                    if let Some(input) = first_text_input {
                        input.update(cx, |state, cx| {
                            state.focus(window, cx);
                        });
                    } else {
                        self.agent_panel.interaction_focus.focus(window, cx);
                    }
                }
            }
            InteractionRequest::Select { .. }
            | InteractionRequest::Confirm { .. }
            | InteractionRequest::Permission { .. } => {
                if should_focus {
                    self.agent_panel.interaction_focus.focus(window, cx);
                }
            }
        }
        self.agent_panel.pending_interaction = Some(req);

        if let Some(ms) = timeout_ms {
            let duration = Duration::from_millis(ms);
            self.agent_panel.interaction_deadline = Some(Instant::now() + duration);
            self.agent_panel.interaction_timeout_task =
                cx.spawn_in(window, async move |workspace, cx| {
                    cx.background_executor().timer(duration).await;
                    _ = workspace.update_in(cx, |this, window, cx| {
                        let still_active =
                            this.agent_panel.active_handle.as_ref().map(|h| h.id) == handle_id
                                && this.agent_panel.pending_interaction.as_ref().is_some_and(
                                    |pending| interaction_request_id(pending) == req_id,
                                );
                        if still_active {
                            this.respond_agent_interaction(
                                InteractionResponse::Cancel { id: req_id },
                                window,
                                cx,
                            );
                        }
                    });
                });
        }
    }

    fn schedule_background_interaction_timeout(
        &mut self,
        handle_id: u64,
        req_id: String,
        duration: Duration,
        cx: &mut Context<Self>,
    ) {
        let task = cx.spawn(async move |workspace, cx| {
            cx.background_executor().timer(duration).await;
            _ = workspace.update(cx, |this, cx| {
                let Some(bg) = this.agent_panel.background_sessions.get_mut(&handle_id) else {
                    return;
                };
                if !bg
                    .pending_interaction
                    .as_ref()
                    .is_some_and(|pending| interaction_request_id(pending) == req_id)
                {
                    return;
                }
                bg.pending_interaction = None;
                bg.interaction_form_draft = None;
                bg.interaction_deadline = None;
                bg.interaction_timeout_task = Task::ready(());
                _ = bg.handle.driver.send(AgentCommand::RespondInteraction(
                    InteractionResponse::Cancel { id: req_id },
                ));
                if let Some(next_req) = bg.pending_interaction_queue.pop_front() {
                    let next_id = interaction_request_id(&next_req).to_owned();
                    let next_timeout =
                        interaction_request_timeout_ms(&next_req).filter(|ms| *ms > 0);
                    bg.pending_interaction = Some(next_req);
                    if let Some(ms) = next_timeout {
                        let next_duration = Duration::from_millis(ms);
                        bg.interaction_deadline = Some(Instant::now() + next_duration);
                        this.schedule_background_interaction_timeout(
                            handle_id,
                            next_id,
                            next_duration,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        });
        if let Some(bg) = self.agent_panel.background_sessions.get_mut(&handle_id) {
            bg.interaction_timeout_task = task;
        }
    }

    fn subscribe_form_text_input(
        &self,
        input: &Entity<InputState>,
        req_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        let sub_req_id = req_id.to_owned();
        cx.subscribe_in(
            input,
            window,
            move |this, _input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    if let Some(form) = &mut this.agent_panel.interaction_form
                        && form.validation_error.take().is_some()
                    {
                        cx.notify();
                    }
                }
                InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                } => {
                    if this
                        .agent_panel
                        .pending_interaction
                        .as_ref()
                        .is_some_and(|pending| interaction_request_id(pending) == sub_req_id)
                    {
                        this.submit_agent_form_interaction(window, cx);
                    }
                }
                _ => {}
            },
        )
    }

    pub(in crate::workspace) fn submit_agent_form_interaction(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(InteractionRequest::Form { id, fields, .. }) =
            self.agent_panel.pending_interaction.as_ref()
        else {
            return;
        };
        let req_id = id.clone();
        let fields = fields.clone();
        let Some(form) = self.agent_panel.interaction_form.as_mut() else {
            return;
        };

        let mut content = serde_json::Map::new();
        let mut error_msg: Option<String> = None;

        for field in &fields {
            match validate_and_collect_form_field(field, form, cx) {
                Ok(Some(value)) => {
                    content.insert(field.name.clone(), value);
                }
                Ok(None) => {}
                Err(msg) => {
                    error_msg = Some(msg);
                    break;
                }
            }
        }

        if let Some(msg) = error_msg {
            form.validation_error = Some(msg);
            cx.notify();
            return;
        }

        self.respond_agent_interaction(
            InteractionResponse::FormAccept {
                id: req_id,
                content,
            },
            window,
            cx,
        );
    }

    pub(in crate::workspace) fn respond_agent_interaction(
        &mut self,
        response: InteractionResponse,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(handle) = self.agent_panel.active_handle.clone() else {
            return;
        };
        self.agent_panel.clear_active_interaction();
        if let Err(error) = handle
            .driver
            .send(AgentCommand::RespondInteraction(response))
        {
            self.set_agent_last_error(Some(error.to_string()), cx);
        }
        if let Some(next_req) = self.agent_panel.pending_interaction_queue.pop_front() {
            self.activate_pending_interaction(next_req, window, cx);
        } else {
            self.focus_agent_composer(window, cx);
        }
        cx.notify();
    }

    fn load_agent_profile_preferences(&mut self, profile_id: &str) -> AgentProfilePreferences {
        if let Some(prefs) = self.agent_panel.profile_prefs_cache.get(profile_id) {
            return prefs.clone();
        }
        let prefs = self
            .store
            .agent_profile_preferences(profile_id)
            .ok()
            .flatten()
            .unwrap_or_default();
        self.agent_panel
            .profile_prefs_cache
            .insert(profile_id.to_owned(), prefs.clone());
        prefs
    }

    fn save_agent_profile_preferences(
        &mut self,
        profile_id: &str,
        f: impl FnOnce(&mut AgentProfilePreferences),
    ) {
        let mut prefs = self.load_agent_profile_preferences(profile_id);
        f(&mut prefs);
        self.agent_panel
            .profile_prefs_cache
            .insert(profile_id.to_owned(), prefs.clone());
        _ = self.store.set_agent_profile_preferences(profile_id, &prefs);
    }

    #[allow(dead_code)]
    pub(in crate::workspace) fn set_agent_model(
        &mut self,
        provider: String,
        model_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let profile_id = self.active_agent_profile().id;
        let prev = self.load_agent_profile_preferences(&profile_id);
        self.save_agent_profile_preferences(&profile_id, |prefs| {
            prefs.model_provider = Some(provider.clone());
            prefs.model_id = Some(model_id.clone());
        });
        self.agent_panel.applied_prefs_mask |= PREF_MODEL;
        self.agent_panel.pref_model_in_flight = false;
        self.agent_panel.pending_pref_rollbacks.error_seen = false;
        self.agent_panel.pending_pref_rollbacks.model = Some((
            profile_id,
            prev.model_provider,
            prev.model_id,
            provider.clone(),
            model_id.clone(),
        ));
        if let Some(handle) = &self.agent_panel.active_handle {
            if let Err(error) = handle.driver.send(AgentCommand::SetModel {
                provider: provider.clone(),
                model_id: model_id.clone(),
            }) {
                self.set_agent_last_error(Some(error.to_string()), cx);
            } else if let Some(model) = self
                .agent_panel
                .models
                .iter()
                .find(|m| m.id == model_id && (provider.is_empty() || m.provider == provider))
                .cloned()
            {
                self.agent_panel.snapshot.model = Some(model);
            }
        }
        self.focus_agent_composer(window, cx);
        cx.notify();
    }

    #[allow(dead_code)]
    pub(in crate::workspace) fn set_agent_thinking_level(
        &mut self,
        level: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.agent_panel.capabilities.supports_thinking_level {
            return;
        }
        let offered = !self.agent_panel.thinking_levels.is_empty()
            || !self.agent_panel.thinking_level_choices.is_empty();
        let valid = offered
            && (self.agent_panel.thinking_levels.iter().any(|l| l == &level)
                || self
                    .agent_panel
                    .thinking_level_choices
                    .iter()
                    .any(|c| c.value == level));
        if !valid {
            return;
        }
        let profile_id = self.active_agent_profile().id;
        let prev = self.load_agent_profile_preferences(&profile_id);
        self.save_agent_profile_preferences(&profile_id, |prefs| {
            prefs.thinking_level = Some(level.clone());
        });
        self.agent_panel.applied_prefs_mask |= PREF_THINKING;
        self.agent_panel.pending_pref_rollbacks.error_seen = false;
        self.agent_panel.pending_pref_rollbacks.thinking_level =
            Some((profile_id, prev.thinking_level, level.clone()));
        if let Some(handle) = &self.agent_panel.active_handle {
            if let Err(error) = handle.driver.send(AgentCommand::SetThinkingLevel {
                level: level.clone(),
            }) {
                self.set_agent_last_error(Some(error.to_string()), cx);
            } else {
                self.agent_panel.snapshot.thinking_level = Some(level);
            }
        }
        self.focus_agent_composer(window, cx);
        cx.notify();
    }

    #[allow(dead_code)]
    pub(in crate::workspace) fn set_agent_mode(
        &mut self,
        mode_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let profile_id = self.active_agent_profile().id;
        let prev = self.load_agent_profile_preferences(&profile_id);
        self.save_agent_profile_preferences(&profile_id, |prefs| {
            prefs.mode_id = Some(mode_id.clone());
        });
        self.agent_panel.applied_prefs_mask |= PREF_MODE;
        self.agent_panel.pending_pref_rollbacks.error_seen = false;
        self.agent_panel.pending_pref_rollbacks.mode_id =
            Some((profile_id, prev.mode_id, mode_id.clone()));
        if let Some(handle) = &self.agent_panel.active_handle {
            if let Err(error) = handle.driver.send(AgentCommand::SetMode {
                mode_id: mode_id.clone(),
            }) {
                self.set_agent_last_error(Some(error.to_string()), cx);
            } else {
                self.agent_panel.current_mode_id = Some(mode_id);
            }
        }
        self.focus_agent_composer(window, cx);
        cx.notify();
    }

    #[allow(dead_code)]
    pub(in crate::workspace) fn set_agent_config_option(
        &mut self,
        config_id: String,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let profile_id = self.active_agent_profile().id;
        let prev = self.load_agent_profile_preferences(&profile_id);
        let prev_value = prev.config_options.get(&config_id).cloned();
        self.save_agent_profile_preferences(&profile_id, |prefs| {
            prefs
                .config_options
                .insert(config_id.clone(), value.clone());
        });
        self.agent_panel.applied_prefs_mask |= PREF_CONFIG;
        self.agent_panel.pending_pref_rollbacks.error_seen = false;
        self.agent_panel
            .pending_pref_rollbacks
            .config_options
            .insert(config_id.clone(), (profile_id, prev_value, value.clone()));
        if let Some(handle) = &self.agent_panel.active_handle {
            if let Err(error) = handle.driver.send(AgentCommand::SetConfigOption {
                config_id: config_id.clone(),
                value: value.clone(),
            }) {
                self.set_agent_last_error(Some(error.to_string()), cx);
            } else if let Some(opt) = self
                .agent_panel
                .config_options
                .iter_mut()
                .find(|opt| opt.id == config_id)
            {
                opt.current_value = value;
            }
        }
        self.focus_agent_composer(window, cx);
        cx.notify();
    }

    fn apply_pref_restore_op(&mut self, op: PrefRestoreOp) {
        match op {
            PrefRestoreOp::Model {
                profile_id,
                provider,
                model_id,
            } => {
                self.save_agent_profile_preferences(&profile_id, |prefs| {
                    prefs.model_provider = provider;
                    prefs.model_id = model_id;
                });
            }
            PrefRestoreOp::ThinkingLevel { profile_id, level } => {
                self.save_agent_profile_preferences(&profile_id, |prefs| {
                    prefs.thinking_level = level;
                });
            }
            PrefRestoreOp::ModeId {
                profile_id,
                mode_id,
            } => {
                self.save_agent_profile_preferences(&profile_id, |prefs| {
                    prefs.mode_id = mode_id;
                });
            }
            PrefRestoreOp::ConfigOption {
                profile_id,
                config_id,
                value,
            } => {
                self.save_agent_profile_preferences(&profile_id, |prefs| match value {
                    Some(v) => {
                        prefs.config_options.insert(config_id, v);
                    }
                    None => {
                        prefs.config_options.remove(&config_id);
                    }
                });
            }
        }
    }

    fn apply_saved_preferences_if_needed(&mut self) {
        let Some(handle) = self.agent_panel.active_handle.clone() else {
            return;
        };
        let profile_id = handle.profile.id.clone();
        let prefs = self.load_agent_profile_preferences(&profile_id);
        apply_saved_preferences_with_mask(
            &prefs,
            &handle,
            &self.agent_panel.capabilities,
            &self.agent_panel.snapshot,
            &self.agent_panel.models,
            &self.agent_panel.thinking_levels,
            &self.agent_panel.thinking_level_choices,
            &self.agent_panel.modes,
            self.agent_panel.current_mode_id.as_deref(),
            &self.agent_panel.config_options,
            &mut self.agent_panel.applied_prefs_mask,
            &mut self.agent_panel.pref_model_in_flight,
        );
    }

    fn apply_saved_preferences_for_background(&mut self, handle_id: u64) {
        let Some(profile_id) = self
            .agent_panel
            .background_sessions
            .get(&handle_id)
            .map(|bg| bg.handle.profile.id.clone())
        else {
            return;
        };
        let prefs = self.load_agent_profile_preferences(&profile_id);
        let Some(bg) = self.agent_panel.background_sessions.get_mut(&handle_id) else {
            return;
        };
        apply_saved_preferences_with_mask(
            &prefs,
            &bg.handle,
            &bg.capabilities,
            &bg.snapshot,
            &bg.models,
            &bg.thinking_levels,
            &bg.thinking_level_choices,
            &bg.modes,
            bg.current_mode_id.as_deref(),
            &bg.config_options,
            &mut bg.applied_prefs_mask,
            &mut bg.pref_model_in_flight,
        );
    }

    #[allow(dead_code)]
    pub(in crate::workspace) fn background_session_status(
        &self,
        profile_id: &str,
        summary: &AgentSessionSummary,
    ) -> Option<BackgroundSessionIndicator> {
        let project_key = self.current_project_key();
        self.agent_panel
            .background_sessions
            .values()
            .filter(|bg| {
                bg.handle.profile.id == profile_id
                    && project_key
                        .as_deref()
                        .is_none_or(|key| bg.handle.project_key == key)
                    && (bg.matches_session_key(&summary.path)
                        || bg.snapshot.session_id.as_deref() == Some(summary.id.as_str()))
            })
            .max_by_key(|bg| (bg.last_active_at, bg.handle.id))
            .map(BackgroundAgentSession::indicator)
    }

    pub(super) fn profile_background_indicator(
        &self,
        profile_id: &str,
    ) -> Option<BackgroundSessionIndicator> {
        let project_key = self.current_project_key();
        let mut best: Option<BackgroundSessionIndicator> = None;
        for bg in self.agent_panel.background_sessions.values() {
            if bg.handle.profile.id != profile_id {
                continue;
            }
            if project_key
                .as_deref()
                .is_some_and(|key| bg.handle.project_key != key)
            {
                continue;
            }
            match bg.indicator() {
                BackgroundSessionIndicator::Attention => {
                    return Some(BackgroundSessionIndicator::Attention);
                }
                BackgroundSessionIndicator::Running => {
                    best = Some(BackgroundSessionIndicator::Running);
                }
                BackgroundSessionIndicator::Unread => {
                    if best.is_none() {
                        best = Some(BackgroundSessionIndicator::Unread);
                    }
                }
                BackgroundSessionIndicator::Idle => {}
            }
        }
        best
    }

    #[allow(dead_code)]
    pub(in crate::workspace) fn request_delete_agent_session_from_picker(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = Instant::now();
        if self
            .agent_panel
            .pending_delete_session
            .as_ref()
            .is_some_and(|(pending_path, expires_at)| pending_path == &path && *expires_at > now)
        {
            self.agent_panel.pending_delete_session = None;
            self.agent_panel.pending_delete_timer = Task::ready(());
            self.delete_agent_session_from_picker(path, window, cx);
            return;
        }
        let expires_at = now + Duration::from_millis(2500);
        self.agent_panel.pending_delete_session = Some((path.clone(), expires_at));
        self.agent_panel.pending_delete_timer = cx.spawn_in(window, async move |workspace, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(2500))
                .await;
            _ = workspace.update(cx, |this, cx| {
                if this
                    .agent_panel
                    .pending_delete_session
                    .as_ref()
                    .is_some_and(|(p, exp)| p == &path && *exp == expires_at)
                {
                    this.agent_panel.pending_delete_session = None;
                    cx.notify();
                }
            });
        });
        cx.notify();
    }

    #[allow(dead_code)]
    pub(in crate::workspace) fn delete_agent_session_from_picker(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.delete_agent_sessions_batch(vec![path], true, window, cx);
    }

    pub(in crate::workspace) fn delete_agent_sessions_batch(
        &mut self,
        paths: Vec<PathBuf>,
        from_picker: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let mut unique_paths = Vec::new();
        let mut seen = BTreeSet::new();
        for path in paths {
            if seen.insert(path.clone()) {
                unique_paths.push(path);
            }
        }

        let mut deletable = Vec::new();
        let mut active_deleted = false;
        let mut active_deleted_is_jsonl = false;

        for path in unique_paths {
            let is_active =
                self.agent_panel.active_handle.is_some() && self.is_active_session_key(&path);
            if is_active && self.agent_panel.is_streaming_or_active() {
                continue;
            }
            let matching_bg_ids: Vec<u64> = self
                .agent_panel
                .background_sessions
                .iter()
                .filter_map(|(id, bg)| bg.matches_session_key(&path).then_some(*id))
                .collect();
            if matching_bg_ids.iter().any(|id| {
                self.agent_panel
                    .background_sessions
                    .get(id)
                    .is_some_and(BackgroundAgentSession::is_streaming_or_active)
            }) {
                continue;
            }
            for id in matching_bg_ids {
                if let Some(bg) = self.agent_panel.background_sessions.remove(&id) {
                    if bg.capabilities.supports_session_close
                        && let Some(session_id) = bg
                            .snapshot
                            .session_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    {
                        _ = bg.handle.driver.send(AgentCommand::CloseSession {
                            session_id: session_id.to_owned(),
                        });
                    }
                    _ = bg.handle.driver.send(AgentCommand::Shutdown);
                    self.agent_panel.hub.remove(id);
                }
            }
            if is_active {
                active_deleted = true;
                if path.extension().and_then(|ext| ext.to_str()) == Some("jsonl") {
                    active_deleted_is_jsonl = true;
                }
            }
            deletable.push(path);
        }

        if deletable.is_empty() {
            return;
        }

        let mut delete_keys: Vec<String> = Vec::new();
        for path in &deletable {
            let path_str = path.to_string_lossy().into_owned();
            delete_keys.push(path_str.clone());
            for s in &self.agent_panel.sessions {
                if s.path == *path || s.id == path_str {
                    delete_keys.push(s.id.clone());
                }
            }
            for rec in &self.agent_panel.indexed_catalog {
                if rec.summary.path == *path || rec.summary.id == path_str {
                    delete_keys.push(rec.summary.id.clone());
                }
            }
        }
        delete_keys.sort();
        delete_keys.dedup();

        let key_set: BTreeSet<&str> = delete_keys.iter().map(String::as_str).collect();
        let path_set: BTreeSet<&Path> = deletable.iter().map(PathBuf::as_path).collect();

        if self
            .session
            .agent_session_path
            .as_deref()
            .is_some_and(|p| path_set.contains(p))
        {
            self.session.agent_session_path = None;
            self.window_session.session_revision += 1;
        }
        let prev_len = self.session.agent_last_sessions.len();
        self.session
            .agent_last_sessions
            .retain(|_, last| !path_set.contains(last.as_path()));
        if self.session.agent_last_sessions.len() != prev_len {
            self.window_session.session_revision += 1;
        }
        let prev_starred_len = self.session.agent_starred_sessions.len();
        self.session
            .agent_starred_sessions
            .retain(|key| !key_set.contains(key.as_str()));
        if self.session.agent_starred_sessions.len() != prev_starred_len {
            self.window_session.session_revision += 1;
        }
        let prev_drafts_len = self.session.agent_session_drafts.len();
        self.session
            .agent_session_drafts
            .retain(|key, _| !key_set.contains(key.as_str()) && !path_set.contains(Path::new(key)));
        if self.session.agent_session_drafts.len() != prev_drafts_len {
            self.window_session.session_revision += 1;
        }

        self.agent_panel
            .sessions
            .retain(|s| !path_set.contains(s.path.as_path()) && !key_set.contains(s.id.as_str()));
        self.agent_panel.indexed_catalog.retain(|r| {
            !path_set.contains(r.summary.path.as_path()) && !key_set.contains(r.summary.id.as_str())
        });
        for key in &delete_keys {
            self.agent_panel.indexed_sessions.remove(key);
            self.agent_panel.session_manager_selected_ids.remove(key);
        }
        if let Some(results) = self.agent_panel.session_search_results.as_mut() {
            results.retain(|r| {
                !path_set.contains(r.summary.path.as_path())
                    && !key_set.contains(r.summary.id.as_str())
            });
        }
        self.agent_panel.session_manager_confirm_batch_delete = false;

        let endpoint_key = self.active_endpoint_key();
        let profile_id = self.active_agent_profile().id;
        let index = self.store.agent_session_index();
        let _ = index.delete_sessions(&endpoint_key, &profile_id, &delete_keys);
        if let Ok(stats) = index.index_stats(&endpoint_key, &profile_id) {
            self.agent_panel.session_index_stats = stats;
        }

        let mut jsonl_paths = Vec::new();
        let mut acp_paths = Vec::new();
        for path in deletable {
            if path.extension().and_then(|ext| ext.to_str()) == Some("jsonl") {
                jsonl_paths.push(path);
            } else {
                acp_paths.push(path);
            }
        }

        if active_deleted {
            let preserved = {
                let text = self.agent_panel.composer_input.read(cx).value().to_string();
                (!text.is_empty() || !self.agent_panel.attachments.is_empty())
                    .then(|| (text, self.agent_panel.attachments.clone()))
            };
            self.agent_panel.active_session_key = None;
            self.agent_panel.snapshot.session_file = None;
            self.agent_panel.snapshot.session_id = None;
            if active_deleted_is_jsonl {
                self.spawn_agent_session(None, window, cx);
            } else {
                if from_picker {
                    self.agent_panel.session_picker_open = false;
                }
                self.reset_or_respawn_new_agent_session(window, cx);
            }
            if let Some((text, attachments)) = preserved {
                self.agent_panel.attachments = attachments;
                if self.agent_panel.composer_input.read(cx).value().as_ref() != text.as_str() {
                    self.agent_panel.suppress_next_completion_update = true;
                    self.agent_panel.composer_input.update(cx, |state, cx| {
                        state.set_value(text, window, cx);
                    });
                }
                self.sync_active_agent_draft_to_session(cx);
            }
        }

        if !jsonl_paths.is_empty() {
            self.delete_agent_session_files(jsonl_paths, window, cx);
        }

        if !acp_paths.is_empty() {
            if self.agent_panel.capabilities.supports_session_delete
                && self.agent_panel.active_handle.is_some()
            {
                for path in acp_paths {
                    if !self
                        .agent_panel
                        .pending_acp_delete_queue
                        .iter()
                        .any(|queued| queued == &path)
                    {
                        self.agent_panel.pending_acp_delete_queue.push_back(path);
                    }
                }
                self.agent_panel.acp_delete_batch_had_work = true;
                self.dispatch_next_pending_acp_delete(cx);
            } else {
                self.refresh_agent_sessions(window, cx);
            }
        }

        cx.notify();
    }

    fn dispatch_next_pending_acp_delete(&mut self, cx: &mut Context<Self>) {
        if self.agent_panel.acp_delete_in_flight {
            return;
        }
        let Some(handle) = self.agent_panel.active_handle.clone() else {
            self.agent_panel.pending_acp_delete_queue.clear();
            self.agent_panel.acp_delete_batch_had_work = false;
            return;
        };
        while let Some(path) = self.agent_panel.pending_acp_delete_queue.pop_front() {
            match handle.driver.send(AgentCommand::DeleteSession { path }) {
                Ok(()) => {
                    self.agent_panel.acp_delete_in_flight = true;
                    return;
                }
                Err(error) => {
                    self.set_agent_last_error(Some(error.to_string()), cx);
                }
            }
        }
        self.agent_panel.acp_delete_batch_had_work = false;
    }

    fn handle_agent_session_deleted_event(
        &mut self,
        session_id: &str,
        error: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_panel.acp_delete_in_flight = false;
        if let Some(err) = error {
            self.set_agent_last_error(Some(err), cx);
        } else {
            let path = PathBuf::from(session_id);
            self.agent_panel
                .sessions
                .retain(|s| s.id != session_id && s.path != path);
            self.agent_panel
                .indexed_catalog
                .retain(|r| r.summary.id != session_id && r.summary.path != path);
            self.agent_panel.indexed_sessions.remove(session_id);
            self.agent_panel
                .session_manager_selected_ids
                .remove(session_id);
            if let Some(results) = self.agent_panel.session_search_results.as_mut() {
                results.retain(|r| r.summary.id != session_id && r.summary.path != path);
            }
            let endpoint_key = self.active_endpoint_key();
            let profile_id = self.active_agent_profile().id;
            let index = self.store.agent_session_index();
            let _ = index.delete_sessions(&endpoint_key, &profile_id, &[session_id.to_owned()]);
            if let Ok(stats) = index.index_stats(&endpoint_key, &profile_id) {
                self.agent_panel.session_index_stats = stats;
            }
        }

        if !self.agent_panel.pending_acp_delete_queue.is_empty() {
            self.dispatch_next_pending_acp_delete(cx);
        } else {
            self.agent_panel.acp_delete_batch_had_work = false;
            self.refresh_agent_sessions(window, cx);
        }
    }

    #[allow(dead_code)]
    pub(in crate::workspace) fn retry_takeover_read_only_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session_id) = self
            .agent_panel
            .read_only_session
            .as_ref()
            .map(|ro| ro.session_id.clone())
        else {
            return;
        };
        self.switch_agent_session(PathBuf::from(session_id), window, cx);
    }

    #[allow(dead_code)]
    pub(in crate::workspace) fn refresh_read_only_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((session_id, can_rpc_read)) =
            self.agent_panel.read_only_session.as_mut().map(|ro| {
                ro.refreshing = true;
                (ro.session_id.clone(), ro.can_rpc_read)
            })
        else {
            return;
        };
        if can_rpc_read {
            if let Some(handle) = &self.agent_panel.active_handle {
                if let Err(err) = handle.driver.send(AgentCommand::ReadSession { session_id }) {
                    if let Some(ro) = &mut self.agent_panel.read_only_session {
                        ro.refreshing = false;
                    }
                    self.set_agent_last_error(Some(err.to_string()), cx);
                }
            } else if let Some(ro) = &mut self.agent_panel.read_only_session {
                ro.refreshing = false;
            }
        } else {
            let is_local_codex = self.repository.as_ref().is_none_or(|r| r.ssh.is_none()) && {
                let p = self.active_agent_profile();
                p.id == "codex" || p.command.contains("codex")
            };
            if is_local_codex {
                self.load_codex_rollout_read_only(session_id, window, cx);
            } else if let Some(ro) = &mut self.agent_panel.read_only_session {
                ro.refreshing = false;
            }
        }
        cx.notify();
    }

    #[allow(dead_code)]
    pub(in crate::workspace) fn fork_read_only_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .agent_panel
            .read_only_session
            .as_ref()
            .is_none_or(|ro| !ro.can_fork)
        {
            return;
        }
        let Some(handle) = self.agent_panel.active_handle.clone() else {
            return;
        };
        self.agent_panel.pending_fork_read_only_backup = self.agent_panel.read_only_session.take();
        self.agent_panel.read_only_load_task = Task::ready(());
        self.sync_composer_placeholder(window, cx);
        if let Err(error) = handle.driver.send(AgentCommand::ForkSession) {
            self.agent_panel.read_only_session =
                self.agent_panel.pending_fork_read_only_backup.take();
            self.sync_composer_placeholder(window, cx);
            self.set_agent_last_error(Some(error.to_string()), cx);
        }
        cx.notify();
    }

    fn load_codex_rollout_read_only(
        &mut self,
        session_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(test)]
        let test_env = self.agent_panel.test_sessions_env.clone();
        self.agent_panel.read_only_load_task = cx.spawn_in(window, async move |workspace, cx| {
            let sid_for_bg = session_id.clone();
            let result = cx
                .background_spawn(async move {
                    #[cfg(test)]
                    if let Some(env) = test_env.as_ref() {
                        return crate::agent::discovery::read_codex_session_rollout(
                            &sid_for_bg,
                            Some(env),
                        );
                    }
                    crate::agent::discovery::read_codex_session_rollout(&sid_for_bg, None)
                })
                .await;
            _ = workspace.update(cx, |this, cx| {
                let Some(ro) = &mut this.agent_panel.read_only_session else {
                    return;
                };
                if ro.session_id != session_id {
                    return;
                }
                ro.refreshing = false;
                match result {
                    Ok(Some(loaded)) => {
                        if let Some(t) = loaded.title.filter(|s| !s.trim().is_empty()) {
                            this.agent_panel.snapshot.session_name = Some(t);
                        }
                        this.agent_panel.transcript = loaded.messages;
                        if loaded.usage.is_some() {
                            this.agent_panel.usage = loaded.usage;
                        }
                        this.agent_panel.transcript_view.update(cx, |view, cx| {
                            view.set_streaming(false, cx);
                            view.reset_all(
                                &this.agent_panel.transcript,
                                this.agent_panel.last_error.as_deref(),
                                cx,
                            );
                            view.sync_fork_state(&this.agent_panel.transcript, &[], false, cx);
                        });
                        this.index_active_agent_transcript(false, cx);
                    }
                    Ok(None) => {}
                    Err(err) => {
                        this.set_agent_last_error(Some(err.to_string()), cx);
                    }
                }
                cx.notify();
            });
        });
    }

    pub(in crate::workspace) fn set_agent_last_error(
        &mut self,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.agent_panel.last_error = error;
        let error_ref = self.agent_panel.last_error.as_deref();
        self.agent_panel
            .transcript_view
            .update(cx, |view, cx| view.set_last_error(error_ref, cx));
    }

    pub(crate) fn open_agent_link_from(
        &mut self,
        base: &Path,
        href: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dest) =
            crate::docs::link_destination_for_repo(base, self.repository.as_deref(), href)
        {
            match dest {
                crate::docs::Destination::External(url) => {
                    cx.open_url(url.as_str());
                }
                crate::docs::Destination::Local { path, fragment } => {
                    let target_str = match fragment {
                        Some(frag) => format!("{}#{frag}", path.to_string_lossy()),
                        None => path.to_string_lossy().into_owned(),
                    };
                    self.open_agent_link(&target_str, window, cx);
                }
            }
        } else {
            self.open_agent_link(href, window, cx);
        }
    }

    fn resolve_file_url_target(&self, trimmed: &str) -> AgentTargetResolution {
        let Some(crate::docs::Destination::Local { path, fragment }) =
            crate::docs::file_url_destination_for_repo(self.repository.as_deref(), trimmed)
        else {
            return AgentTargetResolution::Invalid;
        };
        let mut line_1_based = None;
        let resolved = match self.resolve_local_link_path(path.clone()) {
            Ok(resolved) => Ok(resolved),
            Err(error) => {
                let not_found = error.chain().any(|cause| {
                    cause
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                });
                if not_found
                    && fragment.is_none()
                    && let Some(raw) = path.to_str()
                    && let (stripped, Some(line)) =
                        crate::docs::link_preview::split_path_and_line_spec(raw)
                    && let Ok(fallback) = self.resolve_local_link_path(PathBuf::from(stripped))
                {
                    line_1_based = Some(line);
                    Ok(fallback)
                } else {
                    Err(error)
                }
            }
        };
        match resolved {
            Ok(resolved) => AgentTargetResolution::Resolved(self.build_local_agent_target(
                resolved,
                fragment,
                line_1_based,
            )),
            Err(error) => AgentTargetResolution::FileError { path, error },
        }
    }

    fn build_local_agent_target(
        &self,
        resolved: PathBuf,
        fragment: Option<String>,
        line_1_based: Option<u32>,
    ) -> AgentLinkTarget {
        let is_directory = if resolved.is_absolute() {
            resolved.is_dir()
        } else {
            self.repository
                .as_ref()
                .is_some_and(|repo| repo.children.contains_key(&resolved))
        };
        let repo_relative = (!resolved.is_absolute()).then(|| resolved.clone());
        let absolute = if resolved.is_absolute() {
            Some(resolved.clone())
        } else {
            self.repository
                .as_ref()
                .map(|repo| repo.root.join(&resolved))
        };
        let is_markdown = !is_directory
            && (self.is_effective_markdown(&resolved) || crate::docs::is_markdown(&resolved));
        AgentLinkTarget::Local {
            open_path: resolved,
            repo_relative,
            absolute,
            fragment,
            line_1_based,
            is_directory,
            is_markdown,
        }
    }

    fn resolve_agent_link_target(&self, href: &str) -> AgentTargetResolution {
        let trimmed = href.trim();
        if trimmed.is_empty() {
            return AgentTargetResolution::Invalid;
        }
        if trimmed.starts_with("//") {
            return url::Url::parse(&format!("https:{trimmed}"))
                .ok()
                .map_or(AgentTargetResolution::Invalid, |url| {
                    AgentTargetResolution::Resolved(AgentLinkTarget::External(url))
                });
        }
        let has_drive = matches!(
            trimmed.as_bytes(),
            [b'a'..=b'z' | b'A'..=b'Z', b':', b'/' | b'\\', ..]
        );
        if !has_drive
            && let Ok(url) = url::Url::parse(trimmed)
            && (matches!(url.scheme(), "http" | "https" | "mailto" | "file")
                || trimmed.contains("://")
                || (!url.scheme().contains('.')
                    && crate::docs::link_preview::split_path_and_line_spec(trimmed)
                        .1
                        .is_none()))
        {
            return match url.scheme() {
                "http" | "https" | "mailto" => {
                    AgentTargetResolution::Resolved(AgentLinkTarget::External(url))
                }
                "file" => self.resolve_file_url_target(trimmed),
                _ => AgentTargetResolution::Invalid,
            };
        }

        let (raw_path, raw_fragment) = trimmed
            .split_once('#')
            .map_or((trimmed, None), |(p, f)| (p, Some(f)));
        let raw_path = raw_path.split_once('?').map_or(raw_path, |(p, _)| p);
        let fragment = raw_fragment
            .and_then(|value| {
                percent_encoding::percent_decode_str(value)
                    .decode_utf8()
                    .ok()
            })
            .filter(|value| !value.is_empty())
            .map(|value| value.into_owned());
        let (path_part, line_1_based) = if fragment.is_none() {
            crate::docs::link_preview::split_path_and_line_spec(raw_path)
        } else {
            (raw_path, None)
        };
        let decoded = percent_encoding::percent_decode_str(path_part)
            .decode_utf8()
            .unwrap_or(std::borrow::Cow::Borrowed(path_part));
        if decoded.is_empty() || decoded.contains('\0') {
            return AgentTargetResolution::Invalid;
        }
        let target_path = Path::new(decoded.as_ref());
        let resolved = if target_path.is_absolute() {
            match self.resolve_local_link_path(target_path.to_path_buf()) {
                Ok(resolved) => resolved,
                Err(error) => {
                    let not_found = error.chain().any(|cause| {
                        cause
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                    });
                    if not_found
                        && let Some(rooted) = decoded.strip_prefix('/')
                        && let Some(rel) = normalize_agent_relative_path(Path::new(rooted))
                        && self
                            .repository
                            .as_ref()
                            .is_some_and(|repo| repo.exists(&rel))
                    {
                        rel
                    } else {
                        return AgentTargetResolution::FileError {
                            path: target_path.to_path_buf(),
                            error,
                        };
                    }
                }
            }
        } else {
            let Some(normalized) = normalize_agent_relative_path(target_path) else {
                return AgentTargetResolution::Invalid;
            };
            normalized
        };
        AgentTargetResolution::Resolved(self.build_local_agent_target(
            resolved,
            fragment,
            line_1_based,
        ))
    }

    fn resolve_agent_repo_target(
        &self,
        rel_path: &str,
        line_1_based: Option<u32>,
    ) -> AgentTargetResolution {
        let trimmed = rel_path.trim();
        if trimmed.is_empty() || trimmed == "." {
            return AgentTargetResolution::Invalid;
        }
        if trimmed
            .get(..7)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("file://"))
        {
            let mut res = self.resolve_file_url_target(trimmed);
            if let AgentTargetResolution::Resolved(AgentLinkTarget::Local {
                line_1_based: ref mut existing_line,
                ..
            }) = res
                && existing_line.is_none()
            {
                *existing_line = line_1_based;
            }
            return res;
        }
        if Path::new(trimmed).is_absolute() {
            let raw = PathBuf::from(trimmed);
            return match self.resolve_local_link_path(raw.clone()) {
                Ok(resolved) => AgentTargetResolution::Resolved(self.build_local_agent_target(
                    resolved,
                    None,
                    line_1_based,
                )),
                Err(error) => AgentTargetResolution::FileError { path: raw, error },
            };
        }
        let rel = trimmed.trim_start_matches("./").trim_end_matches('/');
        if rel.is_empty() || rel == "." {
            return AgentTargetResolution::Invalid;
        }
        AgentTargetResolution::Resolved(self.build_local_agent_target(
            PathBuf::from(rel),
            None,
            line_1_based,
        ))
    }

    pub(crate) fn open_agent_link(
        &mut self,
        href: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.resolve_agent_link_target(href) {
            AgentTargetResolution::Resolved(AgentLinkTarget::External(url)) => {
                cx.open_url(url.as_str());
            }
            AgentTargetResolution::Resolved(AgentLinkTarget::Local {
                open_path,
                fragment,
                line_1_based,
                ..
            }) => {
                self.open_resolved_agent_target(open_path, fragment, line_1_based, window, cx);
            }
            AgentTargetResolution::FileError { path, error } => {
                toast::file_failure(self, toast::FileOperation::Open, &path, error, window, cx);
            }
            AgentTargetResolution::Invalid => {
                if !href.trim().is_empty() {
                    toast::link_failed(href, window, cx);
                }
            }
        }
    }

    pub(in crate::workspace) fn open_agent_repo_path(
        &mut self,
        rel_path: &str,
        line_1_based: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.resolve_agent_repo_target(rel_path, line_1_based) {
            AgentTargetResolution::Resolved(AgentLinkTarget::Local {
                open_path,
                fragment,
                line_1_based,
                ..
            }) => {
                self.open_resolved_agent_target(open_path, fragment, line_1_based, window, cx);
            }
            AgentTargetResolution::FileError { path, error } => {
                toast::file_failure(self, toast::FileOperation::Open, &path, error, window, cx);
            }
            AgentTargetResolution::Resolved(AgentLinkTarget::External(url)) => {
                cx.open_url(url.as_str());
            }
            AgentTargetResolution::Invalid => {}
        }
    }

    fn open_agent_markdown_in_docs(
        &mut self,
        target: PathBuf,
        fragment: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate_document(target, fragment, window, cx);
        if self.standalone_state.standalone {
            self.sync_standalone_title(window, cx);
            self.sync_standalone_watcher(window, cx);
        }
    }

    fn open_resolved_agent_target(
        &mut self,
        target: PathBuf,
        fragment: Option<String>,
        line_1_based: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_directory = if target.is_absolute() {
            target.is_dir()
        } else {
            self.repository
                .as_ref()
                .is_some_and(|repo| repo.children.contains_key(&target))
        };
        if is_directory {
            if self.view != WorkspaceView::Editor {
                self.switch_view(WorkspaceView::Editor, window, cx);
                if self.view != WorkspaceView::Editor {
                    return;
                }
            }
            if !target.is_absolute() {
                self.reveal_in_file_tree(target, false, false, true, window, cx);
            }
            return;
        }
        let flash_line = line_1_based.map(|line| line.max(1)).or_else(|| {
            let is_md = self.is_effective_markdown(&target) || crate::docs::is_markdown(&target);
            let frag = fragment.clone()?;
            let pos = Self::fragment_source_position(is_md, frag)?;
            match pos {
                SourcePosition::Lsp(pos) => Some(pos.line + 1),
                _ => None,
            }
        });
        if self.view == WorkspaceView::Docs
            && crate::docs::is_markdown(&target)
            && flash_line.is_none()
        {
            self.open_agent_markdown_in_docs(target, fragment, window, cx);
            return;
        }
        self.open_resolved_agent_in_editor(target, fragment, line_1_based, window, cx);
    }

    fn open_resolved_agent_in_editor(
        &mut self,
        target: PathBuf,
        fragment: Option<String>,
        line_1_based: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut position = line_1_based
            .map(|line| SourcePosition::Lsp(lsp_types::Position::new(line.saturating_sub(1), 0)));
        let mut flash_line = line_1_based.map(|line| line.max(1));
        if position.is_none()
            && let Some(frag) = fragment.clone()
        {
            let is_md = self.is_effective_markdown(&target) || crate::docs::is_markdown(&target);
            position = Self::fragment_source_position(is_md, frag);
            if let Some(SourcePosition::Lsp(pos)) = &position {
                flash_line = Some(pos.line + 1);
            }
        }
        let origin = self
            .editor_preview_history_location(window, cx)
            .unwrap_or_else(|| self.locator_history_origin(window, cx));
        if self.view != WorkspaceView::Editor {
            self.switch_view(WorkspaceView::Editor, window, cx);
            if self.view != WorkspaceView::Editor {
                return;
            }
        }
        if let Some(line) = flash_line {
            self.agent_panel.pending_flash = Some((target.clone(), line));
        }
        self.request_file(
            target.clone(),
            FileOpen::Jump {
                position,
                from: origin,
            },
            window,
            cx,
        );
        if let Some(line) = flash_line {
            self.try_apply_agent_flash(&target, line, cx);
        }
    }

    fn build_agent_link_menu(
        &self,
        mut menu: gpui_component::menu::PopupMenu,
        resolution: AgentTargetResolution,
        raw_href: &str,
        workspace: &WeakEntity<Self>,
    ) -> gpui_component::menu::PopupMenu {
        use gpui_component::menu::PopupMenuItem;

        match resolution {
            AgentTargetResolution::Resolved(AgentLinkTarget::External(url)) => {
                let label = if url.scheme() == "mailto" {
                    t!("terminal.open_link")
                } else {
                    t!("docs.open_in_browser")
                };
                let copy_url = url.to_string();
                menu = menu.item(PopupMenuItem::link(label, url.as_str())).item(
                    PopupMenuItem::new(t!("terminal.copy_link"))
                        .icon(IconName::Copy)
                        .on_click(move |_, window, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
                            toast::copied(&copy_url, window, cx);
                        }),
                );
                menu
            }
            AgentTargetResolution::Resolved(AgentLinkTarget::Local {
                open_path,
                repo_relative,
                absolute,
                fragment,
                line_1_based,
                is_directory,
                is_markdown,
            }) => {
                if !is_directory {
                    if is_markdown {
                        let ws = workspace.clone();
                        let path = open_path.clone();
                        let frag = fragment.clone();
                        menu = menu.item(
                            PopupMenuItem::new(t!("tabs.open_in_docs"))
                                .icon(IconName::BookOpen)
                                .on_click(move |_, window, cx| {
                                    _ = ws.update(cx, |this, cx| {
                                        this.open_agent_markdown_in_docs(
                                            path.clone(),
                                            frag.clone(),
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                        );
                    }
                    let ws = workspace.clone();
                    let path = open_path.clone();
                    let frag = fragment.clone();
                    menu = menu.item(
                        PopupMenuItem::new(t!("docs.open_in_workspace"))
                            .icon(IconName::FileInput)
                            .on_click(move |_, window, cx| {
                                _ = ws.update(cx, |this, cx| {
                                    this.open_resolved_agent_in_editor(
                                        path.clone(),
                                        frag.clone(),
                                        line_1_based,
                                        window,
                                        cx,
                                    );
                                });
                            }),
                    );
                }
                if let Some(rel) = repo_relative.clone() {
                    let ws = workspace.clone();
                    let reveal_rel = rel.clone();
                    menu = menu.item(
                        PopupMenuItem::new(t!("tabs.reveal_in_tree"))
                            .icon(IconName::CircleDot)
                            .on_click(move |_, window, cx| {
                                _ = ws.update(cx, |this, cx| {
                                    if this.view != WorkspaceView::Editor {
                                        this.switch_view(WorkspaceView::Editor, window, cx);
                                        if this.view != WorkspaceView::Editor {
                                            return;
                                        }
                                    }
                                    this.reveal_in_file_tree(
                                        reveal_rel.clone(),
                                        false,
                                        false,
                                        true,
                                        window,
                                        cx,
                                    );
                                });
                            }),
                    );
                    menu = self.system_tree_menu(menu, &rel, is_directory, false, false);
                }
                let copy_line_1_based = line_1_based.or_else(|| {
                    fragment
                        .as_deref()
                        .and_then(crate::docs::line_fragment)
                        .map(|zero| zero + 1)
                });
                if repo_relative.is_some() || absolute.is_some() || copy_line_1_based.is_some() {
                    menu = menu.separator();
                }
                if let Some(rel) = &repo_relative {
                    let display = crate::paths::display(rel);
                    menu = menu.item(
                        PopupMenuItem::new(t!("tabs.copy_relative_path"))
                            .icon(IconName::Copy)
                            .on_click(move |_, window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(display.clone()));
                                toast::copied(&display, window, cx);
                            }),
                    );
                }
                if let Some(line) = copy_line_1_based {
                    let base = repo_relative.as_deref().unwrap_or(&open_path);
                    let display = format!("{}:{line}", crate::paths::display(base));
                    menu = menu.item(
                        PopupMenuItem::new(t!("editor.copy_path_and_line"))
                            .icon(IconName::Copy)
                            .on_click(move |_, window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(display.clone()));
                                toast::path_and_line_copied(&display, window, cx);
                            }),
                    );
                }
                if let Some(abs) = &absolute {
                    let display = crate::paths::display(abs);
                    let label = if repo_relative.is_some() {
                        t!("tabs.copy_absolute_path")
                    } else {
                        t!("docs.copy_path")
                    };
                    menu = menu.item(PopupMenuItem::new(label).icon(IconName::Copy).on_click(
                        move |_, window, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(display.clone()));
                            toast::copied(&display, window, cx);
                        },
                    ));
                }
                if !is_directory && let Some(rel) = repo_relative {
                    let ws = workspace.clone();
                    menu = menu.separator().item(
                        PopupMenuItem::new(t!("agent.add_to_agent"))
                            .icon(IconName::Bot)
                            .on_click(move |_, window, cx| {
                                _ = ws.update(cx, |this, cx| {
                                    this.attach_path_to_agent(&rel, true, window, cx);
                                });
                            }),
                    );
                }
                menu
            }
            AgentTargetResolution::FileError { .. } | AgentTargetResolution::Invalid => {
                let raw = raw_href.trim().to_owned();
                if !raw.is_empty() {
                    menu = menu.item(
                        PopupMenuItem::new(t!("terminal.copy_link"))
                            .icon(IconName::Copy)
                            .on_click(move |_, window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(raw.clone()));
                                toast::copied(&raw, window, cx);
                            }),
                    );
                }
                menu
            }
        }
    }

    pub(in crate::workspace) fn flush_pending_agent_flash(&mut self, cx: &mut Context<Self>) {
        if let Some((path, line)) = self.agent_panel.pending_flash.clone()
            && self.try_apply_agent_flash(&path, line, cx)
        {
            self.agent_panel.pending_flash = None;
        }
    }

    fn try_apply_agent_flash(
        &mut self,
        path: &Path,
        line_1_based: u32,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(file) = self.files.get(path) else {
            return false;
        };
        if file.restore_position.is_some() {
            return false;
        }
        let row = line_1_based.saturating_sub(1);
        file.editor.update(cx, |editor, cx| {
            let text = editor.text();
            let line_count = text.lines_len();
            if line_count == 0 {
                return;
            }
            let clamped = row.min(line_count.saturating_sub(1) as u32) as usize;
            let start = text.line_start_offset(clamped);
            let end = start + text.line_len(clamped);
            if end > start {
                flash_editor_range(editor, start..end, cx);
            }
        });
        true
    }

    fn drain_next_local_queued_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent_panel.read_only_session.is_some()
            || self.agent_panel.pending_fork_read_only_backup.is_some()
            || self.agent_panel.is_streaming_or_active()
        {
            return;
        }
        let next = self
            .agent_panel
            .pending_immediate_prompt
            .take()
            .or_else(|| {
                (!self.agent_panel.local_queued_prompts.is_empty())
                    .then(|| self.agent_panel.local_queued_prompts.remove(0))
            });
        let Some(prompt) = next else {
            return;
        };
        self.dispatch_local_queued_prompt(prompt, window, cx);
    }

    pub(in crate::workspace) fn apply_agent_event(
        &mut self,
        event: AgentEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut notify_workspace = true;
        match event {
            AgentEvent::Ready {
                state,
                models,
                thinking_levels,
                messages,
            } => {
                let is_streaming = state.is_streaming;
                self.agent_panel.idle_switch_backup = None;
                self.agent_panel.pending_fork_read_only_backup = None;
                self.agent_panel.session_loading = false;
                self.agent_panel.prompt_in_flight = false;
                self.agent_panel.abort_in_flight = false;
                self.agent_panel.run_state = if state.is_compacting {
                    AgentRunState::Compacting
                } else if state.is_streaming {
                    AgentRunState::Streaming
                } else {
                    AgentRunState::Idle
                };
                let profile = self.active_agent_profile();
                let locator = resolve_session_locator(
                    profile.protocol,
                    state.session_file.as_ref(),
                    state.session_id.as_deref(),
                );
                let loaded_requested = self.agent_panel.active_session_key.is_some()
                    && self.agent_panel.active_session_key == locator;
                if profile.protocol == AgentProtocol::Acp
                    && messages.is_empty()
                    && !loaded_requested
                {
                    self.agent_panel.session_is_fresh_empty_acp = true;
                    if let Some(stale_key) = self
                        .agent_panel
                        .active_session_key
                        .as_ref()
                        .filter(|key| Some(*key) != locator.as_ref())
                    {
                        let mut changed = false;
                        if self.session.agent_session_path.as_ref() == Some(stale_key) {
                            self.session.agent_session_path = None;
                            changed = true;
                        }
                        if self.session.agent_last_sessions.get(&profile.id) == Some(stale_key) {
                            self.session.agent_last_sessions.remove(&profile.id);
                            changed = true;
                        }
                        if changed {
                            self.window_session.session_revision += 1;
                        }
                    }
                    self.agent_panel.active_session_key = locator;
                } else {
                    self.agent_panel.session_is_fresh_empty_acp = false;
                    self.persist_agent_session_locator(
                        state.session_file.as_ref(),
                        state.session_id.as_deref(),
                    );
                }
                self.agent_panel.snapshot = state;
                self.agent_panel.models = models;
                self.agent_panel.thinking_levels = thinking_levels;
                self.agent_panel.transcript = messages;
                let endpoint_key = self.active_endpoint_key();
                let hydration_sid = resolve_session_id_for_index(
                    profile.protocol,
                    self.agent_panel.snapshot.session_file.as_ref(),
                    self.agent_panel.snapshot.session_id.as_deref(),
                    self.agent_panel.active_session_key.as_deref(),
                );
                hydrate_transcript_timings_with_index(
                    &self.store.agent_session_index(),
                    &endpoint_key,
                    &profile.id,
                    hydration_sid.as_deref(),
                    &mut self.agent_panel.transcript,
                );
                self.agent_panel.subagents.clear();
                self.agent_panel.subagent_order.clear();
                self.agent_panel.focused_subagent_id = None;
                self.agent_panel.subagents_strip_collapsed = false;
                self.agent_panel.main_draft_text.clear();
                self.agent_panel.main_draft_attachments.clear();
                if self.agent_panel.prompt_history.is_empty() {
                    for item in &self.agent_panel.transcript {
                        if let TranscriptItem::User { text, .. } = item {
                            let parsed = transcript_view::parse_user_message(text);
                            let body = parsed.body.trim();
                            if !body.is_empty()
                                && self.agent_panel.prompt_history.last().map(String::as_str)
                                    != Some(body)
                            {
                                self.agent_panel.prompt_history.push(body.to_owned());
                            }
                        }
                    }
                }
                self.agent_panel.last_error = None;
                self.agent_panel.usage = None;
                let can_fork = self.agent_panel.capabilities.supports_fork;
                self.agent_panel.transcript_view.update(cx, |view, cx| {
                    view.set_streaming(is_streaming, cx);
                    view.reset_all(&self.agent_panel.transcript, None, cx);
                    view.sync_fork_state(
                        &self.agent_panel.transcript,
                        &self.agent_panel.fork_messages,
                        can_fork,
                        cx,
                    );
                });
                self.sync_composer_placeholder(window, cx);
                self.apply_saved_preferences_if_needed();
                self.drain_next_local_queued_prompt(window, cx);
                let stale = self
                    .agent_panel
                    .sessions_last_fetched
                    .is_none_or(|t| t.elapsed() > Duration::from_secs(15));
                if !self.agent_panel.sessions_loading
                    && (self.agent_panel.sessions.is_empty() || stale)
                {
                    self.refresh_agent_sessions(window, cx);
                }
                self.index_active_agent_transcript(false, cx);
                self.maybe_run_pending_edit_cleanup(window, cx);
            }
            AgentEvent::RunStateChanged(run_state) => {
                let is_streaming = matches!(run_state, AgentRunState::Streaming);
                self.agent_panel.prompt_in_flight = false;
                if is_streaming {
                    self.agent_panel.last_submitted_draft = None;
                }
                if matches!(
                    run_state,
                    AgentRunState::Streaming
                        | AgentRunState::Idle
                        | AgentRunState::Closed
                        | AgentRunState::Failed(_)
                ) {
                    self.agent_panel.session_loading = false;
                }
                if matches!(
                    run_state,
                    AgentRunState::Idle | AgentRunState::Closed | AgentRunState::Failed(_)
                ) {
                    self.agent_panel.abort_in_flight = false;
                }
                self.agent_panel.snapshot.is_streaming = is_streaming;
                self.agent_panel.snapshot.is_compacting =
                    matches!(run_state, AgentRunState::Compacting);
                self.agent_panel.run_state = run_state;
                if self.agent_panel.focused_subagent_id.is_none() {
                    self.agent_panel.transcript_view.update(cx, |view, cx| {
                        view.set_streaming(is_streaming, cx);
                    });
                    self.sync_composer_placeholder(window, cx);
                }
            }
            AgentEvent::TranscriptReplaced(mut items) => {
                self.agent_panel.idle_switch_backup = None;
                let old_timings = extract_turn_timings(&self.agent_panel.transcript);
                if !old_timings.is_empty() {
                    apply_turn_timings(&mut items, &old_timings);
                }
                let profile = self.active_agent_profile();
                let endpoint_key = self.active_endpoint_key();
                let hydration_sid = resolve_session_id_for_index(
                    profile.protocol,
                    self.agent_panel.snapshot.session_file.as_ref(),
                    self.agent_panel.snapshot.session_id.as_deref(),
                    self.agent_panel.active_session_key.as_deref(),
                );
                hydrate_transcript_timings_with_index(
                    &self.store.agent_session_index(),
                    &endpoint_key,
                    &profile.id,
                    hydration_sid.as_deref(),
                    &mut items,
                );
                self.agent_panel.transcript = items;
                if self.agent_panel.focused_subagent_id.is_none() {
                    let err = self.agent_panel.last_error.as_deref();
                    let can_fork = self.agent_panel.capabilities.supports_fork;
                    self.agent_panel.transcript_view.update(cx, |view, cx| {
                        view.reset_all(&self.agent_panel.transcript, err, cx);
                        view.sync_fork_state(
                            &self.agent_panel.transcript,
                            &self.agent_panel.fork_messages,
                            can_fork,
                            cx,
                        );
                    });
                }
                self.index_active_agent_transcript(false, cx);
            }
            AgentEvent::MessageStarted { item } => {
                let was_empty = self.agent_panel.transcript.is_empty();
                let is_timed_user = matches!(
                    item,
                    TranscriptItem::User {
                        timestamp_ms: Some(_),
                        ..
                    }
                );
                self.materialize_fresh_empty_acp_session();
                if matches!(item, TranscriptItem::Assistant { .. }) {
                    self.agent_panel.last_submitted_draft = None;
                }
                let item_idx = upsert_transcript_item(&mut self.agent_panel.transcript, item);
                if self.agent_panel.focused_subagent_id.is_none() {
                    self.agent_panel.transcript_view.update(cx, |view, cx| {
                        view.sync_item_at(&self.agent_panel.transcript, item_idx, cx);
                    });
                }
                if is_timed_user {
                    self.index_active_agent_transcript(true, cx);
                }
                notify_workspace = was_empty;
            }
            AgentEvent::MessageUpdated { id, blocks, usage } => {
                let was_empty = self.agent_panel.transcript.is_empty();
                let item_idx = apply_message_updated_to_transcript(
                    &mut self.agent_panel.transcript,
                    &self.agent_panel.snapshot,
                    id,
                    blocks,
                    usage,
                );
                if self.agent_panel.focused_subagent_id.is_none() {
                    self.agent_panel.transcript_view.update(cx, |view, cx| {
                        view.sync_item_at(&self.agent_panel.transcript, item_idx, cx);
                    });
                }
                notify_workspace = was_empty;
            }
            AgentEvent::MessageEnded { item } => {
                let was_empty = self.agent_panel.transcript.is_empty();
                self.materialize_fresh_empty_acp_session();
                let item_idx = upsert_transcript_item(&mut self.agent_panel.transcript, item);
                if self.agent_panel.focused_subagent_id.is_none() {
                    self.agent_panel.transcript_view.update(cx, |view, cx| {
                        view.sync_item_at(&self.agent_panel.transcript, item_idx, cx);
                    });
                }
                notify_workspace = was_empty;
            }
            AgentEvent::ToolExecutionStarted {
                tool_call_id,
                tool_name: _,
                args,
                repo_paths,
            } => {
                self.agent_panel
                    .tool_repo_paths
                    .insert(tool_call_id.clone(), repo_paths.clone());
                if let Some(item_idx) = update_tool_call_in_transcript(
                    &mut self.agent_panel.transcript,
                    &tool_call_id,
                    |call| {
                        if let AssistantBlock::ToolCall {
                            arguments,
                            status,
                            repo_paths: existing_paths,
                            ..
                        } = call
                        {
                            *arguments = args.clone();
                            *status = ToolCallStatus::Running;
                            if !repo_paths.is_empty() {
                                *existing_paths = repo_paths.clone();
                            }
                        }
                    },
                ) && self.agent_panel.focused_subagent_id.is_none()
                {
                    self.agent_panel.transcript_view.update(cx, |view, cx| {
                        view.sync_tool_call(
                            &self.agent_panel.transcript,
                            item_idx,
                            &tool_call_id,
                            cx,
                        );
                    });
                }
                notify_workspace = false;
            }
            AgentEvent::ToolExecutionUpdated {
                tool_call_id,
                tool_name: _,
                partial_output,
            } => {
                if let Some(item_idx) = update_tool_call_in_transcript(
                    &mut self.agent_panel.transcript,
                    &tool_call_id,
                    |call| {
                        if let AssistantBlock::ToolCall {
                            status,
                            partial_output: existing_partial,
                            ..
                        } = call
                        {
                            *status = ToolCallStatus::Running;
                            *existing_partial = partial_output.clone();
                        }
                    },
                ) && self.agent_panel.focused_subagent_id.is_none()
                {
                    self.agent_panel.transcript_view.update(cx, |view, cx| {
                        view.sync_tool_call(
                            &self.agent_panel.transcript,
                            item_idx,
                            &tool_call_id,
                            cx,
                        );
                    });
                }
                notify_workspace = false;
            }
            AgentEvent::ToolExecutionEnded {
                tool_call_id,
                tool_name,
                output,
                is_error,
                duration_ms,
            } => {
                if let Some(item_idx) = update_tool_call_in_transcript(
                    &mut self.agent_panel.transcript,
                    &tool_call_id,
                    |call| {
                        if let AssistantBlock::ToolCall {
                            status,
                            output: existing_output,
                            is_error: existing_err,
                            duration_ms: existing_dur,
                            ..
                        } = call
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
                    },
                ) && self.agent_panel.focused_subagent_id.is_none()
                {
                    self.agent_panel.transcript_view.update(cx, |view, cx| {
                        view.sync_tool_call(
                            &self.agent_panel.transcript,
                            item_idx,
                            &tool_call_id,
                            cx,
                        );
                    });
                }
                notify_workspace = false;
                if !is_error && is_file_modifying_tool(&tool_name) {
                    let mut paths = self
                        .agent_panel
                        .tool_repo_paths
                        .get(&tool_call_id)
                        .cloned()
                        .unwrap_or_default();
                    if paths.is_empty() {
                        paths = tool_call_repo_paths_in_transcript(
                            &self.agent_panel.transcript,
                            &tool_call_id,
                        );
                    }
                    if !paths.is_empty() {
                        let sync_paths: Vec<PathBuf> = paths
                            .into_iter()
                            .map(|p| PathBuf::from(p.trim_start_matches("./")))
                            .collect();
                        self.sync_document_paths(sync_paths, window, cx);
                    }
                    if should_rescan_after_tool(&tool_name) {
                        self.rescan_workspace(window, cx);
                    }
                }
            }
            AgentEvent::QueueUpdated {
                steering,
                follow_up,
            } => {
                self.agent_panel.steering_queue = steering;
                self.agent_panel.follow_up_queue = follow_up;
            }
            AgentEvent::PromptHandled { message: _ } => {}
            AgentEvent::PromptRejected { message, error } => {
                self.agent_panel.prompt_in_flight = false;
                self.set_agent_last_error(Some(error), cx);
                if self
                    .agent_panel
                    .composer_input
                    .read(cx)
                    .value()
                    .trim()
                    .is_empty()
                    && self.agent_panel.attachments.is_empty()
                {
                    if let Some((draft_text, draft_atts)) =
                        self.agent_panel.last_submitted_draft.take()
                    {
                        self.agent_panel.attachments = draft_atts;
                        self.agent_panel.composer_input.update(cx, |state, cx| {
                            state.set_value(draft_text, window, cx);
                        });
                        self.agent_panel.completion = None;
                    } else if !message.is_empty() {
                        self.restore_prompt_into_composer(&message, window, cx);
                    }
                } else {
                    self.agent_panel.last_submitted_draft = None;
                }
            }
            AgentEvent::QueueClearedRestored {
                steering,
                follow_up,
            } => {
                self.agent_panel.steering_queue.clear();
                self.agent_panel.follow_up_queue.clear();
                let mut combined = Vec::new();
                combined.extend(steering);
                combined.extend(follow_up);
                if !combined.is_empty() {
                    let restored = combined.join("\n");
                    let current = self.agent_panel.composer_input.read(cx).value().to_string();
                    let next = if current.trim().is_empty() {
                        restored
                    } else {
                        format!("{restored}\n{current}")
                    };
                    if next != current {
                        let current_len = current.len();
                        self.agent_panel.suppress_next_completion_update = true;
                        self.agent_panel.composer_input.update(cx, |state, cx| {
                            state.edit_ranges(&[(0..current_len, next)], window, cx);
                        });
                    }
                }
            }
            AgentEvent::SessionInfoChanged {
                name,
                session_id,
                session_file,
            } => {
                let has_name = name.is_some();
                if name.is_some() {
                    self.agent_panel.snapshot.session_name = name;
                }
                if session_id.is_some() {
                    self.agent_panel.snapshot.session_id = session_id;
                }
                if let Some(file) = session_file {
                    self.agent_panel.snapshot.session_file = Some(file);
                }
                if has_name {
                    self.agent_panel.session_is_fresh_empty_acp = false;
                }
                if self.agent_panel.session_is_fresh_empty_acp {
                    let profile = self.active_agent_profile();
                    self.agent_panel.active_session_key = resolve_session_locator(
                        profile.protocol,
                        self.agent_panel.snapshot.session_file.as_ref(),
                        self.agent_panel.snapshot.session_id.as_deref(),
                    );
                } else {
                    let file_ref = self.agent_panel.snapshot.session_file.clone();
                    let sid_ref = self.agent_panel.snapshot.session_id.clone();
                    self.persist_agent_session_locator(file_ref.as_ref(), sid_ref.as_deref());
                }
                self.refresh_agent_sessions(window, cx);
                self.index_active_agent_transcript(true, cx);
                self.maybe_run_pending_edit_cleanup(window, cx);
            }
            AgentEvent::ModelChanged { model } => {
                if self.agent_panel.pref_model_in_flight {
                    let profile_id = self.active_agent_profile().id;
                    let prefs = self.load_agent_profile_preferences(&profile_id);
                    if model
                        .as_ref()
                        .is_some_and(|m| prefs.model_id.as_deref() == Some(m.id.as_str()))
                    {
                        self.agent_panel.pref_model_in_flight = false;
                    }
                }
                if let Some(op) = reconcile_model_rollback(
                    &mut self.agent_panel.pending_pref_rollbacks,
                    model.as_ref(),
                ) {
                    self.apply_pref_restore_op(op);
                }
                reconcile_usage_on_model_change(
                    &mut self.agent_panel.usage,
                    self.agent_panel.snapshot.model.as_ref(),
                    model.as_ref(),
                );
                self.agent_panel.snapshot.model = model;
            }
            AgentEvent::ThinkingLevelChanged { level } => {
                if let Some(op) = reconcile_thinking_rollback(
                    &mut self.agent_panel.pending_pref_rollbacks,
                    level.as_deref(),
                ) {
                    self.apply_pref_restore_op(op);
                }
                self.agent_panel.snapshot.thinking_level = level;
            }
            AgentEvent::ModelsUpdated(models) => {
                self.agent_panel.models = models;
                self.apply_saved_preferences_if_needed();
            }
            AgentEvent::ThinkingLevelsUpdated(levels) => {
                self.agent_panel.thinking_levels = levels;
                self.apply_saved_preferences_if_needed();
            }
            AgentEvent::ThinkingLevelChoicesUpdated(choices) => {
                self.agent_panel.thinking_level_choices = choices;
                self.apply_saved_preferences_if_needed();
            }
            AgentEvent::ForkMessagesUpdated(messages) => {
                self.agent_panel.fork_messages = messages;
                let can_fork = self.agent_panel.capabilities.supports_fork;
                self.agent_panel.transcript_view.update(cx, |view, cx| {
                    view.sync_fork_state(
                        &self.agent_panel.transcript,
                        &self.agent_panel.fork_messages,
                        can_fork,
                        cx,
                    );
                });
            }
            AgentEvent::Forked { restored_text } => {
                if self
                    .agent_panel
                    .pending_edit
                    .as_ref()
                    .is_some_and(|e| e.submitting.is_some())
                    && let Some(mut edit) = self.agent_panel.pending_edit.take()
                {
                    let submission = edit.submitting.take().unwrap_or_default();
                    self.agent_panel
                        .transcript_view
                        .update(cx, |view, cx| view.set_editing_from(None, cx));
                    let raw_text = self.agent_panel.composer_input.read(cx).value().to_string();
                    self.agent_panel.last_submitted_draft =
                        Some((raw_text, self.agent_panel.attachments.clone()));
                    self.agent_panel.attachments.clear();
                    self.agent_panel.composer_input.update(cx, |state, cx| {
                        state.set_value("", window, cx);
                    });
                    self.agent_panel.completion = None;
                    self.agent_panel.request_scroll_to_bottom(true, cx);
                    self.set_agent_last_error(None, cx);

                    if let Some(handle) = self.agent_panel.active_handle.clone() {
                        if let Err(error) = handle.driver.send(AgentCommand::Prompt {
                            text: submission.text,
                            delivery: DeliveryMode::Normal,
                            images: submission.images,
                        }) {
                            if let Some((draft_text, draft_atts)) =
                                self.agent_panel.last_submitted_draft.take()
                            {
                                self.agent_panel.attachments = draft_atts;
                                self.agent_panel.composer_input.update(cx, |state, cx| {
                                    state.set_value(draft_text, window, cx);
                                });
                            }
                            self.set_agent_last_error(Some(error.to_string()), cx);
                        } else {
                            self.agent_panel.prompt_in_flight = true;
                        }
                    }

                    let current_key = self.current_active_session_key();
                    if edit.original_session_file.is_some()
                        && edit.original_session_file != current_key
                    {
                        self.finish_edit_original_session_cleanup(
                            edit.original_session_file,
                            edit.original_session_name,
                            window,
                            cx,
                        );
                    } else if edit.original_session_file.is_some() {
                        self.agent_panel.pending_edit_cleanup = Some(PendingEditCleanup {
                            original_session_file: edit.original_session_file,
                            original_session_name: edit.original_session_name,
                        });
                    }
                } else {
                    self.restore_prompt_into_composer(&restored_text, window, cx);
                }
            }
            AgentEvent::UsageUpdated(usage) => {
                self.agent_panel.usage =
                    Some(merge_agent_usage(self.agent_panel.usage.as_ref(), usage));
            }
            AgentEvent::CompactionStarted { .. } => {
                self.agent_panel.snapshot.is_compacting = true;
                self.agent_panel.run_state = AgentRunState::Compacting;
            }
            AgentEvent::CompactionEnded {
                aborted,
                will_retry,
                error_message,
                ..
            } => {
                self.agent_panel.snapshot.is_compacting = false;
                self.agent_panel.abort_in_flight = false;
                if !will_retry && matches!(self.agent_panel.run_state, AgentRunState::Compacting) {
                    let is_streaming = self.agent_panel.snapshot.is_streaming;
                    self.agent_panel.run_state = if is_streaming {
                        AgentRunState::Streaming
                    } else {
                        AgentRunState::Idle
                    };
                    self.agent_panel.transcript_view.update(cx, |view, cx| {
                        view.set_streaming(is_streaming, cx);
                    });
                    self.sync_composer_placeholder(window, cx);
                }
                if !aborted && let Some(u) = &mut self.agent_panel.usage {
                    u.context_tokens = None;
                    u.context_percent = None;
                }
                if let Some(err) = error_message {
                    self.set_agent_last_error(Some(err), cx);
                } else if !aborted && !will_retry {
                    self.index_active_agent_transcript(true, cx);
                }
            }
            AgentEvent::AutoRetryStarted {
                attempt,
                max_attempts,
                delay_ms,
                error_message,
            } => {
                self.agent_panel.run_state = AgentRunState::Retrying {
                    attempt,
                    max_attempts,
                    delay_ms,
                    error_message,
                };
            }
            AgentEvent::AutoRetryEnded {
                success,
                final_error,
                ..
            } => {
                if !success && let Some(err) = final_error {
                    self.set_agent_last_error(Some(err), cx);
                }
            }
            AgentEvent::AgentSettled { aborted } => {
                self.agent_panel.pending_edit_cleanup = None;
                self.agent_panel.prompt_in_flight = false;
                self.agent_panel.abort_in_flight = false;
                self.agent_panel.snapshot.is_streaming = false;
                self.agent_panel.run_state = AgentRunState::Idle;
                let immediate = self.agent_panel.pending_immediate_prompt.take();
                if aborted {
                    self.agent_panel.clear_active_interaction();
                    self.agent_panel.pending_interaction_queue.clear();
                    if immediate.is_none() {
                        let queued = std::mem::take(&mut self.agent_panel.local_queued_prompts);
                        if !queued.is_empty() {
                            let current =
                                self.agent_panel.composer_input.read(cx).value().to_string();
                            if let Some(next_text) = restore_local_queued_prompts(
                                queued,
                                &mut self.agent_panel.attachments,
                                &mut self.agent_panel.next_image_attachment_id,
                                current.clone(),
                            ) && next_text != current
                            {
                                let current_len = current.len();
                                self.agent_panel.suppress_next_completion_update = true;
                                self.agent_panel.composer_input.update(cx, |state, cx| {
                                    state.edit_ranges(&[(0..current_len, next_text)], window, cx);
                                });
                            }
                        }
                    }
                }
                if self.agent_panel.focused_subagent_id.is_none() {
                    self.agent_panel.transcript_view.update(cx, |view, cx| {
                        view.on_turn_settled(&self.agent_panel.transcript, aborted, cx);
                    });
                    self.sync_composer_placeholder(window, cx);
                }
                self.refresh_agent_sessions(window, cx);
                self.index_active_agent_transcript(true, cx);
                if let Some(prompt) = immediate {
                    self.dispatch_local_queued_prompt(prompt, window, cx);
                } else if !aborted {
                    self.drain_next_local_queued_prompt(window, cx);
                }
            }
            AgentEvent::InteractionRequested(req) => {
                if self.agent_panel.pending_interaction.is_none() {
                    self.activate_pending_interaction(req, window, cx);
                } else {
                    self.agent_panel.pending_interaction_queue.push_back(req);
                }
            }
            AgentEvent::Notification { message, level } => match level {
                NotifyLevel::Info => toast::info(window, cx, message),
                NotifyLevel::Warning => toast::warning(window, cx, message),
                NotifyLevel::Error => toast::error(window, cx, message),
            },
            AgentEvent::StatusUpdated(status) => {
                if let Some(text) = status.text.filter(|t| !t.trim().is_empty()) {
                    self.agent_panel.extension_statuses.insert(status.key, text);
                } else {
                    self.agent_panel.extension_statuses.remove(&status.key);
                }
            }
            AgentEvent::WidgetUpdated { key, widget } => {
                if let Some(widget) = widget {
                    self.agent_panel.extension_widgets.insert(key, widget);
                } else {
                    self.agent_panel.extension_widgets.remove(&key);
                }
            }
            AgentEvent::TitleChanged(title) => {
                self.agent_panel.title_override = (!title.trim().is_empty()).then_some(title);
            }
            AgentEvent::EditorTextRequested(text) => {
                self.agent_panel.composer_input.update(cx, |state, cx| {
                    state.set_value(text, window, cx);
                });
                if !self.agent_panel_has_modal_overlay(cx)
                    && !gpui_base::GlobalState::is_in_deferred_context(cx)
                {
                    self.focus_agent_composer(window, cx);
                }
            }
            AgentEvent::SessionsListed {
                sessions,
                next_cursor,
                append,
            } => {
                let newly_listed = sessions.clone();
                if append {
                    for session in sessions {
                        let dup = self.agent_panel.sessions.iter().any(|existing| {
                            existing.id == session.id || existing.path == session.path
                        });
                        if !dup {
                            self.agent_panel.sessions.push(session);
                        }
                    }
                } else {
                    self.agent_panel.sessions = sessions;
                    self.agent_panel.sessions_auto_load_pages = 0;
                }
                self.agent_panel.sessions_next_cursor = next_cursor;
                self.agent_panel.sessions_loading = false;
                self.agent_panel.sessions_loading_more = false;
                self.agent_panel.sessions_error = None;
                self.agent_panel.sessions_last_fetched = Some(Instant::now());
                self.sync_session_picker_selection(cx);
                self.sync_session_manager_selection(cx);
                if !append {
                    self.reconcile_open_session_list_scrolls(cx);
                }
                if !newly_listed.is_empty() {
                    let endpoint_key = self.active_endpoint_key();
                    let profile_id = self.active_agent_profile().id;
                    let index = self.store.agent_session_index();
                    cx.spawn(async move |workspace, cx| {
                        let result = cx
                            .background_spawn(async move {
                                index.upsert_catalog_metadata(
                                    &endpoint_key,
                                    &profile_id,
                                    &newly_listed,
                                )?;
                                let recent =
                                    index.load_recent_sessions(&endpoint_key, &profile_id, 500)?;
                                let stats = index.index_stats(&endpoint_key, &profile_id)?;
                                Ok::<_, anyhow::Error>((recent, stats, profile_id))
                            })
                            .await;
                        _ = workspace.update(cx, |this, cx| {
                            if let Ok((recent, stats, profile_id)) = result
                                && this.active_agent_profile().id == profile_id
                            {
                                this.apply_indexed_catalog(recent, stats, cx);
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                }
                self.maybe_auto_load_more_agent_sessions(cx);
            }
            AgentEvent::CapabilitiesUpdated(caps) => {
                self.agent_panel.capabilities = caps;
                let can_fork = self.agent_panel.capabilities.supports_fork;
                self.agent_panel.transcript_view.update(cx, |view, cx| {
                    view.sync_fork_state(
                        &self.agent_panel.transcript,
                        &self.agent_panel.fork_messages,
                        can_fork,
                        cx,
                    );
                });
                self.sync_composer_placeholder(window, cx);
            }
            AgentEvent::AvailableCommandsUpdated(cmds) => {
                self.agent_panel.available_commands = cmds;
            }
            AgentEvent::ModesUpdated {
                modes,
                current_mode_id,
            } => {
                if let Some(op) = reconcile_mode_rollback(
                    &mut self.agent_panel.pending_pref_rollbacks,
                    current_mode_id.as_deref(),
                ) {
                    self.apply_pref_restore_op(op);
                }
                self.agent_panel.modes = modes;
                self.agent_panel.current_mode_id = current_mode_id;
                self.apply_saved_preferences_if_needed();
            }
            AgentEvent::ModeChanged { mode_id } => {
                if let Some(op) = reconcile_mode_rollback(
                    &mut self.agent_panel.pending_pref_rollbacks,
                    Some(mode_id.as_str()),
                ) {
                    self.apply_pref_restore_op(op);
                }
                self.agent_panel.current_mode_id = Some(mode_id);
            }
            AgentEvent::ConfigOptionsUpdated(opts) => {
                let ops =
                    reconcile_config_rollbacks(&mut self.agent_panel.pending_pref_rollbacks, &opts);
                for op in ops {
                    self.apply_pref_restore_op(op);
                }
                self.agent_panel.config_options = opts;
                self.apply_saved_preferences_if_needed();
            }
            AgentEvent::PlanUpdated(entries) => {
                self.agent_panel.plan_entries = entries;
            }
            AgentEvent::SessionForked {
                session_id,
                session_name,
            } => {
                self.agent_panel.pending_fork_read_only_backup = None;
                self.agent_panel.session_is_fresh_empty_acp = false;
                self.agent_panel.snapshot.session_id = Some(session_id.clone());
                if let Some(name) = session_name {
                    self.agent_panel.snapshot.session_name = Some(name);
                }
                self.persist_agent_session_locator(None, Some(&session_id));
                self.refresh_agent_sessions(window, cx);
                self.sync_composer_placeholder(window, cx);
            }
            AgentEvent::SwitchSessionAborted { error } => {
                self.agent_panel.session_loading = false;
                if let Some(err) = error {
                    self.set_agent_last_error(Some(err), cx);
                }
                if let Some(backup) = self.agent_panel.idle_switch_backup.take() {
                    self.agent_panel.run_state = backup.run_state;
                    if self.agent_panel.transcript.is_empty() {
                        self.agent_panel.capabilities = backup.capabilities;
                        self.agent_panel.snapshot = backup.snapshot;
                        self.agent_panel.transcript = backup.transcript;
                        self.agent_panel.fork_messages = backup.fork_messages;
                        self.agent_panel.models = backup.models;
                        self.agent_panel.thinking_levels = backup.thinking_levels;
                        self.agent_panel.thinking_level_choices = backup.thinking_level_choices;
                        self.agent_panel.available_commands = backup.available_commands;
                        self.agent_panel.modes = backup.modes;
                        self.agent_panel.current_mode_id = backup.current_mode_id;
                        self.agent_panel.config_options = backup.config_options;
                        self.agent_panel.plan_entries = backup.plan_entries;
                        self.agent_panel.plan_collapsed = backup.plan_collapsed;
                        self.agent_panel.usage = backup.usage;
                        self.agent_panel.extension_statuses = backup.extension_statuses;
                        self.agent_panel.extension_widgets = backup.extension_widgets;
                        self.agent_panel.title_override = backup.title_override;
                        self.agent_panel.tool_repo_paths = backup.tool_repo_paths;
                        self.agent_panel.applied_prefs_mask = backup.applied_prefs_mask;
                        self.agent_panel.pref_model_in_flight = backup.pref_model_in_flight;
                        self.agent_panel.pending_pref_rollbacks = backup.pending_pref_rollbacks;
                        self.agent_panel.active_session_key = backup.active_session_key;
                        self.agent_panel.subagents = backup.subagents;
                        self.agent_panel.subagent_order = backup.subagent_order;
                        self.agent_panel.focused_subagent_id = backup.focused_subagent_id;
                        self.agent_panel.subagents_strip_collapsed =
                            backup.subagents_strip_collapsed;
                        self.agent_panel.session_is_fresh_empty_acp =
                            backup.session_is_fresh_empty_acp;
                        if self.session.agent_session_path != backup.agent_session_path {
                            self.session.agent_session_path = backup.agent_session_path;
                            self.window_session.session_revision += 1;
                        }
                        if self.agent_panel.last_error.is_none() {
                            self.agent_panel.last_error = backup.last_error;
                        }
                        let is_streaming =
                            matches!(self.agent_panel.run_state, AgentRunState::Streaming)
                                || self.agent_panel.snapshot.is_streaming;
                        let can_fork = self.agent_panel.capabilities.supports_fork;
                        let err = self.agent_panel.last_error.as_deref();
                        self.agent_panel.transcript_view.update(cx, |view, cx| {
                            view.set_streaming(is_streaming, cx);
                            view.reset_all(&self.agent_panel.transcript, err, cx);
                            view.sync_fork_state(
                                &self.agent_panel.transcript,
                                &self.agent_panel.fork_messages,
                                can_fork,
                                cx,
                            );
                        });
                    }
                    self.sync_composer_placeholder(window, cx);
                }
            }
            AgentEvent::SessionOccupied {
                session_id,
                message,
                can_read,
            } => {
                self.agent_panel.session_loading = false;
                self.agent_panel.idle_switch_backup = None;
                self.agent_panel.pending_fork_read_only_backup = None;
                self.agent_panel.session_is_fresh_empty_acp = false;
                self.agent_panel.run_state = AgentRunState::Idle;
                self.agent_panel.snapshot.session_id = Some(session_id.clone());
                self.agent_panel.snapshot.is_streaming = false;
                self.agent_panel.snapshot.is_compacting = false;
                self.agent_panel.transcript.clear();
                self.agent_panel.fork_messages.clear();
                self.agent_panel.last_error = None;
                self.agent_panel.transcript_view.update(cx, |view, cx| {
                    view.set_streaming(false, cx);
                    view.reset_all(&[], None, cx);
                    view.sync_fork_state(&[], &[], false, cx);
                });
                let is_local_codex = self.repository.as_ref().is_none_or(|r| r.ssh.is_none()) && {
                    let p = self.active_agent_profile();
                    p.id == "codex" || p.command.contains("codex")
                };
                let can_fork = self.agent_panel.capabilities.supports_session_fork;
                self.agent_panel.read_only_session = Some(ReadOnlyAgentSession {
                    session_id: session_id.clone(),
                    reason: message.clone(),
                    can_rpc_read: can_read,
                    can_fork,
                    refreshing: can_read || is_local_codex,
                });
                self.persist_agent_session_locator(None, Some(&session_id));
                if can_read {
                    if let Some(handle) = &self.agent_panel.active_handle {
                        if let Err(err) = handle.driver.send(AgentCommand::ReadSession {
                            session_id: session_id.clone(),
                        }) {
                            if let Some(ro) = &mut self.agent_panel.read_only_session {
                                ro.refreshing = false;
                            }
                            self.set_agent_last_error(Some(err.to_string()), cx);
                        }
                    } else if let Some(ro) = &mut self.agent_panel.read_only_session {
                        ro.refreshing = false;
                    }
                } else if is_local_codex {
                    self.load_codex_rollout_read_only(session_id, window, cx);
                } else {
                    if let Some(ro) = &mut self.agent_panel.read_only_session {
                        ro.refreshing = false;
                    }
                    self.set_agent_last_error(Some(message.clone()), cx);
                    toast::warning(window, cx, message);
                }
                self.sync_composer_placeholder(window, cx);
            }
            AgentEvent::SessionReadOnlyLoaded {
                session_id,
                title,
                messages,
                usage,
            } => {
                if let Some(ro) = &mut self.agent_panel.read_only_session
                    && ro.session_id == session_id
                {
                    ro.refreshing = false;
                    if let Some(t) = title.filter(|s| !s.trim().is_empty()) {
                        self.agent_panel.snapshot.session_name = Some(t);
                    }
                    self.agent_panel.transcript = messages;
                    let profile = self.active_agent_profile();
                    let endpoint_key = self.active_endpoint_key();
                    hydrate_transcript_timings_with_index(
                        &self.store.agent_session_index(),
                        &endpoint_key,
                        &profile.id,
                        Some(session_id.as_str()),
                        &mut self.agent_panel.transcript,
                    );
                    if usage.is_some() {
                        self.agent_panel.usage = usage;
                    }
                    self.agent_panel.transcript_view.update(cx, |view, cx| {
                        view.set_streaming(false, cx);
                        view.reset_all(
                            &self.agent_panel.transcript,
                            self.agent_panel.last_error.as_deref(),
                            cx,
                        );
                        view.sync_fork_state(&self.agent_panel.transcript, &[], false, cx);
                    });
                    self.index_active_agent_transcript(false, cx);
                }
            }
            AgentEvent::SessionDeleted { session_id, error } => {
                self.handle_agent_session_deleted_event(&session_id, error, window, cx);
            }
            AgentEvent::ForkFailed { error } => {
                if let Some(edit) = &mut self.agent_panel.pending_edit {
                    edit.submitting = None;
                }
                if let Some(ro) = self.agent_panel.pending_fork_read_only_backup.take() {
                    self.agent_panel.read_only_session = Some(ro);
                    self.sync_composer_placeholder(window, cx);
                }
                if !error.trim().is_empty() {
                    self.set_agent_last_error(Some(error), cx);
                }
            }
            AgentEvent::SubagentUpdated(info) => {
                let sid = info.session_id.clone();
                let parent_sid = info.parent_session_id.clone();
                let had_subagents = !self.agent_panel.subagents.is_empty();
                let had_active = self.agent_panel.subagents.values().any(|s| s.is_active());
                let synced_parent = apply_subagent_updated_into(
                    &mut self.agent_panel.subagents,
                    &mut self.agent_panel.subagent_order,
                    &mut self.agent_panel.transcript,
                    self.agent_panel.snapshot.session_id.as_deref(),
                    info,
                );
                let has_subagents = !self.agent_panel.subagents.is_empty();
                let has_active = self.agent_panel.subagents.values().any(|s| s.is_active());
                update_subagents_strip_auto_collapse(
                    &mut self.agent_panel.subagents_strip_collapsed,
                    had_subagents,
                    has_subagents,
                    had_active,
                    has_active,
                );
                if let Some((synced_parent_sid, indices)) = synced_parent {
                    if let Some(pid) = synced_parent_sid {
                        if self.agent_panel.focused_subagent_id.as_deref() == Some(pid.as_str())
                            && let Some(parent_sub) = self.agent_panel.subagents.get(&pid)
                        {
                            let parent_transcript = parent_sub.transcript.clone();
                            self.agent_panel.transcript_view.update(cx, |view, cx| {
                                for idx in indices {
                                    view.sync_item_at(&parent_transcript, idx, cx);
                                }
                            });
                        }
                    } else if self.agent_panel.focused_subagent_id.is_none() {
                        self.agent_panel.transcript_view.update(cx, |view, cx| {
                            for idx in indices {
                                view.sync_item_at(&self.agent_panel.transcript, idx, cx);
                            }
                        });
                    }
                }
                if self.agent_panel.focused_subagent_id.as_deref() == Some(sid.as_str())
                    && let Some(sub) = self.agent_panel.subagents.get(&sid)
                {
                    let is_active = sub.is_active();
                    self.agent_panel.transcript_view.update(cx, |view, cx| {
                        view.set_streaming(is_active, cx);
                    });
                    self.sync_composer_placeholder(window, cx);
                }
                let _ = parent_sid;
            }
            AgentEvent::SubagentHistoryLoaded {
                info,
                messages,
                plan,
                usage,
            } => {
                let sid = info.session_id.clone();
                let had_subagents = !self.agent_panel.subagents.is_empty();
                let had_active = self.agent_panel.subagents.values().any(|s| s.is_active());
                let synced_parent = apply_subagent_history_into(
                    &mut self.agent_panel.subagents,
                    &mut self.agent_panel.subagent_order,
                    &mut self.agent_panel.transcript,
                    self.agent_panel.snapshot.session_id.as_deref(),
                    info,
                    messages,
                    plan,
                    usage,
                );
                let has_subagents = !self.agent_panel.subagents.is_empty();
                let has_active = self.agent_panel.subagents.values().any(|s| s.is_active());
                update_subagents_strip_auto_collapse(
                    &mut self.agent_panel.subagents_strip_collapsed,
                    had_subagents,
                    has_subagents,
                    had_active,
                    has_active,
                );
                if let Some((synced_parent_sid, indices)) = synced_parent {
                    if let Some(pid) = synced_parent_sid {
                        if self.agent_panel.focused_subagent_id.as_deref() == Some(pid.as_str())
                            && let Some(parent_sub) = self.agent_panel.subagents.get(&pid)
                        {
                            let parent_transcript = parent_sub.transcript.clone();
                            self.agent_panel.transcript_view.update(cx, |view, cx| {
                                for idx in indices {
                                    view.sync_item_at(&parent_transcript, idx, cx);
                                }
                            });
                        }
                    } else if self.agent_panel.focused_subagent_id.is_none() {
                        self.agent_panel.transcript_view.update(cx, |view, cx| {
                            for idx in indices {
                                view.sync_item_at(&self.agent_panel.transcript, idx, cx);
                            }
                        });
                    }
                }
                if self.agent_panel.focused_subagent_id.as_deref() == Some(sid.as_str())
                    && let Some(sub) = self.agent_panel.subagents.get(&sid)
                {
                    let is_active = sub.is_active();
                    let transcript = sub.transcript.clone();
                    let err = sub.last_error.clone();
                    self.agent_panel.transcript_view.update(cx, |view, cx| {
                        view.set_streaming(is_active, cx);
                        view.reset_all(&transcript, err.as_deref(), cx);
                    });
                    self.sync_composer_placeholder(window, cx);
                }
            }
            AgentEvent::SubagentEvent { session_id, event } => {
                let is_focused =
                    self.agent_panel.focused_subagent_id.as_deref() == Some(session_id.as_str());
                let mut composer_draft_restore: Option<(String, Vec<ContextAttachment>)> = None;
                let mut draft_restore_message: Option<String> = None;
                let had_subagents = !self.agent_panel.subagents.is_empty();
                let had_active = self.agent_panel.subagents.values().any(|s| s.is_active());
                let effect = apply_subagent_event_into(
                    &mut self.agent_panel.subagents,
                    &mut self.agent_panel.subagent_order,
                    &mut self.agent_panel.transcript,
                    self.agent_panel.snapshot.session_id.as_deref(),
                    &session_id,
                    *event,
                    is_focused,
                );
                let has_subagents = !self.agent_panel.subagents.is_empty();
                let has_active = self.agent_panel.subagents.values().any(|s| s.is_active());
                update_subagents_strip_auto_collapse(
                    &mut self.agent_panel.subagents_strip_collapsed,
                    had_subagents,
                    has_subagents,
                    had_active,
                    has_active,
                );
                if is_focused && let Some((msg, err)) = effect.prompt_rejected {
                    self.set_agent_last_error(Some(err), cx);
                    if self
                        .agent_panel
                        .composer_input
                        .read(cx)
                        .value()
                        .trim()
                        .is_empty()
                        && self.agent_panel.attachments.is_empty()
                    {
                        composer_draft_restore = self.agent_panel.last_submitted_draft.take();
                        draft_restore_message = (!msg.is_empty()).then_some(msg);
                    } else {
                        self.agent_panel.last_submitted_draft = None;
                    }
                }
                if let Some((draft_text, draft_atts)) = composer_draft_restore {
                    self.agent_panel.attachments = draft_atts;
                    self.agent_panel.composer_input.update(cx, |state, cx| {
                        state.set_value(draft_text, window, cx);
                    });
                    self.agent_panel.completion = None;
                } else if let Some(msg) = draft_restore_message {
                    self.restore_prompt_into_composer(&msg, window, cx);
                }

                if is_focused {
                    let sync_plan = self
                        .agent_panel
                        .subagents
                        .get(&session_id)
                        .map(|sub| (sub.transcript.clone(), sub.last_error.clone()));
                    if let Some(streaming) = effect.streaming_changed {
                        self.agent_panel.transcript_view.update(cx, |view, cx| {
                            view.set_streaming(streaming, cx);
                        });
                    }
                    if let Some((transcript, err)) = sync_plan {
                        if effect.reset_focused {
                            self.agent_panel.transcript_view.update(cx, |view, cx| {
                                view.reset_all(&transcript, err.as_deref(), cx);
                            });
                        } else if let Some((item_idx, call_id)) = effect.sync_focused_tool {
                            self.agent_panel.transcript_view.update(cx, |view, cx| {
                                view.sync_tool_call(&transcript, item_idx, &call_id, cx);
                            });
                        } else if let Some(item_idx) = effect.sync_focused_item {
                            self.agent_panel.transcript_view.update(cx, |view, cx| {
                                view.sync_item_at(&transcript, item_idx, cx);
                            });
                        }
                        if let Some(aborted) = effect.settled_focused {
                            self.agent_panel.transcript_view.update(cx, |view, cx| {
                                view.on_turn_settled(&transcript, aborted, cx);
                            });
                        }
                    }
                    if effect.streaming_changed.is_some() || effect.settled_focused.is_some() {
                        self.sync_composer_placeholder(window, cx);
                    }
                }
                if let Some((synced_parent_sid, indices)) = effect.sync_parent_items {
                    if let Some(pid) = synced_parent_sid {
                        if self.agent_panel.focused_subagent_id.as_deref() == Some(pid.as_str())
                            && let Some(parent_sub) = self.agent_panel.subagents.get(&pid)
                        {
                            let parent_transcript = parent_sub.transcript.clone();
                            self.agent_panel.transcript_view.update(cx, |view, cx| {
                                for idx in indices {
                                    view.sync_item_at(&parent_transcript, idx, cx);
                                }
                            });
                        }
                    } else if self.agent_panel.focused_subagent_id.is_none() {
                        self.agent_panel.transcript_view.update(cx, |view, cx| {
                            for idx in indices {
                                view.sync_item_at(&self.agent_panel.transcript, idx, cx);
                            }
                        });
                    }
                }
                if !effect.sync_paths.is_empty() {
                    self.sync_document_paths(effect.sync_paths, window, cx);
                }
                if effect.needs_rescan {
                    self.rescan_workspace(window, cx);
                }
                notify_workspace = effect.notify_workspace;
            }
            AgentEvent::Error(message) => {
                self.agent_panel.session_loading = false;
                self.agent_panel.pref_model_in_flight = false;
                self.agent_panel.pending_pref_rollbacks.mark_error();
                if let Some(ro) = &mut self.agent_panel.read_only_session {
                    ro.refreshing = false;
                }
                self.set_agent_last_error(Some(message), cx);
                self.agent_panel.request_scroll_to_bottom(false, cx);
            }
            AgentEvent::Exited { stderr_tail } => {
                self.agent_panel.session_loading = false;
                self.agent_panel.prompt_in_flight = false;
                self.agent_panel.abort_in_flight = false;
                self.agent_panel.snapshot.is_streaming = false;
                self.agent_panel.snapshot.is_compacting = false;
                self.agent_panel.clear_active_interaction();
                self.agent_panel.pending_interaction_queue.clear();
                if matches!(
                    self.agent_panel.run_state,
                    AgentRunState::Idle
                        | AgentRunState::Starting
                        | AgentRunState::Streaming
                        | AgentRunState::Compacting
                        | AgentRunState::Retrying { .. }
                ) {
                    self.agent_panel.run_state = AgentRunState::Closed;
                }
                self.agent_panel.transcript_view.update(cx, |view, cx| {
                    view.set_streaming(false, cx);
                });
                if !stderr_tail.trim().is_empty() && self.agent_panel.last_error.is_none() {
                    self.set_agent_last_error(Some(stderr_tail), cx);
                }
                self.sync_composer_placeholder(window, cx);
            }
        }
        if notify_workspace {
            cx.notify();
        }
    }

    fn apply_background_agent_event(
        &mut self,
        handle_id: u64,
        event: AgentEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut notify_workspace = false;
        let mut check_prefs = false;
        let mut locator_update: Option<(String, PathBuf)> = None;
        let mut stale_locator_clear: Option<(String, PathBuf)> = None;
        let mut sync_paths: Vec<PathBuf> = Vec::new();
        let mut needs_rescan = false;
        let mut deleted_session_id: Option<(String, Option<String>)> = None;
        let mut index_bg_bump: Option<bool> = None;
        let mut pref_restores: Vec<PrefRestoreOp> = Vec::new();
        let mut next_img_id = self.agent_panel.next_image_attachment_id;
        let mut bg_edit_cleanup: Option<(Option<PathBuf>, Option<String>)> = None;
        let session_index = self.store.agent_session_index();

        let Some(bg) = self.agent_panel.background_sessions.get_mut(&handle_id) else {
            return;
        };

        match event {
            AgentEvent::Ready {
                state,
                models,
                thinking_levels,
                messages,
            } => {
                bg.idle_switch_backup = None;
                bg.session_loading = false;
                bg.prompt_in_flight = false;
                bg.abort_in_flight = false;
                bg.run_state = if state.is_compacting {
                    AgentRunState::Compacting
                } else if state.is_streaming {
                    AgentRunState::Streaming
                } else {
                    AgentRunState::Idle
                };
                let locator = resolve_session_locator(
                    bg.handle.profile.protocol,
                    state.session_file.as_ref(),
                    state.session_id.as_deref(),
                );
                let loaded_requested = bg.session_key.is_some() && bg.session_key == locator;
                if bg.handle.profile.protocol == AgentProtocol::Acp
                    && messages.is_empty()
                    && !loaded_requested
                {
                    bg.session_is_fresh_empty_acp = true;
                    if let Some(stale_key) = bg
                        .session_key
                        .take()
                        .filter(|key| Some(key) != locator.as_ref())
                    {
                        stale_locator_clear = Some((bg.handle.profile.id.clone(), stale_key));
                    }
                    bg.session_key = locator;
                } else {
                    bg.session_is_fresh_empty_acp = false;
                    if let Some(path) = locator {
                        bg.session_key = Some(path.clone());
                        locator_update = Some((bg.handle.profile.id.clone(), path));
                    }
                }
                bg.snapshot = state;
                bg.models = models;
                bg.thinking_levels = thinking_levels;
                bg.transcript = messages;
                let bg_endpoint_key = endpoint_key_for_endpoint(&bg.handle.endpoint);
                let hydration_sid = resolve_session_id_for_index(
                    bg.handle.profile.protocol,
                    bg.snapshot.session_file.as_ref(),
                    bg.snapshot.session_id.as_deref(),
                    bg.session_key.as_deref(),
                );
                hydrate_transcript_timings_with_index(
                    &session_index,
                    &bg_endpoint_key,
                    &bg.handle.profile.id,
                    hydration_sid.as_deref(),
                    &mut bg.transcript,
                );
                bg.subagents.clear();
                bg.subagent_order.clear();
                bg.focused_subagent_id = None;
                bg.subagents_strip_collapsed = false;
                bg.main_draft_text.clear();
                bg.main_draft_attachments.clear();
                bg.last_error = None;
                bg.usage = None;
                if !bg.is_streaming_or_active()
                    && let Some(prompt) = bg.pending_immediate_prompt.take().or_else(|| {
                        (!bg.local_queued_prompts.is_empty())
                            .then(|| bg.local_queued_prompts.remove(0))
                    })
                {
                    if let Err(error) = bg.handle.driver.send(AgentCommand::Prompt {
                        text: prompt.text.clone(),
                        delivery: DeliveryMode::Normal,
                        images: prompt.images.clone(),
                    }) {
                        bg.local_queued_prompts.insert(0, prompt);
                        bg.last_error = Some(error.to_string());
                    } else {
                        bg.prompt_in_flight = true;
                        if bg.session_is_fresh_empty_acp {
                            bg.session_is_fresh_empty_acp = false;
                            if let Some(path) = resolve_session_locator(
                                bg.handle.profile.protocol,
                                bg.snapshot.session_file.as_ref(),
                                bg.snapshot.session_id.as_deref(),
                            ) {
                                bg.session_key = Some(path.clone());
                                locator_update = Some((bg.handle.profile.id.clone(), path));
                            }
                        }
                    }
                }
                if let Some(cleanup) = bg.pending_edit_cleanup.as_ref() {
                    let current_key = bg.session_key.clone().or_else(|| {
                        resolve_session_locator(
                            bg.handle.profile.protocol,
                            bg.snapshot.session_file.as_ref(),
                            bg.snapshot.session_id.as_deref(),
                        )
                    });
                    if cleanup.original_session_file.is_some()
                        && current_key != cleanup.original_session_file
                        && let Some(cleanup) = bg.pending_edit_cleanup.take()
                    {
                        bg_edit_cleanup =
                            Some((cleanup.original_session_file, cleanup.original_session_name));
                    }
                }
                check_prefs = true;
                notify_workspace = true;
                index_bg_bump = Some(false);
            }
            AgentEvent::RunStateChanged(run_state) => {
                let is_streaming = matches!(run_state, AgentRunState::Streaming);
                bg.prompt_in_flight = false;
                if is_streaming {
                    bg.last_submitted_draft = None;
                }
                if matches!(
                    run_state,
                    AgentRunState::Streaming
                        | AgentRunState::Idle
                        | AgentRunState::Closed
                        | AgentRunState::Failed(_)
                ) {
                    bg.session_loading = false;
                }
                if matches!(
                    run_state,
                    AgentRunState::Idle | AgentRunState::Closed | AgentRunState::Failed(_)
                ) {
                    bg.abort_in_flight = false;
                }
                bg.snapshot.is_streaming = is_streaming;
                bg.snapshot.is_compacting = matches!(run_state, AgentRunState::Compacting);
                bg.run_state = run_state;
                bg.last_active_at = Instant::now();
                notify_workspace = true;
            }
            AgentEvent::TranscriptReplaced(mut items) => {
                bg.idle_switch_backup = None;
                let old_timings = extract_turn_timings(&bg.transcript);
                if !old_timings.is_empty() {
                    apply_turn_timings(&mut items, &old_timings);
                }
                let bg_endpoint_key = endpoint_key_for_endpoint(&bg.handle.endpoint);
                let hydration_sid = resolve_session_id_for_index(
                    bg.handle.profile.protocol,
                    bg.snapshot.session_file.as_ref(),
                    bg.snapshot.session_id.as_deref(),
                    bg.session_key.as_deref(),
                );
                hydrate_transcript_timings_with_index(
                    &session_index,
                    &bg_endpoint_key,
                    &bg.handle.profile.id,
                    hydration_sid.as_deref(),
                    &mut items,
                );
                bg.transcript = items;
                notify_workspace = true;
                index_bg_bump = Some(false);
            }
            AgentEvent::MessageStarted { item } => {
                let is_assistant = matches!(item, TranscriptItem::Assistant { .. });
                let is_timed_user = matches!(
                    item,
                    TranscriptItem::User {
                        timestamp_ms: Some(_),
                        ..
                    }
                );
                let was_unread = bg.has_unread_output;
                if bg.session_is_fresh_empty_acp {
                    bg.session_is_fresh_empty_acp = false;
                    if let Some(path) = resolve_session_locator(
                        bg.handle.profile.protocol,
                        bg.snapshot.session_file.as_ref(),
                        bg.snapshot.session_id.as_deref(),
                    ) {
                        bg.session_key = Some(path.clone());
                        locator_update = Some((bg.handle.profile.id.clone(), path));
                    }
                }
                if is_assistant {
                    bg.last_submitted_draft = None;
                    bg.has_unread_output = true;
                    bg.last_active_at = Instant::now();
                }
                upsert_transcript_item(&mut bg.transcript, item);
                if is_timed_user {
                    index_bg_bump = Some(true);
                }
                notify_workspace = is_assistant && !was_unread;
            }
            AgentEvent::MessageUpdated { id, blocks, usage } => {
                let was_unread = bg.has_unread_output;
                bg.has_unread_output = true;
                bg.last_active_at = Instant::now();
                apply_message_updated_to_transcript(
                    &mut bg.transcript,
                    &bg.snapshot,
                    id,
                    blocks,
                    usage,
                );
                notify_workspace = !was_unread;
            }
            AgentEvent::MessageEnded { item } => {
                let is_assistant = matches!(item, TranscriptItem::Assistant { .. });
                if bg.session_is_fresh_empty_acp {
                    bg.session_is_fresh_empty_acp = false;
                    if let Some(path) = resolve_session_locator(
                        bg.handle.profile.protocol,
                        bg.snapshot.session_file.as_ref(),
                        bg.snapshot.session_id.as_deref(),
                    ) {
                        bg.session_key = Some(path.clone());
                        locator_update = Some((bg.handle.profile.id.clone(), path));
                    }
                }
                if is_assistant {
                    bg.has_unread_output = true;
                    bg.last_active_at = Instant::now();
                }
                upsert_transcript_item(&mut bg.transcript, item);
                notify_workspace = is_assistant;
            }
            AgentEvent::ToolExecutionStarted {
                tool_call_id,
                tool_name: _,
                args,
                repo_paths,
            } => {
                bg.tool_repo_paths
                    .insert(tool_call_id.clone(), repo_paths.clone());
                update_tool_call_in_transcript(&mut bg.transcript, &tool_call_id, |call| {
                    if let AssistantBlock::ToolCall {
                        arguments,
                        status,
                        repo_paths: existing_paths,
                        ..
                    } = call
                    {
                        *arguments = args.clone();
                        *status = ToolCallStatus::Running;
                        if !repo_paths.is_empty() {
                            *existing_paths = repo_paths.clone();
                        }
                    }
                });
            }
            AgentEvent::ToolExecutionUpdated {
                tool_call_id,
                tool_name: _,
                partial_output,
            } => {
                update_tool_call_in_transcript(&mut bg.transcript, &tool_call_id, |call| {
                    if let AssistantBlock::ToolCall {
                        status,
                        partial_output: existing_partial,
                        ..
                    } = call
                    {
                        *status = ToolCallStatus::Running;
                        *existing_partial = partial_output.clone();
                    }
                });
            }
            AgentEvent::ToolExecutionEnded {
                tool_call_id,
                tool_name,
                output,
                is_error,
                duration_ms,
            } => {
                update_tool_call_in_transcript(&mut bg.transcript, &tool_call_id, |call| {
                    if let AssistantBlock::ToolCall {
                        status,
                        output: existing_output,
                        is_error: existing_err,
                        duration_ms: existing_dur,
                        ..
                    } = call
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
                if !is_error && is_file_modifying_tool(&tool_name) {
                    let mut paths = bg
                        .tool_repo_paths
                        .get(&tool_call_id)
                        .cloned()
                        .unwrap_or_default();
                    if paths.is_empty() {
                        paths = tool_call_repo_paths_in_transcript(&bg.transcript, &tool_call_id);
                    }
                    sync_paths = paths
                        .into_iter()
                        .map(|p| PathBuf::from(p.trim_start_matches("./")))
                        .collect();
                    needs_rescan = should_rescan_after_tool(&tool_name);
                }
            }
            AgentEvent::QueueUpdated {
                steering,
                follow_up,
            } => {
                bg.steering_queue = steering;
                bg.follow_up_queue = follow_up;
                notify_workspace = true;
            }
            AgentEvent::PromptHandled { .. } => {}
            AgentEvent::PromptRejected { message, error } => {
                bg.prompt_in_flight = false;
                bg.last_error = Some(error);
                if bg.draft_text.trim().is_empty() && bg.draft_attachments.is_empty() {
                    if let Some((draft_text, draft_atts)) = bg.last_submitted_draft.take() {
                        bg.draft_text = draft_text;
                        bg.draft_attachments = draft_atts;
                    } else if !message.is_empty() {
                        let (atts, body) = parse_prompt_with_attachments(&message);
                        bg.draft_attachments = atts;
                        bg.draft_text = body;
                    }
                } else {
                    bg.last_submitted_draft = None;
                }
                notify_workspace = true;
            }
            AgentEvent::QueueClearedRestored {
                steering,
                follow_up,
            } => {
                bg.steering_queue.clear();
                bg.follow_up_queue.clear();
                let mut combined = Vec::new();
                combined.extend(steering);
                combined.extend(follow_up);
                if !combined.is_empty() {
                    let restored = combined.join("\n");
                    if bg.draft_text.trim().is_empty() {
                        bg.draft_text = restored;
                    } else {
                        bg.draft_text = format!("{restored}\n{}", bg.draft_text);
                    }
                }
                notify_workspace = true;
            }
            AgentEvent::SessionInfoChanged {
                name,
                session_id,
                session_file,
            } => {
                let has_name = name.is_some();
                if name.is_some() {
                    bg.snapshot.session_name = name;
                }
                if session_id.is_some() {
                    bg.snapshot.session_id = session_id;
                }
                if let Some(file) = session_file {
                    bg.snapshot.session_file = Some(file);
                }
                if has_name {
                    bg.session_is_fresh_empty_acp = false;
                }
                let locator = resolve_session_locator(
                    bg.handle.profile.protocol,
                    bg.snapshot.session_file.as_ref(),
                    bg.snapshot.session_id.as_deref(),
                );
                if bg.session_is_fresh_empty_acp {
                    bg.session_key = locator;
                } else if let Some(path) = locator {
                    bg.session_key = Some(path.clone());
                    locator_update = Some((bg.handle.profile.id.clone(), path));
                }
                if let Some(cleanup) = bg.pending_edit_cleanup.as_ref() {
                    let current_key = bg.session_key.clone().or_else(|| {
                        resolve_session_locator(
                            bg.handle.profile.protocol,
                            bg.snapshot.session_file.as_ref(),
                            bg.snapshot.session_id.as_deref(),
                        )
                    });
                    if cleanup.original_session_file.is_some()
                        && current_key != cleanup.original_session_file
                        && let Some(cleanup) = bg.pending_edit_cleanup.take()
                    {
                        bg_edit_cleanup =
                            Some((cleanup.original_session_file, cleanup.original_session_name));
                    }
                }
                notify_workspace = true;
                index_bg_bump = Some(true);
            }
            AgentEvent::ModelChanged { model } => {
                if bg.pref_model_in_flight {
                    bg.pref_model_in_flight = false;
                }
                if let Some(op) =
                    reconcile_model_rollback(&mut bg.pending_pref_rollbacks, model.as_ref())
                {
                    pref_restores.push(op);
                }
                reconcile_usage_on_model_change(
                    &mut bg.usage,
                    bg.snapshot.model.as_ref(),
                    model.as_ref(),
                );
                bg.snapshot.model = model;
                notify_workspace = true;
            }
            AgentEvent::ThinkingLevelChanged { level } => {
                if let Some(op) =
                    reconcile_thinking_rollback(&mut bg.pending_pref_rollbacks, level.as_deref())
                {
                    pref_restores.push(op);
                }
                bg.snapshot.thinking_level = level;
                notify_workspace = true;
            }
            AgentEvent::ModelsUpdated(models) => {
                bg.models = models;
                check_prefs = true;
            }
            AgentEvent::ThinkingLevelsUpdated(levels) => {
                bg.thinking_levels = levels;
                check_prefs = true;
            }
            AgentEvent::ThinkingLevelChoicesUpdated(choices) => {
                bg.thinking_level_choices = choices;
                check_prefs = true;
            }
            AgentEvent::ForkMessagesUpdated(messages) => {
                bg.fork_messages = messages;
            }
            AgentEvent::Forked { restored_text } => {
                if bg
                    .pending_edit
                    .as_ref()
                    .is_some_and(|e| e.submitting.is_some())
                    && let Some(mut edit) = bg.pending_edit.take()
                {
                    let submission = edit.submitting.take().unwrap_or_default();
                    let raw_text = std::mem::take(&mut bg.draft_text);
                    let raw_atts = std::mem::take(&mut bg.draft_attachments);
                    bg.last_submitted_draft = Some((raw_text, raw_atts));
                    bg.last_error = None;

                    if let Err(error) = bg.handle.driver.send(AgentCommand::Prompt {
                        text: submission.text,
                        delivery: DeliveryMode::Normal,
                        images: submission.images,
                    }) {
                        if let Some((draft_text, draft_atts)) = bg.last_submitted_draft.take() {
                            bg.draft_text = draft_text;
                            bg.draft_attachments = draft_atts;
                        }
                        bg.last_error = Some(error.to_string());
                    } else {
                        bg.prompt_in_flight = true;
                    }

                    let current_key = bg.session_key.clone().or_else(|| {
                        resolve_session_locator(
                            bg.handle.profile.protocol,
                            bg.snapshot.session_file.as_ref(),
                            bg.snapshot.session_id.as_deref(),
                        )
                    });
                    if edit.original_session_file.is_some()
                        && edit.original_session_file != current_key
                    {
                        bg_edit_cleanup =
                            Some((edit.original_session_file, edit.original_session_name));
                    } else if edit.original_session_file.is_some() {
                        bg.pending_edit_cleanup = Some(PendingEditCleanup {
                            original_session_file: edit.original_session_file,
                            original_session_name: edit.original_session_name,
                        });
                    }
                } else {
                    let (atts, body) = parse_prompt_with_attachments(&restored_text);
                    bg.draft_attachments = atts;
                    bg.draft_text = body;
                }
                notify_workspace = true;
            }
            AgentEvent::UsageUpdated(usage) => {
                bg.usage = Some(merge_agent_usage(bg.usage.as_ref(), usage));
            }
            AgentEvent::CompactionStarted { .. } => {
                bg.snapshot.is_compacting = true;
                bg.run_state = AgentRunState::Compacting;
                notify_workspace = true;
            }
            AgentEvent::CompactionEnded {
                aborted,
                will_retry,
                error_message,
                ..
            } => {
                bg.snapshot.is_compacting = false;
                bg.abort_in_flight = false;
                if !will_retry && matches!(bg.run_state, AgentRunState::Compacting) {
                    bg.run_state = if bg.snapshot.is_streaming {
                        AgentRunState::Streaming
                    } else {
                        AgentRunState::Idle
                    };
                }
                if !aborted && let Some(u) = &mut bg.usage {
                    u.context_tokens = None;
                    u.context_percent = None;
                }
                if let Some(err) = error_message {
                    bg.last_error = Some(err);
                } else if !aborted && !will_retry {
                    index_bg_bump = Some(true);
                }
                notify_workspace = true;
            }
            AgentEvent::AutoRetryStarted {
                attempt,
                max_attempts,
                delay_ms,
                error_message,
            } => {
                bg.run_state = AgentRunState::Retrying {
                    attempt,
                    max_attempts,
                    delay_ms,
                    error_message,
                };
                notify_workspace = true;
            }
            AgentEvent::AutoRetryEnded {
                success,
                final_error,
                ..
            } => {
                if !success && let Some(err) = final_error {
                    bg.last_error = Some(err);
                }
                notify_workspace = true;
            }
            AgentEvent::AgentSettled { aborted } => {
                bg.pending_edit_cleanup = None;
                bg.prompt_in_flight = false;
                bg.abort_in_flight = false;
                bg.snapshot.is_streaming = false;
                bg.run_state = AgentRunState::Idle;
                bg.has_unread_output = true;
                bg.last_active_at = Instant::now();
                let immediate = bg.pending_immediate_prompt.take();
                if aborted {
                    bg.pending_interaction = None;
                    bg.pending_interaction_queue.clear();
                    bg.interaction_form_draft = None;
                    bg.interaction_deadline = None;
                    bg.interaction_timeout_task = Task::ready(());
                    if immediate.is_none() {
                        let queued = std::mem::take(&mut bg.local_queued_prompts);
                        if let Some(next_text) = restore_local_queued_prompts(
                            queued,
                            &mut bg.draft_attachments,
                            &mut next_img_id,
                            std::mem::take(&mut bg.draft_text),
                        ) {
                            bg.draft_text = next_text;
                        }
                    }
                }
                if let Some(prompt) = immediate {
                    if let Err(error) = bg.handle.driver.send(AgentCommand::Prompt {
                        text: prompt.text.clone(),
                        delivery: DeliveryMode::Normal,
                        images: prompt.images.clone(),
                    }) {
                        bg.local_queued_prompts.insert(0, prompt);
                        bg.last_error = Some(error.to_string());
                    } else {
                        bg.prompt_in_flight = true;
                    }
                } else if !aborted
                    && !bg.is_streaming_or_active()
                    && !bg.local_queued_prompts.is_empty()
                {
                    let prompt = bg.local_queued_prompts.remove(0);
                    if let Err(error) = bg.handle.driver.send(AgentCommand::Prompt {
                        text: prompt.text.clone(),
                        delivery: DeliveryMode::Normal,
                        images: prompt.images.clone(),
                    }) {
                        bg.local_queued_prompts.insert(0, prompt);
                        bg.last_error = Some(error.to_string());
                    } else {
                        bg.prompt_in_flight = true;
                    }
                }
                notify_workspace = true;
                index_bg_bump = Some(true);
            }
            AgentEvent::InteractionRequested(req) => {
                bg.has_unread_output = true;
                bg.last_active_at = Instant::now();
                if bg.pending_interaction.is_none() {
                    let req_id = interaction_request_id(&req).to_owned();
                    let timeout_ms = interaction_request_timeout_ms(&req).filter(|ms| *ms > 0);
                    bg.pending_interaction = Some(req);
                    if let Some(ms) = timeout_ms {
                        let duration = Duration::from_millis(ms);
                        bg.interaction_deadline = Some(Instant::now() + duration);
                        self.schedule_background_interaction_timeout(
                            handle_id, req_id, duration, cx,
                        );
                    } else {
                        bg.interaction_deadline = None;
                        bg.interaction_timeout_task = Task::ready(());
                    }
                } else {
                    bg.pending_interaction_queue.push_back(req);
                }
                notify_workspace = true;
            }
            AgentEvent::Notification { message, level } => match level {
                NotifyLevel::Info => toast::info(window, cx, message),
                NotifyLevel::Warning => toast::warning(window, cx, message),
                NotifyLevel::Error => toast::error(window, cx, message),
            },
            AgentEvent::StatusUpdated(status) => {
                if let Some(text) = status.text.filter(|t| !t.trim().is_empty()) {
                    bg.extension_statuses.insert(status.key, text);
                } else {
                    bg.extension_statuses.remove(&status.key);
                }
            }
            AgentEvent::WidgetUpdated { key, widget } => {
                if let Some(widget) = widget {
                    bg.extension_widgets.insert(key, widget);
                } else {
                    bg.extension_widgets.remove(&key);
                }
            }
            AgentEvent::TitleChanged(title) => {
                bg.title_override = (!title.trim().is_empty()).then_some(title);
                notify_workspace = true;
            }
            AgentEvent::EditorTextRequested(text) => {
                bg.draft_text = text;
            }
            AgentEvent::SessionsListed { .. } => {}
            AgentEvent::CapabilitiesUpdated(caps) => {
                bg.capabilities = caps;
            }
            AgentEvent::AvailableCommandsUpdated(cmds) => {
                bg.available_commands = cmds;
            }
            AgentEvent::ModesUpdated {
                modes,
                current_mode_id,
            } => {
                if let Some(op) = reconcile_mode_rollback(
                    &mut bg.pending_pref_rollbacks,
                    current_mode_id.as_deref(),
                ) {
                    pref_restores.push(op);
                }
                bg.modes = modes;
                bg.current_mode_id = current_mode_id;
                check_prefs = true;
                notify_workspace = true;
            }
            AgentEvent::ModeChanged { mode_id } => {
                if let Some(op) =
                    reconcile_mode_rollback(&mut bg.pending_pref_rollbacks, Some(mode_id.as_str()))
                {
                    pref_restores.push(op);
                }
                bg.current_mode_id = Some(mode_id);
                notify_workspace = true;
            }
            AgentEvent::ConfigOptionsUpdated(opts) => {
                pref_restores.extend(reconcile_config_rollbacks(
                    &mut bg.pending_pref_rollbacks,
                    &opts,
                ));
                bg.config_options = opts;
                check_prefs = true;
                notify_workspace = true;
            }
            AgentEvent::PlanUpdated(entries) => {
                bg.plan_entries = entries;
            }
            AgentEvent::SessionForked {
                session_id,
                session_name,
            } => {
                bg.session_is_fresh_empty_acp = false;
                bg.snapshot.session_id = Some(session_id.clone());
                if let Some(name) = session_name {
                    bg.snapshot.session_name = Some(name);
                }
                if let Some(path) =
                    resolve_session_locator(bg.handle.profile.protocol, None, Some(&session_id))
                {
                    bg.session_key = Some(path.clone());
                    locator_update = Some((bg.handle.profile.id.clone(), path));
                }
                notify_workspace = true;
            }
            AgentEvent::SwitchSessionAborted { error } => {
                bg.session_loading = false;
                if let Some(err) = error {
                    bg.last_error = Some(err);
                }
                if let Some(backup) = bg.idle_switch_backup.take() {
                    bg.run_state = backup.run_state;
                    if bg.transcript.is_empty() {
                        bg.capabilities = backup.capabilities;
                        bg.snapshot = backup.snapshot;
                        bg.transcript = backup.transcript;
                        bg.fork_messages = backup.fork_messages;
                        bg.models = backup.models;
                        bg.thinking_levels = backup.thinking_levels;
                        bg.thinking_level_choices = backup.thinking_level_choices;
                        bg.available_commands = backup.available_commands;
                        bg.modes = backup.modes;
                        bg.current_mode_id = backup.current_mode_id;
                        bg.config_options = backup.config_options;
                        bg.plan_entries = backup.plan_entries;
                        bg.plan_collapsed = backup.plan_collapsed;
                        bg.usage = backup.usage;
                        bg.extension_statuses = backup.extension_statuses;
                        bg.extension_widgets = backup.extension_widgets;
                        bg.title_override = backup.title_override;
                        bg.tool_repo_paths = backup.tool_repo_paths;
                        bg.applied_prefs_mask = backup.applied_prefs_mask;
                        bg.pref_model_in_flight = backup.pref_model_in_flight;
                        bg.pending_pref_rollbacks = backup.pending_pref_rollbacks;
                        bg.session_key = backup.active_session_key;
                        bg.subagents = backup.subagents;
                        bg.subagent_order = backup.subagent_order;
                        bg.focused_subagent_id = backup.focused_subagent_id;
                        bg.subagents_strip_collapsed = backup.subagents_strip_collapsed;
                        bg.session_is_fresh_empty_acp = backup.session_is_fresh_empty_acp;
                        if bg.last_error.is_none() {
                            bg.last_error = backup.last_error;
                        }
                        if let Some(path) = backup.agent_session_path {
                            locator_update = Some((bg.handle.profile.id.clone(), path));
                        }
                    }
                }
                notify_workspace = true;
            }
            AgentEvent::SessionOccupied {
                session_id,
                message,
                ..
            } => {
                bg.session_loading = false;
                bg.idle_switch_backup = None;
                bg.snapshot.session_id = Some(session_id);
                bg.snapshot.is_streaming = false;
                bg.snapshot.is_compacting = false;
                bg.run_state = AgentRunState::Idle;
                bg.last_error = Some(message);
                notify_workspace = true;
            }
            AgentEvent::SessionReadOnlyLoaded {
                session_id,
                title,
                messages,
                usage,
            } => {
                if bg.snapshot.session_id.as_deref() == Some(session_id.as_str()) {
                    if let Some(t) = title.filter(|s| !s.trim().is_empty()) {
                        bg.snapshot.session_name = Some(t);
                    }
                    bg.transcript = messages;
                    let bg_endpoint_key = endpoint_key_for_endpoint(&bg.handle.endpoint);
                    hydrate_transcript_timings_with_index(
                        &session_index,
                        &bg_endpoint_key,
                        &bg.handle.profile.id,
                        Some(session_id.as_str()),
                        &mut bg.transcript,
                    );
                    if usage.is_some() {
                        bg.usage = usage;
                    }
                    notify_workspace = true;
                    index_bg_bump = Some(false);
                }
            }
            AgentEvent::SessionDeleted { session_id, error } => {
                deleted_session_id = Some((session_id, error));
                notify_workspace = true;
            }
            AgentEvent::ForkFailed { error } => {
                if let Some(edit) = &mut bg.pending_edit {
                    edit.submitting = None;
                }
                if !error.trim().is_empty() {
                    bg.last_error = Some(error);
                    notify_workspace = true;
                }
            }
            AgentEvent::SubagentUpdated(info) => {
                let had_subagents = !bg.subagents.is_empty();
                let had_active = bg.subagents.values().any(|s| s.is_active());
                apply_subagent_updated_into(
                    &mut bg.subagents,
                    &mut bg.subagent_order,
                    &mut bg.transcript,
                    bg.snapshot.session_id.as_deref(),
                    info,
                );
                let has_subagents = !bg.subagents.is_empty();
                let has_active = bg.subagents.values().any(|s| s.is_active());
                update_subagents_strip_auto_collapse(
                    &mut bg.subagents_strip_collapsed,
                    had_subagents,
                    has_subagents,
                    had_active,
                    has_active,
                );
                bg.last_active_at = Instant::now();
                notify_workspace = true;
            }
            AgentEvent::SubagentHistoryLoaded {
                info,
                messages,
                plan,
                usage,
            } => {
                let had_subagents = !bg.subagents.is_empty();
                let had_active = bg.subagents.values().any(|s| s.is_active());
                apply_subagent_history_into(
                    &mut bg.subagents,
                    &mut bg.subagent_order,
                    &mut bg.transcript,
                    bg.snapshot.session_id.as_deref(),
                    info,
                    messages,
                    plan,
                    usage,
                );
                let has_subagents = !bg.subagents.is_empty();
                let has_active = bg.subagents.values().any(|s| s.is_active());
                update_subagents_strip_auto_collapse(
                    &mut bg.subagents_strip_collapsed,
                    had_subagents,
                    has_subagents,
                    had_active,
                    has_active,
                );
                notify_workspace = true;
            }
            AgentEvent::SubagentEvent { session_id, event } => {
                let had_subagents = !bg.subagents.is_empty();
                let had_active = bg.subagents.values().any(|s| s.is_active());
                let effect = apply_subagent_event_into(
                    &mut bg.subagents,
                    &mut bg.subagent_order,
                    &mut bg.transcript,
                    bg.snapshot.session_id.as_deref(),
                    &session_id,
                    *event,
                    false,
                );
                let has_subagents = !bg.subagents.is_empty();
                let has_active = bg.subagents.values().any(|s| s.is_active());
                update_subagents_strip_auto_collapse(
                    &mut bg.subagents_strip_collapsed,
                    had_subagents,
                    has_subagents,
                    had_active,
                    has_active,
                );
                if let Some((msg, err)) = effect.prompt_rejected
                    && let Some(sub) = bg.subagents.get_mut(&session_id)
                {
                    sub.last_error = Some(err);
                    if sub.draft_text.trim().is_empty()
                        && sub.draft_attachments.is_empty()
                        && !msg.is_empty()
                    {
                        let (atts, body) = parse_prompt_with_attachments(&msg);
                        sub.draft_attachments = atts;
                        sub.draft_text = body;
                    }
                }
                sync_paths = effect.sync_paths;
                needs_rescan = effect.needs_rescan;
                if effect.notify_workspace {
                    bg.has_unread_output = true;
                    bg.last_active_at = Instant::now();
                    notify_workspace = true;
                }
            }
            AgentEvent::Error(message) => {
                bg.session_loading = false;
                bg.pref_model_in_flight = false;
                bg.pending_pref_rollbacks.mark_error();
                bg.last_error = Some(message);
                notify_workspace = true;
            }
            AgentEvent::Exited { stderr_tail } => {
                bg.session_loading = false;
                bg.prompt_in_flight = false;
                bg.abort_in_flight = false;
                bg.snapshot.is_streaming = false;
                bg.snapshot.is_compacting = false;
                bg.pending_interaction = None;
                bg.pending_interaction_queue.clear();
                bg.interaction_form_draft = None;
                bg.interaction_deadline = None;
                bg.interaction_timeout_task = Task::ready(());
                if matches!(
                    bg.run_state,
                    AgentRunState::Idle
                        | AgentRunState::Starting
                        | AgentRunState::Streaming
                        | AgentRunState::Compacting
                        | AgentRunState::Retrying { .. }
                ) {
                    bg.run_state = AgentRunState::Closed;
                }
                if !stderr_tail.trim().is_empty() && bg.last_error.is_none() {
                    bg.last_error = Some(stderr_tail);
                }
                notify_workspace = true;
            }
        }

        self.agent_panel.next_image_attachment_id = next_img_id;
        if let Some((orig, orig_name)) = bg_edit_cleanup
            && let Some(orig) = orig
        {
            let bg_snapshot = self
                .agent_panel
                .background_sessions
                .get(&handle_id)
                .map(|bg| {
                    (
                        bg.handle.clone(),
                        bg.capabilities.clone(),
                        bg.snapshot.session_id.clone(),
                    )
                });
            if let Some((handle, caps, sid)) = bg_snapshot {
                let effective_name = orig_name.filter(|n| !n.trim().is_empty()).or_else(|| {
                    orig.to_str()
                        .and_then(|s| self.session.agent_session_titles.get(s))
                        .filter(|n| !n.trim().is_empty())
                        .cloned()
                });
                if let Some(name) = effective_name {
                    if handle
                        .driver
                        .send(AgentCommand::SetSessionName { name: name.clone() })
                        .is_ok()
                        && let Some(bg) = self.agent_panel.background_sessions.get_mut(&handle_id)
                    {
                        bg.snapshot.session_name = Some(name.clone());
                    }
                    if !caps.supports_session_rename
                        && let Some(sid) = sid.as_deref().filter(|s| !s.trim().is_empty())
                    {
                        self.session
                            .agent_session_titles
                            .insert(sid.to_owned(), name);
                        self.window_session.session_revision += 1;
                    }
                }
                if orig.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                    self.delete_agent_session_files_for_endpoint(
                        handle.endpoint,
                        vec![orig],
                        window,
                        cx,
                    );
                } else if caps.supports_session_delete {
                    _ = handle
                        .driver
                        .send(AgentCommand::DeleteSession { path: orig });
                }
            }
        }
        if let Some((session_id, error)) = deleted_session_id {
            self.handle_agent_session_deleted_event(&session_id, error, window, cx);
        }
        if let Some(bump) = index_bg_bump {
            self.index_background_agent_transcript(handle_id, bump, cx);
        }
        if let Some((profile_id, stale_key)) = stale_locator_clear
            && self.session.agent_last_sessions.get(&profile_id) == Some(&stale_key)
        {
            self.session.agent_last_sessions.remove(&profile_id);
            self.window_session.session_revision += 1;
        }
        if let Some((profile_id, path)) = locator_update
            && self.session.agent_last_sessions.get(&profile_id) != Some(&path)
        {
            self.session.agent_last_sessions.insert(profile_id, path);
            self.window_session.session_revision += 1;
        }
        for op in pref_restores {
            self.apply_pref_restore_op(op);
        }
        if check_prefs {
            self.apply_saved_preferences_for_background(handle_id);
        }
        if !sync_paths.is_empty() {
            self.sync_document_paths(sync_paths, window, cx);
        }
        if needs_rescan {
            self.rescan_workspace(window, cx);
        }
        if notify_workspace {
            cx.notify();
        }
    }

    fn materialize_fresh_empty_acp_session(&mut self) {
        if self.agent_panel.session_is_fresh_empty_acp {
            self.agent_panel.session_is_fresh_empty_acp = false;
            let session_file = self.agent_panel.snapshot.session_file.clone();
            let session_id = self.agent_panel.snapshot.session_id.clone();
            self.persist_agent_session_locator(session_file.as_ref(), session_id.as_deref());
        }
    }

    fn persist_agent_session_locator(
        &mut self,
        session_file: Option<&PathBuf>,
        session_id: Option<&str>,
    ) {
        let profile = self.active_agent_profile();
        if let Some(path) = resolve_session_locator(profile.protocol, session_file, session_id) {
            self.agent_panel.active_session_key = Some(path.clone());
            if self.session.agent_last_sessions.get(&profile.id) != Some(&path) {
                self.session
                    .agent_last_sessions
                    .insert(profile.id, path.clone());
                self.window_session.session_revision += 1;
            }
            if self.session.agent_session_path.as_ref() != Some(&path) {
                self.session.agent_session_path = Some(path);
                self.window_session.session_revision += 1;
            }
        }
    }

    fn sync_composer_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = if let Some(sub) = self.agent_panel.focused_subagent() {
            if !sub.info.capabilities.can_prompt {
                t!("agent.subagent_readonly_placeholder")
            } else if sub.is_active() {
                t!("agent.subagent_running_placeholder")
            } else {
                t!("agent.subagent_composer_placeholder")
            }
        } else if self.agent_panel.read_only_session.is_some()
            || self.agent_panel.pending_fork_read_only_backup.is_some()
        {
            t!("agent.readonly_placeholder")
        } else if self.agent_panel.is_streaming_or_active() {
            if self.agent_panel.capabilities.supports_steering {
                t!("agent.composer_streaming_placeholder")
            } else {
                t!(
                    "agent.composer_queue_placeholder",
                    shortcut = send_now_shortcut_label()
                )
            }
        } else {
            t!("agent.composer_placeholder")
        };
        self.agent_panel.composer_input.update(cx, |state, cx| {
            state.set_placeholder(placeholder, window, cx);
        });
    }

    pub(in crate::workspace) fn render_right_inspector_rail(
        &self,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let lean_path = (self.view == WorkspaceView::Editor)
            .then(|| {
                self.active_file()
                    .map(|file| file.path.clone())
                    .filter(|path| self.lean_infoview_visible(path, cx))
            })
            .flatten();

        let width = self.agent_rail_width(window);
        let rail_inner_width = (width - px(1.)).max(px(0.));
        let inner = if let Some(lean_path) = lean_path {
            let layout = self
                .session
                .agent_lean_layout
                .unwrap_or(RightInspectorLayout::Stacked);
            match layout {
                RightInspectorLayout::Stacked => {
                    let split = self.agent_lean_split_fraction();
                    let lean_panel =
                        self.render_lean_infoview_panel(&lean_path, window, cx, colors);
                    let agent_panel =
                        self.render_agent_panel(true, rail_inner_width, window, cx, colors);
                    v_flex()
                        .id("right-inspector-stacked")
                        .debug_selector(|| "right-inspector-stacked".into())
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .h_full()
                        .on_drag_move(cx.listener(
                            move |this, event: &DragMoveEvent<StackedSplitDivider>, _, cx| {
                                let drag = event.drag(cx);
                                let total_h = f32::from(event.bounds.size.height);
                                if total_h > 0. {
                                    let offset = event.event.position.y
                                        - event.bounds.top()
                                        - drag.offset.get();
                                    let fraction = (f32::from(offset) / total_h)
                                        .clamp(MIN_AGENT_LEAN_SPLIT, MAX_AGENT_LEAN_SPLIT);
                                    this.agent_panel.lean_split_drag = Some(fraction);
                                    cx.notify();
                                }
                            },
                        ))
                        .child(
                            v_flex()
                                .id("right-inspector-stacked-lean")
                                .debug_selector(|| "right-inspector-stacked-lean".into())
                                .h(relative(split))
                                .flex_none()
                                .w_full()
                                .min_h_0()
                                .overflow_hidden()
                                .child(lean_panel),
                        )
                        .child(
                            v_flex()
                                .id("right-inspector-stacked-agent")
                                .debug_selector(|| "right-inspector-stacked-agent".into())
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .overflow_hidden()
                                .child(agent_panel),
                        )
                        .child(
                            div()
                                .debug_selector(|| "agent-lean-split-divider-anchor".into())
                                .absolute()
                                .top(relative(split))
                                .left_0()
                                .right_0()
                                .h(px(1.))
                                .child(
                                    pane_resize_handle(
                                        "agent-lean-split-divider",
                                        Axis::Vertical,
                                        true,
                                    )
                                    .with_hit_padding(DIVIDER_HIT_PADDING, DIVIDER_HIT_PADDING)
                                    .on_drag_from_press(
                                        StackedSplitDivider {
                                            offset: Rc::default(),
                                        },
                                        |drag, position, _, cx| {
                                            drag.offset.set(position.y - DIVIDER_HIT_PADDING);
                                            cx.new(|_| drag.clone())
                                        },
                                    )
                                    .on_double_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.set_agent_lean_split_fraction(
                                                DEFAULT_AGENT_LEAN_SPLIT,
                                            );
                                            cx.notify();
                                        }),
                                    ),
                                ),
                        )
                        .into_any_element()
                }
                RightInspectorLayout::Tabbed => {
                    let active_tab = self
                        .session
                        .agent_lean_active_tab
                        .unwrap_or(RightInspectorTab::Agent);
                    let running = self.agent_panel.any_session_running();
                    let attention = self.agent_panel.any_session_needs_attention();
                    let activate_tab =
                        |this: &mut Workspace,
                         target: RightInspectorTab,
                         window: &mut Window,
                         cx: &mut Context<Workspace>| {
                            this.session.agent_lean_active_tab = Some(target);
                            this.window_session.session_revision += 1;
                            if target == RightInspectorTab::Agent {
                                this.focus_agent_composer(window, cx);
                            }
                            cx.notify();
                        };
                    let tab_button =
                        |id: &'static str,
                         selector: &'static str,
                         tab: RightInspectorTab,
                         label: SharedString,
                         status_color: Option<Hsla>,
                         cx: &Context<Workspace>| {
                            let selected = active_tab == tab;
                            div()
                                .id(id)
                                .debug_selector(move || selector.into())
                                .role(Role::Tab)
                                .aria_label(label.clone())
                                .aria_selected(selected)
                                .tab_index(0)
                                .tab_stop(selected)
                                .h_full()
                                .px_2p5()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .cursor_pointer()
                                .border_b(px(2.))
                                .border_color(if selected {
                                    colors.accent
                                } else {
                                    transparent_black()
                                })
                                .text_xs()
                                .font_medium()
                                .text_color(if selected {
                                    colors.accent
                                } else {
                                    colors.muted
                                })
                                .hover(move |style| {
                                    if selected {
                                        style.bg(colors.hover.opacity(0.6))
                                    } else {
                                        style.bg(colors.hover).text_color(colors.ink)
                                    }
                                })
                                .when_some(status_color, |row, color| {
                                    row.child(div().size(px(6.)).rounded_full().bg(color))
                                })
                                .child(label)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    activate_tab(this, tab, window, cx);
                                }))
                                .on_key_down(cx.listener(
                                    move |this, event: &KeyDownEvent, window, cx| {
                                        let target = match event.keystroke.key.as_str() {
                                            "left" | "right" => match tab {
                                                RightInspectorTab::LeanInfoView => {
                                                    RightInspectorTab::Agent
                                                }
                                                RightInspectorTab::Agent => {
                                                    RightInspectorTab::LeanInfoView
                                                }
                                            },
                                            "enter" | "space" => tab,
                                            _ => return,
                                        };
                                        window.prevent_default();
                                        cx.stop_propagation();
                                        activate_tab(this, target, window, cx);
                                    },
                                ))
                        };
                    let agent_status_color = (running || attention).then_some(if attention {
                        colors.warning
                    } else {
                        colors.accent
                    });
                    let tab_header = h_flex()
                        .id("right-inspector-tabs")
                        .debug_selector(|| "right-inspector-tabs".into())
                        .h(px(32.))
                        .px_2p5()
                        .gap_1()
                        .flex_shrink_0()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(colors.border.opacity(0.45))
                        .bg(colors.bg)
                        .child(
                            h_flex()
                                .id("right-inspector-tab-list")
                                .role(Role::TabList)
                                .h_full()
                                .gap_1()
                                .items_stretch()
                                .child(tab_button(
                                    "right-inspector-tab-infoview",
                                    "right-inspector-tab-infoview",
                                    RightInspectorTab::LeanInfoView,
                                    t!("agent.tab_infoview").into(),
                                    None,
                                    cx,
                                ))
                                .child(tab_button(
                                    "right-inspector-tab-agent",
                                    "right-inspector-tab-agent",
                                    RightInspectorTab::Agent,
                                    t!("agent.tab_agent").into(),
                                    agent_status_color,
                                    cx,
                                )),
                        )
                        .child(
                            super::compact_icon_button(
                                "agent-lean-layout-toggle-tabbar",
                                IconName::Rows2,
                                t!("agent.switch_to_stacked"),
                            )
                            .debug_selector(|| "agent-lean-layout-toggle".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.session.agent_lean_layout =
                                    Some(RightInspectorLayout::Stacked);
                                this.window_session.session_revision += 1;
                                cx.notify();
                            })),
                        );
                    let body = match active_tab {
                        RightInspectorTab::LeanInfoView => {
                            self.render_lean_infoview_panel(&lean_path, window, cx, colors)
                        }
                        RightInspectorTab::Agent => {
                            self.render_agent_panel(true, rail_inner_width, window, cx, colors)
                        }
                    };
                    v_flex()
                        .id("right-inspector-tabbed")
                        .debug_selector(|| "right-inspector-tabbed".into())
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .h_full()
                        .child(tab_header)
                        .child(body)
                        .into_any_element()
                }
            }
        } else {
            self.render_agent_panel(false, rail_inner_width, window, cx, colors)
        };

        let viewport_width = window.viewport_size().width;
        let tree_width = self.visible_file_tree_width(viewport_width);

        div()
            .id("right-inspector-rail")
            .debug_selector(|| "right-inspector-rail".into())
            .key_context("AgentPanel")
            .relative()
            .w(width)
            .h_full()
            .flex_none()
            .min_w_0()
            .min_h_0()
            .flex()
            .bg(colors.bg)
            .border_l_1()
            .border_color(colors.border)
            .on_drag_move(cx.listener(
                move |this, event: &DragMoveEvent<RightRailWidthDivider>, _, cx| {
                    let drag = event.drag(cx);
                    let line_x = event.event.position.x - drag.offset.get();
                    let next_width = f32::from(event.bounds.right() - line_x);
                    let clamped = clamp_agent_width(next_width, viewport_width, tree_width);
                    this.agent_panel.width_drag = Some(clamped);
                    cx.notify();
                },
            ))
            .child(inner)
            .child(
                div()
                    .debug_selector(|| "agent-rail-width-divider-anchor".into())
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(1.))
                    .child(
                        pane_resize_handle("agent-rail-width-divider", Axis::Horizontal, false)
                            .with_hit_padding(DIVIDER_HIT_PADDING, DIVIDER_HIT_PADDING)
                            .on_drag_from_press(
                                RightRailWidthDivider {
                                    offset: Rc::default(),
                                },
                                |drag, position, _, cx| {
                                    drag.offset.set(position.x - DIVIDER_HIT_PADDING);
                                    cx.new(|_| drag.clone())
                                },
                            )
                            .on_double_click(cx.listener(|this, _, window, cx| {
                                let viewport = window.viewport_size().width;
                                let tree = this.visible_file_tree_width(viewport);
                                this.set_agent_rail_width(DEFAULT_AGENT_WIDTH, viewport, tree);
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }
}

const AGENT_EVENT_BATCH_LIMIT: usize = 64;

fn coalesce_agent_events(events: Vec<AgentEvent>) -> Vec<AgentEvent> {
    let mut coalesced: Vec<AgentEvent> = Vec::with_capacity(events.len());
    for event in events {
        match event {
            AgentEvent::MessageUpdated {
                id,
                mut blocks,
                usage,
            } => {
                if let Some(AgentEvent::MessageUpdated {
                    id: prev_id,
                    blocks: prev_blocks,
                    usage: prev_usage,
                }) = coalesced.last_mut()
                    && prev_id == &id
                {
                    merge_tool_call_progress(prev_blocks, &mut blocks);
                    *prev_blocks = blocks;
                    if usage.is_some() {
                        *prev_usage = usage;
                    }
                    continue;
                }
                coalesced.push(AgentEvent::MessageUpdated { id, blocks, usage });
            }
            AgentEvent::ToolExecutionUpdated {
                tool_call_id,
                tool_name,
                partial_output,
            } => {
                if let Some(AgentEvent::ToolExecutionUpdated {
                    tool_call_id: prev_id,
                    tool_name: prev_name,
                    partial_output: prev_output,
                }) = coalesced.last_mut()
                    && prev_id == &tool_call_id
                {
                    *prev_name = tool_name;
                    *prev_output = partial_output;
                    continue;
                }
                coalesced.push(AgentEvent::ToolExecutionUpdated {
                    tool_call_id,
                    tool_name,
                    partial_output,
                });
            }
            other => coalesced.push(other),
        }
    }
    coalesced
}

fn merge_tool_call_progress(existing: &[AssistantBlock], incoming: &mut [AssistantBlock]) {
    for next in incoming.iter_mut() {
        match next {
            AssistantBlock::ToolCall {
                id,
                status,
                partial_output,
                output,
                is_error,
                duration_ms,
                repo_paths,
                ..
            } => {
                if let Some(AssistantBlock::ToolCall {
                    status: prev_status,
                    partial_output: prev_partial,
                    output: prev_output,
                    is_error: prev_err,
                    duration_ms: prev_dur,
                    repo_paths: prev_paths,
                    ..
                }) = existing.iter().find(
                    |b| matches!(b, AssistantBlock::ToolCall { id: prev_id, .. } if prev_id == id),
                ) && *status == ToolCallStatus::StreamingArgs
                    && *prev_status != ToolCallStatus::StreamingArgs
                {
                    *status = *prev_status;
                    if partial_output.is_none() {
                        *partial_output = prev_partial.clone();
                    }
                    if output.is_none() {
                        *output = prev_output.clone();
                    }
                    *is_error = *prev_err;
                    if duration_ms.is_none() {
                        *duration_ms = *prev_dur;
                    }
                    if repo_paths.is_empty() {
                        *repo_paths = prev_paths.clone();
                    }
                }
            }
            AssistantBlock::Subagent {
                session_id,
                latest_activity,
                ..
            } => {
                if latest_activity.is_none()
                    && let Some(AssistantBlock::Subagent {
                        latest_activity: prev_activity,
                        ..
                    }) = existing.iter().find(|b| {
                        matches!(
                            b,
                            AssistantBlock::Subagent {
                                session_id: prev_sid,
                                ..
                            } if prev_sid == session_id
                        )
                    })
                {
                    *latest_activity = prev_activity.clone();
                }
            }
            AssistantBlock::SessionMessage {
                message_id,
                peer_title,
                ..
            } => {
                if peer_title.as_deref().is_none_or(|t| t.trim().is_empty())
                    && let Some(AssistantBlock::SessionMessage {
                        peer_title: prev_title,
                        ..
                    }) = existing.iter().find(|b| {
                        matches!(
                            b,
                            AssistantBlock::SessionMessage {
                                message_id: prev_mid,
                                ..
                            } if prev_mid == message_id
                        )
                    })
                    && prev_title.as_deref().is_some_and(|t| !t.trim().is_empty())
                {
                    *peer_title = prev_title.clone();
                }
            }
            _ => {}
        }
    }
}

fn update_subagents_strip_auto_collapse(
    collapsed: &mut bool,
    had_subagents: bool,
    has_subagents: bool,
    had_active: bool,
    has_active: bool,
) {
    if !had_subagents && has_subagents {
        *collapsed = !has_active;
    } else if had_active && !has_active {
        *collapsed = true;
    } else if !had_active && has_active {
        *collapsed = false;
    }
}

fn transcript_item_id(item: &TranscriptItem) -> &str {
    match item {
        TranscriptItem::User { id, .. }
        | TranscriptItem::Assistant { id, .. }
        | TranscriptItem::CompactionSummary { id, .. }
        | TranscriptItem::BranchSummary { id, .. }
        | TranscriptItem::BashExecution { id, .. }
        | TranscriptItem::Custom { id, .. }
        | TranscriptItem::SystemNotice { id, .. }
        | TranscriptItem::SubagentCard { id, .. }
        | TranscriptItem::SessionMessage { id, .. } => id,
    }
}

fn interaction_belongs_to_subagent(
    req: &InteractionRequest,
    target_sid: &str,
    subagents: &BTreeMap<String, SubagentViewState>,
) -> bool {
    let sid = match req {
        InteractionRequest::Permission {
            source_session_id: Some(sid),
            ..
        }
        | InteractionRequest::Form {
            source_session_id: Some(sid),
            ..
        } => sid,
        _ => return false,
    };
    let mut cur = sid.as_str();
    let mut depth = 0usize;
    while depth <= subagents.len() {
        if cur == target_sid {
            return true;
        }
        let Some(sub) = subagents.get(cur) else {
            return false;
        };
        if sub.info.parent_session_id.is_empty() || sub.info.parent_session_id == cur {
            return false;
        }
        cur = sub.info.parent_session_id.as_str();
        depth += 1;
    }
    false
}

#[derive(Default)]
struct SubagentEventEffect {
    reset_focused: bool,
    sync_focused_item: Option<usize>,
    sync_focused_tool: Option<(usize, String)>,
    settled_focused: Option<bool>,
    streaming_changed: Option<bool>,
    sync_parent_items: Option<(Option<String>, Vec<usize>)>,
    prompt_rejected: Option<(String, String)>,
    sync_paths: Vec<PathBuf>,
    needs_rescan: bool,
    notify_workspace: bool,
}

fn sync_inline_card_in_transcript(
    transcript: &mut [TranscriptItem],
    sub: &SubagentViewState,
) -> Vec<usize> {
    let next_title = sub.display_title();
    let next_desc = sub.info.description.clone();
    let next_state = sub.info.state.clone();
    let next_cancel = sub.info.capabilities.can_cancel;
    let next_activity = sub.latest_activity.clone();
    let target_sid = sub.info.session_id.as_str();
    let mut updated_card = false;
    let mut touched = Vec::new();
    for (idx, item) in transcript.iter_mut().enumerate().rev() {
        let mut touched_item = false;
        match item {
            TranscriptItem::Assistant { blocks, .. } => {
                for block in blocks.iter_mut().rev() {
                    match block {
                        AssistantBlock::Subagent {
                            session_id,
                            title,
                            description,
                            state,
                            can_cancel,
                            latest_activity,
                        } if !updated_card && session_id == target_sid => {
                            *title = next_title.clone();
                            *description = next_desc.clone();
                            *state = next_state.clone();
                            *can_cancel = next_cancel;
                            *latest_activity = next_activity.clone();
                            updated_card = true;
                            touched_item = true;
                        }
                        AssistantBlock::SessionMessage {
                            sender_session_id,
                            recipient_session_id,
                            incoming,
                            peer_title,
                            ..
                        } => {
                            let peer_sid = if *incoming {
                                sender_session_id.as_deref()
                            } else {
                                recipient_session_id.as_deref()
                            };
                            if peer_sid == Some(target_sid)
                                && peer_title.as_deref() != Some(next_title.as_str())
                            {
                                *peer_title = Some(next_title.clone());
                                touched_item = true;
                            }
                        }
                        _ => {}
                    }
                }
            }
            TranscriptItem::SubagentCard {
                session_id,
                title,
                description,
                state,
                can_cancel,
                latest_activity,
                ..
            } if !updated_card && session_id == target_sid => {
                *title = next_title.clone();
                *description = next_desc.clone();
                *state = next_state.clone();
                *can_cancel = next_cancel;
                *latest_activity = next_activity.clone();
                updated_card = true;
                touched_item = true;
            }
            TranscriptItem::SessionMessage {
                sender_session_id,
                recipient_session_id,
                incoming,
                peer_title,
                ..
            } => {
                let peer_sid = if *incoming {
                    sender_session_id.as_deref()
                } else {
                    recipient_session_id.as_deref()
                };
                if peer_sid == Some(target_sid)
                    && peer_title.as_deref() != Some(next_title.as_str())
                {
                    *peer_title = Some(next_title.clone());
                    touched_item = true;
                }
            }
            _ => {}
        }
        if touched_item {
            touched.push(idx);
        }
    }
    touched.reverse();
    touched
}

fn sync_parent_inline_card(
    subagents: &mut BTreeMap<String, SubagentViewState>,
    root_transcript: &mut [TranscriptItem],
    root_session_id: Option<&str>,
    child_sid: &str,
) -> Option<(Option<String>, Vec<usize>)> {
    let sub = subagents.get(child_sid)?.clone();
    let parent_sid = sub.info.parent_session_id.clone();
    if !parent_sid.is_empty()
        && root_session_id != Some(parent_sid.as_str())
        && let Some(parent_sub) = subagents.get_mut(&parent_sid)
    {
        let touched = sync_inline_card_in_transcript(&mut parent_sub.transcript, &sub);
        if !touched.is_empty() {
            return Some((Some(parent_sid), touched));
        }
    }
    let touched = sync_inline_card_in_transcript(root_transcript, &sub);
    (!touched.is_empty()).then_some((None, touched))
}

fn apply_subagent_updated_into(
    subagents: &mut BTreeMap<String, SubagentViewState>,
    subagent_order: &mut Vec<String>,
    root_transcript: &mut [TranscriptItem],
    root_session_id: Option<&str>,
    info: SubagentInfo,
) -> Option<(Option<String>, Vec<usize>)> {
    let sid = info.session_id.clone();
    if !subagents.contains_key(&sid) {
        subagent_order.push(sid.clone());
        subagents.insert(sid.clone(), SubagentViewState::from_info(info));
    } else if let Some(sub) = subagents.get_mut(&sid) {
        reconcile_usage_on_model_change(
            &mut sub.usage,
            sub.info.model.as_ref(),
            info.model.as_ref(),
        );
        sub.info = info;
        sub.run_state = match &sub.info.state {
            SubagentState::Running | SubagentState::RequiresAction => AgentRunState::Streaming,
            _ => AgentRunState::Idle,
        };
        if !sub.info.state.is_active() {
            sub.prompt_in_flight = false;
            sub.abort_in_flight = false;
            sub.latest_activity = None;
        }
        if let SubagentState::Idle {
            error_message: Some(err),
            ..
        } = &sub.info.state
        {
            sub.last_error = Some(err.clone());
        }
    }
    sync_parent_inline_card(subagents, root_transcript, root_session_id, &sid)
}

fn apply_subagent_history_into(
    subagents: &mut BTreeMap<String, SubagentViewState>,
    subagent_order: &mut Vec<String>,
    root_transcript: &mut [TranscriptItem],
    root_session_id: Option<&str>,
    info: SubagentInfo,
    messages: Vec<TranscriptItem>,
    plan: Vec<AgentPlanEntry>,
    usage: Option<AgentUsage>,
) -> Option<(Option<String>, Vec<usize>)> {
    let sid = info.session_id.clone();
    if !subagents.contains_key(&sid) {
        subagent_order.push(sid.clone());
    }
    let mut view = subagents
        .remove(&sid)
        .unwrap_or_else(|| SubagentViewState::from_info(info.clone()));
    view.info = info;
    view.run_state = match &view.info.state {
        SubagentState::Running | SubagentState::RequiresAction => AgentRunState::Streaming,
        _ => AgentRunState::Idle,
    };
    view.transcript = messages;
    view.plan_entries = plan;
    view.usage = usage;
    subagents.insert(sid.clone(), view);
    sync_parent_inline_card(subagents, root_transcript, root_session_id, &sid)
}

fn apply_subagent_event_into(
    subagents: &mut BTreeMap<String, SubagentViewState>,
    subagent_order: &mut Vec<String>,
    root_transcript: &mut [TranscriptItem],
    root_session_id: Option<&str>,
    session_id: &str,
    event: AgentEvent,
    is_focused: bool,
) -> SubagentEventEffect {
    let mut effect = SubagentEventEffect::default();
    if !subagents.contains_key(session_id) {
        subagent_order.push(session_id.to_owned());
        subagents.insert(
            session_id.to_owned(),
            SubagentViewState::from_info(SubagentInfo {
                session_id: session_id.to_owned(),
                ..Default::default()
            }),
        );
    }

    let mut activity_changed = false;
    {
        let Some(sub) = subagents.get_mut(session_id) else {
            return effect;
        };
        let snapshot = AgentSessionSnapshot {
            session_id: Some(sub.info.session_id.clone()),
            session_file: None,
            session_name: sub.info.title.clone(),
            model: sub.info.model.clone(),
            thinking_level: sub.info.thinking_level.clone(),
            is_streaming: sub.is_active(),
            is_compacting: false,
            auto_compaction_enabled: false,
            message_count: sub.transcript.len(),
            pending_message_count: 0,
        };

        match event {
            AgentEvent::RunStateChanged(run_state) => {
                let is_streaming = matches!(run_state, AgentRunState::Streaming);
                sub.prompt_in_flight = false;
                if matches!(
                    run_state,
                    AgentRunState::Idle | AgentRunState::Closed | AgentRunState::Failed(_)
                ) {
                    sub.abort_in_flight = false;
                    if !is_streaming {
                        sub.latest_activity = None;
                        activity_changed = true;
                    }
                }
                sub.run_state = run_state;
                effect.streaming_changed = Some(sub.is_active());
                effect.notify_workspace = true;
            }
            AgentEvent::TranscriptReplaced(items) => {
                sub.transcript = items;
                effect.reset_focused = true;
                effect.notify_workspace = true;
            }
            AgentEvent::MessageStarted { item } => {
                if !is_focused && matches!(item, TranscriptItem::Assistant { .. }) {
                    sub.has_unread_output = true;
                }
                let idx = upsert_transcript_item(&mut sub.transcript, item);
                effect.sync_focused_item = Some(idx);
                effect.notify_workspace = true;
            }
            AgentEvent::MessageUpdated { id, blocks, usage } => {
                if !is_focused {
                    sub.has_unread_output = true;
                }
                if let Some(AssistantBlock::Thinking { .. }) = blocks.last()
                    && sub.latest_activity.is_none()
                {
                    sub.latest_activity = Some(t!("agent.thinking_streaming").into_owned());
                    activity_changed = true;
                }
                let idx = apply_message_updated_to_transcript(
                    &mut sub.transcript,
                    &snapshot,
                    id,
                    blocks,
                    usage,
                );
                effect.sync_focused_item = Some(idx);
                effect.notify_workspace = true;
            }
            AgentEvent::MessageEnded { item } => {
                if !is_focused && matches!(item, TranscriptItem::Assistant { .. }) {
                    sub.has_unread_output = true;
                }
                let idx = upsert_transcript_item(&mut sub.transcript, item);
                effect.sync_focused_item = Some(idx);
                effect.notify_workspace = true;
            }
            AgentEvent::ToolExecutionStarted {
                tool_call_id,
                tool_name,
                args,
                repo_paths,
            } => {
                sub.tool_repo_paths
                    .insert(tool_call_id.clone(), repo_paths.clone());
                let next_act = Some(tool_name);
                if sub.latest_activity != next_act {
                    sub.latest_activity = next_act;
                    activity_changed = true;
                }
                if let Some(idx) =
                    update_tool_call_in_transcript(&mut sub.transcript, &tool_call_id, |call| {
                        if let AssistantBlock::ToolCall {
                            arguments,
                            status,
                            repo_paths: existing_paths,
                            ..
                        } = call
                        {
                            *arguments = args.clone();
                            *status = ToolCallStatus::Running;
                            if !repo_paths.is_empty() {
                                *existing_paths = repo_paths.clone();
                            }
                        }
                    })
                {
                    effect.sync_focused_tool = Some((idx, tool_call_id));
                }
            }
            AgentEvent::ToolExecutionUpdated {
                tool_call_id,
                tool_name,
                partial_output,
            } => {
                let next_act = Some(tool_name);
                if sub.latest_activity != next_act {
                    sub.latest_activity = next_act;
                    activity_changed = true;
                }
                if let Some(idx) =
                    update_tool_call_in_transcript(&mut sub.transcript, &tool_call_id, |call| {
                        if let AssistantBlock::ToolCall {
                            status,
                            partial_output: existing_partial,
                            ..
                        } = call
                        {
                            *status = ToolCallStatus::Running;
                            *existing_partial = partial_output.clone();
                        }
                    })
                {
                    effect.sync_focused_tool = Some((idx, tool_call_id));
                }
            }
            AgentEvent::ToolExecutionEnded {
                tool_call_id,
                tool_name,
                output,
                is_error,
                duration_ms,
            } => {
                if let Some(idx) =
                    update_tool_call_in_transcript(&mut sub.transcript, &tool_call_id, |call| {
                        if let AssistantBlock::ToolCall {
                            status,
                            output: existing_output,
                            is_error: existing_err,
                            duration_ms: existing_dur,
                            ..
                        } = call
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
                    })
                {
                    effect.sync_focused_tool = Some((idx, tool_call_id.clone()));
                }
                if !is_error && is_file_modifying_tool(&tool_name) {
                    let mut paths = sub
                        .tool_repo_paths
                        .get(&tool_call_id)
                        .cloned()
                        .unwrap_or_default();
                    if paths.is_empty() {
                        paths = tool_call_repo_paths_in_transcript(&sub.transcript, &tool_call_id);
                    }
                    if !paths.is_empty() {
                        effect.sync_paths = paths
                            .into_iter()
                            .map(|p| PathBuf::from(p.trim_start_matches("./")))
                            .collect();
                    }
                    effect.needs_rescan = should_rescan_after_tool(&tool_name);
                }
            }
            AgentEvent::PlanUpdated(entries) => {
                sub.plan_entries = entries;
                effect.notify_workspace = true;
            }
            AgentEvent::UsageUpdated(usage) => {
                sub.usage = Some(merge_agent_usage(sub.usage.as_ref(), usage));
                effect.notify_workspace = true;
            }
            AgentEvent::SessionInfoChanged { name, .. } => {
                if let Some(name) = name {
                    sub.info.title = Some(name);
                    activity_changed = true;
                    effect.notify_workspace = true;
                }
            }
            AgentEvent::PromptRejected { message, error } => {
                sub.prompt_in_flight = false;
                sub.last_error = Some(error.clone());
                effect.prompt_rejected = Some((message, error));
                effect.notify_workspace = true;
            }
            AgentEvent::AgentSettled { aborted } => {
                sub.prompt_in_flight = false;
                sub.abort_in_flight = false;
                sub.run_state = AgentRunState::Idle;
                sub.latest_activity = None;
                activity_changed = true;
                effect.settled_focused = Some(aborted);
                effect.streaming_changed = Some(sub.is_active());
                effect.notify_workspace = true;
            }
            AgentEvent::Error(err) => {
                sub.last_error = Some(err);
                effect.notify_workspace = true;
            }
            _ => {}
        }
    }

    if activity_changed {
        effect.sync_parent_items =
            sync_parent_inline_card(subagents, root_transcript, root_session_id, session_id);
    }
    effect
}

fn first_user_prompt_title(transcript: &[TranscriptItem]) -> Option<String> {
    let text = transcript.iter().find_map(|item| match item {
        TranscriptItem::User { text, .. } => Some(text.as_str()),
        _ => None,
    })?;
    let (_, body) = parse_prompt_with_attachments(text);
    let collapsed: String = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let mut chars = collapsed.chars();
    let snippet: String = chars.by_ref().take(48).collect();
    if chars.next().is_some() {
        Some(format!("{snippet}…"))
    } else {
        Some(snippet)
    }
}

fn restore_queued_prompt_parts(
    prompt: QueuedPrompt,
    attachments: &mut Vec<ContextAttachment>,
    next_image_id: &mut u64,
) -> String {
    if !prompt.attachments.is_empty() || !prompt.raw_text.is_empty() {
        attachments.extend(prompt.attachments);
        prompt.raw_text
    } else {
        let (atts, body) = parse_prompt_with_attachments(&prompt.text);
        attachments.extend(atts);
        for img in prompt.images {
            let id = *next_image_id;
            *next_image_id += 1;
            attachments.push(ContextAttachment::Image {
                id,
                label: t!("agent.clipboard_image").into_owned(),
                mime_type: img.mime_type,
                base64_data: img.data,
                thumbnail: None,
            });
        }
        body
    }
}

fn restore_local_queued_prompts(
    queued: Vec<QueuedPrompt>,
    attachments: &mut Vec<ContextAttachment>,
    next_image_id: &mut u64,
    draft_text: String,
) -> Option<String> {
    if queued.is_empty() {
        return None;
    }
    let mut restored_texts = Vec::new();
    for prompt in queued {
        let body = restore_queued_prompt_parts(prompt, attachments, next_image_id);
        if !body.is_empty() {
            restored_texts.push(body);
        }
    }
    if restored_texts.is_empty() {
        None
    } else {
        let restored = restored_texts.join("\n");
        Some(if draft_text.trim().is_empty() {
            restored
        } else {
            format!("{restored}\n{draft_text}")
        })
    }
}

pub(super) fn parse_prompt_with_attachments(text: &str) -> (Vec<ContextAttachment>, String) {
    let mut attachments = Vec::new();
    let mut remaining = text;

    loop {
        let trimmed = remaining.trim_start();
        if let Some(rest) = trimmed.strip_prefix("[Context File: ")
            && let Some(end) = rest.find(']')
        {
            let path = rest[..end].trim().to_owned();
            attachments.push(ContextAttachment::File { path });
            remaining = &rest[end + 1..];
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("[Context Selection: ")
            && let Some(end) = rest.find(']')
        {
            let spec = rest[..end].trim();
            let after_hdr = rest[end + 1..].trim_start();
            if let Some((content, after_fence)) = take_fenced_block(after_hdr) {
                let (path, start_line, end_line) = parse_selection_lines(spec);
                attachments.push(ContextAttachment::Selection {
                    path,
                    start_line,
                    end_line,
                    text: content,
                });
                remaining = after_fence;
                continue;
            }
        }
        if let Some(rest) = trimmed.strip_prefix("[Context Lean Goal: ")
            && let Some(end) = rest.find(']')
        {
            let spec = rest[..end].trim();
            let after_hdr = rest[end + 1..].trim_start();
            if let Some((content, after_fence)) = take_fenced_block(after_hdr) {
                let (path, line) = transcript_view::split_path_and_line(spec);
                attachments.push(ContextAttachment::LeanGoal {
                    path: path.to_owned(),
                    line: line.unwrap_or(1),
                    state_text: content,
                });
                remaining = after_fence;
                continue;
            }
        }
        break;
    }

    (attachments, remaining.trim().to_owned())
}

fn parse_selection_lines(spec: &str) -> (String, u32, u32) {
    if let Some((path, range)) = spec.rsplit_once(':')
        && let Some((start, end)) = range.split_once('-')
        && let (Ok(s), Ok(e)) = (start.parse::<u32>(), end.parse::<u32>())
    {
        return (path.to_owned(), s, e);
    }
    let (path, line) = transcript_view::split_path_and_line(spec);
    let line = line.unwrap_or(1);
    (path.to_owned(), line, line)
}

fn take_fenced_block(input: &str) -> Option<(String, &str)> {
    let rest = input.strip_prefix("```")?;
    let after_open = rest.find('\n').map(|idx| &rest[idx + 1..])?;
    let close = after_open.find("\n```")?;
    let content = after_open[..close].to_owned();
    let after_close = &after_open[close + 4..];
    Some((
        content,
        after_close.strip_prefix('\n').unwrap_or(after_close),
    ))
}

enum AgentLinkTarget {
    External(url::Url),
    Local {
        open_path: PathBuf,
        repo_relative: Option<PathBuf>,
        absolute: Option<PathBuf>,
        fragment: Option<String>,
        line_1_based: Option<u32>,
        is_directory: bool,
        is_markdown: bool,
    },
}

enum AgentTargetResolution {
    Resolved(AgentLinkTarget),
    FileError { path: PathBuf, error: anyhow::Error },
    Invalid,
}

thread_local! {
    static AGENT_CONTEXT_MENU_SEQ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) fn mark_agent_context_menu_target() {
    AGENT_CONTEXT_MENU_SEQ.with(|seq| seq.set(seq.get().wrapping_add(1)));
}

pub(super) fn append_selection_copy_item(
    mut menu: gpui_component::menu::PopupMenu,
    selected: &str,
) -> gpui_component::menu::PopupMenu {
    if !selected.trim().is_empty() {
        if !menu.is_empty() {
            menu = menu.separator();
        }
        let text = selected.to_owned();
        menu = menu.item(
            gpui_component::menu::PopupMenuItem::new(t!("menu.copy"))
                .icon(IconName::Copy)
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                }),
        );
    }
    menu
}

pub(super) fn show_agent_selection_context_menu(
    position: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let selected = gpui_base::TextSelection::selected_text(window, cx);
    if selected.trim().is_empty() {
        return;
    }
    let expected_seq = AGENT_CONTEXT_MENU_SEQ.with(|seq| seq.get());
    window.defer(cx, move |window, cx| {
        if AGENT_CONTEXT_MENU_SEQ.with(|seq| seq.get()) != expected_seq {
            return;
        }
        let menu = gpui_component::menu::PopupMenu::build(window, cx, move |menu, _, _| {
            append_selection_copy_item(menu, &selected)
        });
        if !menu.read(cx).is_empty() {
            gpui_component::menu::PopupMenu::show_at(menu, position, window, cx);
        }
    });
}

pub(super) fn show_agent_link_context_menu(
    workspace: WeakEntity<Workspace>,
    href: SharedString,
    position: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    mark_agent_context_menu_target();
    let selected = gpui_base::TextSelection::selected_text(window, cx);
    window.defer(cx, move |window, cx| {
        let ws = workspace.clone();
        let menu = gpui_component::menu::PopupMenu::build(window, cx, move |menu, _, cx| {
            let mut slot = Some(menu);
            _ = ws.read_with(cx, |this, _| {
                if let Some(menu) = slot.take() {
                    let resolution = this.resolve_agent_link_target(href.as_ref());
                    slot = Some(this.build_agent_link_menu(menu, resolution, href.as_ref(), &ws));
                }
            });
            let menu = slot.expect("menu slot remains populated");
            append_selection_copy_item(menu, &selected)
        });
        if !menu.read(cx).is_empty() {
            gpui_component::menu::PopupMenu::show_at(menu, position, window, cx);
        }
    });
}

pub(super) fn show_agent_repo_path_context_menu(
    workspace: WeakEntity<Workspace>,
    path: String,
    line: Option<u32>,
    position: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    mark_agent_context_menu_target();
    let selected = gpui_base::TextSelection::selected_text(window, cx);
    window.defer(cx, move |window, cx| {
        let ws = workspace.clone();
        let menu = gpui_component::menu::PopupMenu::build(window, cx, move |menu, _, cx| {
            let mut slot = Some(menu);
            _ = ws.read_with(cx, |this, _| {
                if let Some(menu) = slot.take() {
                    let resolution = this.resolve_agent_repo_target(&path, line);
                    slot = Some(this.build_agent_link_menu(menu, resolution, &path, &ws));
                }
            });
            let menu = slot.expect("menu slot remains populated");
            append_selection_copy_item(menu, &selected)
        });
        if !menu.read(cx).is_empty() {
            gpui_component::menu::PopupMenu::show_at(menu, position, window, cx);
        }
    });
}

fn normalize_agent_relative_path(path: &Path) -> Option<PathBuf> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(name) if name != ".git" => normalized.push(name),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir if normalized.pop() => {}
            _ => return None,
        }
    }
    (!normalized.as_os_str().is_empty()).then_some(normalized)
}

fn collect_worktree_roots(
    repo: &crate::repository::Repository,
) -> (Vec<(PathBuf, Option<String>, bool)>, usize) {
    let worktrees = repo.worktrees().unwrap_or_default();
    let worktree_count = worktrees.len().max(1);
    let roots = if worktrees.is_empty() {
        vec![(repo.root.clone(), Some(repo.branch.clone()), true)]
    } else {
        worktrees
            .into_iter()
            .map(|wt| {
                let label = wt
                    .occupied_branch()
                    .map(|b| b.strip_prefix("refs/heads/").unwrap_or(b).to_owned())
                    .or_else(|| {
                        wt.root
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                    });
                (wt.root, label, wt.main)
            })
            .collect()
    };
    (roots, worktree_count)
}

fn resolve_session_locator(
    protocol: AgentProtocol,
    session_file: Option<&PathBuf>,
    session_id: Option<&str>,
) -> Option<PathBuf> {
    if let Some(file) = session_file {
        Some(file.clone())
    } else if protocol == AgentProtocol::Acp {
        session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    } else {
        None
    }
}

fn resolve_session_id_for_index(
    protocol: AgentProtocol,
    session_file: Option<&PathBuf>,
    session_id: Option<&str>,
    session_key: Option<&Path>,
) -> Option<String> {
    let locator = resolve_session_locator(protocol, session_file, session_id)
        .or_else(|| session_key.map(Path::to_path_buf))?;
    let sid = session_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            locator
                .file_stem()
                .and_then(|s| s.to_str())
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| locator.to_string_lossy().into_owned());
    (!sid.trim().is_empty()).then_some(sid)
}

fn hydrate_transcript_timings_with_index(
    index: &AgentSessionIndex,
    endpoint_key: &str,
    profile_id: &str,
    session_id: Option<&str>,
    transcript: &mut [TranscriptItem],
) -> bool {
    let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    if transcript.is_empty() {
        return false;
    }
    let needs_hydration = transcript.iter().any(|item| match item {
        TranscriptItem::User { timestamp_ms, .. } => timestamp_ms.is_none(),
        TranscriptItem::Assistant {
            streaming: false,
            duration_ms,
            ..
        } => duration_ms.is_none(),
        _ => false,
    });
    if !needs_hydration {
        return false;
    }
    let Ok(timings) = index.load_turn_timings(endpoint_key, profile_id, sid) else {
        return false;
    };
    apply_turn_timings(transcript, &timings)
}

fn upsert_transcript_item(transcript: &mut Vec<TranscriptItem>, mut item: TranscriptItem) -> usize {
    let id = transcript_item_id(&item).to_owned();
    if let Some(idx) = transcript
        .iter()
        .rposition(|entry| transcript_item_id(entry) == id)
    {
        match (&transcript[idx], &mut item) {
            (
                TranscriptItem::User {
                    timestamp_ms: prev_ts,
                    ..
                },
                TranscriptItem::User { timestamp_ms, .. },
            ) => {
                if timestamp_ms.is_none() {
                    *timestamp_ms = *prev_ts;
                }
            }
            (
                TranscriptItem::Assistant {
                    timestamp_ms: prev_ts,
                    duration_ms: prev_dur,
                    ..
                },
                TranscriptItem::Assistant {
                    timestamp_ms,
                    duration_ms,
                    ..
                },
            ) => {
                if timestamp_ms.is_none() {
                    *timestamp_ms = *prev_ts;
                }
                if duration_ms.is_none() {
                    *duration_ms = *prev_dur;
                }
            }
            _ => {}
        }
        transcript[idx] = item;
        idx
    } else {
        transcript.push(item);
        transcript.len() - 1
    }
}

fn apply_message_updated_to_transcript(
    transcript: &mut Vec<TranscriptItem>,
    snapshot: &AgentSessionSnapshot,
    id: String,
    mut blocks: Vec<AssistantBlock>,
    usage: Option<AgentUsage>,
) -> usize {
    if let Some(item_idx) = transcript
        .iter()
        .rposition(|entry| transcript_item_id(entry) == id)
    {
        if let TranscriptItem::Assistant {
            blocks: existing_blocks,
            usage: existing_usage,
            ..
        } = &mut transcript[item_idx]
        {
            merge_tool_call_progress(existing_blocks, &mut blocks);
            *existing_blocks = blocks;
            if usage.is_some() {
                *existing_usage = usage;
            }
        }
        item_idx
    } else {
        transcript.push(TranscriptItem::Assistant {
            id,
            blocks,
            model: snapshot.model.as_ref().map(|m| m.id.clone()),
            provider: snapshot.model.as_ref().map(|m| m.provider.clone()),
            usage,
            stop_reason: None,
            error_message: None,
            streaming: true,
            timestamp_ms: None,
            duration_ms: None,
        });
        transcript.len() - 1
    }
}

fn update_tool_call_in_transcript(
    transcript: &mut [TranscriptItem],
    tool_call_id: &str,
    mut f: impl FnMut(&mut AssistantBlock),
) -> Option<usize> {
    for (idx, item) in transcript.iter_mut().enumerate().rev() {
        if let TranscriptItem::Assistant { blocks, .. } = item {
            for block in blocks.iter_mut() {
                if let AssistantBlock::ToolCall { id, .. } = block
                    && id == tool_call_id
                {
                    f(block);
                    return Some(idx);
                }
            }
        }
    }
    None
}

fn tool_call_repo_paths_in_transcript(
    transcript: &[TranscriptItem],
    tool_call_id: &str,
) -> Vec<String> {
    for item in transcript.iter().rev() {
        if let TranscriptItem::Assistant { blocks, .. } = item {
            for block in blocks {
                if let AssistantBlock::ToolCall { id, repo_paths, .. } = block
                    && id == tool_call_id
                {
                    return repo_paths.clone();
                }
            }
        }
    }
    Vec::new()
}

fn is_file_modifying_tool(tool_name: &str) -> bool {
    let lower = tool_name.to_ascii_lowercase();
    matches!(lower.as_str(), "edit" | "write" | "bash")
        || ["edit", "write", "delete", "move", "execute", "bash"]
            .iter()
            .any(|kw| lower.contains(kw))
}

fn should_rescan_after_tool(tool_name: &str) -> bool {
    let lower = tool_name.to_ascii_lowercase();
    lower.contains("bash")
        || lower.contains("write")
        || lower.contains("delete")
        || lower.contains("move")
        || lower.contains("execute")
}

#[allow(clippy::too_many_arguments)]
fn reconcile_model_rollback(
    rollbacks: &mut PendingPrefRollbacks,
    model: Option<&AgentModelInfo>,
) -> Option<PrefRestoreOp> {
    let (profile_id, prev_provider, prev_model_id, attempted_provider, attempted_model_id) =
        rollbacks.model.take()?;
    let matches_attempted = model.is_some_and(|m| {
        m.id == attempted_model_id
            && (attempted_provider.is_empty() || m.provider == attempted_provider)
    });
    let restore = if !matches_attempted && rollbacks.error_seen {
        Some(PrefRestoreOp::Model {
            profile_id,
            provider: prev_provider,
            model_id: prev_model_id,
        })
    } else if !matches_attempted {
        rollbacks.model = Some((
            profile_id,
            prev_provider,
            prev_model_id,
            attempted_provider,
            attempted_model_id,
        ));
        None
    } else {
        None
    };
    rollbacks.clear_error_if_empty();
    restore
}

fn reconcile_thinking_rollback(
    rollbacks: &mut PendingPrefRollbacks,
    level: Option<&str>,
) -> Option<PrefRestoreOp> {
    let (profile_id, prev_level, attempted_level) = rollbacks.thinking_level.take()?;
    let matches_attempted = level == Some(attempted_level.as_str());
    let restore = if !matches_attempted && rollbacks.error_seen {
        Some(PrefRestoreOp::ThinkingLevel {
            profile_id,
            level: prev_level,
        })
    } else if !matches_attempted {
        rollbacks.thinking_level = Some((profile_id, prev_level, attempted_level));
        None
    } else {
        None
    };
    rollbacks.clear_error_if_empty();
    restore
}

fn reconcile_mode_rollback(
    rollbacks: &mut PendingPrefRollbacks,
    mode_id: Option<&str>,
) -> Option<PrefRestoreOp> {
    let (profile_id, prev_mode_id, attempted_mode_id) = rollbacks.mode_id.take()?;
    let matches_attempted = mode_id == Some(attempted_mode_id.as_str());
    let restore = if !matches_attempted && rollbacks.error_seen {
        Some(PrefRestoreOp::ModeId {
            profile_id,
            mode_id: prev_mode_id,
        })
    } else if !matches_attempted {
        rollbacks.mode_id = Some((profile_id, prev_mode_id, attempted_mode_id));
        None
    } else {
        None
    };
    rollbacks.clear_error_if_empty();
    restore
}

fn reconcile_config_rollbacks(
    rollbacks: &mut PendingPrefRollbacks,
    options: &[AgentConfigOption],
) -> Vec<PrefRestoreOp> {
    if rollbacks.config_options.is_empty() {
        return Vec::new();
    }
    let mut restores = Vec::new();
    let error_seen = rollbacks.error_seen;
    rollbacks
        .config_options
        .retain(|config_id, (profile_id, prev_value, attempted_value)| {
            let current = options
                .iter()
                .find(|opt| opt.id == *config_id)
                .map(|opt| opt.current_value.as_str());
            if current == Some(attempted_value.as_str()) {
                return false;
            }
            if error_seen {
                restores.push(PrefRestoreOp::ConfigOption {
                    profile_id: profile_id.clone(),
                    config_id: config_id.clone(),
                    value: prev_value.clone(),
                });
                return false;
            }
            true
        });
    rollbacks.clear_error_if_empty();
    restores
}

#[allow(clippy::too_many_arguments)]
fn apply_saved_preferences_with_mask(
    prefs: &AgentProfilePreferences,
    handle: &AgentSessionHandle,
    capabilities: &AgentCapabilities,
    snapshot: &AgentSessionSnapshot,
    models: &[AgentModelInfo],
    thinking_levels: &[String],
    thinking_level_choices: &[AgentConfigChoice],
    modes: &[AgentModeInfo],
    current_mode_id: Option<&str>,
    config_options: &[AgentConfigOption],
    applied_prefs_mask: &mut u8,
    pref_model_in_flight: &mut bool,
) {
    if (*applied_prefs_mask & PREF_MODEL) == 0
        && capabilities.supports_model_selection
        && !models.is_empty()
    {
        if let Some(pref_model_id) = prefs.model_id.as_deref() {
            let pref_provider = prefs.model_provider.as_deref().unwrap_or("");
            let valid = models
                .iter()
                .find(|m| m.id == pref_model_id && m.provider == pref_provider)
                .or_else(|| {
                    models.iter().find(|m| {
                        m.id == pref_model_id && (pref_provider.is_empty() || m.provider.is_empty())
                    })
                });
            if let Some(target) = valid {
                let matches_current = snapshot
                    .model
                    .as_ref()
                    .is_some_and(|cur| cur.id == target.id && cur.provider == target.provider);
                if !matches_current {
                    if handle
                        .driver
                        .send(AgentCommand::SetModel {
                            provider: target.provider.clone(),
                            model_id: target.id.clone(),
                        })
                        .is_ok()
                    {
                        *pref_model_in_flight = true;
                    }
                }
            }
        }
        *applied_prefs_mask |= PREF_MODEL;
    }

    let model_pending = *pref_model_in_flight;

    if (*applied_prefs_mask & PREF_THINKING) == 0
        && capabilities.supports_thinking_level
        && (!thinking_levels.is_empty() || !thinking_level_choices.is_empty())
    {
        if let Some(pref_level) = prefs.thinking_level.as_deref() {
            let valid = thinking_levels.iter().any(|level| level == pref_level)
                || thinking_level_choices
                    .iter()
                    .any(|choice| choice.value == pref_level);
            if valid && snapshot.thinking_level.as_deref() != Some(pref_level) {
                _ = handle.driver.send(AgentCommand::SetThinkingLevel {
                    level: pref_level.to_owned(),
                });
                *applied_prefs_mask |= PREF_THINKING;
            } else if !model_pending {
                *applied_prefs_mask |= PREF_THINKING;
            }
        } else {
            *applied_prefs_mask |= PREF_THINKING;
        }
    }

    if (*applied_prefs_mask & PREF_MODE) == 0 && !modes.is_empty() {
        if let Some(pref_mode) = prefs.mode_id.as_deref()
            && modes.iter().any(|mode| mode.id == pref_mode)
            && current_mode_id != Some(pref_mode)
        {
            _ = handle.driver.send(AgentCommand::SetMode {
                mode_id: pref_mode.to_owned(),
            });
        }
        *applied_prefs_mask |= PREF_MODE;
    }

    if (*applied_prefs_mask & PREF_CONFIG) == 0 && !config_options.is_empty() {
        let mut dispatched_all = true;
        for (config_id, pref_value) in &prefs.config_options {
            if let Some(opt) = config_options.iter().find(|opt| &opt.id == config_id)
                && opt.options.iter().any(|choice| &choice.value == pref_value)
                && &opt.current_value != pref_value
            {
                _ = handle.driver.send(AgentCommand::SetConfigOption {
                    config_id: config_id.clone(),
                    value: pref_value.clone(),
                });
            } else {
                dispatched_all = false;
            }
        }
        if !model_pending || prefs.config_options.is_empty() || dispatched_all {
            *applied_prefs_mask |= PREF_CONFIG;
        }
    }
}

pub(super) fn interaction_request_id(req: &InteractionRequest) -> &str {
    match req {
        InteractionRequest::Select { id, .. }
        | InteractionRequest::Confirm { id, .. }
        | InteractionRequest::Input { id, .. }
        | InteractionRequest::Editor { id, .. }
        | InteractionRequest::Permission { id, .. }
        | InteractionRequest::Form { id, .. } => id,
    }
}

fn interaction_request_timeout_ms(req: &InteractionRequest) -> Option<u64> {
    match req {
        InteractionRequest::Select { timeout_ms, .. }
        | InteractionRequest::Confirm { timeout_ms, .. }
        | InteractionRequest::Input { timeout_ms, .. }
        | InteractionRequest::Editor { timeout_ms, .. } => *timeout_ms,
        InteractionRequest::Permission { .. } | InteractionRequest::Form { .. } => None,
    }
}

fn current_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn set_interaction_request_timeout(req: &mut InteractionRequest, next: Option<u64>) {
    match req {
        InteractionRequest::Select { timeout_ms, .. }
        | InteractionRequest::Confirm { timeout_ms, .. }
        | InteractionRequest::Input { timeout_ms, .. }
        | InteractionRequest::Editor { timeout_ms, .. } => *timeout_ms = next,
        InteractionRequest::Permission { .. } | InteractionRequest::Form { .. } => {}
    }
}

fn format_number_bound(value: f64) -> String {
    if value.is_finite()
        && value.fract() == 0.0
        && (-9_007_199_254_740_992.0..=9_007_199_254_740_992.0).contains(&value)
    {
        format!("{}", value as i64)
    } else {
        value.to_string()
    }
}

fn format_number_default(value: f64, integer: bool) -> String {
    if integer
        && value.is_finite()
        && (-9_007_199_254_740_992.0..=9_007_199_254_740_992.0).contains(&value)
    {
        format!("{}", value.trunc() as i64)
    } else {
        format_number_bound(value)
    }
}

fn validate_and_collect_form_field(
    field: &FormField,
    form: &AgentInteractionFormState,
    cx: &App,
) -> std::result::Result<Option<serde_json::Value>, String> {
    match &field.kind {
        FormFieldKind::SingleSelect { .. } => {
            if let Some(value) = form.single_select.get(&field.name) {
                Ok(Some(serde_json::Value::String(value.clone())))
            } else if field.required {
                Err(t!("agent.interaction_field_required", field = &field.title).into_owned())
            } else {
                Ok(None)
            }
        }
        FormFieldKind::MultiSelect {
            options,
            min_items,
            max_items,
            ..
        } => {
            let selected: Vec<serde_json::Value> = form
                .multi_select
                .get(&field.name)
                .map(|set| {
                    options
                        .iter()
                        .filter(|opt| set.contains(&opt.value))
                        .map(|opt| serde_json::Value::String(opt.value.clone()))
                        .collect()
                })
                .unwrap_or_default();

            if field.required && selected.is_empty() {
                return Err(
                    t!("agent.interaction_field_required", field = &field.title).into_owned()
                );
            }
            if let Some(min) = *min_items
                && (!selected.is_empty() || field.required)
                && selected.len() < min
            {
                return Err(t!(
                    "agent.interaction_min_items",
                    field = &field.title,
                    min = min
                )
                .into_owned());
            }
            if let Some(max) = *max_items
                && selected.len() > max
            {
                return Err(t!(
                    "agent.interaction_max_items",
                    field = &field.title,
                    max = max
                )
                .into_owned());
            }
            if !selected.is_empty() || *min_items == Some(0) {
                Ok(Some(serde_json::Value::Array(selected)))
            } else {
                Ok(None)
            }
        }
        FormFieldKind::Text {
            min_length,
            max_length,
            format,
            ..
        } => {
            let raw = form
                .text_inputs
                .get(&field.name)
                .map(|input| input.read(cx).value().to_string())
                .unwrap_or_default();
            if field.required && raw.trim().is_empty() {
                return Err(
                    t!("agent.interaction_field_required", field = &field.title).into_owned()
                );
            }
            if raw.is_empty() {
                return Ok(None);
            }
            let char_len = raw.chars().count();
            if let Some(min) = *min_length
                && char_len < min
            {
                return Err(t!(
                    "agent.interaction_min_length",
                    field = &field.title,
                    min = min
                )
                .into_owned());
            }
            if let Some(max) = *max_length
                && char_len > max
            {
                return Err(t!(
                    "agent.interaction_max_length",
                    field = &field.title,
                    max = max
                )
                .into_owned());
            }
            if let Some(fmt) = format.as_deref() {
                let valid = match fmt {
                    "email" => raw.trim().split_once('@').is_some_and(|(local, domain)| {
                        !local.is_empty() && !domain.is_empty() && !domain.contains('@')
                    }),
                    "uri" => raw
                        .trim()
                        .split_once("://")
                        .is_some_and(|(scheme, rest)| !scheme.is_empty() && !rest.is_empty()),
                    _ => true,
                };
                if !valid {
                    return Err(t!(
                        "agent.interaction_invalid_format",
                        field = &field.title,
                        format = fmt
                    )
                    .into_owned());
                }
            }
            Ok(Some(serde_json::Value::String(raw)))
        }
        FormFieldKind::Number {
            integer,
            minimum,
            maximum,
            ..
        } => {
            let raw = form
                .text_inputs
                .get(&field.name)
                .map(|input| input.read(cx).value().to_string())
                .unwrap_or_default();
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                if field.required {
                    return Err(
                        t!("agent.interaction_field_required", field = &field.title).into_owned()
                    );
                }
                return Ok(None);
            }
            if *integer {
                let Ok(val) = trimmed.parse::<i64>() else {
                    return Err(
                        t!("agent.interaction_invalid_integer", field = &field.title).into_owned(),
                    );
                };
                let val_f = val as f64;
                if let Some(min) = *minimum
                    && val_f < min
                {
                    return Err(t!(
                        "agent.interaction_min_value",
                        field = &field.title,
                        min = format_number_bound(min)
                    )
                    .into_owned());
                }
                if let Some(max) = *maximum
                    && val_f > max
                {
                    return Err(t!(
                        "agent.interaction_max_value",
                        field = &field.title,
                        max = format_number_bound(max)
                    )
                    .into_owned());
                }
                Ok(Some(serde_json::Value::Number(val.into())))
            } else {
                let Ok(val) = trimmed.parse::<f64>() else {
                    return Err(
                        t!("agent.interaction_invalid_number", field = &field.title).into_owned()
                    );
                };
                let Some(num) = serde_json::Number::from_f64(val) else {
                    return Err(
                        t!("agent.interaction_invalid_number", field = &field.title).into_owned()
                    );
                };
                if let Some(min) = *minimum
                    && val < min
                {
                    return Err(t!(
                        "agent.interaction_min_value",
                        field = &field.title,
                        min = format_number_bound(min)
                    )
                    .into_owned());
                }
                if let Some(max) = *maximum
                    && val > max
                {
                    return Err(t!(
                        "agent.interaction_max_value",
                        field = &field.title,
                        max = format_number_bound(max)
                    )
                    .into_owned());
                }
                Ok(Some(serde_json::Value::Number(num)))
            }
        }
        FormFieldKind::Boolean { .. } => {
            let checked = form.booleans.get(&field.name).copied().unwrap_or(false);
            Ok(Some(serde_json::Value::Bool(checked)))
        }
    }
}

mod composer;
mod sessions;
mod thread;
mod transcript_view;

#[cfg(test)]
mod tests;

use std::{
    cell::Cell,
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    InteractiveElementExt as _, StyledExt, WindowExt as _, h_flex,
    input::{InputEvent, InputState, RopeExt as _, TextareaState},
    v_flex,
};
use gpui_kit_assets::IconName;
use rust_i18n::t;

use crate::{
    agent::{
        AgentEndpoint, AgentLaunch, AgentProbeResult, AgentProfile, AgentProtocol,
        AgentSessionHandle, AgentSessionSummary, ProjectAgentHub,
        protocol::{
            AgentCapabilities, AgentCommand, AgentCommandInfo, AgentConfigOption, AgentEvent,
            AgentModeInfo, AgentModelInfo, AgentPlanEntry, AgentRunState, AgentSessionSnapshot,
            AgentUsage, AssistantBlock, DeliveryMode, ExtensionWidget, ForkMessage,
            InteractionRequest, InteractionResponse, NotifyLevel, ToolCallStatus, TranscriptItem,
        },
    },
    session::{RightInspectorLayout, RightInspectorTab},
};

use super::{
    FileOpen, Palette, SourcePosition, Workspace, WorkspaceView, file_name, flash_editor_range,
    pane_resize_handle, toast,
};
use transcript_view::{AgentTranscriptView, TRANSCRIPT_OVERDRAW};

gpui::actions!(
    workspace,
    [
        ToggleAgentPanel,
        NewAgentSession,
        FocusAgentComposer,
        SendSelectionToAgent,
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

/// Context attachment chip staged in the Agent composer.
#[derive(Clone, Debug, PartialEq, Eq)]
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
}

impl ContextAttachment {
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
        }
    }

    pub(crate) fn path(&self) -> &str {
        match self {
            Self::File { path } | Self::Selection { path, .. } | Self::LeanGoal { path, .. } => {
                path
            }
        }
    }

    pub(crate) fn line(&self) -> Option<u32> {
        match self {
            Self::File { .. } => None,
            Self::Selection { start_line, .. } => Some(*start_line),
            Self::LeanGoal { line, .. } => Some(*line),
        }
    }

    fn format_for_prompt(&self) -> String {
        match self {
            Self::File { path } => format!("[Context File: {path}]"),
            Self::Selection {
                path,
                start_line,
                end_line,
                text,
            } => format!("[Context Selection: {path}:{start_line}-{end_line}]\n```\n{text}\n```"),
            Self::LeanGoal {
                path,
                line,
                state_text,
            } => format!("[Context Lean Goal: {path}:{line}]\n```lean-goal\n{state_text}\n```"),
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

/// Deferred message edit state (forks immediately into composer, deletes old session only on submit).
#[derive(Clone, Debug)]
pub(crate) struct PendingMessageEdit {
    pub(crate) original_session_file: Option<PathBuf>,
    pub(crate) original_session_name: Option<String>,
    pub(crate) temp_fork_files: Vec<PathBuf>,
    pub(crate) previous_draft: String,
    pub(crate) previous_attachments: Vec<ContextAttachment>,
    pub(crate) awaiting_fork: bool,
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
    pub(crate) local_queued_prompts: Vec<String>,
    pub(crate) usage: Option<AgentUsage>,
    pub(crate) fork_messages: Vec<ForkMessage>,
    pub(crate) pending_interaction: Option<InteractionRequest>,
    pub(crate) interaction_input: Option<Entity<InputState>>,
    pub(crate) interaction_focus: FocusHandle,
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
    pub(crate) probed_project_key: Option<PathBuf>,
    pub(crate) probed_remote: Option<bool>,

    pub(crate) sessions: Vec<AgentSessionSummary>,
    pub(crate) sessions_loading: bool,
    pub(crate) sessions_loading_more: bool,
    pub(crate) sessions_next_cursor: Option<String>,
    pub(crate) sessions_show_all_projects: bool,
    pub(crate) sessions_last_fetched: Option<Instant>,
    pub(crate) sessions_error: Option<String>,
    pub(crate) picker_worktree_count: usize,
    pub(crate) picker_worktree_roots: Vec<(PathBuf, Option<String>, bool)>,
    pub(crate) session_picker_open: bool,
    pub(crate) session_picker_selected: usize,
    pub(crate) session_picker_scroll: ScrollHandle,
    pub(crate) session_filter: Entity<InputState>,

    pub(crate) composer_input: Entity<TextareaState>,
    pub(crate) attachments: Vec<ContextAttachment>,
    pub(crate) pending_edit: Option<PendingMessageEdit>,
    pub(crate) completion: Option<ComposerCompletionState>,
    pub(crate) completion_scroll: ScrollHandle,
    pub(crate) interaction_selected: usize,

    pub(crate) tool_repo_paths: HashMap<String, Vec<String>>,
    pub(crate) transcript_view: Entity<AgentTranscriptView>,
    pub(crate) repo_files_cache: Vec<String>,
    pub(crate) repo_files_project_key: Option<PathBuf>,
    pub(crate) pending_deeplink: Option<(Option<String>, Option<String>)>,

    pub(crate) width_drag: Option<f32>,
    pub(crate) lean_split_drag: Option<f32>,
    pub(crate) pending_flash: Option<(PathBuf, u32)>,
    pub(crate) previous_focus: Option<FocusHandle>,

    event_task: Task<()>,
    probe_task: Task<()>,
    sessions_task: Task<()>,
    worktree_roots_task: Task<()>,
    repo_files_task: Task<()>,
    skills_task: Task<()>,
    _subscriptions: Vec<Subscription>,
    #[cfg(test)]
    pub(crate) test_sessions_env: Option<HashMap<std::ffi::OsString, std::ffi::OsString>>,
}

impl AgentPanelState {
    pub(in crate::workspace) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let session_filter =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("agent.search_sessions")));
        let session_rename_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("agent.rename_placeholder")));
        let composer_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 6)
                .submit_on_enter(true)
                .placeholder(t!("agent.composer_placeholder"))
        });

        let filter_sub = cx.subscribe(&session_filter, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.agent_panel.session_picker_selected = 0;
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
                    this.update_composer_completion(cx);
                    cx.notify();
                }
                InputEvent::PressEnter { shift, .. } => {
                    if !*shift {
                        let delivery = if this.agent_panel.is_streaming_or_active() {
                            DeliveryMode::Steer
                        } else {
                            DeliveryMode::Normal
                        };
                        this.send_agent_prompt(delivery, window, cx);
                    }
                }
                _ => {}
            },
        );

        let transcript_list = ListState::new(0, ListAlignment::Top, TRANSCRIPT_OVERDRAW)
            .with_width_independent_heights();
        let workspace_weak = cx.weak_entity();
        let transcript_view =
            cx.new(|cx| AgentTranscriptView::new(workspace_weak, transcript_list, cx));

        Self {
            hub: ProjectAgentHub::new(),
            active_handle: None,
            run_state: AgentRunState::Idle,
            capabilities: AgentCapabilities::default(),
            snapshot: AgentSessionSnapshot::default(),
            models: Vec::new(),
            thinking_levels: Vec::new(),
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
            usage: None,
            fork_messages: Vec::new(),
            pending_interaction: None,
            interaction_input: None,
            interaction_focus: cx.focus_handle(),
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
            probed_project_key: None,
            probed_remote: None,
            sessions: Vec::new(),
            sessions_loading: false,
            sessions_loading_more: false,
            sessions_next_cursor: None,
            sessions_show_all_projects: false,
            sessions_last_fetched: None,
            sessions_error: None,
            picker_worktree_count: 1,
            picker_worktree_roots: Vec::new(),
            session_picker_open: false,
            session_picker_selected: 0,
            session_picker_scroll: ScrollHandle::new(),
            session_filter,
            composer_input,
            attachments: Vec::new(),
            pending_edit: None,
            completion: None,
            completion_scroll: ScrollHandle::new(),
            interaction_selected: 0,
            tool_repo_paths: HashMap::new(),
            transcript_view,
            repo_files_cache: Vec::new(),
            repo_files_project_key: None,
            pending_deeplink: None,
            width_drag: None,
            lean_split_drag: None,
            pending_flash: None,
            previous_focus: None,
            event_task: Task::ready(()),
            probe_task: Task::ready(()),
            sessions_task: Task::ready(()),
            worktree_roots_task: Task::ready(()),
            repo_files_task: Task::ready(()),
            skills_task: Task::ready(()),
            _subscriptions: vec![filter_sub, rename_sub, composer_sub],
            #[cfg(test)]
            test_sessions_env: None,
        }
    }

    pub(crate) fn is_streaming_or_active(&self) -> bool {
        self.snapshot.is_streaming
            || matches!(
                self.run_state,
                AgentRunState::Streaming
                    | AgentRunState::Compacting
                    | AgentRunState::Retrying { .. }
            )
    }

    pub(crate) fn needs_attention(&self) -> bool {
        self.pending_interaction.is_some() || matches!(self.run_state, AgentRunState::Failed(_))
    }

    fn reset_session_view_state(&mut self, cx: &mut Context<Workspace>) {
        self.run_state = AgentRunState::Idle;
        self.capabilities = AgentCapabilities::default();
        self.snapshot = AgentSessionSnapshot::default();
        self.models.clear();
        self.thinking_levels.clear();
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
        self.usage = None;
        self.fork_messages.clear();
        self.pending_interaction = None;
        self.interaction_input = None;
        self.extension_statuses.clear();
        self.extension_widgets.clear();
        self.last_error = None;
        self.title_override = None;
        self.renaming_session = false;
        self.session_loading = false;
        self.pending_edit = None;
        self.completion = None;
        self.tool_repo_paths.clear();
        self.interaction_selected = 0;
        self.transcript_view.update(cx, |view, cx| {
            view.set_streaming(false, cx);
            view.reset_all(&[], None, cx);
        });
    }

    pub(crate) fn request_scroll_to_bottom(&self, force: bool, cx: &mut Context<Workspace>) {
        if force {
            self.transcript_view
                .update(cx, |view, cx| view.scroll_to_bottom(cx));
        }
    }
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

    pub(in crate::workspace) fn active_agent_profile(&self) -> AgentProfile {
        let settings = &self.config.current().agent;
        self.session
            .agent_profile
            .as_deref()
            .and_then(|id| settings.profile(id))
            .unwrap_or_else(|| settings.default_profile())
    }

    pub(in crate::workspace) fn agent_panel_focused(&self, window: &Window, cx: &App) -> bool {
        self.agent_panel_open()
            && (self
                .agent_panel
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
                    .session_rename_input
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
                || self.agent_panel.interaction_focus.is_focused(window)
                || self
                    .agent_panel
                    .interaction_input
                    .as_ref()
                    .is_some_and(|input| input.read(cx).focus_handle(cx).is_focused(window)))
    }

    pub(in crate::workspace) fn agent_panel_composing(&self, cx: &App) -> bool {
        self.agent_panel.composer_input.read(cx).is_composing()
            || self.agent_panel.session_filter.read(cx).is_composing()
            || self
                .agent_panel
                .session_rename_input
                .read(cx)
                .is_composing()
            || self
                .agent_panel
                .interaction_input
                .as_ref()
                .is_some_and(|input| input.read(cx).is_composing())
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
        let was_other_view = self.view != WorkspaceView::Editor;
        if was_other_view {
            self.switch_view(WorkspaceView::Editor, window, cx);
        }
        if was_other_view && self.agent_panel_open() {
            if self.session.agent_lean_layout == Some(RightInspectorLayout::Tabbed) {
                self.session.agent_lean_active_tab = Some(RightInspectorTab::Agent);
                self.window_session.session_revision += 1;
            }
            self.ensure_agent_started(window, cx);
            self.focus_agent_composer(window, cx);
            cx.notify();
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
            self.focus_agent_composer(window, cx);
        } else {
            let should_restore_focus =
                self.agent_panel_focused(window, cx) || window.focused(cx).is_none();
            let previous = self.agent_panel.previous_focus.take();
            self.session.agent_open = Some(false);
            self.window_session.session_revision += 1;
            self.agent_panel.session_picker_open = false;
            self.agent_panel.completion = None;
            self.agent_panel.renaming_session = false;
            if should_restore_focus {
                self.focus_workspace_content(previous, window, cx);
            }
        }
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
        if self.view != WorkspaceView::Editor {
            self.switch_view(WorkspaceView::Editor, window, cx);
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
        self.focus_agent_composer(window, cx);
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

    pub(in crate::workspace) fn attach_active_selection_to_agent(
        &mut self,
        open_and_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.active_file() else {
            return;
        };
        let path = self.agent_display_path(&file.path);
        let editor = file.editor.read(cx);
        let range = editor.selected_range();
        if range.is_empty() {
            return;
        }
        let text = editor.text();
        let selected_text = text.slice(range.start..range.end).to_string();
        let start_pos = text.offset_to_position(range.start);
        let end_pos = text.offset_to_position(range.end);
        let attachment = ContextAttachment::Selection {
            path,
            start_line: start_pos.line + 1,
            end_line: end_pos.line + 1,
            text: selected_text,
        };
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
        self.active_file()
            .is_some_and(|file| !file.editor.read(cx).selected_range().is_empty())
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
            self.agent_panel.repo_files_task = Task::ready(());
            self.agent_panel.skills_task = Task::ready(());
            self.agent_panel.active_handle = None;
            self.agent_panel.reset_session_view_state(cx);
            self.agent_panel.probes.clear();
            self.agent_panel.sessions.clear();
            self.agent_panel.sessions_next_cursor = None;
            self.agent_panel.sessions_loading_more = false;
            self.agent_panel.sessions_last_fetched = None;
            self.agent_panel.picker_worktree_roots.clear();
            self.agent_panel.repo_files_cache.clear();
            self.agent_panel.repo_files_project_key = None;
            self.agent_panel.local_skills.clear();
            self.agent_panel.skills_project_key = None;
            self.agent_panel.probed_project_key = None;
            self.agent_panel.probed_remote = None;
            self.agent_panel.remote_unsupported = false;
            self.agent_panel.remote_disconnected = false;
            let default_langs =
                crate::language::resources::LanguageResources::installed().code_languages();
            self.agent_panel.transcript_view.update(cx, |view, cx| {
                view.set_code_languages(default_langs, cx);
            });
            return;
        };

        let code_languages = repo.language_resources().code_languages();
        self.agent_panel.transcript_view.update(cx, |view, cx| {
            view.set_code_languages(code_languages, cx);
        });

        let project_key = ProjectAgentHub::project_key(&repo);
        let same_project = previous_common_dir == Some(project_key.as_path());
        let is_remote = repo.ssh.is_some();

        if !same_project || self.agent_panel.probed_remote != Some(is_remote) {
            self.agent_panel.event_task = Task::ready(());
            self.agent_panel.probe_task = Task::ready(());
            self.agent_panel.sessions_task = Task::ready(());
            self.agent_panel.worktree_roots_task = Task::ready(());
            self.agent_panel.repo_files_task = Task::ready(());
            self.agent_panel.skills_task = Task::ready(());
            self.agent_panel.active_handle = None;
            self.agent_panel.reset_session_view_state(cx);
            self.agent_panel.probes.clear();
            self.agent_panel.probe_error = None;
            self.agent_panel.sessions.clear();
            self.agent_panel.sessions_next_cursor = None;
            self.agent_panel.sessions_loading_more = false;
            self.agent_panel.sessions_last_fetched = None;
            self.agent_panel.picker_worktree_roots.clear();
            self.agent_panel.sessions_error = None;
            self.agent_panel.repo_files_cache.clear();
            self.agent_panel.repo_files_project_key = None;
            self.agent_panel.local_skills.clear();
            self.agent_panel.skills_project_key = None;
            self.agent_panel.probed_project_key = None;
            self.agent_panel.probed_remote = None;
        }

        if let Some(ssh) = &repo.ssh {
            self.agent_panel.remote_unsupported = !ssh.supports_agent();
            self.agent_panel.remote_disconnected = ssh.failure().is_some();
        } else {
            self.agent_panel.remote_unsupported = false;
            self.agent_panel.remote_disconnected = false;
        }

        if same_project {
            // Reattach to existing hub session if it exists for this project.
            if let Some(handle) = self
                .agent_panel
                .hub
                .sessions_for_project(&project_key)
                .into_iter()
                .last()
            {
                let same_handle = self
                    .agent_panel
                    .active_handle
                    .as_ref()
                    .is_some_and(|current| current.id == handle.id);
                if !same_handle {
                    self.attach_agent_handle(handle, window, cx);
                }
            }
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

        if self.agent_panel.active_handle.is_none()
            && let Some(existing) = self
                .agent_panel
                .hub
                .sessions_for_project(&project_key)
                .into_iter()
                .last()
        {
            self.attach_agent_handle(existing, window, cx);
        }

        if needs_probe && !self.agent_panel.probing {
            self.refresh_agent_probes(window, cx);
        }
        if self.agent_panel.active_handle.is_none() {
            let active_profile = self.active_agent_profile();
            let can_fast_start = !is_remote
                && crate::agent::discovery::resolve_executable(
                    &active_profile.command,
                    None,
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
            }
        }

        if self.agent_panel.sessions.is_empty() && !self.agent_panel.sessions_loading {
            self.refresh_agent_sessions(window, cx);
        }

        if self.agent_panel.repo_files_project_key.as_deref() != Some(repo.root.as_path()) {
            self.refresh_agent_repo_files(window, cx);
        }

        if self.agent_panel.skills_project_key.as_deref() != Some(repo.root.as_path()) {
            self.refresh_agent_local_skills(window, cx);
        }
    }

    pub(in crate::workspace) fn refresh_agent_repo_files(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.repository.clone() else {
            return;
        };
        let root_key = repo.root.clone();
        self.agent_panel.repo_files_project_key = Some(root_key.clone());
        self.agent_panel.repo_files_task = cx.spawn_in(window, async move |workspace, cx| {
            let paths = cx
                .background_spawn(async move {
                    let mut list = Vec::new();
                    if let Ok(snapshot) = repo.complete_tree() {
                        for entries in snapshot.children.values() {
                            for entry in entries {
                                if !entry.directory {
                                    list.push(entry.path.to_string_lossy().into_owned());
                                }
                            }
                        }
                    }
                    list
                })
                .await;
            _ = workspace.update(cx, |this, cx| {
                if this.repository.as_ref().is_some_and(|r| r.root == root_key) {
                    this.agent_panel.repo_files_cache = paths;
                    cx.notify();
                }
            });
        });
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
        let profiles = self.config.current().agent.effective_profiles();
        let project_key = ProjectAgentHub::project_key(&repo);
        let is_remote = repo.ssh.is_some();

        self.agent_panel.probing = true;
        self.agent_panel.probe_error = None;
        self.agent_panel.probe_task = cx.spawn_in(window, async move |workspace, cx| {
            let result = cx
                .background_spawn(async move { endpoint.probe_profiles(&profiles) })
                .await;
            _ = workspace.update_in(cx, |this, window, cx| {
                this.agent_panel.probing = false;
                this.agent_panel.probed_project_key = Some(project_key);
                this.agent_panel.probed_remote = Some(is_remote);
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
            if let Some(handle) = &self.agent_panel.active_handle {
                match handle.driver.send(AgentCommand::ListSessions) {
                    Ok(()) => {
                        self.agent_panel.sessions_loading = true;
                        self.agent_panel.sessions_error = None;
                    }
                    Err(error) => {
                        self.agent_panel.sessions_loading = false;
                        self.agent_panel.sessions_error = Some(error.to_string());
                    }
                }
            } else {
                self.agent_panel.sessions_loading = false;
                self.agent_panel.sessions_error = None;
            }
            return;
        }
        let endpoint = AgentEndpoint::from_repository(&repo);
        #[cfg(test)]
        let test_sessions_env = self.agent_panel.test_sessions_env.clone();
        self.agent_panel.sessions_loading = true;
        self.agent_panel.sessions_error = None;
        self.agent_panel.sessions_task = cx.spawn_in(window, async move |workspace, cx| {
            let result = cx
                .background_spawn(async move {
                    let (roots, worktree_count) = collect_worktree_roots(&repo);
                    #[cfg(test)]
                    if let (AgentEndpoint::Local, Some(env)) = (&endpoint, &test_sessions_env) {
                        let sessions = crate::agent::discovery::list_pi_sessions(&roots, Some(env));
                        return Ok::<_, anyhow::Error>((sessions, roots, worktree_count));
                    }
                    let sessions = endpoint.list_sessions(&roots)?;
                    Ok::<_, anyhow::Error>((sessions, roots, worktree_count))
                })
                .await;
            _ = workspace.update(cx, |this, cx| {
                this.agent_panel.sessions_loading = false;
                this.agent_panel.sessions_loading_more = false;
                match result {
                    Ok((sessions, roots, worktree_count)) => {
                        this.agent_panel.sessions = sessions;
                        this.agent_panel.sessions_next_cursor = None;
                        this.agent_panel.sessions_last_fetched = Some(Instant::now());
                        this.agent_panel.picker_worktree_roots = roots;
                        this.agent_panel.picker_worktree_count = worktree_count;
                        this.agent_panel.sessions_error = None;
                    }
                    Err(error) => {
                        this.agent_panel.sessions_error = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        });
    }

    pub(in crate::workspace) fn spawn_agent_session(
        &mut self,
        session_path: Option<PathBuf>,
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

        if let Some(old) = self.agent_panel.active_handle.take() {
            self.agent_panel.event_task = Task::ready(());
            _ = old.driver.send(AgentCommand::Shutdown);
            self.agent_panel.hub.remove(old.id);
        }

        self.agent_panel.reset_session_view_state(cx);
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
                let Ok(should_continue) = workspace.update_in(cx, |this, window, cx| {
                    if this
                        .agent_panel
                        .active_handle
                        .as_ref()
                        .is_none_or(|active| active.id != handle_id)
                    {
                        return false;
                    }
                    this.apply_agent_event(event, window, cx);
                    true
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
        self.discard_pending_edit_preserving_original(None, window, cx);
        if let Some(handle) = self.agent_panel.active_handle.clone()
            && handle.driver.capabilities().supports_session_switching
            && !matches!(
                self.agent_panel.run_state,
                AgentRunState::Closed | AgentRunState::Failed(_)
            )
        {
            self.agent_panel.reset_session_view_state(cx);
            self.agent_panel.capabilities = handle.driver.capabilities();
            self.agent_panel.run_state = AgentRunState::Starting;
            self.session.agent_session_path = None;
            self.window_session.session_revision += 1;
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
        self.refresh_agent_sessions(window, cx);
        self.focus_agent_composer(window, cx);
    }

    pub(in crate::workspace) fn set_agent_session_picker_open(
        &mut self,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_panel.session_picker_open = open;
        if open {
            self.agent_panel.session_picker_selected = 0;
            self.agent_panel.completion = None;
            self.refresh_agent_sessions(window, cx);
            self.agent_panel.session_filter.update(cx, |state, cx| {
                state.focus(window, cx);
            });
        }
        cx.notify();
    }

    pub(in crate::workspace) fn load_more_agent_sessions(&mut self, cx: &mut Context<Self>) {
        if self.agent_panel.sessions_loading_more {
            return;
        }
        let Some(cursor) = self.agent_panel.sessions_next_cursor.clone() else {
            return;
        };
        let Some(handle) = &self.agent_panel.active_handle else {
            return;
        };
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

    pub(in crate::workspace) fn switch_agent_session(
        &mut self,
        session_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_panel.session_picker_open = false;
        self.discard_pending_edit_preserving_original(Some(&session_path), window, cx);
        if let Some(handle) = self.agent_panel.active_handle.clone()
            && handle.driver.capabilities().supports_session_switching
            && !matches!(
                self.agent_panel.run_state,
                AgentRunState::Closed | AgentRunState::Failed(_)
            )
        {
            self.agent_panel.reset_session_view_state(cx);
            self.agent_panel.capabilities = handle.driver.capabilities();
            self.agent_panel.run_state = AgentRunState::Starting;
            self.agent_panel.session_loading = true;
            self.session.agent_session_path = Some(session_path.clone());
            self.window_session.session_revision += 1;
            if let Err(error) = handle
                .driver
                .send(AgentCommand::SwitchSession { path: session_path })
            {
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
        if self.session.agent_profile.as_deref() == Some(profile_id.as_str()) {
            return;
        }
        self.discard_pending_edit_preserving_original(None, window, cx);
        self.session.agent_profile = Some(profile_id);
        self.session.agent_session_path = None;
        self.agent_panel.sessions.clear();
        self.agent_panel.sessions_next_cursor = None;
        self.agent_panel.sessions_loading_more = false;
        self.agent_panel.sessions_last_fetched = None;
        self.agent_panel.sessions_error = None;
        self.window_session.session_revision += 1;
        self.spawn_agent_session(None, window, cx);
        cx.notify();
    }

    pub(in crate::workspace) fn send_agent_prompt(
        &mut self,
        delivery: DeliveryMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let raw_text = self.agent_panel.composer_input.read(cx).value().to_string();
        let trimmed = raw_text.trim();
        if trimmed.is_empty() && self.agent_panel.attachments.is_empty() {
            return;
        }

        let mut parts = Vec::new();
        for attachment in &self.agent_panel.attachments {
            parts.push(attachment.format_for_prompt());
        }
        if !trimmed.is_empty() {
            parts.push(trimmed.to_owned());
        }
        let message_text = parts.join("\n\n");

        if self.agent_panel.is_streaming_or_active()
            && !self.agent_panel.capabilities.supports_steering
        {
            self.agent_panel.local_queued_prompts.push(message_text);
            self.agent_panel.attachments.clear();
            self.agent_panel.composer_input.update(cx, |state, cx| {
                state.set_value("", window, cx);
            });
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

        if let Err(error) = handle.driver.send(AgentCommand::Prompt {
            text: message_text,
            delivery,
            images: Vec::new(),
        }) {
            self.set_agent_last_error(Some(error.to_string()), cx);
            cx.notify();
            return;
        }

        self.agent_panel.attachments.clear();
        self.agent_panel.composer_input.update(cx, |state, cx| {
            state.set_value("", window, cx);
        });
        self.agent_panel.completion = None;
        self.agent_panel.request_scroll_to_bottom(true, cx);
        self.set_agent_last_error(None, cx);

        if self
            .agent_panel
            .pending_edit
            .as_ref()
            .is_some_and(|edit| !edit.awaiting_fork)
            && let Some(mut edit) = self.agent_panel.pending_edit.take()
        {
            let current_key = self.agent_panel.snapshot.session_file.clone().or_else(|| {
                self.agent_panel
                    .snapshot
                    .session_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
            });
            if let Some(name) = edit.original_session_name.filter(|n| !n.trim().is_empty())
                && handle
                    .driver
                    .send(AgentCommand::SetSessionName { name: name.clone() })
                    .is_ok()
            {
                self.agent_panel.snapshot.session_name = Some(name);
            }
            if let Some(orig) = edit.original_session_file.take() {
                edit.temp_fork_files.push(orig);
            }
            let to_delete: Vec<PathBuf> = edit
                .temp_fork_files
                .into_iter()
                .filter(|path| current_key.as_ref() != Some(path))
                .collect();
            self.delete_agent_session_files(to_delete, window, cx);
        }

        cx.notify();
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_panel.is_streaming_or_active() {
            return;
        }
        let Some(handle) = &self.agent_panel.active_handle else {
            return;
        };

        let is_new_edit = self.agent_panel.pending_edit.is_none();
        if let Some(existing) = &mut self.agent_panel.pending_edit {
            if let Some(current_file) = self.agent_panel.snapshot.session_file.clone()
                && existing.original_session_file.as_ref() != Some(&current_file)
                && !existing.temp_fork_files.contains(&current_file)
            {
                existing.temp_fork_files.push(current_file);
            }
            existing.awaiting_fork = true;
        } else {
            let original_session_file = self
                .agent_panel
                .snapshot
                .session_file
                .clone()
                .or_else(|| {
                    self.agent_panel
                        .snapshot
                        .session_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(PathBuf::from)
                })
                .or_else(|| self.session.agent_session_path.clone());
            let original_session_name = self.agent_panel.snapshot.session_name.clone();
            let previous_draft = self.agent_panel.composer_input.read(cx).value().to_string();
            let previous_attachments = self.agent_panel.attachments.clone();
            self.agent_panel.pending_edit = Some(PendingMessageEdit {
                original_session_file,
                original_session_name,
                temp_fork_files: Vec::new(),
                previous_draft,
                previous_attachments,
                awaiting_fork: true,
            });
        }

        if let Err(error) = handle.driver.send(AgentCommand::Fork { entry_id }) {
            if is_new_edit {
                self.agent_panel.pending_edit = None;
            } else if let Some(existing) = &mut self.agent_panel.pending_edit {
                existing.awaiting_fork = false;
            }
            self.set_agent_last_error(Some(error.to_string()), cx);
        }
        let _ = window;
        cx.notify();
    }

    pub(in crate::workspace) fn cancel_pending_message_edit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut edit) = self.agent_panel.pending_edit.take() else {
            return;
        };
        if let Some(current_file) = self.agent_panel.snapshot.session_file.clone()
            && edit.original_session_file.as_ref() != Some(&current_file)
            && !edit.temp_fork_files.contains(&current_file)
        {
            edit.temp_fork_files.push(current_file);
        }

        if let Some(orig_path) = edit.original_session_file.clone() {
            let current_key = self.agent_panel.snapshot.session_file.clone().or_else(|| {
                self.agent_panel
                    .snapshot
                    .session_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
            });
            let needs_switch = current_key.as_ref() != Some(&orig_path);
            if needs_switch {
                self.switch_agent_session(orig_path.clone(), window, cx);
            }
            let to_delete: Vec<PathBuf> = edit
                .temp_fork_files
                .into_iter()
                .filter(|path| *path != orig_path)
                .collect();
            self.delete_agent_session_files(to_delete, window, cx);
        } else {
            self.delete_agent_session_files(edit.temp_fork_files, window, cx);
        }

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
        keep_path: Option<&PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut edit) = self.agent_panel.pending_edit.take() else {
            return;
        };
        if let Some(current_file) = self.agent_panel.snapshot.session_file.clone()
            && edit.original_session_file.as_ref() != Some(&current_file)
            && !edit.temp_fork_files.contains(&current_file)
        {
            edit.temp_fork_files.push(current_file);
        }
        let to_delete: Vec<PathBuf> = edit
            .temp_fork_files
            .into_iter()
            .filter(|path| {
                edit.original_session_file.as_ref() != Some(path) && keep_path != Some(path)
            })
            .collect();
        self.delete_agent_session_files(to_delete, window, cx);
    }

    fn delete_agent_session_files(
        &mut self,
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
        let Some(repo) = self.repository.as_ref() else {
            return;
        };
        let endpoint = AgentEndpoint::from_repository(repo);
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
        if self.agent_panel.is_streaming_or_active() {
            return;
        }
        self.discard_pending_edit_preserving_original(None, window, cx);
        let Some(handle) = &self.agent_panel.active_handle else {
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
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_panel.is_streaming_or_active() {
            return;
        }
        let Some(handle) = &self.agent_panel.active_handle else {
            return;
        };
        if let Err(error) = handle.driver.send(AgentCommand::Compact {
            custom_instructions: None,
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
        let Some(handle) = &self.agent_panel.active_handle else {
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
        if self.agent_panel.is_streaming_or_active()
            || !self.agent_panel.capabilities.supports_session_fork
        {
            return;
        }
        self.discard_pending_edit_preserving_original(None, window, cx);
        let Some(handle) = &self.agent_panel.active_handle else {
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
            profile_id.filter(|id| self.config.current().agent.profile(id).is_some());
        let profile_changed = target_profile
            .as_deref()
            .is_some_and(|id| self.active_agent_profile().id != id);

        if profile_changed {
            if let Some(id) = target_profile {
                self.discard_pending_edit_preserving_original(None, window, cx);
                self.session.agent_profile = Some(id);
                self.session.agent_session_path = session_id.as_ref().map(PathBuf::from);
                self.agent_panel.sessions.clear();
                self.agent_panel.sessions_next_cursor = None;
                self.agent_panel.sessions_loading_more = false;
                self.agent_panel.sessions_last_fetched = None;
                self.agent_panel.sessions_error = None;
                self.window_session.session_revision += 1;
                if self.agent_panel.active_handle.is_some() || self.agent_panel_open() {
                    let path = self.session.agent_session_path.clone();
                    self.spawn_agent_session(path, window, cx);
                }
            }
        } else if let Some(sid) = session_id {
            let path = PathBuf::from(&sid);
            if self.agent_panel.active_handle.is_some() {
                self.switch_agent_session(path, window, cx);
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

    pub(in crate::workspace) fn abort_agent_run(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(handle) = &self.agent_panel.active_handle else {
            return;
        };
        if let Err(error) = handle.driver.send(AgentCommand::Abort) {
            self.set_agent_last_error(Some(error.to_string()), cx);
            cx.notify();
        }
        let _ = window;
    }

    pub(in crate::workspace) fn respond_agent_interaction(
        &mut self,
        response: InteractionResponse,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(handle) = &self.agent_panel.active_handle else {
            return;
        };
        self.agent_panel.pending_interaction = None;
        self.agent_panel.interaction_input = None;
        if let Err(error) = handle
            .driver
            .send(AgentCommand::RespondInteraction(response))
        {
            self.set_agent_last_error(Some(error.to_string()), cx);
        }
        self.focus_agent_composer(window, cx);
        cx.notify();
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

    pub(in crate::workspace) fn open_agent_repo_path(
        &mut self,
        rel_path: &str,
        line_1_based: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rel = rel_path.trim().trim_start_matches("./");
        if rel.is_empty() || rel == "." {
            return;
        }
        let target = PathBuf::from(rel);
        let position = line_1_based
            .map(|line| SourcePosition::Lsp(lsp_types::Position::new(line.saturating_sub(1), 0)));
        if let Some(line) = line_1_based {
            self.agent_panel.pending_flash = Some((target.clone(), line));
        }
        self.request_file(
            target.clone(),
            FileOpen::Select {
                preview: false,
                position,
            },
            window,
            cx,
        );
        if let Some(line) = line_1_based {
            self.try_apply_agent_flash(&target, line, cx);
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
                self.agent_panel.session_loading = false;
                self.agent_panel.run_state = if state.is_compacting {
                    AgentRunState::Compacting
                } else if state.is_streaming {
                    AgentRunState::Streaming
                } else {
                    AgentRunState::Idle
                };
                self.persist_agent_session_locator(
                    state.session_file.as_ref(),
                    state.session_id.as_deref(),
                );
                self.agent_panel.snapshot = state;
                self.agent_panel.models = models;
                self.agent_panel.thinking_levels = thinking_levels;
                self.agent_panel.transcript = messages;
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
                let stale = self
                    .agent_panel
                    .sessions_last_fetched
                    .is_none_or(|t| t.elapsed() > Duration::from_secs(15));
                if !self.agent_panel.sessions_loading
                    && (self.agent_panel.sessions.is_empty() || stale)
                {
                    self.refresh_agent_sessions(window, cx);
                }
            }
            AgentEvent::RunStateChanged(run_state) => {
                let is_streaming = matches!(run_state, AgentRunState::Streaming);
                if matches!(
                    run_state,
                    AgentRunState::Idle | AgentRunState::Closed | AgentRunState::Failed(_)
                ) {
                    self.agent_panel.session_loading = false;
                }
                self.agent_panel.snapshot.is_streaming = is_streaming;
                self.agent_panel.snapshot.is_compacting =
                    matches!(run_state, AgentRunState::Compacting);
                self.agent_panel.run_state = run_state;
                self.agent_panel.transcript_view.update(cx, |view, cx| {
                    view.set_streaming(is_streaming, cx);
                });
                self.sync_composer_placeholder(window, cx);
            }
            AgentEvent::TranscriptReplaced(items) => {
                self.agent_panel.transcript = items;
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
            AgentEvent::MessageStarted { item } => {
                let was_empty = self.agent_panel.transcript.is_empty();
                let id = transcript_item_id(&item).to_owned();
                let item_idx = if let Some(idx) = self
                    .agent_panel
                    .transcript
                    .iter()
                    .rposition(|entry| transcript_item_id(entry) == id)
                {
                    self.agent_panel.transcript[idx] = item;
                    idx
                } else {
                    self.agent_panel.transcript.push(item);
                    self.agent_panel.transcript.len() - 1
                };
                self.agent_panel.transcript_view.update(cx, |view, cx| {
                    view.sync_item_at(&self.agent_panel.transcript, item_idx, cx);
                });
                notify_workspace = was_empty;
            }
            AgentEvent::MessageUpdated {
                id,
                mut blocks,
                usage,
            } => {
                if let Some(item_idx) = self
                    .agent_panel
                    .transcript
                    .iter()
                    .rposition(|entry| transcript_item_id(entry) == id)
                {
                    if let TranscriptItem::Assistant {
                        blocks: existing_blocks,
                        usage: existing_usage,
                        ..
                    } = &mut self.agent_panel.transcript[item_idx]
                    {
                        merge_tool_call_progress(existing_blocks, &mut blocks);
                        *existing_blocks = blocks;
                        if usage.is_some() {
                            *existing_usage = usage;
                        }
                    }
                    self.agent_panel.transcript_view.update(cx, |view, cx| {
                        view.sync_item_at(&self.agent_panel.transcript, item_idx, cx);
                    });
                }
                notify_workspace = false;
            }
            AgentEvent::MessageEnded { item } => {
                let was_empty = self.agent_panel.transcript.is_empty();
                let id = transcript_item_id(&item).to_owned();
                let item_idx = if let Some(idx) = self
                    .agent_panel
                    .transcript
                    .iter()
                    .rposition(|entry| transcript_item_id(entry) == id)
                {
                    self.agent_panel.transcript[idx] = item;
                    idx
                } else {
                    self.agent_panel.transcript.push(item);
                    self.agent_panel.transcript.len() - 1
                };
                self.agent_panel.transcript_view.update(cx, |view, cx| {
                    view.sync_item_at(&self.agent_panel.transcript, item_idx, cx);
                });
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
                if let Some(item_idx) = self.update_tool_call(&tool_call_id, |call| {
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
                }) {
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
                if let Some(item_idx) = self.update_tool_call(&tool_call_id, |call| {
                    if let AssistantBlock::ToolCall {
                        status,
                        partial_output: existing_partial,
                        ..
                    } = call
                    {
                        *status = ToolCallStatus::Running;
                        *existing_partial = partial_output.clone();
                    }
                }) {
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
                if let Some(item_idx) = self.update_tool_call(&tool_call_id, |call| {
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
                }) {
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
                if !is_error {
                    let lower = tool_name.to_ascii_lowercase();
                    let is_file_modifying = matches!(lower.as_str(), "edit" | "write" | "bash")
                        || ["edit", "write", "delete", "move", "execute", "bash"]
                            .iter()
                            .any(|kw| lower.contains(kw));
                    if is_file_modifying {
                        let mut paths = self
                            .agent_panel
                            .tool_repo_paths
                            .get(&tool_call_id)
                            .cloned()
                            .unwrap_or_default();
                        if paths.is_empty() {
                            paths = self.tool_call_repo_paths(&tool_call_id);
                        }
                        if !paths.is_empty() {
                            let sync_paths: Vec<PathBuf> = paths
                                .into_iter()
                                .map(|p| PathBuf::from(p.trim_start_matches("./")))
                                .collect();
                            self.sync_document_paths(sync_paths, window, cx);
                        }
                        if lower.contains("bash")
                            || lower.contains("write")
                            || lower.contains("delete")
                            || lower.contains("move")
                            || lower.contains("execute")
                        {
                            self.rescan_workspace(window, cx);
                        }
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
                    self.agent_panel.composer_input.update(cx, |state, cx| {
                        state.set_value(next, window, cx);
                    });
                }
            }
            AgentEvent::SessionInfoChanged {
                name,
                session_id,
                session_file,
            } => {
                if name.is_some() {
                    self.agent_panel.snapshot.session_name = name;
                }
                if session_id.is_some() {
                    self.agent_panel.snapshot.session_id = session_id;
                }
                if let Some(file) = session_file {
                    self.agent_panel.snapshot.session_file = Some(file);
                }
                let file_ref = self.agent_panel.snapshot.session_file.clone();
                let sid_ref = self.agent_panel.snapshot.session_id.clone();
                self.persist_agent_session_locator(file_ref.as_ref(), sid_ref.as_deref());
                self.refresh_agent_sessions(window, cx);
            }
            AgentEvent::ModelChanged { model } => {
                self.agent_panel.snapshot.model = model;
            }
            AgentEvent::ThinkingLevelChanged { level } => {
                self.agent_panel.snapshot.thinking_level = Some(level);
            }
            AgentEvent::ModelsUpdated(models) => {
                self.agent_panel.models = models;
            }
            AgentEvent::ThinkingLevelsUpdated(levels) => {
                self.agent_panel.thinking_levels = levels;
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
                if let Some(edit) = &mut self.agent_panel.pending_edit {
                    edit.awaiting_fork = false;
                }
                self.restore_prompt_into_composer(&restored_text, window, cx);
            }
            AgentEvent::UsageUpdated(usage) => {
                let prev = self.agent_panel.usage.as_ref();
                let merged = AgentUsage {
                    context_tokens: usage
                        .context_tokens
                        .or_else(|| prev.and_then(|p| p.context_tokens)),
                    context_window: usage
                        .context_window
                        .or_else(|| prev.and_then(|p| p.context_window)),
                    context_percent: usage
                        .context_percent
                        .or_else(|| prev.and_then(|p| p.context_percent)),
                    ..usage
                };
                self.agent_panel.usage = Some(merged);
            }
            AgentEvent::CompactionStarted { .. } => {
                self.agent_panel.snapshot.is_compacting = true;
                self.agent_panel.run_state = AgentRunState::Compacting;
            }
            AgentEvent::CompactionEnded {
                aborted,
                error_message,
                ..
            } => {
                self.agent_panel.snapshot.is_compacting = false;
                if !aborted && let Some(u) = &mut self.agent_panel.usage {
                    u.context_tokens = None;
                    u.context_percent = None;
                }
                if let Some(err) = error_message {
                    self.set_agent_last_error(Some(err), cx);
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
                self.agent_panel.snapshot.is_streaming = false;
                self.agent_panel.run_state = AgentRunState::Idle;
                self.agent_panel.transcript_view.update(cx, |view, cx| {
                    view.on_turn_settled(&self.agent_panel.transcript, aborted, cx);
                });
                self.sync_composer_placeholder(window, cx);
                self.refresh_agent_sessions(window, cx);
                if !aborted
                    && !self.agent_panel.local_queued_prompts.is_empty()
                    && !self.agent_panel.is_streaming_or_active()
                {
                    let text = self.agent_panel.local_queued_prompts.remove(0);
                    if let Some(handle) = &self.agent_panel.active_handle {
                        if let Err(error) = handle.driver.send(AgentCommand::Prompt {
                            text: text.clone(),
                            delivery: DeliveryMode::Normal,
                            images: Vec::new(),
                        }) {
                            self.agent_panel.local_queued_prompts.insert(0, text);
                            self.set_agent_last_error(Some(error.to_string()), cx);
                        } else {
                            self.agent_panel.request_scroll_to_bottom(true, cx);
                        }
                    }
                }
            }
            AgentEvent::InteractionRequested(req) => {
                self.agent_panel.interaction_selected = 0;
                let needs_input = matches!(
                    req,
                    InteractionRequest::Input { .. } | InteractionRequest::Editor { .. }
                );
                if needs_input {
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
                    input.update(cx, |state, cx| {
                        state.focus(window, cx);
                    });
                    self.agent_panel.interaction_input = Some(input);
                } else {
                    self.agent_panel.interaction_input = None;
                    self.agent_panel.interaction_focus.focus(window, cx);
                }
                self.agent_panel.pending_interaction = Some(req);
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
                self.focus_agent_composer(window, cx);
            }
            AgentEvent::SessionsListed {
                sessions,
                next_cursor,
                append,
            } => {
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
                }
                self.agent_panel.sessions_next_cursor = next_cursor;
                self.agent_panel.sessions_loading = false;
                self.agent_panel.sessions_loading_more = false;
                self.agent_panel.sessions_error = None;
                self.agent_panel.sessions_last_fetched = Some(Instant::now());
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
                self.agent_panel.modes = modes;
                self.agent_panel.current_mode_id = current_mode_id;
            }
            AgentEvent::ModeChanged { mode_id } => {
                self.agent_panel.current_mode_id = Some(mode_id);
            }
            AgentEvent::ConfigOptionsUpdated(opts) => {
                self.agent_panel.config_options = opts;
            }
            AgentEvent::PlanUpdated(entries) => {
                self.agent_panel.plan_entries = entries;
            }
            AgentEvent::SessionForked {
                session_id,
                session_name,
            } => {
                self.agent_panel.snapshot.session_id = Some(session_id.clone());
                if let Some(name) = session_name {
                    self.agent_panel.snapshot.session_name = Some(name);
                }
                self.persist_agent_session_locator(None, Some(&session_id));
                self.refresh_agent_sessions(window, cx);
            }
            AgentEvent::Error(message) => {
                self.agent_panel.session_loading = false;
                self.set_agent_last_error(Some(message), cx);
                self.agent_panel.request_scroll_to_bottom(false, cx);
            }
            AgentEvent::Exited { stderr_tail } => {
                self.agent_panel.session_loading = false;
                self.agent_panel.snapshot.is_streaming = false;
                if matches!(
                    self.agent_panel.run_state,
                    AgentRunState::Idle | AgentRunState::Starting | AgentRunState::Streaming
                ) {
                    self.agent_panel.run_state = AgentRunState::Closed;
                }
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

    fn update_tool_call(
        &mut self,
        tool_call_id: &str,
        mut f: impl FnMut(&mut AssistantBlock),
    ) -> Option<usize> {
        for (idx, item) in self.agent_panel.transcript.iter_mut().enumerate().rev() {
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

    fn tool_call_repo_paths(&self, tool_call_id: &str) -> Vec<String> {
        for item in self.agent_panel.transcript.iter().rev() {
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

    fn persist_agent_session_locator(
        &mut self,
        session_file: Option<&PathBuf>,
        session_id: Option<&str>,
    ) {
        let next = if let Some(file) = session_file {
            Some(file.clone())
        } else if self.active_agent_profile().protocol == AgentProtocol::Acp {
            session_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        } else {
            None
        };
        if let Some(path) = next
            && self.session.agent_session_path.as_ref() != Some(&path)
        {
            self.session.agent_session_path = Some(path);
            self.window_session.session_revision += 1;
        }
    }

    fn sync_composer_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = if self.agent_panel.is_streaming_or_active() {
            if self.agent_panel.capabilities.supports_steering {
                t!("agent.composer_streaming_placeholder")
            } else {
                t!("agent.composer_queue_placeholder")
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
        let width = self.agent_rail_width(window);
        let lean_path = self
            .active_file()
            .map(|file| file.path.clone())
            .filter(|path| self.lean_infoview_visible(path, cx));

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
                    let agent_panel = self.render_agent_panel(true, window, cx, colors);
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
                    let running = self.agent_panel.is_streaming_or_active();
                    let attention = self.agent_panel.needs_attention();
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
                                .gap_1()
                                .items_center()
                                .child(
                                    super::quiet_button("right-inspector-tab-infoview")
                                        .debug_selector(|| "right-inspector-tab-infoview".into())
                                        .h(px(22.))
                                        .px_2()
                                        .toggled(active_tab == RightInspectorTab::LeanInfoView)
                                        .label(t!("agent.tab_infoview"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.session.agent_lean_active_tab =
                                                Some(RightInspectorTab::LeanInfoView);
                                            this.window_session.session_revision += 1;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    super::quiet_button("right-inspector-tab-agent")
                                        .debug_selector(|| "right-inspector-tab-agent".into())
                                        .h(px(22.))
                                        .px_2()
                                        .toggled(active_tab == RightInspectorTab::Agent)
                                        .child(
                                            h_flex()
                                                .gap_1p5()
                                                .items_center()
                                                .when(running || attention, |row| {
                                                    row.child(div().size(px(6.)).rounded_full().bg(
                                                        if attention {
                                                            colors.warning
                                                        } else {
                                                            colors.accent
                                                        },
                                                    ))
                                                })
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_medium()
                                                        .child(t!("agent.tab_agent")),
                                                ),
                                        )
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.session.agent_lean_active_tab =
                                                Some(RightInspectorTab::Agent);
                                            this.window_session.session_revision += 1;
                                            this.focus_agent_composer(window, cx);
                                            cx.notify();
                                        })),
                                ),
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
                            self.render_agent_panel(true, window, cx, colors)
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
            self.render_agent_panel(false, window, cx, colors)
        };

        let viewport_width = window.viewport_size().width;
        let tree_width = self.visible_file_tree_width(viewport_width);

        div()
            .id("right-inspector-rail")
            .debug_selector(|| "right-inspector-rail".into())
            .relative()
            .flex_none()
            .w(width)
            .h_full()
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

fn merge_tool_call_progress(existing: &[AssistantBlock], incoming: &mut [AssistantBlock]) {
    for next in incoming.iter_mut() {
        let AssistantBlock::ToolCall {
            id,
            status,
            partial_output,
            output,
            is_error,
            duration_ms,
            repo_paths,
            ..
        } = next
        else {
            continue;
        };
        if let Some(AssistantBlock::ToolCall {
            status: prev_status,
            partial_output: prev_partial,
            output: prev_output,
            is_error: prev_err,
            duration_ms: prev_dur,
            repo_paths: prev_paths,
            ..
        }) = existing
            .iter()
            .find(|b| matches!(b, AssistantBlock::ToolCall { id: prev_id, .. } if prev_id == id))
            && *status == ToolCallStatus::StreamingArgs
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
}

fn transcript_item_id(item: &TranscriptItem) -> &str {
    match item {
        TranscriptItem::User { id, .. }
        | TranscriptItem::Assistant { id, .. }
        | TranscriptItem::CompactionSummary { id, .. }
        | TranscriptItem::BranchSummary { id, .. }
        | TranscriptItem::BashExecution { id, .. }
        | TranscriptItem::Custom { id, .. }
        | TranscriptItem::SystemNotice { id, .. } => id,
    }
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

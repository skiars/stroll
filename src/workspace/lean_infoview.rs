use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, Icon, InteractiveElementExt as _, Sizable as _, Size, StyledExt, h_flex,
    input::{EditorState, Rope, RopeExt as _},
    spinner::Spinner,
    text::{TextView, TextViewStyle},
    v_flex,
};
use gpui_kit_assets::IconName;
use lsp_types::{DiagnosticSeverity, Position};
use rust_i18n::t;

use crate::lsp::{
    self, Document, SessionState,
    lean::{
        CodeWithInfos, FileProgressProcessingInfo, GoToKind, InfoPopup, InteractiveDiagnostic,
        InteractiveGoal, InteractiveHypothesisBundle, InteractiveTermGoal, LeanInfoSnapshot,
        MessageData, RpcRef, collect_rpc_refs, fetch_infoview_snapshot, format_progress_summary,
        goto_location, has_fatal_progress, info_to_interactive, lazy_trace_children,
    },
};

use super::{
    FileOpen, Palette, SourcePosition, Workspace, compact_icon_button, file_name,
    flash_editor_range, language_for, language_service::LanguageService, pane_resize_handle,
    pane_scrollbar, quiet_button, reveal_editor_range, shortcuts, toast, ui_code_font,
};

mod tagged_text;

use tagged_text::{
    LeanCodeTarget, diagnostic_covers_line, message_contains_sorry, render_code_with_infos,
    render_message_data,
};

gpui::actions!(
    workspace,
    [ToggleLeanInfoView, PinLeanGoal, RestartLeanFile]
);

pub(super) const DEFAULT_INFOVIEW_SPLIT: f32 = 0.62;
const MIN_INFOVIEW_SPLIT: f32 = 0.30;
const MAX_INFOVIEW_SPLIT: f32 = 0.80;
const DIVIDER_HIT_PADDING: Pixels = px(5.);
const INFOVIEW_DEBOUNCE_MS: u64 = 90;
const INFOVIEW_KEEP_ALIVE_SECS: u64 = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LeanCodeContext {
    Live,
    Pin(u64),
}

#[derive(Clone)]
struct LeanInfoViewDivider {
    offset: Rc<Cell<Pixels>>,
}

impl Render for LeanInfoViewDivider {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

pub(super) struct LeanRpcSessionHandle {
    pub(super) document: Arc<Document>,
    pub(super) session_id: Rc<RefCell<Option<String>>>,
    pub(super) _keep_alive: Task<()>,
}

pub(super) struct LiveGoalState {
    pub(super) path: PathBuf,
    pub(super) revision: u64,
    pub(super) offset: usize,
    pub(super) line: u32,
    pub(super) col: u32,
    pub(super) loading: bool,
    pub(super) snapshot: Option<LeanInfoSnapshot>,
    pub(super) error: Option<String>,
    pub(super) _task: Task<()>,
}

pub(super) struct PinnedGoal {
    pub(super) id: u64,
    pub(super) path: PathBuf,
    pub(super) line: u32,
    pub(super) col: u32,
    pub(super) offset: usize,
    pub(super) text: Rope,
    pub(super) revision: u64,
    pub(super) stale: bool,
    pub(super) snapshot: LeanInfoSnapshot,
    pub(super) document: Option<Arc<Document>>,
}

pub(super) enum LazyTraceState {
    Loading,
    Loaded(Vec<MessageData>),
    Error(String),
}

pub(super) struct TraceExpansionState {
    pub(super) expanded: bool,
    pub(super) lazy: Option<LazyTraceState>,
    pub(super) refs: Vec<RpcRef>,
    pub(super) session_id: Option<String>,
    pub(super) document: Option<Arc<Document>>,
}

pub(super) struct SubexprInspectorEntry {
    pub(super) path: PathBuf,
    pub(super) position: Position,
    pub(super) context: LeanCodeContext,
    pub(super) info: RpcRef,
    pub(super) document: Option<Arc<Document>>,
    pub(super) session_id: Option<String>,
    pub(super) popup: InfoPopup,
    pub(super) refs: Vec<RpcRef>,
}

pub(super) struct SubexprInspector {
    pub(super) stack: Vec<SubexprInspectorEntry>,
    pub(super) loading: bool,
    pub(super) error: Option<String>,
    pub(super) _task: Task<()>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HoveredSubexpr {
    pub(super) element_id: SharedString,
    pub(super) range: Range<usize>,
}

pub(in crate::workspace) struct LeanInfoViewState {
    pub(super) split_drag: Option<f32>,
    pub(super) paused: bool,
    pub(super) show_instances: bool,
    pub(super) expanded_instance_goals: HashSet<String>,
    pub(super) all_messages_expanded: bool,
    pub(super) trace_expansions: HashMap<String, TraceExpansionState>,
    pub(super) progress: HashMap<PathBuf, Vec<FileProgressProcessingInfo>>,
    pub(super) live: Option<LiveGoalState>,
    pub(super) pins: Vec<PinnedGoal>,
    pub(super) next_pin_id: u64,
    pub(super) rpc_sessions: HashMap<PathBuf, LeanRpcSessionHandle>,
    pub(super) subexpr_inspector: Option<SubexprInspector>,
    pub(super) hovered_subexpr: Option<HoveredSubexpr>,
    pub(super) scroll: ScrollHandle,
    pub(super) debounce_task: Task<()>,
}

impl Default for LeanInfoViewState {
    fn default() -> Self {
        Self {
            split_drag: None,
            paused: false,
            show_instances: false,
            expanded_instance_goals: HashSet::new(),
            all_messages_expanded: false,
            trace_expansions: HashMap::new(),
            progress: HashMap::new(),
            live: None,
            pins: Vec::new(),
            next_pin_id: 1,
            rpc_sessions: HashMap::new(),
            subexpr_inspector: None,
            hovered_subexpr: None,
            scroll: ScrollHandle::new(),
            debounce_task: Task::ready(()),
        }
    }
}

impl Drop for LeanInfoViewState {
    fn drop(&mut self) {
        self.release_all_refs();
    }
}

impl LeanInfoViewState {
    fn release_all_refs(&mut self) {
        if let Some(mut live) = self.live.take()
            && let Some(mut snapshot) = live.snapshot.take()
            && let Some(handle) = self.rpc_sessions.get(&live.path)
        {
            snapshot.release(&handle.document);
        }
        for mut pin in self.pins.drain(..) {
            if let Some(doc) = pin
                .document
                .as_ref()
                .or_else(|| self.rpc_sessions.get(&pin.path).map(|h| &h.document))
            {
                pin.snapshot.release(doc);
            }
        }
        for (_, mut trace) in self.trace_expansions.drain() {
            if let (Some(doc), Some(sid)) = (trace.document.as_ref(), trace.session_id.as_deref()) {
                let refs = std::mem::take(&mut trace.refs);
                doc.lean_rpc_release(sid, refs);
            }
        }
        if let Some(mut inspector) = self.subexpr_inspector.take() {
            for mut entry in inspector.stack.drain(..) {
                if let (Some(doc), Some(sid)) =
                    (entry.document.as_ref(), entry.session_id.as_deref())
                {
                    let refs = std::mem::take(&mut entry.refs);
                    doc.lean_rpc_release(sid, refs);
                }
            }
        }
        self.rpc_sessions.clear();
    }

    fn is_ref_still_held(&self, session_id: &str, candidate: &RpcRef) -> bool {
        if let Some(live) = &self.live
            && let Some(snapshot) = &live.snapshot
            && snapshot.rpc_session_id.as_deref() == Some(session_id)
            && snapshot.refs.contains(candidate)
        {
            return true;
        }
        for pin in &self.pins {
            if pin.snapshot.rpc_session_id.as_deref() == Some(session_id)
                && pin.snapshot.refs.contains(candidate)
            {
                return true;
            }
        }
        for trace in self.trace_expansions.values() {
            if trace.session_id.as_deref() == Some(session_id) && trace.refs.contains(candidate) {
                return true;
            }
        }
        if let Some(inspector) = &self.subexpr_inspector {
            for entry in &inspector.stack {
                if entry.session_id.as_deref() == Some(session_id) && entry.refs.contains(candidate)
                {
                    return true;
                }
            }
        }
        false
    }

    fn release_unreferenced_snapshot(&self, document: &Document, mut snapshot: LeanInfoSnapshot) {
        let Some(session_id) = snapshot.rpc_session_id.take() else {
            return;
        };
        let to_release: Vec<RpcRef> = snapshot
            .refs
            .drain(..)
            .filter(|r| !self.is_ref_still_held(&session_id, r))
            .collect();
        if !to_release.is_empty() {
            document.lean_rpc_release(&session_id, to_release);
        }
    }

    fn release_unreferenced_refs(
        &self,
        document: &Document,
        session_id: Option<&str>,
        refs: Vec<RpcRef>,
    ) {
        let Some(session_id) = session_id else {
            return;
        };
        let to_release: Vec<RpcRef> = refs
            .into_iter()
            .filter(|r| !self.is_ref_still_held(session_id, r))
            .collect();
        if !to_release.is_empty() {
            document.lean_rpc_release(session_id, to_release);
        }
    }
}

pub(super) fn trace_is_expanded(
    workspace: &Workspace,
    trace_key: &str,
    default_collapsed: bool,
) -> bool {
    workspace
        .lean_infoview
        .trace_expansions
        .get(trace_key)
        .map_or(!default_collapsed, |state| state.expanded)
}

impl Workspace {
    pub(super) fn is_lean_language(id: &str) -> bool {
        matches!(id, "lean4" | "lean")
    }

    pub(super) fn is_lean_file(&self, path: &Path) -> bool {
        if let Some(file) = self.files.get(path) {
            let lang = file
                .language_override
                .as_deref()
                .unwrap_or(file.detected_language.as_ref());
            return Self::is_lean_language(lang);
        }
        Self::is_lean_language(language_for(path))
    }

    pub(super) fn lean_infoview_visible(&self, path: &Path, _cx: &App) -> bool {
        if self.session.lean_infoview_open == Some(false) {
            return false;
        }
        !self.lean_infoview.pins.is_empty() || self.is_lean_file(path)
    }

    pub(super) fn lean_infoview_split_fraction(&self) -> f32 {
        self.lean_infoview
            .split_drag
            .or(self.session.lean_infoview_split)
            .unwrap_or(DEFAULT_INFOVIEW_SPLIT)
            .clamp(MIN_INFOVIEW_SPLIT, MAX_INFOVIEW_SPLIT)
    }

    pub(super) fn set_lean_infoview_split_fraction(&mut self, fraction: f32) {
        let fraction = fraction.clamp(MIN_INFOVIEW_SPLIT, MAX_INFOVIEW_SPLIT);
        let value = ((fraction - DEFAULT_INFOVIEW_SPLIT).abs() > 0.0001).then_some(fraction);
        if self.session.lean_infoview_split != value {
            self.session.lean_infoview_split = value;
            self.window_session.session_revision += 1;
        }
    }

    pub(super) fn finish_lean_infoview_resize(
        &mut self,
        event: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button == MouseButton::Left
            && let Some(fraction) = self.lean_infoview.split_drag.take()
        {
            self.set_lean_infoview_split_fraction(fraction);
            cx.notify();
        }
    }

    pub(super) fn toggle_lean_infoview_action(
        &mut self,
        _: &ToggleLeanInfoView,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_lean_infoview(cx);
    }

    pub(super) fn toggle_lean_infoview(&mut self, cx: &mut Context<Self>) {
        let Some(active) = self.tabs.active().map(Path::to_owned) else {
            if !self.lean_infoview.pins.is_empty() {
                let next = match self.session.lean_infoview_open {
                    Some(false) => Some(true),
                    _ => Some(false),
                };
                if self.session.lean_infoview_open != next {
                    self.session.lean_infoview_open = next;
                    self.window_session.session_revision += 1;
                    cx.notify();
                }
            }
            return;
        };
        let currently_visible = self.lean_infoview_visible(&active, cx);
        let next = if currently_visible {
            Some(false)
        } else {
            Some(true)
        };
        if self.session.lean_infoview_open != next {
            self.session.lean_infoview_open = next;
            self.window_session.session_revision += 1;
        }
        if !currently_visible
            && let Some(file) = self.active_file()
            && self.is_lean_file(&file.path)
        {
            let editor = file.editor.clone();
            self.refresh_lean_infoview(&editor, true, cx);
        }
        cx.notify();
    }

    pub(super) fn pin_lean_goal_action(
        &mut self,
        _: &PinLeanGoal,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pin_current_lean_goal(cx);
    }

    pub(super) fn pin_current_lean_goal(&mut self, cx: &mut Context<Self>) {
        let Some(live) = &self.lean_infoview.live else {
            return;
        };
        let Some(snapshot) = live.snapshot.clone() else {
            return;
        };
        let path = live.path.clone();
        let Some(file) = self.files.get(&path) else {
            return;
        };
        let text = file.editor.read(cx).text().clone();
        let document = file
            .language_server
            .as_ref()
            .map(|server| server.document.clone())
            .or_else(|| {
                self.lean_infoview
                    .rpc_sessions
                    .get(&path)
                    .map(|h| h.document.clone())
            });
        let id = self.lean_infoview.next_pin_id;
        self.lean_infoview.next_pin_id += 1;
        self.lean_infoview.pins.push(PinnedGoal {
            id,
            path,
            line: live.line,
            col: live.col,
            offset: live.offset,
            text,
            revision: live.revision,
            stale: false,
            snapshot,
            document,
        });
        if self.session.lean_infoview_open == Some(false) {
            self.session.lean_infoview_open = Some(true);
            self.window_session.session_revision += 1;
        }
        cx.notify();
    }

    pub(super) fn unpin_lean_goal(&mut self, pin_id: u64, cx: &mut Context<Self>) {
        let Some(index) = self
            .lean_infoview
            .pins
            .iter()
            .position(|pin| pin.id == pin_id)
        else {
            return;
        };
        let pin = self.lean_infoview.pins.remove(index);
        self.lean_infoview.hovered_subexpr = None;
        let scope_prefix = format!("pin:{pin_id}:");
        self.clear_trace_expansions_with_prefix(&scope_prefix);
        if let Some(doc) = pin.document.as_ref().or_else(|| {
            self.lean_infoview
                .rpc_sessions
                .get(&pin.path)
                .map(|h| &h.document)
        }) {
            self.lean_infoview
                .release_unreferenced_snapshot(doc, pin.snapshot);
        }
        self.prune_unused_rpc_sessions();
        cx.notify();
    }

    pub(super) fn restart_lean_file_action(
        &mut self,
        _: &RestartLeanFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.restart_active_lean_file(Some(window), cx);
    }

    pub(super) fn restart_active_lean_file(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.active_file() else {
            return;
        };
        if !self.is_lean_file(&file.path) {
            return;
        }
        let path = file.path.clone();
        let editor = file.editor.clone();
        let text = editor.read(cx).text().clone();
        let Some(server) = file.language_server.clone() else {
            if let Some(window) = window {
                toast::info(window, cx, t!("lean_infoview.no_server"));
            }
            return;
        };

        self.clear_trace_expansions_with_prefix("live:");
        self.clear_trace_expansions_with_prefix("msg:");
        if let Some(mut live) = self.lean_infoview.live.take()
            && live.path == path
            && let Some(snapshot) = live.snapshot.take()
        {
            self.lean_infoview
                .release_unreferenced_snapshot(&server.document, snapshot);
        }
        if let Some(handle) = self.lean_infoview.rpc_sessions.get(&path) {
            *handle.session_id.borrow_mut() = None;
        }
        self.lean_infoview.progress.remove(&path);
        self.sync_lean_gutter_indicators(&path, cx);
        server.document.restart(text);
        self.refresh_lean_infoview(&editor, true, cx);
        cx.notify();
    }

    pub(super) fn forget_lean_infoview(&mut self, path: &Path) {
        self.lean_infoview.progress.remove(path);
        if let Some(file) = self.files.get_mut(path) {
            file.lean_gutter.declarations.clear();
            file.lean_gutter.declarations_revision = 0;
            file.lean_gutter.icon_targets.clear();
            file.lean_gutter.symbols_task = Task::ready(());
        }
        if self
            .lean_infoview
            .live
            .as_ref()
            .is_some_and(|live| live.path == path)
        {
            self.lean_infoview.debounce_task = Task::ready(());
            self.clear_trace_expansions_with_prefix("live:");
            self.clear_trace_expansions_with_prefix("msg:");
            if let Some(mut live) = self.lean_infoview.live.take()
                && let Some(snapshot) = live.snapshot.take()
                && let Some(handle) = self.lean_infoview.rpc_sessions.get(path)
            {
                self.lean_infoview
                    .release_unreferenced_snapshot(&handle.document, snapshot);
            }
        }
        if let Some(inspector) = &self.lean_infoview.subexpr_inspector
            && inspector
                .stack
                .iter()
                .all(|entry| entry.path == path && matches!(entry.context, LeanCodeContext::Live))
        {
            self.close_lean_inspector_internal();
        }
        self.prune_unused_rpc_sessions();
    }

    pub(super) fn forget_all_lean_infoview(&mut self) {
        self.lean_infoview.debounce_task = Task::ready(());
        self.lean_infoview.progress.clear();
        for file in self.files.values_mut() {
            file.lean_gutter.declarations.clear();
            file.lean_gutter.declarations_revision = 0;
            file.lean_gutter.icon_targets.clear();
            file.lean_gutter.symbols_task = Task::ready(());
        }
        self.lean_infoview.hovered_subexpr = None;
        self.lean_infoview.expanded_instance_goals.clear();
        self.lean_infoview.release_all_refs();
    }

    fn prune_unused_rpc_sessions(&mut self) {
        let live_path = self.lean_infoview.live.as_ref().map(|l| l.path.clone());
        let open_files = &self.files;
        let pins = &self.lean_infoview.pins;
        self.lean_infoview.rpc_sessions.retain(|path, _| {
            open_files.contains_key(path)
                || live_path.as_deref() == Some(path.as_path())
                || pins.iter().any(|pin| pin.path == *path)
        });
    }

    fn clear_trace_expansions_with_prefix(&mut self, prefix: &str) {
        let keys: Vec<String> = self
            .lean_infoview
            .trace_expansions
            .keys()
            .filter(|k| k.starts_with(prefix) || k.contains(prefix))
            .cloned()
            .collect();
        for key in keys {
            if let Some(mut trace) = self.lean_infoview.trace_expansions.remove(&key)
                && let Some(doc) = trace.document.take()
            {
                let refs = std::mem::take(&mut trace.refs);
                self.lean_infoview.release_unreferenced_refs(
                    &doc,
                    trace.session_id.as_deref(),
                    refs,
                );
            }
        }
    }

    fn ensure_rpc_session_handle(
        &mut self,
        path: &Path,
        document: Arc<Document>,
        cx: &mut Context<Self>,
    ) -> Rc<RefCell<Option<String>>> {
        if let Some(existing) = self.lean_infoview.rpc_sessions.get(path)
            && Arc::ptr_eq(&existing.document, &document)
        {
            return existing.session_id.clone();
        }
        let session_id = Rc::new(RefCell::new(None));
        let keep_alive_doc = document.clone();
        let keep_alive_sid = session_id.clone();
        let keep_alive = cx.spawn(async move |_, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(INFOVIEW_KEEP_ALIVE_SECS))
                    .await;
                if let Some(sid) = keep_alive_sid.borrow().as_deref() {
                    keep_alive_doc.lean_rpc_keep_alive(sid);
                }
            }
        });
        self.lean_infoview.rpc_sessions.insert(
            path.to_owned(),
            LeanRpcSessionHandle {
                document,
                session_id: session_id.clone(),
                _keep_alive: keep_alive,
            },
        );
        session_id
    }

    pub(super) fn on_lean_file_edited(&mut self, path: &Path, revision: u64) {
        for pin in &mut self.lean_infoview.pins {
            if pin.path == path && pin.revision != revision {
                pin.stale = true;
            }
        }
        if self
            .lean_infoview
            .live
            .as_ref()
            .is_some_and(|live| live.path == path)
        {
            self.clear_trace_expansions_with_prefix("live:");
            self.clear_trace_expansions_with_prefix("msg:");
        }
    }

    pub(super) fn on_lean_document_updated(
        &mut self,
        path: &Path,
        progress: Option<Vec<FileProgressProcessingInfo>>,
        diagnostics_updated: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.is_lean_file(path) {
            return;
        }
        let mut should_refresh = false;
        let mut progress_finished = false;
        if let Some(items) = progress {
            let was_busy = self
                .lean_infoview
                .progress
                .get(path)
                .is_some_and(|p| format_progress_summary(p).is_some());
            let now_busy = format_progress_summary(&items).is_some();
            if !items.is_empty() {
                self.lean_infoview.progress.insert(path.to_owned(), items);
            } else {
                self.lean_infoview.progress.remove(path);
            }
            if was_busy && !now_busy {
                should_refresh = true;
                progress_finished = true;
            }
            cx.notify();
        }
        if diagnostics_updated {
            let actively_elaborating = self
                .lean_infoview
                .progress
                .get(path)
                .is_some_and(|p| format_progress_summary(p).is_some());
            if !actively_elaborating {
                should_refresh = true;
            } else {
                cx.notify();
            }
        }
        self.sync_lean_gutter_indicators(path, cx);
        if progress_finished {
            self.schedule_lsp_folding_refresh(path, 0, cx);
            self.schedule_lean_symbols_refresh(path, 0, cx);
        }
        if should_refresh
            && !self.lean_infoview.paused
            && self.tabs.active() == Some(path)
            && let Some(file) = self.files.get(path)
        {
            let editor = file.editor.clone();
            self.refresh_lean_infoview(&editor, true, cx);
        }
    }

    pub(super) fn refresh_lean_infoview(
        &mut self,
        editor: &Entity<EditorState>,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.files.values().find(|file| file.editor == *editor) else {
            return;
        };
        let path = file.path.clone();
        if self.tabs.active() != Some(path.as_path()) || !self.is_lean_file(&path) {
            return;
        }
        if self.lean_infoview.paused {
            return;
        }
        let revision = file.revision;
        let server = file.language_server.clone();
        let editor_state = editor.read(cx);
        let text = editor_state.text().clone();
        let offset = editor_state.cursor().min(text.len());
        let cursor_pos = editor_state.cursor_position();
        let line = cursor_pos.line;
        let col = cursor_pos.character;

        if !force
            && let Some(live) = &self.lean_infoview.live
            && live.path == path
            && live.revision == revision
            && live.offset == offset
            && live.error.is_none()
        {
            return;
        }

        let Some(server) = server else {
            self.lean_infoview.debounce_task = Task::ready(());
            if let Some(live) = &mut self.lean_infoview.live
                && live.path == path
            {
                live.revision = revision;
                live.offset = offset;
                live.line = line;
                live.col = col;
                live.loading = false;
                live._task = Task::ready(());
            } else {
                self.lean_infoview.live = Some(LiveGoalState {
                    path,
                    revision,
                    offset,
                    line,
                    col,
                    loading: false,
                    snapshot: None,
                    error: None,
                    _task: Task::ready(()),
                });
            }
            cx.notify();
            return;
        };

        let document = server.document.clone();
        let session_cell = self.ensure_rpc_session_handle(&path, document.clone(), cx);

        if let Some(live) = &mut self.lean_infoview.live
            && live.path == path
        {
            live.revision = revision;
            live.offset = offset;
            live.line = line;
            live.col = col;
            live.loading = true;
            live.error = None;
            live._task = Task::ready(());
        } else {
            self.clear_trace_expansions_with_prefix("live:");
            self.clear_trace_expansions_with_prefix("msg:");
            if let Some(mut old_live) = self.lean_infoview.live.take()
                && let Some(old_snapshot) = old_live.snapshot.take()
                && let Some(old_handle) = self.lean_infoview.rpc_sessions.get(&old_live.path)
            {
                self.lean_infoview
                    .release_unreferenced_snapshot(&old_handle.document, old_snapshot);
            }
            self.lean_infoview.live = Some(LiveGoalState {
                path: path.clone(),
                revision,
                offset,
                line,
                col,
                loading: true,
                snapshot: None,
                error: None,
                _task: Task::ready(()),
            });
        }

        let delay_ms = if force { 0 } else { INFOVIEW_DEBOUNCE_MS };
        self.lean_infoview.debounce_task = cx.spawn(async move |workspace, cx| {
            if delay_ms > 0 {
                cx.background_executor()
                    .timer(Duration::from_millis(delay_ms))
                    .await;
            }
            let initial_sid = session_cell.borrow().clone();
            let query_doc = document.clone();
            let query_text = text.clone();
            let (result, updated_sid) = cx
                .background_spawn(async move {
                    let mut sid = initial_sid;
                    let result =
                        fetch_infoview_snapshot(&query_doc, &mut sid, query_text, offset).await;
                    (result, sid)
                })
                .await;

            _ = workspace.update(cx, |this, cx| {
                if this.lean_infoview.paused {
                    return;
                }
                let matches_current = this.lean_infoview.live.as_ref().is_some_and(|live| {
                    live.path == path && live.revision == revision && live.offset == offset
                });
                if !matches_current {
                    if let Ok(snapshot) = result {
                        this.lean_infoview
                            .release_unreferenced_snapshot(&document, snapshot);
                    }
                    return;
                }

                *session_cell.borrow_mut() = updated_sid;

                let previous_snapshot = this
                    .lean_infoview
                    .live
                    .as_mut()
                    .and_then(|live| live.snapshot.take());

                match result {
                    Ok(snapshot) => {
                        this.lean_infoview.hovered_subexpr = None;
                        if let Some(live) = &mut this.lean_infoview.live {
                            live.loading = false;
                            live.error = None;
                            live.snapshot = Some(snapshot);
                        }
                    }
                    Err(error) => {
                        if let Some(live) = &mut this.lean_infoview.live {
                            live.loading = false;
                            live.error = Some(format!("{error:#}"));
                            live.snapshot = previous_snapshot;
                        }
                        cx.notify();
                        return;
                    }
                }

                if let Some(prev) = previous_snapshot {
                    this.lean_infoview
                        .release_unreferenced_snapshot(&document, prev);
                }
                cx.notify();
            });
        });
    }

    pub(super) fn update_hovered_lean_subexpr(
        &mut self,
        element_id: SharedString,
        range: Option<Range<usize>>,
        cx: &mut Context<Self>,
    ) {
        let next = range.map(|range| HoveredSubexpr { element_id, range });
        if self.lean_infoview.hovered_subexpr != next {
            self.lean_infoview.hovered_subexpr = next;
            cx.notify();
        }
    }

    pub(super) fn clear_hovered_lean_subexpr(
        &mut self,
        element_id: &SharedString,
        cx: &mut Context<Self>,
    ) {
        if self
            .lean_infoview
            .hovered_subexpr
            .as_ref()
            .is_some_and(|hovered| hovered.element_id == *element_id)
        {
            self.lean_infoview.hovered_subexpr = None;
            cx.notify();
        }
    }

    fn resolve_rpc_target(
        &mut self,
        path: &Path,
        position: Position,
        context: &LeanCodeContext,
        cx: &mut Context<Self>,
    ) -> Option<(Arc<Document>, Rc<RefCell<Option<String>>>, Rope, usize)> {
        match context {
            LeanCodeContext::Pin(pin_id) => {
                let (pin_path, doc, sid_fallback, text, offset) = {
                    let pin = self.lean_infoview.pins.iter().find(|p| p.id == *pin_id)?;
                    let doc = pin.document.clone().or_else(|| {
                        self.lean_infoview
                            .rpc_sessions
                            .get(&pin.path)
                            .map(|h| h.document.clone())
                    })?;
                    (
                        pin.path.clone(),
                        doc,
                        pin.snapshot.rpc_session_id.clone(),
                        pin.text.clone(),
                        pin.offset,
                    )
                };
                let sid_cell = if let Some(handle) = self.lean_infoview.rpc_sessions.get(&pin_path)
                {
                    handle.session_id.clone()
                } else {
                    self.ensure_rpc_session_handle(&pin_path, doc.clone(), cx)
                };
                if sid_cell.borrow().is_none()
                    && let Some(sid) = sid_fallback
                {
                    *sid_cell.borrow_mut() = Some(sid);
                }
                Some((doc, sid_cell, text, offset))
            }
            LeanCodeContext::Live => {
                let (doc, text, offset) = {
                    let file = self.files.get(path)?;
                    let doc = file
                        .language_server
                        .as_ref()
                        .map(|s| s.document.clone())
                        .or_else(|| {
                            self.lean_infoview
                                .rpc_sessions
                                .get(path)
                                .map(|h| h.document.clone())
                        })?;
                    let text = file.editor.read(cx).text().clone();
                    let editor_pos = lsp::editor_position(&text, position).unwrap_or(position);
                    let offset = text.position_to_offset(&editor_pos).min(text.len());
                    (doc, text, offset)
                };
                let sid_cell = self.ensure_rpc_session_handle(path, doc.clone(), cx);
                Some((doc, sid_cell, text, offset))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn lean_inspect_subexpr(
        &mut self,
        path: &Path,
        position: Position,
        context: &LeanCodeContext,
        info: RpcRef,
        push_history: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((document, sid_cell, text, offset)) =
            self.resolve_rpc_target(path, position, context, cx)
        else {
            return;
        };
        let initial_sid = sid_cell.borrow().clone();
        let path_owned = path.to_owned();
        let context_owned = context.clone();
        let info_clone = info.clone();

        if !push_history {
            self.close_lean_inspector_internal();
        }
        if let Some(inspector) = &mut self.lean_infoview.subexpr_inspector {
            inspector.loading = true;
            inspector.error = None;
        } else {
            self.lean_infoview.subexpr_inspector = Some(SubexprInspector {
                stack: Vec::new(),
                loading: true,
                error: None,
                _task: Task::ready(()),
            });
        }

        let task = cx.spawn_in(window, async move |workspace, cx| {
            let query_doc = document.clone();
            let (result, updated_sid) = cx
                .background_spawn(async move {
                    let mut sid = initial_sid;
                    let result =
                        info_to_interactive(&query_doc, &mut sid, text, offset, info_clone).await;
                    (result, sid)
                })
                .await;

            _ = workspace.update(cx, |this, cx| {
                *sid_cell.borrow_mut() = updated_sid.clone();
                let mut to_release = Vec::new();
                if let Some(inspector) = &mut this.lean_infoview.subexpr_inspector {
                    inspector.loading = false;
                    match result {
                        Ok(popup) => {
                            let refs = collect_rpc_refs(&popup);
                            let entry = SubexprInspectorEntry {
                                path: path_owned,
                                position,
                                context: context_owned,
                                info,
                                document: Some(document),
                                session_id: updated_sid,
                                popup,
                                refs,
                            };
                            if push_history {
                                inspector.stack.push(entry);
                            } else {
                                to_release = std::mem::replace(&mut inspector.stack, vec![entry]);
                            }
                            inspector.error = None;
                        }
                        Err(error) => {
                            inspector.error = Some(format!("{error:#}"));
                        }
                    }
                } else if let Ok(popup) = result {
                    let refs = collect_rpc_refs(&popup);
                    this.lean_infoview.release_unreferenced_refs(
                        &document,
                        updated_sid.as_deref(),
                        refs,
                    );
                }
                for mut old in to_release {
                    if let Some(doc) = old.document.take() {
                        let refs = std::mem::take(&mut old.refs);
                        this.lean_infoview.release_unreferenced_refs(
                            &doc,
                            old.session_id.as_deref(),
                            refs,
                        );
                    }
                }
                cx.notify();
            });
        });

        if let Some(inspector) = &mut self.lean_infoview.subexpr_inspector {
            inspector._task = task;
        }
        cx.notify();
    }

    pub(super) fn pop_lean_inspector(&mut self, cx: &mut Context<Self>) {
        let popped = {
            let Some(inspector) = &mut self.lean_infoview.subexpr_inspector else {
                return;
            };
            if inspector.stack.len() <= 1 {
                None
            } else {
                inspector.error = None;
                inspector.stack.pop()
            }
        };
        let Some(mut popped) = popped else {
            self.close_lean_inspector(cx);
            return;
        };
        if let Some(doc) = popped.document.take() {
            let refs = std::mem::take(&mut popped.refs);
            self.lean_infoview
                .release_unreferenced_refs(&doc, popped.session_id.as_deref(), refs);
        }
        cx.notify();
    }

    fn close_lean_inspector_internal(&mut self) {
        self.lean_infoview.hovered_subexpr = None;
        if let Some(mut inspector) = self.lean_infoview.subexpr_inspector.take() {
            for mut entry in inspector.stack.drain(..) {
                if let Some(doc) = entry.document.take() {
                    let refs = std::mem::take(&mut entry.refs);
                    self.lean_infoview.release_unreferenced_refs(
                        &doc,
                        entry.session_id.as_deref(),
                        refs,
                    );
                }
            }
        }
    }

    pub(super) fn close_lean_inspector(&mut self, cx: &mut Context<Self>) {
        self.close_lean_inspector_internal();
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn lean_goto_subexpr(
        &mut self,
        path: &Path,
        position: Position,
        context: &LeanCodeContext,
        kind: GoToKind,
        info: RpcRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((document, sid_cell, text, offset)) =
            self.resolve_rpc_target(path, position, context, cx)
        else {
            return;
        };
        let initial_sid = sid_cell.borrow().clone();
        cx.spawn_in(window, async move |workspace, cx| {
            let query_doc = document.clone();
            let (result, updated_sid) = cx
                .background_spawn(async move {
                    let mut sid = initial_sid;
                    let result =
                        goto_location(&query_doc, &mut sid, text, offset, kind, info).await;
                    (result, sid)
                })
                .await;

            _ = workspace.update_in(cx, |this, window, cx| {
                *sid_cell.borrow_mut() = updated_sid;
                match result {
                    Ok(links) => {
                        if let Some(link) = links.into_iter().next() {
                            let selection =
                                if link.target_selection_range != lsp_types::Range::default() {
                                    link.target_selection_range
                                } else {
                                    link.target_range
                                };
                            this.open_definition(
                                lsp_types::ShowDocumentParams {
                                    uri: link.target_uri,
                                    external: Some(false),
                                    take_focus: Some(true),
                                    selection: Some(selection),
                                },
                                window,
                                cx,
                            );
                        } else {
                            toast::info(window, cx, t!("lean_infoview.no_definition"));
                        }
                    }
                    Err(error) => {
                        toast::error(window, cx, format!("{error:#}"));
                    }
                }
            });
        })
        .detach();
    }

    fn toggle_lean_trace(
        &mut self,
        trace_key: String,
        default_collapsed: bool,
        lazy_ref: Option<RpcRef>,
        target: Option<&LeanCodeTarget>,
        cx: &mut Context<Self>,
    ) {
        let currently_expanded = trace_is_expanded(self, &trace_key, default_collapsed);
        let next_expanded = !currently_expanded;

        let needs_lazy_load = next_expanded
            && lazy_ref.is_some()
            && self
                .lean_infoview
                .trace_expansions
                .get(&trace_key)
                .is_none_or(|state| state.lazy.is_none());

        let entry = self
            .lean_infoview
            .trace_expansions
            .entry(trace_key.clone())
            .or_insert_with(|| TraceExpansionState {
                expanded: next_expanded,
                lazy: None,
                refs: Vec::new(),
                session_id: None,
                document: None,
            });
        entry.expanded = next_expanded;

        if needs_lazy_load
            && let (Some(rpc_ref), Some(target)) = (lazy_ref, target)
            && let Some((document, sid_cell, text, offset)) =
                self.resolve_rpc_target(&target.path, target.position, &target.context, cx)
        {
            if let Some(entry) = self.lean_infoview.trace_expansions.get_mut(&trace_key) {
                entry.lazy = Some(LazyTraceState::Loading);
                entry.document = Some(document.clone());
            }
            let initial_sid = sid_cell.borrow().clone();
            cx.spawn(async move |workspace, cx| {
                let query_doc = document.clone();
                let (result, updated_sid) = cx
                    .background_spawn(async move {
                        let mut sid = initial_sid;
                        let result =
                            lazy_trace_children(&query_doc, &mut sid, text, offset, rpc_ref).await;
                        (result, sid)
                    })
                    .await;

                _ = workspace.update(cx, |this, cx| {
                    *sid_cell.borrow_mut() = updated_sid.clone();
                    let Some(entry) = this.lean_infoview.trace_expansions.get_mut(&trace_key)
                    else {
                        if let Ok(children) = result {
                            let refs = collect_rpc_refs(children.as_slice());
                            this.lean_infoview.release_unreferenced_refs(
                                &document,
                                updated_sid.as_deref(),
                                refs,
                            );
                        }
                        return;
                    };
                    match result {
                        Ok(children) => {
                            let refs = collect_rpc_refs(children.as_slice());
                            entry.refs = refs;
                            entry.session_id = updated_sid;
                            entry.lazy = Some(LazyTraceState::Loaded(children));
                        }
                        Err(error) => {
                            entry.lazy = Some(LazyTraceState::Error(format!("{error:#}")));
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    pub(super) fn jump_to_lean_diagnostic(
        &mut self,
        path: &Path,
        range: lsp_types::Range,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.files.get(path) else {
            return;
        };
        let editor = file.editor.clone();
        editor.update(cx, |editor, cx| {
            let text = editor.text().clone();
            let start_pos = lsp::editor_position(&text, range.start)
                .unwrap_or_else(|| Position::new(range.start.line, 0));
            let start_offset = text.position_to_offset(&start_pos).min(text.len());
            let end_offset = lsp::editor_position(&text, range.end)
                .map(|p| text.position_to_offset(&p).min(text.len()))
                .unwrap_or(start_offset)
                .max(start_offset);
            reveal_editor_range(
                editor,
                start_offset..start_offset,
                None,
                true,
                Some(window),
                cx,
            );
            let flash_range = if end_offset > start_offset {
                start_offset..end_offset
            } else {
                let line_end = text
                    .position_to_offset(&Position::new(start_pos.line + 1, 0))
                    .min(text.len());
                start_offset..line_end.max(start_offset)
            };
            if !flash_range.is_empty() {
                flash_editor_range(editor, flash_range, cx);
            }
        });
        cx.notify();
    }

    pub(super) fn with_lean_infoview(
        &self,
        path: &Path,
        source: AnyElement,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        if !self.lean_infoview_visible(path, cx) {
            return source;
        }
        let fraction = self.lean_infoview_split_fraction();
        let panel = self.render_lean_infoview_panel(path, window, cx, colors);

        h_flex()
            .id("lean-infoview-split")
            .debug_selector(|| "lean-infoview-split".into())
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .on_drag_move(cx.listener(
                move |this, event: &DragMoveEvent<LeanInfoViewDivider>, _, cx| {
                    let drag = event.drag(cx);
                    let width = f32::from(event.bounds.size.width);
                    if width > 0. {
                        let offset =
                            event.event.position.x - event.bounds.left() - drag.offset.get();
                        let fraction = (f32::from(offset) / width)
                            .clamp(MIN_INFOVIEW_SPLIT, MAX_INFOVIEW_SPLIT);
                        this.lean_infoview.split_drag = Some(fraction);
                        cx.notify();
                    }
                },
            ))
            .child(
                v_flex()
                    .relative()
                    .w(relative(fraction))
                    .flex_none()
                    .h_full()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .child(source),
            )
            .child(panel)
            .child(Self::lean_infoview_divider(fraction, cx))
            .into_any_element()
    }

    fn lean_infoview_divider(fraction: f32, cx: &Context<Self>) -> impl IntoElement {
        div()
            .debug_selector(|| "lean-infoview-divider-anchor".into())
            .absolute()
            .left(relative(fraction))
            .top_0()
            .bottom_0()
            .w(px(1.))
            .child(
                pane_resize_handle("lean-infoview-divider", Axis::Horizontal, true)
                    .with_hit_padding(DIVIDER_HIT_PADDING, DIVIDER_HIT_PADDING)
                    .on_drag_from_press(
                        LeanInfoViewDivider {
                            offset: Rc::default(),
                        },
                        |drag, position, _, cx| {
                            drag.offset.set(position.x - DIVIDER_HIT_PADDING);
                            cx.new(|_| drag.clone())
                        },
                    )
                    .on_double_click(cx.listener(|this, _, _, cx| {
                        this.set_lean_infoview_split_fraction(DEFAULT_INFOVIEW_SPLIT);
                        cx.notify();
                    })),
            )
    }

    pub(super) fn live_lean_goal_for_agent(&self) -> Option<(PathBuf, u32, String)> {
        let live = self.lean_infoview.live.as_ref()?;
        let snapshot = live.snapshot.as_ref()?;
        let text = snapshot_copy_text(snapshot);
        let state_text = if text.trim().is_empty() {
            t!("lean_infoview.goals_accomplished").into_owned()
        } else {
            text
        };
        Some((live.path.clone(), live.line + 1, state_text))
    }

    pub(super) fn render_lean_infoview_panel(
        &self,
        active_path: &Path,
        _window: &Window,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let is_lean = self.is_lean_file(active_path);
        let live = is_lean
            .then(|| {
                self.lean_infoview
                    .live
                    .as_ref()
                    .filter(|live| live.path == active_path)
            })
            .flatten();
        let progress = if is_lean {
            self.lean_infoview
                .progress
                .get(active_path)
                .map(Vec::as_slice)
                .unwrap_or(&[])
        } else {
            &[]
        };
        let progress_summary = format_progress_summary(progress);
        let fatal_progress = progress_summary.is_none() && has_fatal_progress(progress);

        let location_label = if !is_lean {
            t!("lean_infoview.pinned_section").into_owned()
        } else if let Some(live) = live {
            format!(
                "{}:{}:{}",
                file_name(&live.path),
                live.line + 1,
                live.col + 1
            )
        } else {
            file_name(active_path).to_owned()
        };

        let is_plain = live
            .and_then(|l| l.snapshot.as_ref())
            .is_some_and(|s| !s.is_rpc);
        let has_live_snapshot = live.and_then(|l| l.snapshot.as_ref()).is_some();

        let header = h_flex()
            .id("lean-infoview-header")
            .h(px(34.))
            .px_2p5()
            .gap_1p5()
            .flex_shrink_0()
            .items_center()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.soft.opacity(0.45))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .debug_selector(|| "lean-infoview-header-location".into())
                            .min_w_0()
                            .flex_shrink(0.5)
                            .text_xs()
                            .font_semibold()
                            .text_color(colors.ink)
                            .truncate()
                            .child(location_label),
                    )
                    .when_some(progress_summary, |row, summary| {
                        row.child(
                            h_flex()
                                .id("lean-infoview-progress")
                                .debug_selector(|| "lean-infoview-progress".into())
                                .min_w_0()
                                .flex_shrink(1.)
                                .overflow_hidden()
                                .gap_1()
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(colors.accent.opacity(0.14))
                                .text_xs()
                                .text_color(colors.accent)
                                .child(div().flex_shrink_0().child(
                                    Spinner::new().with_size(Size::XSmall).color(colors.accent),
                                ))
                                .child(div().min_w_0().truncate().child(summary)),
                        )
                    })
                    .when(fatal_progress, |row| {
                        row.child(
                            div()
                                .id("lean-infoview-fatal-progress")
                                .debug_selector(|| "lean-infoview-fatal-progress".into())
                                .min_w_0()
                                .flex_shrink(1.)
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(colors.danger.opacity(0.14))
                                .text_xs()
                                .text_color(colors.danger)
                                .truncate()
                                .child(t!("lean_infoview.fatal_error")),
                        )
                    })
                    .when(self.lean_infoview.paused, |row| {
                        row.child(
                            div()
                                .min_w_0()
                                .flex_shrink(1.)
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(colors.warning.opacity(0.16))
                                .text_xs()
                                .text_color(colors.warning)
                                .truncate()
                                .child(t!("lean_infoview.paused")),
                        )
                    })
                    .when(is_plain, |row| {
                        row.child(
                            div()
                                .min_w_0()
                                .flex_shrink(1.)
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(colors.soft)
                                .border_1()
                                .border_color(colors.border)
                                .text_xs()
                                .text_color(colors.muted)
                                .truncate()
                                .child(t!("lean_infoview.plain_mode")),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap(px(2.))
                    .items_center()
                    .when(has_live_snapshot, |actions| {
                        let pin_label =
                            shortcuts::hint(t!("lean_infoview.pin").as_ref(), "lean.pin_goal", cx);
                        actions
                            .child(
                                compact_icon_button(
                                    "lean-infoview-send-to-agent",
                                    IconName::Sparkles,
                                    t!("lean_infoview.send_to_agent"),
                                )
                                .debug_selector(|| "lean-infoview-send-to-agent".into())
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        if let Some((path, line, text)) =
                                            this.live_lean_goal_for_agent()
                                        {
                                            this.send_lean_goal_to_agent(
                                                path, line, text, window, cx,
                                            );
                                        }
                                    },
                                )),
                            )
                            .child(
                                compact_icon_button("lean-infoview-pin", IconName::Pin, pin_label)
                                    .debug_selector(|| "lean-infoview-pin".into())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pin_current_lean_goal(cx);
                                    })),
                            )
                    })
                    .child({
                        let paused = self.lean_infoview.paused;
                        let (icon_name, label) = if paused {
                            (IconName::Play, t!("lean_infoview.resume"))
                        } else {
                            (IconName::Pause, t!("lean_infoview.pause"))
                        };
                        compact_icon_button("lean-infoview-pause", icon_name, label)
                            .debug_selector(|| "lean-infoview-pause".into())
                            .toggled(paused)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.lean_infoview.paused = !this.lean_infoview.paused;
                                if !this.lean_infoview.paused
                                    && let Some(file) = this.active_file()
                                    && this.is_lean_file(&file.path)
                                {
                                    let editor = file.editor.clone();
                                    this.refresh_lean_infoview(&editor, true, cx);
                                }
                                cx.notify();
                            }))
                    })
                    .child(
                        compact_icon_button(
                            "lean-infoview-instances",
                            IconName::Layers,
                            t!("lean_infoview.toggle_instances"),
                        )
                        .debug_selector(|| "lean-infoview-instances".into())
                        .toggled(self.lean_infoview.show_instances)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.lean_infoview.show_instances = !this.lean_infoview.show_instances;
                            cx.notify();
                        })),
                    )
                    .when(is_lean, |actions| {
                        let label = shortcuts::hint(
                            t!("lean_infoview.restart_file").as_ref(),
                            "lean.restart_file",
                            cx,
                        );
                        actions.child(
                            compact_icon_button(
                                "lean-infoview-restart",
                                IconName::RotateCcw,
                                label,
                            )
                            .debug_selector(|| "lean-infoview-restart".into())
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.restart_active_lean_file(Some(window), cx);
                                },
                            )),
                        )
                    })
                    .child({
                        let label = shortcuts::hint(
                            t!("lean_infoview.close").as_ref(),
                            "lean.toggle_infoview",
                            cx,
                        );
                        compact_icon_button("lean-infoview-close", IconName::X, label)
                            .debug_selector(|| "lean-infoview-close".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_lean_infoview(cx);
                            }))
                    }),
            );

        let inspector_card = self
            .lean_infoview
            .subexpr_inspector
            .as_ref()
            .map(|inspector| self.render_subexpr_inspector(inspector, cx, colors));

        let mut body_sections: Vec<AnyElement> = Vec::new();

        if !self.lean_infoview.pins.is_empty() {
            body_sections.push(self.render_pinned_section(cx, colors));
        }

        if is_lean {
            if let Some(live) = live {
                body_sections.push(self.render_live_section(live, cx, colors));
            } else if self.lean_infoview.paused {
                body_sections.push(
                    div()
                        .id("lean-infoview-paused-notice")
                        .debug_selector(|| "lean-infoview-paused-notice".into())
                        .p_3()
                        .text_sm()
                        .text_color(colors.muted)
                        .child(t!("lean_infoview.paused_notice"))
                        .into_any_element(),
                );
            }
        } else if self.lean_infoview.pins.is_empty() {
            body_sections.push(
                div()
                    .p_3()
                    .text_sm()
                    .text_color(colors.muted)
                    .child(t!("lean_infoview.no_goals"))
                    .into_any_element(),
            );
        }

        let scroll_content = v_flex()
            .id("lean-infoview-scroll")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_y_scroll()
            .track_scroll(&self.lean_infoview.scroll)
            .p_2p5()
            .gap_3()
            .children(body_sections);

        v_flex()
            .id("lean-infoview-panel")
            .debug_selector(|| "lean-infoview-panel".into())
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .bg(colors.bg)
            .when(!self.agent_panel_open(), |panel| {
                panel.border_l_1().border_color(colors.border)
            })
            .overflow_hidden()
            .child(header)
            .when_some(inspector_card, |panel, card| {
                panel.child(div().px_2p5().pt_2().flex_shrink_0().child(card))
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(scroll_content)
                    .child(pane_scrollbar(&self.lean_infoview.scroll)),
            )
            .into_any_element()
    }

    fn render_subexpr_inspector(
        &self,
        inspector: &SubexprInspector,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let depth = inspector.stack.len();
        let can_go_back = depth > 1;
        let current = inspector.stack.last();

        let title_row = v_flex()
            .pb_1p5()
            .border_b_1()
            .border_color(colors.border)
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .items_center()
                            .gap_1()
                            .when(can_go_back, |row| {
                                row.child(
                                    compact_icon_button(
                                        "lean-infoview-inspector-back",
                                        IconName::ArrowLeft,
                                        t!("lean_infoview.back"),
                                    )
                                    .debug_selector(|| "lean-infoview-inspector-back".into())
                                    .flex_shrink_0()
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.pop_lean_inspector(cx);
                                        },
                                    )),
                                )
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_shrink(1.)
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(colors.ink)
                                    .truncate()
                                    .child(t!("lean_infoview.inspector_title")),
                            )
                            .when(inspector.loading, |row| {
                                row.child(div().flex_shrink_0().child(
                                    Spinner::new().with_size(Size::XSmall).color(colors.accent),
                                ))
                            }),
                    )
                    .child(
                        compact_icon_button(
                            "lean-infoview-inspector-close",
                            IconName::X,
                            t!("lean_infoview.close"),
                        )
                        .debug_selector(|| "lean-infoview-inspector-close".into())
                        .flex_shrink_0()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.close_lean_inspector(cx);
                        })),
                    ),
            )
            .when_some(current, |header, entry| {
                let def_path = entry.path.clone();
                let def_pos = entry.position;
                let def_ctx = entry.context.clone();
                let def_info = entry.info.clone();
                let type_path = entry.path.clone();
                let type_pos = entry.position;
                let type_ctx = entry.context.clone();
                let type_info = entry.info.clone();
                let copy_text = match (
                    entry.popup.expr_explicit.as_ref(),
                    entry.popup.type_.as_ref(),
                ) {
                    (Some(expr), Some(ty)) => {
                        format!("{} : {}", expr.plain_text(), ty.plain_text())
                    }
                    (Some(expr), None) => expr.plain_text(),
                    (None, Some(ty)) => ty.plain_text(),
                    (None, None) => String::new(),
                };
                header.child(
                    h_flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .pt_1()
                        .child(
                            quiet_button("lean-infoview-inspector-goto-def")
                                .debug_selector(|| "lean-infoview-inspector-goto-def".into())
                                .with_size(px(20.))
                                .px(px(6.))
                                .label_size(px(11.))
                                .label(t!("lean_infoview.goto_definition"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.lean_goto_subexpr(
                                        &def_path,
                                        def_pos,
                                        &def_ctx,
                                        GoToKind::Definition,
                                        def_info.clone(),
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            quiet_button("lean-infoview-inspector-goto-type")
                                .debug_selector(|| "lean-infoview-inspector-goto-type".into())
                                .with_size(px(20.))
                                .px(px(6.))
                                .label_size(px(11.))
                                .label(t!("lean_infoview.goto_type"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.lean_goto_subexpr(
                                        &type_path,
                                        type_pos,
                                        &type_ctx,
                                        GoToKind::Type,
                                        type_info.clone(),
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .when(!copy_text.is_empty(), |row| {
                            row.child(
                                compact_icon_button(
                                    "lean-infoview-inspector-copy",
                                    IconName::Copy,
                                    t!("lean_infoview.copy_inspector"),
                                )
                                .debug_selector(|| "lean-infoview-inspector-copy".into())
                                .on_click(move |_, window, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copy_text.clone(),
                                    ));
                                    toast::info(window, cx, t!("messages.copied"));
                                }),
                            )
                        }),
                )
            });

        let body = if let Some(error) = &inspector.error {
            div()
                .pt_1p5()
                .text_xs()
                .text_color(colors.danger)
                .child(error.clone())
                .into_any_element()
        } else if let Some(entry) = current {
            let nested_target = LeanCodeTarget {
                path: entry.path.clone(),
                position: entry.position,
                context: entry.context.clone(),
                push_inspector_history: true,
            };
            let popup = &entry.popup;
            v_flex()
                .pt_1p5()
                .gap_1p5()
                .min_w_0()
                .when_some(popup.expr_explicit.as_ref(), |col, expr| {
                    col.child(div().min_w_0().text_xs().child(render_code_with_infos(
                        format!("lean-inspector:{depth}:expr"),
                        expr,
                        Some(nested_target.clone()),
                        self,
                        cx,
                        colors,
                    )))
                })
                .when_some(popup.type_.as_ref(), |col, ty| {
                    col.child(
                        h_flex()
                            .min_w_0()
                            .items_start()
                            .gap_1()
                            .text_xs()
                            .child(div().text_color(colors.muted).child(":"))
                            .child(div().flex_1().min_w_0().child(render_code_with_infos(
                                format!("lean-inspector:{depth}:type"),
                                ty,
                                Some(nested_target),
                                self,
                                cx,
                                colors,
                            ))),
                    )
                })
                .when_some(popup.doc.as_ref(), |col, doc| {
                    let code_font = ui_code_font(cx);
                    let style = TextViewStyle {
                        highlight_theme: cx.theme().highlight_theme.clone(),
                        inline_code: HighlightStyle {
                            background_color: Some(colors.soft),
                            ..HighlightStyle::default()
                        },
                        is_dark: cx.theme().is_dark(),
                        ..TextViewStyle::default()
                    }
                    .paragraph_gap(rems(0.45));
                    col.child(
                        div()
                            .pt_1()
                            .border_t_1()
                            .border_color(colors.border.opacity(0.6))
                            .min_w_0()
                            .child(
                                TextView::markdown(("lean-inspector-doc", depth), doc.clone())
                                    .style(style)
                                    .inline_code_style(
                                        StyleRefinement::default().font_family(code_font),
                                    )
                                    .text_size(px(12.))
                                    .text_color(colors.ink),
                            ),
                    )
                })
                .into_any_element()
        } else {
            div()
                .pt_1p5()
                .text_xs()
                .text_color(colors.muted)
                .child(t!("lean_infoview.loading"))
                .into_any_element()
        };

        v_flex()
            .id("lean-infoview-inspector")
            .debug_selector(|| "lean-infoview-inspector".into())
            .min_w_0()
            .p_2()
            .rounded(px(6.))
            .bg(colors.elevated)
            .border_1()
            .border_color(colors.accent.opacity(0.45))
            .child(title_row)
            .child(
                div()
                    .id(("lean-infoview-inspector-body", depth))
                    .min_w_0()
                    .max_h(px(132.))
                    .overflow_y_scroll()
                    .child(body),
            )
            .into_any_element()
    }

    fn render_pinned_section(&self, cx: &Context<Self>, colors: Palette) -> AnyElement {
        v_flex()
            .id("lean-infoview-pins")
            .debug_selector(|| "lean-infoview-pins".into())
            .min_w_0()
            .gap_2()
            .children(self.lean_infoview.pins.iter().map(|pin| {
                let pin_id = pin.id;
                let jump_path = pin.path.clone();
                let jump_line = pin.line;
                let jump_col = pin.col;
                let copy_text = snapshot_copy_text(&pin.snapshot);
                let title = format!("{}:{}:{}", file_name(&pin.path), pin.line + 1, pin.col + 1);
                let target = LeanCodeTarget {
                    path: pin.path.clone(),
                    position: Position::new(pin.line, pin.col),
                    context: LeanCodeContext::Pin(pin.id),
                    push_inspector_history: false,
                };

                v_flex()
                    .id(SharedString::from(format!(
                        "lean-infoview-pin-card:{pin_id}"
                    )))
                    .debug_selector(move || format!("lean-infoview-pin-card:{pin_id}"))
                    .min_w_0()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(colors.accent.opacity(0.4))
                    .bg(colors.soft.opacity(0.35))
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .px_2()
                            .py_1()
                            .gap_1p5()
                            .items_center()
                            .justify_between()
                            .bg(colors.soft.opacity(0.65))
                            .border_b_1()
                            .border_color(colors.border)
                            .child(
                                h_flex()
                                    .id(SharedString::from(format!("lean-pin-jump:{pin_id}")))
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1p5()
                                    .items_center()
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.request_file(
                                            jump_path.clone(),
                                            FileOpen::Select {
                                                preview: false,
                                                position: Some(SourcePosition::Lsp(Position::new(
                                                    jump_line, jump_col,
                                                ))),
                                            },
                                            window,
                                            cx,
                                        );
                                    }))
                                    .child(
                                        Icon::new(IconName::Pin)
                                            .size(px(12.))
                                            .text_color(colors.accent),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_semibold()
                                            .text_color(colors.ink)
                                            .truncate()
                                            .child(title),
                                    )
                                    .when(pin.stale, |row| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .px(px(4.))
                                                .rounded(px(3.))
                                                .bg(colors.warning.opacity(0.16))
                                                .text_xs()
                                                .text_color(colors.warning)
                                                .child(t!("lean_infoview.stale")),
                                        )
                                    }),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .gap(px(2.))
                                    .when(!copy_text.is_empty(), |row| {
                                        let copy_text_clip = copy_text.clone();
                                        let agent_text = copy_text.clone();
                                        let agent_path = pin.path.clone();
                                        let agent_line = pin.line + 1;
                                        row.child(
                                            compact_icon_button(
                                                SharedString::from(format!(
                                                    "lean-pin-send-to-agent:{pin_id}"
                                                )),
                                                IconName::Sparkles,
                                                t!("lean_infoview.send_to_agent"),
                                            )
                                            .debug_selector(move || {
                                                format!("lean-pin-send-to-agent:{pin_id}")
                                            })
                                            .on_click(
                                                cx.listener(move |this, _, window, cx| {
                                                    this.send_lean_goal_to_agent(
                                                        agent_path.clone(),
                                                        agent_line,
                                                        agent_text.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                }),
                                            ),
                                        )
                                        .child(
                                            compact_icon_button(
                                                SharedString::from(format!(
                                                    "lean-pin-copy:{pin_id}"
                                                )),
                                                IconName::Copy,
                                                t!("lean_infoview.copy_goal"),
                                            )
                                            .on_click(
                                                move |_, window, cx| {
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(
                                                            copy_text_clip.clone(),
                                                        ),
                                                    );
                                                    toast::info(window, cx, t!("messages.copied"));
                                                },
                                            ),
                                        )
                                    })
                                    .child(
                                        compact_icon_button(
                                            SharedString::from(format!(
                                                "lean-infoview-unpin:{pin_id}"
                                            )),
                                            IconName::X,
                                            t!("lean_infoview.unpin"),
                                        )
                                        .debug_selector(move || {
                                            format!("lean-infoview-unpin:{pin_id}")
                                        })
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.unpin_lean_goal(pin_id, cx);
                                            }),
                                        ),
                                    ),
                            ),
                    )
                    .child(
                        v_flex()
                            .p_2()
                            .gap_2()
                            .min_w_0()
                            .child(self.render_snapshot_goals(
                                &format!("pin:{pin_id}"),
                                &pin.snapshot,
                                Some(target),
                                cx,
                                colors,
                            )),
                    )
            }))
            .into_any_element()
    }

    pub(super) fn live_placeholder_message(
        &self,
        live: &LiveGoalState,
    ) -> std::borrow::Cow<'static, str> {
        let file = self.files.get(&live.path);
        let server_active = live.loading
            || file.is_some_and(|f| f.language_server.is_some())
            || (self.lsp.startup_lsp.enabled
                && file
                    .and_then(|f| f.server_project.as_ref())
                    .is_some_and(|proj| match self.lsp.language_servers.get(&proj.key) {
                        Some(LanguageService::Checking { .. }) => true,
                        Some(LanguageService::Session { client, .. }) => {
                            matches!(client.state(), SessionState::Starting | SessionState::Ready)
                        }
                        _ => false,
                    }));
        if server_active {
            t!("lean_infoview.waiting_for_server")
        } else {
            t!("lean_infoview.no_server")
        }
    }

    fn render_live_section(
        &self,
        live: &LiveGoalState,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        if let Some(error) = &live.error {
            return v_flex()
                .min_w_0()
                .gap_2()
                .child(
                    div()
                        .p_2p5()
                        .rounded(px(6.))
                        .bg(colors.danger.opacity(0.1))
                        .border_1()
                        .border_color(colors.danger.opacity(0.35))
                        .text_xs()
                        .text_color(colors.danger)
                        .child(error.clone()),
                )
                .into_any_element();
        }

        let Some(snapshot) = &live.snapshot else {
            let message = self.live_placeholder_message(live);
            return div()
                .id("lean-infoview-live-placeholder")
                .debug_selector(|| "lean-infoview-live-placeholder".into())
                .p_2()
                .text_xs()
                .text_color(colors.muted)
                .child(message)
                .into_any_element();
        };

        let target = LeanCodeTarget {
            path: live.path.clone(),
            position: Position::new(live.line, live.col),
            context: LeanCodeContext::Live,
            push_inspector_history: false,
        };

        let fallback_diags: Vec<InteractiveDiagnostic> = if snapshot.diagnostics.is_empty() {
            self.files
                .get(&live.path)
                .and_then(|file| {
                    file.editor.read(cx).diagnostics().map(|set| {
                        set.iter()
                            .map(|entry| {
                                let severity = match entry.diagnostic.severity {
                                    gpui_component::highlighter::DiagnosticSeverity::Error => {
                                        DiagnosticSeverity::ERROR
                                    }
                                    gpui_component::highlighter::DiagnosticSeverity::Warning => {
                                        DiagnosticSeverity::WARNING
                                    }
                                    gpui_component::highlighter::DiagnosticSeverity::Info => {
                                        DiagnosticSeverity::INFORMATION
                                    }
                                    gpui_component::highlighter::DiagnosticSeverity::Hint => {
                                        DiagnosticSeverity::HINT
                                    }
                                };
                                InteractiveDiagnostic {
                                    range: lsp_types::Range::new(
                                        entry.diagnostic.range.start,
                                        entry.diagnostic.range.end,
                                    ),
                                    full_range: None,
                                    severity: Some(severity),
                                    message: MessageData::Text(
                                        entry.diagnostic.message.to_string(),
                                    ),
                                }
                            })
                            .collect()
                    })
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let diagnostics = if snapshot.diagnostics.is_empty() {
            &fallback_diags
        } else {
            &snapshot.diagnostics
        };

        let cursor_diags: Vec<(usize, &InteractiveDiagnostic)> = diagnostics
            .iter()
            .enumerate()
            .filter(|(_, diag)| diagnostic_covers_line(diag, live.line))
            .collect();

        v_flex()
            .min_w_0()
            .gap_3()
            .child(self.render_snapshot_goals("live", snapshot, Some(target.clone()), cx, colors))
            .when(!cursor_diags.is_empty(), |col| {
                col.child(self.render_cursor_messages_section(
                    &live.path,
                    &cursor_diags,
                    Some(target.clone()),
                    cx,
                    colors,
                ))
            })
            .when(!diagnostics.is_empty(), |col| {
                col.child(self.render_all_messages_section(
                    &live.path,
                    diagnostics,
                    Some(target),
                    cx,
                    colors,
                ))
            })
            .into_any_element()
    }

    fn render_snapshot_goals(
        &self,
        scope: &str,
        snapshot: &LeanInfoSnapshot,
        target: Option<LeanCodeTarget>,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let mut sections: Vec<AnyElement> = Vec::new();

        if snapshot.is_rpc {
            if let Some(goals) = &snapshot.goals {
                let heading = match goals.len() {
                    0 => t!("lean_infoview.goals_accomplished").into_owned(),
                    1 => t!("lean_infoview.one_goal").into_owned(),
                    n => t!("lean_infoview.n_goals", count = n).into_owned(),
                };
                let copy_text = goals_copy_text(goals);
                let header = h_flex()
                    .items_center()
                    .justify_between()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .when(goals.is_empty(), |row| {
                                row.child(
                                    Icon::new(IconName::CircleCheck)
                                        .size(px(13.))
                                        .text_color(cx.theme().success),
                                )
                            })
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(if goals.is_empty() {
                                        cx.theme().success
                                    } else {
                                        colors.muted
                                    })
                                    .child(heading),
                            ),
                    )
                    .when(!copy_text.is_empty(), |row| {
                        row.child(
                            compact_icon_button(
                                SharedString::from(format!("{scope}:copy-goals")),
                                IconName::Copy,
                                t!("lean_infoview.copy_goal"),
                            )
                            .on_click(move |_, window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                                toast::info(window, cx, t!("messages.copied"));
                            }),
                        )
                    });

                sections.push(
                    v_flex()
                        .id(SharedString::from(format!("{scope}:goals")))
                        .debug_selector(|| "lean-infoview-goals".into())
                        .min_w_0()
                        .gap_2()
                        .child(header)
                        .children(goals.iter().enumerate().map(|(ix, goal)| {
                            render_interactive_goal(
                                scope,
                                ix,
                                goal,
                                target.clone(),
                                self,
                                cx,
                                colors,
                            )
                        }))
                        .into_any_element(),
                );
            }

            if let Some(term_goal) = &snapshot.term_goal {
                sections.push(render_interactive_term_goal(
                    scope, term_goal, target, self, cx, colors,
                ));
            }

            if snapshot.goals.is_none() && snapshot.term_goal.is_none() {
                sections.push(
                    div()
                        .text_xs()
                        .text_color(colors.muted)
                        .child(t!("lean_infoview.no_goals"))
                        .into_any_element(),
                );
            }
        } else {
            // Plain fallback mode ($/lean/plainGoal & $/lean/plainTermGoal)
            if let Some(plain_goal) = &snapshot.plain_goal_fallback {
                let text = if !plain_goal.rendered.is_empty() {
                    plain_goal.rendered.clone()
                } else if plain_goal.goals.is_empty() {
                    t!("lean_infoview.goals_accomplished").into_owned()
                } else {
                    plain_goal.goals.join("\n\n")
                };
                sections.push(
                    v_flex()
                        .min_w_0()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .text_color(colors.muted)
                                .child(t!("lean_infoview.tactic_state")),
                        )
                        .child(render_plain_lean_block(self, &text, cx, colors))
                        .into_any_element(),
                );
            }
            if let Some(plain_term) = &snapshot.plain_term_goal_fallback {
                sections.push(
                    v_flex()
                        .min_w_0()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .text_color(colors.muted)
                                .child(t!("lean_infoview.expected_type")),
                        )
                        .child(render_plain_lean_block(self, &plain_term.goal, cx, colors))
                        .into_any_element(),
                );
            }
            if snapshot.plain_goal_fallback.is_none() && snapshot.plain_term_goal_fallback.is_none()
            {
                sections.push(
                    div()
                        .text_xs()
                        .text_color(colors.muted)
                        .child(t!("lean_infoview.no_goals"))
                        .into_any_element(),
                );
            }
        }

        v_flex()
            .min_w_0()
            .gap_2p5()
            .children(sections)
            .into_any_element()
    }

    fn render_cursor_messages_section(
        &self,
        path: &Path,
        diags: &[(usize, &InteractiveDiagnostic)],
        target: Option<LeanCodeTarget>,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        v_flex()
            .id("lean-infoview-cursor-messages")
            .debug_selector(|| "lean-infoview-cursor-messages".into())
            .min_w_0()
            .gap_1p5()
            .child(
                div()
                    .text_xs()
                    .font_semibold()
                    .text_color(colors.muted)
                    .child(t!("lean_infoview.messages_at_cursor")),
            )
            .children(diags.iter().map(|(ix, diag)| {
                self.render_diagnostic_card(
                    &format!("live:diag:{ix}"),
                    path,
                    diag,
                    target.clone(),
                    false,
                    cx,
                    colors,
                )
            }))
            .into_any_element()
    }

    fn render_all_messages_section(
        &self,
        path: &Path,
        diags: &[InteractiveDiagnostic],
        target: Option<LeanCodeTarget>,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let mut errors = 0usize;
        let mut warnings = 0usize;
        let mut infos = 0usize;
        let mut has_sorry = false;
        for diag in diags {
            match diag.severity {
                Some(DiagnosticSeverity::ERROR) => errors += 1,
                Some(DiagnosticSeverity::WARNING) => warnings += 1,
                _ => infos += 1,
            }
            if message_contains_sorry(diag) {
                has_sorry = true;
            }
        }

        let mut indexed: Vec<(usize, &InteractiveDiagnostic)> = diags.iter().enumerate().collect();
        indexed.sort_by_key(|(ix, d)| (d.range.start.line, d.range.start.character, *ix));

        let expanded = self.lean_infoview.all_messages_expanded;
        v_flex()
            .id("lean-infoview-all-messages")
            .debug_selector(|| "lean-infoview-all-messages".into())
            .min_w_0()
            .gap_1p5()
            .pt_1()
            .border_t_1()
            .border_color(colors.border)
            .child(
                h_flex()
                    .id("lean-infoview-all-messages-toggle")
                    .debug_selector(|| "lean-infoview-all-messages-toggle".into())
                    .items_center()
                    .justify_between()
                    .px_1p5()
                    .py_1()
                    .rounded(px(4.))
                    .cursor_pointer()
                    .hover(|s| s.bg(colors.hover))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.lean_infoview.all_messages_expanded =
                            !this.lean_infoview.all_messages_expanded;
                        cx.notify();
                    }))
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Icon::new(if expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .size(px(12.))
                                .text_color(colors.muted),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(colors.ink)
                                    .child(t!("lean_infoview.all_messages", count = diags.len())),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .when(errors > 0, |row| {
                                row.child(
                                    h_flex()
                                        .gap(px(3.))
                                        .text_color(colors.danger)
                                        .child(
                                            Icon::new(IconName::CircleX)
                                                .size(px(12.))
                                                .text_color(colors.danger),
                                        )
                                        .child(errors.to_string()),
                                )
                            })
                            .when(warnings > 0, |row| {
                                row.child(
                                    h_flex()
                                        .gap(px(3.))
                                        .text_color(colors.warning)
                                        .child(
                                            Icon::new(IconName::TriangleAlert)
                                                .size(px(12.))
                                                .text_color(colors.warning),
                                        )
                                        .child(warnings.to_string()),
                                )
                            })
                            .when(has_sorry, |row| {
                                row.child(
                                    div()
                                        .px(px(4.))
                                        .rounded(px(3.))
                                        .bg(colors.warning.opacity(0.18))
                                        .text_color(colors.warning)
                                        .child("sorry"),
                                )
                            })
                            .when(infos > 0, |row| {
                                row.child(
                                    h_flex()
                                        .gap(px(3.))
                                        .text_color(colors.accent)
                                        .child(
                                            Icon::new(IconName::Info)
                                                .size(px(12.))
                                                .text_color(colors.accent),
                                        )
                                        .child(infos.to_string()),
                                )
                            }),
                    ),
            )
            .when(expanded, |col| {
                col.child(
                    v_flex()
                        .min_w_0()
                        .gap_1p5()
                        .children(indexed.into_iter().map(|(ix, diag)| {
                            self.render_diagnostic_card(
                                &format!("msg:diag:{ix}"),
                                path,
                                diag,
                                target.clone(),
                                true,
                                cx,
                                colors,
                            )
                        })),
                )
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_diagnostic_card(
        &self,
        scope: &str,
        path: &Path,
        diag: &InteractiveDiagnostic,
        target: Option<LeanCodeTarget>,
        clickable_jump: bool,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let (icon_name, accent) = match diag.severity {
            Some(DiagnosticSeverity::ERROR) => (IconName::CircleX, colors.danger),
            Some(DiagnosticSeverity::WARNING) => (IconName::TriangleAlert, colors.warning),
            _ => (IconName::Info, colors.accent),
        };
        let is_sorry = message_contains_sorry(diag);
        let line_label = format!(
            "L{}:{}",
            diag.range.start.line + 1,
            diag.range.start.character + 1
        );
        let jump_path = path.to_owned();
        let jump_range = diag.range;

        v_flex()
            .id(SharedString::from(format!("lean-diag-card:{scope}")))
            .debug_selector({
                let scope = scope.to_owned();
                move || format!("lean-infoview-message-row:{scope}")
            })
            .min_w_0()
            .p_2()
            .gap_1()
            .rounded(px(6.))
            .bg(colors.soft.opacity(0.45))
            .border_1()
            .border_color(accent.opacity(0.32))
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(Icon::new(icon_name).size(px(12.)).text_color(accent))
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(accent)
                                    .child(line_label),
                            )
                            .when(is_sorry, |row| {
                                row.child(
                                    div()
                                        .px(px(4.))
                                        .rounded(px(3.))
                                        .bg(colors.warning.opacity(0.2))
                                        .text_xs()
                                        .text_color(colors.warning)
                                        .child("sorry"),
                                )
                            }),
                    )
                    .when(clickable_jump, |row| {
                        row.child(
                            quiet_button(SharedString::from(format!("lean-diag-jump:{scope}")))
                                .debug_selector({
                                    let scope = scope.to_owned();
                                    move || format!("lean-infoview-jump:{scope}")
                                })
                                .with_size(px(18.))
                                .px(px(5.))
                                .label_size(px(11.))
                                .label(t!("lean_infoview.jump"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.jump_to_lean_diagnostic(
                                        &jump_path, jump_range, window, cx,
                                    );
                                })),
                        )
                    }),
            )
            .child(div().min_w_0().text_xs().child(render_message_data(
                scope,
                &diag.message,
                target,
                self,
                cx,
                colors,
            )))
            .into_any_element()
    }
}

fn render_interactive_goal(
    scope: &str,
    goal_ix: usize,
    goal: &InteractiveGoal,
    target: Option<LeanCodeTarget>,
    workspace: &Workspace,
    cx: &Context<Workspace>,
    colors: Palette,
) -> AnyElement {
    let goal_key = format!(
        "{scope}:{goal_ix}:{}",
        goal.mvar_id
            .as_deref()
            .or(goal.user_name.as_deref())
            .unwrap_or("")
    );
    let (normal_hyps, instance_hyps): (Vec<_>, Vec<_>) = goal
        .hyps
        .iter()
        .enumerate()
        .partition(|(_, hyp)| hyp.is_instance != Some(true));

    let instances_expanded = workspace.lean_infoview.show_instances
        || workspace
            .lean_infoview
            .expanded_instance_goals
            .contains(&goal_key);
    let prefix = goal.goal_prefix.as_deref().unwrap_or("\u{22a2} ");

    v_flex()
        .min_w_0()
        .p_2()
        .gap_1()
        .rounded(px(6.))
        .bg(colors.soft.opacity(0.4))
        .border_1()
        .border_color(colors.border)
        .when_some(
            goal.user_name.as_deref().filter(|name| !name.is_empty()),
            |card, name| {
                card.child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(colors.accent)
                        .child(format!("case {name}")),
                )
            },
        )
        .children(normal_hyps.into_iter().map(|(hyp_ix, hyp)| {
            render_hypothesis_row(
                &format!("{scope}:goal:{goal_ix}:hyp:{hyp_ix}"),
                hyp,
                target.clone(),
                workspace,
                cx,
                colors,
            )
        }))
        .when(!instance_hyps.is_empty(), |card| {
            let toggle_key = goal_key.clone();
            let count = instance_hyps.len();
            let toggle_row = h_flex()
                .id(SharedString::from(format!(
                    "lean-infoview-instances-toggle:{goal_key}"
                )))
                .debug_selector({
                    let goal_key = goal_key.clone();
                    move || format!("lean-infoview-instances-toggle:{goal_key}")
                })
                .items_center()
                .gap_1()
                .px_1p5()
                .py(px(2.))
                .rounded(px(4.))
                .bg(colors.soft)
                .cursor_pointer()
                .hover(|s| s.bg(colors.hover))
                .text_xs()
                .text_color(colors.muted)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this
                        .lean_infoview
                        .expanded_instance_goals
                        .remove(&toggle_key)
                    {
                        this.lean_infoview
                            .expanded_instance_goals
                            .insert(toggle_key.clone());
                    }
                    cx.notify();
                }))
                .child(
                    Icon::new(if instances_expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .size(px(11.))
                    .text_color(colors.muted),
                )
                .child(if instances_expanded {
                    t!("lean_infoview.hide_instances", count = count).into_owned()
                } else {
                    t!("lean_infoview.show_instances", count = count).into_owned()
                });

            card.child(toggle_row).when(instances_expanded, |card| {
                card.child(
                    v_flex()
                        .min_w_0()
                        .pl_2()
                        .gap_0p5()
                        .border_l_2()
                        .border_color(colors.border)
                        .children(instance_hyps.into_iter().map(|(hyp_ix, hyp)| {
                            render_hypothesis_row(
                                &format!("{scope}:goal:{goal_ix}:inst:{hyp_ix}"),
                                hyp,
                                target.clone(),
                                workspace,
                                cx,
                                colors,
                            )
                        })),
                )
            })
        })
        .child(
            h_flex()
                .min_w_0()
                .items_start()
                .gap_1()
                .pt_1()
                .border_t_1()
                .border_color(colors.border.opacity(0.75))
                .text_size(px(12.5))
                .font_family(ui_code_font(cx))
                .child(
                    div()
                        .flex_shrink_0()
                        .font_semibold()
                        .text_color(colors.accent)
                        .child(prefix.to_owned()),
                )
                .child(div().flex_1().min_w_0().child(render_code_with_infos(
                    format!("{scope}:goal:{goal_ix}:type"),
                    &goal.type_,
                    target,
                    workspace,
                    cx,
                    colors,
                ))),
        )
        .into_any_element()
}

fn render_interactive_term_goal(
    scope: &str,
    term_goal: &InteractiveTermGoal,
    target: Option<LeanCodeTarget>,
    workspace: &Workspace,
    cx: &Context<Workspace>,
    colors: Palette,
) -> AnyElement {
    let as_goal = InteractiveGoal {
        hyps: term_goal.hyps.clone(),
        type_: term_goal.type_.clone(),
        user_name: None,
        goal_prefix: Some("\u{22a2} ".to_owned()),
        mvar_id: Some("term-goal".to_owned()),
        ctx: term_goal.ctx.clone(),
    };
    v_flex()
        .id(SharedString::from(format!("{scope}:term-goal")))
        .debug_selector(|| "lean-infoview-term-goal".into())
        .min_w_0()
        .gap_1()
        .child(
            div()
                .text_xs()
                .font_semibold()
                .text_color(colors.muted)
                .child(t!("lean_infoview.expected_type")),
        )
        .child(render_interactive_goal(
            &format!("{scope}:term"),
            0,
            &as_goal,
            target,
            workspace,
            cx,
            colors,
        ))
        .into_any_element()
}

fn render_hypothesis_row(
    id_prefix: &str,
    hyp: &InteractiveHypothesisBundle,
    target: Option<LeanCodeTarget>,
    workspace: &Workspace,
    cx: &Context<Workspace>,
    colors: Palette,
) -> AnyElement {
    let inserted = hyp.is_inserted == Some(true);
    let removed = hyp.is_removed == Some(true);
    let success = cx.theme().success;
    let names = hyp.names.join(" ");

    h_flex()
        .id(SharedString::from(id_prefix.to_owned()))
        .debug_selector({
            let id_prefix = id_prefix.to_owned();
            move || id_prefix.clone()
        })
        .min_w_0()
        .items_start()
        .gap_1()
        .px_1()
        .py(px(1.))
        .rounded(px(3.))
        .text_size(px(12.5))
        .font_family(ui_code_font(cx))
        .when(inserted, |row| {
            row.bg(success.opacity(0.12))
                .border_l_2()
                .border_color(success)
        })
        .when(removed, |row| {
            row.bg(colors.danger.opacity(0.08))
                .opacity(0.65)
                .line_through()
        })
        .when(!names.is_empty(), |row| {
            row.child(
                div()
                    .flex_shrink_0()
                    .font_semibold()
                    .text_color(if inserted {
                        success
                    } else if removed {
                        colors.muted
                    } else {
                        colors.ink
                    })
                    .child(names),
            )
            .child(div().flex_shrink_0().text_color(colors.muted).child(":"))
        })
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(render_code_with_infos(
                    format!("{id_prefix}:type"),
                    &hyp.type_,
                    target.clone(),
                    workspace,
                    cx,
                    colors,
                ))
                .when_some(hyp.val.as_ref(), |col, val| {
                    col.child(
                        h_flex()
                            .min_w_0()
                            .items_start()
                            .gap_1()
                            .child(div().flex_shrink_0().text_color(colors.muted).child(":="))
                            .child(div().flex_1().min_w_0().child(render_code_with_infos(
                                format!("{id_prefix}:val"),
                                val,
                                target,
                                workspace,
                                cx,
                                colors,
                            ))),
                    )
                }),
        )
        .into_any_element()
}

fn render_plain_lean_block(
    workspace: &Workspace,
    text: &str,
    cx: &Context<Workspace>,
    colors: Palette,
) -> AnyElement {
    let code = CodeWithInfos::Text(text.to_owned());
    div()
        .min_w_0()
        .p_2()
        .rounded(px(6.))
        .bg(colors.soft.opacity(0.4))
        .border_1()
        .border_color(colors.border)
        .text_size(px(12.5))
        .child(render_code_with_infos(
            format!("plain:{}", text.len()),
            &code,
            None,
            workspace,
            cx,
            colors,
        ))
        .into_any_element()
}

fn goals_copy_text(goals: &[InteractiveGoal]) -> String {
    goals
        .iter()
        .map(InteractiveGoal::plain_text)
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn snapshot_copy_text(snapshot: &LeanInfoSnapshot) -> String {
    let mut parts = Vec::new();
    if let Some(goals) = &snapshot.goals {
        let text = goals_copy_text(goals);
        if !text.is_empty() {
            parts.push(text);
        }
    }
    if let Some(term_goal) = &snapshot.term_goal {
        parts.push(term_goal.plain_text());
    }
    if let Some(plain) = &snapshot.plain_goal_fallback {
        if !plain.rendered.is_empty() {
            parts.push(plain.rendered.clone());
        } else if !plain.goals.is_empty() {
            parts.push(plain.goals.join("\n\n"));
        }
    }
    if let Some(plain_term) = &snapshot.plain_term_goal_fallback {
        parts.push(plain_term.goal.clone());
    }
    parts.join("\n\n")
}

#[cfg(test)]
mod tests;

use std::{
    cell::RefCell,
    collections::HashSet,
    path::{Path, PathBuf},
    rc::Rc,
    time::Instant,
};

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, ElementExt as _, Placement, Sizable as _, StyledExt,
    button::{ButtonCustomVariant, ButtonVariants as _},
    h_flex,
    input::{Enter as InputEnter, Escape as InputEscape, Input, MoveDown, MoveUp},
    popover::{Popover, PopoverState},
    spinner::Spinner,
    text::{TextView, TextViewState, TextViewStyle},
    tooltip::{
        ManagedTooltipExt as _, Positioner, TooltipRequest, hide_managed_tooltip,
        show_managed_tooltip,
    },
    v_flex,
};
use gpui_kit_assets::IconName;
use rust_i18n::t;

use crate::{
    agent::{
        AgentProtocol, AgentSessionSummary,
        session_index::{PreviewRole, SessionPreviewMessage, extract_match_snippet},
    },
    workspace::{
        Palette, Workspace, action_button, compact_icon_button, file_name, git_time, icon,
        pane_scrollbar, quiet_button, search_field_background,
    },
};

use super::BackgroundSessionIndicator;

const SESSION_PICKER_LOAD_MORE_THRESHOLD: Pixels = px(48.);

#[derive(Default)]
pub(crate) struct SessionPickerKeyboardPreview {
    pending_key: Rc<RefCell<Option<String>>>,
}

impl SessionPickerKeyboardPreview {
    pub(crate) fn clear(&mut self) {
        self.pending_key.borrow_mut().take();
    }
}
const HOVER_PREVIEW_MARGIN: Pixels = px(8.);
const HOVER_PREVIEW_GAP: Pixels = px(10.);
const HOVER_PREVIEW_WIDTH: Pixels = px(340.);
const HOVER_PREVIEW_ARROW_INSET: Pixels = px(16.);

pub(super) struct PartitionedSession {
    pub(super) summary: AgentSessionSummary,
    pub(super) worktree_name: Option<String>,
    pub(super) is_main_worktree: bool,
    pub(super) is_other_project: bool,
    pub(super) content_indexed: bool,
    pub(super) tail_messages: Vec<SessionPreviewMessage>,
    pub(super) edited_files: Vec<String>,
    pub(super) match_snippet: Option<String>,
}

fn normalize_string_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

fn normalize_session_path(path: &Path, is_remote: bool) -> PathBuf {
    if is_remote {
        let raw = crate::remote::SshTarget::parse(path)
            .ok()
            .flatten()
            .map_or_else(|| path.to_path_buf(), |target| target.path);
        normalize_string_path(&raw)
    } else {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        crate::paths::simplified(&canonical)
    }
}

pub(super) fn session_row_key(summary: &AgentSessionSummary) -> String {
    if !summary.id.trim().is_empty() {
        summary.id.clone()
    } else {
        summary.path.to_string_lossy().into_owned()
    }
}

pub(super) fn compact_folder_badge(cwd: &Path) -> String {
    let mut parts: Vec<String> = cwd
        .components()
        .filter_map(|comp| match comp {
            std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    if parts.len() > 2 {
        parts.drain(..parts.len() - 2);
    }
    if parts.is_empty() {
        crate::paths::display(cwd)
    } else {
        parts.join("/")
    }
}

pub(super) fn format_session_meta_text(summary: &AgentSessionSummary, now_secs: i64) -> String {
    if summary.updated_at_ms > 0 {
        let updated_secs = (summary.updated_at_ms / 1000) as i64;
        let age = git_time::relative_age((now_secs - updated_secs).max(0));
        if summary.message_count == 0 {
            age.into_owned()
        } else {
            let count_text = if summary.message_count == 1 {
                t!("agent.session_messages_one", count = 1).into_owned()
            } else {
                t!(
                    "agent.session_messages_other",
                    count = summary.message_count
                )
                .into_owned()
            };
            format!("{age} · {count_text}")
        }
    } else if summary.message_count == 1 {
        t!("agent.session_messages_one", count = 1).into_owned()
    } else {
        t!(
            "agent.session_messages_other",
            count = summary.message_count
        )
        .into_owned()
    }
}

impl Workspace {
    pub(super) fn is_agent_session_starred(&self, summary: &AgentSessionSummary) -> bool {
        let key = session_row_key(summary);
        self.session.agent_starred_sessions.contains(&key)
            || (!summary.id.trim().is_empty()
                && summary
                    .path
                    .to_str()
                    .is_some_and(|p| self.session.agent_starred_sessions.contains(p)))
    }

    pub(super) fn toggle_agent_session_star(&mut self, row_key: String, cx: &mut Context<Self>) {
        if !self.session.agent_starred_sessions.remove(&row_key) {
            self.session.agent_starred_sessions.insert(row_key);
        }
        self.window_session.session_revision += 1;
        self.sync_session_picker_selection(cx);
        self.sync_session_manager_selection(cx);
        cx.notify();
    }

    pub(super) fn session_display_title(&self, summary: &AgentSessionSummary) -> String {
        self.session
            .agent_session_titles
            .get(&summary.id)
            .filter(|t| !t.trim().is_empty())
            .or_else(|| {
                summary
                    .path
                    .to_str()
                    .and_then(|p| self.session.agent_session_titles.get(p))
                    .filter(|t| !t.trim().is_empty())
            })
            .cloned()
            .unwrap_or_else(|| summary.title.clone())
    }

    pub(super) fn partitioned_sessions_for_query(
        &self,
        raw_query: &str,
    ) -> (Vec<PartitionedSession>, Vec<PartitionedSession>) {
        let trimmed_query = raw_query.trim();
        let query_lower = trimmed_query.to_lowercase();
        let tokens: Vec<String> = query_lower
            .split_whitespace()
            .filter(|t| !t.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        let is_remote = self.repository.as_ref().is_some_and(|r| r.ssh.is_some());
        let raw_roots: Vec<(PathBuf, Option<String>, bool)> =
            if !self.agent_panel.picker_worktree_roots.is_empty() {
                self.agent_panel.picker_worktree_roots.clone()
            } else if let Some(repo) = &self.repository {
                vec![(repo.root.clone(), Some(repo.branch.clone()), true)]
            } else {
                Vec::new()
            };
        let norm_roots: Vec<(PathBuf, Option<String>, bool)> = raw_roots
            .into_iter()
            .map(|(root, label, is_main)| {
                (normalize_session_path(&root, is_remote), label, is_main)
            })
            .collect();

        let search_hits_by_id: std::collections::HashMap<
            &str,
            &crate::agent::session_index::IndexedSessionRecord,
        > = if !tokens.is_empty()
            && self
                .agent_panel
                .session_search_query_applied
                .eq_ignore_ascii_case(trimmed_query)
        {
            self.agent_panel
                .session_search_results
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .map(|rec| (rec.summary.id.as_str(), rec))
                .collect()
        } else {
            std::collections::HashMap::new()
        };

        let mut seen_ids = HashSet::new();
        let mut seen_paths = HashSet::new();
        let mut candidates: Vec<(
            AgentSessionSummary,
            bool,
            Vec<SessionPreviewMessage>,
            Vec<String>,
            Option<String>,
        )> = Vec::new();

        let summary_matches_in_memory =
            |summary: &AgentSessionSummary,
             indexed: Option<&crate::agent::session_index::IndexedSessionRecord>|
             -> (bool, Option<String>) {
                if tokens.is_empty() {
                    return (true, None);
                }
                if let Some(hit) = search_hits_by_id.get(summary.id.as_str()) {
                    return (true, hit.match_snippet.clone());
                }
                let display_title = self.session_display_title(summary).to_lowercase();
                let title_lower = summary.title.to_lowercase();
                let id_lower = summary.id.to_lowercase();
                let wt_lower = summary
                    .worktree_name
                    .as_deref()
                    .unwrap_or("")
                    .to_lowercase();
                let cwd_lower = summary.cwd.to_string_lossy().to_lowercase();
                let tail_text = indexed
                    .map(|r| {
                        r.tail_messages
                            .iter()
                            .map(|m| m.text.as_str())
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();
                let tail_lower = tail_text.to_lowercase();
                let edited_lower = indexed
                    .map(|r| r.edited_files.join(" ").to_lowercase())
                    .unwrap_or_default();

                let matched = display_title.contains(&query_lower)
                    || title_lower.contains(&query_lower)
                    || id_lower.contains(&query_lower)
                    || wt_lower.contains(&query_lower)
                    || cwd_lower.contains(&query_lower)
                    || ((!tail_lower.is_empty() || !edited_lower.is_empty())
                        && tokens
                            .iter()
                            .all(|tok| tail_lower.contains(tok) || edited_lower.contains(tok)));
                if !matched {
                    return (false, None);
                }
                let snippet = indexed
                    .and_then(|r| extract_match_snippet(&tail_text, &r.edited_files, &tokens));
                (true, snippet)
            };

        for summary in &self.agent_panel.sessions {
            let indexed = self.agent_panel.indexed_sessions.get(&summary.id);
            let (matched, snippet) = summary_matches_in_memory(summary, indexed);
            if !matched {
                continue;
            }
            let mut summary = summary.clone();
            if summary.updated_at_ms == 0
                && let Some(indexed_ts) = indexed
                    .map(|r| r.summary.updated_at_ms)
                    .filter(|ts| *ts > 0)
            {
                summary.updated_at_ms = indexed_ts;
            }
            seen_ids.insert(summary.id.clone());
            seen_paths.insert(summary.path.clone());
            candidates.push((
                summary,
                indexed.is_some_and(|r| r.content_indexed),
                indexed.map(|r| r.tail_messages.clone()).unwrap_or_default(),
                indexed.map(|r| r.edited_files.clone()).unwrap_or_default(),
                snippet,
            ));
        }

        if tokens.is_empty() {
            let sessions_has_timestamps = candidates.iter().any(|(s, ..)| s.updated_at_ms > 0);
            for rec in &self.agent_panel.indexed_catalog {
                if seen_ids.contains(&rec.summary.id) || seen_paths.contains(&rec.summary.path) {
                    continue;
                }
                seen_ids.insert(rec.summary.id.clone());
                seen_paths.insert(rec.summary.path.clone());
                let entry = (
                    rec.summary.clone(),
                    rec.content_indexed,
                    rec.tail_messages.clone(),
                    rec.edited_files.clone(),
                    None,
                );
                if sessions_has_timestamps && rec.summary.updated_at_ms > 0 {
                    if let Some(pos) = candidates
                        .iter()
                        .position(|(s, ..)| s.updated_at_ms < rec.summary.updated_at_ms)
                    {
                        candidates.insert(pos, entry);
                    } else {
                        candidates.push(entry);
                    }
                } else if !sessions_has_timestamps && self.is_current_session_summary(&rec.summary)
                {
                    candidates.insert(0, entry);
                } else {
                    candidates.push(entry);
                }
            }
        } else {
            if let Some(results) = self
                .agent_panel
                .session_search_results
                .as_ref()
                .filter(|_| {
                    self.agent_panel
                        .session_search_query_applied
                        .eq_ignore_ascii_case(trimmed_query)
                })
            {
                for rec in results {
                    if seen_ids.contains(&rec.summary.id) || seen_paths.contains(&rec.summary.path)
                    {
                        continue;
                    }
                    seen_ids.insert(rec.summary.id.clone());
                    seen_paths.insert(rec.summary.path.clone());
                    candidates.push((
                        rec.summary.clone(),
                        rec.content_indexed,
                        rec.tail_messages.clone(),
                        rec.edited_files.clone(),
                        rec.match_snippet.clone(),
                    ));
                }
            }
            // Also check local title overrides on indexed_catalog entries not yet matched.
            for rec in &self.agent_panel.indexed_catalog {
                if seen_ids.contains(&rec.summary.id) || seen_paths.contains(&rec.summary.path) {
                    continue;
                }
                let (matched, snippet) = summary_matches_in_memory(&rec.summary, Some(rec));
                if !matched {
                    continue;
                }
                seen_ids.insert(rec.summary.id.clone());
                seen_paths.insert(rec.summary.path.clone());
                candidates.push((
                    rec.summary.clone(),
                    rec.content_indexed,
                    rec.tail_messages.clone(),
                    rec.edited_files.clone(),
                    snippet,
                ));
            }
        }

        let mut current_project = Vec::new();
        let mut other_projects = Vec::new();

        for (summary, content_indexed, tail_messages, edited_files, match_snippet) in candidates {
            let matched_root = if summary.cwd.as_os_str().is_empty() {
                None
            } else {
                let norm_cwd = normalize_session_path(&summary.cwd, is_remote);
                norm_roots
                    .iter()
                    .filter(|(root, _, _)| norm_cwd == *root || norm_cwd.starts_with(root))
                    .max_by_key(|(root, _, _)| root.as_os_str().len())
            };

            if let Some((_, wt_label, is_main)) = matched_root {
                current_project.push(PartitionedSession {
                    worktree_name: summary.worktree_name.clone().or_else(|| wt_label.clone()),
                    is_main_worktree: summary.is_main_worktree || *is_main,
                    is_other_project: false,
                    summary,
                    content_indexed,
                    tail_messages,
                    edited_files,
                    match_snippet,
                });
            } else {
                other_projects.push(PartitionedSession {
                    worktree_name: summary.worktree_name.clone(),
                    is_main_worktree: summary.is_main_worktree,
                    is_other_project: true,
                    summary,
                    content_indexed,
                    tail_messages,
                    edited_files,
                    match_snippet,
                });
            }
        }

        current_project.sort_by_key(|item| !self.is_agent_session_starred(&item.summary));
        other_projects.sort_by_key(|item| !self.is_agent_session_starred(&item.summary));

        (current_project, other_projects)
    }

    fn partitioned_agent_sessions(
        &self,
        cx: &App,
    ) -> (Vec<PartitionedSession>, Vec<PartitionedSession>) {
        let query = self.agent_panel.session_filter.read(cx).value().to_string();
        self.partitioned_sessions_for_query(&query)
    }

    pub(super) fn is_current_session_summary(&self, summary: &AgentSessionSummary) -> bool {
        let active_session_file = self.agent_panel.snapshot.session_file.as_deref();
        let active_session_id = self
            .agent_panel
            .snapshot
            .session_id
            .as_deref()
            .filter(|id| !id.trim().is_empty());
        let active_session_key = self.agent_panel.active_session_key.as_deref();
        active_session_file.is_some_and(|p| p == summary.path.as_path())
            || active_session_key.is_some_and(|p| p == summary.path.as_path())
            || active_session_id.is_some_and(|id| id == summary.id)
    }

    pub(super) fn current_session_index_in(
        &self,
        displayed: &[PartitionedSession],
    ) -> Option<usize> {
        displayed
            .iter()
            .position(|item| self.is_current_session_summary(&item.summary))
    }

    pub(super) fn sync_session_picker_selection(&mut self, cx: &App) {
        let query = self.agent_panel.session_filter.read(cx).value().to_string();
        let (mut current_project, other_projects) = self.partitioned_sessions_for_query(&query);
        if self.agent_panel.sessions_show_all_projects && !other_projects.is_empty() {
            current_project.extend(other_projects);
        }
        let displayed = current_project;
        if displayed.is_empty() {
            self.agent_panel.session_picker_selected = None;
            return;
        }
        if let Some(pinned) = &self.agent_panel.session_picker_pinned_key {
            self.agent_panel.session_picker_selected = displayed
                .iter()
                .position(|item| session_row_key(&item.summary) == *pinned)
                .or_else(|| {
                    self.agent_panel
                        .session_picker_selected
                        .map(|idx| idx.min(displayed.len() - 1))
                });
        } else if query.trim().is_empty() {
            self.agent_panel.session_picker_selected = self.current_session_index_in(&displayed);
        } else {
            self.agent_panel.session_picker_selected = self
                .agent_panel
                .session_picker_selected
                .map(|idx| idx.min(displayed.len() - 1))
                .or(Some(0));
        }
    }

    fn visible_agent_sessions(&self, cx: &App) -> Vec<PartitionedSession> {
        let (mut current_project, other_projects) = self.partitioned_agent_sessions(cx);
        if self.agent_panel.sessions_show_all_projects && !other_projects.is_empty() {
            current_project.extend(other_projects);
        }
        current_project
    }

    pub(super) fn visible_agent_session_count(&self, cx: &App) -> usize {
        self.visible_agent_sessions(cx).len()
    }

    fn move_agent_session_picker_selection(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (current_project, other_projects) = self.partitioned_agent_sessions(cx);
        let current_count = current_project.len();
        let has_other_projects = !other_projects.is_empty();
        let show_all = self.agent_panel.sessions_show_all_projects && has_other_projects;
        window.prevent_default();
        cx.stop_propagation();
        let mut displayed = current_project;
        if show_all {
            displayed.extend(other_projects);
        }
        let count = displayed.len();
        if count == 0 {
            return;
        }
        let next = match self.agent_panel.session_picker_selected {
            None => {
                if delta >= 0 {
                    0
                } else {
                    count - 1
                }
            }
            Some(current) => {
                let current = current.min(count - 1);
                if delta >= 0 {
                    (current + 1) % count
                } else if current == 0 {
                    count - 1
                } else {
                    current - 1
                }
            }
        };
        self.agent_panel.session_picker_pending_scroll_sync = false;
        self.agent_panel.session_picker_selected = Some(next);
        let row_key = displayed
            .get(next)
            .map(|item| session_row_key(&item.summary));
        self.agent_panel.session_picker_pinned_key = row_key.clone();
        *self
            .agent_panel
            .session_picker_keyboard_preview
            .pending_key
            .borrow_mut() = row_key;
        let scroll_idx = if show_all && has_other_projects && next >= current_count {
            next + 1
        } else {
            next
        };
        self.agent_panel
            .session_picker_scroll
            .scroll_to_item(scroll_idx);
        if delta > 0 && next + 3 >= count && self.agent_panel.sessions_next_cursor.is_some() {
            self.load_more_agent_sessions(cx);
        }
        cx.notify();
    }

    pub(super) fn render_agent_session_picker(
        &mut self,
        workspace: WeakEntity<Self>,
        popup: WeakEntity<PopoverState>,
        window: &Window,
        cx: &mut Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let show_worktree_badge = self.agent_panel.picker_worktree_count > 1;
        let active_profile = self.active_agent_profile();
        let is_remote = self.repository.as_ref().is_some_and(|r| r.ssh.is_some());
        let active_running = self.agent_panel.is_streaming_or_active();
        let active_attention = self.agent_panel.needs_attention();
        let now_secs = git_time::unix_now();
        let body_size = cx.theme().font_size;
        let meta_size = (body_size - px(1.)).max(px(11.));
        let micro_size = (body_size - px(1.5)).max(px(10.5));
        let width = (self.agent_rail_width(window) - px(16.))
            .max(px(240.))
            .min(px(360.))
            .min((window.viewport_size().width - px(24.)).max(px(200.)));

        let (current_project, other_projects) = self.partitioned_agent_sessions(cx);
        let current_count = current_project.len();
        let total_count = current_count + other_projects.len();
        let has_other_projects = !other_projects.is_empty();
        let show_all = self.agent_panel.sessions_show_all_projects && has_other_projects;

        let mut displayed = current_project;
        if show_all {
            displayed.extend(other_projects);
        }
        let selected_idx = self
            .agent_panel
            .session_picker_selected
            .filter(|_| !displayed.is_empty())
            .map(|idx| idx.min(displayed.len() - 1));

        let move_down_ws = workspace.clone();
        let move_up_ws = workspace.clone();
        let enter_ws = workspace.clone();
        let enter_popup = popup.clone();
        let escape_ws = workspace.clone();
        let escape_popup = popup.clone();
        let refresh_ws = workspace.clone();
        let manage_ws = workspace.clone();
        let manage_popup = popup.clone();
        let this_proj_ws = workspace.clone();
        let all_proj_ws = workspace.clone();
        let load_more_ws = workspace.clone();
        let list_scroll_ws = workspace.clone();
        let list_mouse_ws = workspace.clone();
        let scroll_canvas_ws = workspace.clone();
        let scroll_wheel_ws = workspace.clone();

        let keyboard_pending_cell = self
            .agent_panel
            .session_picker_keyboard_preview
            .pending_key
            .clone();

        let render_row = |idx: usize, item: PartitionedSession| {
            let summary = &item.summary;
            let row_key = session_row_key(summary);
            let is_starred = self.is_agent_session_starred(summary);
            let star_key = row_key.clone();
            let star_sid = summary.id.clone();
            let is_current = self.is_current_session_summary(summary);
            let bg_status = (!is_current)
                .then(|| self.background_session_status(&active_profile.id, summary))
                .flatten();
            let status_dot_color = if is_current {
                Some(if active_attention {
                    colors.warning
                } else if active_running {
                    colors.accent
                } else {
                    cx.theme().success
                })
            } else {
                match bg_status {
                    Some(BackgroundSessionIndicator::Attention) => Some(colors.warning),
                    Some(BackgroundSessionIndicator::Running) => Some(colors.accent),
                    Some(BackgroundSessionIndicator::Unread) => Some(colors.accent.opacity(0.85)),
                    Some(BackgroundSessionIndicator::Idle) => Some(colors.muted.opacity(0.65)),
                    None => None,
                }
            };
            let is_streaming_row = (is_current && active_running)
                || matches!(bg_status, Some(BackgroundSessionIndicator::Running));
            let supports_delete = (!is_remote && active_profile.protocol == AgentProtocol::PiRpc)
                || self.agent_panel.capabilities.supports_session_delete;
            let can_delete = supports_delete && !is_streaming_row;
            let del_path = summary.path.clone();
            let is_confirm_delete = self
                .agent_panel
                .pending_delete_session
                .as_ref()
                .is_some_and(|(p, exp)| *p == del_path && *exp > Instant::now());
            let path = summary.path.clone();
            let session_id = summary.id.clone();
            let badge_sid = summary.id.clone();
            let title = self.session_display_title(summary);
            let worktree_badge = (!item.is_other_project && show_worktree_badge).then(|| {
                let label = if item.is_main_worktree {
                    item.worktree_name
                        .clone()
                        .unwrap_or_else(|| t!("agent.main_worktree").into_owned())
                } else {
                    item.worktree_name.clone().unwrap_or_default()
                };
                (item.is_main_worktree, label)
            });
            let folder_badge = (item.is_other_project && !summary.cwd.as_os_str().is_empty())
                .then(|| compact_folder_badge(&summary.cwd));
            let meta_text = format_session_meta_text(summary, now_secs);
            let match_snippet = item.match_snippet.clone();

            let preview_content = SessionHoverPreviewContent {
                title: title.clone().into(),
                meta: meta_text.clone().into(),
                match_snippet: match_snippet.clone().map(Into::into),
                tail_messages: item.tail_messages.clone(),
                edited_files: item.edited_files.clone(),
                content_indexed: item.content_indexed,
            };

            let is_selected = selected_idx == Some(idx);
            let group_id = SharedString::from(format!("agent-session-row-group:{row_key}"));
            let row_ws = workspace.clone();
            let row_popup = popup.clone();
            let pending_cell = keyboard_pending_cell.clone();
            let prepaint_key = row_key.clone();
            let keyboard_content = preview_content.clone();
            let row = h_flex()
                .id(SharedString::from(format!("agent-session-row:{row_key}")))
                .debug_selector(move || format!("agent-session-row:{session_id}"))
                .group(group_id.clone())
                .w_full()
                .px_2()
                .py_1p5()
                .gap_2()
                .items_center()
                .rounded(px(5.))
                .cursor_pointer()
                .when(is_selected, |row| row.bg(colors.selection_bg()))
                .when(!is_selected && is_current, |row| {
                    row.bg(colors.current_bg())
                })
                .when(!is_selected, |row| row.hover(|s| s.bg(colors.hover)))
                .when(is_selected, |row| {
                    row.on_prepaint(move |bounds, window, cx| {
                        let matches = pending_cell
                            .borrow()
                            .as_deref()
                            .is_some_and(|key| key == prepaint_key.as_str());
                        if !matches {
                            return;
                        }
                        pending_cell.borrow_mut().take();
                        let Some((placement, width, target, corner, position)) =
                            compute_session_preview_layout(bounds, window)
                        else {
                            window.defer(cx, |window, cx| {
                                hide_managed_tooltip(window, cx);
                            });
                            return;
                        };
                        let layer = window.prepaint_priority();
                        let content = keyboard_content.clone();
                        window.defer(cx, move |window, cx| {
                            let request = TooltipRequest::new(bounds, move |_, cx| {
                                build_session_hover_preview(
                                    content.clone(),
                                    colors,
                                    placement,
                                    width,
                                    target,
                                    cx,
                                )
                                .into()
                            })
                            .with_positioner(move || {
                                Positioner::corner(corner, position).margin(HOVER_PREVIEW_MARGIN)
                            })
                            .above_layer(layer)
                            .paint_only();
                            show_managed_tooltip(request, window, cx);
                        });
                    })
                })
                .on_click(move |_, window, cx| {
                    _ = row_ws.update(cx, |this, cx| {
                        this.switch_agent_session(path.clone(), window, cx);
                    });
                    _ = row_popup.update(cx, |state, cx| state.dismiss(window, cx));
                })
                .child(
                    div()
                        .w(px(8.))
                        .flex_shrink_0()
                        .flex()
                        .justify_center()
                        .when_some(status_dot_color, |dot, color| {
                            dot.child(div().size(px(6.)).rounded_full().bg(color))
                        }),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            h_flex()
                                .min_w_0()
                                .gap_1p5()
                                .items_center()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(meta_size)
                                        .when(is_selected || is_current, |t| t.font_semibold())
                                        .when(!is_selected && !is_current, |t| t.font_medium())
                                        .text_color(colors.ink)
                                        .truncate()
                                        .child(title),
                                )
                                .when_some(folder_badge, |row, folder| {
                                    row.child(
                                        h_flex()
                                            .flex_shrink_0()
                                            .h(px(16.))
                                            .items_center()
                                            .gap_1()
                                            .px_1p5()
                                            .rounded(px(4.))
                                            .bg(colors.soft)
                                            .text_size(micro_size)
                                            .text_color(colors.muted)
                                            .child(icon(IconName::Folder, colors.muted, 10.))
                                            .child(
                                                div()
                                                    .max_w(px(100.))
                                                    .line_height(relative(1.0))
                                                    .truncate()
                                                    .child(folder),
                                            ),
                                    )
                                })
                                .when_some(worktree_badge, |row, (is_main, label)| {
                                    let badge_icon = if is_main {
                                        IconName::FolderGit2
                                    } else {
                                        IconName::GitBranch
                                    };
                                    row.child(
                                        h_flex()
                                            .debug_selector(move || {
                                                format!("agent-session-worktree-badge:{badge_sid}")
                                            })
                                            .flex_shrink_0()
                                            .h(px(16.))
                                            .items_center()
                                            .gap_1()
                                            .px_1p5()
                                            .rounded(px(4.))
                                            .bg(colors.soft)
                                            .text_size(micro_size)
                                            .text_color(colors.muted)
                                            .child(icon(badge_icon, colors.muted, 10.))
                                            .when(!label.is_empty(), |b| {
                                                b.child(
                                                    div()
                                                        .max_w(px(90.))
                                                        .line_height(relative(1.0))
                                                        .truncate()
                                                        .child(label),
                                                )
                                            }),
                                    )
                                }),
                        )
                        .when_some(match_snippet, |col, snippet| {
                            col.child(
                                div()
                                    .w_full()
                                    .truncate()
                                    .text_size(micro_size)
                                    .text_color(colors.accent)
                                    .child(snippet),
                            )
                        })
                        .child(
                            h_flex()
                                .min_w_0()
                                .min_h(px(18.))
                                .gap_1p5()
                                .items_center()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(micro_size)
                                        .text_color(colors.muted)
                                        .child(meta_text),
                                )
                                .child({
                                    let star_ws = workspace.clone();
                                    let star_label = if is_starred {
                                        t!("agent.unstar_session")
                                    } else {
                                        t!("agent.star_session")
                                    };
                                    let star_fg = if is_starred {
                                        colors.warning
                                    } else {
                                        colors.muted
                                    };
                                    compact_icon_button(
                                        SharedString::from(format!("agent-session-star:{row_key}")),
                                        IconName::Star,
                                        star_label,
                                    )
                                    .debug_selector(move || {
                                        format!("agent-session-star:{star_sid}")
                                    })
                                    .size(px(18.))
                                    .flex_shrink_0()
                                    .custom(
                                        ButtonCustomVariant::new(cx)
                                            .foreground(star_fg)
                                            .hover(if is_starred {
                                                colors.warning.alpha(0.14)
                                            } else {
                                                colors.hover
                                            })
                                            .active(if is_starred {
                                                colors.warning.alpha(0.22)
                                            } else {
                                                colors.soft
                                            }),
                                    )
                                    .when(!is_starred, |b| {
                                        b.opacity(0.0)
                                            .group_hover(group_id.clone(), |b| b.opacity(0.85))
                                    })
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(
                                        move |_, _, cx| {
                                            cx.stop_propagation();
                                            _ = star_ws.update(cx, |this, cx| {
                                                this.toggle_agent_session_star(
                                                    star_key.clone(),
                                                    cx,
                                                );
                                            });
                                        },
                                    )
                                })
                                .when(can_delete, |row| {
                                    let del_ws = workspace.clone();
                                    if is_confirm_delete {
                                        row.child(
                                            action_button(SharedString::from(format!(
                                                "agent-session-delete-confirm:{row_key}"
                                            )))
                                            .debug_selector(move || {
                                                format!("agent-session-delete-confirm:{idx}")
                                            })
                                            .danger()
                                            .xsmall()
                                            .h(px(18.))
                                            .px_1p5()
                                            .flex_shrink_0()
                                            .label(t!("agent.confirm_delete"))
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation()
                                            })
                                            .on_click(move |_, window, cx| {
                                                cx.stop_propagation();
                                                _ = del_ws.update(cx, |this, cx| {
                                                    this.request_delete_agent_session_from_picker(
                                                        del_path.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }),
                                        )
                                    } else {
                                        row.child(
                                            compact_icon_button(
                                                SharedString::from(format!(
                                                    "agent-session-delete:{row_key}"
                                                )),
                                                IconName::Trash,
                                                t!("agent.delete_session"),
                                            )
                                            .debug_selector(move || {
                                                format!("agent-session-delete:{idx}")
                                            })
                                            .size(px(18.))
                                            .flex_shrink_0()
                                            .custom(
                                                ButtonCustomVariant::new(cx)
                                                    .foreground(colors.danger)
                                                    .hover(colors.danger.alpha(0.12))
                                                    .active(colors.danger.alpha(0.20)),
                                            )
                                            .opacity(0.45)
                                            .group_hover(group_id, |b| b.opacity(1.0))
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation()
                                            })
                                            .on_click(
                                                move |_, window, cx| {
                                                    cx.stop_propagation();
                                                    _ = del_ws.update(cx, |this, cx| {
                                                    this.request_delete_agent_session_from_picker(
                                                        del_path.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                                },
                                            ),
                                        )
                                    }
                                }),
                        ),
                );
            attach_session_hover_preview(row, colors, move || preview_content.clone())
        };

        let mut list_children: Vec<AnyElement> = Vec::new();
        let mut inserted_other_divider = false;
        for (idx, item) in displayed.into_iter().enumerate() {
            if show_all && item.is_other_project && !inserted_other_divider {
                inserted_other_divider = true;
                list_children.push(
                    div()
                        .debug_selector(|| "agent-sessions-other-projects".into())
                        .px_2()
                        .pt_1p5()
                        .pb_0p5()
                        .text_size(micro_size)
                        .font_medium()
                        .text_color(colors.muted)
                        .child(t!("agent.other_projects"))
                        .into_any_element(),
                );
            }
            list_children.push(render_row(idx, item).into_any_element());
        }
        let has_rows = !list_children.is_empty();

        let nav_down_ws = workspace.clone();
        let nav_up_ws = workspace.clone();
        let key_escape_ws = workspace.clone();
        let key_escape_popup = popup.clone();
        let mut picker_context = KeyContext::default();
        picker_context.add("AgentPanel");
        picker_context.add("AgentPicker");

        v_flex()
            .id("agent-session-picker")
            .debug_selector(|| "agent-session-picker".into())
            .key_context(picker_context)
            .w(width)
            .max_h(px(280.))
            .overflow_hidden()
            .capture_key_down(move |event: &KeyDownEvent, window, cx| {
                let mods = event.keystroke.modifiers;
                let ctrl_only =
                    mods.control && !mods.shift && !mods.alt && !mods.platform && !mods.function;
                if ctrl_only && matches!(event.keystroke.key.as_str(), "n" | "j") {
                    _ = nav_down_ws.update(cx, |this, cx| {
                        this.move_agent_session_picker_selection(1, window, cx);
                    });
                } else if ctrl_only && matches!(event.keystroke.key.as_str(), "p" | "k") {
                    _ = nav_up_ws.update(cx, |this, cx| {
                        this.move_agent_session_picker_selection(-1, window, cx);
                    });
                } else if crate::workspace::vim::is_escape_key(&event.keystroke) {
                    window.prevent_default();
                    cx.stop_propagation();
                    _ = key_escape_ws.update(cx, |this, cx| {
                        this.set_agent_session_picker_open(false, window, cx);
                        this.focus_open_agent_panel(window, cx);
                    });
                    _ = key_escape_popup.update(cx, |state, cx| state.dismiss(window, cx));
                }
            })
            .capture_action(move |_: &MoveDown, window, cx| {
                _ = move_down_ws.update(cx, |this, cx| {
                    this.move_agent_session_picker_selection(1, window, cx);
                });
            })
            .capture_action(move |_: &MoveUp, window, cx| {
                _ = move_up_ws.update(cx, |this, cx| {
                    this.move_agent_session_picker_selection(-1, window, cx);
                });
            })
            .capture_action(move |action: &InputEnter, window, cx| {
                if action.secondary || action.shift {
                    return;
                }
                let switched = enter_ws
                    .update(cx, |this, cx| {
                        let visible = this.visible_agent_sessions(cx);
                        let item = this
                            .agent_panel
                            .session_picker_selected
                            .and_then(|idx| visible.get(idx));
                        if let Some(item) = item {
                            let path = item.summary.path.clone();
                            window.prevent_default();
                            cx.stop_propagation();
                            this.switch_agent_session(path, window, cx);
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if switched {
                    _ = enter_popup.update(cx, |state, cx| state.dismiss(window, cx));
                }
            })
            .capture_action(move |_: &InputEscape, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                _ = escape_ws.update(cx, |this, cx| {
                    this.set_agent_session_picker_open(false, window, cx);
                    this.focus_open_agent_panel(window, cx);
                });
                _ = escape_popup.update(cx, |state, cx| state.dismiss(window, cx));
            })
            .child(
                h_flex()
                    .p_2()
                    .gap_1()
                    .items_center()
                    .border_b_1()
                    .border_color(colors.border.opacity(0.45))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .debug_selector(|| "agent-session-filter".into())
                            .child(
                                Input::new(&self.agent_panel.session_filter)
                                    .small()
                                    .bg(search_field_background(cx))
                                    .cleanable(true)
                                    .w_full(),
                            ),
                    )
                    .child(
                        compact_icon_button(
                            "agent-session-picker-refresh",
                            IconName::RefreshCw,
                            t!("agent.refresh_sessions"),
                        )
                        .flex_shrink_0()
                        .on_click(move |_, window, cx| {
                            _ = refresh_ws.update(cx, |this, cx| {
                                this.refresh_agent_sessions(window, cx);
                            });
                        }),
                    )
                    .child(
                        compact_icon_button(
                            "agent-session-picker-manage",
                            IconName::Maximize2,
                            t!("agent.manage_sessions"),
                        )
                        .debug_selector(|| "agent-session-picker-manage".into())
                        .flex_shrink_0()
                        .on_click(move |_, window, cx| {
                            _ = manage_popup.update(cx, |state, cx| state.dismiss(window, cx));
                            _ = manage_ws.update(cx, |this, cx| {
                                this.open_agent_session_manager(window, cx);
                            });
                        }),
                    ),
            )
            .when(has_other_projects, |picker| {
                let scope_tab = |id: &'static str,
                                 selected: bool,
                                 target_show_all: bool,
                                 label: SharedString,
                                 ws: WeakEntity<Workspace>| {
                    let apply_scope =
                        |ws: &WeakEntity<Workspace>, next_show_all: bool, cx: &mut App| {
                            _ = ws.update(cx, |this, cx| {
                                this.agent_panel.sessions_show_all_projects = next_show_all;
                                this.agent_panel.session_picker_pinned_key = None;
                                this.agent_panel.session_picker_pending_scroll_sync = false;
                                this.agent_panel.sessions_auto_load_pages = 0;
                                this.agent_panel
                                    .session_picker_scroll
                                    .set_offset(point(px(0.), px(0.)));
                                this.sync_session_picker_selection(cx);
                                this.maybe_auto_load_more_agent_sessions(cx);
                                if next_show_all {
                                    this.trigger_local_pi_all_projects_index(cx);
                                }
                                cx.notify();
                            });
                        };
                    let click_ws = ws.clone();
                    let key_ws = ws;
                    div()
                        .id(id)
                        .debug_selector(move || id.into())
                        .role(Role::Tab)
                        .aria_label(label.clone())
                        .aria_selected(selected)
                        .tab_index(0)
                        .tab_stop(selected)
                        .h_full()
                        .px_2()
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .whitespace_nowrap()
                        .border_b(px(2.))
                        .border_color(if selected {
                            colors.accent
                        } else {
                            transparent_black()
                        })
                        .text_size(micro_size)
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
                        .child(label)
                        .on_click(move |_, _, cx| {
                            apply_scope(&click_ws, target_show_all, cx);
                        })
                        .on_key_down(move |event: &KeyDownEvent, window, cx| {
                            let next = match event.keystroke.key.as_str() {
                                "left" | "right" => !target_show_all,
                                "enter" | "space" => target_show_all,
                                _ => return,
                            };
                            window.prevent_default();
                            cx.stop_propagation();
                            apply_scope(&key_ws, next, cx);
                        })
                };
                picker.child(
                    h_flex()
                        .id("agent-session-picker-tabs")
                        .debug_selector(|| "agent-session-picker-tabs".into())
                        .role(Role::TabList)
                        .flex_shrink_0()
                        .h(px(28.))
                        .px_2()
                        .gap_1()
                        .items_stretch()
                        .border_b_1()
                        .border_color(colors.border.opacity(0.45))
                        .child(scope_tab(
                            "agent-sessions-this-project",
                            !show_all,
                            false,
                            t!("agent.this_project", count = current_count).into(),
                            this_proj_ws,
                        ))
                        .child(scope_tab(
                            "agent-sessions-all-projects",
                            show_all,
                            true,
                            t!("agent.all_projects", count = total_count).into(),
                            all_proj_ws,
                        )),
                )
            })
            .child(
                v_flex()
                    .id("agent-session-picker-scroll-wrap")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .max_h(px(210.))
                    .capture_any_mouse_down(move |_, _, cx| {
                        _ = list_mouse_ws.update(cx, |this, _| {
                            this.agent_panel.session_picker_pending_scroll_sync = false;
                        });
                    })
                    .child(
                        v_flex()
                            .id("agent-session-picker-list")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.agent_panel.session_picker_scroll)
                            .capture_scroll(move |_: &ScrollEvent, _, cx| {
                                _ = list_scroll_ws.update(cx, |this, _| {
                                    this.agent_panel.session_picker_pending_scroll_sync = false;
                                });
                            })
                            .p_1()
                            .gap_0p5()
                            .when(self.agent_panel.sessions_loading && !has_rows, |list| {
                                list.child(
                                    h_flex()
                                        .px_2()
                                        .py_2()
                                        .gap_2()
                                        .items_center()
                                        .text_xs()
                                        .text_color(colors.muted)
                                        .child(
                                            Spinner::new().with_size(gpui_component::Size::XSmall),
                                        )
                                        .child(t!("agent.loading_sessions")),
                                )
                            })
                            .when_some(
                                self.agent_panel
                                    .sessions_error
                                    .as_ref()
                                    .filter(|_| !has_rows),
                                |list, error| {
                                    list.child(
                                        div()
                                            .px_2()
                                            .py_2()
                                            .text_xs()
                                            .text_color(colors.danger)
                                            .child(error.clone()),
                                    )
                                },
                            )
                            .when(
                                !self.agent_panel.sessions_loading
                                    && !self.agent_panel.sessions_loading_more
                                    && self.agent_panel.sessions_error.is_none()
                                    && self.agent_panel.sessions_next_cursor.is_none()
                                    && !has_rows,
                                |list| {
                                    list.child(
                                        div()
                                            .px_2()
                                            .py_3()
                                            .text_xs()
                                            .text_color(colors.muted)
                                            .child(t!("agent.no_sessions")),
                                    )
                                },
                            )
                            .children(list_children)
                            .when(self.agent_panel.sessions_next_cursor.is_some(), |list| {
                                let loading_more = self.agent_panel.sessions_loading_more;
                                let can_fallback_button = !self.agent_panel.sessions_loading
                                    && (self.agent_panel.session_picker_scroll.max_offset().y
                                        <= px(0.)
                                        || self.agent_panel.sessions_error.is_some());
                                if loading_more {
                                    list.child(
                                        h_flex()
                                            .debug_selector(|| "agent-sessions-loading-more".into())
                                            .pt_1()
                                            .py_1()
                                            .gap_1p5()
                                            .justify_center()
                                            .items_center()
                                            .text_size(micro_size)
                                            .text_color(colors.muted)
                                            .child(
                                                Spinner::new()
                                                    .with_size(gpui_component::Size::XSmall),
                                            )
                                            .child(t!("agent.loading_sessions")),
                                    )
                                } else if can_fallback_button {
                                    list.child(
                                        h_flex().pt_1().justify_center().child(
                                            quiet_button("agent-sessions-load-more")
                                                .debug_selector(|| {
                                                    "agent-sessions-load-more".into()
                                                })
                                                .h(px(22.))
                                                .px_2()
                                                .label_size(micro_size)
                                                .label(t!("agent.load_more_sessions"))
                                                .on_click(move |_, _, cx| {
                                                    _ = load_more_ws.update(cx, |this, cx| {
                                                        this.load_more_agent_sessions(cx);
                                                    });
                                                }),
                                        ),
                                    )
                                } else {
                                    list
                                }
                            }),
                    )
                    .when(self.agent_panel.sessions_next_cursor.is_some(), |wrap| {
                        let scroll_for_canvas = self.agent_panel.session_picker_scroll.clone();
                        let scroll_for_wheel = self.agent_panel.session_picker_scroll.clone();
                        let loading = self.agent_panel.sessions_loading
                            || self.agent_panel.sessions_loading_more;
                        let has_error = self.agent_panel.sessions_error.is_some();
                        wrap.child(
                            canvas(
                                move |_, window, cx| {
                                    if loading || has_error {
                                        return;
                                    }
                                    let offset = scroll_for_canvas.offset();
                                    let max_offset = scroll_for_canvas.max_offset();
                                    if max_offset.y > px(0.)
                                        && (-offset.y + SESSION_PICKER_LOAD_MORE_THRESHOLD)
                                            >= max_offset.y
                                    {
                                        let ws = scroll_canvas_ws.clone();
                                        window.defer(cx, move |_, cx| {
                                            _ = ws.update(cx, |this, cx| {
                                                this.load_more_agent_sessions(cx);
                                            });
                                        });
                                    }
                                },
                                |_, (), _, _| {},
                            )
                            .absolute()
                            .size_0(),
                        )
                        .on_scroll(
                            move |event: &ScrollEvent, _window, cx| {
                                if event.delta.content_delta().y < px(0.)
                                    && scroll_for_wheel.max_offset().y <= px(0.)
                                {
                                    _ = scroll_wheel_ws.update(cx, |this, cx| {
                                        this.load_more_agent_sessions(cx);
                                    });
                                }
                            },
                        )
                    })
                    .child(pane_scrollbar(&self.agent_panel.session_picker_scroll)),
            )
            .into_any_element()
    }
}

#[derive(Clone)]
pub(super) struct PopoverMarkdownStyle {
    pub(super) style: TextViewStyle,
    pub(super) inline_code: StyleRefinement,
}

/// Shared translucent Markdown style for session popovers, modeled on LSP hover docs.
pub(super) fn popover_markdown_style(body_size: Pixels, cx: &App) -> PopoverMarkdownStyle {
    let theme = cx.theme();
    let colors = Palette::for_mode(theme.mode);
    let dark = theme.is_dark();
    let code_font = crate::workspace::ui_code_font(cx);
    let code_size = (body_size - px(0.5)).max(px(10.5));
    let rem_size = f32::from(theme.font_size).max(1.0);
    let paragraph_gap = rems(0.35 * f32::from(body_size) / rem_size);
    let inline_code_bg = colors.ink.opacity(if dark { 0.09 } else { 0.06 });

    let mut inline_code = StyleRefinement::default()
        .bg(inline_code_bg)
        .border_0()
        .rounded(px(3.))
        .px(px(3.))
        .font_family(code_font.clone());
    inline_code.text.font_size = Some(code_size.into());

    let code_block = StyleRefinement::default()
        .bg(theme.transparent)
        .border_0()
        .p_0()
        .whitespace_normal()
        .text_size(code_size)
        .line_height(relative(1.5))
        .font_family(code_font);

    let style = TextViewStyle {
        heading_base_font_size: body_size,
        highlight_theme: theme.highlight_theme.clone(),
        inline_code: HighlightStyle {
            background_color: Some(inline_code_bg),
            ..HighlightStyle::default()
        },
        is_dark: dark,
        ..TextViewStyle::default()
    }
    .paragraph_gap(paragraph_gap)
    .rule_spacing(px(6.))
    .heading_top_gap(px(8.))
    .heading_bottom_gap(px(0.))
    .heading_font_size(|level, base| match level {
        1..=3 => base * 1.04,
        4 => base * 0.96,
        _ => base * 0.9,
    })
    .table(StyleRefinement::default().rounded(px(6.)))
    .table_head(
        StyleRefinement::default()
            .bg(colors.hover.opacity(0.32))
            .text_color(colors.ink),
    )
    .table_cell(StyleRefinement::default().border_color(colors.border.opacity(0.28)))
    .code_block(code_block);

    PopoverMarkdownStyle { style, inline_code }
}

pub(super) fn render_popover_markdown(
    state: &Entity<TextViewState>,
    body_size: Pixels,
    selectable: bool,
    popover_style: &PopoverMarkdownStyle,
    cx: &App,
) -> TextView {
    let theme = cx.theme();
    TextView::new(state)
        .style(popover_style.style.clone())
        .font_family(theme.font_family.clone())
        .text_size(body_size)
        .line_height(relative(1.5))
        .inline_code_style(popover_style.inline_code.clone())
        .code_block_actions(|_, _, _| div().into_any_element())
        .selectable(selectable)
}

#[derive(Clone)]
struct SessionHoverPreviewContent {
    title: SharedString,
    meta: SharedString,
    match_snippet: Option<SharedString>,
    tail_messages: Vec<SessionPreviewMessage>,
    edited_files: Vec<String>,
    content_indexed: bool,
}

fn compute_session_preview_layout(
    row: Bounds<Pixels>,
    window: &Window,
) -> Option<(Placement, Pixels, Point<Pixels>, Anchor, Point<Pixels>)> {
    let viewport = Positioner::viewport_bounds(window, HOVER_PREVIEW_MARGIN);
    if viewport.size.height < px(160.) {
        return None;
    }
    let left_width =
        (row.left() - viewport.left() - HOVER_PREVIEW_GAP - px(1.)).min(HOVER_PREVIEW_WIDTH);
    let right_width =
        (viewport.right() - row.right() - HOVER_PREVIEW_GAP - px(1.)).min(HOVER_PREVIEW_WIDTH);

    if left_width >= px(220.) {
        let target = point(
            row.left(),
            row.top() + HOVER_PREVIEW_ARROW_INSET.min(row.size.height * 0.5),
        );
        let pos = point(target.x - HOVER_PREVIEW_GAP, row.top() - px(4.));
        Some((Placement::Left, left_width, target, Anchor::TopRight, pos))
    } else if right_width >= px(200.) {
        let target = point(
            row.right(),
            row.top() + HOVER_PREVIEW_ARROW_INSET.min(row.size.height * 0.5),
        );
        let pos = point(target.x + HOVER_PREVIEW_GAP, row.top() - px(4.));
        Some((Placement::Right, right_width, target, Anchor::TopLeft, pos))
    } else {
        None
    }
}

fn build_session_hover_preview(
    content: SessionHoverPreviewContent,
    colors: Palette,
    placement: Placement,
    width: Pixels,
    target: Point<Pixels>,
    cx: &mut App,
) -> Entity<SessionHoverPreview> {
    cx.new(|cx| {
        let total = content.tail_messages.len();
        let tail_start = total.saturating_sub(4);
        let tail_views = content.tail_messages[tail_start..]
            .iter()
            .map(|msg| {
                let weak = cx.weak_entity();
                cx.new(|cx| {
                    crate::docs::build_panel_text_view(
                        msg.text.clone(),
                        move |cx| {
                            let _ = weak.update(cx, |_, cx| cx.notify());
                        },
                        None,
                        None,
                        cx,
                    )
                    .0
                })
            })
            .collect();
        SessionHoverPreview {
            content,
            tail_views,
            colors,
            placement,
            width,
            target,
        }
    })
}

fn attach_session_hover_preview(
    row: Stateful<Div>,
    colors: Palette,
    content: impl Fn() -> SessionHoverPreviewContent + 'static,
) -> Stateful<Div> {
    row.managed_tooltip_request(true, move |row, window, _| {
        let (placement, width, target, corner, position) =
            compute_session_preview_layout(row, window)?;
        let content = content();
        Some(
            TooltipRequest::new(row, move |_, cx| {
                build_session_hover_preview(content.clone(), colors, placement, width, target, cx)
                    .into()
            })
            .with_positioner(move || {
                Positioner::corner(corner, position).margin(HOVER_PREVIEW_MARGIN)
            })
            .paint_only(),
        )
    })
}

struct SessionHoverPreview {
    content: SessionHoverPreviewContent,
    tail_views: Vec<Entity<TextViewState>>,
    colors: Palette,
    placement: Placement,
    width: Pixels,
    target: Point<Pixels>,
}

impl Render for SessionHoverPreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = self.colors;
        let body_size = cx.theme().font_size;
        let small_size = (body_size - px(1.)).max(px(11.));
        let micro_size = (body_size - px(2.)).max(px(10.5));
        let md_style = popover_markdown_style(small_size, cx);

        let total = self.content.tail_messages.len();
        let tail_start = total.saturating_sub(4);
        let visible_tail = &self.content.tail_messages[tail_start..];
        let edited_summary = if self.content.edited_files.is_empty() {
            None
        } else {
            let names: Vec<&str> = self
                .content
                .edited_files
                .iter()
                .take(4)
                .map(|p| file_name(Path::new(p)))
                .collect();
            let extra = self.content.edited_files.len().saturating_sub(names.len());
            if extra > 0 {
                Some(format!("{} (+{extra})", names.join(", ")))
            } else {
                Some(names.join(", "))
            }
        };

        Popover::surface_with_arrow(self.placement, self.target, window, cx)
            .id("agent-session-hover-preview")
            .debug_selector(|| "agent-session-hover-preview".into())
            .role(gpui::Role::Tooltip)
            .relative()
            .w(self.width)
            .px(px(12.))
            .py(px(10.))
            .gap(px(6.))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(2.))
                    .child(
                        div()
                            .w_full()
                            .text_size(body_size)
                            .font_weight(FontWeight::SEMIBOLD)
                            .line_clamp(2)
                            .text_ellipsis()
                            .text_color(colors.ink)
                            .child(self.content.title.clone()),
                    )
                    .when(!self.content.meta.is_empty(), |col| {
                        col.child(
                            div()
                                .w_full()
                                .truncate()
                                .text_size(micro_size)
                                .text_color(colors.muted)
                                .child(self.content.meta.clone()),
                        )
                    }),
            )
            .when_some(self.content.match_snippet.clone(), |card, snippet| {
                card.child(
                    v_flex()
                        .w_full()
                        .px_2()
                        .py_1()
                        .rounded(px(6.))
                        .bg(colors.accent.opacity(0.08))
                        .border_1()
                        .border_color(colors.accent.opacity(0.22))
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(micro_size)
                                .font_medium()
                                .text_color(colors.accent)
                                .child(t!("agent.match_label")),
                        )
                        .child(
                            div()
                                .w_full()
                                .text_size(small_size)
                                .line_clamp(2)
                                .text_ellipsis()
                                .text_color(colors.ink)
                                .child(snippet),
                        ),
                )
            })
            .when(!visible_tail.is_empty(), |card| {
                card.child(
                    v_flex()
                        .w_full()
                        .gap(px(5.))
                        .pt(px(2.))
                        .border_t_1()
                        .border_color(colors.border.opacity(0.4))
                        .children(visible_tail.iter().enumerate().map(|(i, msg)| {
                            let is_last = i + 1 == visible_tail.len();
                            let (role_label, role_color) = match msg.role {
                                PreviewRole::User => (t!("agent.preview_role_you"), colors.accent),
                                PreviewRole::Assistant => {
                                    (t!("agent.preview_role_agent"), cx.theme().success)
                                }
                                PreviewRole::Summary => {
                                    (t!("agent.preview_role_summary"), colors.warning)
                                }
                            };
                            let view = self.tail_views.get(i);
                            v_flex()
                                .w_full()
                                .px_2()
                                .py_1p5()
                                .rounded(px(6.))
                                .bg(colors.soft.opacity(if is_last { 0.34 } else { 0.20 }))
                                .border_1()
                                .border_color(colors.border.opacity(if is_last {
                                    0.32
                                } else {
                                    0.18
                                }))
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(micro_size)
                                        .font_semibold()
                                        .text_color(role_color)
                                        .child(role_label),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .max_h(if is_last { px(78.) } else { px(38.) })
                                        .overflow_hidden()
                                        .text_size(small_size)
                                        .text_color(colors.ink)
                                        .map(|el| {
                                            if let Some(state) = view {
                                                el.child(render_popover_markdown(
                                                    state, small_size, false, &md_style, cx,
                                                ))
                                            } else {
                                                el.child(msg.text.clone())
                                            }
                                        }),
                                )
                        })),
                )
            })
            .when(visible_tail.is_empty(), |card| {
                card.child(
                    div()
                        .w_full()
                        .pt(px(4.))
                        .border_t_1()
                        .border_color(colors.border.opacity(0.4))
                        .text_size(small_size)
                        .text_color(colors.muted)
                        .child(if self.content.content_indexed {
                            t!("agent.preview_empty")
                        } else {
                            t!("agent.session_not_indexed_hint")
                        }),
                )
            })
            .when_some(edited_summary, |card, files| {
                card.child(
                    h_flex()
                        .w_full()
                        .gap_1()
                        .pt(px(2.))
                        .border_t_1()
                        .border_color(colors.border.opacity(0.3))
                        .text_size(micro_size)
                        .text_color(colors.muted)
                        .child(icon(IconName::FileText, colors.muted, 11.))
                        .child(div().flex_1().min_w_0().truncate().child(files)),
                )
            })
            .into_any_element()
    }
}

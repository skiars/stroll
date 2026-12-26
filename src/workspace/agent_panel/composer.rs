use std::{
    cell::OnceCell,
    collections::BTreeSet,
    f32::consts::{FRAC_PI_2, TAU},
    path::Path,
};

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, Placement, Selectable, Sizable as _, StyledExt as _,
    ThemeStyled as _,
    button::ButtonVariants as _,
    h_flex,
    input::{
        Enter as InputEnter, Escape as InputEscape, IndentInline, Input, MoveDown, MoveUp, Outdent,
        Textarea,
    },
    menu::{DropdownMenu as _, PopupMenuItem},
    popover::{Popover, PopoverState},
    spinner::Spinner,
    tooltip::{ManagedTooltipExt as _, Tooltip, TooltipRequest},
    v_flex,
};
use gpui_kit_assets::IconName;
use rust_i18n::t;

use crate::{
    agent::protocol::{AgentRunState, DeliveryMode},
    workspace::{
        Palette, Workspace, WorkspaceView, action_button, compact_icon_button,
        hover_info::ArrowHover, icon, pane_scrollbar, quiet_button, search_field_background,
    },
};

use super::{
    CompletionTrigger, ComposerCompletionState, ContextAttachment, attach_agent_path_hover,
    collapse_whitespace,
};

const MAX_COMPLETIONS: usize = 10;
const MAX_FILE_PICKER_ITEMS: usize = 50;

#[derive(Clone, Copy, PartialEq, Eq)]
enum BuiltinSlashCommand {
    New,
    Fork,
    Compact,
}

#[derive(Clone, PartialEq, Eq)]
struct CompletionFileCacheKey {
    catalog_ptr: usize,
    catalog_len: usize,
    query: String,
    limit: usize,
    active_target: Option<(String, Option<String>)>,
    open_files: Vec<String>,
    fallback_children_len: usize,
}

pub(super) struct CompletionFileCache {
    key: CompletionFileCacheKey,
    items: Vec<(String, bool, bool)>,
}

#[derive(Clone, PartialEq, Eq)]
struct FilePickerCacheKey {
    catalog_ptr: usize,
    catalog_len: usize,
    query: String,
    active_path: Option<String>,
    open_paths: Vec<String>,
    fallback_children_len: usize,
}

pub(super) struct FilePickerCache {
    key: FilePickerCacheKey,
    items: Vec<(String, bool, bool)>,
}

#[derive(Clone)]
enum CompletionCandidate {
    File {
        path: String,
        is_dir: bool,
        has_line: bool,
    },
    Command {
        name: String,
        description: String,
        input_hint: Option<String>,
        builtin: Option<BuiltinSlashCommand>,
    },
    Skill {
        name: String,
        description: String,
    },
}

fn fuzzy_match_score(candidate: &str, query: &str) -> Option<u8> {
    if query.is_empty() {
        return Some(3);
    }
    let cand_lower = candidate.to_ascii_lowercase();
    let query_lower = query.to_ascii_lowercase();
    if cand_lower.starts_with(&query_lower) {
        return Some(3);
    }
    if cand_lower.contains(&query_lower) {
        return Some(2);
    }
    let mut q_chars = query_lower.chars().peekable();
    for ch in cand_lower.chars() {
        if q_chars.peek() == Some(&ch) {
            q_chars.next();
        }
    }
    q_chars.peek().is_none().then_some(1)
}

fn is_mention_boundary(prev: Option<char>) -> bool {
    match prev {
        None => true,
        Some(ch) if ch.is_whitespace() => true,
        Some(ch) => {
            !ch.is_ascii_alphanumeric() && !matches!(ch, '_' | '.' | '/' | '\\' | '-' | '@' | '$')
        }
    }
}

fn find_completion_token(before: &str) -> Option<(CompletionTrigger, usize, &str)> {
    for (idx, ch) in before.char_indices().rev() {
        if ch.is_whitespace() {
            return None;
        }
        let prev = before[..idx].chars().next_back();
        match ch {
            '@' if is_mention_boundary(prev) => {
                return Some((CompletionTrigger::File, idx, &before[idx + ch.len_utf8()..]));
            }
            '$' if is_mention_boundary(prev) => {
                return Some((
                    CompletionTrigger::Skill,
                    idx,
                    &before[idx + ch.len_utf8()..],
                ));
            }
            '/' if prev.is_none_or(char::is_whitespace) => {
                return Some((
                    CompletionTrigger::Command,
                    idx,
                    &before[idx + ch.len_utf8()..],
                ));
            }
            _ => {}
        }
    }
    None
}

fn queue_item_tooltip(text: String, window: &mut Window, cx: &mut App) -> AnyView {
    Tooltip::element(move |_, _| {
        div()
            .debug_selector(|| "agent-queue-item-tooltip".into())
            .child(text.clone())
    })
    .build(window, cx)
}

impl Workspace {
    pub(super) fn update_composer_completion(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = self.agent_panel.composer_input.read(cx);
        let text = state.value().to_string();
        let cursor = state.cursor().min(text.len());
        let before = &text[..cursor];

        let Some((trigger, token_start, query)) = find_completion_token(before) else {
            self.agent_panel.completion = None;
            return;
        };

        let selected_index = self
            .agent_panel
            .completion
            .as_ref()
            .filter(|prev| prev.trigger == trigger && prev.replace_range.start == token_start)
            .map_or(0, |prev| prev.selected_index);
        self.agent_panel.completion = Some(ComposerCompletionState {
            trigger,
            replace_range: token_start..cursor,
            query: query.to_owned(),
            selected_index,
        });
        if trigger == CompletionTrigger::File && self.locator_catalog_snapshot().is_none() {
            self.ensure_locator_catalog_warm(window, cx);
        }
    }

    fn collect_completion_candidates(
        &self,
        state: &ComposerCompletionState,
        cx: &App,
    ) -> Vec<CompletionCandidate> {
        match state.trigger {
            CompletionTrigger::File => self
                .collect_agent_completion_files(&state.query, MAX_COMPLETIONS, cx)
                .into_iter()
                .map(|(path, is_dir, has_line)| CompletionCandidate::File {
                    path,
                    is_dir,
                    has_line,
                })
                .collect(),
            CompletionTrigger::Command => {
                let mut seen = BTreeSet::new();
                let mut scored: Vec<(u8, CompletionCandidate)> = Vec::new();

                let mut push_cmd =
                    |name: String,
                     description: String,
                     input_hint: Option<String>,
                     builtin: Option<BuiltinSlashCommand>| {
                        let clean = name.trim().trim_start_matches('/').to_owned();
                        if clean.is_empty() || !seen.insert(clean.to_ascii_lowercase()) {
                            return;
                        }
                        if let Some(score) = fuzzy_match_score(&clean, &state.query) {
                            scored.push((
                                score,
                                CompletionCandidate::Command {
                                    name: clean,
                                    description,
                                    input_hint,
                                    builtin,
                                },
                            ));
                        }
                    };

                for cmd in &self.agent_panel.available_commands {
                    if cmd.is_skill && !cmd.name.starts_with('/') {
                        continue;
                    }
                    let clean = cmd.name.trim().trim_start_matches('/');
                    let builtin = match clean {
                        "new" => Some(BuiltinSlashCommand::New),
                        "fork" if self.agent_panel.capabilities.supports_session_fork => {
                            Some(BuiltinSlashCommand::Fork)
                        }
                        "compact" if self.agent_panel.capabilities.supports_compaction => {
                            Some(BuiltinSlashCommand::Compact)
                        }
                        _ => None,
                    };
                    push_cmd(
                        clean.to_owned(),
                        cmd.description.clone(),
                        cmd.input_hint.clone(),
                        builtin,
                    );
                }

                push_cmd(
                    "new".into(),
                    t!("agent.new_session_desc").into_owned(),
                    None,
                    Some(BuiltinSlashCommand::New),
                );
                if self.agent_panel.capabilities.supports_session_fork {
                    push_cmd(
                        "fork".into(),
                        t!("agent.fork_session_desc").into_owned(),
                        None,
                        Some(BuiltinSlashCommand::Fork),
                    );
                }
                if self.agent_panel.capabilities.supports_compaction {
                    push_cmd(
                        "compact".into(),
                        t!("agent.compact_context_desc").into_owned(),
                        None,
                        Some(BuiltinSlashCommand::Compact),
                    );
                }

                scored.sort_by(|(sa, ca), (sb, cb)| {
                    let na = match ca {
                        CompletionCandidate::Command { name, .. } => name.as_str(),
                        _ => "",
                    };
                    let nb = match cb {
                        CompletionCandidate::Command { name, .. } => name.as_str(),
                        _ => "",
                    };
                    sb.cmp(sa).then_with(|| na.cmp(nb))
                });
                scored.truncate(MAX_COMPLETIONS);
                scored.into_iter().map(|(_, c)| c).collect()
            }
            CompletionTrigger::Skill => {
                let mut seen = BTreeSet::new();
                let mut scored: Vec<(u8, CompletionCandidate)> = Vec::new();
                let all_skills = self
                    .agent_panel
                    .available_commands
                    .iter()
                    .filter(|c| c.is_skill)
                    .chain(self.agent_panel.local_skills.iter());
                for skill in all_skills {
                    let clean = skill.name.trim().trim_start_matches('$').to_owned();
                    if clean.is_empty() || !seen.insert(clean.to_ascii_lowercase()) {
                        continue;
                    }
                    if let Some(score) = fuzzy_match_score(&clean, &state.query) {
                        scored.push((
                            score,
                            CompletionCandidate::Skill {
                                name: clean,
                                description: skill.description.clone(),
                            },
                        ));
                    }
                }
                scored.sort_by(|(sa, ca), (sb, cb)| {
                    let na = match ca {
                        CompletionCandidate::Skill { name, .. } => name.as_str(),
                        _ => "",
                    };
                    let nb = match cb {
                        CompletionCandidate::Skill { name, .. } => name.as_str(),
                        _ => "",
                    };
                    sb.cmp(sa).then_with(|| na.cmp(nb))
                });
                scored.truncate(MAX_COMPLETIONS);
                scored.into_iter().map(|(_, c)| c).collect()
            }
        }
    }

    fn collect_fallback_children(&self) -> (Vec<String>, Vec<String>) {
        let mut files = Vec::new();
        let mut dirs = Vec::new();
        if let Some(repo) = &self.repository {
            for entry in repo.children.values().flatten() {
                if entry.ignored {
                    continue;
                }
                let raw = entry.path.to_string_lossy();
                let normalized = if std::path::MAIN_SEPARATOR != '/'
                    && raw.contains(std::path::MAIN_SEPARATOR)
                {
                    raw.replace(std::path::MAIN_SEPARATOR, "/")
                } else {
                    raw.into_owned()
                };
                if entry.directory {
                    if !normalized.is_empty() {
                        dirs.push(format!("{normalized}/"));
                    }
                } else {
                    files.push(normalized);
                }
            }
        }
        (files, dirs)
    }

    pub(super) fn collect_agent_completion_files(
        &self,
        query: &str,
        limit: usize,
        cx: &App,
    ) -> Vec<(String, bool, bool)> {
        if limit == 0 {
            return Vec::new();
        }
        let catalog = self.locator_catalog_snapshot();
        let catalog_ptr = catalog
            .as_ref()
            .map_or(0, |c| std::sync::Arc::as_ptr(c) as *const () as usize);
        let catalog_len = catalog.as_ref().map_or(0, |c| c.len());
        let fallback_children_len = if catalog.is_none() {
            self.repository
                .as_ref()
                .map_or(0, |repo| repo.children.values().map(Vec::len).sum())
        } else {
            0
        };
        let active_target = self.active_file_mention_target(cx);
        let mut open_set = BTreeSet::new();
        for path in self.files.keys() {
            open_set.insert(self.agent_display_path(path));
        }
        if let Some(doc) = &self.doc {
            open_set.insert(self.agent_display_path(&doc.read(cx).path));
        }
        let open_files: Vec<String> = open_set.iter().cloned().collect();
        let trimmed = query.trim();

        let key = CompletionFileCacheKey {
            catalog_ptr,
            catalog_len,
            query: trimmed.to_owned(),
            limit,
            active_target: active_target.clone(),
            open_files: open_files.clone(),
            fallback_children_len,
        };
        if let Some(cached) = self.agent_panel.completion_file_cache.borrow().as_ref()
            && cached.key == key
        {
            return cached.items.clone();
        }

        let (dirs_only, needle) = crate::locator::parse_file_query(trimmed);
        let mut pinned: Vec<(String, bool, bool)> = Vec::new();
        let mut exclude_active: Option<&str> = None;
        if !dirs_only && let Some((active_path, active_with_line)) = &active_target {
            if let Some(with_line) = active_with_line
                && (needle.is_empty()
                    || crate::locator::match_path_query(with_line, trimmed).is_some())
                && pinned.len() < limit
            {
                pinned.push((with_line.clone(), false, true));
            }
            if (needle.is_empty()
                || crate::locator::match_path_query(active_path, trimmed).is_some())
                && pinned.len() < limit
            {
                pinned.push((active_path.clone(), false, false));
                exclude_active = Some(active_path.as_str());
            }
        }

        let remaining = limit.saturating_sub(pinned.len());
        let mut items = pinned;
        if remaining > 0 {
            let exclude_slice: Vec<&str> = exclude_active.into_iter().collect();
            let hits = if let Some(catalog) = catalog.as_deref() {
                crate::locator::rank_catalog_paths(
                    catalog,
                    &open_files,
                    &[],
                    &open_set,
                    &exclude_slice,
                    trimmed,
                    remaining,
                    true,
                )
            } else {
                let (mut extra_files, extra_dirs) = self.collect_fallback_children();
                extra_files.extend(open_files.iter().cloned());
                crate::locator::rank_catalog_paths(
                    &[],
                    &extra_files,
                    &extra_dirs,
                    &open_set,
                    &exclude_slice,
                    trimmed,
                    remaining,
                    true,
                )
            };
            items.extend(hits.into_iter().map(|hit| (hit.path, hit.is_dir, false)));
        }

        *self.agent_panel.completion_file_cache.borrow_mut() = Some(CompletionFileCache {
            key,
            items: items.clone(),
        });
        items
    }

    pub(super) fn set_agent_file_picker_open(
        &mut self,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_panel.file_picker_open = open;
        if open {
            self.agent_panel.file_picker_selected = 0;
            self.agent_panel.file_picker_filter.update(cx, |state, cx| {
                state.set_value("", window, cx);
                state.focus(window, cx);
            });
            if self.locator_catalog_snapshot().is_none() {
                self.ensure_locator_catalog_warm(window, cx);
            }
        } else {
            self.agent_panel.file_picker_cache.borrow_mut().take();
        }
        cx.notify();
    }

    pub(super) fn collect_agent_file_picker_items(&self, cx: &App) -> Vec<(String, bool, bool)> {
        let query = self
            .agent_panel
            .file_picker_filter
            .read(cx)
            .value()
            .trim()
            .to_owned();
        let catalog = self.locator_catalog_snapshot();
        let catalog_ptr = catalog
            .as_ref()
            .map_or(0, |c| std::sync::Arc::as_ptr(c) as *const () as usize);
        let catalog_len = catalog.as_ref().map_or(0, |c| c.len());
        let fallback_children_len = if catalog.is_none() {
            self.repository
                .as_ref()
                .map_or(0, |repo| repo.children.values().map(Vec::len).sum())
        } else {
            0
        };

        let mut open_set = BTreeSet::new();
        for path in self.tabs.paths() {
            if !crate::workspace::untitled::is_untitled(path) {
                open_set.insert(self.agent_display_path(path));
            }
        }
        if let Some(doc) = &self.doc {
            open_set.insert(self.agent_display_path(&doc.read(cx).path));
        }
        let open_paths_vec: Vec<String> = open_set.iter().cloned().collect();
        let active_path = if self.view == WorkspaceView::Docs
            && let Some(doc) = &self.doc
        {
            Some(self.agent_display_path(&doc.read(cx).path))
        } else {
            self.active_file()
                .map(|f| self.agent_display_path(&f.path))
                .or_else(|| {
                    self.doc
                        .as_ref()
                        .map(|d| self.agent_display_path(&d.read(cx).path))
                })
        };

        let key = FilePickerCacheKey {
            catalog_ptr,
            catalog_len,
            query: query.clone(),
            active_path: active_path.clone(),
            open_paths: open_paths_vec.clone(),
            fallback_children_len,
        };
        if let Some(cached) = self.agent_panel.file_picker_cache.borrow().as_ref()
            && cached.key == key
        {
            return cached.items.clone();
        }

        let (dirs_only, needle) = crate::locator::parse_file_query(&query);
        let mut items: Vec<(String, bool, bool)> = Vec::new();
        let mut exclude_active: Option<&str> = None;
        if !dirs_only
            && let Some(active) = &active_path
            && (needle.is_empty() || crate::locator::match_path_query(active, &query).is_some())
        {
            items.push((active.clone(), open_set.contains(active), false));
            exclude_active = Some(active.as_str());
        }

        let remaining = MAX_FILE_PICKER_ITEMS.saturating_sub(items.len());
        if remaining > 0 {
            let exclude_slice: Vec<&str> = exclude_active.into_iter().collect();
            let hits = if let Some(catalog) = catalog.as_deref() {
                crate::locator::rank_catalog_paths(
                    catalog,
                    &open_paths_vec,
                    &[],
                    &open_set,
                    &exclude_slice,
                    &query,
                    remaining,
                    true,
                )
            } else {
                let (mut extra_files, extra_dirs) = self.collect_fallback_children();
                extra_files.extend(open_paths_vec.iter().cloned());
                crate::locator::rank_catalog_paths(
                    &[],
                    &extra_files,
                    &extra_dirs,
                    &open_set,
                    &exclude_slice,
                    &query,
                    remaining,
                    true,
                )
            };
            items.extend(
                hits.into_iter()
                    .map(|hit| (hit.path, hit.is_open, hit.is_dir)),
            );
        }

        *self.agent_panel.file_picker_cache.borrow_mut() = Some(FilePickerCache {
            key,
            items: items.clone(),
        });
        items
    }

    fn move_agent_file_picker_selection(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.prevent_default();
        cx.stop_propagation();
        let count = self.collect_agent_file_picker_items(cx).len();
        if count == 0 {
            return;
        }
        let current = self.agent_panel.file_picker_selected.min(count - 1);
        let next = if delta >= 0 {
            (current + 1) % count
        } else if current == 0 {
            count - 1
        } else {
            current - 1
        };
        self.agent_panel.file_picker_selected = next;
        self.agent_panel.file_picker_scroll.scroll_to_item(next);
        cx.notify();
    }

    fn render_agent_file_picker(
        &self,
        workspace: WeakEntity<Self>,
        popup: WeakEntity<PopoverState>,
        window: &Window,
        cx: &App,
        colors: Palette,
    ) -> AnyElement {
        let items = self.collect_agent_file_picker_items(cx);
        let selected_idx = self
            .agent_panel
            .file_picker_selected
            .min(items.len().saturating_sub(1));
        let body_size = cx.theme().font_size;
        let meta_size = (body_size - px(1.)).max(px(11.));
        let micro_size = (body_size - px(1.5)).max(px(10.5));
        let width = (self.agent_rail_width(window) - px(24.))
            .max(px(230.))
            .min(px(340.))
            .min((window.viewport_size().width - px(24.)).max(px(200.)));

        let move_down_ws = workspace.clone();
        let move_up_ws = workspace.clone();
        let enter_ws = workspace.clone();
        let enter_popup = popup.clone();
        let escape_ws = workspace.clone();
        let escape_popup = popup.clone();

        let nav_down_ws = workspace.clone();
        let nav_up_ws = workspace.clone();
        let key_escape_ws = workspace.clone();
        let key_escape_popup = popup.clone();
        let mut picker_context = KeyContext::default();
        picker_context.add("AgentPanel");
        picker_context.add("AgentPicker");

        v_flex()
            .id("agent-file-picker")
            .debug_selector(|| "agent-file-picker".into())
            .key_context(picker_context)
            .w(width)
            .max_h(px(260.))
            .overflow_hidden()
            .capture_key_down(move |event: &KeyDownEvent, window, cx| {
                let mods = event.keystroke.modifiers;
                let ctrl_only =
                    mods.control && !mods.shift && !mods.alt && !mods.platform && !mods.function;
                if ctrl_only && matches!(event.keystroke.key.as_str(), "n" | "j") {
                    _ = nav_down_ws.update(cx, |this, cx| {
                        this.move_agent_file_picker_selection(1, window, cx);
                    });
                } else if ctrl_only && matches!(event.keystroke.key.as_str(), "p" | "k") {
                    _ = nav_up_ws.update(cx, |this, cx| {
                        this.move_agent_file_picker_selection(-1, window, cx);
                    });
                } else if crate::workspace::vim::is_escape_key(&event.keystroke) {
                    window.prevent_default();
                    cx.stop_propagation();
                    _ = key_escape_ws.update(cx, |this, cx| {
                        this.set_agent_file_picker_open(false, window, cx);
                        this.focus_open_agent_panel(window, cx);
                    });
                    _ = key_escape_popup.update(cx, |state, cx| state.dismiss(window, cx));
                }
            })
            .capture_action(move |_: &MoveDown, window, cx| {
                _ = move_down_ws.update(cx, |this, cx| {
                    this.move_agent_file_picker_selection(1, window, cx);
                });
            })
            .capture_action(move |_: &MoveUp, window, cx| {
                _ = move_up_ws.update(cx, |this, cx| {
                    this.move_agent_file_picker_selection(-1, window, cx);
                });
            })
            .capture_action(move |action: &InputEnter, window, cx| {
                if action.secondary || action.shift {
                    return;
                }
                let picked = enter_ws
                    .update(cx, |this, cx| {
                        let items = this.collect_agent_file_picker_items(cx);
                        let idx = this
                            .agent_panel
                            .file_picker_selected
                            .min(items.len().saturating_sub(1));
                        if let Some((path, _, _)) = items.get(idx) {
                            window.prevent_default();
                            cx.stop_propagation();
                            let attachment = ContextAttachment::File { path: path.clone() };
                            if !this.agent_panel.attachments.contains(&attachment) {
                                this.agent_panel.attachments.push(attachment);
                            }
                            this.agent_panel.file_picker_open = false;
                            this.focus_agent_composer(window, cx);
                            cx.notify();
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if picked {
                    _ = enter_popup.update(cx, |state, cx| state.dismiss(window, cx));
                }
            })
            .capture_action(move |_: &InputEscape, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                _ = escape_ws.update(cx, |this, cx| {
                    this.set_agent_file_picker_open(false, window, cx);
                    this.focus_agent_composer(window, cx);
                });
                _ = escape_popup.update(cx, |state, cx| state.dismiss(window, cx));
            })
            .child(
                div()
                    .p_2()
                    .border_b_1()
                    .border_color(colors.border.opacity(0.45))
                    .debug_selector(|| "agent-file-picker-filter".into())
                    .child(
                        Input::new(&self.agent_panel.file_picker_filter)
                            .small()
                            .bg(search_field_background(cx))
                            .cleanable(true)
                            .w_full(),
                    ),
            )
            .child(
                v_flex()
                    .id("agent-file-picker-scroll-wrap")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .max_h(px(210.))
                    .child(
                        v_flex()
                            .id("agent-file-picker-list")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.agent_panel.file_picker_scroll)
                            .p_1()
                            .gap_0p5()
                            .when(items.is_empty(), |list| {
                                list.child(
                                    div()
                                        .px_2()
                                        .py_2()
                                        .text_xs()
                                        .text_color(colors.muted)
                                        .child(t!("agent.no_files_matching")),
                                )
                            })
                            .children(items.into_iter().enumerate().map(
                                |(idx, (path, is_open, is_dir))| {
                                    let is_selected = idx == selected_idx;
                                    let row_ws = workspace.clone();
                                    let row_popup = popup.clone();
                                    let click_path = path.clone();
                                    h_flex()
                                        .id(SharedString::from(format!("agent-file-row:{idx}")))
                                        .debug_selector(move || format!("agent-file-row:{idx}"))
                                        .w_full()
                                        .px_2()
                                        .py_1()
                                        .gap_1p5()
                                        .items_center()
                                        .rounded(px(5.))
                                        .cursor_pointer()
                                        .when(is_selected, |row| row.bg(colors.selection_bg()))
                                        .when(!is_selected, |row| row.hover(|s| s.bg(colors.hover)))
                                        .on_click(move |_, window, cx| {
                                            _ = row_ws.update(cx, |this, cx| {
                                                let attachment = ContextAttachment::File {
                                                    path: click_path.clone(),
                                                };
                                                if !this
                                                    .agent_panel
                                                    .attachments
                                                    .contains(&attachment)
                                                {
                                                    this.agent_panel.attachments.push(attachment);
                                                }
                                                this.agent_panel.file_picker_open = false;
                                                this.focus_agent_composer(window, cx);
                                                cx.notify();
                                            });
                                            _ = row_popup
                                                .update(cx, |state, cx| state.dismiss(window, cx));
                                        })
                                        .child(icon(
                                            if is_dir {
                                                IconName::Folder
                                            } else {
                                                IconName::FileText
                                            },
                                            if is_selected {
                                                colors.accent
                                            } else {
                                                colors.muted
                                            },
                                            12.,
                                        ))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(meta_size)
                                                .when(is_selected, |l| l.font_semibold())
                                                .when(!is_selected, |l| l.font_medium())
                                                .text_color(colors.ink)
                                                .child(path),
                                        )
                                        .when(is_open, |row| {
                                            row.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .px_1()
                                                    .py(px(1.))
                                                    .rounded(px(4.))
                                                    .bg(colors.accent.opacity(0.14))
                                                    .text_size(micro_size)
                                                    .text_color(colors.accent)
                                                    .child(t!("agent.open_files")),
                                            )
                                        })
                                },
                            )),
                    )
                    .child(pane_scrollbar(&self.agent_panel.file_picker_scroll)),
            )
            .into_any_element()
    }

    fn accept_selected_completion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let candidates = self
            .agent_panel
            .completion
            .as_ref()
            .map(|s| self.collect_completion_candidates(s, cx))
            .unwrap_or_default();
        if let Some(state) = &self.agent_panel.completion {
            let idx = state.selected_index.min(candidates.len().saturating_sub(1));
            if let Some(chosen) = candidates.get(idx).cloned() {
                self.accept_completion_candidate(chosen, window, cx);
                return;
            }
        }
        self.agent_panel.completion = None;
        cx.notify();
    }

    fn move_completion_selection(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(state) = &self.agent_panel.completion else {
            return false;
        };
        let count = self.collect_completion_candidates(state, cx).len();
        window.prevent_default();
        cx.stop_propagation();
        if count > 0
            && let Some(state) = &mut self.agent_panel.completion
        {
            let next = if forward {
                (state.selected_index + 1) % count
            } else if state.selected_index == 0 {
                count - 1
            } else {
                state.selected_index - 1
            };
            state.selected_index = next;
            self.agent_panel.completion_scroll.scroll_to_item(next);
            cx.notify();
        }
        true
    }

    fn accept_completion_candidate(
        &mut self,
        chosen: CompletionCandidate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_panel.is_composer_read_only() {
            self.agent_panel.completion = None;
            cx.notify();
            return;
        }
        let Some(state) = self.agent_panel.completion.take() else {
            return;
        };
        let current = self.agent_panel.composer_input.read(cx).value().to_string();
        let start = state.replace_range.start.min(current.len());
        let end = state.replace_range.end.min(current.len());

        if let CompletionCandidate::Command {
            builtin: Some(builtin),
            ..
        } = chosen
        {
            let next = format!("{}{}", &current[..start], &current[end..]);
            let trimmed = next.trim().to_owned();
            match builtin {
                BuiltinSlashCommand::New => {
                    self.agent_panel.composer_input.update(cx, |input, cx| {
                        input.set_value(trimmed, window, cx);
                    });
                    self.start_new_agent_session(window, cx);
                }
                BuiltinSlashCommand::Fork => {
                    self.agent_panel.composer_input.update(cx, |input, cx| {
                        input.set_value(trimmed, window, cx);
                    });
                    self.fork_current_agent_session(window, cx);
                }
                BuiltinSlashCommand::Compact => {
                    self.agent_panel.composer_input.update(cx, |input, cx| {
                        input.set_value("", window, cx);
                    });
                    if trimmed.is_empty() {
                        self.compact_agent_context(window, cx);
                    } else {
                        self.compact_agent_context_with_instructions(Some(trimmed), window, cx);
                    }
                }
            }
            cx.notify();
            return;
        }

        let insertion = match chosen {
            CompletionCandidate::File { path, .. } => {
                if current[end..]
                    .chars()
                    .next()
                    .is_some_and(char::is_whitespace)
                {
                    path
                } else {
                    format!("{path} ")
                }
            }
            CompletionCandidate::Command { name, .. } => format!("/{name} "),
            CompletionCandidate::Skill { name, .. } => format!("${name} "),
        };
        self.agent_panel.suppress_next_completion_update = true;
        self.agent_panel.composer_input.update(cx, |input, cx| {
            input.edit_ranges(&[(start..end, insertion)], window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    pub(super) fn try_dispatch_builtin_slash_command(
        &mut self,
        trimmed: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        enum Action {
            New,
            Fork,
            Compact(Option<String>),
        }

        let action = if trimmed == "/new" {
            Some(Action::New)
        } else if matches!(
            self.agent_panel.run_state,
            AgentRunState::Closed | AgentRunState::Failed(_)
        ) {
            None
        } else if trimmed == "/fork" && self.agent_panel.capabilities.supports_session_fork {
            Some(Action::Fork)
        } else if let Some(rest) = trimmed.strip_prefix("/compact")
            && (rest.is_empty() || rest.starts_with(char::is_whitespace))
            && self.agent_panel.capabilities.supports_compaction
        {
            let instructions = rest.trim();
            Some(Action::Compact(
                (!instructions.is_empty()).then(|| instructions.to_owned()),
            ))
        } else {
            None
        };

        let Some(action) = action else {
            return false;
        };

        self.agent_panel.composer_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        self.agent_panel.completion = None;
        match action {
            Action::New => self.start_new_agent_session(window, cx),
            Action::Fork => self.fork_current_agent_session(window, cx),
            Action::Compact(instructions) => {
                self.compact_agent_context_with_instructions(instructions, window, cx);
            }
        }
        cx.notify();
        true
    }

    fn composer_handles_escape(&self) -> bool {
        !self.agent_panel.file_picker_open
            && (self.agent_panel.completion.is_some()
                || self.agent_panel.usage_popover_open
                || self.agent_panel.pending_edit.is_some()
                || self.config.current().keyboard.vim_mode)
    }

    pub(super) fn render_agent_queue_strip(
        &self,
        cx: &Context<Self>,
        colors: Palette,
    ) -> Option<AnyElement> {
        if self.agent_panel.focused_subagent().is_some() {
            return None;
        }
        let has_remote = !self.agent_panel.steering_queue.is_empty()
            || !self.agent_panel.follow_up_queue.is_empty();
        let total_count = usize::from(self.agent_panel.pending_immediate_prompt.is_some())
            + self.agent_panel.steering_queue.len()
            + self.agent_panel.follow_up_queue.len()
            + self.agent_panel.local_queued_prompts.len();
        if total_count == 0 {
            return None;
        }

        let is_read_only = self.agent_panel.is_composer_read_only();
        let meta_size = (cx.theme().font_size - px(1.)).max(px(11.));
        let micro_size = (cx.theme().font_size - px(1.5)).max(px(10.5));

        Some(
            v_flex()
                .id("agent-queue-strip")
                .debug_selector(|| "agent-queue-strip".into())
                .mx_2()
                .mb_1p5()
                .rounded(px(8.))
                .bg(colors.soft.opacity(0.5))
                .border_1()
                .border_color(colors.border.opacity(0.4))
                .flex_shrink_0()
                .overflow_hidden()
                .child(
                    h_flex()
                        .px_2p5()
                        .py_1()
                        .gap_1p5()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(colors.border.opacity(0.25))
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .min_w_0()
                                .child(icon(IconName::ListOrdered, colors.muted, 11.))
                                .child(
                                    div()
                                        .text_size(micro_size)
                                        .font_medium()
                                        .text_color(colors.muted)
                                        .child(t!(
                                            "agent.queued_messages_header",
                                            count = total_count
                                        )),
                                ),
                        )
                        .when(has_remote, |hdr| {
                            hdr.child(
                                quiet_button("agent-remote-queue-restore")
                                    .debug_selector(|| "agent-remote-queue-restore".into())
                                    .h(px(18.))
                                    .px_1p5()
                                    .label_size(micro_size)
                                    .disabled(is_read_only)
                                    .label(t!("agent.restore_queue_to_edit"))
                                    .tooltip(t!("agent.restore_queue_tooltip"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.clear_remote_agent_queue(window, cx);
                                    })),
                            )
                        }),
                )
                .child(
                    v_flex()
                        .id("agent-queue-rows")
                        .max_h(px(132.))
                        .overflow_y_scroll()
                        .py_0p5()
                        .when_some(
                            self.agent_panel.pending_immediate_prompt.as_ref(),
                            |list, prompt| {
                                let preview = prompt.preview_text();
                                let tooltip_text = prompt.full_tooltip_text();
                                let att_count = prompt.attachment_count();
                                list.child(
                                    h_flex()
                                        .id("agent-immediate-queue-row")
                                        .debug_selector(|| "agent-immediate-queue-row".into())
                                        .w_full()
                                        .px_2()
                                        .py_1()
                                        .gap_1p5()
                                        .items_center()
                                        .bg(colors.accent.opacity(0.06))
                                        .child(
                                            h_flex()
                                                .flex_shrink_0()
                                                .gap_1()
                                                .px_1p5()
                                                .py(px(1.))
                                                .items_center()
                                                .rounded(px(4.))
                                                .bg(colors.accent.opacity(0.14))
                                                .child(
                                                    Spinner::new()
                                                        .with_size(gpui_component::Size::XSmall)
                                                        .color(colors.accent),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(micro_size)
                                                        .font_medium()
                                                        .text_color(colors.accent)
                                                        .child(t!("agent.sending_now_badge")),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .id("agent-immediate-queue-text")
                                                .flex_1()
                                                .min_w_0()
                                                .gap_1()
                                                .items_center()
                                                .when(!tooltip_text.is_empty(), |el| {
                                                    el.managed_tooltip_at(
                                                        Placement::Top,
                                                        move |window, cx| {
                                                            queue_item_tooltip(
                                                                tooltip_text.clone(),
                                                                window,
                                                                cx,
                                                            )
                                                        },
                                                    )
                                                })
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(meta_size)
                                                        .text_color(colors.ink)
                                                        .child(preview),
                                                )
                                                .when(att_count > 0, |el| {
                                                    el.child(
                                                        h_flex()
                                                            .flex_shrink_0()
                                                            .gap_0p5()
                                                            .px_1()
                                                            .py(px(0.5))
                                                            .items_center()
                                                            .rounded(px(4.))
                                                            .bg(colors.soft)
                                                            .child(icon(
                                                                IconName::FileText,
                                                                colors.muted,
                                                                10.,
                                                            ))
                                                            .child(
                                                                div()
                                                                    .text_size(micro_size)
                                                                    .text_color(colors.muted)
                                                                    .child(att_count.to_string()),
                                                            ),
                                                    )
                                                }),
                                        )
                                        .child(
                                            h_flex()
                                                .flex_shrink_0()
                                                .gap_0p5()
                                                .items_center()
                                                .child(
                                                    compact_icon_button(
                                                        "agent-immediate-queue-edit",
                                                        IconName::Pencil,
                                                        t!("agent.edit_queued_tooltip"),
                                                    )
                                                    .debug_selector(|| {
                                                        "agent-immediate-queue-edit".into()
                                                    })
                                                    .size(px(18.))
                                                    .disabled(is_read_only)
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.edit_pending_immediate_prompt(
                                                            window, cx,
                                                        );
                                                    })),
                                                )
                                                .child(
                                                    compact_icon_button(
                                                        "agent-immediate-queue-cancel",
                                                        IconName::X,
                                                        t!("agent.remove_queued_tooltip"),
                                                    )
                                                    .debug_selector(|| {
                                                        "agent-immediate-queue-cancel".into()
                                                    })
                                                    .size(px(18.))
                                                    .disabled(is_read_only)
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.agent_panel.pending_immediate_prompt =
                                                            None;
                                                        cx.notify();
                                                    })),
                                                ),
                                        ),
                                )
                            },
                        )
                        .children(self.agent_panel.steering_queue.iter().enumerate().map(
                            |(idx, item)| {
                                let preview = collapse_whitespace(item);
                                let full_text = item.clone();
                                h_flex()
                                    .id(SharedString::from(format!("agent-steer-row:{idx}")))
                                    .debug_selector(move || format!("agent-steer-row:{idx}"))
                                    .w_full()
                                    .px_2()
                                    .py_1()
                                    .gap_1p5()
                                    .items_center()
                                    .rounded(px(5.))
                                    .hover(|s| s.bg(colors.hover.opacity(0.55)))
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px_1p5()
                                            .py(px(1.))
                                            .rounded(px(4.))
                                            .bg(colors.accent.opacity(0.12))
                                            .text_size(micro_size)
                                            .font_medium()
                                            .text_color(colors.accent)
                                            .child(t!("agent.steer")),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "agent-steer-text:{idx}"
                                            )))
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(meta_size)
                                            .text_color(colors.ink)
                                            .when(!full_text.trim().is_empty(), |el| {
                                                el.managed_tooltip_at(
                                                    Placement::Top,
                                                    move |window, cx| {
                                                        queue_item_tooltip(
                                                            full_text.clone(),
                                                            window,
                                                            cx,
                                                        )
                                                    },
                                                )
                                            })
                                            .child(preview),
                                    )
                            },
                        ))
                        .children(self.agent_panel.follow_up_queue.iter().enumerate().map(
                            |(idx, item)| {
                                let preview = collapse_whitespace(item);
                                let full_text = item.clone();
                                h_flex()
                                    .id(SharedString::from(format!("agent-followup-row:{idx}")))
                                    .debug_selector(move || format!("agent-followup-row:{idx}"))
                                    .w_full()
                                    .px_2()
                                    .py_1()
                                    .gap_1p5()
                                    .items_center()
                                    .rounded(px(5.))
                                    .hover(|s| s.bg(colors.hover.opacity(0.55)))
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px_1p5()
                                            .py(px(1.))
                                            .rounded(px(4.))
                                            .bg(colors.soft)
                                            .text_size(micro_size)
                                            .font_medium()
                                            .text_color(colors.muted)
                                            .child(t!("agent.queue")),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "agent-followup-text:{idx}"
                                            )))
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(meta_size)
                                            .text_color(colors.ink)
                                            .when(!full_text.trim().is_empty(), |el| {
                                                el.managed_tooltip_at(
                                                    Placement::Top,
                                                    move |window, cx| {
                                                        queue_item_tooltip(
                                                            full_text.clone(),
                                                            window,
                                                            cx,
                                                        )
                                                    },
                                                )
                                            })
                                            .child(preview),
                                    )
                            },
                        ))
                        .children(
                            self.agent_panel
                                .local_queued_prompts
                                .iter()
                                .enumerate()
                                .map(|(idx, item)| {
                                    let preview = item.preview_text();
                                    let tooltip_text = item.full_tooltip_text();
                                    let att_count = item.attachment_count();
                                    h_flex()
                                        .id(SharedString::from(format!(
                                            "agent-local-queue-row:{idx}"
                                        )))
                                        .debug_selector(move || {
                                            format!("agent-local-queue-row:{idx}")
                                        })
                                        .w_full()
                                        .px_2()
                                        .py_1()
                                        .gap_1p5()
                                        .items_center()
                                        .rounded(px(5.))
                                        .hover(|s| s.bg(colors.hover.opacity(0.55)))
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .px_1p5()
                                                .py(px(1.))
                                                .rounded(px(4.))
                                                .bg(colors.soft)
                                                .text_size(micro_size)
                                                .font_medium()
                                                .text_color(colors.muted)
                                                .child(t!("agent.queue")),
                                        )
                                        .child(
                                            h_flex()
                                                .id(SharedString::from(format!(
                                                    "agent-local-queue-text:{idx}"
                                                )))
                                                .flex_1()
                                                .min_w_0()
                                                .gap_1()
                                                .items_center()
                                                .when(!tooltip_text.is_empty(), |el| {
                                                    el.managed_tooltip_at(
                                                        Placement::Top,
                                                        move |window, cx| {
                                                            queue_item_tooltip(
                                                                tooltip_text.clone(),
                                                                window,
                                                                cx,
                                                            )
                                                        },
                                                    )
                                                })
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(meta_size)
                                                        .text_color(colors.ink)
                                                        .child(preview),
                                                )
                                                .when(att_count > 0, |el| {
                                                    el.child(
                                                        h_flex()
                                                            .flex_shrink_0()
                                                            .gap_0p5()
                                                            .px_1()
                                                            .py(px(0.5))
                                                            .items_center()
                                                            .rounded(px(4.))
                                                            .bg(colors.soft)
                                                            .child(icon(
                                                                IconName::FileText,
                                                                colors.muted,
                                                                10.,
                                                            ))
                                                            .child(
                                                                div()
                                                                    .text_size(micro_size)
                                                                    .text_color(colors.muted)
                                                                    .child(att_count.to_string()),
                                                            ),
                                                    )
                                                }),
                                        )
                                        .child(
                                            h_flex()
                                                .flex_shrink_0()
                                                .gap_0p5()
                                                .items_center()
                                                .child(
                                                    compact_icon_button(
                                                        SharedString::from(format!(
                                                            "agent-local-queue-send-now:{idx}"
                                                        )),
                                                        IconName::Send,
                                                        t!("agent.send_now_tooltip"),
                                                    )
                                                    .debug_selector(move || {
                                                        format!("agent-local-queue-send-now:{idx}")
                                                    })
                                                    .size(px(18.))
                                                    .disabled(is_read_only)
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.send_local_queued_prompt_immediately(
                                                                idx, window, cx,
                                                            );
                                                        },
                                                    )),
                                                )
                                                .child(
                                                    compact_icon_button(
                                                        SharedString::from(format!(
                                                            "agent-local-queue-edit:{idx}"
                                                        )),
                                                        IconName::Pencil,
                                                        t!("agent.edit_queued_tooltip"),
                                                    )
                                                    .debug_selector(move || {
                                                        format!("agent-local-queue-edit:{idx}")
                                                    })
                                                    .size(px(18.))
                                                    .disabled(is_read_only)
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.edit_local_queued_prompt(
                                                                idx, window, cx,
                                                            );
                                                        },
                                                    )),
                                                )
                                                .child(
                                                    compact_icon_button(
                                                        SharedString::from(format!(
                                                            "agent-local-queue-remove:{idx}"
                                                        )),
                                                        IconName::X,
                                                        t!("agent.remove_queued_tooltip"),
                                                    )
                                                    .debug_selector(move || {
                                                        format!("agent-local-queue-remove:{idx}")
                                                    })
                                                    .size(px(18.))
                                                    .disabled(is_read_only)
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            if idx
                                                                < this
                                                                    .agent_panel
                                                                    .local_queued_prompts
                                                                    .len()
                                                            {
                                                                this.agent_panel
                                                                    .local_queued_prompts
                                                                    .remove(idx);
                                                                cx.notify();
                                                            }
                                                        },
                                                    )),
                                                ),
                                        )
                                }),
                        ),
                )
                .into_any_element(),
        )
    }

    pub(super) fn render_agent_composer(
        &self,
        window: &Window,
        cx: &Context<Self>,
        colors: Palette,
    ) -> AnyElement {
        let focused_sub = self.agent_panel.focused_subagent();
        let in_subagent = focused_sub.is_some();
        let streaming = focused_sub
            .map(|sub| sub.is_active())
            .unwrap_or_else(|| self.agent_panel.is_streaming_or_active());
        let can_abort = focused_sub
            .map(|sub| sub.info.capabilities.can_cancel)
            .unwrap_or(true);
        let has_selection = self.active_editor_has_selection(cx);
        let completion_candidates = self
            .agent_panel
            .completion
            .as_ref()
            .map(|state| self.collect_completion_candidates(state, cx))
            .unwrap_or_default();
        let completion_selected = self
            .agent_panel
            .completion
            .as_ref()
            .map_or(0, |state| state.selected_index)
            .min(completion_candidates.len().saturating_sub(1));

        let current_model_label = self
            .agent_panel
            .snapshot
            .model
            .as_ref()
            .map(|m| m.name.clone().unwrap_or_else(|| m.id.clone()))
            .unwrap_or_else(|| t!("agent.model").into_owned());
        let current_thinking = self
            .agent_panel
            .snapshot
            .thinking_level
            .as_deref()
            .map(|level| {
                self.agent_panel
                    .thinking_level_choices
                    .iter()
                    .find(|c| c.value == level && !c.name.trim().is_empty())
                    .map(|c| c.name.clone())
                    .unwrap_or_else(|| level.to_owned())
            })
            .unwrap_or_else(|| t!("agent.thinking_level").into_owned());
        let current_mode_label = self
            .agent_panel
            .current_mode_id
            .as_deref()
            .and_then(|id| self.agent_panel.modes.iter().find(|m| m.id == id))
            .or_else(|| self.agent_panel.modes.first())
            .map(|m| m.name.clone())
            .unwrap_or_else(|| t!("agent.mode").into_owned());

        let can_select_mode = !in_subagent && !self.agent_panel.modes.is_empty();
        let can_select_model = !in_subagent
            && self.agent_panel.capabilities.supports_model_selection
            && !self.agent_panel.models.is_empty();
        let can_select_thinking = !in_subagent
            && self.agent_panel.capabilities.supports_thinking_level
            && (!self.agent_panel.thinking_levels.is_empty()
                || !self.agent_panel.thinking_level_choices.is_empty());
        let visible_config_options: Vec<_> = if in_subagent {
            Vec::new()
        } else {
            self.agent_panel
                .config_options
                .iter()
                .filter(|opt| !opt.options.is_empty())
                .cloned()
                .collect()
        };
        let has_acp_pickers = can_select_mode || !visible_config_options.is_empty();
        let workspace = cx.weak_entity();

        let body_size = cx.theme().font_size;
        let meta_size = (body_size - px(1.)).max(px(11.));
        let micro_size = (body_size - px(1.5)).max(px(10.5));

        let composer_focused = self
            .agent_panel
            .composer_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let completion_popup = composer_focused
            .then(|| self.agent_panel.completion.as_ref())
            .flatten()
            .map(|state| {
                let candidates = completion_candidates.clone();
                let empty_msg = match state.trigger {
                    CompletionTrigger::File => t!("agent.no_files_matching"),
                    CompletionTrigger::Command => t!("agent.no_commands_matching"),
                    CompletionTrigger::Skill => t!("agent.no_skills_matching"),
                };
                v_flex()
                    .id("agent-at-completion-popup")
                    .debug_selector(|| "agent-at-completion-popup".into())
                    .absolute()
                    .bottom_full()
                    .left(px(8.))
                    .right(px(8.))
                    .mb(px(4.))
                    .max_h(px(156.))
                    .overflow_y_scroll()
                    .track_scroll(&self.agent_panel.completion_scroll)
                    .p_1()
                    .gap_0p5()
                    .popover_style(cx)
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .when(candidates.is_empty(), |list| {
                        list.child(
                            div()
                                .px_2()
                                .py_1()
                                .text_xs()
                                .text_color(colors.muted)
                                .child(empty_msg),
                        )
                    })
                    .children(candidates.into_iter().enumerate().map(|(idx, candidate)| {
                        let selected = idx == completion_selected;
                        let chosen = candidate.clone();
                        let (row_icon, primary, hint, desc) = match candidate {
                            CompletionCandidate::File {
                                path,
                                is_dir,
                                has_line,
                            } => (
                                if is_dir {
                                    IconName::Folder
                                } else if has_line {
                                    IconName::Code
                                } else {
                                    IconName::FileText
                                },
                                path,
                                None,
                                String::new(),
                            ),
                            CompletionCandidate::Command {
                                name,
                                description,
                                input_hint,
                                ..
                            } => (
                                IconName::Terminal,
                                format!("/{name}"),
                                input_hint,
                                description,
                            ),
                            CompletionCandidate::Skill { name, description } => {
                                (IconName::Sparkles, format!("${name}"), None, description)
                            }
                        };
                        h_flex()
                            .id(SharedString::from(format!("agent-at-item:{idx}")))
                            .debug_selector(move || format!("agent-at-item:{idx}"))
                            .px_2()
                            .py_1()
                            .gap_1p5()
                            .items_center()
                            .rounded(px(4.))
                            .cursor_pointer()
                            .when(selected, |row| row.bg(colors.selection_bg()))
                            .when(!selected, |row| row.hover(|s| s.bg(colors.hover)))
                            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.accept_completion_candidate(chosen.clone(), window, cx);
                            }))
                            .child(icon(
                                row_icon,
                                if selected {
                                    colors.accent
                                } else {
                                    colors.muted
                                },
                                12.,
                            ))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .when(selected, |l| l.font_semibold())
                                    .when(!selected, |l| l.font_medium())
                                    .text_color(colors.ink)
                                    .child(primary),
                            )
                            .when_some(hint, |row, h| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(micro_size)
                                        .text_color(colors.muted)
                                        .child(h),
                                )
                            })
                            .when(!desc.trim().is_empty(), |row| {
                                row.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(micro_size)
                                        .text_color(colors.muted)
                                        .child(desc),
                                )
                            })
                    }))
                    .into_any_element()
            });

        let has_prompt_text = !self
            .agent_panel
            .composer_input
            .read(cx)
            .value()
            .trim()
            .is_empty();
        let is_read_only = self.agent_panel.is_composer_read_only();
        let is_session_unavailable = !in_subagent
            && matches!(
                self.agent_panel.run_state,
                AgentRunState::Failed(_) | AgentRunState::Closed
            );
        let can_send =
            !is_read_only && (has_prompt_text || !self.agent_panel.attachments.is_empty());
        let can_compact = !in_subagent
            && !is_read_only
            && !is_session_unavailable
            && !streaming
            && self.agent_panel.capabilities.supports_compaction
            && !self.agent_panel.transcript.is_empty();
        let is_editing = !in_subagent && self.agent_panel.pending_edit.is_some();
        let applying_edit = !in_subagent
            && self
                .agent_panel
                .pending_edit
                .as_ref()
                .is_some_and(|e| e.submitting.is_some());
        let abort_in_flight = focused_sub
            .map(|sub| sub.abort_in_flight)
            .unwrap_or(self.agent_panel.abort_in_flight);
        let is_focused = self
            .agent_panel
            .composer_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let active_usage = focused_sub
            .map(|sub| sub.usage.as_ref())
            .unwrap_or(self.agent_panel.usage.as_ref());
        let model_context_window = focused_sub
            .and_then(|sub| sub.info.model.as_ref().and_then(|m| m.context_window))
            .or_else(|| {
                self.agent_panel
                    .snapshot
                    .model
                    .as_ref()
                    .and_then(|m| m.context_window)
            });
        let usage_info = active_usage.and_then(|u| {
            let total = if u.total_tokens > 0 {
                u.total_tokens
            } else {
                u.input + u.output + u.thought_tokens + u.cache_read + u.cache_write
            };
            let used_tokens = u.context_tokens.unwrap_or(total);
            if total == 0 && used_tokens == 0 {
                return None;
            }
            let window_tokens = u.context_window.or(model_context_window).filter(|w| *w > 0);
            let percent = u
                .context_percent
                .or_else(|| window_tokens.map(|w| (used_tokens as f64 / w as f64) * 100.0));
            let ratio = percent.map(|p| (p as f32 / 100.0).clamp(0.0, 1.0));
            Some(ContextUsageInfo {
                used_tokens,
                window_tokens,
                percent,
                ratio,
                input: u.input,
                output: u.output,
                thought_tokens: u.thought_tokens,
                cache_read: u.cache_read,
                cache_write: u.cache_write,
                cost_total: u.cost_total,
                can_compact,
                usage_popover_open: self.agent_panel.usage_popover_open,
                workspace: workspace.clone(),
            })
        });

        let composer_shadow = if cx.theme().mode.is_dark() {
            vec![BoxShadow {
                color: hsla(0., 0., 0., 0.28),
                offset: point(px(0.), px(2.)),
                blur_radius: px(8.),
                spread_radius: px(0.),
                inset: false,
            }]
        } else {
            vec![
                BoxShadow {
                    color: hsla(0., 0., 0., 0.06),
                    offset: point(px(0.), px(2.)),
                    blur_radius: px(8.),
                    spread_radius: px(0.),
                    inset: false,
                },
                BoxShadow {
                    color: hsla(0., 0., 0., 0.03),
                    offset: point(px(0.), px(1.)),
                    blur_radius: px(2.),
                    spread_radius: px(0.),
                    inset: false,
                },
            ]
        };

        let mut composer_context = KeyContext::default();
        composer_context.add("AgentComposer");
        if completion_popup.is_some() {
            composer_context.add("AgentCompletion");
        }

        v_flex()
            .id("agent-composer")
            .debug_selector(|| "agent-composer".into())
            .key_context(composer_context)
            .relative()
            .flex_shrink_0()
            .mx_2()
            .mb_2()
            .px_1p5()
            .py_1p5()
            .gap_1()
            .rounded(px(12.))
            .bg(colors.elevated)
            .border_1()
            .border_color(if is_read_only {
                colors.border.opacity(0.45)
            } else if is_editing {
                colors.accent.opacity(0.55)
            } else if is_focused {
                colors.accent.opacity(0.45)
            } else {
                colors.border.opacity(0.65)
            })
            .when(is_read_only, |c| c.opacity(0.75))
            .shadow(composer_shadow)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if !window.default_prevented() {
                        if !this.agent_panel.is_composer_read_only()
                            && !this
                                .agent_panel
                                .composer_input
                                .read(cx)
                                .focus_handle(cx)
                                .is_focused(window)
                        {
                            this.focus_agent_composer(window, cx);
                        }
                        window.prevent_default();
                    }
                }),
            )
            .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if this.agent_panel.file_picker_open {
                    return;
                }
                let key = event.keystroke.key.as_str();
                let mods = event.keystroke.modifiers;
                let ctrl_only =
                    mods.control && !mods.shift && !mods.alt && !mods.platform && !mods.function;

                if this.agent_panel.completion.is_some() {
                    if (key == "down" && !mods.modified())
                        || (ctrl_only && matches!(key, "n" | "j"))
                    {
                        this.move_completion_selection(true, window, cx);
                        return;
                    }
                    if (key == "up" && !mods.modified())
                        || (ctrl_only && matches!(key, "p" | "k"))
                    {
                        this.move_completion_selection(false, window, cx);
                        return;
                    }
                    match key {
                        "tab" | "enter" if !mods.modified() => {
                            if this.agent_panel.is_composer_read_only() {
                                return;
                            }
                            window.prevent_default();
                            cx.stop_propagation();
                            this.accept_selected_completion(window, cx);
                            return;
                        }
                        _ if crate::workspace::vim::is_escape_key(&event.keystroke) => {
                            window.prevent_default();
                            cx.stop_propagation();
                            this.agent_panel.completion = None;
                            cx.notify();
                            return;
                        }
                        "left" | "right" | "home" | "end" => {
                            let ws = cx.weak_entity();
                            window.defer(cx, move |window, cx| {
                                _ = ws.update(cx, |this, cx| {
                                    this.update_composer_completion(window, cx);
                                    cx.notify();
                                });
                            });
                        }
                        _ => {}
                    }
                } else if !mods.modified()
                    && ((key == "up" && this.navigate_agent_prompt_history(true, window, cx))
                        || (key == "down" && this.navigate_agent_prompt_history(false, window, cx)))
                {
                    window.prevent_default();
                    cx.stop_propagation();
                    return;
                }

                if key == "enter" && mods.alt && !mods.shift && !mods.control && !mods.platform {
                    if this.agent_panel.is_composer_read_only() {
                        return;
                    }
                    window.prevent_default();
                    cx.stop_propagation();
                    let delivery = if this
                        .agent_panel
                        .focused_subagent()
                        .map(|sub| sub.is_active())
                        .unwrap_or_else(|| this.agent_panel.is_streaming_or_active())
                    {
                        DeliveryMode::FollowUp
                    } else {
                        DeliveryMode::Normal
                    };
                    this.send_agent_prompt(delivery, window, cx);
                } else if crate::workspace::vim::is_escape_key(&event.keystroke)
                    && !this.agent_panel.composer_input.read(cx).is_composing()
                    && this.composer_handles_escape()
                {
                    window.prevent_default();
                    cx.stop_propagation();
                    this.handle_composer_escape(window, cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                if !this.agent_panel.file_picker_open
                    && !this.move_completion_selection(true, window, cx)
                    && this.navigate_agent_prompt_history(false, window, cx)
                {
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                if !this.agent_panel.file_picker_open
                    && !this.move_completion_selection(false, window, cx)
                    && this.navigate_agent_prompt_history(true, window, cx)
                {
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                if !this.agent_panel.file_picker_open
                    && this.agent_panel.completion.is_some()
                    && !this.agent_panel.is_composer_read_only()
                {
                    window.prevent_default();
                    cx.stop_propagation();
                    this.accept_selected_completion(window, cx);
                }
            }))
            .capture_action(cx.listener(|this, action: &InputEnter, window, cx| {
                if !this.agent_panel.file_picker_open
                    && !action.secondary
                    && !action.shift
                    && this.agent_panel.completion.is_some()
                    && !this.agent_panel.is_composer_read_only()
                {
                    window.prevent_default();
                    cx.stop_propagation();
                    this.accept_selected_completion(window, cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &InputEscape, window, cx| {
                if !this.agent_panel.file_picker_open
                    && !this.agent_panel.composer_input.read(cx).is_composing()
                    && this.composer_handles_escape()
                {
                    window.prevent_default();
                    cx.stop_propagation();
                    this.handle_composer_escape(window, cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &Outdent, window, cx| {
                if cfg!(not(target_os = "macos"))
                    && !this.agent_panel.file_picker_open
                    && !this.agent_panel.composer_input.read(cx).is_composing()
                    && this.composer_handles_escape()
                {
                    window.prevent_default();
                    cx.stop_propagation();
                    this.handle_composer_escape(window, cx);
                }
            }))
            .when_some(completion_popup, |composer, popup| composer.child(popup))
            .when(is_editing, |composer| {
                composer.child(
                    h_flex()
                        .id("agent-edit-mode-banner")
                        .debug_selector(|| "agent-edit-mode-banner".into())
                        .w_full()
                        .px_2()
                        .py_1()
                        .gap_1p5()
                        .items_center()
                        .justify_between()
                        .rounded(px(7.))
                        .bg(colors.accent.opacity(0.10))
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_1p5()
                                .items_center()
                                .child(if applying_edit {
                                    Spinner::new()
                                        .with_size(gpui_component::Size::XSmall)
                                        .color(colors.accent)
                                        .into_any_element()
                                } else {
                                    icon(IconName::Pencil, colors.accent, 11.).into_any_element()
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(micro_size)
                                        .text_color(colors.ink)
                                        .child(if applying_edit {
                                            t!("agent.editing_applying")
                                        } else if self
                                            .agent_panel
                                            .capabilities
                                            .supports_in_place_rewind
                                            || self.agent_panel.capabilities.supports_session_delete
                                        {
                                            t!("agent.editing_in_place_banner")
                                        } else {
                                            t!("agent.editing_branch_banner")
                                        }),
                                ),
                        )
                        .child(
                            quiet_button("agent-edit-cancel-button")
                                .debug_selector(|| "agent-edit-cancel-button".into())
                                .h(px(20.))
                                .px_1p5()
                                .label_size(micro_size)
                                .disabled(applying_edit)
                                .label(t!("agent.cancel_edit"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.cancel_pending_message_edit(window, cx);
                                })),
                        ),
                )
            })
            .when(!self.agent_panel.attachments.is_empty(), |composer| {
                composer.child(
                    h_flex()
                        .id("agent-attachment-strip")
                        .debug_selector(|| "agent-attachment-strip".into())
                        .flex_wrap()
                        .gap_1()
                        .items_center()
                        .children(self.agent_panel.attachments.iter().enumerate().map(
                            |(idx, att)| {
                                let icon_name = match att {
                                    ContextAttachment::File { .. } => IconName::FileText,
                                    ContextAttachment::Selection { .. } => IconName::Code,
                                    ContextAttachment::LeanGoal { .. } => IconName::Sparkles,
                                    ContextAttachment::Image { .. } => IconName::Image,
                                };
                                let label = att.chip_label();
                                let jump_path = att.path().to_owned();
                                let jump_line = att.line();
                                let jump_image = match att {
                                    ContextAttachment::Image {
                                        label, thumbnail, ..
                                    } => Some((label.clone(), thumbnail.clone())),
                                    _ => None,
                                };
                                let jump_repo = self.repository.clone();
                                let jump_ws = workspace.clone();
                                let chip_icon = match att {
                                    ContextAttachment::Image {
                                        thumbnail: Some(thumb),
                                        ..
                                    } => img(thumb.clone())
                                        .size(px(13.))
                                        .rounded(px(2.))
                                        .object_fit(ObjectFit::Cover)
                                        .into_any_element(),
                                    _ => icon(icon_name, colors.accent, 11.).into_any_element(),
                                };
                                let jump_trigger = h_flex()
                                    .id(SharedString::from(format!("agent-att-jump:{idx}")))
                                    .gap_1()
                                    .items_center()
                                    .cursor_pointer()
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default()
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if let Some((title, thumb)) = &jump_image {
                                            if let Some(thumb) = thumb {
                                                this.open_image_preview(
                                                    ImageSource::Render(thumb.clone()),
                                                    title.clone().into(),
                                                    None,
                                                    window,
                                                    cx,
                                                );
                                            }
                                        } else {
                                            this.open_agent_repo_path(
                                                &jump_path, jump_line, window, cx,
                                            );
                                        }
                                    }))
                                    .child(chip_icon)
                                    .child(
                                        div()
                                            .text_size(meta_size)
                                            .text_color(colors.ink)
                                            .child(label),
                                    );
                                let jump_trigger = match att {
                                    ContextAttachment::File { path } => attach_agent_path_hover(
                                        jump_trigger,
                                        jump_ws,
                                        jump_repo,
                                        path.clone(),
                                        None,
                                        Placement::Top,
                                    ),
                                    ContextAttachment::Image {
                                        label,
                                        thumbnail: Some(thumb),
                                        ..
                                    } => {
                                        let label = label.clone();
                                        let thumb = thumb.clone();
                                        jump_trigger.managed_interactive_tooltip(
                                            move |bounds, _, _| {
                                                let label = label.clone();
                                                let thumb = thumb.clone();
                                                let repo = jump_repo.clone();
                                                let ws = jump_ws.clone();
                                                let view = OnceCell::new();
                                                Some(
                                                    TooltipRequest::new(bounds, move |window, cx| {
                                                        view.get_or_init(|| {
                                                            crate::docs::link_preview::LinkPreviewSource::for_agent(repo.clone(), ws.clone()).image_tooltip(
                                                                label.clone().into(),
                                                                thumb.clone(),
                                                                window,
                                                                cx,
                                                            )
                                                        })
                                                        .clone()
                                                    })
                                                    .with_placement(Placement::Top),
                                                )
                                            },
                                        )
                                    }
                                    ContextAttachment::Image {
                                        label,
                                        thumbnail: None,
                                        ..
                                    } => {
                                        let label = label.clone();
                                        jump_trigger.tooltip(move |window, cx| {
                                            Tooltip::new(label.clone()).build(window, cx)
                                        })
                                    }
                                    ContextAttachment::Selection {
                                        path,
                                        start_line,
                                        end_line,
                                        text,
                                    } => {
                                        let path = path.clone();
                                        let start_line = *start_line;
                                        let end_line = *end_line;
                                        let text = text.clone();
                                        jump_trigger.managed_interactive_tooltip(
                                            move |bounds, _, _| {
                                                let path = path.clone();
                                                let text = text.clone();
                                                let repo = jump_repo.clone();
                                                let ws = jump_ws.clone();
                                                let view = OnceCell::new();
                                                Some(
                                                    TooltipRequest::new(bounds, move |window, cx| {
                                                        view.get_or_init(|| {
                                                            let path_label = if start_line == end_line
                                                            {
                                                                format!("{path}:{start_line}")
                                                            } else {
                                                                format!(
                                                                    "{path}:{start_line}-{end_line}"
                                                                )
                                                            };
                                                            crate::docs::link_preview::LinkPreviewSource::for_agent(repo.clone(), ws.clone()).snippet_tooltip(
                                                                path_label.into(),
                                                                Path::new(&path),
                                                                &text,
                                                                start_line as usize,
                                                                Some(start_line as usize),
                                                                None,
                                                                window,
                                                                cx,
                                                            )
                                                        })
                                                        .clone()
                                                    })
                                                    .with_placement(Placement::Top),
                                                )
                                            },
                                        )
                                    }
                                    ContextAttachment::LeanGoal {
                                        path,
                                        line,
                                        state_text,
                                    } => {
                                        let path = path.clone();
                                        let line = *line;
                                        let state_text = state_text.clone();
                                        jump_trigger.managed_interactive_tooltip(
                                            move |bounds, _, _| {
                                                let path = path.clone();
                                                let state_text = state_text.clone();
                                                let repo = jump_repo.clone();
                                                let ws = jump_ws.clone();
                                                let view = OnceCell::new();
                                                Some(
                                                    TooltipRequest::new(bounds, move |window, cx| {
                                                        view.get_or_init(|| {
                                                            crate::docs::link_preview::LinkPreviewSource::for_agent(repo.clone(), ws.clone()).snippet_tooltip(
                                                                format!("{path}:{line}").into(),
                                                                Path::new(&path),
                                                                &state_text,
                                                                1,
                                                                None,
                                                                Some("lean4"),
                                                                window,
                                                                cx,
                                                            )
                                                        })
                                                        .clone()
                                                    })
                                                    .with_placement(Placement::Top),
                                                )
                                            },
                                        )
                                    }
                                };
                                h_flex()
                                    .id(SharedString::from(format!("agent-att-chip:{idx}")))
                                    .debug_selector(move || format!("agent-att-chip:{idx}"))
                                    .h(px(22.))
                                    .pl_1p5()
                                    .pr_1()
                                    .gap_1()
                                    .items_center()
                                    .rounded(px(6.))
                                    .bg(colors.soft)
                                    .child(jump_trigger)
                                    .child(
                                        compact_icon_button(
                                            SharedString::from(format!("agent-att-remove:{idx}")),
                                            IconName::X,
                                            t!("common.close"),
                                        )
                                        .size(px(16.))
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                if idx < this.agent_panel.attachments.len() {
                                                    this.agent_panel.attachments.remove(idx);
                                                    cx.notify();
                                                }
                                            }),
                                        ),
                                    )
                            },
                        )),
                )
            })
            .child(
                div()
                    .debug_selector(|| "agent-composer-input".into())
                    .w_full()
                    .min_w_0()
                    .pt(px(5.))
                    .px(px(2.))
                    .child(
                        div()
                            .debug_selector(|| "agent-composer-textarea".into())
                            .w_full()
                            .min_w_0()
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    if this.agent_panel.completion.is_some() {
                                        let ws = cx.weak_entity();
                                        window.defer(cx, move |window, cx| {
                                            _ = ws.update(cx, |this, cx| {
                                                this.update_composer_completion(window, cx);
                                                cx.notify();
                                            });
                                        });
                                    }
                                }),
                            )
                            .child(
                                Textarea::new(&self.agent_panel.composer_input)
                                    .appearance(false)
                                    .bordered(false)
                                    .xsmall()
                                    .disabled(is_read_only)
                                    .text_size(px(self.config.current().agent.font_size as f32))
                                    .line_height(relative(1.25))
                                    .aria_label(t!("agent.title")),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .when(has_acp_pickers, |row| row.flex_wrap())
                            .gap(px(2.))
                            .items_center()
                            .child({
                                let picker_ws = workspace.clone();
                                let trigger = compact_icon_button(
                                    "agent-attach-file",
                                    IconName::Plus,
                                    t!("agent.attach_file"),
                                )
                                .debug_selector(|| "agent-attach-file".into())
                                .size(px(22.))
                                .flex_shrink_0()
                                .toggled(self.agent_panel.file_picker_open)
                                .disabled(is_read_only);
                                Popover::new("agent-file-picker-popover")
                                    .dropdown_motion()
                                    .scrollable(false)
                                    .anchor(Anchor::BottomLeft)
                                    .offset(px(6.))
                                    .p_0()
                                    .open(self.agent_panel.file_picker_open && !is_read_only)
                                    .track_focus(
                                        &self
                                            .agent_panel
                                            .file_picker_filter
                                            .read(cx)
                                            .focus_handle(cx),
                                    )
                                    .on_open_change(cx.listener(|this, &open, window, cx| {
                                        if open && this.agent_panel.is_composer_read_only() {
                                            return;
                                        }
                                        this.set_agent_file_picker_open(open, window, cx);
                                    }))
                                    .trigger(trigger)
                                    .content(move |_: &mut PopoverState, window, cx| {
                                        let popup = cx.weak_entity();
                                        let picker_ws = picker_ws.clone();
                                        picker_ws
                                            .read_with(cx, |this, cx| {
                                                this.render_agent_file_picker(
                                                    picker_ws.clone(),
                                                    popup,
                                                    window,
                                                    cx,
                                                    colors,
                                                )
                                            })
                                            .unwrap_or_else(|_| div().into_any_element())
                                    })
                            })
                            .when(has_selection, |row| {
                                row.child(
                                    compact_icon_button(
                                        "agent-attach-selection",
                                        IconName::Code,
                                        t!("agent.attach_selection"),
                                    )
                                    .debug_selector(|| "agent-attach-selection".into())
                                    .size(px(22.))
                                    .flex_shrink_0()
                                    .disabled(is_read_only)
                                    .on_click(cx.listener(
                                        |this, _, window, cx| {
                                            this.attach_active_selection_to_agent(
                                                false, window, cx,
                                            );
                                        },
                                    )),
                                )
                            })
                            .when(can_select_mode, |row| {
                                let workspace = workspace.clone();
                                row.child(
                                    quiet_button("agent-mode-picker")
                                        .debug_selector(|| "agent-mode-picker".into())
                                        .h(px(22.))
                                        .px_1p5()
                                        .flex_shrink_0()
                                        .min_w_0()
                                        .max_w(px(110.))
                                        .label_size(meta_size)
                                        .label_tooltip_on_overflow()
                                        .disabled(is_read_only)
                                        .label(current_mode_label)
                                        .dropdown_menu_with_anchor(
                                            Anchor::BottomLeft,
                                            move |mut menu, _, cx| {
                                                menu = menu
                                                    .max_h(px(220.))
                                                    .max_w(px(300.))
                                                    .label_tooltips_on_overflow();
                                                let Some((modes, current_id)) = workspace
                                                    .read_with(cx, |this, _| {
                                                        (
                                                            this.agent_panel.modes.clone(),
                                                            this.agent_panel
                                                                .current_mode_id
                                                                .clone(),
                                                        )
                                                    })
                                                    .ok()
                                                else {
                                                    return menu;
                                                };
                                                for mode in &modes {
                                                    let ws = workspace.clone();
                                                    let mode_id = mode.id.clone();
                                                    let checked = current_id.as_deref()
                                                        == Some(mode.id.as_str());
                                                    let item_label = match mode
                                                        .description
                                                        .as_deref()
                                                        .map(str::trim)
                                                        .filter(|s| !s.is_empty())
                                                    {
                                                        Some(desc) => {
                                                            format!("{} — {desc}", mode.name)
                                                        }
                                                        None => mode.name.clone(),
                                                    };
                                                    menu = menu.item(
                                                        PopupMenuItem::new(item_label)
                                                            .checked(checked)
                                                            .on_click(move |_, window, cx| {
                                                                _ = ws.update(cx, |this, cx| {
                                                                    this.set_agent_mode(
                                                                        mode_id.clone(),
                                                                        window,
                                                                        cx,
                                                                    );
                                                                });
                                                            }),
                                                    );
                                                }
                                                menu
                                            },
                                        ),
                                )
                            })
                            .when(can_select_model, |row| {
                                let workspace = workspace.clone();
                                row.child(
                                    div().min_w_0().flex_shrink(1.).overflow_hidden().child(
                                        quiet_button("agent-model-picker")
                                            .debug_selector(|| "agent-model-picker".into())
                                            .h(px(22.))
                                            .px_1p5()
                                            .min_w_0()
                                            .max_w(px(130.))
                                            .label_size(meta_size)
                                            .label_tooltip_on_overflow()
                                            .disabled(is_read_only)
                                            .label(current_model_label)
                                            .dropdown_menu_with_anchor(
                                                Anchor::BottomLeft,
                                                move |mut menu, _, cx| {
                                                    menu = menu
                                                        .max_h(px(220.))
                                                        .max_w(px(300.))
                                                        .label_tooltips_on_overflow();
                                                    let Some((models, current_model)) = workspace
                                                        .read_with(cx, |this, _| {
                                                            (
                                                                this.agent_panel.models.clone(),
                                                                this.agent_panel
                                                                    .snapshot
                                                                    .model
                                                                    .as_ref()
                                                                    .map(|m| {
                                                                        (
                                                                            m.provider.clone(),
                                                                            m.id.clone(),
                                                                        )
                                                                    }),
                                                            )
                                                        })
                                                        .ok()
                                                    else {
                                                        return menu;
                                                    };
                                                    let providers: BTreeSet<&str> = models
                                                        .iter()
                                                        .filter(|m| !m.provider.is_empty())
                                                        .map(|m| m.provider.as_str())
                                                        .collect();
                                                    let show_provider = providers.len() > 1;
                                                    for model in &models {
                                                        let ws = workspace.clone();
                                                        let provider = model.provider.clone();
                                                        let model_id = model.id.clone();
                                                        let title = model
                                                            .name
                                                            .clone()
                                                            .unwrap_or_else(|| model.id.clone());
                                                        let label = if show_provider
                                                            && !model.provider.is_empty()
                                                        {
                                                            format!("{title} · {}", model.provider)
                                                        } else {
                                                            title
                                                        };
                                                        let checked =
                                                            current_model.as_ref().is_some_and(
                                                                |(cur_provider, cur_id)| {
                                                                    if !cur_provider.is_empty() {
                                                                        model.provider
                                                                            == *cur_provider
                                                                            && model.id == *cur_id
                                                                    } else {
                                                                        model.id == *cur_id
                                                                    }
                                                                },
                                                            );
                                                        menu = menu.item(
                                                            PopupMenuItem::new(label)
                                                                .checked(checked)
                                                                .on_click(move |_, window, cx| {
                                                                    _ = ws.update(
                                                                        cx,
                                                                        |this, cx| {
                                                                            this.set_agent_model(
                                                                                provider.clone(),
                                                                                model_id.clone(),
                                                                                window,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    );
                                                                }),
                                                        );
                                                    }
                                                    menu
                                                },
                                            ),
                                    ),
                                )
                            })
                            .when(can_select_thinking, |row| {
                                let workspace = workspace.clone();
                                row.child(
                                    quiet_button("agent-thinking-picker")
                                        .debug_selector(|| "agent-thinking-picker".into())
                                        .h(px(22.))
                                        .px_1p5()
                                        .flex_shrink_0()
                                        .min_w_0()
                                        .max_w(px(96.))
                                        .label_size(meta_size)
                                        .label_tooltip_on_overflow()
                                        .disabled(is_read_only)
                                        .label(current_thinking)
                                        .dropdown_menu_with_anchor(
                                            Anchor::BottomLeft,
                                            move |mut menu, _, cx| {
                                                menu = menu
                                                    .max_h(px(220.))
                                                    .max_w(px(300.))
                                                    .label_tooltips_on_overflow();
                                                let Some((levels, choices, current_level)) =
                                                    workspace
                                                        .read_with(cx, |this, _| {
                                                            (
                                                                this.agent_panel
                                                                    .thinking_levels
                                                                    .clone(),
                                                                this.agent_panel
                                                                    .thinking_level_choices
                                                                    .clone(),
                                                                this.agent_panel
                                                                    .snapshot
                                                                    .thinking_level
                                                                    .clone(),
                                                            )
                                                        })
                                                        .ok()
                                                else {
                                                    return menu;
                                                };
                                                let items: Vec<(String, String, Option<String>)> =
                                                    if !levels.is_empty() {
                                                        levels
                                                            .iter()
                                                            .map(|level| {
                                                                let choice = choices
                                                                    .iter()
                                                                    .find(|c| c.value == *level);
                                                                let name = choice
                                                                    .map(|c| c.name.as_str())
                                                                    .filter(|s| {
                                                                        !s.trim().is_empty()
                                                                    })
                                                                    .unwrap_or(level.as_str())
                                                                    .to_owned();
                                                                let desc = choice.and_then(|c| {
                                                                    c.description.clone()
                                                                });
                                                                (level.clone(), name, desc)
                                                            })
                                                            .collect()
                                                    } else {
                                                        choices
                                                            .iter()
                                                            .map(|c| {
                                                                let name =
                                                                    if c.name.trim().is_empty() {
                                                                        c.value.clone()
                                                                    } else {
                                                                        c.name.clone()
                                                                    };
                                                                (
                                                                    c.value.clone(),
                                                                    name,
                                                                    c.description.clone(),
                                                                )
                                                            })
                                                            .collect()
                                                    };
                                                for (lvl, name, desc) in items {
                                                    let ws = workspace.clone();
                                                    let checked = current_level.as_deref()
                                                        == Some(lvl.as_str());
                                                    let item_label = match desc
                                                        .as_deref()
                                                        .map(str::trim)
                                                        .filter(|s| !s.is_empty())
                                                    {
                                                        Some(d) => format!("{name} — {d}"),
                                                        None => name,
                                                    };
                                                    menu = menu.item(
                                                        PopupMenuItem::new(item_label)
                                                            .checked(checked)
                                                            .on_click(move |_, window, cx| {
                                                                _ = ws.update(cx, |this, cx| {
                                                                    this.set_agent_thinking_level(
                                                                        lvl.clone(),
                                                                        window,
                                                                        cx,
                                                                    );
                                                                });
                                                            }),
                                                    );
                                                }
                                                menu
                                            },
                                        ),
                                )
                            })
                            .children(visible_config_options.into_iter().map(|opt| {
                                let workspace = workspace.clone();
                                let opt_id = opt.id.clone();
                                let debug_id = opt.id.clone();
                                let current_label = opt
                                    .options
                                    .iter()
                                    .find(|c| c.value == opt.current_value)
                                    .map(|c| c.name.clone())
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or_else(|| {
                                        if opt.current_value.trim().is_empty() {
                                            opt.name.clone()
                                        } else {
                                            opt.current_value.clone()
                                        }
                                    });
                                quiet_button(SharedString::from(format!(
                                    "agent-config-opt:{}",
                                    opt.id
                                )))
                                .debug_selector(move || format!("agent-config-opt:{debug_id}"))
                                .h(px(22.))
                                .px_1p5()
                                .flex_shrink_0()
                                .min_w_0()
                                .max_w(px(120.))
                                .label_size(meta_size)
                                .label_tooltip_on_overflow()
                                .disabled(is_read_only)
                                .tooltip(opt.name.clone())
                                .label(current_label)
                                .dropdown_menu_with_anchor(
                                    Anchor::BottomLeft,
                                    move |mut menu, _, cx| {
                                        menu = menu
                                            .max_h(px(220.))
                                            .max_w(px(300.))
                                            .label_tooltips_on_overflow();
                                        let Some((choices, current_val)) = workspace
                                            .read_with(cx, |this, _| {
                                                let current = this
                                                    .agent_panel
                                                    .config_options
                                                    .iter()
                                                    .find(|o| o.id == opt_id);
                                                (
                                                    current
                                                        .map(|o| o.options.clone())
                                                        .unwrap_or_default(),
                                                    current
                                                        .map(|o| o.current_value.clone())
                                                        .unwrap_or_default(),
                                                )
                                            })
                                            .ok()
                                        else {
                                            return menu;
                                        };
                                        for choice in choices {
                                            let ws = workspace.clone();
                                            let config_id = opt_id.clone();
                                            let value = choice.value.clone();
                                            let checked = current_val == choice.value;
                                            let base_name = if choice.name.trim().is_empty() {
                                                choice.value
                                            } else {
                                                choice.name
                                            };
                                            let item_label = match choice
                                                .description
                                                .as_deref()
                                                .map(str::trim)
                                                .filter(|s| !s.is_empty())
                                            {
                                                Some(desc) => format!("{base_name} — {desc}"),
                                                None => base_name,
                                            };
                                            menu = menu.item(
                                                PopupMenuItem::new(item_label)
                                                    .checked(checked)
                                                    .on_click(move |_, window, cx| {
                                                        _ = ws.update(cx, |this, cx| {
                                                            this.set_agent_config_option(
                                                                config_id.clone(),
                                                                value.clone(),
                                                                window,
                                                                cx,
                                                            );
                                                        });
                                                    }),
                                            );
                                        }
                                        menu
                                    },
                                )
                            })),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap_1()
                            .items_center()
                            .when_some(usage_info, |r, info| {
                                r.child(render_context_usage_ring(info, colors))
                            })
                            .when(streaming, |row| {
                                let supports_steering =
                                    !in_subagent && self.agent_panel.capabilities.supports_steering;
                                row.when(
                                    !in_subagent
                                        && can_send
                                        && supports_steering
                                        && self.agent_panel.capabilities.supports_follow_up,
                                    |r| {
                                        r.child(
                                            action_button("agent-followup-button")
                                                .debug_selector(|| "agent-followup-button".into())
                                                .secondary()
                                                .xsmall()
                                                .h(px(22.))
                                                .label(t!("agent.follow_up"))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.send_agent_prompt(
                                                        DeliveryMode::FollowUp,
                                                        window,
                                                        cx,
                                                    );
                                                })),
                                        )
                                    },
                                )
                                .when(!in_subagent && can_send && supports_steering, |r| {
                                    r.child(
                                        action_button("agent-steer-button")
                                            .debug_selector(|| "agent-steer-button".into())
                                            .primary()
                                            .xsmall()
                                            .h(px(22.))
                                            .label(t!("agent.steer"))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.send_agent_prompt(
                                                    DeliveryMode::Steer,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                })
                                .when(!in_subagent && can_send && !supports_steering, |r| {
                                    r.child(
                                        action_button("agent-queue-button")
                                            .debug_selector(|| "agent-queue-button".into())
                                            .secondary()
                                            .xsmall()
                                            .h(px(22.))
                                            .label(t!("agent.queue"))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.send_agent_prompt(
                                                    DeliveryMode::FollowUp,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                })
                                .when(can_abort, |row| {
                                    row.child(
                                        action_button("agent-stop-button")
                                            .debug_selector(|| "agent-stop-button".into())
                                            .danger()
                                            .xsmall()
                                            .size(px(22.))
                                            .rounded(px(6.))
                                            .disabled(abort_in_flight)
                                            .when(abort_in_flight, |btn| {
                                                btn.icon(
                                                    Spinner::new()
                                                        .with_size(gpui_component::Size::XSmall),
                                                )
                                                .tooltip(t!("agent.stopping"))
                                            })
                                            .when(!abort_in_flight, |btn| {
                                                btn.icon(Icon::new(IconName::Square).size(px(10.)))
                                                    .tooltip(t!("agent.abort"))
                                            })
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.abort_agent_run(window, cx);
                                            })),
                                    )
                                })
                            })
                            .when(!streaming, |row| {
                                row.child(
                                    action_button("agent-send-button")
                                        .debug_selector(|| "agent-send-button".into())
                                        .primary()
                                        .xsmall()
                                        .size(px(22.))
                                        .rounded(px(6.))
                                        .disabled(
                                            !can_send
                                                || applying_edit
                                                || is_read_only
                                                || is_session_unavailable,
                                        )
                                        .icon(Icon::new(IconName::Send).size(px(12.)))
                                        .tooltip(t!("agent.send"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.send_agent_prompt(
                                                DeliveryMode::Normal,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }
}

#[derive(Clone)]
struct ContextUsageInfo {
    used_tokens: u64,
    window_tokens: Option<u64>,
    percent: Option<f64>,
    ratio: Option<f32>,
    input: u64,
    output: u64,
    thought_tokens: u64,
    cache_read: u64,
    cache_write: u64,
    cost_total: f64,
    can_compact: bool,
    usage_popover_open: bool,
    workspace: WeakEntity<Workspace>,
}

#[derive(IntoElement)]
struct UsagePillTrigger {
    inner: Stateful<Div>,
    open: bool,
}

impl Selectable for UsagePillTrigger {
    fn selected(self, _selected: bool) -> Self {
        self
    }

    fn is_selected(&self) -> bool {
        false
    }

    fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    fn is_open(&self) -> bool {
        self.open
    }
}

impl RenderOnce for UsagePillTrigger {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.inner
    }
}

fn usage_ring_color(ratio: Option<f32>, colors: Palette) -> Hsla {
    match ratio {
        Some(r) if r >= 0.90 => colors.danger,
        Some(r) if r >= 0.70 => colors.warning,
        _ => colors.accent,
    }
}

fn render_context_usage_ring(info: ContextUsageInfo, colors: Palette) -> AnyElement {
    let ratio = info.ratio;
    let ring_color = usage_ring_color(ratio, colors);
    let track_color = colors.border.opacity(0.75);
    let usage_popover_open = info.usage_popover_open;
    let workspace = info.workspace.clone();
    let hover_info = info.clone();
    let popover_info = info;

    let trigger = div()
        .id("agent-usage-pill")
        .debug_selector(|| "agent-usage-pill".into())
        .size(px(22.))
        .rounded(px(6.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .when(usage_popover_open, |s| s.bg(colors.hover))
        .hover(|s| s.bg(colors.hover))
        .on_mouse_down(MouseButton::Left, |_, window, _| {
            // Prevent default focus/text-selection without stopping propagation so Popover handles toggle.
            window.prevent_default();
        })
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, (), window, _| {
                    let center = bounds.center();
                    let radius = 6.0_f32;
                    let stroke_style = || {
                        PathStyle::Stroke(
                            StrokeOptions::default()
                                .with_line_width(2.0)
                                .with_line_cap(LineCap::Round)
                                .with_line_join(LineJoin::Round),
                        )
                    };

                    // Background track ring.
                    let track_segments = 32usize;
                    let mut track = PathBuilder::stroke(px(2.0)).with_style(stroke_style());
                    for i in 0..track_segments {
                        let angle = (i as f32 / track_segments as f32) * TAU - FRAC_PI_2;
                        let pt = point(
                            center.x + px(angle.cos() * radius),
                            center.y + px(angle.sin() * radius),
                        );
                        if i == 0 {
                            track.move_to(pt);
                        } else {
                            track.line_to(pt);
                        }
                    }
                    track.close();
                    if let Ok(path) = track.build() {
                        window.paint_path(path, track_color);
                    }

                    // Active sweep arc.
                    let sweep = ratio.unwrap_or(0.25).clamp(0.0, 1.0);
                    if sweep > 0.005 {
                        let arc_segments = ((sweep * 32.0).ceil() as usize).max(2);
                        let mut arc = PathBuilder::stroke(px(2.0)).with_style(stroke_style());
                        for i in 0..=arc_segments {
                            let angle = (i as f32 / arc_segments as f32) * sweep * TAU - FRAC_PI_2;
                            let pt = point(
                                center.x + px(angle.cos() * radius),
                                center.y + px(angle.sin() * radius),
                            );
                            if i == 0 {
                                arc.move_to(pt);
                            } else {
                                arc.line_to(pt);
                            }
                        }
                        if sweep >= 0.999 {
                            arc.close();
                        }
                        if let Ok(path) = arc.build() {
                            window.paint_path(path, ring_color);
                        }
                    }
                },
            )
            .size(px(16.)),
        )
        .managed_interactive_tooltip(move |bounds, window, _| {
            if hover_info.usage_popover_open {
                return None;
            }
            let arrow = ArrowHover::new(bounds, Placement::Top, window);
            let info = hover_info.clone();
            let view = OnceCell::new();
            Some(
                TooltipRequest::new(bounds, move |_, cx| {
                    view.get_or_init(|| {
                        cx.new(|_| ContextUsagePopoverCard {
                            info: info.clone(),
                            arrow: Some(arrow),
                        })
                    })
                    .clone()
                    .into()
                })
                .with_positioner(move || arrow.positioner()),
            )
        });

    Popover::new("agent-usage-popover")
        .dropdown_motion()
        .anchor(Anchor::BottomRight)
        .offset(px(6.))
        .p_0()
        .scrollable(false)
        .open(usage_popover_open)
        .on_open_change(move |&open, _, cx| {
            _ = workspace.update(cx, |this, cx| {
                this.agent_panel.usage_popover_open = open;
                cx.notify();
            });
        })
        .trigger(UsagePillTrigger {
            inner: trigger,
            open: usage_popover_open,
        })
        .content(move |_: &mut PopoverState, window, cx| {
            let popup = cx.weak_entity();
            render_context_usage_card(&popover_info, Some(popup), None, window, cx)
        })
        .into_any_element()
}

struct ContextUsagePopoverCard {
    info: ContextUsageInfo,
    arrow: Option<ArrowHover>,
}

impl Render for ContextUsagePopoverCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        render_context_usage_card(&self.info, None, self.arrow, window, cx)
    }
}

fn render_context_usage_card(
    info: &ContextUsageInfo,
    popup: Option<WeakEntity<PopoverState>>,
    arrow: Option<ArrowHover>,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let colors = Palette::for_mode(cx.theme().mode);
    let body_size = cx.theme().font_size;
    let meta_size = (body_size - px(1.)).max(px(11.));
    let ring_color = usage_ring_color(info.ratio, colors);
    let header_badge = match info.percent {
        Some(pct) => format!("{pct:.0}%"),
        None => format_token_count(info.used_tokens),
    };
    let cache_total = info.cache_read + info.cache_write;
    let has_token_breakdown = info.input > 0
        || info.output > 0
        || info.thought_tokens > 0
        || info.cache_read > 0
        || info.cache_write > 0;

    let mut rows: Vec<(SharedString, SharedString)> = Vec::new();
    if has_token_breakdown {
        rows.push((
            t!("agent.usage_input").into(),
            format_token_count(info.input).into(),
        ));
        rows.push((
            t!("agent.usage_output").into(),
            format_token_count(info.output).into(),
        ));
        if info.thought_tokens > 0 {
            rows.push((
                t!("agent.usage_thinking").into(),
                format_token_count(info.thought_tokens).into(),
            ));
        }
        rows.push((
            t!("agent.usage_cache").into(),
            format_token_count(cache_total).into(),
        ));
    }
    if info.cost_total > 0.0 {
        rows.push((
            t!("agent.usage_cost").into(),
            format!("${:.4}", info.cost_total).into(),
        ));
    }

    let workspace = info.workspace.clone();
    let surface = match arrow {
        Some(arrow) => arrow.surface(window, cx),
        None => v_flex(),
    };
    surface
        .id("agent-usage-popover")
        .debug_selector(|| "agent-usage-popover".into())
        .w(px(236.))
        .p_3()
        .gap(px(8.))
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(meta_size)
                        .font_semibold()
                        .text_color(colors.ink)
                        .child(t!("agent.context_usage")),
                )
                .child(
                    div()
                        .text_size(meta_size)
                        .font_semibold()
                        .text_color(ring_color)
                        .child(header_badge),
                ),
        )
        .when_some(info.window_tokens, |card, win_tokens| {
            let fill_ratio = info.ratio.unwrap_or(0.0);
            card.child(
                v_flex()
                    .w_full()
                    .gap(px(4.))
                    .child(
                        div()
                            .h(px(4.))
                            .w_full()
                            .rounded_full()
                            .bg(colors.soft)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .rounded_full()
                                    .bg(ring_color)
                                    .w(relative(fill_ratio)),
                            ),
                    )
                    .child(
                        div()
                            .text_size(meta_size)
                            .text_color(colors.muted)
                            .child(format!(
                                "{} / {} tokens",
                                format_token_count(info.used_tokens),
                                format_token_count(win_tokens)
                            )),
                    ),
            )
        })
        .when(!rows.is_empty(), |card| {
            card.child(
                v_flex()
                    .debug_selector(|| "agent-usage-breakdown-rows".into())
                    .w_full()
                    .gap(px(3.))
                    .children(rows.into_iter().map(|(label, value)| {
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .text_size(meta_size)
                            .child(div().text_color(colors.muted).child(label))
                            .child(div().text_color(colors.ink).child(value))
                    })),
            )
        })
        .when(info.can_compact, |card| {
            card.child(
                action_button("agent-compact-button")
                    .debug_selector(|| "agent-compact-button".into())
                    .secondary()
                    .xsmall()
                    .w_full()
                    .icon(Icon::new(IconName::Minimize2).size(px(12.)))
                    .label(t!("agent.compact_context"))
                    .on_click(move |_, window, cx| {
                        _ = workspace.update(cx, |this, cx| {
                            this.compact_agent_context(window, cx);
                            this.agent_panel.usage_popover_open = false;
                            cx.notify();
                        });
                        if let Some(popup) = &popup {
                            _ = popup.update(cx, |state, cx| {
                                state.dismiss(window, cx);
                            });
                        }
                    }),
            )
        })
}

fn format_token_count(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

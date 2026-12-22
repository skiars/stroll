use gpui_component::{
    Icon, InteractiveElementExt as _, ThemeMode, WindowExt as _,
    menu::{DropdownMenu as _, PopupMenu},
    radio::{Radio, RadioGroup},
};

use super::*;
use crate::{
    git::{
        CommitRange, HistoryAction, HistoryEdit, HistoryPlan, HistoryProgress, HistoryResolution,
        HistoryTip, Integration, PublishedHistory, PullDiverged, ResetMode, ResetPlan, RewriteKind,
        RewriteRecord, SavedChanges,
    },
    repository::Store,
};

#[derive(Default)]
pub(super) struct HistoryPick {
    pub rows: Option<Rc<BTreeSet<SharedString>>>,
    anchor: Option<SharedString>,
    cursor: Option<SharedString>,
    search_picks: Vec<SharedString>,
}

impl HistoryPick {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn record_search_pick(&mut self, oid: SharedString) {
        self.search_picks.retain(|picked| picked != &oid);
        self.search_picks.push(oid);
    }

    pub(super) fn finish_search(&mut self) -> Option<SharedString> {
        let target = self.search_picks.pop();
        self.search_picks.clear();
        if let Some(oid) = &target {
            self.cursor = Some(oid.clone());
            if self.anchor.as_ref().is_some_and(|anchor| {
                self.rows
                    .as_ref()
                    .is_some_and(|rows| !rows.contains(anchor))
            }) {
                self.anchor = Some(oid.clone());
            }
        }
        target
    }
}

#[derive(Clone, Copy)]
pub(super) enum HistoryCommand {
    Reword,
    Squash,
    Rebase,
    Fixup,
    Drop,
    Undo,
    Revert,
    Reset,
}

impl HistoryCommand {
    fn label(self) -> Cow<'static, str> {
        match self {
            Self::Reword => t!("git.history_edit_reword"),
            Self::Squash => t!("git.history_edit_squash"),
            Self::Rebase => t!("git.history_edit_from_here"),
            Self::Fixup => t!("git.history_edit_fixup"),
            Self::Drop => t!("git.history_edit_drop"),
            Self::Undo => t!("git.history_edit_undo"),
            Self::Revert => t!("git.history_edit_revert"),
            Self::Reset => t!("git.reset_to_here"),
        }
    }

    fn icon(self, mode: ThemeMode, enabled: bool) -> Icon {
        let colors = Palette::for_mode(mode);
        let (name, color) = match self {
            Self::Reword => (IconName::Pencil, None),
            Self::Squash => (IconName::ListChevronsDownUp, None),
            Self::Rebase => (
                IconName::ListOrdered,
                Some(rgb(if mode.is_dark() { 0xceb5ff } else { 0x5829b6 }).into()),
            ),
            Self::Fixup => (IconName::Layers, Some(colors.accent)),
            Self::Drop => (IconName::Trash, Some(colors.danger)),
            Self::Undo => (IconName::Undo2, None),
            Self::Revert => (IconName::RotateCcw, None),
            Self::Reset => (IconName::ListRestart, Some(colors.warning)),
        };
        Icon::new(name).when_some(color.filter(|_| enabled), |icon, color| {
            icon.text_color(color)
        })
    }
}

impl GitPanel {
    pub(super) fn mark_commits_item(&self, oid: &SharedString) -> PopupMenuItem {
        let rows = self
            .history_pick
            .rows
            .as_deref()
            .filter(|rows| rows.contains(oid));
        let count = rows.map_or(1, BTreeSet::len);
        let Some(range) = self.commit_marker_range(oid, rows) else {
            return PopupMenuItem::new(t!("git.editor_mark_consecutive_commits"))
                .icon(IconName::GitCommitHorizontal)
                .disabled(true);
        };
        let label = if count == 1 {
            t!("git.editor_mark_commit")
        } else {
            t!("git.editor_mark_commits", count = count)
        };
        let workspace = self.workspace.clone();
        let subrepo = self.active_subrepo.clone();
        PopupMenuItem::new(label)
            .icon(IconName::GitCommitHorizontal)
            .on_click(move |_, window, cx| {
                _ = workspace.update(cx, |workspace, cx| {
                    workspace.mark_editor_commits(subrepo.clone(), range.clone(), window, cx);
                });
            })
    }

    fn commit_marker_range(
        &self,
        oid: &SharedString,
        rows: Option<&BTreeSet<SharedString>>,
    ) -> Option<CommitRange> {
        if let Some(rows) = rows.filter(|rows| rows.len() > 1) {
            return self.consecutive_commit_range(rows);
        }
        let row = self.commits.iter().find(|row| &row.oid == oid)?;
        let selected_parent = match &self.selection {
            Some(Selection::Commit(target, parent)) if target == oid.as_str() => parent.clone(),
            _ => None,
        };
        Some(CommitRange {
            target: oid.to_string(),
            oldest: oid.to_string(),
            base: selected_parent.or_else(|| row.first_parent.as_ref().map(ToString::to_string)),
        })
    }

    pub(super) fn consecutive_commit_range(
        &self,
        rows: &BTreeSet<SharedString>,
    ) -> Option<CommitRange> {
        let selected = self
            .commits
            .iter()
            .filter(|row| rows.contains(&row.oid))
            .map(|row| (&row.oid, row))
            .collect::<HashMap<_, _>>();
        let parents = selected
            .values()
            .filter_map(|row| row.first_parent.as_ref())
            .collect::<HashSet<_>>();
        let target = selected.values().find(|row| !parents.contains(&row.oid))?;
        let mut oldest = *target;
        for _ in 1..rows.len() {
            oldest = selected.get(oldest.first_parent.as_ref()?)?;
        }
        Some(CommitRange {
            target: target.oid.to_string(),
            oldest: oldest.oid.to_string(),
            base: oldest.first_parent.as_ref().map(ToString::to_string),
        })
    }

    pub(super) fn pick_commit(
        &mut self,
        oid: &SharedString,
        modifiers: Modifiers,
        mouse: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.source_history.is_some() {
            if let Some(index) = self.commits.iter().position(|row| &row.oid == oid) {
                self.history_scroll.scroll_to_reveal_item(index);
                self.select_history_target(Some(oid), window, cx);
            }
            return;
        }
        let additive = if cfg!(target_os = "macos") {
            modifiers.platform
        } else {
            modifiers.control
        };
        if mouse && !modifiers.shift && !additive {
            self.select_history_target(Some(oid), window, cx);
            return;
        }
        let previous = self
            .selection
            .as_ref()
            .and_then(Selection::focused_commit)
            .map(SharedString::from);
        let pick = &mut self.history_pick;
        let mut rows = pick
            .rows
            .as_deref()
            .cloned()
            .unwrap_or_else(|| previous.clone().into_iter().collect());
        let anchor = pick
            .anchor
            .clone()
            .or(previous)
            .unwrap_or_else(|| oid.clone());
        if modifiers.shift {
            let index = |oid: &SharedString| self.commits.iter().position(|row| &row.oid == oid);
            if !additive {
                rows.clear();
            }
            if let (Some(start), Some(end)) = (index(&anchor), index(oid)) {
                rows.extend(
                    self.commits[start.min(end)..=start.max(end)]
                        .iter()
                        .map(|row| row.oid.clone()),
                );
            } else {
                rows.insert(oid.clone());
            }
            pick.anchor = Some(anchor);
        } else {
            if additive && mouse {
                if !rows.remove(oid) {
                    rows.insert(oid.clone());
                }
            } else {
                rows = [oid.clone()].into();
            }
            pick.anchor = Some(oid.clone());
        }
        pick.cursor = Some(oid.clone());
        let clicked_selected = rows.contains(oid);
        let target = if clicked_selected {
            oid
        } else {
            pick.search_picks
                .iter()
                .rev()
                .find(|picked| rows.contains(*picked))
                .or_else(|| {
                    self.commits
                        .iter()
                        .find(|row| rows.contains(&row.oid))
                        .map(|row| &row.oid)
                })
                .unwrap_or(oid)
        };
        let target = target.clone();
        if !self.query.is_empty() {
            pick.search_picks.retain(|picked| rows.contains(picked));
            if !rows.is_empty() {
                pick.record_search_pick(target.clone());
            }
        }
        let target = target.to_string();
        let rows = Rc::new(rows);
        pick.rows = Some(rows.clone());
        if let Some(index) = self.commits.iter().position(|row| &row.oid == oid) {
            self.history_scroll
                .scroll_to_reveal_item(index + usize::from(self.history.is_some()));
        }
        let selection = if rows.len() > 1
            && let Some(range) = self.consecutive_commit_range(&rows)
        {
            Selection::CommitRange {
                base: range.base,
                newest: range.target,
                focused: target,
                count: rows.len(),
            }
        } else {
            self.selection
                .as_ref()
                .filter(|selection| {
                    let reusable = matches!(selection, Selection::Commit(..))
                        || rows.len() <= 1 && matches!(selection, Selection::Compare { .. });
                    reusable && selection.target_commit() == Some(&target)
                })
                .cloned()
                .unwrap_or(Selection::Commit(target, None))
        };
        self.load_review(selection, false, window, cx);
        cx.notify();
    }

    pub(super) fn history_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.history_focus.is_focused(window) {
            return;
        }
        let modifiers = event.keystroke.modifiers;
        match event.keystroke.key.as_str() {
            "up" | "down" if !modifiers.alt && !modifiers.control && !modifiers.platform => {
                let cursor = self
                    .history_pick
                    .cursor
                    .as_deref()
                    .or_else(|| self.selection.as_ref().and_then(Selection::focused_commit));
                let index = self
                    .commits
                    .iter()
                    .position(|row| Some(row.oid.as_str()) == cursor);
                let next = match (index, event.keystroke.key.as_str()) {
                    (Some(index), "up") => index.saturating_sub(1),
                    (Some(index), _) => index + 1,
                    (None, _) => 0,
                };
                if let Some(oid) = self.commits.get(next).map(|row| row.oid.clone()) {
                    self.pick_commit(&oid, modifiers, false, window, cx);
                }
                cx.stop_propagation();
            }
            _ if super::super::shortcuts::matches("git.reword", &event.keystroke, cx)
                && self.editable_tip().is_some() =>
            {
                let oid = match self.history_pick.rows.as_deref() {
                    Some(rows) if rows.len() == 1 => rows.first().map(SharedString::as_str),
                    Some(_) => None,
                    None => self.selection.as_ref().and_then(Selection::target_commit),
                };
                if let Some(row) = self
                    .commits
                    .iter()
                    .find(|row| oid == Some(row.oid.as_str()) && !row.merge)
                {
                    self.open_history_command(
                        HistoryCommand::Reword,
                        vec![row.oid.to_string()],
                        row.subject.clone(),
                        window,
                        cx,
                    );
                    cx.stop_propagation();
                }
            }
            _ => {}
        }
    }

    pub(super) fn editable_tip(&self) -> Option<HistoryTip> {
        let tip = self.checked_out_history_tip()?;
        (self.branch == tip.branch).then_some(tip)
    }

    pub(super) fn checked_out_history_tip(&self) -> Option<HistoryTip> {
        let history = self.history.as_ref()?;
        let branch = history.checkout.as_ref()?;
        if !self.backend.supports_history_edit()
            || self.history_progress.is_some()
            || !branch.starts_with("refs/heads/")
        {
            return None;
        }
        Some(HistoryTip {
            branch: branch.clone(),
            oid: history.head.clone()?,
        })
    }

    pub(super) fn cherry_pick_selection(
        &self,
        oid: &SharedString,
    ) -> Option<(HistoryTip, Vec<String>)> {
        if !self.foreign_branch() {
            return None;
        }
        let tip = self.checked_out_history_tip()?;
        let selected = self
            .history_pick
            .rows
            .as_ref()
            .filter(|rows| rows.contains(oid));
        let targets = self
            .commits
            .iter()
            .filter(|row| selected.map_or(&row.oid == oid, |rows| rows.contains(&row.oid)))
            .map(|row| (!row.merge && row.oid.as_str() != tip.oid).then(|| row.oid.to_string()))
            .collect::<Option<Vec<_>>>()?;
        (targets.len() == selected.map_or(1, |rows| rows.len())).then_some((tip, targets))
    }

    pub(super) fn cherry_pick_item(
        &self,
        oid: &SharedString,
        expected: &(HistoryTip, Vec<String>),
        owner: &WeakEntity<Self>,
        cx: &App,
    ) -> Option<PopupMenuItem> {
        let selection = self.cherry_pick_selection(oid)?;
        if &selection != expected {
            return None;
        }
        let oid = oid.clone();
        let owner = owner.clone();
        let label = if selection.1.len() == 1 {
            t!("git.history_edit_cherry_pick_commit")
        } else {
            t!("git.history_edit_cherry_pick_commits")
        };
        Some(
            PopupMenuItem::new(label)
                .icon(IconName::Cherry)
                .disabled(self.writes_busy(cx) || self.history_preparing)
                .on_click(move |_, window, cx| {
                    _ = owner.update(cx, |panel, cx| {
                        if !panel.history_preparing
                            && panel.cherry_pick_selection(&oid).as_ref() == Some(&selection)
                        {
                            panel.start_history_edit(
                                HistoryEdit::CherryPick(selection.0.clone(), selection.1.clone()),
                                window,
                                cx,
                            );
                        }
                    });
                }),
        )
    }

    pub(super) fn history_commands(
        &self,
        oid: &SharedString,
        subject: &SharedString,
        merge: bool,
        owner: &WeakEntity<GitPanel>,
        cx: &App,
    ) -> Vec<PopupMenuItem> {
        let Some(tip) = self.editable_tip() else {
            return Vec::new();
        };
        let picked = self
            .history_pick
            .rows
            .as_ref()
            .filter(|rows| rows.contains(oid));
        let multiple = picked.filter(|rows| rows.len() > 1);
        let is_tip = tip.oid == oid.as_str();
        let targets = multiple.map_or_else(
            || vec![oid.to_string()],
            |rows| rows.iter().map(ToString::to_string).collect(),
        );
        let busy = self.writes_busy(cx) || self.history_preparing;
        let mode = cx.theme().mode;
        let command_item = |action: HistoryCommand| {
            let owner = owner.clone();
            let targets = targets.clone();
            let subject = subject.clone();
            PopupMenuItem::new(format!("{}…", action.label().trim_end_matches('…')))
                .icon(action.icon(mode, !busy))
                .disabled(busy)
                .on_click(move |_, window, cx| {
                    _ = owner.update(cx, |panel, cx| {
                        panel.open_history_command(
                            action,
                            targets.clone(),
                            subject.clone(),
                            window,
                            cx,
                        )
                    });
                })
        };
        let mut items = Vec::new();
        if multiple.is_some() {
            items.push(command_item(HistoryCommand::Squash));
        } else if !merge {
            items.extend(
                [
                    HistoryCommand::Revert,
                    HistoryCommand::Reword,
                    HistoryCommand::Rebase,
                ]
                .map(command_item),
            );
            if is_tip {
                items.push(command_item(HistoryCommand::Undo));
            }
            if self.backend.supports_reflog_and_history_tools()
                && let Some(Ok(state)) = &self.commit.state
                && state.ready
                && !state.blocked
            {
                items.push(command_item(HistoryCommand::Fixup));
            }
        }
        if is_tip
            && multiple.is_none()
            && let Some(record) = &self.history_rewrite
            && record.kind != RewriteKind::CherryPick
        {
            let owner = owner.clone();
            let record = record.clone();
            items.push(
                PopupMenuItem::new(t!("git.history_rewrite_undo"))
                    .icon(IconName::Undo)
                    .disabled(busy)
                    .on_click(move |_, window, cx| {
                        _ = owner.update(cx, |panel, cx| {
                            panel.start_history_edit(
                                HistoryEdit::UndoRewrite(record.clone()),
                                window,
                                cx,
                            );
                        });
                    }),
            );
        }
        let show_drop = multiple.is_some() || !merge;
        let show_reset = multiple.is_none() && !is_tip;
        if !items.is_empty() && (show_drop || show_reset) {
            items.push(PopupMenuItem::separator());
        }
        if show_drop {
            items.push(command_item(HistoryCommand::Drop));
        }
        if show_reset {
            items.push(command_item(HistoryCommand::Reset));
        }
        items
    }

    fn open_history_command(
        &mut self,
        command: HistoryCommand,
        targets: Vec<String>,
        subject: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tip) = self.editable_tip() else {
            return;
        };
        if self.writes_busy(cx) || self.history_preparing {
            return;
        }
        self.history_focus.focus(window, cx);
        if matches!(command, HistoryCommand::Revert) {
            let oid = targets[0].clone();
            let detail = t!(
                "git.history_edit_revert_detail",
                oid = git::short(&oid),
                subject = subject
            );
            HistoryDialog::open(
                command.label(),
                DialogBody::Confirm(detail.into(), HistoryEdit::Revert(tip, oid)),
                self,
                window,
                cx,
            );
            return;
        }
        if matches!(command, HistoryCommand::Fixup) {
            let Some(Ok(expected)) = self.commit.state.clone() else {
                return;
            };
            if !expected.ready || expected.blocked {
                return;
            }
            let oid = targets[0].clone();
            let detail = t!(
                "git.history_edit_fixup_detail",
                oid = git::short(&oid),
                subject = subject
            );
            HistoryDialog::open(
                command.label(),
                DialogBody::Confirm(
                    detail.into(),
                    HistoryEdit::Fixup {
                        tip,
                        expected,
                        target: oid,
                    },
                ),
                self,
                window,
                cx,
            );
            return;
        }
        let backend = self.backend.clone();
        let expected = tip.clone();
        let selected = targets.iter().cloned().collect::<HashSet<_>>();
        self.history_preparing = true;
        let task = cx.background_spawn(async move {
            if matches!(command, HistoryCommand::Reset) {
                backend
                    .reset_plan(tip, &targets[0])
                    .map(|plan| DialogBody::Reset(plan, subject))
            } else {
                backend
                    .history_plan(tip, &targets)
                    .and_then(|plan| prepare_dialog(command, plan, &selected, subject))
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            _ = this.update_in(cx, |panel, window, cx| {
                panel.history_preparing = false;
                cx.notify();
                if panel.editable_tip().as_ref() != Some(&expected)
                    || panel.writes_busy(cx)
                    || !panel
                        .workspace
                        .read_with(cx, |workspace, _| {
                            workspace.view == super::super::WorkspaceView::Git
                        })
                        .unwrap_or(false)
                {
                    return;
                }
                let body = match result {
                    Ok(body) => body,
                    Err(error) => {
                        panel.report_operation_error(error, window, cx);
                        return;
                    }
                };
                HistoryDialog::open(command.label(), body, panel, window, cx);
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn open_reflog_reset(
        &mut self,
        target: String,
        subject: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tip) = self.checked_out_history_tip() else {
            return;
        };
        if self.writes_busy(cx)
            || self.history_preparing
            || !self.backend.supports_reflog_and_history_tools()
        {
            return;
        }
        let backend = self.backend.clone();
        let expected = tip.clone();
        self.history_preparing = true;
        let task = cx.background_spawn(async move { backend.reflog_reset_plan(tip, &target) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            _ = this.update_in(cx, |panel, window, cx| {
                panel.history_preparing = false;
                cx.notify();
                if panel.checked_out_history_tip().as_ref() != Some(&expected)
                    || panel.writes_busy(cx)
                    || !panel
                        .workspace
                        .read_with(cx, |workspace, _| {
                            workspace.view == super::super::WorkspaceView::Git
                        })
                        .unwrap_or(false)
                {
                    return;
                }
                match result {
                    Ok(plan) => HistoryDialog::open(
                        HistoryCommand::Reset.label(),
                        DialogBody::Reset(plan, subject),
                        panel,
                        window,
                        cx,
                    ),
                    Err(error) => panel.report_operation_error(error, window, cx),
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn rewrite_undo(
        record: RewriteRecord,
        cx: &Context<Self>,
    ) -> super::super::toast::MessageAction {
        use super::super::toast::{self, MessageAction};
        let owner = cx.weak_entity();
        MessageAction::new(
            "git-history-rewrite-undo",
            t!("git.history_rewrite_undo_action"),
            true,
            move |id, window, cx| {
                toast::remove(id, window, cx);
                _ = owner.update(cx, |panel, cx| {
                    panel.start_history_edit(HistoryEdit::UndoRewrite(record.clone()), window, cx);
                });
            },
        )
    }

    pub(super) fn start_history_edit(
        &mut self,
        edit: HistoryEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_history_edit(edit, false, window, cx);
    }

    pub(super) fn has_unsaved_worktree_changes(&self, cx: &App) -> bool {
        self.editor.has_pending_projection(self)
            || self
                .workspace
                .read_with(cx, |workspace, _| {
                    !workspace.saving.is_empty()
                        || workspace
                            .files
                            .values()
                            .any(|file| file.is_dirty() || file.unconfirmed_save.is_some())
                })
                .unwrap_or(true)
    }

    fn run_history_edit(
        &mut self,
        edit: HistoryEdit,
        confirmed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.writes_busy(cx) {
            self.report_operation_error(anyhow::anyhow!(t!("git.git_busy")), window, cx);
            return;
        }
        if matches!(&edit, HistoryEdit::Integrate(..)) && self.has_unsaved_worktree_changes(cx) {
            self.save_worktree_drafts(window, cx, move |panel, window, cx| {
                panel.run_history_edit(edit, confirmed, window, cx);
            });
            return;
        }
        let dirty = if matches!(&edit, HistoryEdit::Integrate(..)) {
            self.has_unsaved_worktree_changes(cx)
        } else {
            self.workspace
                .read_with(cx, |workspace, _| match &edit {
                    HistoryEdit::Undo(_)
                    | HistoryEdit::Amend(..)
                    | HistoryEdit::Reset(_, ResetMode::Soft | ResetMode::Mixed)
                    | HistoryEdit::Resume(_, HistoryResolution::KeepBackup) => false,
                    HistoryEdit::Resume(_, HistoryResolution::Stage(path)) => {
                        workspace.tab_is_dirty(std::path::Path::new(path))
                    }
                    _ => workspace
                        .files
                        .values()
                        .any(|file| file.is_dirty() || file.unconfirmed_save.is_some()),
                })
                .unwrap_or(true)
        };
        if dirty {
            self.report_operation_error(
                anyhow::anyhow!(t!("git.history_edit_save_first")),
                window,
                cx,
            );
            return;
        }
        let amend = matches!(edit, HistoryEdit::Amend(..));
        let review_worktree = match &edit {
            HistoryEdit::Undo(_) => Some(Mode::Staged),
            HistoryEdit::UndoRewrite(record)
                if matches!(record.kind, RewriteKind::Amend | RewriteKind::Fixup) =>
            {
                Some(Mode::Staged)
            }
            HistoryEdit::Reset(..) | HistoryEdit::UndoRewrite(_) | HistoryEdit::Amend(..) => {
                Some(Mode::All)
            }
            HistoryEdit::Integrate(..) => Some(Mode::All),
            HistoryEdit::Resume(progress, _) if progress.is_integration() => Some(Mode::All),
            _ => None,
        };
        let update_commit = review_worktree.is_none()
            && !matches!(
                edit,
                HistoryEdit::Resume(
                    _,
                    HistoryResolution::Stage(_)
                        | HistoryResolution::Abort
                        | HistoryResolution::RestoreSaved
                        | HistoryResolution::KeepBackup
                )
            );
        let backend = self.backend.clone();
        let previous_progress = self.history_progress.clone();
        self.cancel_ai_commit();
        self.staging = true;
        self.stage_error = None;
        self.commit.state_task = Task::ready(());
        let task = cx.background_spawn(async move {
            let result = if confirmed {
                backend.edit_history_with_confirmation(edit.clone(), true)
            } else {
                backend.edit_history(edit.clone())
            };
            let progress = backend.history_progress();
            let commit = if amend && let Ok((Some(oid), _)) = &result {
                backend.commit(oid).ok()
            } else {
                None
            };
            (result, progress, edit, commit)
        });
        self.stage_task = cx.spawn_in(window, async move |this, cx| {
            let (result, progress, edit, commit) = task.await;
            _ = this.update_in(cx, |panel, window, cx| {
                panel.staging = false;
                if result
                    .as_ref()
                    .is_err_and(|error| error.is::<PublishedHistory>())
                {
                    HistoryDialog::open(
                        t!("git.history_edit_published_title"),
                        DialogBody::ConfirmPublished(edit),
                        panel,
                        window,
                        cx,
                    );
                    panel.refresh_commit_state(window, cx);
                    cx.notify();
                    return;
                }
                let message = messages::history_message(
                    &edit,
                    &result,
                    progress.as_ref().ok().and_then(Option::as_ref),
                    previous_progress.as_ref(),
                    commit.as_ref(),
                );
                let posted = message.is_some();
                if let Some(mut message) = message {
                    if let Ok((_, Some(record))) = &result {
                        message = message.actions(vec![Self::rewrite_undo(record.clone(), cx)]);
                    }
                    super::super::toast::post(message, window, cx);
                }
                if result
                    .as_ref()
                    .is_err_and(|error| error.is::<PullDiverged>())
                    && let HistoryEdit::Integrate(
                        tip,
                        Integration::Pull {
                            remote, upstream, ..
                        },
                    ) = &edit
                {
                    HistoryDialog::open(
                        t!("git.pull_rebase").into(),
                        DialogBody::Confirm(
                            t!("git.pull_diverged").into(),
                            HistoryEdit::Integrate(
                                tip.clone(),
                                Integration::Pull {
                                    remote: remote.clone(),
                                    upstream: upstream.clone(),
                                    rebase: true,
                                },
                            ),
                        ),
                        panel,
                        window,
                        cx,
                    );
                    panel.refresh(window, cx);
                    return;
                }
                let completed = result.is_ok();
                if amend && completed {
                    panel.clear_commit_amend(window, cx);
                }
                if let Err(error) = &result
                    && !matches!(&progress, Ok(Some(progress)) if !progress.conflicts.is_empty())
                {
                    if posted {
                        panel.stage_error = Some(error.to_string());
                    } else {
                        panel.report_operation_error(
                            anyhow::anyhow!(error.to_string()),
                            window,
                            cx,
                        );
                    }
                }
                let entered = if let Ok(progress) = progress {
                    let entered = progress.as_ref().is_some_and(|next| {
                        panel
                            .history_progress
                            .as_ref()
                            .is_none_or(|old| old.saved != next.saved)
                    });
                    panel.history_progress = progress;
                    entered
                } else {
                    false
                };
                if let Some(mode) = if entered {
                    Some(Mode::All)
                } else if completed {
                    review_worktree
                } else {
                    None
                } {
                    panel.history_pick.clear();
                    if (matches!(&edit, HistoryEdit::Integrate(..))
                        || entered
                            && panel.history_progress.as_ref().is_some_and(|progress| {
                                progress.is_cherry_pick() || progress.is_integration()
                            }))
                        && panel.foreign_branch()
                        && let Some(branch) = panel
                            .history
                            .as_ref()
                            .and_then(|history| history.checkout.clone())
                    {
                        panel.selection = Some(Selection::Worktree(mode));
                        panel.select_branch(branch, window, cx);
                    } else {
                        panel.load_review(Selection::Worktree(mode), false, window, cx);
                    }
                } else if completed
                    && update_commit
                    && let Ok((Some(oid), _)) = result
                {
                    panel.history_pick.clear();
                    panel.load_review(Selection::Commit(oid, None), false, window, cx);
                    panel.history_scroll.scroll_to(ListOffset::default());
                }
                panel.refresh(window, cx);
                _ = panel.workspace.update(cx, |ws, cx| {
                    ws.refresh_conflict_session(window, cx);
                });
                cx.notify();
            });
        });
        cx.notify();
    }

    pub(super) fn operation_banner(
        &self,
        colors: Palette,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let progress = self.history_progress.as_ref();
        if let Some(progress) = progress
            && let Some(saved) = &progress.saved
        {
            return Some(
                self.saved_changes_banner(progress, saved, colors, cx)
                    .into_any_element(),
            );
        }
        let session = self
            .workspace
            .read_with(cx, |ws, _| ws.conflict_session.clone())
            .ok()
            .flatten();
        if progress.is_none() && session.is_none() {
            return None;
        }
        Some(self.unified_operation_banner(progress, session.as_ref(), colors, cx))
    }

    fn unified_operation_banner(
        &self,
        progress: Option<&HistoryProgress>,
        session: Option<&git::ConflictSession>,
        colors: Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let ws_busy = self
            .workspace
            .read_with(cx, |ws, _| ws.conflict_busy)
            .unwrap_or(false);
        let busy = self.writes_busy(cx) || ws_busy;
        let stopped_before_pick = progress.is_some_and(|p| p.stopped_before_pick);
        let unresolved_paths: Vec<String> = session
            .map(|s| s.unresolved.iter().map(|e| e.path.clone()).collect())
            .or_else(|| progress.map(|p| p.conflicts.clone()))
            .unwrap_or_default();
        let blocked = !unresolved_paths.is_empty();

        let format_commit = |commit: &git::ConflictCommitInfo| {
            if commit.subject.is_empty() {
                commit.short.clone()
            } else {
                format!("{} · {}", commit.short, commit.subject)
            }
        };

        let op = session.and_then(|s| s.operation.as_ref());
        let continue_icon = if matches!(op, Some(git::ConflictOperationKind::Merge { .. })) {
            IconName::GitMerge
        } else {
            IconName::Play
        };
        let (title, location, can_skip, has_op_actions, continue_label): (
            Cow<'static, str>,
            Option<String>,
            bool,
            bool,
            Cow<'static, str>,
        ) = match op {
            Some(git::ConflictOperationKind::Merge { incoming, .. }) => (
                incoming
                    .as_deref()
                    .map(|branch| t!("conflict.op_merge", branch = branch))
                    .unwrap_or_else(|| t!("conflict.op_merge_plain")),
                progress
                    .and_then(|p| p.commit.as_deref())
                    .map(|oid| git::short(oid).to_owned()),
                false,
                true,
                t!("conflict.complete_merge"),
            ),
            Some(git::ConflictOperationKind::Rebase {
                onto, step, commit, ..
            }) => (
                match step {
                    Some((cur, total)) => {
                        t!("conflict.op_rebase_step", current = cur, total = total)
                    }
                    None => t!("conflict.op_rebase"),
                },
                commit
                    .as_ref()
                    .map(format_commit)
                    .or_else(|| {
                        progress
                            .and_then(|p| p.commit.as_deref())
                            .map(|oid| git::short(oid).to_owned())
                    })
                    .or_else(|| onto.clone()),
                !stopped_before_pick,
                true,
                t!("git.history_edit_continue"),
            ),
            Some(git::ConflictOperationKind::CherryPick { step, commit }) => (
                match step {
                    Some((cur, total)) => {
                        t!("conflict.op_cherry_pick_step", current = cur, total = total)
                    }
                    None => t!("conflict.op_cherry_pick"),
                },
                commit.as_ref().map(format_commit).or_else(|| {
                    progress
                        .and_then(|p| p.commit.as_deref())
                        .map(|oid| git::short(oid).to_owned())
                }),
                !stopped_before_pick,
                true,
                t!("git.history_edit_continue"),
            ),
            Some(git::ConflictOperationKind::Revert { step, commit }) => (
                match step {
                    Some((cur, total)) => {
                        t!("conflict.op_revert_step", current = cur, total = total)
                    }
                    None => t!("conflict.op_revert"),
                },
                commit.as_ref().map(format_commit).or_else(|| {
                    progress
                        .and_then(|p| p.commit.as_deref())
                        .map(|oid| git::short(oid).to_owned())
                }),
                !stopped_before_pick,
                true,
                t!("git.history_edit_continue"),
            ),
            Some(git::ConflictOperationKind::Unmerged) | None => {
                if let Some(progress) = progress {
                    (
                        progress.paused_label(),
                        progress
                            .commit
                            .as_deref()
                            .map(|oid| git::short(oid).to_owned()),
                        false,
                        true,
                        t!("git.history_edit_continue"),
                    )
                } else {
                    (
                        t!("conflict.op_unmerged"),
                        None,
                        false,
                        false,
                        t!("git.history_edit_continue"),
                    )
                }
            }
        };

        let (abort_label, abort_detail) = if progress.is_some_and(HistoryProgress::is_cherry_pick)
            || matches!(op, Some(git::ConflictOperationKind::CherryPick { .. }))
        {
            (
                t!("git.history_edit_cherry_pick_abort"),
                t!("git.history_edit_cherry_pick_abort_detail"),
            )
        } else if progress.is_some() {
            (
                t!("git.history_edit_abort"),
                t!("git.history_edit_abort_detail"),
            )
        } else {
            (t!("conflict.abort_op"), t!("conflict.confirm_abort_detail"))
        };

        let detail = if blocked {
            if unresolved_paths.len() == 1 {
                t!("git.history_edit_conflict_count_one")
            } else {
                t!(
                    "git.history_edit_conflict_count_other",
                    count = unresolved_paths.len()
                )
            }
        } else if stopped_before_pick {
            t!("git.history_edit_cherry_pick_retry")
        } else if session.is_some() {
            t!("conflict.all_files_resolved_hint")
        } else {
            t!("git.history_edit_resume_detail")
        };

        let continue_from = progress.cloned();
        let skip_from = progress.cloned();
        let abort_from = progress.cloned();
        let extra_conflicts = unresolved_paths.len().saturating_sub(3);

        v_flex()
            .debug_selector(|| "git-history-edit-progress".into())
            .flex_shrink_0()
            .gap_1()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.elevated)
            .child(
                h_flex()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_semibold()
                            .text_color(colors.warning)
                            .child(title),
                    )
                    .when_some(location, |row, info| {
                        row.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(colors.muted)
                                .child(info),
                        )
                    }),
            )
            .child(div().text_xs().text_color(colors.muted).child(detail))
            .when(blocked, |banner| {
                banner.child(
                    h_flex()
                        .gap_1p5()
                        .flex_wrap()
                        .items_center()
                        .children(
                            unresolved_paths
                                .iter()
                                .take(3)
                                .enumerate()
                                .map(|(ix, path)| {
                                    let open_path = path.clone();
                                    quiet_button(("git-banner-conflict-file", ix))
                                        .xsmall()
                                        .label(open_path.clone())
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_conflict_file(&open_path, window, cx);
                                        }))
                                }),
                        )
                        .when(extra_conflicts > 0, |row| {
                            row.child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted)
                                    .child(format!("+{extra_conflicts}")),
                            )
                        }),
                )
            })
            .when(has_op_actions, |banner| {
                banner.child(
                    h_flex()
                        .gap_2()
                        .child(
                            action_button("git-history-continue")
                                .debug_selector(|| "git-history-continue".into())
                                .small()
                                .icon(continue_icon)
                                .icon_size(px(12.))
                                .label(continue_label)
                                .disabled(busy || blocked || stopped_before_pick)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.conflict.pending_auto_advance = true;
                                    if let Some(progress) = continue_from.clone() {
                                        this.start_history_edit(
                                            HistoryEdit::Resume(
                                                progress,
                                                HistoryResolution::Continue,
                                            ),
                                            window,
                                            cx,
                                        );
                                    } else {
                                        _ = this.workspace.update(cx, |ws, cx| {
                                            ws.run_conflict_operation(
                                                git::ConflictOperationAction::Continue {
                                                    message: None,
                                                },
                                                window,
                                                cx,
                                            );
                                        });
                                    }
                                })),
                        )
                        .when(can_skip, |row| {
                            row.child(
                                action_button("git-history-skip")
                                    .debug_selector(|| "git-history-skip".into())
                                    .secondary()
                                    .small()
                                    .icon(IconName::SkipForward)
                                    .icon_size(px(12.))
                                    .label(t!("conflict.skip_op"))
                                    .disabled(busy)
                                    .on_click(cx.listener(move |panel, _, window, cx| {
                                        let body = if let Some(progress) = skip_from.clone() {
                                            DialogBody::Confirm(
                                                t!("conflict.confirm_skip_detail").into(),
                                                HistoryEdit::Resume(
                                                    progress,
                                                    HistoryResolution::Skip,
                                                ),
                                            )
                                        } else {
                                            DialogBody::ConflictOperation(
                                                t!("conflict.confirm_skip_detail").into(),
                                                git::ConflictOperationAction::Skip,
                                            )
                                        };
                                        HistoryDialog::open(
                                            t!("conflict.confirm_skip_title"),
                                            body,
                                            panel,
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                        })
                        .child(
                            action_button("git-history-abort")
                                .debug_selector(|| "git-history-abort".into())
                                .secondary()
                                .small()
                                .icon(IconName::OctagonX)
                                .icon_size(px(12.))
                                .label(abort_label.clone())
                                .disabled(busy)
                                .on_click(cx.listener(move |panel, _, window, cx| {
                                    let body = if let Some(progress) = abort_from.clone() {
                                        DialogBody::Confirm(
                                            abort_detail.clone().into(),
                                            HistoryEdit::Resume(progress, HistoryResolution::Abort),
                                        )
                                    } else {
                                        DialogBody::ConflictOperation(
                                            abort_detail.clone().into(),
                                            git::ConflictOperationAction::Abort,
                                        )
                                    };
                                    HistoryDialog::open(
                                        abort_label.clone(),
                                        body,
                                        panel,
                                        window,
                                        cx,
                                    );
                                })),
                        ),
                )
            })
            .into_any_element()
    }

    fn saved_changes_banner(
        &self,
        progress: &HistoryProgress,
        saved: &SavedChanges,
        colors: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let reference = saved.reference.clone();
        let busy = self.writes_busy(cx);
        let restore = progress.clone();
        let keep = progress.clone();
        v_flex()
            .debug_selector(|| "git-history-saved-changes".into())
            .flex_shrink_0()
            .gap_1()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.elevated)
            .child(div().font_semibold().text_color(colors.warning).child(
                if let Some(count) = saved.completed_cherry_picks {
                    t!("git.history_backup_cherry_pick_completed", count = count)
                } else if saved.integration_updated {
                    t!("git.integration_backup_after_update")
                } else {
                    t!("git.history_backup_retained")
                },
            ))
            .child(
                div()
                    .text_xs()
                    .text_color(colors.muted)
                    .child(if !saved.can_restore {
                        t!("git.history_backup_failed")
                    } else {
                        t!("git.history_backup_ready")
                    }),
            )
            .when(!progress.conflicts.is_empty(), |banner| {
                banner.child(div().text_xs().text_color(colors.muted).child(
                    if progress.conflicts.len() == 1 {
                        t!("git.history_edit_conflict_count_one")
                    } else {
                        t!(
                            "git.history_edit_conflict_count_other",
                            count = progress.conflicts.len()
                        )
                    },
                ))
            })
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .when(saved.can_restore, |row| {
                        row.child(
                            action_button("git-history-restore-saved")
                                .small()
                                .label(t!("git.history_backup_restore"))
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.start_history_edit(
                                        HistoryEdit::Resume(
                                            restore.clone(),
                                            HistoryResolution::RestoreSaved,
                                        ),
                                        window,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .child(
                        action_button("git-history-copy-backup")
                            .secondary()
                            .small()
                            .label(t!("git.history_backup_copy"))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(reference.clone()));
                            }),
                    )
                    .child(
                        quiet_button("git-history-keep-backup")
                            .small()
                            .label(t!("git.history_backup_keep"))
                            .disabled(busy || !progress.conflicts.is_empty())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.start_history_edit(
                                    HistoryEdit::Resume(
                                        keep.clone(),
                                        HistoryResolution::KeepBackup,
                                    ),
                                    window,
                                    cx,
                                );
                            })),
                    ),
            )
    }

    pub(super) fn stage_resolution_item(
        &self,
        path: &str,
        owner: &WeakEntity<Self>,
        cx: &App,
    ) -> Option<PopupMenuItem> {
        let progress = self.history_progress.as_ref()?;
        if !self.current_worktree() || !progress.conflicts.iter().any(|item| item == path) {
            return None;
        }
        let progress = progress.clone();
        let owner = owner.clone();
        let path = path.to_owned();
        Some(
            PopupMenuItem::new(t!("git.history_edit_stage_resolution"))
                .icon(IconName::Check)
                .disabled(self.writes_busy(cx))
                .on_click(move |_, window, cx| {
                    _ = owner.update(cx, |panel, cx| {
                        panel.start_history_edit(
                            HistoryEdit::Resume(
                                progress.clone(),
                                HistoryResolution::Stage(path.clone()),
                            ),
                            window,
                            cx,
                        )
                    });
                }),
        )
    }
}

fn prepare_dialog(
    command: HistoryCommand,
    mut plan: HistoryPlan,
    selected: &HashSet<String>,
    subject: SharedString,
) -> Result<DialogBody> {
    let original = || {
        plan.entries
            .iter()
            .map(|row| row.oid.clone())
            .collect::<Vec<_>>()
    };
    match command {
        HistoryCommand::Reword => {
            let message = plan.entries[0].message.clone();
            plan.entries[0].action = HistoryAction::Reword;
            Ok(DialogBody::Message(plan, message))
        }
        HistoryCommand::Squash => {
            plan.rewrite = Some(RewriteKind::Squash);
            let mut remaining = std::mem::take(&mut plan.entries);
            let mut group = remaining
                .extract_if(.., |row| selected.contains(&row.oid))
                .collect::<Vec<_>>();
            let message = group
                .iter()
                .map(|row| row.message.as_str())
                .filter(|message| !message.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
            // Keep the group at its oldest commit and preserve the order of the other commits.
            group[0].action = HistoryAction::Reword;
            for row in group.iter_mut().skip(1) {
                row.action = HistoryAction::Fixup;
            }
            group.extend(remaining);
            plan.entries = group;
            Ok(DialogBody::Message(plan, message))
        }
        HistoryCommand::Undo => {
            anyhow::ensure!(plan.base.is_some(), t!("git.history_edit_no_parent"));
            Ok(DialogBody::Confirm(
                t!(
                    "git.history_edit_undo_detail",
                    oid = git::short(&plan.tip.oid),
                    subject = subject
                )
                .into(),
                HistoryEdit::Undo(plan.tip),
            ))
        }
        HistoryCommand::Drop => {
            let original = original();
            for row in &mut plan.entries {
                if selected.contains(&row.oid) {
                    row.action = HistoryAction::Drop;
                }
            }
            Ok(DialogBody::Plan(plan, original))
        }
        HistoryCommand::Rebase => {
            let original = original();
            plan.rewrite = Some(RewriteKind::Rebase);
            Ok(DialogBody::Plan(plan, original))
        }
        HistoryCommand::Revert | HistoryCommand::Reset | HistoryCommand::Fixup => {
            unreachable!()
        }
    }
}

enum DialogBody {
    Confirm(SharedString, HistoryEdit),
    ConfirmPublished(HistoryEdit),
    ConflictOperation(SharedString, git::ConflictOperationAction),
    Message(HistoryPlan, String),
    Plan(HistoryPlan, Vec<String>),
    Reset(ResetPlan, SharedString),
}

enum DialogContent {
    Confirm(SharedString, Option<HistoryEdit>, bool),
    ConflictOperation(SharedString, Option<git::ConflictOperationAction>),
    Reset(ResetPlan, SharedString, ResetMode),
    Message {
        plan: HistoryPlan,
        input: Entity<TextareaState>,
        original: String,
        dimensions: Size<Pixels>,
        position: Option<Point<Pixels>>,
        store: Option<Arc<Store>>,
        resize_changed: bool,
    },
    Plan {
        plan: HistoryPlan,
        original: Vec<String>,
        selected: String,
        messages: HashMap<String, Entity<TextareaState>>,
    },
}

const DEFAULT_MESSAGE_DIALOG_SIZE: Size<Pixels> = Size {
    width: px(500.),
    height: px(280.),
};
const MESSAGE_DIALOG_PADDING: Pixels = px(16.);

struct MessageDialogDrag {
    dialog: WeakEntity<HistoryDialog>,
    origin: Rc<Cell<Point<Pixels>>>,
    bounds: Bounds<Pixels>,
}

impl MessageDialogDrag {
    fn resize(&self, position: Point<Pixels>, window: &mut Window, cx: &mut App) {
        let frame = HistoryDialog::message_dialog_frame(window, cx);
        let resized = super::super::resize_from_corner(
            self.bounds,
            position - self.origin.get(),
            frame.bottom_right(),
            size(px(340.), px(200.)),
        );
        _ = self.dialog.update(cx, |this, cx| {
            if let DialogContent::Message {
                dimensions,
                position,
                resize_changed,
                ..
            } = &mut this.content
                && HistoryDialog::message_dialog_bounds(*dimensions, *position, frame).size
                    != resized
            {
                *dimensions = resized;
                *position = Some(self.bounds.origin);
                *resize_changed = true;
                cx.notify();
                window.refresh();
            }
        });
    }
}

struct HistoryDialog {
    owner: WeakEntity<GitPanel>,
    content: DialogContent,
    order_focus: FocusHandle,
    order_scroll: ScrollHandle,
    resize_origin: Rc<Cell<Point<Pixels>>>,
}

impl HistoryDialog {
    fn open(
        title: Cow<'static, str>,
        body: DialogBody,
        panel: &GitPanel,
        window: &mut Window,
        cx: &mut Context<GitPanel>,
    ) {
        let mut focus = None;
        let mut wide = false;
        let owner = cx.weak_entity();
        let state = cx.new(|cx| {
            let order_focus = cx.focus_handle();
            let content = match body {
                DialogBody::Confirm(label, edit) => {
                    DialogContent::Confirm(label, Some(edit), false)
                }
                DialogBody::ConfirmPublished(edit) => DialogContent::Confirm(
                    t!("git.history_edit_published_detail").into(),
                    Some(edit),
                    true,
                ),
                DialogBody::ConflictOperation(label, action) => {
                    DialogContent::ConflictOperation(label, Some(action))
                }
                DialogBody::Reset(plan, subject) => {
                    DialogContent::Reset(plan, subject, ResetMode::default())
                }

                DialogBody::Message(plan, message) => {
                    let input = Self::message_input(&message, false, window, cx);
                    focus = Some(input.focus_handle(cx));
                    let store = panel
                        .workspace
                        .read_with(cx, |workspace, _| workspace.store.clone())
                        .ok();
                    let dimensions = store
                        .as_ref()
                        .and_then(|store| {
                            store.commit_message_dialog_size().unwrap_or_else(|error| {
                                eprintln!("Could not load commit message dialog size: {error:#}");
                                None
                            })
                        })
                        .filter(|(width, height)| {
                            width.is_finite() && *width > 0. && height.is_finite() && *height > 0.
                        })
                        .map(|(width, height)| size(px(width), px(height)))
                        .unwrap_or(DEFAULT_MESSAGE_DIALOG_SIZE);
                    DialogContent::Message {
                        plan,
                        input,
                        original: message,
                        dimensions,
                        position: None,
                        store,
                        resize_changed: false,
                    }
                }
                DialogBody::Plan(plan, original) => {
                    wide = true;
                    focus = Some(order_focus.clone());
                    DialogContent::Plan {
                        selected: plan.entries[0].oid.clone(),
                        original,
                        plan,
                        messages: HashMap::new(),
                    }
                }
            };
            Self {
                owner,
                content,
                order_focus,
                order_scroll: ScrollHandle::new(),
                resize_origin: Rc::default(),
            }
        });
        window.open_dialog(cx, move |dialog, window, cx| {
            let dialog = dialog.title(title.clone());
            if let DialogContent::Message {
                dimensions,
                position,
                ..
            } = &state.read(cx).content
            {
                let frame = Self::message_dialog_frame(window, cx);
                let bounds = Self::message_dialog_bounds(*dimensions, *position, frame);
                let padding = gpui_component::window_paddings(window);
                let grip = state.read(cx).message_resize_handle(
                    bounds,
                    Palette::for_mode(cx.theme().mode),
                    state.downgrade(),
                );
                let state = state.clone();
                return dialog
                    .width(bounds.size.width)
                    .h(bounds.size.height)
                    .margin_top(bounds.top() - padding.top)
                    // The shared dialog positions the surface horizontally at the center.
                    .left(bounds.center().x - frame.center().x)
                    .px(MESSAGE_DIALOG_PADDING)
                    .pb_0()
                    .keyboard(false)
                    .overlay_closable(false)
                    .on_ok(|_, _, _| false)
                    .footer(div().relative().h_0().child(grip))
                    .content(move |body, _, _| body.child(state.clone()));
            }
            let confirm = state.clone();
            dialog
                .centered()
                .width(px(if wide { 680. } else { 500. }))
                .child(state.clone())
                .on_ok(move |_, window, cx| {
                    confirm.update(cx, |this, cx| {
                        if matches!(
                            this.content,
                            DialogContent::Confirm(..)
                                | DialogContent::ConflictOperation(..)
                                | DialogContent::Reset(..)
                        ) && this.valid(cx)
                        {
                            this.submit(window, cx);
                        }
                    });
                    false
                })
        });
        if let Some(focus) = focus {
            window.on_next_frame(move |window, cx| focus.focus(window, cx));
        }
    }

    fn message_input(
        message: &str,
        auto_grow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TextareaState> {
        let input = cx.new(|cx| {
            let input = TextareaState::new(window, cx);
            let input = if auto_grow {
                input.auto_grow(3, 8)
            } else {
                input
            };
            input.default_value(message)
        });
        cx.subscribe(&input, |_, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        input
    }

    fn message_dialog_frame(window: &Window, cx: &App) -> Bounds<Pixels> {
        let padding = gpui_component::window_paddings(window);
        let margin = cx.theme().spacing_tokens().lg;
        let viewport = window.viewport_size();
        let origin = point(padding.left + margin, padding.top + margin);
        let limit = point(
            viewport.width - padding.right - margin,
            viewport.height - padding.bottom - margin,
        );
        Bounds::from_corners(origin, limit.max(&origin))
    }

    fn message_dialog_bounds(
        preferred_size: Size<Pixels>,
        position: Option<Point<Pixels>>,
        frame: Bounds<Pixels>,
    ) -> Bounds<Pixels> {
        let dimensions = preferred_size.min(&frame.size);
        let limit = point(
            frame.right() - dimensions.width,
            frame.bottom() - dimensions.height,
        );
        let centered = frame.origin + (limit - frame.origin) / 2.;
        Bounds::new(
            position.unwrap_or(centered).min(&limit).max(&frame.origin),
            dimensions,
        )
    }

    fn message_resize_handle(
        &self,
        bounds: Bounds<Pixels>,
        colors: Palette,
        dialog: WeakEntity<Self>,
    ) -> Stateful<Div> {
        let origin = self.resize_origin.clone();
        let drag = MessageDialogDrag {
            dialog: dialog.clone(),
            origin: origin.clone(),
            bounds,
        };
        let reset = dialog.clone();
        super::super::corner_resize_handle(
            "git-history-message-resize",
            t!("git.history_edit_resize"),
            colors.muted,
        )
        // The footer is inset by the dialog padding. Place the grip at the border.
        .right(-MESSAGE_DIALOG_PADDING)
        .on_mouse_down(MouseButton::Left, move |event, _, _| {
            origin.set(event.position)
        })
        .on_drag(drag, |drag, _, window, cx| {
            drag.resize(window.mouse_position(), window, cx);
            cx.new(|_| Empty)
        })
        .on_drag_move(
            move |event: &DragMoveEvent<MessageDialogDrag>, window, cx| {
                let drag = event
                    .dragged_item()
                    .downcast_ref::<MessageDialogDrag>()
                    .unwrap();
                if drag.dialog == dialog && event.event.dragging() {
                    drag.resize(event.event.position, window, cx);
                }
            },
        )
        .on_double_click(move |_, window, cx| {
            _ = reset.update(cx, |this, cx| {
                if let DialogContent::Message {
                    dimensions, store, ..
                } = &mut this.content
                {
                    *dimensions = DEFAULT_MESSAGE_DIALOG_SIZE;
                    Self::save_message_dialog_size(store.as_deref(), None);
                    cx.notify();
                    window.refresh();
                }
            });
        })
    }

    fn finish_message_resize(&mut self) {
        if let DialogContent::Message {
            dimensions,
            store,
            resize_changed,
            ..
        } = &mut self.content
            && std::mem::take(resize_changed)
        {
            Self::save_message_dialog_size(store.as_deref(), Some(*dimensions));
        }
    }

    fn save_message_dialog_size(store: Option<&Store>, dimensions: Option<Size<Pixels>>) {
        if let Some(store) = store
            && let Err(error) = store.save_commit_message_dialog_size(
                dimensions.map(|size| (size.width.as_f32(), size.height.as_f32())),
            )
        {
            eprintln!("Could not save commit message dialog size: {error:#}");
        }
    }

    fn valid(&self, cx: &App) -> bool {
        match &self.content {
            DialogContent::Confirm(_, edit, _) => edit.is_some(),
            DialogContent::ConflictOperation(_, action) => action.is_some(),
            DialogContent::Reset(..) => true,
            DialogContent::Message {
                plan,
                input,
                original,
                ..
            } => {
                let value = input.read(cx).value();
                git::valid_message(&value)
                    && (value.as_str() != original
                        || plan
                            .entries
                            .iter()
                            .any(|row| row.action == HistoryAction::Fixup))
            }
            DialogContent::Plan {
                plan,
                original,
                messages,
                ..
            } => {
                plan.valid()
                    && plan.entries.iter().zip(original).any(|(row, original)| {
                        &row.oid != original || row.action != HistoryAction::Pick
                    })
                    && plan.entries.iter().all(|row| {
                        row.action != HistoryAction::Reword
                            || messages
                                .get(&row.oid)
                                .is_some_and(|input| git::valid_message(&input.read(cx).value()))
                    })
            }
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.valid(cx) {
            return;
        }
        if let DialogContent::ConflictOperation(_, action) = &mut self.content {
            let action = action.take().unwrap();
            window.close_dialog(cx);
            _ = self.owner.update(cx, |panel, cx| {
                panel.conflict.pending_auto_advance =
                    matches!(action, git::ConflictOperationAction::Skip);
                _ = panel.workspace.update(cx, |ws, cx| {
                    ws.run_conflict_operation(action, window, cx);
                });
            });
            return;
        }
        let confirmed = matches!(self.content, DialogContent::Confirm(_, _, true));
        let edit = match &mut self.content {
            DialogContent::Confirm(_, edit, _) => edit.take().unwrap(),
            DialogContent::ConflictOperation(..) => unreachable!(),
            DialogContent::Reset(plan, _, mode) => HistoryEdit::Reset(plan.clone(), *mode),

            DialogContent::Message { plan, input, .. } => {
                plan.entries[0].message = input.read(cx).value().to_string();
                HistoryEdit::Rebase(plan.clone())
            }
            DialogContent::Plan {
                plan,
                original,
                messages,
                ..
            } => {
                plan.reordered = plan
                    .entries
                    .iter()
                    .zip(original)
                    .filter(|(row, original)| row.oid != **original)
                    .count();
                for row in &mut plan.entries {
                    if row.action == HistoryAction::Reword
                        && let Some(input) = messages.get(&row.oid)
                    {
                        row.message = input.read(cx).value().to_string();
                    }
                }
                HistoryEdit::Rebase(plan.clone())
            }
        };
        window.close_dialog(cx);
        _ = self.owner.update(cx, |panel, cx| {
            panel.run_history_edit(edit, confirmed, window, cx)
        });
    }

    fn set_action(
        &mut self,
        oid: &str,
        action: HistoryAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let DialogContent::Plan {
            plan,
            selected,
            messages,
            ..
        } = &mut self.content
        else {
            return;
        };
        if let Some(row) = plan.entries.iter_mut().find(|row| row.oid == oid) {
            row.action = action;
            *selected = oid.to_owned();
            if action == HistoryAction::Reword {
                let input = messages
                    .entry(oid.to_owned())
                    .or_insert_with(|| Self::message_input(&row.message, true, window, cx));
                let focus = input.focus_handle(cx);
                window.on_next_frame(move |window, cx| focus.focus(window, cx));
            }
            cx.notify();
        }
    }

    fn move_row(&mut self, oid: &str, to: usize, window: &mut Window, cx: &mut Context<Self>) {
        let DialogContent::Plan { plan, selected, .. } = &mut self.content else {
            return;
        };
        if let Some(from) = plan.entries.iter().position(|row| row.oid == oid) {
            let row = plan.entries.remove(from);
            let to = to.min(plan.entries.len());
            plan.entries.insert(to, row);
            selected.clone_from(&plan.entries[to].oid);
            self.order_focus.focus(window, cx);
            self.order_scroll.scroll_to_item(to);
            cx.notify();
        }
    }

    fn order_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let DialogContent::Plan { plan, selected, .. } = &mut self.content else {
            return;
        };
        if !self.order_focus.is_focused(window) {
            return;
        }
        let Some(from) = plan.entries.iter().position(|row| &row.oid == selected) else {
            return;
        };
        let key = &event.keystroke;
        let move_up = super::super::shortcuts::matches("git.move_commit_up", key, cx);
        let move_down = super::super::shortcuts::matches("git.move_commit_down", key, cx);
        let to = if move_up || key.key == "up" && !key.modifiers.modified() {
            from.saturating_sub(1)
        } else if move_down || key.key == "down" && !key.modifiers.modified() {
            (from + 1).min(plan.entries.len() - 1)
        } else {
            return;
        };
        if move_up || move_down {
            let oid = selected.clone();
            self.move_row(&oid, to, window, cx);
        } else {
            selected.clone_from(&plan.entries[to].oid);
            self.order_scroll.scroll_to_item(to);
            cx.notify();
        }
        cx.stop_propagation();
    }
}

fn action_label(action: HistoryAction) -> Cow<'static, str> {
    match action {
        HistoryAction::Pick => t!("git.history_edit_action_pick"),
        HistoryAction::Reword => t!("git.history_edit_action_reword"),
        HistoryAction::Squash => t!("git.history_edit_action_squash"),
        HistoryAction::Fixup => t!("git.history_edit_action_fixup"),
        HistoryAction::Drop => t!("git.history_edit_action_drop"),
    }
}

#[derive(Clone)]
struct HistoryDrag {
    plan: EntityId,
    oid: String,
    subject: SharedString,
}

impl Render for HistoryDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = Palette::for_mode(cx.theme().mode);
        div()
            .max_w(px(360.))
            .px_2()
            .py_1()
            .rounded_md()
            .bg(colors.elevated)
            .text_color(colors.ink)
            .truncate()
            .child(self.subject.clone())
    }
}

const RESET_MODES: [ResetMode; 4] = [
    ResetMode::Soft,
    ResetMode::Mixed,
    ResetMode::Keep,
    ResetMode::Hard,
];

fn reset_label(mode: ResetMode) -> Cow<'static, str> {
    match mode {
        ResetMode::Soft => t!("git.reset_soft"),
        ResetMode::Mixed => t!("git.reset_mixed"),
        ResetMode::Keep => t!("git.reset_keep"),
        ResetMode::Hard => t!("git.reset_hard"),
    }
}

impl HistoryDialog {
    fn reset_controls(
        plan: &ResetPlan,
        subject: &SharedString,
        mode: ResetMode,
        colors: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let selected = RESET_MODES.iter().position(|choice| *choice == mode);
        let dialog = cx.weak_entity();
        let modes = RadioGroup::vertical("git-reset-mode")
            .selected_index(selected)
            .on_change(move |index, _, cx| {
                _ = dialog.update(cx, |dialog, cx| {
                    if let DialogContent::Reset(_, _, mode) = &mut dialog.content {
                        *mode = RESET_MODES[*index];
                        cx.notify();
                    }
                });
            })
            .children(RESET_MODES.into_iter().enumerate().map(|(index, mode)| {
                Radio::new(("git-reset-choice", index))
                    .debug_selector(move || match mode {
                        ResetMode::Soft => "git-reset-soft".into(),
                        ResetMode::Mixed => "git-reset-mixed".into(),
                        ResetMode::Keep => "git-reset-keep".into(),
                        ResetMode::Hard => "git-reset-hard".into(),
                    })
                    .label(SharedString::from(reset_label(mode)))
            }));
        v_flex()
            .gap_2()
            .debug_selector(|| "git-reset-dialog".into())
            .child(div().font_semibold().child(format!(
                "{} · {}",
                git::short(&plan.target),
                subject
            )))
            .child(div().text_sm().text_color(colors.muted).child(
                if plan.allow_non_ancestor && plan.removed == 0 {
                    t!("git.reset_reflog_move")
                } else {
                    t!("git.reset_count", count = plan.removed)
                },
            ))
            .child(modes)
            .when(mode == ResetMode::Hard, |dialog| {
                dialog.child(
                    div()
                        .text_sm()
                        .text_color(colors.warning)
                        .debug_selector(|| "git-reset-hard-warning".into())
                        .child(t!("git.reset_hard_warning")),
                )
            })
    }
}

impl Render for HistoryDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = Palette::for_mode(cx.theme().mode);
        let valid = self.valid(cx);
        let message = matches!(self.content, DialogContent::Message { .. });
        let reset = matches!(self.content, DialogContent::Reset(..));
        let rebase_pull = matches!(
            &self.content,
            DialogContent::Confirm(
                _,
                Some(HistoryEdit::Integrate(
                    _,
                    Integration::Pull { rebase: true, .. }
                )),
                false
            )
        );
        let danger = matches!(
            self.content,
            DialogContent::Reset(_, _, ResetMode::Hard)
                | DialogContent::Confirm(_, _, true)
                | DialogContent::ConflictOperation(_, Some(git::ConflictOperationAction::Abort))
        );
        let body = match &self.content {
            DialogContent::Confirm(label, _, published) => div()
                .when(*published, |body| {
                    body.debug_selector(|| "git-history-published-confirmation".into())
                })
                .child(label.clone())
                .into_any_element(),
            DialogContent::ConflictOperation(label, _) => {
                div().child(label.clone()).into_any_element()
            }
            DialogContent::Reset(plan, subject, mode) => {
                Self::reset_controls(plan, subject, *mode, colors, cx).into_any_element()
            }

            DialogContent::Message { plan, input, .. } => v_flex()
                .flex_1()
                .min_h_0()
                .gap_2()
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(colors.muted)
                        .child(t!("git.history_edit_range", count = plan.entries.len())),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .debug_selector(|| "git-history-message".into())
                        .child(super::operations::commit_message_editor(input, cx).h_full()),
                )
                .into_any_element(),
            DialogContent::Plan {
                plan,
                selected,
                messages,
                ..
            } => {
                let id = cx.entity_id();
                let owner = cx.weak_entity();
                let rows = plan
                    .entries
                    .iter()
                    .enumerate()
                    .map(|(index, row)| {
                        let selected = *selected == row.oid;
                        let oid = row.oid.clone();
                        let action = row.action;
                        let drag = HistoryDrag {
                            plan: id,
                            oid: oid.clone(),
                            subject: row.subject.clone().into(),
                        };
                        let menu_owner = owner.clone();
                        let mut subject: SharedString = row.subject.clone().into();
                        if subject.is_empty() {
                            subject = t!("git.empty_subject").into();
                        }
                        h_flex()
                            .id(row.oid.clone())
                            .debug_selector({
                                let oid = oid.clone();
                                move || format!("git-history-plan-row:{oid}")
                            })
                            .min_h(px(34.))
                            .px_2()
                            .gap_2()
                            .aria_selected(selected)
                            .when(selected, |row| row.bg(colors.hover))
                            .on_click(cx.listener({
                                let oid = oid.clone();
                                move |this, _, window, cx| {
                                    if let DialogContent::Plan { selected, .. } = &mut this.content
                                    {
                                        selected.clone_from(&oid);
                                        this.order_focus.focus(window, cx);
                                        cx.notify();
                                    }
                                }
                            }))
                            .on_drag(drag, |drag, _, _, cx| cx.new(|_| drag.clone()))
                            .can_drop(move |drag, _, _| {
                                drag.downcast_ref::<HistoryDrag>()
                                    .is_some_and(|drag| drag.plan == id)
                            })
                            .drag_over::<HistoryDrag>(move |style, _, _, _| {
                                style.bg(colors.accent.opacity(0.18))
                            })
                            .on_drop(cx.listener(move |this, drag: &HistoryDrag, window, cx| {
                                this.move_row(&drag.oid, index, window, cx);
                            }))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted)
                                    .child(git::short(&row.oid).to_owned()),
                            )
                            .child(div().flex_1().min_w_0().truncate().child(subject))
                            .child(
                                Button::new(("git-history-plan-action", index))
                                    .debug_selector(move || {
                                        format!("git-history-plan-action:{index}")
                                    })
                                    .small()
                                    .ghost()
                                    .label(action_label(action))
                                    .dropdown_menu(move |mut menu: PopupMenu, _, _| {
                                        for choice in [
                                            HistoryAction::Pick,
                                            HistoryAction::Reword,
                                            HistoryAction::Squash,
                                            HistoryAction::Fixup,
                                            HistoryAction::Drop,
                                        ] {
                                            let owner = menu_owner.clone();
                                            let oid = oid.clone();
                                            menu = menu.item(
                                                PopupMenuItem::new(action_label(choice))
                                                    .checked(choice == action)
                                                    .on_click(move |_, window, cx| {
                                                        _ = owner.update(cx, |dialog, cx| {
                                                            dialog.set_action(
                                                                &oid, choice, window, cx,
                                                            )
                                                        });
                                                    }),
                                            );
                                        }
                                        menu
                                    }),
                            )
                    })
                    .collect::<Vec<_>>();
                let input = plan
                    .entries
                    .iter()
                    .find(|row| row.oid == *selected && row.action == HistoryAction::Reword)
                    .and_then(|_| messages.get(selected));
                let order_help = t!("git.history_edit_order_help", count = plan.entries.len());
                let keys = (
                    super::super::shortcuts::display("git.move_commit_up", cx),
                    super::super::shortcuts::display("git.move_commit_down", cx),
                );
                let order_help = match keys {
                    (Some(up), Some(down)) => format!(
                        "{order_help} {}",
                        t!("shortcut.commit_order_hint", up = up, down = down)
                    ),
                    (Some(key), None) => {
                        format!("{order_help} {}", t!("shortcut.commit_order_up", key = key))
                    }
                    (None, Some(key)) => format!(
                        "{order_help} {}",
                        t!("shortcut.commit_order_down", key = key)
                    ),
                    (None, None) => order_help.into_owned(),
                };
                v_flex()
                    .gap_2()
                    .child(div().text_xs().text_color(colors.muted).child(order_help))
                    .child(
                        v_flex()
                            .id("git-history-plan")
                            .track_focus(&self.order_focus)
                            .tab_stop(true)
                            .track_scroll(&self.order_scroll)
                            .overflow_y_scroll()
                            .max_h((window.viewport_size().height * 0.4).min(px(360.)))
                            .border_1()
                            .border_color(colors.border)
                            .rounded_md()
                            .key_context("GitCommitOrder")
                            .on_key_down(cx.listener(Self::order_key))
                            .children(rows),
                    )
                    .when_some(input, |body, input| {
                        body.child(
                            div()
                                .debug_selector(|| "git-history-plan-message".into())
                                .child(super::operations::commit_message_editor(input, cx)),
                        )
                    })
                    .when(!plan.valid(), |body| {
                        body.child(
                            div()
                                .text_xs()
                                .text_color(colors.warning)
                                .child(t!("git.history_edit_plan_invalid")),
                        )
                    })
                    .into_any_element()
            }
        };
        v_flex()
            .when(message, |body| {
                body.h_full().min_h_0().child(
                    canvas(|_, _, _| (), {
                        let dialog = cx.weak_entity();
                        move |_, (), window, _| {
                            let moved = dialog.clone();
                            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                                if phase.capture() && !event.dragging() {
                                    _ = moved.update(cx, |this, _| this.finish_message_resize());
                                }
                            });
                            let released = dialog.clone();
                            window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                                if phase.capture() && event.button == MouseButton::Left {
                                    _ = released.update(cx, |this, _| this.finish_message_resize());
                                }
                            });
                        }
                    })
                    .absolute()
                    .size_0(),
                )
            })
            .gap_3()
            .key_context("GitHistoryEdit")
            .capture_action(cx.listener(
                |this, _: &super::super::shortcuts::SubmitHistoryEdit, window, cx| {
                    cx.stop_propagation();
                    this.submit(window, cx);
                },
            ))
            .child(body)
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .when(message, |footer| footer.flex_none())
                    .child(crate::workspace::dialog_action_button(
                        action_button("git-history-edit-cancel")
                            .debug_selector(|| "git-history-edit-cancel".into())
                            .secondary()
                            .small()
                            .label(t!("common.cancel")),
                        false,
                        |window, cx| window.close_dialog(cx),
                    ))
                    .child(crate::workspace::dialog_action_button(
                        action_button("git-history-edit-apply")
                            .small()
                            .debug_selector(|| "git-history-edit-apply".into())
                            .label(if reset {
                                t!("git.reset_apply")
                            } else if rebase_pull {
                                t!("git.pull_rebase")
                            } else {
                                t!("git.history_edit_apply")
                            })
                            .when(danger, |button| button.danger()),
                        !valid,
                        {
                            let dialog = cx.entity();
                            move |window, cx| {
                                dialog.update(cx, |this, cx| this.submit(window, cx));
                            }
                        },
                    )),
            )
    }
}

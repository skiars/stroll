use gpui_component::{WindowExt as _, notification::NotificationType};
use rust_i18n::t;

use super::*;
use crate::workspace::editor_git::hunk_toolbar;

mod loading;
mod model;
mod navigation;
mod render;

#[cfg(all(test, target_os = "linux"))]
use model::review_patch;
pub(super) use model::*;
#[cfg(all(test, target_os = "linux"))]
use render::{MESSAGE_PREVIEW_LINES, commit_message_box};
pub(super) use render::{diff_counts, display_date, status_badge};

impl GitPanel {
    pub(super) fn stage_files(
        &mut self,
        paths: Vec<String>,
        staged: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.writes_busy(cx) || !self.current_worktree() {
            return;
        }
        let Some(detail) = self.review.as_ref().map(|review| review.detail.clone()) else {
            return;
        };
        if detail.status.is_none() {
            return;
        }
        let action = if staged {
            git::FileAction::Stage
        } else {
            git::FileAction::Unstage
        };
        if paths.is_empty() {
            return;
        }
        let affected_paths = paths
            .iter()
            .flat_map(|path| {
                let old = detail.status.as_ref().and_then(|status| {
                    let file = status.get(path)?;
                    file.old_path.as_ref()
                });
                std::iter::once(path).chain(old)
            })
            .cloned()
            .collect::<Vec<_>>();
        let affected_ws_paths = affected_paths
            .iter()
            .map(|path| self.workspace_path(path))
            .collect::<Vec<_>>();
        let affected_ws_strings = affected_ws_paths
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let repo = match self.workspace.update(cx, |workspace, cx| {
            let repo = workspace
                .repository
                .clone()
                .filter(|repo| repo.root == self.root)
                .ok_or_else(|| anyhow::anyhow!(t!("git.worktree_changed")))?;
            workspace.begin_git_edit(affected_ws_paths.iter().cloned(), action, cx)?;
            Ok::<_, anyhow::Error>(repo)
        }) {
            Ok(Ok(repo)) => repo,
            Ok(Err(error)) => {
                super::super::toast::error(window, cx, error.to_string());
                self.stage_error = Some(error.to_string());
                cx.notify();
                return;
            }
            Err(_) => return,
        };
        self.staging = true;
        self.stage_error = None;
        self.focus.focus(window, cx);
        let backend = self.backend.clone();
        let workspace = self.workspace.clone();
        let task = cx.background_spawn(async move {
            backend.stage(detail.status.as_ref().unwrap(), &paths, staged)
        });
        self.stage_task = cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            _ = cx.update(|window, cx| {
                _ = workspace.update(cx, |workspace, cx| {
                    if workspace
                        .repository
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &repo))
                    {
                        workspace.finish_stage_files(
                            &affected_ws_strings,
                            result.is_ok(),
                            window,
                            cx,
                        );
                    }
                });
            });
            _ = this.update_in(cx, move |this, window, cx| {
                this.staging = false;
                this.stage_error = result.err().map(|error| error.to_string());
                if let Some(error) = this.stage_error.as_deref() {
                    super::super::toast::error(window, cx, error.to_owned());
                }
                this.refresh_changed_paths(affected_paths, window, cx);
            });
        });
        cx.notify();
    }

    pub(super) fn document_layer(&self) -> Option<git::Layer> {
        let review = self.review.as_ref()?;
        if !self.backend.supports_git_edit() {
            return None;
        }
        match review.detail.comparison {
            Comparison::Worktree {
                mode: Mode::Staged,
                base: None,
            } => Some(git::Layer::Staged),
            Comparison::Worktree {
                mode: Mode::Unstaged,
                base: None,
            } => Some(git::Layer::Unstaged),
            _ => None,
        }
    }

    pub(super) fn action_blocks(
        &self,
        path: &str,
        original: Option<usize>,
        modified: Option<usize>,
    ) -> Option<ActionBlocks> {
        let review = self.review.as_ref()?;
        let &ix = review.by_path.get(path)?;
        if review.live.contains_key(&ix) {
            return None;
        }
        let operations = review.operations.get(&ix)?;
        let staged = operations.patch(git::Layer::Staged);
        let unstaged = operations.patch(git::Layer::Unstaged);
        let direct = |patch: &HunkActions, original: Option<usize>| {
            modified
                .and_then(|line| block_at(&patch.blocks, line, false))
                .or_else(|| original.and_then(|line| block_at(&patch.blocks, line, true)))
        };
        let actions = if is_all_worktree_changes(&review.detail.comparison) {
            let staged_blocks = staged.map_or(&[][..], |patch| patch.blocks.as_slice());
            ActionBlocks {
                staged: original
                    .and_then(|line| block_at(staged_blocks, line, true))
                    .or_else(|| {
                        let line = modified?.checked_sub(1)?;
                        let ranges = &operations.staged_worktree;
                        let ix = ranges.partition_point(|range| range.end <= line);
                        ranges.get(ix)?.contains(&line).then_some(ix)
                    }),
                unstaged: unstaged.and_then(|patch| {
                    direct(
                        patch,
                        original.and_then(|line| index_line(staged_blocks, line)),
                    )
                }),
            }
        } else {
            ActionBlocks {
                staged: staged.and_then(|patch| direct(patch, original)),
                unstaged: unstaged.and_then(|patch| direct(patch, original)),
            }
        };
        (actions.staged.is_some() || actions.unstaged.is_some()).then_some(actions)
    }

    pub(super) fn hunk_actions(
        &self,
        path: &str,
        blocks: ActionBlocks,
        font_size: Pixels,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let review = self.review.as_ref()?;
        let &ix = review.by_path.get(path)?;
        let operations = review.operations.get(&ix)?;
        let status = operations.version.status.as_ref()?;
        let stale = !matches!(review.patches[ix], PatchState::Ready)
            || review.versions.get(&ix) != Some(&operations.version);
        let mut targets = Vec::new();
        let mut whole_file = false;
        for (layer, index) in [
            (git::Layer::Staged, blocks.staged),
            (git::Layer::Unstaged, blocks.unstaged),
        ] {
            let Some((patch, index)) = operations.patch(layer).zip(index) else {
                continue;
            };
            let block = patch.blocks.get(index)?;
            if !patch.whole_file && block.target.is_none() {
                continue;
            }
            whole_file |= layer == git::Layer::Unstaged && patch.whole_file;
            let target = if patch.whole_file {
                None
            } else {
                block.target.clone()
            };
            targets.extend(
                layer
                    .actions()
                    .iter()
                    .copied()
                    .filter(|action| {
                        action.available(status)
                            && (*action != git::FileAction::Restore
                                || self.backend.supports_git_operations())
                    })
                    .map(|action| (action, target.clone())),
            );
        }
        if targets.is_empty() {
            return self.layout.whitespace.then(|| {
                div()
                    .text_size(GIT_TEXT_SIZE)
                    .child(t!("git.diff_whitespace_actions"))
                    .into_any_element()
            });
        }
        let actions = targets
            .iter()
            .map(|(action, _)| *action)
            .collect::<Vec<_>>();
        let key = (path.to_owned(), blocks.unstaged.or(blocks.staged).unwrap());
        let file_path = review.detail.files[ix].path.clone();
        let confirm = whole_file && self.confirm_restore.as_ref() == Some(&key);
        let version = operations.version.clone();
        let owner = cx.weak_entity();
        let cancel_owner = owner.clone();
        let available = |action| {
            self.workspace
                .read_with(cx, |workspace, _| {
                    (
                        workspace
                            .check_git_file(
                                &self.workspace_path(&review.detail.files[ix].path),
                                action,
                            )
                            .is_ok(),
                        stale || self.staging || !workspace.git_edit.is_empty(),
                    )
                })
                .unwrap_or((false, false))
        };
        Some(hunk_toolbar(
            &actions,
            confirm,
            whole_file,
            font_size,
            available,
            move |action, window, cx| {
                _ = owner.update(cx, |panel, cx| {
                    if whole_file
                        && action == git::FileAction::Restore
                        && panel.confirm_restore.as_ref() != Some(&key)
                    {
                        panel.confirm_restore = Some(key.clone());
                        cx.notify();
                        return;
                    }
                    panel.edit_worktree_file(
                        git::FileEdit {
                            path: file_path.clone(),
                            version: version.clone(),
                            action,
                            block: targets
                                .iter()
                                .find(|(candidate, _)| *candidate == action)
                                .and_then(|(_, target)| target.clone()),
                        },
                        window,
                        cx,
                    );
                });
            },
            move |_, cx| {
                _ = cancel_owner.update(cx, |panel, cx| {
                    panel.confirm_restore = None;
                    cx.notify();
                });
            },
            cx,
        ))
    }

    pub(super) fn edit_worktree_file(
        &mut self,
        edit: git::FileEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit_worktree_files(vec![edit], window, cx);
    }

    pub(super) fn edit_worktree_files(
        &mut self,
        edits: Vec<git::FileEdit>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(action) = edits.first().map(|edit| edit.action) else {
            return;
        };
        if self.writes_busy(cx)
            || !self.current_worktree()
            || self
                .review
                .as_ref()
                .is_none_or(|review| review.detail.status.is_none())
        {
            return;
        }
        let paths = edits
            .iter()
            .map(|edit| edit.path.clone())
            .collect::<Vec<_>>();
        let ws_paths = paths
            .iter()
            .map(|path| self.workspace_path(path))
            .collect::<Vec<_>>();
        let repo = self.workspace.update(cx, |workspace, cx| {
            let repo = workspace
                .repository
                .clone()
                .filter(|repo| repo.root == self.root)
                .ok_or_else(|| anyhow::anyhow!(t!("git.worktree_changed")))?;
            if action == git::FileAction::Restore {
                workspace.flush_drafts(cx)?;
            }
            workspace.begin_git_edit(ws_paths.iter().cloned(), action, cx)?;
            Ok::<_, anyhow::Error>(repo)
        });
        let repo = match repo {
            Ok(Ok(repo)) => repo,
            Ok(Err(error)) => {
                super::super::toast::error(window, cx, error.to_string());
                self.stage_error = Some(error.to_string());
                cx.notify();
                return;
            }
            Err(_) => return,
        };
        self.confirm_restore = None;
        self.staging = true;
        self.stage_error = None;
        self.focus.focus(window, cx);
        let origin = repo.clone();
        let backend = self.backend.clone();
        let work_paths = paths.clone();
        let edit_ws_paths = ws_paths.clone();
        let task = cx.background_spawn(async move {
            let mut completed = Vec::new();
            let total = edits.len();
            let discarding_untracked = action == git::FileAction::Restore
                && edits.iter().all(|edit| {
                    edit.version
                        .status
                        .as_ref()
                        .is_some_and(|status| status.untracked)
                });
            let result = (|| {
                if total > 1 {
                    let versions = backend.file_versions(&work_paths);
                    for (edit, version) in edits.iter().zip(versions) {
                        anyhow::ensure!(
                            version.as_ref() == Some(&edit.version),
                            "{}: {}",
                            edit.path,
                            t!("git.worktree_changed")
                        );
                    }
                }
                for (edit, ws_path) in edits.into_iter().zip(edit_ws_paths) {
                    let outcome = Workspace::run_git_edit(&repo, &backend, &ws_path, edit)
                        .map_err(|error| {
                            if total > 1 {
                                anyhow::anyhow!("{}: {error}", ws_path.display())
                            } else {
                                error
                            }
                        })?;
                    completed.push((ws_path, outcome));
                }
                Ok::<_, anyhow::Error>(())
            })();
            let error = result.err().map(|error| {
                if total > 1 {
                    let key = if discarding_untracked {
                        "git.discard_batch_failed"
                    } else {
                        "git.restore_batch_failed"
                    };
                    t!(
                        key,
                        completed = completed.len(),
                        total = total,
                        error = error.to_string()
                    )
                    .into_owned()
                } else {
                    error.to_string()
                }
            });
            (completed, error)
        });
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let (completed, error) = task.await;
            let _ = cx.update(|window, cx| {
                _ = workspace.update(cx, |workspace, cx| {
                    if workspace
                        .repository
                        .as_ref()
                        .is_some_and(|repo| Arc::ptr_eq(repo, &origin))
                    {
                        let remaining = &ws_paths[completed.len()..];
                        for (path, outcome) in completed {
                            workspace.finish_recorded_git_edit(&origin, &path, outcome, window, cx);
                        }
                        for path in remaining {
                            workspace.finish_git_edit(path, None, false, window, cx);
                        }
                    }
                });
            });
            _ = this.update_in(cx, |panel, window, cx| {
                panel.staging = false;
                panel.stage_error = error;
                if let Some(error) = panel.stage_error.as_deref() {
                    super::super::toast::error(window, cx, error.to_owned());
                }
                panel.refresh_changed_paths(paths, window, cx);
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn confirm_restore_file_from_revision(
        &self,
        revision: String,
        source_path: String,
        target_path: String,
        delete: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.writes_busy(cx) || !self.backend.supports_reflog_and_history_tools() {
            return;
        }
        let ws_target = self.workspace_path(&target_path);
        let check = self.workspace.read_with(cx, |workspace, _| {
            workspace.check_git_file(&ws_target, git::FileAction::Restore)
        });
        if let Ok(Err(error)) = check {
            super::super::toast::error(window, cx, error.to_string());
            return;
        }
        let panel = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let detail = if delete {
                t!(
                    "git.restore_revision_delete_detail",
                    path = &target_path,
                    revision = git::short(&revision)
                )
            } else {
                t!(
                    "git.restore_revision_detail",
                    path = &target_path,
                    revision = git::short(&revision)
                )
            };
            let ok_panel = panel.clone();
            let ok_revision = revision.clone();
            let ok_source = source_path.clone();
            let ok_target = target_path.clone();
            let btn_panel = panel.clone();
            let btn_revision = revision.clone();
            let btn_source = source_path.clone();
            let btn_target = target_path.clone();
            dialog
                .centered()
                .width(px(440.))
                .title(t!("git.restore_revision_title"))
                .on_ok(move |_, window, cx| {
                    _ = ok_panel.update(cx, |this, cx| {
                        this.restore_file_from_revision(
                            ok_revision.clone(),
                            ok_source.clone(),
                            ok_target.clone(),
                            window,
                            cx,
                        );
                    });
                    true
                })
                .child(
                    div()
                        .debug_selector(|| "git-restore-revision-dialog".into())
                        .child(detail),
                )
                .footer(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(crate::workspace::dialog_action_button(
                            action_button("git-cancel-revision-restore")
                                .debug_selector(|| "git-cancel-revision-restore".into())
                                .secondary()
                                .label_size(GIT_TEXT_SIZE)
                                .label(t!("common.cancel")),
                            false,
                            |window, cx| window.close_dialog(cx),
                        ))
                        .child(
                            crate::workspace::dialog_action_button(
                                action_button("git-confirm-revision-restore")
                                    .debug_selector(|| "git-confirm-revision-restore".into())
                                    .danger()
                                    .label_size(GIT_TEXT_SIZE)
                                    .label(t!("git.restore")),
                                false,
                                move |window, cx| {
                                    window.close_dialog(cx);
                                    _ = btn_panel.update(cx, |this, cx| {
                                        this.restore_file_from_revision(
                                            btn_revision.clone(),
                                            btn_source.clone(),
                                            btn_target.clone(),
                                            window,
                                            cx,
                                        );
                                    });
                                },
                            )
                            .initial_focus(true),
                        ),
                )
        });
    }

    pub(super) fn restore_file_from_revision(
        &mut self,
        revision: String,
        source_path: String,
        target_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.writes_busy(cx) || !self.backend.supports_reflog_and_history_tools() {
            return;
        }
        let ws_target = self.workspace_path(&target_path);
        let repo = self.workspace.update(cx, |workspace, cx| {
            let repo = workspace
                .repository
                .clone()
                .filter(|repo| repo.root == self.root)
                .ok_or_else(|| anyhow::anyhow!(t!("git.worktree_changed")))?;
            workspace.flush_drafts(cx)?;
            workspace.begin_git_edit([ws_target.clone()], git::FileAction::Restore, cx)?;
            Ok::<_, anyhow::Error>(repo)
        });
        let repo = match repo {
            Ok(Ok(repo)) => repo,
            Ok(Err(error)) => {
                super::super::toast::error(window, cx, error.to_string());
                self.stage_error = Some(error.to_string());
                cx.notify();
                return;
            }
            Err(_) => return,
        };
        self.confirm_restore = None;
        self.staging = true;
        self.stage_error = None;
        self.focus.focus(window, cx);
        let origin = repo.clone();
        let backend = self.backend.clone();
        let rev_for_task = revision.clone();
        let src_for_task = source_path.clone();
        let dst_for_task = target_path.clone();
        let ws_for_task = ws_target.clone();
        let task = cx.background_spawn(async move {
            Workspace::run_git_restore_from_revision(
                &repo,
                &backend,
                &rev_for_task,
                &src_for_task,
                &dst_for_task,
                &ws_for_task,
            )
        });
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let error = match result {
                Ok(outcome) => {
                    let _ = cx.update(|window, cx| {
                        _ = workspace.update(cx, |workspace, cx| {
                            if workspace
                                .repository
                                .as_ref()
                                .is_some_and(|repo| Arc::ptr_eq(repo, &origin))
                            {
                                workspace.finish_recorded_git_edit(
                                    &origin, &ws_target, outcome, window, cx,
                                );
                            }
                        });
                    });
                    None
                }
                Err(error) => {
                    let _ = cx.update(|window, cx| {
                        _ = workspace.update(cx, |workspace, cx| {
                            if workspace
                                .repository
                                .as_ref()
                                .is_some_and(|repo| Arc::ptr_eq(repo, &origin))
                            {
                                workspace.finish_git_edit(&ws_target, None, false, window, cx);
                            }
                        });
                    });
                    Some(error.to_string())
                }
            };
            _ = this.update_in(cx, |panel, window, cx| {
                panel.staging = false;
                panel.stage_error = error;
                if let Some(error) = panel.stage_error.as_deref() {
                    super::super::toast::error(window, cx, error.to_owned());
                } else {
                    super::super::toast::post(
                        super::super::toast::Message::new(
                            NotificationType::Success,
                            t!(
                                "git.restored_from_revision",
                                revision = git::short(&revision)
                            ),
                        )
                        .detail(t!("git.restored_from_revision_detail", path = &target_path)),
                        window,
                        cx,
                    );
                }
                panel.refresh_changed_paths(vec![target_path], window, cx);
            });
        })
        .detach();
        cx.notify();
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "tests/review_sync_tests.rs"]
mod review_sync_tests;

use std::path::Path;

use gpui::{PromptButton, PromptLevel};
use gpui_component::{
    WindowExt as _,
    button::{ButtonCustomVariant, DropdownButton},
    input::{InputGroup, InputGroupAddon, InputGroupAddonAlignment, Textarea},
};

use super::*;
use crate::git::{FileAction, HistoryEdit, HistoryTip};

const COMMIT_ICON_SIZE: Pixels = px(14.);

pub(super) struct CommitAmend {
    tip: HistoryTip,
    pub(super) draft: SharedString,
}

pub(super) fn commit_message_editor(state: &Entity<TextareaState>, cx: &App) -> Textarea {
    Textarea::new(state)
        .aria_label(t!("git.commit_message"))
        .text_size(px(text_base_size(cx)))
        .line_height(relative(MESSAGE_LINE_HEIGHT))
}

impl GitPanel {
    pub(super) fn current_worktree(&self) -> bool {
        matches!(self.selection, Some(Selection::Worktree(_))) && !self.foreign_branch()
    }

    pub(super) fn writes_busy(&self, cx: &App) -> bool {
        self.staging
            || self.management_busy
            || self.worktree_save.is_some()
            || self
                .workspace
                .read_with(cx, |workspace, _| {
                    workspace.tree_busy || !workspace.git_edit.is_empty()
                })
                .unwrap_or(true)
    }

    pub(super) fn save_worktree_drafts(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        resume: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if self.editor.has_pending_projection(self) || self.worktree_save.is_some() {
            self.report_operation_error(
                anyhow::anyhow!(t!("git.history_edit_save_first")),
                window,
                cx,
            );
            return;
        }
        let prompt = window.prompt(
            PromptLevel::Info,
            &t!("git.worktree_save_title"),
            None,
            &[
                PromptButton::new(t!("git.worktree_save_continue")),
                PromptButton::new(t!("common.cancel")),
            ],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if prompt.await.ok() != Some(0) {
                return;
            }
            _ = this.update_in(cx, |panel, window, cx| {
                let Some(workspace) = panel.workspace.upgrade() else {
                    return;
                };
                let mut resume = Some(resume);
                panel.worktree_save =
                    Some(
                        cx.observe_in(&workspace, window, move |panel, workspace, window, cx| {
                            if !workspace.read(cx).saving.is_empty() {
                                return;
                            }
                            panel.worktree_save.take();
                            cx.notify();
                            if !panel.has_unsaved_worktree_changes(cx)
                                && let Some(resume) = resume.take()
                            {
                                resume(panel, window, cx);
                            }
                        }),
                    );
                workspace.update(cx, |workspace, cx| {
                    let paths: Vec<_> = workspace
                        .files
                        .iter()
                        .filter(|(_, file)| file.is_dirty() || file.unconfirmed_save.is_some())
                        .map(|(path, _)| path.clone())
                        .collect();
                    for path in paths {
                        if !workspace.files[&path].document.conflict {
                            workspace.start_save(path, false, window, cx);
                        }
                    }
                    cx.notify();
                });
                if workspace.read(cx).saving.is_empty() && panel.has_unsaved_worktree_changes(cx) {
                    panel.worktree_save.take();
                    panel.report_operation_error(
                        anyhow::anyhow!(t!("git.history_edit_save_first")),
                        window,
                        cx,
                    );
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn refresh_commit_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.backend.supports_git_operations() {
            return;
        }
        let backend = self.backend.clone();
        let work = cx.background_spawn(async move {
            backend.commit_state().map_err(|error| error.to_string())
        });
        self.commit.state_task = cx.spawn_in(window, async move |this, cx| {
            let state = work.await;
            _ = this.update_in(cx, |this, _, cx| {
                this.commit.state = Some(state);
                App::notify(cx, this.review_pane.entity_id());
            });
        });
    }

    pub(super) fn replay_worktree_history(
        &self,
        undo: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.current_worktree()
            && self.snapshot.is_none()
            && self.conflict.file.is_none()
            && !self.writes_busy(cx)
        {
            _ = self.workspace.update(cx, |workspace, cx| {
                workspace.replay_git_history(None, None, undo, window, cx)
            });
        }
    }

    fn commit_unavailable(&self, cx: &App, amend: bool) -> Option<Cow<'static, str>> {
        if !self.backend.supports_git_operations() {
            return Some(t!("git.upgrade_operations"));
        }
        if self.writes_busy(cx) {
            return Some(t!("git.git_busy"));
        }
        match &self.commit.state {
            None => return Some(t!("git.loading_changes")),
            Some(Err(error)) => return Some(error.clone().into()),
            Some(Ok(state)) if state.blocked => return Some(t!("git.commit_blocked")),
            Some(Ok(state)) if !amend && !state.ready => {
                return Some(t!("git.nothing_to_commit"));
            }
            Some(Ok(_)) => {}
        }
        None
    }

    fn commit_disabled_reason(&self, cx: &App) -> Option<Cow<'static, str>> {
        if self.history_preparing {
            return Some(t!("git.loading_changes"));
        }
        let amend = self.commit.amend.as_ref();
        if amend.is_some_and(|amend| self.editable_tip().as_ref() != Some(&amend.tip)) {
            return Some(t!("git.history_edit_stale"));
        }
        self.commit_unavailable(cx, amend.is_some()).or_else(|| {
            (!git::valid_message(&self.commit.message.read(cx).value()))
                .then(|| t!("git.commit_message_required"))
        })
    }

    pub(super) fn clear_commit_amend(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(amend) = self.commit.amend.take() {
            self.commit
                .message
                .update(cx, |input, cx| input.set_value(amend.draft, window, cx));
            cx.notify();
        }
    }

    fn toggle_commit_amend(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.current_worktree() || self.writes_busy(cx) || self.history_preparing {
            return;
        }
        if self.commit.amend.is_some() {
            self.clear_commit_amend(window, cx);
            return;
        }
        let (Some(tip), Some(Ok(expected))) = (self.editable_tip(), self.commit.state.clone())
        else {
            return;
        };
        self.cancel_ai_commit();
        self.history_preparing = true;
        let backend = self.backend.clone();
        let work = cx.background_spawn(async move {
            let message = backend.amend_message(&tip, &expected);
            (tip, message)
        });
        cx.spawn_in(window, async move |panel, cx| {
            let (tip, message) = work.await;
            _ = panel.update_in(cx, |panel, window, cx| {
                panel.history_preparing = false;
                cx.notify();
                if !panel.current_worktree()
                    || panel.writes_busy(cx)
                    || panel.editable_tip().as_ref() != Some(&tip)
                {
                    return;
                }
                match message {
                    Ok(message) => {
                        let draft = panel.commit.message.read(cx).value();
                        panel.commit.amend = Some(CommitAmend { tip, draft });
                        panel.commit.message.update(cx, |input, cx| {
                            input.set_value(message, window, cx);
                            input.focus_handle(cx).focus(window, cx);
                        });
                    }
                    Err(error) => panel.report_operation_error(error, window, cx),
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn commit_ai(&self, cx: &App) -> Option<crate::ai::Snapshot> {
        self.workspace
            .read_with(cx, |workspace, _| workspace.ai.snapshot(false))
            .ok()
            .flatten()
    }

    fn ai_disabled_reason(&self, cx: &App) -> Option<Cow<'static, str>> {
        self.commit_unavailable(cx, false).or_else(|| {
            if !self.backend.supports_ai_context() {
                Some(t!("ai.upgrade_helper"))
            } else if !self
                .commit
                .message
                .read(cx)
                .text()
                .chars()
                .all(char::is_whitespace)
            {
                Some(t!("ai.commit_requires_empty"))
            } else {
                None
            }
        })
    }

    pub(crate) fn ai_settings_changed(&mut self, cx: &mut Context<Self>) {
        self.cancel_ai_commit();
        self.editor.clear_hover(cx);
        App::notify(cx, self.review_pane.entity_id());
    }

    pub(super) fn cancel_ai_commit(&mut self) {
        self.commit.ai_pending = false;
        self.commit.ai_task = Task::ready(());
    }

    fn generate_commit_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.current_worktree()
            || self.commit.ai_pending
            || self.ai_disabled_reason(cx).is_some()
        {
            return;
        }
        let (Some(Ok(expected)), Some(snapshot)) = (self.commit.state.clone(), self.commit_ai(cx))
        else {
            return;
        };
        let revision = self.commit.message.read(cx).document_revision();
        let backend = self.backend.clone();
        let work = cx.background_spawn({
            let expected = expected.clone();
            let snapshot = snapshot.clone();
            async move { snapshot.commit_message(backend, expected).await }
        });
        self.commit.ai_pending = true;
        self.commit.ai_task = cx.spawn_in(window, async move |panel, cx| {
            let result = work.await;
            _ = panel.update_in(cx, |panel, window, cx| {
                panel.commit.ai_pending = false;
                if panel.current_worktree()
                    && snapshot.is_current()
                    && panel.commit.message.read(cx).document_revision() == revision
                {
                    match result {
                        Ok(message)
                            if panel
                                .commit
                                .state
                                .as_ref()
                                .and_then(|state| state.as_ref().ok())
                                == Some(&expected)
                                && !panel.writes_busy(cx) =>
                        {
                            panel
                                .commit
                                .message
                                .update(cx, |input, cx| input.set_value(message, window, cx));
                        }
                        Ok(_) => {}
                        Err(error) => super::super::toast::error(window, cx, error.to_string()),
                    }
                }
                App::notify(cx, panel.review_pane.entity_id());
            });
        });
        App::notify(cx, self.review_pane.entity_id());
    }

    fn reveal_commit_caret(&self, cx: &Context<Self>) -> impl IntoElement {
        let input = self.commit.message.clone();
        let last_caret = self.commit.caret.clone();
        let panel = cx.weak_entity();
        canvas(
            move |_, window, cx| {
                let state = input.read(cx);
                if !state.focus_handle(cx).is_focused(window) {
                    last_caret.set(None);
                    return;
                }
                let Some(geometry) = state.prepaint_caret_geometry() else {
                    return;
                };
                let caret = (state.document_revision(), state.cursor());
                if last_caret.replace(Some(caret)) == Some(caret) {
                    return;
                }
                let viewport = window.content_mask().bounds;
                let bounds = geometry.cursor_bounds();
                let scroll = geometry.scroll_offset().y;
                let delta = if bounds.top() + scroll < viewport.top() {
                    viewport.top() - bounds.top() - scroll
                } else if bounds.bottom() + scroll > viewport.bottom() {
                    viewport.bottom() - bounds.bottom() - scroll
                } else {
                    return;
                };
                let panel = panel.clone();
                window.defer(cx, move |window, cx| {
                    _ = panel.update(cx, |panel, cx| {
                        let state = panel.commit.message.read(cx);
                        if !state.focus_handle(cx).is_focused(window)
                            || (state.document_revision(), state.cursor()) != caret
                        {
                            return;
                        }
                        if panel.diff.read(cx).files().is_empty() {
                            let handle = &panel.empty_review_scroll;
                            let offset = handle.offset();
                            let y = (offset.y + delta).clamp(-handle.max_offset().y, px(0.));
                            if y != offset.y {
                                handle.set_offset(point(offset.x, y));
                                App::notify(cx, panel.review_pane.entity_id());
                            }
                        } else {
                            let right = panel.editor.modified_state().clone();
                            let y = (right.read(cx).scroll_offset().y + delta).min(px(0.));
                            let columns = [panel.editor.original_state().clone(), right];
                            for column in columns.into_iter().skip(usize::from(!panel.layout.split))
                            {
                                column.update(cx, |editor, cx| {
                                    let offset = editor.scroll_offset();
                                    if offset.y != y {
                                        editor.set_scroll_offset(point(offset.x, y), cx);
                                    }
                                });
                            }
                        }
                    });
                });
            },
            |_, (), _, _| {},
        )
        .absolute()
        .inset_0()
    }

    fn generate_commit_button(&self, cx: &Context<Self>) -> Button {
        let pending = self.commit.ai_pending;
        let reason = if pending {
            Some(t!("ai.generating_commit"))
        } else {
            self.ai_disabled_reason(cx)
        };
        let disabled = reason.is_some();
        let label = t!("ai.generate_commit");
        let icon_size = COMMIT_ICON_SIZE;
        action_button("git-generate-commit-message")
            .debug_selector(|| "git-generate-commit-message".into())
            .custom(ButtonCustomVariant::new(cx))
            .small()
            .aspect_ratio(1.)
            .p_0()
            .flex_shrink_0()
            .when(!disabled, |button| button.cursor_pointer())
            .accessibility_label(label.clone())
            .tooltip(reason.unwrap_or(label))
            .loading(pending)
            .disabled(disabled)
            .when_else(
                pending,
                |button| button.icon(IconName::Loader).icon_size(icon_size),
                |button| {
                    let [wand, gold, blue] = if cx.theme().mode.is_dark() {
                        [0xb596ff, 0xf5bd5d, 0x85aaff]
                    } else {
                        [0x7042d3, 0xa36512, 0x3166d3]
                    };
                    button.child(
                        div()
                            .relative()
                            .size(icon_size)
                            .when(disabled, |glyph| glyph.opacity(0.5))
                            .children(
                                [
                                    (include_bytes!("../icons/commit-wand.svg").as_slice(), wand),
                                    (
                                        include_bytes!("../icons/commit-wand-gold.svg").as_slice(),
                                        gold,
                                    ),
                                    (
                                        include_bytes!("../icons/commit-wand-blue.svg").as_slice(),
                                        blue,
                                    ),
                                ]
                                .map(|(data, color)| {
                                    svg()
                                        .absolute()
                                        .inset_0()
                                        .size_full()
                                        .data(data)
                                        .text_color(rgb(color))
                                }),
                            ),
                    )
                },
            )
            .on_click(cx.listener(|this, _, window, cx| this.generate_commit_message(window, cx)))
    }

    pub(super) fn commit_controls(&self, cx: &Context<Self>) -> impl IntoElement {
        let amend = self.commit.amend.is_some();
        let reason = self.commit_disabled_reason(cx);
        let label = if amend {
            t!("git.amend_commit")
        } else {
            t!("git.commit_action")
        };
        let commit_tooltip = reason.clone().unwrap_or_else(|| {
            super::super::shortcuts::hint(&label, "git.submit_commit", cx).into()
        });
        let commit = action_button("git-create-commit")
            .debug_selector(|| "git-create-commit".into())
            .secondary()
            .small()
            .flex_shrink_0()
            .icon(if amend {
                IconName::PencilLine
            } else {
                IconName::Check
            })
            .icon_size(if amend { px(12.) } else { COMMIT_ICON_SIZE })
            .label(label)
            .disabled(reason.is_some())
            .tooltip(commit_tooltip)
            .on_click(cx.listener(|this, _, window, cx| this.submit_commit(window, cx)));
        let commit = if self.backend.supports_history_edit() {
            let owner = cx.weak_entity();
            let amend_unavailable = self.history_preparing
                || if amend {
                    self.writes_busy(cx)
                } else {
                    self.editable_tip().is_none() || self.commit_unavailable(cx, true).is_some()
                };
            let stash_unavailable = self.writes_busy(cx)
                || !self.has_stashable_changes()
                || !self.backend.supports_tags_and_stash();
            let patch_supported = self.backend.supports_reflog_and_history_tools();
            let apply_patch_unavailable = self.writes_busy(cx) || !patch_supported;
            let copy_patch_unavailable = !patch_supported || !self.has_stashable_changes();
            let split = DropdownButton::new("git-commit-split")
                .button(commit)
                .dropdown_menu(move |menu, window, cx| {
                    let amend_owner = owner.clone();
                    let stash_owner = owner.clone();
                    let apply_owner = owner.clone();
                    let copy_patch_owner = owner.clone();
                    let export_patch_owner = owner.clone();
                    let menu = menu
                        .min_w(px(148.))
                        .check_side(gpui_component::Side::Right)
                        .item_with_check(
                            PopupMenuItem::new(t!("git.amend_commit"))
                                .icon(IconName::PencilLine)
                                .disabled(amend_unavailable)
                                .on_click(move |_, window, cx| {
                                    _ = amend_owner.update(cx, |panel, cx| {
                                        panel.toggle_commit_amend(window, cx)
                                    });
                                }),
                            amend,
                        )
                        .separator()
                        .item(
                            PopupMenuItem::new(t!("git.stash_changes_menu"))
                                .icon(IconName::Archive)
                                .disabled(stash_unavailable)
                                .on_click(move |_, window, cx| {
                                    _ = stash_owner.update(cx, |panel, cx| {
                                        panel.open_stash_create_dialog(window, cx);
                                    });
                                }),
                        );
                    let patch_items = vec![
                        PopupMenuItem::new(t!("git.copy_worktree_patch"))
                            .icon(IconName::Copy)
                            .disabled(copy_patch_unavailable)
                            .on_click(move |_, window, cx| {
                                _ = copy_patch_owner.update(cx, |panel, cx| {
                                    panel.copy_patch(
                                        git::PatchSource::Worktree { mode: Mode::All },
                                        window,
                                        cx,
                                    );
                                });
                            }),
                        PopupMenuItem::new(t!("git.export_patch_file"))
                            .icon(IconName::Download)
                            .disabled(copy_patch_unavailable)
                            .on_click(move |_, window, cx| {
                                _ = export_patch_owner.update(cx, |panel, cx| {
                                    panel.export_patch_file(
                                        git::PatchSource::Worktree { mode: Mode::All },
                                        "worktree.patch".to_owned(),
                                        window,
                                        cx,
                                    );
                                });
                            }),
                        PopupMenuItem::separator(),
                        PopupMenuItem::new(t!("git.apply_patch_menu"))
                            .icon(IconName::FileDiff)
                            .disabled(apply_patch_unavailable)
                            .on_click(move |_, window, cx| {
                                _ = apply_owner.update(cx, |panel, cx| {
                                    panel.open_apply_patch_dialog(window, cx);
                                });
                            }),
                    ];
                    append_submenu(
                        menu,
                        IconName::FileDiff,
                        t!("git.patch_menu"),
                        patch_items,
                        window,
                        cx,
                    )
                });
            div()
                .debug_selector(|| "git-commit-split".into())
                .flex_shrink_0()
                .child(split)
                .into_any_element()
        } else {
            commit.into_any_element()
        };
        div()
            .w_full()
            .debug_selector(|| "git-commit-message-entry".into())
            .key_context("GitCommitMessage")
            .capture_action(cx.listener(
                |this, _: &super::super::shortcuts::SubmitCommit, window, cx| {
                    cx.stop_propagation();
                    this.submit_commit(window, cx);
                },
            ))
            .child(
                InputGroup::new("git-commit-controls")
                    .small()
                    .w_full()
                    .readonly(self.staging || !self.backend.supports_git_operations())
                    .input(commit_message_editor(&self.commit.message, cx).min_h(px(32.)))
                    .addon(
                        InputGroupAddon::new("git-commit-submit")
                            .align(InputGroupAddonAlignment::BlockEnd)
                            .justify_end()
                            .pb_2()
                            .when_some(reason, |addon, reason| {
                                addon.child(
                                    div()
                                        .debug_selector(|| "git-commit-disabled-reason".into())
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .font_normal()
                                        .text_color(Palette::for_mode(cx.theme().mode).warning)
                                        .child(reason.replace(['\r', '\n'], " ")),
                                )
                            })
                            .when(self.commit_ai(cx).is_some(), |addon| {
                                addon.child(self.generate_commit_button(cx))
                            })
                            .child(commit),
                    ),
            )
            .child(self.reveal_commit_caret(cx))
    }

    fn submit_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.current_worktree() || self.commit_disabled_reason(cx).is_some() {
            return;
        }
        let Some(Ok(expected)) = self.commit.state.clone() else {
            return;
        };
        let message = self.commit.message.read(cx).value().to_string();
        if let Some(amend) = &self.commit.amend {
            self.start_history_edit(
                HistoryEdit::Amend(amend.tip.clone(), expected, message),
                window,
                cx,
            );
            return;
        }
        let backend = self.backend.clone();
        self.cancel_ai_commit();
        self.staging = true;
        self.stage_error = None;
        self.commit.state_task = Task::ready(());
        let branch = expected.branch().map(str::to_owned);
        let work = cx.background_spawn(async move {
            let result = backend.create_commit(expected, message);
            let commit = result
                .as_ref()
                .ok()
                .and_then(|oid| backend.commit(oid).ok());
            (result, commit)
        });
        self.stage_task = cx.spawn_in(window, async move |this, cx| {
            let (result, commit) = work.await;
            _ = this.update_in(cx, |panel, window, cx| {
                panel.staging = false;
                super::super::toast::post(
                    messages::commit_message(branch.as_deref(), &result, commit.as_ref()),
                    window,
                    cx,
                );
                match result {
                    Ok(_) => panel.commit.message.update(cx, |input, cx| {
                        input.set_value("", window, cx);
                    }),
                    Err(error) => panel.stage_error = Some(error.to_string()),
                }
                panel.refresh(window, cx);
                cx.notify();
            });
        });
        cx.notify();
    }

    pub(super) fn report_operation_error(
        &mut self,
        error: anyhow::Error,
        window: &mut Window,
        cx: &mut App,
    ) {
        let message = error.to_string();
        super::super::toast::error(window, cx, message.clone());
        self.stage_error = Some(message);
    }

    pub(super) fn prepare_worktree_restore(
        &mut self,
        path: String,
        targets: Vec<(String, git::WorktreeFile, bool)>,
        directory: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.writes_busy(cx)
            || !self.current_worktree()
            || !matches!(
                self.selection,
                Some(Selection::Worktree(Mode::All | Mode::Unstaged))
            )
            || !self.backend.supports_git_operations()
        {
            return;
        }
        let selection = self.selection.clone();
        let backend = self.backend.clone();
        let work = cx.background_spawn(async move {
            let paths = targets
                .iter()
                .map(|(path, _, _)| path.clone())
                .collect::<Vec<_>>();
            let versions = backend.file_versions(&paths);
            let mut edits = Vec::new();
            let mut hidden = 0;
            for ((path, status, is_hidden), version) in targets.into_iter().zip(versions) {
                let version = version
                    .filter(|version| version.status.as_ref() == Some(&status))
                    .ok_or_else(|| anyhow::anyhow!("{path}: {}", t!("git.worktree_changed")))?;
                if status.untracked || version.has_restorable_index_entry() {
                    hidden += usize::from(is_hidden);
                    edits.push(git::FileEdit {
                        path,
                        version,
                        action: FileAction::Restore,
                        block: None,
                    });
                }
            }
            anyhow::ensure!(!edits.is_empty(), t!("git.cannot_edit"));
            Ok::<_, anyhow::Error>((edits, directory.then_some(hidden)))
        });
        self.stage_task = cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            _ = this.update_in(cx, |this, window, cx| {
                if this.selection != selection || !this.current_worktree() || this.writes_busy(cx) {
                    return;
                }
                match result {
                    Ok((edits, hidden)) => {
                        this.confirm_restore_edits(path, edits, hidden, window, cx)
                    }
                    Err(error) => {
                        this.report_operation_error(error, window, cx);
                        cx.notify();
                    }
                }
            });
        });
    }

    fn confirm_restore_edits(
        &self,
        path: String,
        edits: Vec<git::FileEdit>,
        hidden: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let check = self.workspace.read_with(cx, |workspace, _| {
            edits.iter().try_for_each(|edit| {
                workspace.check_git_file(Path::new(&edit.path), FileAction::Restore)
            })
        });
        if let Ok(Err(error)) = check {
            super::super::toast::error(window, cx, error.to_string());
            return;
        }
        let untracked = edits
            .iter()
            .filter(|edit| {
                edit.version
                    .status
                    .as_ref()
                    .is_some_and(|status| status.untracked)
            })
            .map(|edit| edit.path.clone())
            .collect::<Vec<_>>();
        let discarding = !untracked.is_empty();
        let panel = cx.weak_entity();
        let selection = self.selection.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let panel = panel.clone();
            let selection = selection.clone();
            let title = if discarding {
                t!("git.discard_changes")
            } else if hidden.is_some() {
                t!("git.restore_directory_title")
            } else {
                t!("git.restore_file_title")
            };
            let count = edits.len();
            let detail = if discarding {
                t!("git.discard_untracked_detail")
            } else if hidden.is_some() {
                t!("git.restore_directory_detail", path = &path, count = count)
            } else {
                t!("git.restore_file_detail", path = &path)
            };
            let confirm_panel = panel.clone();
            let confirm_selection = selection.clone();
            let confirm_edits = edits.clone();
            let edits = edits.clone();
            dialog
                .centered()
                .width(px(440.))
                .title(title)
                .on_ok(move |_, window, cx| {
                    _ = confirm_panel.update(cx, |this, cx| {
                        if this.selection == confirm_selection {
                            this.edit_worktree_files(confirm_edits.clone(), window, cx);
                        }
                    });
                    true
                })
                .child(
                    div()
                        .debug_selector(|| format!("git-restore-count:{count}"))
                        .child(detail),
                )
                .when(discarding, |dialog| {
                    dialog.child(
                        v_flex()
                            .id("git-discard-untracked-files")
                            .max_h(px(224.))
                            .overflow_scroll()
                            .text_size(GIT_TEXT_SIZE)
                            .children(untracked.iter().map(|path| {
                                div()
                                    .debug_selector(|| format!("git-discard-untracked:{path}"))
                                    .whitespace_nowrap()
                                    .child(path.escape_debug().to_string())
                            })),
                    )
                })
                .when_some(hidden, |dialog, hidden| {
                    dialog.child(
                        div()
                            .debug_selector(|| format!("git-restore-hidden:{hidden}"))
                            .child(t!("git.restore_directory_hidden", count = hidden)),
                    )
                })
                .footer(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(crate::workspace::dialog_action_button(
                            action_button("git-cancel-file-restore")
                                .debug_selector(|| "git-cancel-file-restore".into())
                                .secondary()
                                .label_size(GIT_TEXT_SIZE)
                                .label(t!("common.cancel")),
                            false,
                            |window, cx| window.close_dialog(cx),
                        ))
                        .child(crate::workspace::dialog_action_button(
                            action_button("git-confirm-file-restore")
                                .debug_selector(|| "git-confirm-file-restore".into())
                                .danger()
                                .label_size(GIT_TEXT_SIZE)
                                .label(if discarding {
                                    t!("git.discard_changes")
                                } else {
                                    t!("git.restore")
                                }),
                            false,
                            move |window, cx| {
                                window.close_dialog(cx);
                                _ = panel.update(cx, |this, cx| {
                                    if this.selection == selection {
                                        this.edit_worktree_files(edits.clone(), window, cx);
                                    }
                                });
                            },
                        )),
                )
        });
    }
}

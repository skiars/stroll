use std::borrow::Cow;

use gpui_component::notification::NotificationType;
use rust_i18n::t;

use super::{branch_name, git};
use crate::{
    git::{
        Commit, HistoryAction, HistoryEdit, HistoryPlan, HistoryProgress, HistoryResolution,
        Integration, IntegrationOperation, PullDiverged, RewriteKind, RewriteRecord,
    },
    workspace::toast::Message,
};

fn preview(text: &str, limit: usize) -> String {
    let mut words = text.split_whitespace();
    let Some(first) = words.next() else {
        return String::new();
    };
    let mut chars = first
        .chars()
        .chain(words.flat_map(|word| std::iter::once(' ').chain(word.chars())))
        .filter(|ch| !ch.is_control());
    let mut preview: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        preview.pop();
        preview.truncate(preview.trim_end().len());
        preview.push('…');
    }
    preview
}

fn branch_preview(reference: &str) -> String {
    preview(branch_name(reference), 32)
}

pub(super) fn backup_restored(branch: &str, head: Option<&str>) -> Message {
    let branch = branch_preview(branch);
    let context = head.map_or_else(
        || branch.clone(),
        |head| format!("{branch} · {}", git::short(head)),
    );
    Message::new(NotificationType::Success, t!("git.message_backup_restored"))
        .detail(context)
        .center_only()
}

fn list_preview(items: impl Iterator<Item = String>, total: usize) -> String {
    const VISIBLE: usize = 2;
    let mut list = items.take(VISIBLE).collect::<Vec<_>>().join(", ");
    if total > VISIBLE {
        list.push_str(&format!(" +{}", total - VISIBLE));
    }
    list
}

fn commit_preview(commit: &Commit) -> String {
    let subject = preview(&commit.subject, 76);
    let body = preview(&commit.body, 76);
    [subject, body]
        .into_iter()
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn detail(context: String, extra: &str) -> String {
    if extra.is_empty() {
        context
    } else {
        format!("{context}\n{extra}")
    }
}

fn diagnostic(error: &anyhow::Error) -> Cow<'static, str> {
    let message = error.to_string();
    let known = [
        "git.git_busy",
        "git.worktree_changed",
        "git.commit_message_required",
        "git.commit_blocked",
        "git.nothing_to_commit",
        "git.history_edit_stale",
        "git.history_edit_blocked",
        "git.history_edit_resolve_first",
        "git.history_edit_save_first",
        "git.history_edit_cherry_pick_staged",
        "git.history_edit_cherry_pick_ineligible",
        "git.history_edit_cherry_pick_abort_staged",
        "git.history_backup_pending",
        "git.pull_upstream_changed",
        "git.fetch_failed",
        "git.start_failed",
        "git.upgrade_history_edit",
        "git.upgrade_branch_operations",
    ]
    .into_iter()
    .find(|key| message == t!(*key) || message == t!(*key, locale = "en"));
    if let Some(key) = known {
        return preview(&t!(key), 110).into();
    }

    // Copyable history should contain a diagnosis without exposing raw hook or remote output.
    let output = message.to_ascii_lowercase();
    if output.contains("authentication failed")
        || output.contains("could not read username")
        || output.contains("permission denied (publickey")
    {
        t!("git.message_auth_failed")
    } else if output.contains("failed to sign the data") || output.contains("gpg failed") {
        t!("git.message_signing_failed")
    } else if output.contains("could not resolve host") || output.contains("connection timed out") {
        t!("git.message_connection_failed")
    } else {
        Cow::Borrowed("")
    }
}

pub(super) fn commit_message(
    branch: Option<&str>,
    result: &anyhow::Result<String>,
    commit: Option<&Commit>,
) -> Message {
    let branch = branch.map_or_else(|| t!("git.message_detached").into_owned(), branch_preview);
    match result {
        Ok(oid) => Message::new(NotificationType::Success, t!("git.message_committed"))
            .detail(detail(
                format!("{branch} · {}", git::short(oid)),
                &commit.map(commit_preview).unwrap_or_default(),
            ))
            .center_only(),
        Err(error) => Message::new(NotificationType::Error, t!("git.message_commit_failed"))
            .detail(detail(branch, &diagnostic(error))),
    }
}

fn integrated_as(
    request: &Integration,
    head: &str,
    record: Option<&RewriteRecord>,
) -> IntegrationOperation {
    if record.is_some_and(|record| record.kind == RewriteKind::Rebase) {
        return IntegrationOperation::Rebase;
    }
    match request {
        Integration::Branch {
            oid, rebase: false, ..
        } if head != oid => IntegrationOperation::Merge,
        _ => IntegrationOperation::FastForward,
    }
}

fn integration_title(operation: IntegrationOperation) -> Cow<'static, str> {
    match operation {
        IntegrationOperation::FastForward => t!("git.message_fast_forwarded"),
        IntegrationOperation::Merge => t!("git.message_merged"),
        IntegrationOperation::Rebase => t!("git.history_rewrite_rebased"),
    }
}

fn plan_title(plan: &HistoryPlan) -> Cow<'static, str> {
    match plan.rewrite {
        Some(RewriteKind::Squash) => t!("git.history_rewrite_squashed"),
        Some(RewriteKind::Rebase) => t!("git.history_rewrite_rebased"),
        _ if plan
            .entries
            .iter()
            .any(|row| row.action == HistoryAction::Drop) =>
        {
            t!("git.message_dropped")
        }
        _ => t!("git.message_reworded"),
    }
}

fn plan_preview(plan: &HistoryPlan) -> String {
    let count = |action| {
        plan.entries
            .iter()
            .filter(|row| row.action == action)
            .count()
    };
    let reworded = count(HistoryAction::Reword);
    let squashed = count(HistoryAction::Squash) + count(HistoryAction::Fixup);
    let dropped = count(HistoryAction::Drop);
    if plan.rewrite == Some(RewriteKind::Squash) {
        let subject = plan
            .entries
            .first()
            .map_or("", |row| row.message.lines().next().unwrap_or(""));
        return detail(
            t!("git.message_squashed_count", count = squashed + 1).into_owned(),
            &preview(subject, 76),
        );
    }
    if plan.rewrite.is_none() {
        let affected = plan
            .entries
            .iter()
            .filter(|row| row.action != HistoryAction::Pick);
        return list_preview(
            affected.map(|row| git::short(&row.oid).to_owned()),
            reworded + dropped,
        );
    }
    let changes = [
        (plan.reordered, "git.message_reordered_count"),
        (reworded, "git.message_reworded_count"),
        (squashed, "git.message_folded_count"),
        (dropped, "git.message_dropped_count"),
    ];
    changes
        .into_iter()
        .filter(|(count, _)| *count != 0)
        .map(|(count, key)| t!(key, count = count))
        .collect::<Vec<_>>()
        .join(" · ")
}

pub(super) fn history_message(
    edit: &HistoryEdit,
    result: &anyhow::Result<(Option<String>, Option<RewriteRecord>)>,
    progress: Option<&HistoryProgress>,
    previous: Option<&HistoryProgress>,
    commit: Option<&Commit>,
) -> Option<Message> {
    let (tip, source, operation) = match edit {
        HistoryEdit::Integrate(tip, Integration::Pull { upstream, .. }) => {
            (tip, Some(branch_preview(upstream)), t!("git.message_pull"))
        }
        HistoryEdit::Integrate(
            tip,
            Integration::Branch {
                reference, rebase, ..
            },
        ) => {
            let operation = if *rebase {
                t!("git.message_rebase")
            } else {
                t!("git.message_merge")
            };
            (tip, Some(branch_preview(reference)), operation)
        }
        HistoryEdit::Rebase(plan) => (&plan.tip, None, t!("git.message_history_edit")),
        HistoryEdit::Amend(tip, ..) => (tip, None, t!("git.message_amend")),
        HistoryEdit::Fixup { tip, .. } => (tip, None, t!("git.message_fixup")),
        HistoryEdit::CherryPick(tip, _) => (tip, None, t!("git.message_cherry_pick")),
        HistoryEdit::Resume(_, HistoryResolution::Stage(_)) => return None,
        HistoryEdit::Resume(progress, _)
            if progress.is_integration() || progress.is_rebase() || progress.is_cherry_pick() =>
        {
            let source = progress
                .integration()
                .map(|(_, target)| git::short(target).to_owned());
            (progress.tip(), source, t!("git.message_history_edit"))
        }
        _ => return None,
    };
    let branch = branch_preview(&tip.branch);
    let destination =
        source.map_or_else(|| branch.clone(), |source| format!("{source} → {branch}"));
    let context = |head: Option<&str>| {
        let before = git::short(&tip.oid);
        match head.filter(|head| *head != tip.oid) {
            Some(head) => format!("{destination} · {before} → {}", git::short(head)),
            None => format!("{destination} · {before}"),
        }
    };

    let (head, record) = match result {
        Ok((head, record)) => (head.as_deref(), record.as_ref()),
        Err(error) if error.is::<PullDiverged>() => {
            return Some(
                Message::new(NotificationType::Warning, t!("git.message_pull_diverged"))
                    .detail(context(None))
                    .center_only(),
            );
        }
        Err(error) => {
            if let Some(next) = progress.filter(|next| next.tip() == tip) {
                if let Some(saved) = &next.saved
                    && (Some(next) != previous || matches!(edit, HistoryEdit::Resume(..)))
                {
                    let title = if saved.integration_updated {
                        t!("git.integration_backup_after_update")
                    } else if let Some(count) = saved.completed_cherry_picks {
                        t!("git.history_backup_cherry_pick_completed", count = count)
                    } else {
                        t!("git.message_backup_pending")
                    };
                    return Some(
                        Message::new(NotificationType::Warning, title)
                            .detail(if saved.completed_cherry_picks.is_some() {
                                detail(context(None), &t!("git.message_backup_pending"))
                            } else {
                                context(None)
                            })
                            .center_only(),
                    );
                }
                if !next.conflicts.is_empty() {
                    if previous.is_some_and(|old| {
                        next.tip() == old.tip()
                            && next.commit == old.commit
                            && next.conflicts == old.conflicts
                    }) {
                        return None;
                    }
                    let count = next.conflicts.len();
                    let paths =
                        list_preview(next.conflicts.iter().map(|path| preview(path, 32)), count);
                    let conflicts = t!("git.message_conflicts", count = count);
                    let stopped = next.commit.as_deref().map_or_else(String::new, |oid| {
                        t!("git.message_stopped_at", oid = git::short(oid)).into_owned()
                    });
                    return Some(
                        Message::new(NotificationType::Warning, next.paused_label())
                            .detail(detail(
                                detail(context(None), &stopped),
                                &format!("{conflicts} · {paths}"),
                            ))
                            .center_only(),
                    );
                }
            }
            return Some(
                Message::new(
                    NotificationType::Error,
                    t!("git.message_failed", operation = operation),
                )
                .detail(detail(context(None), &diagnostic(error))),
            );
        }
    };

    let (title, extra) = match edit {
        HistoryEdit::Integrate(_, request) => {
            let head = head?;
            let title = if head == tip.oid {
                t!("git.message_up_to_date")
            } else {
                integration_title(integrated_as(request, head, record))
            };
            (title, String::new())
        }
        HistoryEdit::Rebase(plan) => (plan_title(plan), plan_preview(plan)),
        HistoryEdit::Amend(..) => (
            t!("git.history_rewrite_amended"),
            commit.map(commit_preview).unwrap_or_default(),
        ),
        HistoryEdit::Fixup { .. } => (
            t!("git.history_rewrite_fixed_up"),
            commit.map(commit_preview).unwrap_or_default(),
        ),
        HistoryEdit::CherryPick(_, targets) => (
            t!("git.history_rewrite_cherry_picked"),
            cherry_pick_preview(targets),
        ),
        HistoryEdit::Resume(progress, resolution) => match resolution {
            HistoryResolution::Continue | HistoryResolution::Skip => {
                if let Some((operation, _)) = progress.integration() {
                    (integration_title(operation), String::new())
                } else if progress.is_cherry_pick() {
                    (
                        t!("git.history_rewrite_cherry_picked"),
                        cherry_pick_preview(progress.cherry_pick_targets()),
                    )
                } else if record.is_some_and(|record| record.kind == RewriteKind::Squash) {
                    (t!("git.history_rewrite_squashed"), String::new())
                } else if record.is_some_and(|record| record.kind == RewriteKind::Fixup) {
                    (t!("git.history_rewrite_fixed_up"), String::new())
                } else {
                    (t!("git.history_rewrite_rebased"), String::new())
                }
            }
            HistoryResolution::Abort => (t!("git.message_aborted"), String::new()),
            HistoryResolution::RestoreSaved => (t!("git.message_backup_restored"), String::new()),
            HistoryResolution::KeepBackup => (t!("git.history_backup_retained"), String::new()),
            HistoryResolution::Stage(_) => return None,
        },
        _ => return None,
    };
    let message =
        Message::new(NotificationType::Success, title).detail(detail(context(head), &extra));
    Some(if record.is_some() {
        message
    } else {
        message.center_only()
    })
}

fn cherry_pick_preview(targets: &[String]) -> String {
    let commits = list_preview(
        targets.iter().map(|oid| git::short(oid).to_owned()),
        targets.len(),
    );
    t!("git.message_picked_from", commits = commits).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn diagnostics_keep_recognized_reasons_without_copying_command_output() {
        let error = anyhow::anyhow!(
            "fatal: Authentication failed for 'https://user:secret@example.invalid/repo'"
        );
        assert_eq!(diagnostic(&error), t!("git.message_auth_failed"));
        let error = anyhow::anyhow!("custom hook output with sensitive information");
        assert!(diagnostic(&error).is_empty());
        let error = anyhow::anyhow!(t!("git.worktree_changed", locale = "en"));
        assert_eq!(diagnostic(&error), t!("git.worktree_changed"));
    }
}

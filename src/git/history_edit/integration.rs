use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use rust_i18n::t;
use serde::{Deserialize, Serialize};

use super::super::{branch_tracking, management::resolve_start};
use super::{
    HistoryTip, Operation, Owner, RewriteKind, backup, capture_repository, check_published_range,
    check_tip, command, object_id, range_count, read, ready, rewrite_paths, text,
    with_saved_changes,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum Integration {
    Pull {
        remote: String,
        upstream: String,
        rebase: bool,
    },
    Branch {
        reference: String,
        oid: String,
        rebase: bool,
    },
}

#[derive(Debug)]
pub(crate) struct PullDiverged;

impl std::fmt::Display for PullDiverged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&t!("git.pull_diverged"))
    }
}

impl std::error::Error for PullDiverged {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum IntegrationOperation {
    FastForward,
    Merge,
    Rebase,
}

fn ancestor(root: &Path, from: &str, to: &str) -> Result<bool> {
    let status = command(root, ["merge-base", "--is-ancestor", from, to]).status()?;
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!(t!("git.history_edit_stale")),
    }
}

fn changed_paths(root: &Path, from: &str, to: &str) -> Result<Vec<u8>> {
    read(
        root,
        ["diff", "--no-renames", "--name-only", "-z", from, to, "--"],
    )
}

fn merge(root: &Path, reference: &str, target: &str, mode: &str) -> Result<()> {
    let label = reference
        .strip_prefix("refs/heads/")
        .or_else(|| reference.strip_prefix("refs/remotes/"))
        .unwrap_or(reference);
    capture_repository(command(
        root,
        [
            "merge",
            mode,
            "--no-squash",
            "--commit",
            "--no-autostash",
            "--no-overwrite-ignore",
            "--no-edit",
            "-m",
            &format!("Merge branch '{label}'"),
            "--",
            target,
        ],
    ))?;
    Ok(())
}

pub(super) fn integrate(
    root: &Path,
    tip: HistoryTip,
    request: Integration,
    confirmed: bool,
) -> Result<()> {
    ready(root, &tip)?;
    let mut fork_point = None;
    let (reference, target, rebase, ff_only) = match request {
        Integration::Branch {
            reference,
            oid,
            rebase,
        } => {
            ensure!(
                (reference.starts_with("refs/heads/") || reference.starts_with("refs/remotes/"))
                    && object_id(&oid)
                    && resolve_start(root, &reference)? == oid,
                t!("git.history_edit_stale")
            );
            (reference, oid, rebase, false)
        }
        Integration::Pull {
            remote,
            upstream,
            rebase,
        } => {
            let tracking = branch_tracking(root, &tip.branch)?
                .filter(|tracking| {
                    tracking.remote == remote && remote != "." && tracking.reference == upstream
                })
                .context(t!("git.pull_upstream_changed"))?;
            if rebase {
                // Pull checks the old upstream reflog before fetching a possibly rewritten ref.
                fork_point = read(root, ["merge-base", "--fork-point", &upstream, &tip.oid])
                    .ok()
                    .map(|value| text(&value).trim_end().to_owned())
                    .filter(|oid| object_id(oid));
            }
            ensure!(
                tracking.target.starts_with("refs/heads/"),
                t!("git.pull_upstream_changed")
            );
            read(
                root,
                [
                    "fetch",
                    "--no-recurse-submodules",
                    "--",
                    &remote,
                    &tracking.target,
                ],
            )
            .map_err(|_| anyhow::anyhow!(t!("git.fetch_failed")))?;
            ready(root, &tip)?;
            ensure!(
                branch_tracking(root, &tip.branch)?.is_some_and(|now| {
                    now.remote == remote
                        && now.reference == upstream
                        && now.target == tracking.target
                }),
                t!("git.pull_upstream_changed")
            );
            let target = resolve_start(root, &upstream)?;
            (upstream, target, rebase, !rebase)
        }
    };
    let can_ff = ancestor(root, &tip.oid, &target)?;
    // A previous upstream tip outside the new history is the boundary for replaying local commits.
    let upstream = match fork_point {
        Some(fork) if !can_ff && !ancestor(root, &fork, &target)? => fork,
        _ => target.clone(),
    };
    if (target == upstream && ancestor(root, &target, &tip.oid)?) || target == tip.oid {
        return Ok(());
    }
    if ff_only && !can_ff {
        return Err(PullDiverged.into());
    }

    let mut touched = changed_paths(root, &tip.oid, &target)?;
    if can_ff {
        if !backup::overlaps_local_changes(root, &touched)? {
            check_tip(root, &tip)?;
            return merge(root, &reference, &target, "--ff-only");
        }
        let owner = Owner {
            tip,
            operation: Operation::Integrate(IntegrationOperation::FastForward, target.clone()),
            rewrite: None,
        };
        return with_saved_changes(root, &owner, &touched, |_| {
            merge(root, &reference, &target, "--ff-only")
        });
    }
    if !rebase {
        let owner = Owner {
            tip,
            operation: Operation::Integrate(IntegrationOperation::Merge, target.clone()),
            rewrite: None,
        };
        return with_saved_changes(root, &owner, &touched, |_| {
            merge(root, &reference, &target, "--ff")
        });
    }

    let count = range_count(root, &tip.oid, Some(&upstream), false)?;
    check_published_range(root, &tip.oid, Some(&upstream), count, confirmed)?;
    let commits = text(&read(
        root,
        ["rev-list", &format!("{upstream}..{}", tip.oid), "--"],
    )?);
    touched.extend(rewrite_paths(root, commits.lines())?);
    backup::check_ignored_paths(root, &touched)?;
    let owner = Owner {
        tip,
        operation: Operation::Integrate(IntegrationOperation::Rebase, target.clone()),
        rewrite: Some(RewriteKind::Rebase),
    };
    with_saved_changes(root, &owner, &touched, |_| {
        let mut git = command(
            root,
            [
                "rebase",
                "--merge",
                "--no-autosquash",
                "--no-autostash",
                "--no-update-refs",
                "--no-rebase-merges",
                "--no-fork-point",
                "--onto",
                &target,
                &upstream,
            ],
        );
        git.env("GIT_EDITOR", ":").env("GIT_SEQUENCE_EDITOR", ":");
        capture_repository(git).map(|_| ())
    })
}

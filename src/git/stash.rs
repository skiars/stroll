use std::path::Path;

use anyhow::{Result, bail, ensure};
use rust_i18n::t;
use serde::{Deserialize, Serialize};

use super::{
    capture_repository, command, command_without_literal_pathspecs, management::resolve_start,
    object_id, operations::OperationLock, read, text, worktree_status,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StashEntry {
    pub index: usize,
    pub selector: String,
    pub oid: String,
    pub short: String,
    pub branch: Option<String>,
    pub message: String,
    pub timestamp: i64,
    pub parent_oid: String,
    pub untracked_oid: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct StashSaveRequest {
    pub message: Option<String>,
    pub include_untracked: bool,
    pub keep_index: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct StashApplyResult {
    pub conflicts: bool,
}

fn stash_selector(selector: &str) -> Result<()> {
    let valid = selector
        .strip_prefix("stash@{")
        .and_then(|rest| rest.strip_suffix('}'))
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()));
    ensure!(valid, t!("git.invalid_stash_selector"));
    Ok(())
}

fn parse_stash_index(selector: &str, fallback: usize) -> usize {
    selector
        .strip_prefix("stash@{")
        .and_then(|rest| rest.strip_suffix('}'))
        .and_then(|digits| digits.parse().ok())
        .unwrap_or(fallback)
}

fn parse_stash_gs(gs: &str) -> (Option<String>, String) {
    if let Some(rest) = gs.strip_prefix("WIP on ")
        && let Some((branch, message)) = rest.split_once(": ")
    {
        let branch = (branch != "(no branch)").then(|| branch.to_owned());
        let message = if message.is_empty() {
            gs.to_owned()
        } else {
            format!("WIP: {message}")
        };
        return (branch, message);
    }
    if let Some(rest) = gs.strip_prefix("On ")
        && let Some((branch, message)) = rest.split_once(": ")
    {
        let branch = (branch != "(no branch)").then(|| branch.to_owned());
        let message = if message.is_empty() {
            gs.to_owned()
        } else {
            message.to_owned()
        };
        return (branch, message);
    }
    (None, gs.to_owned())
}

pub(crate) fn stash_list(root: &Path) -> Result<Vec<StashEntry>> {
    let exists = command(root, ["rev-parse", "--verify", "--quiet", "refs/stash"]).output()?;
    if !exists.status.success() {
        if exists.status.code() == Some(1) {
            return Ok(Vec::new());
        }
        let detail = String::from_utf8_lossy(&exists.stderr).trim().to_owned();
        bail!("{}", detail);
    }
    let output = read(
        root,
        [
            "log",
            "-g",
            "--no-notes",
            "--encoding=UTF-8",
            "-z",
            "--format=%gd%x00%H%x00%h%x00%P%x00%ct%x00%gs",
            "refs/stash",
            "--",
        ],
    )?;
    let mut fields = output.split(|&byte| byte == 0);
    let mut entries = Vec::new();
    while let Some(selector_bytes) = fields.next() {
        if selector_bytes.is_empty() {
            continue;
        }
        let (
            Some(oid_bytes),
            Some(short_bytes),
            Some(parents_bytes),
            Some(ts_bytes),
            Some(gs_bytes),
        ) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        )
        else {
            break;
        };
        let selector = text(selector_bytes);
        let oid = text(oid_bytes);
        if !object_id(&oid) {
            continue;
        }
        let short = text(short_bytes);
        let parents_raw = text(parents_bytes);
        let mut parents = parents_raw.split_ascii_whitespace();
        let Some(parent_oid) = parents.next().filter(|id| object_id(id)).map(str::to_owned) else {
            continue;
        };
        let _index_oid = parents.next();
        let untracked_oid = parents.next().filter(|id| object_id(id)).map(str::to_owned);
        let timestamp = text(ts_bytes).parse::<i64>().unwrap_or(0);
        let (branch, message) = parse_stash_gs(&text(gs_bytes));
        let index = parse_stash_index(&selector, entries.len());
        entries.push(StashEntry {
            index,
            selector,
            oid,
            short,
            branch,
            message,
            timestamp,
            parent_oid,
            untracked_oid,
        });
    }
    Ok(entries)
}

pub(crate) fn stash_save(root: &Path, request: StashSaveRequest) -> Result<()> {
    let _lock = OperationLock::acquire(root)?;
    ensure!(
        !super::commit_state(root)?.blocked,
        t!("git.history_edit_blocked")
    );
    ensure!(
        super::history_edit_progress(root).is_none(),
        t!("git.history_backup_pending")
    );
    let status = worktree_status(root)?;
    let has_changes = status
        .values()
        .any(|file| file.staged || file.unstaged || (request.include_untracked && file.untracked));
    ensure!(has_changes, t!("git.stash_nothing_to_save"));

    let mut args = vec!["stash", "push"];
    if request.include_untracked {
        args.push("--include-untracked");
    }
    if request.keep_index {
        args.push("--keep-index");
    }
    let message = request
        .message
        .as_deref()
        .map(str::trim)
        .filter(|message| !message.is_empty());
    if let Some(message) = message {
        ensure!(!message.contains('\0'), t!("git.invalid_stash_message"));
        args.push("-m");
        args.push(message);
    }
    capture_repository(command_without_literal_pathspecs(root, args))?;
    Ok(())
}

pub(crate) fn stash_apply(
    root: &Path,
    selector: &str,
    oid: &str,
    pop: bool,
) -> Result<StashApplyResult> {
    let _lock = OperationLock::acquire(root)?;
    ensure!(
        !super::commit_state(root)?.blocked,
        t!("git.history_edit_blocked")
    );
    stash_selector(selector)?;
    ensure!(object_id(oid), t!("git.invalid_commit_id"));
    ensure!(
        resolve_start(root, selector).ok().as_deref() == Some(oid),
        t!("git.management_changed")
    );
    let output = command_without_literal_pathspecs(root, ["stash", "apply", selector]).output()?;
    if !output.status.success() {
        if worktree_status(root)?.values().any(|file| file.conflict) {
            return Ok(StashApplyResult { conflicts: true });
        }
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let message = if stderr.is_empty() {
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        } else {
            stderr
        };
        bail!("{}", message);
    }
    if pop {
        capture_repository(command_without_literal_pathspecs(
            root,
            ["stash", "drop", selector],
        ))?;
    }
    Ok(StashApplyResult { conflicts: false })
}

pub(crate) fn stash_drop(root: &Path, selector: &str, oid: &str) -> Result<()> {
    let _lock = OperationLock::acquire(root)?;
    stash_selector(selector)?;
    ensure!(object_id(oid), t!("git.invalid_commit_id"));
    ensure!(
        resolve_start(root, selector).ok().as_deref() == Some(oid),
        t!("git.management_changed")
    );
    capture_repository(command_without_literal_pathspecs(
        root,
        ["stash", "drop", selector],
    ))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn git(root: &Path, args: &[&str]) -> Result<()> {
        read(root, args).map(|_| ())
    }

    fn fixture() -> Result<tempfile::TempDir> {
        let repo = tempfile::tempdir_in(std::env::temp_dir().canonicalize()?)?;
        let root = repo.path();
        git(root, &["init", "-q", "-b", "main"])?;
        git(root, &["config", "user.name", "Test"])?;
        git(root, &["config", "user.email", "test@example.invalid"])?;
        git(root, &["config", "commit.gpgSign", "false"])?;
        fs::write(root.join("tracked.txt"), "base\n")?;
        git(root, &["add", "tracked.txt"])?;
        git(root, &["commit", "-qm", "initial"])?;
        Ok(repo)
    }

    #[test]
    fn stash_save_list_apply_pop_and_drop() -> Result<()> {
        let repo = fixture()?;
        let root = repo.path();
        assert!(stash_list(root)?.is_empty());

        // Nothing to save when clean.
        assert!(
            stash_save(
                root,
                StashSaveRequest {
                    message: None,
                    include_untracked: false,
                    keep_index: false,
                },
            )
            .is_err()
        );

        // Save with untracked and custom message.
        fs::write(root.join("tracked.txt"), "changed\n")?;
        fs::write(root.join("extra.txt"), "untracked\n")?;
        stash_save(
            root,
            StashSaveRequest {
                message: Some("save both".into()),
                include_untracked: true,
                keep_index: false,
            },
        )?;
        assert_eq!(fs::read_to_string(root.join("tracked.txt"))?, "base\n");
        assert!(!root.join("extra.txt").exists());

        let entries = stash_list(root)?;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].selector, "stash@{0}");
        assert_eq!(entries[0].branch.as_deref(), Some("main"));
        assert_eq!(entries[0].message, "save both");
        assert!(entries[0].untracked_oid.is_some());

        // Save with keep_index keeps staged change in index.
        fs::write(root.join("tracked.txt"), "staged\n")?;
        git(root, &["add", "tracked.txt"])?;
        stash_save(
            root,
            StashSaveRequest {
                message: None,
                include_untracked: false,
                keep_index: true,
            },
        )?;
        let entries = stash_list(root)?;
        assert_eq!(entries.len(), 2);
        assert_eq!(fs::read_to_string(root.join("tracked.txt"))?, "staged\n");
        git(root, &["reset", "--hard", "-q", "HEAD"])?;

        // Drop stash@{0}.
        stash_drop(root, &entries[0].selector, &entries[0].oid)?;
        let entries = stash_list(root)?;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].message, "save both");

        // Apply (without pop) keeps stash.
        let applied = stash_apply(root, &entries[0].selector, &entries[0].oid, false)?;
        assert!(!applied.conflicts);
        assert_eq!(fs::read_to_string(root.join("tracked.txt"))?, "changed\n");
        assert_eq!(fs::read_to_string(root.join("extra.txt"))?, "untracked\n");
        assert_eq!(stash_list(root)?.len(), 1);

        // Reset & pop removes stash.
        git(root, &["reset", "--hard", "-q", "HEAD"])?;
        fs::remove_file(root.join("extra.txt"))?;
        let popped = stash_apply(root, &entries[0].selector, &entries[0].oid, true)?;
        assert!(!popped.conflicts);
        assert!(stash_list(root)?.is_empty());
        assert_eq!(fs::read_to_string(root.join("tracked.txt"))?, "changed\n");
        assert_eq!(fs::read_to_string(root.join("extra.txt"))?, "untracked\n");
        Ok(())
    }

    #[test]
    fn stash_pop_with_conflicts_keeps_stash() -> Result<()> {
        let repo = fixture()?;
        let root = repo.path();
        fs::write(root.join("tracked.txt"), "stash line\n")?;
        stash_save(
            root,
            StashSaveRequest {
                message: Some("conflict test".into()),
                include_untracked: false,
                keep_index: false,
            },
        )?;
        fs::write(root.join("tracked.txt"), "main line\n")?;
        git(root, &["add", "tracked.txt"])?;
        git(root, &["commit", "-qm", "diverge"])?;

        let entries = stash_list(root)?;
        assert_eq!(entries.len(), 1);
        let result = stash_apply(root, &entries[0].selector, &entries[0].oid, true)?;
        assert!(result.conflicts);
        // Stash must NOT be dropped on conflict even when pop == true.
        assert_eq!(stash_list(root)?.len(), 1);
        assert!(worktree_status(root)?["tracked.txt"].conflict);
        Ok(())
    }

    #[test]
    fn rejects_invalid_stash_selector_and_stale_oid() -> Result<()> {
        let repo = fixture()?;
        let root = repo.path();
        fs::write(root.join("tracked.txt"), "changed\n")?;
        stash_save(
            root,
            StashSaveRequest {
                message: Some("one".into()),
                include_untracked: false,
                keep_index: false,
            },
        )?;
        let entries = stash_list(root)?;
        assert!(stash_selector("--all").is_err());
        assert!(stash_selector("stash@{abc}").is_err());
        assert!(stash_drop(root, "--all", &entries[0].oid).is_err());
        assert!(stash_drop(root, "stash@{0}", &"0".repeat(40)).is_err());
        Ok(())
    }
}

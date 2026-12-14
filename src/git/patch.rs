use std::{io::Write as _, path::Path};

use anyhow::{Result, ensure};
use rust_i18n::t;
use serde::{Deserialize, Serialize};

use super::{
    Mode, capture, capture_output, capture_repository, command, commit_state, head, is_empty_tree,
    object_id, operations::OperationLock,
};

const PATCH_LIMIT: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum PatchSource {
    Commit(String),
    CommitRange {
        base: Option<String>,
        newest: String,
    },
    Worktree {
        mode: Mode,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PatchFilePreview {
    pub path: String,
    pub added: Option<usize>,
    pub deleted: Option<usize>,
    pub binary: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PatchApplyPreview {
    pub files: Vec<PatchFilePreview>,
    pub clean: bool,
    pub error: Option<String>,
}

pub(crate) fn export_patch(root: &Path, source: &PatchSource) -> Result<String> {
    let bytes = match source {
        PatchSource::Commit(oid) => {
            ensure!(object_id(oid), t!("git.invalid_commit_id"));
            let (bytes, truncated) = capture(
                command(
                    root,
                    ["format-patch", "-1", "--stdout", "--no-signature", oid],
                ),
                PATCH_LIMIT,
                false,
            )?;
            ensure!(!truncated, t!("git.patch_size_limit"));
            bytes
        }
        PatchSource::CommitRange { base, newest } => {
            ensure!(object_id(newest), t!("git.invalid_commit_id"));
            let base = base.as_deref().filter(|oid| !is_empty_tree(oid));
            if let Some(base) = base {
                ensure!(object_id(base), t!("git.invalid_commit_id"));
            }
            let mut args = vec![
                "format-patch".to_owned(),
                "--stdout".into(),
                "--no-signature".into(),
            ];
            if let Some(base) = base {
                args.push(format!("{base}..{newest}"));
            } else {
                args.push("--root".into());
                args.push(newest.clone());
            }
            let (bytes, truncated) = capture(command(root, &args), PATCH_LIMIT, false)?;
            ensure!(!truncated, t!("git.patch_size_limit"));
            bytes
        }
        PatchSource::Worktree { mode } => match mode {
            Mode::Staged => {
                let (bytes, truncated) = capture(
                    command(
                        root,
                        [
                            "diff",
                            "--cached",
                            "--binary",
                            "--no-ext-diff",
                            "--no-color",
                            "--",
                        ],
                    ),
                    PATCH_LIMIT,
                    false,
                )?;
                ensure!(!truncated, t!("git.patch_size_limit"));
                bytes
            }
            Mode::Unstaged => {
                let (bytes, truncated) = capture(
                    command(
                        root,
                        ["diff", "--binary", "--no-ext-diff", "--no-color", "--"],
                    ),
                    PATCH_LIMIT,
                    false,
                )?;
                ensure!(!truncated, t!("git.patch_size_limit"));
                bytes
            }
            Mode::All => {
                if head(root)?.is_some() {
                    let (bytes, truncated) = capture(
                        command(
                            root,
                            [
                                "diff",
                                "HEAD",
                                "--binary",
                                "--no-ext-diff",
                                "--no-color",
                                "--",
                            ],
                        ),
                        PATCH_LIMIT,
                        false,
                    )?;
                    ensure!(!truncated, t!("git.patch_size_limit"));
                    bytes
                } else {
                    let (mut staged, truncated_staged) = capture(
                        command(
                            root,
                            [
                                "diff",
                                "--cached",
                                "--binary",
                                "--no-ext-diff",
                                "--no-color",
                                "--",
                            ],
                        ),
                        PATCH_LIMIT,
                        false,
                    )?;
                    ensure!(!truncated_staged, t!("git.patch_size_limit"));
                    let remaining = PATCH_LIMIT - staged.len();
                    let (unstaged, truncated_unstaged) = capture(
                        command(
                            root,
                            ["diff", "--binary", "--no-ext-diff", "--no-color", "--"],
                        ),
                        remaining,
                        false,
                    )?;
                    ensure!(!truncated_unstaged, t!("git.patch_size_limit"));
                    staged.extend_from_slice(&unstaged);
                    staged
                }
            }
        },
    };
    ensure!(!bytes.is_empty(), t!("git.patch_empty"));
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn write_temp_patch(patch: &str) -> Result<tempfile::NamedTempFile> {
    ensure!(!patch.trim().is_empty(), t!("git.patch_empty"));
    ensure!(patch.len() <= PATCH_LIMIT, t!("git.patch_size_limit"));
    let mut file = tempfile::NamedTempFile::new()?;
    file.write_all(patch.as_bytes())?;
    file.flush()?;
    Ok(file)
}

fn parse_numstat(bytes: &[u8]) -> Result<Vec<PatchFilePreview>> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    let mut records = bytes
        .strip_suffix(&[0])
        .unwrap_or(bytes)
        .split(|&byte| byte == 0);
    while let Some(record) = records.next() {
        if record.is_empty() {
            continue;
        }
        let line = std::str::from_utf8(record)?;
        let mut parts = line.splitn(3, '\t');
        let added = parts.next().unwrap_or("-");
        let deleted = parts.next().unwrap_or("-");
        let path_part = parts.next().unwrap_or("");
        let path = if path_part.is_empty() {
            let _old = records.next();
            let new = records.next().unwrap_or_default();
            String::from_utf8_lossy(new).into_owned()
        } else {
            path_part.to_owned()
        };
        let binary = added == "-" && deleted == "-";
        files.push(PatchFilePreview {
            path,
            added: (!binary).then(|| added.parse().ok()).flatten(),
            deleted: (!binary).then(|| deleted.parse().ok()).flatten(),
            binary,
        });
    }
    Ok(files)
}

pub(crate) fn preview_apply_patch(
    root: &Path,
    patch: &str,
    three_way: bool,
) -> Result<PatchApplyPreview> {
    let temp = write_temp_patch(patch)?;
    let path = temp.path();

    let mut numstat_cmd = command(root, ["apply", "--numstat", "-z"]);
    numstat_cmd.arg(path);
    let (numstat_bytes, truncated, numstat_status, numstat_err) =
        capture_output(&mut numstat_cmd, PATCH_LIMIT)?;
    ensure!(!truncated, t!("git.patch_size_limit"));
    if !numstat_status.success() {
        let error = String::from_utf8_lossy(&numstat_err).trim().to_owned();
        return Ok(PatchApplyPreview {
            files: Vec::new(),
            clean: false,
            error: Some(if error.is_empty() {
                t!("git.patch_invalid").into_owned()
            } else {
                error
            }),
        });
    }
    let files = parse_numstat(&numstat_bytes)?;

    let mut check_cmd = command(root, ["apply", "--check"]);
    if three_way {
        check_cmd.arg("--3way");
    }
    check_cmd.arg(path);
    let (_, _, check_status, check_err) = capture_output(&mut check_cmd, 64 * 1024)?;
    let error = String::from_utf8_lossy(&check_err).trim().to_owned();
    let has_3way_conflict = three_way && error.contains("with conflicts");
    if check_status.success() && !has_3way_conflict {
        Ok(PatchApplyPreview {
            files,
            clean: true,
            error: None,
        })
    } else {
        Ok(PatchApplyPreview {
            files,
            clean: false,
            error: Some(if error.is_empty() {
                t!("git.patch_check_failed").into_owned()
            } else {
                error
            }),
        })
    }
}

pub(crate) fn apply_patch(root: &Path, patch: &str, three_way: bool) -> Result<()> {
    let _lock = OperationLock::acquire(root)?;
    ensure!(!commit_state(root)?.blocked, t!("git.history_edit_blocked"));
    let temp = write_temp_patch(patch)?;
    let mut cmd = command(root, ["apply"]);
    if three_way {
        cmd.arg("--3way");
    }
    cmd.arg("--whitespace=nowarn").arg(temp.path());
    capture_repository(cmd)?;
    Ok(())
}

#[cfg(all(test, feature = "desktop"))]
mod tests {
    use std::fs;

    use super::*;

    fn fixture() -> Result<tempfile::TempDir> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        super::super::read(root, ["init", "-q", "-b", "main"])?;
        super::super::read(root, ["config", "user.name", "Patch Test"])?;
        super::super::read(root, ["config", "user.email", "patch@example.invalid"])?;
        super::super::read(root, ["config", "commit.gpgsign", "false"])?;
        super::super::read(root, ["config", "core.autocrlf", "false"])?;
        Ok(temp)
    }

    fn rev(root: &Path) -> Result<String> {
        Ok(
            super::super::text(&super::super::read(root, ["rev-parse", "HEAD"])?)
                .trim()
                .to_owned(),
        )
    }

    #[test]
    fn export_preview_and_apply_patch_cover_commits_ranges_worktree_and_three_way() -> Result<()> {
        let repo = fixture()?;
        let root = repo.path();

        fs::write(root.join("a.txt"), "line1\nline2\nline3\nline4\nline5\n")?;
        super::super::read(root, ["add", "a.txt"])?;
        super::super::read(root, ["commit", "-qm", "Initial commit"])?;
        let first = rev(root)?;

        fs::write(
            root.join("a.txt"),
            "line1 updated\nline2\nline3\nline4\nline5\n",
        )?;
        super::super::read(root, ["add", "a.txt"])?;
        super::super::read(root, ["commit", "-qm", "Second commit"])?;
        let second = rev(root)?;

        fs::write(root.join("b.txt"), "brand new\n")?;
        super::super::read(root, ["add", "b.txt"])?;
        super::super::read(root, ["commit", "-qm", "Third commit"])?;
        let third = rev(root)?;

        let single_patch = export_patch(root, &PatchSource::Commit(second.clone()))?;
        assert!(single_patch.contains("Subject: [PATCH] Second commit"));
        assert!(single_patch.contains("line1 updated"));

        let range_patch = export_patch(
            root,
            &PatchSource::CommitRange {
                base: Some(first.clone()),
                newest: third.clone(),
            },
        )?;
        assert!(range_patch.contains("Second commit"));
        assert!(range_patch.contains("Third commit"));

        let root_range_patch = export_patch(
            root,
            &PatchSource::CommitRange {
                base: None,
                newest: second.clone(),
            },
        )?;
        assert!(root_range_patch.contains("Initial commit"));
        assert!(root_range_patch.contains("Second commit"));

        // Worktree export across Staged, Unstaged, All.
        fs::write(
            root.join("a.txt"),
            "line1 staged\nline2\nline3\nline4\nline5\n",
        )?;
        super::super::read(root, ["add", "a.txt"])?;
        fs::write(root.join("b.txt"), "brand new unstaged\n")?;

        let staged_patch = export_patch(root, &PatchSource::Worktree { mode: Mode::Staged })?;
        assert!(staged_patch.contains("line1 staged"));
        assert!(!staged_patch.contains("brand new unstaged"));

        let unstaged_patch = export_patch(
            root,
            &PatchSource::Worktree {
                mode: Mode::Unstaged,
            },
        )?;
        assert!(!unstaged_patch.contains("line1 staged"));
        assert!(unstaged_patch.contains("brand new unstaged"));

        let all_patch = export_patch(root, &PatchSource::Worktree { mode: Mode::All })?;
        assert!(all_patch.contains("line1 staged"));
        assert!(all_patch.contains("brand new unstaged"));

        // Reset worktree cleanly and apply exported commit patch onto first commit.
        super::super::read(root, ["reset", "--hard", &first])?;
        let preview = preview_apply_patch(root, &single_patch, false)?;
        assert!(preview.clean);
        assert!(preview.error.is_none());
        assert_eq!(preview.files.len(), 1);
        assert_eq!(preview.files[0].path, "a.txt");
        assert_eq!(preview.files[0].added, Some(1));
        assert_eq!(preview.files[0].deleted, Some(1));

        apply_patch(root, &single_patch, false)?;
        assert_eq!(
            fs::read_to_string(root.join("a.txt"))?,
            "line1 updated\nline2\nline3\nline4\nline5\n"
        );

        // Divergent edit inside hunk context on line3: plain check fails, --3way merges cleanly!
        super::super::read(root, ["reset", "--hard", &first])?;
        fs::write(
            root.join("a.txt"),
            "line1\nline2\nline3 divergent\nline4\nline5\n",
        )?;
        super::super::read(root, ["add", "a.txt"])?;
        super::super::read(root, ["commit", "-qm", "Divergent line3"])?;

        let non_clean = preview_apply_patch(root, &single_patch, false)?;
        assert!(!non_clean.clean);
        assert!(non_clean.error.is_some());

        let three_way_preview = preview_apply_patch(root, &single_patch, true)?;
        assert!(three_way_preview.clean, "{:?}", three_way_preview.error);
        apply_patch(root, &single_patch, true)?;
        assert_eq!(
            fs::read_to_string(root.join("a.txt"))?,
            "line1 updated\nline2\nline3 divergent\nline4\nline5\n"
        );

        // Conflicting edit on line1: --3way preview detects conflict cleanly.
        super::super::read(root, ["reset", "--hard", &first])?;
        fs::write(
            root.join("a.txt"),
            "line1 conflict\nline2\nline3\nline4\nline5\n",
        )?;
        super::super::read(root, ["add", "a.txt"])?;
        super::super::read(root, ["commit", "-qm", "Conflicting line1"])?;
        let conflict_preview = preview_apply_patch(root, &single_patch, true)?;
        assert!(!conflict_preview.clean);
        assert!(conflict_preview.error.is_some());
        Ok(())
    }
}

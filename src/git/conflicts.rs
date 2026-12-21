use std::{
    collections::BTreeSet,
    fs,
    io::{Seek as _, Write as _},
    path::Path,
};

use anyhow::{Result, bail, ensure};
use rust_i18n::t;
use serde::{Deserialize, Serialize};

use super::{
    ConflictKind, FileVersion, HistoryResolution, OperationLock, RepoState, capture_commit,
    capture_repository, command, file_version, read, repo::git_dir, short,
    worktree_edit::validate_path,
};

const CONFLICT_BLOB_LIMIT: usize = 4 * 1024 * 1024;
const CONFLICT_MARKER_LIMIT: usize = 16 * 1024 * 1024;
const BINARY_PROBE_LIMIT: usize = 8 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ConflictCommitInfo {
    pub oid: String,
    pub short: String,
    pub subject: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum ConflictOperationKind {
    Merge {
        incoming: Option<String>,
        message: String,
    },
    Rebase {
        onto: Option<String>,
        head_name: Option<String>,
        step: Option<(usize, usize)>,
        commit: Option<ConflictCommitInfo>,
    },
    CherryPick {
        commit: Option<ConflictCommitInfo>,
        step: Option<(usize, usize)>,
    },
    Revert {
        commit: Option<ConflictCommitInfo>,
        step: Option<(usize, usize)>,
    },
    Unmerged,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ConflictedFileEntry {
    pub path: String,
    pub kind: ConflictKind,
    pub binary: bool,
    pub submodule: bool,
    pub ours_mode: String,
    pub theirs_mode: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ConflictSession {
    pub operation: Option<ConflictOperationKind>,
    pub owned_by_stroll: bool,
    pub unresolved: Vec<ConflictedFileEntry>,
    pub resolved: Vec<String>,
    pub ours_label: String,
    pub theirs_label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StageBlob {
    pub oid: String,
    pub mode: String,
    pub text: Option<String>,
    pub binary: bool,
    pub submodule_commit: Option<ConflictCommitInfo>,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ConflictFileData {
    pub path: String,
    pub kind: ConflictKind,
    pub version: FileVersion,
    pub base: Option<StageBlob>,
    pub ours: Option<StageBlob>,
    pub theirs: Option<StageBlob>,
    pub disk_text: Option<String>,
    pub disk_binary: bool,
    pub disk_truncated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum ConflictFileResolution {
    WriteAndStage,
    DeleteAndStage,
    CheckoutOursAndStage,
    CheckoutTheirsAndStage,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum ConflictOperationAction {
    Continue { message: Option<String> },
    Skip,
    Abort,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StageEntry {
    mode: String,
    oid: String,
    stage: u8,
}

/// Parse all stage entries for `path` from `IndexSnapshot::record(path)`.
///
/// `IndexSnapshot` concatenates multiple stages for the same path without NUL separators,
/// whereas its fallback `git ls-files --stage -z -- <path>` preserves NUL separators.
fn parse_stage_entries(bytes: &[u8], path: &str) -> Vec<StageEntry> {
    let mut entries = Vec::new();
    let path_bytes = path.as_bytes();
    let mut rest = bytes;
    while !rest.is_empty() {
        while rest.first() == Some(&0) {
            rest = &rest[1..];
        }
        if rest.is_empty() {
            break;
        }
        let Some(tab) = rest.iter().position(|&b| b == b'\t') else {
            break;
        };
        let header = &rest[..tab];
        let after_tab = &rest[tab + 1..];
        if !after_tab.starts_with(path_bytes) {
            break;
        }
        if let Ok(header_str) = std::str::from_utf8(header) {
            let mut parts = header_str.split(' ');
            if let (Some(mode), Some(oid), Some(stage_str)) =
                (parts.next(), parts.next(), parts.next())
                && parts.next().is_none()
                && let Ok(stage) = stage_str.parse::<u8>()
            {
                entries.push(StageEntry {
                    mode: mode.to_owned(),
                    oid: oid.to_owned(),
                    stage,
                });
            }
        }
        rest = &after_tab[path_bytes.len()..];
    }
    entries
}

fn read_trimmed(path: impl AsRef<Path>) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn read_usize(path: impl AsRef<Path>) -> Option<usize> {
    read_trimmed(path)?.parse().ok()
}

fn is_hex_prefix(value: &str) -> bool {
    value.len() >= 4 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn read_commit_info(root: &Path, rev: &str) -> Option<ConflictCommitInfo> {
    let rev = rev.trim();
    if !is_hex_prefix(rev) {
        return None;
    }
    let output = read(root, ["log", "-1", "--format=%H%x00%h%x00%s", rev, "--"]).ok()?;
    let raw = std::str::from_utf8(&output)
        .ok()?
        .trim_end_matches(['\r', '\n']);
    let mut parts = raw.splitn(3, '\0');
    let oid = parts.next()?.to_owned();
    let short_oid = parts.next()?.to_owned();
    let subject = parts.next().unwrap_or_default().to_owned();
    Some(ConflictCommitInfo {
        oid,
        short: short_oid,
        subject,
    })
}

fn ref_name_at(root: &Path, oid: &str) -> Option<String> {
    if !is_hex_prefix(oid) {
        return None;
    }
    let output = read(
        root,
        [
            "for-each-ref",
            "--points-at",
            oid,
            "--format=%(refname)",
            "refs/heads",
            "refs/remotes",
            "refs/tags",
        ],
    )
    .ok()?;
    let text = std::str::from_utf8(&output).ok()?;
    let mut remote = None;
    let mut tag = None;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some(name) = line.strip_prefix("refs/heads/") {
            return Some(name.to_owned());
        }
        if remote.is_none()
            && let Some(name) = line.strip_prefix("refs/remotes/")
        {
            remote = Some(name.to_owned());
        }
        if tag.is_none()
            && let Some(name) = line.strip_prefix("refs/tags/")
        {
            tag = Some(name.to_owned());
        }
    }
    remote.or(tag)
}

fn resolve_ref_or_short(root: &Path, oid: &str) -> String {
    ref_name_at(root, oid).unwrap_or_else(|| short(oid).to_owned())
}

fn current_branch_label(state: &RepoState, git: &Path) -> Result<String> {
    if let Some(head_ref) = read_trimmed(git.join("HEAD")) {
        if let Some(branch) = head_ref.strip_prefix("ref: refs/heads/") {
            return Ok(branch.to_owned());
        }
        if let Some(reference) = head_ref.strip_prefix("ref: ") {
            return Ok(reference.to_owned());
        }
    }
    Ok(state
        .head()?
        .map_or_else(|| "HEAD".to_owned(), |oid| short(&oid).to_owned()))
}

fn parse_merge_incoming(root: &Path, merge_head: Option<&str>, message: &str) -> Option<String> {
    if let Some(first_line) = message.lines().next()
        && first_line.starts_with("Merge ")
        && let Some(start) = first_line.find('\'')
        && let Some(end_rel) = first_line[start + 1..].find('\'')
    {
        let label = first_line[start + 1..start + 1 + end_rel].trim();
        if !label.is_empty() {
            return Some(label.to_owned());
        }
    }
    merge_head.map(|oid| resolve_ref_or_short(root, oid))
}

fn first_sequencer_todo_action(git: &Path) -> Option<(&'static str, Option<String>)> {
    let todo = fs::read_to_string(git.join("sequencer/todo")).ok()?;
    for line in todo.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_ascii_whitespace();
        let action = parts.next()?;
        let oid = parts.next().map(str::to_owned);
        return match action {
            "pick" | "p" => Some(("pick", oid)),
            "revert" => Some(("revert", oid)),
            _ => None,
        };
    }
    None
}

fn sequencer_step(git: &Path, progress: Option<&super::HistoryProgress>) -> Option<(usize, usize)> {
    let total = progress.and_then(|p| p.cherry_pick_sequence_len())?;
    let todo = fs::read_to_string(git.join("sequencer/todo")).ok()?;
    let remaining = todo
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .count();
    if remaining == 0 || total == 0 {
        return None;
    }
    let current = total.saturating_sub(remaining).saturating_add(1).min(total);
    Some((current, total))
}

fn detect_operation(
    state: &RepoState,
    git: &Path,
    progress: Option<&super::HistoryProgress>,
) -> Result<Option<(ConflictOperationKind, String, String)>> {
    let root = state.root();

    // 1. Rebase (rebase-merge or rebase-apply)
    let rebase_merge = git.join("rebase-merge").is_dir();
    let rebase_apply = git.join("rebase-apply").is_dir()
        && (git.join("rebase-apply/rebasing").exists()
            || git.join("rebase-apply/head-name").exists());
    if rebase_merge || rebase_apply {
        let dir = if rebase_merge {
            git.join("rebase-merge")
        } else {
            git.join("rebase-apply")
        };
        let onto_raw = read_trimmed(dir.join("onto"));
        let head_name_raw = read_trimmed(dir.join("head-name"));
        let head_name =
            head_name_raw.map(|name| name.strip_prefix("refs/heads/").unwrap_or(&name).to_owned());
        let step = if rebase_merge {
            read_usize(dir.join("msgnum"))
                .zip(read_usize(dir.join("end")))
                .filter(|&(_, end)| end > 0)
        } else {
            read_usize(dir.join("next"))
                .zip(read_usize(dir.join("last")))
                .filter(|&(_, last)| last > 0)
        };
        let commit_oid = read_trimmed(git.join("REBASE_HEAD")).or_else(|| {
            if rebase_merge {
                read_trimmed(dir.join("stopped-sha"))
            } else {
                read_trimmed(dir.join("original-commit"))
            }
        });
        let commit = commit_oid
            .as_deref()
            .and_then(|oid| read_commit_info(root, oid));
        let onto = onto_raw
            .as_deref()
            .map(|oid| resolve_ref_or_short(root, oid));
        let ours_label = onto.as_ref().map_or_else(
            || "Target (HEAD)".to_owned(),
            |target| format!("{target} (Target)"),
        );
        let theirs_label = match &commit {
            Some(info) if !info.subject.is_empty() => format!("{}: {}", info.short, info.subject),
            Some(info) => info.short.clone(),
            None => "Replaying commit".to_owned(),
        };
        return Ok(Some((
            ConflictOperationKind::Rebase {
                onto,
                head_name,
                step,
                commit,
            },
            ours_label,
            theirs_label,
        )));
    }

    // 2. Merge
    if git.join("MERGE_HEAD").exists() {
        let merge_head = read_trimmed(git.join("MERGE_HEAD"))
            .and_then(|content| content.lines().next().map(|l| l.trim().to_owned()));
        let message = fs::read_to_string(git.join("MERGE_MSG"))
            .ok()
            .map(|text| text.trim_end_matches(['\r', '\n']).to_owned())
            .unwrap_or_default();
        let incoming = parse_merge_incoming(root, merge_head.as_deref(), &message);
        let ours_label = current_branch_label(state, git)?;
        let theirs_label = incoming.clone().unwrap_or_else(|| "Incoming".to_owned());
        return Ok(Some((
            ConflictOperationKind::Merge { incoming, message },
            ours_label,
            theirs_label,
        )));
    }

    // 3. Cherry-pick
    if git.join("CHERRY_PICK_HEAD").exists() {
        let oid = read_trimmed(git.join("CHERRY_PICK_HEAD"));
        let commit = oid.as_deref().and_then(|oid| read_commit_info(root, oid));
        let step = sequencer_step(git, progress);
        let ours_label = current_branch_label(state, git)?;
        let theirs_label = match &commit {
            Some(info) if !info.subject.is_empty() => format!("{}: {}", info.short, info.subject),
            Some(info) => info.short.clone(),
            None => "Cherry-picked commit".to_owned(),
        };
        return Ok(Some((
            ConflictOperationKind::CherryPick { commit, step },
            ours_label,
            theirs_label,
        )));
    }

    // 4. Revert
    if git.join("REVERT_HEAD").exists() {
        let oid = read_trimmed(git.join("REVERT_HEAD"));
        let commit = oid.as_deref().and_then(|oid| read_commit_info(root, oid));
        let ours_label = current_branch_label(state, git)?;
        let theirs_label = match &commit {
            Some(info) if !info.subject.is_empty() => {
                format!("Revert {}: {}", info.short, info.subject)
            }
            Some(info) => format!("Revert {}", info.short),
            None => "Reverted commit".to_owned(),
        };
        return Ok(Some((
            ConflictOperationKind::Revert { commit, step: None },
            ours_label,
            theirs_label,
        )));
    }

    // 5. Sequencer without CHERRY_PICK_HEAD / REVERT_HEAD (e.g. stopped before applying pick)
    if let Some((action, todo_oid)) = first_sequencer_todo_action(git) {
        let commit = todo_oid
            .as_deref()
            .and_then(|oid| read_commit_info(root, oid));
        let ours_label = current_branch_label(state, git)?;
        if action == "revert" {
            let theirs_label = match &commit {
                Some(info) if !info.subject.is_empty() => {
                    format!("Revert {}: {}", info.short, info.subject)
                }
                Some(info) => format!("Revert {}", info.short),
                None => "Reverted commit".to_owned(),
            };
            return Ok(Some((
                ConflictOperationKind::Revert { commit, step: None },
                ours_label,
                theirs_label,
            )));
        }
        let step = sequencer_step(git, progress);
        let theirs_label = match &commit {
            Some(info) if !info.subject.is_empty() => format!("{}: {}", info.short, info.subject),
            Some(info) => info.short.clone(),
            None => "Cherry-picked commit".to_owned(),
        };
        return Ok(Some((
            ConflictOperationKind::CherryPick { commit, step },
            ours_label,
            theirs_label,
        )));
    }

    Ok(None)
}

fn is_binary_bytes(bytes: &[u8]) -> bool {
    if memchr::memchr(0, &bytes[..bytes.len().min(8000)]).is_some() {
        return true;
    }
    matches!(std::str::from_utf8(bytes), Err(error) if error.error_len().is_some())
}

fn decode_bytes(mut bytes: Vec<u8>, truncated: bool) -> (Option<String>, bool) {
    if bytes.contains(&0) {
        return (None, true);
    }
    if truncated
        && let Err(error) = std::str::from_utf8(&bytes)
        && error.error_len().is_none()
    {
        bytes.truncate(error.valid_up_to());
    }
    match String::from_utf8(bytes) {
        Ok(text) => (Some(text), false),
        Err(_) => (None, true),
    }
}

fn probe_entry_binary(state: &RepoState, path: &str, entries: &[StageEntry]) -> bool {
    for stage in [2u8, 3, 1] {
        if let Some(entry) = entries.iter().find(|entry| entry.stage == stage)
            && entry.mode != "160000"
            && let Ok(Some((bytes, _))) = state.blob(&entry.oid, BINARY_PROBE_LIMIT)
            && is_binary_bytes(&bytes)
        {
            return true;
        }
    }
    if let Ok(meta) = fs::symlink_metadata(state.root().join(path))
        && meta.is_file()
        && let Ok(Some((bytes, _))) = state.read_disk(path, BINARY_PROBE_LIMIT)
    {
        return is_binary_bytes(&bytes);
    }
    false
}

fn infer_conflict_kind(entries: &[StageEntry]) -> ConflictKind {
    let has_1 = entries.iter().any(|e| e.stage == 1);
    let has_2 = entries.iter().any(|e| e.stage == 2);
    let has_3 = entries.iter().any(|e| e.stage == 3);
    match (has_1, has_2, has_3) {
        (true, true, true) => ConflictKind::BothModified,
        (false, true, true) => ConflictKind::BothAdded,
        (true, false, false) => ConflictKind::BothDeleted,
        (true, false, true) => ConflictKind::DeletedByUs,
        (true, true, false) => ConflictKind::DeletedByThem,
        (false, true, false) => ConflictKind::AddedByUs,
        (false, false, true) => ConflictKind::AddedByThem,
        _ => ConflictKind::BothModified,
    }
}

/// Inspect the current repository for any active conflict session (Stroll-owned or external).
///
/// Returns `Ok(None)` when there are neither unresolved conflicts nor a paused Git operation.
pub(crate) fn conflict_session(state: &RepoState) -> Result<Option<ConflictSession>> {
    let root = state.root();
    let git = git_dir(root);
    // Only treat Stroll's history-edit state as an active paused operation when it is
    // actively waiting on a Git step (`saved.is_none()`), not when showing a post-completion backup banner.
    let progress = super::history_edit_progress(root).filter(|p| p.saved.is_none());
    let owned_by_stroll = progress.is_some();

    let detected = detect_operation(state, &git, progress.as_ref())?;
    let status = state.status()?;
    let index = state.index()?;

    let mut unresolved = Vec::new();
    let mut unresolved_paths = BTreeSet::new();
    for (path, wf) in status.iter() {
        if !wf.conflict {
            continue;
        }
        unresolved_paths.insert(path.clone());
        let record = index.record(path)?;
        let entries = parse_stage_entries(&record, path);
        let kind = wf
            .conflict_kind
            .unwrap_or_else(|| infer_conflict_kind(&entries));
        let ours_mode = entries
            .iter()
            .find(|e| e.stage == 2)
            .map(|e| e.mode.clone())
            .unwrap_or_default();
        let theirs_mode = entries
            .iter()
            .find(|e| e.stage == 3)
            .map(|e| e.mode.clone())
            .unwrap_or_default();
        let submodule = ours_mode == "160000"
            || theirs_mode == "160000"
            || entries.iter().any(|e| e.stage == 1 && e.mode == "160000");
        let binary = !submodule && probe_entry_binary(state, path, &entries);
        unresolved.push(ConflictedFileEntry {
            path: path.clone(),
            kind,
            binary,
            submodule,
            ours_mode,
            theirs_mode,
        });
    }

    if detected.is_none() && unresolved.is_empty() {
        return Ok(None);
    }

    let (operation, ours_label, theirs_label) = match detected {
        Some((op, ours, theirs)) => (Some(op), ours, theirs),
        None => (
            Some(ConflictOperationKind::Unmerged),
            current_branch_label(state, &git)?,
            "Incoming".to_owned(),
        ),
    };

    let base = match state.head()? {
        Some(head_oid) => head_oid,
        None => state.empty_tree()?.to_owned(),
    };
    let cached = read(root, ["diff", "--cached", "--name-only", "-z", &base, "--"])?;
    let mut resolved = Vec::new();
    for raw in cached.split(|&b| b == 0).filter(|part| !part.is_empty()) {
        if let Ok(path) = std::str::from_utf8(raw)
            && !unresolved_paths.contains(path)
        {
            resolved.push(path.to_owned());
        }
    }

    Ok(Some(ConflictSession {
        operation,
        owned_by_stroll,
        unresolved,
        resolved,
        ours_label,
        theirs_label,
    }))
}

fn build_stage_blob(state: &RepoState, path: &str, entry: &StageEntry) -> Result<StageBlob> {
    if entry.mode == "160000" {
        let submodule_path = state.root().join(path);
        let submodule_commit = submodule_path
            .exists()
            .then(|| read_commit_info(&submodule_path, &entry.oid))
            .flatten();
        return Ok(StageBlob {
            oid: entry.oid.clone(),
            mode: entry.mode.clone(),
            text: None,
            binary: false,
            submodule_commit,
            truncated: false,
        });
    }
    let Some((bytes, truncated)) = state.blob(&entry.oid, CONFLICT_BLOB_LIMIT)? else {
        return Ok(StageBlob {
            oid: entry.oid.clone(),
            mode: entry.mode.clone(),
            text: None,
            binary: false,
            submodule_commit: None,
            truncated: false,
        });
    };
    let (text, binary) = decode_bytes(bytes, truncated);
    Ok(StageBlob {
        oid: entry.oid.clone(),
        mode: entry.mode.clone(),
        text,
        binary,
        submodule_commit: None,
        truncated,
    })
}

/// Load stage 1/2/3 blobs and current disk contents for a conflicted file.
pub(crate) fn conflict_file_data(state: &RepoState, path: &str) -> Result<ConflictFileData> {
    validate_path(path)?;
    let version = file_version(state, path)?;
    let record = state.index()?.record(path)?;
    let entries = parse_stage_entries(&record, path);

    let kind = version
        .status
        .as_ref()
        .and_then(|status| status.conflict_kind)
        .unwrap_or_else(|| infer_conflict_kind(&entries));

    let base = entries
        .iter()
        .find(|e| e.stage == 1)
        .map(|e| build_stage_blob(state, path, e))
        .transpose()?;
    let ours = entries
        .iter()
        .find(|e| e.stage == 2)
        .map(|e| build_stage_blob(state, path, e))
        .transpose()?;
    let theirs = entries
        .iter()
        .find(|e| e.stage == 3)
        .map(|e| build_stage_blob(state, path, e))
        .transpose()?;

    let is_submodule = [&base, &ours, &theirs]
        .into_iter()
        .flatten()
        .any(|blob| blob.mode == "160000");

    let (disk_text, disk_binary, disk_truncated) = if is_submodule {
        (None, false, false)
    } else {
        match fs::symlink_metadata(state.root().join(path)) {
            Ok(meta) if meta.is_file() || meta.is_symlink() => {
                if let Some((bytes, truncated)) = state.read_disk(path, CONFLICT_BLOB_LIMIT)? {
                    let (text, binary) = decode_bytes(bytes, truncated);
                    (text, binary, truncated)
                } else {
                    (None, false, false)
                }
            }
            _ => (None, false, false),
        }
    };

    Ok(ConflictFileData {
        path: path.to_owned(),
        kind,
        version,
        base,
        ours,
        theirs,
        disk_text,
        disk_binary,
        disk_truncated,
    })
}

fn has_conflict_markers(bytes: &[u8]) -> bool {
    if is_binary_bytes(bytes) {
        return false;
    }
    bytes.split(|&b| b == b'\n').any(|line| {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        line == b"<<<<<<<"
            || line.starts_with(b"<<<<<<< ")
            || line == b">>>>>>>"
            || line.starts_with(b">>>>>>> ")
    })
}

/// Resolve and stage a conflicted file after verifying its version matches `expected`.
pub(crate) fn resolve_conflict_file(
    root: &Path,
    path: &str,
    expected: &FileVersion,
    resolution: ConflictFileResolution,
) -> Result<()> {
    validate_path(path)?;
    let _lock = OperationLock::acquire(root)?;
    let state = RepoState::oneshot(root);
    let current = file_version(&state, path)?;
    ensure!(current == *expected, t!("git.worktree_changed"));
    ensure!(
        current.status.as_ref().is_some_and(|s| s.conflict),
        t!("git.worktree_changed")
    );

    let record = state.index()?.record(path)?;
    let entries = parse_stage_entries(&record, path);

    match resolution {
        ConflictFileResolution::WriteAndStage => {
            let Some((bytes, _)) = state.read_disk(path, CONFLICT_MARKER_LIMIT)? else {
                bail!(t!("git.file_removed"));
            };
            ensure!(
                !has_conflict_markers(&bytes),
                "Unresolved conflict markers remain in {path}"
            );
            capture_repository(command(root, ["add", "--", path]))?;
        }
        ConflictFileResolution::DeleteAndStage => {
            capture_repository(command(root, ["rm", "-f", "--", path]))?;
        }
        ConflictFileResolution::CheckoutOursAndStage
        | ConflictFileResolution::CheckoutTheirsAndStage => {
            let (target_stage, checkout_flag) = match resolution {
                ConflictFileResolution::CheckoutOursAndStage => (2u8, "--ours"),
                ConflictFileResolution::CheckoutTheirsAndStage => (3u8, "--theirs"),
                _ => unreachable!(),
            };
            match entries.iter().find(|entry| entry.stage == target_stage) {
                None => {
                    capture_repository(command(root, ["rm", "-f", "--", path]))?;
                }
                Some(entry) if entry.mode == "160000" => {
                    let cacheinfo = format!("160000,{},{}", entry.oid, path);
                    capture_repository(command(root, ["update-index", "--cacheinfo", &cacheinfo]))?;
                    let submodule_dir = root.join(path);
                    if submodule_dir.join(".git").exists() {
                        let _ =
                            command(&submodule_dir, ["checkout", "--quiet", &entry.oid]).output();
                    }
                }
                Some(_) => {
                    capture_repository(command(root, ["checkout", checkout_flag, "--", path]))?;
                    capture_repository(command(root, ["add", "--", path]))?;
                }
            }
        }
    }

    super::session_for(root).invalidate();
    Ok(())
}

/// Continue, skip, or abort the active conflict operation (Stroll-owned or external).
pub(crate) fn run_conflict_operation(root: &Path, action: ConflictOperationAction) -> Result<()> {
    let _lock = OperationLock::acquire(root)?;
    let had_unmerged = !read(root, ["ls-files", "--unmerged", "-z"])?.is_empty();
    let result = run_conflict_operation_unlocked(root, &action, had_unmerged);
    super::session_for(root).invalidate();
    result
}

fn run_conflict_operation_unlocked(
    root: &Path,
    action: &ConflictOperationAction,
    had_unmerged: bool,
) -> Result<()> {
    if let Some(progress) = super::history_edit_progress(root).filter(|p| p.saved.is_none()) {
        let (resolution, merge_message) = match action {
            ConflictOperationAction::Continue { message } => {
                (HistoryResolution::Continue, message.as_deref())
            }
            ConflictOperationAction::Skip => (HistoryResolution::Skip, None),
            ConflictOperationAction::Abort => (HistoryResolution::Abort, None),
        };
        let result = super::history_edit::run_history_resolution_unlocked(
            root,
            &progress,
            resolution,
            merge_message,
        );
        return settle_next_conflict(root, action, had_unmerged, true, result);
    }

    let state = RepoState::oneshot(root);
    let git = git_dir(root);
    let Some((operation, _, _)) = detect_operation(&state, &git, None)? else {
        bail!("No active merge, rebase, cherry-pick, or revert operation");
    };

    match (operation, action) {
        (ConflictOperationKind::Merge { .. }, ConflictOperationAction::Continue { message }) => {
            ensure!(!had_unmerged, t!("git.history_edit_resolve_first"));
            if let Some(message) = message {
                ensure!(
                    super::valid_message(message),
                    t!("git.commit_message_required")
                );
                let mut input = tempfile::tempfile()?;
                input.write_all(message.as_bytes())?;
                input.rewind()?;
                let mut git = command(root, ["commit", "--file=-"]);
                git.env("GIT_EDITOR", ":").stdin(input);
                capture_commit(git)
            } else {
                let mut git = command(root, ["merge", "--continue"]);
                git.env("GIT_EDITOR", ":");
                capture_commit(git)
            }
        }
        (ConflictOperationKind::Merge { .. }, ConflictOperationAction::Skip) => {
            bail!("Cannot skip a merge operation");
        }
        (ConflictOperationKind::Merge { .. }, ConflictOperationAction::Abort) => {
            capture_repository(command(root, ["merge", "--abort"])).map(|_| ())
        }
        (ConflictOperationKind::Rebase { .. }, action) => {
            run_subcommand_action(root, "rebase", action, had_unmerged)
        }
        (ConflictOperationKind::CherryPick { .. }, action) => {
            run_subcommand_action(root, "cherry-pick", action, had_unmerged)
        }
        (ConflictOperationKind::Revert { .. }, action) => {
            run_subcommand_action(root, "revert", action, had_unmerged)
        }
        (ConflictOperationKind::Unmerged, _) => {
            bail!("No active merge, rebase, cherry-pick, or revert operation")
        }
    }
}

fn settle_next_conflict(
    root: &Path,
    action: &ConflictOperationAction,
    had_unmerged: bool,
    check_merge_skip: bool,
    result: Result<()>,
) -> Result<()> {
    match result {
        Ok(()) => Ok(()),
        Err(error) => {
            let can_advance = match action {
                ConflictOperationAction::Continue { .. } => !had_unmerged,
                ConflictOperationAction::Skip => {
                    !(check_merge_skip && git_dir(root).join("MERGE_HEAD").exists())
                }
                ConflictOperationAction::Abort => false,
            };
            if can_advance && !read(root, ["ls-files", "--unmerged", "-z"])?.is_empty() {
                Ok(())
            } else {
                Err(error)
            }
        }
    }
}

fn run_subcommand_action(
    root: &Path,
    subcommand: &str,
    action: &ConflictOperationAction,
    had_unmerged: bool,
) -> Result<()> {
    let flag = match action {
        ConflictOperationAction::Continue { .. } => {
            ensure!(!had_unmerged, t!("git.history_edit_resolve_first"));
            "--continue"
        }
        ConflictOperationAction::Skip => "--skip",
        ConflictOperationAction::Abort => "--abort",
    };
    let mut git = command(root, [subcommand, flag]);
    git.env("GIT_EDITOR", ":").env("GIT_SEQUENCE_EDITOR", ":");
    let result = if matches!(action, ConflictOperationAction::Continue { .. }) {
        capture_commit(git)
    } else {
        capture_repository(git).map(|_| ())
    };
    settle_next_conflict(root, action, had_unmerged, false, result)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::git::{
        HistoryAction, HistoryEdit, HistoryTip, Integration,
        history_edit::{HistoryResolution, prepare_history_plan, run_history_edit},
        history_edit_progress, worktree_status,
    };

    struct Fixture {
        _temp: tempfile::TempDir,
        root: PathBuf,
    }

    impl Fixture {
        fn new() -> Result<Self> {
            let temp = tempfile::tempdir()?;
            let root = temp.path().join("repo");
            fs::create_dir(&root)?;
            read(&root, ["init", "-q", "-b", "main"])?;
            read(&root, ["config", "user.name", "Conflict Test"])?;
            read(&root, ["config", "user.email", "conflict@example.invalid"])?;
            read(&root, ["config", "commit.gpgsign", "false"])?;
            read(&root, ["config", "core.autocrlf", "false"])?;
            Ok(Self { _temp: temp, root })
        }

        fn git<const N: usize>(&self, args: [&str; N]) -> Result<String> {
            Ok(String::from_utf8_lossy(&read(&self.root, args)?)
                .trim_end()
                .to_owned())
        }

        fn commit_file(&self, path: &str, contents: &[u8], message: &str) -> Result<String> {
            if let Some(parent) = Path::new(path).parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(self.root.join(parent))?;
            }
            fs::write(self.root.join(path), contents)?;
            self.git(["add", "--", path])?;
            self.git(["commit", "-qm", message])?;
            self.git(["rev-parse", "HEAD"])
        }

        fn tip(&self) -> Result<HistoryTip> {
            Ok(HistoryTip {
                branch: self.git(["symbolic-ref", "HEAD"])?,
                oid: self.git(["rev-parse", "HEAD"])?,
            })
        }
    }

    fn run_ignoring_conflict_exit(root: &Path, args: &[&str]) -> Result<()> {
        let output = command(root, args).output()?;
        if !output.status.success() && output.status.code() != Some(1) {
            bail!("{}", String::from_utf8_lossy(&output.stderr).trim_end());
        }
        Ok(())
    }

    #[test]
    fn merge_conflicts_cover_all_kinds_and_binary() -> Result<()> {
        let repo = Fixture::new()?;
        let base_lines = "line1\nline2\nline3\n";
        fs::write(repo.root.join("uu.txt"), base_lines)?;
        fs::write(repo.root.join("ud.txt"), "ud base\n")?;
        fs::write(repo.root.join("du.txt"), "du base\n")?;
        fs::write(
            repo.root.join("dd_src.txt"),
            "dd content unique enough for rename\n",
        )?;
        fs::write(
            repo.root.join("ua_src.txt"),
            "ua content unique enough for rename\n",
        )?;
        fs::write(repo.root.join("bin.dat"), b"\x89PNG\r\n\x1a\n\x00base")?;
        repo.git(["add", "."])?;
        repo.git(["commit", "-qm", "base"])?;

        // Topic branch changes
        repo.git(["switch", "-qc", "topic"])?;
        fs::write(repo.root.join("uu.txt"), "topic uu\n")?;
        repo.git(["rm", "-q", "ud.txt"])?;
        fs::write(repo.root.join("du.txt"), "topic du modified\n")?;
        fs::write(repo.root.join("aa.txt"), "topic aa\n")?;
        repo.git(["mv", "dd_src.txt", "au_dd_target.txt"])?;
        repo.git(["mv", "ua_src.txt", "ua_topic.txt"])?;
        fs::write(repo.root.join("bin.dat"), b"\x89PNG\r\n\x1a\n\x00topic")?;
        repo.git(["add", "."])?;
        repo.git(["commit", "-qm", "topic changes"])?;

        // Main branch changes
        repo.git(["switch", "-q", "main"])?;
        fs::write(repo.root.join("uu.txt"), "main uu\n")?;
        fs::write(repo.root.join("ud.txt"), "main ud modified\n")?;
        repo.git(["rm", "-q", "du.txt"])?;
        fs::write(repo.root.join("aa.txt"), "main aa\n")?;
        repo.git(["mv", "dd_src.txt", "au_main.txt"])?;
        repo.git(["mv", "ua_src.txt", "au_dd_target.txt"])?;
        fs::write(repo.root.join("bin.dat"), b"\x89PNG\r\n\x1a\n\x00main")?;
        repo.git(["add", "."])?;
        repo.git(["commit", "-qm", "main changes"])?;
        let main_head = repo.git(["rev-parse", "HEAD"])?;

        run_ignoring_conflict_exit(&repo.root, &["merge", "topic"])?;

        let status = worktree_status(&repo.root)?;
        assert_eq!(
            status["uu.txt"].conflict_kind,
            Some(ConflictKind::BothModified)
        );
        assert_eq!(ConflictKind::BothModified.code(), "UU");
        assert_eq!(
            status["ud.txt"].conflict_kind,
            Some(ConflictKind::DeletedByThem)
        );
        assert_eq!(ConflictKind::DeletedByThem.code(), "UD");
        assert_eq!(
            status["du.txt"].conflict_kind,
            Some(ConflictKind::DeletedByUs)
        );
        assert_eq!(ConflictKind::DeletedByUs.code(), "DU");
        assert_eq!(
            status["aa.txt"].conflict_kind,
            Some(ConflictKind::BothAdded)
        );
        assert_eq!(ConflictKind::BothAdded.code(), "AA");
        assert_eq!(
            status["dd_src.txt"].conflict_kind,
            Some(ConflictKind::BothDeleted)
        );
        assert_eq!(ConflictKind::BothDeleted.code(), "DD");
        assert_eq!(
            status["au_main.txt"].conflict_kind,
            Some(ConflictKind::AddedByUs)
        );
        assert_eq!(ConflictKind::AddedByUs.code(), "AU");
        assert_eq!(
            status["ua_topic.txt"].conflict_kind,
            Some(ConflictKind::AddedByThem)
        );
        assert_eq!(ConflictKind::AddedByThem.code(), "UA");

        let state = RepoState::oneshot(&repo.root);
        let session = conflict_session(&state)?.expect("active merge conflict session");
        assert!(!session.owned_by_stroll);
        assert_eq!(session.ours_label, "main");
        assert_eq!(session.theirs_label, "topic");
        match &session.operation {
            Some(ConflictOperationKind::Merge { incoming, message }) => {
                assert_eq!(incoming.as_deref(), Some("topic"));
                assert!(message.contains("Merge branch 'topic'"));
            }
            other => panic!("unexpected operation: {other:?}"),
        }

        let bin_entry = session
            .unresolved
            .iter()
            .find(|e| e.path == "bin.dat")
            .expect("binary conflict");
        assert!(bin_entry.binary);
        assert!(!bin_entry.submodule);

        // Inspect ConflictFileData for UU and binary
        let uu_data = conflict_file_data(&state, "uu.txt")?;
        assert_eq!(uu_data.kind, ConflictKind::BothModified);
        assert_eq!(
            uu_data.base.as_ref().unwrap().text.as_deref(),
            Some(base_lines)
        );
        assert_eq!(
            uu_data.ours.as_ref().unwrap().text.as_deref(),
            Some("main uu\n")
        );
        assert_eq!(
            uu_data.theirs.as_ref().unwrap().text.as_deref(),
            Some("topic uu\n")
        );
        assert!(uu_data.disk_text.as_deref().unwrap().contains("<<<<<<<"));

        let bin_data = conflict_file_data(&state, "bin.dat")?;
        assert!(bin_data.ours.as_ref().unwrap().binary);
        assert!(bin_data.ours.as_ref().unwrap().text.is_none());
        assert!(bin_data.theirs.as_ref().unwrap().binary);
        assert!(bin_data.disk_binary);

        // WriteAndStage rejects remaining conflict markers
        assert!(
            resolve_conflict_file(
                &repo.root,
                "uu.txt",
                &uu_data.version,
                ConflictFileResolution::WriteAndStage,
            )
            .is_err()
        );

        // Markdown Setext underline `=======` without `<<<<<<<` / `>>>>>>>` is allowed
        fs::write(repo.root.join("uu.txt"), "Heading\n=======\nresolved uu\n")?;
        // Stale FileVersion check rejects mismatched version
        assert!(
            resolve_conflict_file(
                &repo.root,
                "uu.txt",
                &uu_data.version,
                ConflictFileResolution::WriteAndStage,
            )
            .is_err()
        );
        let fresh_uu = conflict_file_data(&RepoState::oneshot(&repo.root), "uu.txt")?;
        resolve_conflict_file(
            &repo.root,
            "uu.txt",
            &fresh_uu.version,
            ConflictFileResolution::WriteAndStage,
        )?;

        // Cannot Continue or Skip while other unresolved conflicts remain
        assert!(
            run_conflict_operation(
                &repo.root,
                ConflictOperationAction::Continue { message: None }
            )
            .is_err()
        );
        assert!(run_conflict_operation(&repo.root, ConflictOperationAction::Skip).is_err());

        // Resolve remaining conflicts using various resolutions
        let resolve = |path: &str, res: ConflictFileResolution| -> Result<()> {
            let data = conflict_file_data(&RepoState::oneshot(&repo.root), path)?;
            resolve_conflict_file(&repo.root, path, &data.version, res)
        };
        resolve("ud.txt", ConflictFileResolution::CheckoutTheirsAndStage)?; // missing stage 3 -> rm
        resolve("du.txt", ConflictFileResolution::CheckoutTheirsAndStage)?; // stage 3 exists
        resolve("aa.txt", ConflictFileResolution::CheckoutOursAndStage)?;
        resolve("dd_src.txt", ConflictFileResolution::DeleteAndStage)?;
        resolve("ua_src.txt", ConflictFileResolution::DeleteAndStage)?;
        resolve(
            "au_dd_target.txt",
            ConflictFileResolution::CheckoutTheirsAndStage,
        )?;
        resolve("au_main.txt", ConflictFileResolution::CheckoutOursAndStage)?;
        resolve("ua_topic.txt", ConflictFileResolution::CheckoutOursAndStage)?; // missing stage 2 -> rm
        resolve("bin.dat", ConflictFileResolution::CheckoutTheirsAndStage)?;

        let session_after =
            conflict_session(&RepoState::oneshot(&repo.root))?.expect("merge still pending commit");
        assert!(session_after.unresolved.is_empty());
        assert!(session_after.resolved.contains(&"uu.txt".to_owned()));
        assert!(session_after.resolved.contains(&"bin.dat".to_owned()));
        assert!(!repo.root.join("ud.txt").exists());
        assert_eq!(
            fs::read_to_string(repo.root.join("du.txt"))?,
            "topic du modified\n"
        );
        assert_eq!(
            fs::read(repo.root.join("bin.dat"))?,
            b"\x89PNG\r\n\x1a\n\x00topic"
        );

        // Complete merge with custom message
        run_conflict_operation(
            &repo.root,
            ConflictOperationAction::Continue {
                message: Some("Custom merge resolution".into()),
            },
        )?;
        assert!(conflict_session(&RepoState::oneshot(&repo.root))?.is_none());
        assert_eq!(
            repo.git(["log", "-1", "--format=%s"])?,
            "Custom merge resolution"
        );
        assert_eq!(repo.git(["rev-parse", "HEAD^1"])?, main_head);

        // Also test Merge Abort
        repo.git(["reset", "--hard", &main_head])?;
        run_ignoring_conflict_exit(&repo.root, &["merge", "topic"])?;
        assert!(conflict_session(&RepoState::oneshot(&repo.root))?.is_some());
        run_conflict_operation(&repo.root, ConflictOperationAction::Abort)?;
        assert!(conflict_session(&RepoState::oneshot(&repo.root))?.is_none());
        assert_eq!(repo.git(["rev-parse", "HEAD"])?, main_head);
        Ok(())
    }

    #[test]
    fn multi_step_rebase_labels_steps_continue_skip_and_abort() -> Result<()> {
        let repo = Fixture::new()?;
        fs::write(repo.root.join("a.txt"), "base a\n")?;
        fs::write(repo.root.join("b.txt"), "base b\n")?;
        repo.git(["add", "."])?;
        repo.git(["commit", "-qm", "base"])?;

        repo.git(["switch", "-qc", "topic"])?;
        let c1 = repo.commit_file("a.txt", b"topic a\n", "feat: step one")?;
        let c2 = repo.commit_file("b.txt", b"topic b\n", "feat: step two")?;
        repo.commit_file("c.txt", b"topic c\n", "feat: step three")?;
        let orig_topic = repo.git(["rev-parse", "HEAD"])?;

        repo.git(["switch", "-q", "main"])?;
        repo.commit_file("a.txt", b"main a\n", "main a")?;
        repo.commit_file("b.txt", b"main b\n", "main b")?;

        repo.git(["switch", "-q", "topic"])?;
        run_ignoring_conflict_exit(&repo.root, &["rebase", "main"])?;

        // Step 1 of 3
        let s1 = conflict_session(&RepoState::oneshot(&repo.root))?.expect("step 1 conflict");
        assert!(!s1.owned_by_stroll);
        assert_eq!(s1.ours_label, "main (Target)");
        assert_eq!(s1.theirs_label, format!("{}: feat: step one", short(&c1)));
        match &s1.operation {
            Some(ConflictOperationKind::Rebase {
                onto,
                head_name,
                step,
                commit,
            }) => {
                assert_eq!(onto.as_deref(), Some("main"));
                assert_eq!(head_name.as_deref(), Some("topic"));
                assert_eq!(*step, Some((1, 3)));
                assert_eq!(commit.as_ref().unwrap().oid, c1);
                assert_eq!(commit.as_ref().unwrap().subject, "feat: step one");
            }
            other => panic!("unexpected operation: {other:?}"),
        }

        // Resolve step 1 and Continue -> advances cleanly into step 2 conflict
        let a_data = conflict_file_data(&RepoState::oneshot(&repo.root), "a.txt")?;
        resolve_conflict_file(
            &repo.root,
            "a.txt",
            &a_data.version,
            ConflictFileResolution::CheckoutTheirsAndStage,
        )?;
        let s1_resolved = conflict_session(&RepoState::oneshot(&repo.root))?.unwrap();
        assert!(s1_resolved.unresolved.is_empty());
        assert_eq!(s1_resolved.resolved, vec!["a.txt".to_owned()]);

        run_conflict_operation(
            &repo.root,
            ConflictOperationAction::Continue { message: None },
        )?;

        // Step 2 of 3
        let s2 = conflict_session(&RepoState::oneshot(&repo.root))?.expect("step 2 conflict");
        assert_eq!(s2.theirs_label, format!("{}: feat: step two", short(&c2)));
        match &s2.operation {
            Some(ConflictOperationKind::Rebase { step, commit, .. }) => {
                assert_eq!(*step, Some((2, 3)));
                assert_eq!(commit.as_ref().unwrap().oid, c2);
            }
            other => panic!("unexpected operation: {other:?}"),
        }

        // Skip step 2 -> step 3 applies cleanly and rebase completes
        run_conflict_operation(&repo.root, ConflictOperationAction::Skip)?;
        assert!(conflict_session(&RepoState::oneshot(&repo.root))?.is_none());
        assert_eq!(fs::read_to_string(repo.root.join("a.txt"))?, "topic a\n");
        assert_eq!(fs::read_to_string(repo.root.join("b.txt"))?, "main b\n");
        assert_eq!(fs::read_to_string(repo.root.join("c.txt"))?, "topic c\n");

        // Test Rebase Abort
        repo.git(["reset", "--hard", &orig_topic])?;
        run_ignoring_conflict_exit(&repo.root, &["rebase", "main"])?;
        assert!(conflict_session(&RepoState::oneshot(&repo.root))?.is_some());
        run_conflict_operation(&repo.root, ConflictOperationAction::Abort)?;
        assert!(conflict_session(&RepoState::oneshot(&repo.root))?.is_none());
        assert_eq!(repo.git(["rev-parse", "HEAD"])?, orig_topic);
        Ok(())
    }

    #[test]
    fn cherry_pick_revert_and_stash_pop_conflicts() -> Result<()> {
        let repo = Fixture::new()?;
        repo.commit_file("shared.txt", b"base\n", "base")?;

        // Cherry-pick conflict
        repo.git(["switch", "-qc", "feature"])?;
        let picked = repo.commit_file("shared.txt", b"feature\n", "feat: change shared")?;
        repo.git(["switch", "-q", "main"])?;
        let main_head = repo.commit_file("shared.txt", b"main\n", "main: change shared")?;

        run_ignoring_conflict_exit(&repo.root, &["cherry-pick", &picked])?;
        let cp_session = conflict_session(&RepoState::oneshot(&repo.root))?.expect("cp conflict");
        assert!(!cp_session.owned_by_stroll);
        assert_eq!(cp_session.ours_label, "main");
        assert_eq!(
            cp_session.theirs_label,
            format!("{}: feat: change shared", short(&picked))
        );
        assert!(matches!(
            cp_session.operation,
            Some(ConflictOperationKind::CherryPick {
                commit: Some(ref c),
                step: None,
            }) if c.oid == picked
        ));
        let data = conflict_file_data(&RepoState::oneshot(&repo.root), "shared.txt")?;
        resolve_conflict_file(
            &repo.root,
            "shared.txt",
            &data.version,
            ConflictFileResolution::CheckoutTheirsAndStage,
        )?;
        run_conflict_operation(
            &repo.root,
            ConflictOperationAction::Continue { message: None },
        )?;
        assert!(conflict_session(&RepoState::oneshot(&repo.root))?.is_none());
        let to_revert = repo.git(["rev-parse", "HEAD"])?;

        // Revert conflict (modifying shared.txt again then reverting an earlier commit)
        repo.commit_file("shared.txt", b"later\n", "later change")?;
        run_ignoring_conflict_exit(&repo.root, &["revert", &to_revert])?;
        let rev_session =
            conflict_session(&RepoState::oneshot(&repo.root))?.expect("revert conflict");
        assert_eq!(rev_session.ours_label, "main");
        assert!(rev_session.theirs_label.starts_with("Revert "));
        assert!(matches!(
            rev_session.operation,
            Some(ConflictOperationKind::Revert {
                commit: Some(ref c),
                step: None,
            }) if c.oid == to_revert
        ));
        run_conflict_operation(&repo.root, ConflictOperationAction::Abort)?;
        assert!(conflict_session(&RepoState::oneshot(&repo.root))?.is_none());

        // Stash pop conflict (Unmerged)
        repo.git(["reset", "--hard", &main_head])?;
        fs::write(repo.root.join("shared.txt"), "stashed edit\n")?;
        repo.git(["stash", "push", "-m", "local edit"])?;
        repo.commit_file("shared.txt", b"upstream edit\n", "upstream edit")?;
        run_ignoring_conflict_exit(&repo.root, &["stash", "pop"])?;

        let stash_session =
            conflict_session(&RepoState::oneshot(&repo.root))?.expect("stash pop conflict");
        assert!(!stash_session.owned_by_stroll);
        assert_eq!(
            stash_session.operation,
            Some(ConflictOperationKind::Unmerged)
        );
        assert_eq!(stash_session.ours_label, "main");
        assert_eq!(stash_session.unresolved.len(), 1);
        assert!(run_conflict_operation(&repo.root, ConflictOperationAction::Abort).is_err());

        let stash_data = conflict_file_data(&RepoState::oneshot(&repo.root), "shared.txt")?;
        resolve_conflict_file(
            &repo.root,
            "shared.txt",
            &stash_data.version,
            ConflictFileResolution::CheckoutOursAndStage,
        )?;
        assert!(conflict_session(&RepoState::oneshot(&repo.root))?.is_none());
        Ok(())
    }

    #[test]
    fn stroll_owned_rebase_skip_continue_and_post_backup_banner() -> Result<()> {
        let repo = Fixture::new()?;
        repo.commit_file("shared.txt", b"base\n", "Base")?;
        let first = repo.commit_file("shared.txt", b"one\n", "First")?;
        let second = repo.commit_file("shared.txt", b"two\n", "Second")?;
        let third = repo.commit_file("other.txt", b"three\n", "Third")?;

        // Reorder/drop `first` so `second` conflicts on rebase, and test Stroll-owned Skip
        let tip = repo.tip()?;
        let mut plan = prepare_history_plan(&repo.root, tip, &[first.clone()])?;
        plan.entries[0].action = HistoryAction::Drop;
        plan.rewrite = Some(crate::git::history_edit::RewriteKind::Rebase);
        let _ = (second, third);
        assert!(run_history_edit(&repo.root, HistoryEdit::Rebase(plan), false).is_err());

        let session = conflict_session(&RepoState::oneshot(&repo.root))?.expect("stroll rebase");
        assert!(session.owned_by_stroll);
        assert!(matches!(
            session.operation,
            Some(ConflictOperationKind::Rebase {
                step: Some((2, 3)),
                ..
            })
        ));

        // Skip conflicted step via run_conflict_operation -> delegates to HistoryResolution::Skip
        run_conflict_operation(&repo.root, ConflictOperationAction::Skip)?;
        assert!(conflict_session(&RepoState::oneshot(&repo.root))?.is_none());
        assert!(history_edit_progress(&repo.root).is_none());
        assert_eq!(repo.git(["log", "-2", "--format=%s"])?, "Third\nBase");

        // Test Stroll-owned CherryPickSequence with Skip + Continue
        repo.git(["switch", "-qc", "source"])?;
        let cp1 = repo.commit_file("shared.txt", b"cp1\n", "CP1")?;
        let cp2 = repo.commit_file("cp2.txt", b"cp2\n", "CP2")?;
        repo.git(["switch", "-q", "main"])?;
        repo.commit_file("shared.txt", b"main-diverged\n", "Main diverged")?;
        let cp_tip = repo.tip()?;
        assert!(
            run_history_edit(
                &repo.root,
                HistoryEdit::CherryPick(cp_tip, vec![cp1.clone(), cp2.clone()]),
                false
            )
            .is_err()
        );
        let cp_session =
            conflict_session(&RepoState::oneshot(&repo.root))?.expect("stroll cherry-pick");
        assert!(cp_session.owned_by_stroll);
        assert!(matches!(
            cp_session.operation,
            Some(ConflictOperationKind::CherryPick {
                step: Some((1, 2)),
                ..
            })
        ));
        run_conflict_operation(&repo.root, ConflictOperationAction::Skip)?;
        assert!(conflict_session(&RepoState::oneshot(&repo.root))?.is_none());
        assert!(repo.root.join("cp2.txt").exists());
        assert_eq!(repo.git(["log", "-1", "--format=%s"])?, "CP2");

        // Test Stroll-owned Merge Continue with custom message
        repo.git(["switch", "-q", "source"])?;
        let source_oid = repo.git(["rev-parse", "HEAD"])?;
        repo.git(["switch", "-q", "main"])?;
        repo.commit_file("shared.txt", b"main merge side\n", "Main merge side")?;
        let merge_edit = HistoryEdit::Integrate(
            repo.tip()?,
            Integration::Branch {
                reference: "refs/heads/source".into(),
                oid: source_oid,
                rebase: false,
            },
        );
        assert!(run_history_edit(&repo.root, merge_edit, false).is_err());
        let m_session = conflict_session(&RepoState::oneshot(&repo.root))?.expect("stroll merge");
        assert!(m_session.owned_by_stroll);
        let data = conflict_file_data(&RepoState::oneshot(&repo.root), "shared.txt")?;
        resolve_conflict_file(
            &repo.root,
            "shared.txt",
            &data.version,
            ConflictFileResolution::CheckoutOursAndStage,
        )?;
        run_conflict_operation(
            &repo.root,
            ConflictOperationAction::Continue {
                message: Some("Stroll custom merge".into()),
            },
        )?;
        assert!(conflict_session(&RepoState::oneshot(&repo.root))?.is_none());
        assert_eq!(
            repo.git(["log", "-1", "--format=%s"])?,
            "Stroll custom merge"
        );

        // Post-completion SavedChanges backup banner MUST NOT trigger conflict_session
        let fast_forward_base = repo.commit_file("ff.txt", b"base\n", "FF base")?;
        repo.git(["switch", "-qc", "ff-topic"])?;
        let ff_target = repo.commit_file("ff.txt", b"incoming\n", "FF incoming")?;
        repo.git(["switch", "-q", "main"])?;
        fs::write(repo.root.join("ff.txt"), "local dirty conflict\n")?;
        let ff_edit = HistoryEdit::Integrate(
            repo.tip()?,
            Integration::Branch {
                reference: "refs/heads/ff-topic".into(),
                oid: ff_target.clone(),
                rebase: false,
            },
        );
        assert!(run_history_edit(&repo.root, ff_edit, false).is_err());
        assert_eq!(repo.git(["rev-parse", "HEAD"])?, ff_target);
        let progress = history_edit_progress(&repo.root).expect("saved backup progress");
        assert!(progress.saved.is_some());
        assert_eq!(progress.conflicts, ["ff.txt"]);
        // Resolve the restore conflict while the SavedChanges backup banner remains active
        let ff_data = conflict_file_data(&RepoState::oneshot(&repo.root), "ff.txt")?;
        resolve_conflict_file(
            &repo.root,
            "ff.txt",
            &ff_data.version,
            ConflictFileResolution::CheckoutOursAndStage,
        )?;
        let progress = history_edit_progress(&repo.root).expect("saved backup progress");
        assert!(progress.saved.is_some());
        assert!(progress.conflicts.is_empty());
        assert!(
            conflict_session(&RepoState::oneshot(&repo.root))?.is_none(),
            "post-completion backup banner must not trigger conflict_session"
        );
        // Clean up backup
        run_history_edit(
            &repo.root,
            HistoryEdit::Resume(progress, HistoryResolution::KeepBackup),
            false,
        )?;
        let _ = fast_forward_base;
        Ok(())
    }

    #[test]
    fn submodule_conflict_loads_commit_info_and_resolves() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let sub_src = temp.path().join("sub_src");
        fs::create_dir(&sub_src)?;
        read(&sub_src, ["init", "-q", "-b", "main"])?;
        read(&sub_src, ["config", "user.name", "T"])?;
        read(&sub_src, ["config", "user.email", "t@example.invalid"])?;
        read(&sub_src, ["config", "commit.gpgsign", "false"])?;
        fs::write(sub_src.join("x"), "1\n")?;
        read(&sub_src, ["add", "."])?;
        read(&sub_src, ["commit", "-qm", "sub base"])?;
        let s1 = String::from_utf8_lossy(&read(&sub_src, ["rev-parse", "HEAD"])?)
            .trim()
            .to_owned();
        fs::write(sub_src.join("x"), "2\n")?;
        read(&sub_src, ["commit", "-qam", "sub theirs"])?;
        let s2 = String::from_utf8_lossy(&read(&sub_src, ["rev-parse", "HEAD"])?)
            .trim()
            .to_owned();

        let main_root = temp.path().join("main");
        fs::create_dir(&main_root)?;
        read(&main_root, ["init", "-q", "-b", "main"])?;
        read(&main_root, ["config", "user.name", "T"])?;
        read(&main_root, ["config", "user.email", "t@example.invalid"])?;
        read(&main_root, ["config", "commit.gpgsign", "false"])?;
        read(
            &main_root,
            [
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                sub_src.to_str().unwrap(),
                "sub",
            ],
        )?;
        read(&main_root.join("sub"), ["checkout", "-q", &s1])?;
        read(&main_root, ["add", "."])?;
        read(&main_root, ["commit", "-qm", "base"])?;

        read(&main_root, ["switch", "-qc", "topic"])?;
        read(&main_root.join("sub"), ["checkout", "-q", &s2])?;
        read(&main_root, ["add", "sub"])?;
        read(&main_root, ["commit", "-qm", "topic sub"])?;

        read(&main_root, ["switch", "-q", "main"])?;
        read(&main_root.join("sub"), ["checkout", "-q", "--detach", &s1])?;
        fs::write(main_root.join("sub/x"), "3\n")?;
        read(&main_root.join("sub"), ["config", "user.name", "T"])?;
        read(
            &main_root.join("sub"),
            ["config", "user.email", "t@example.invalid"],
        )?;
        read(
            &main_root.join("sub"),
            ["config", "commit.gpgsign", "false"],
        )?;
        read(&main_root.join("sub"), ["commit", "-qam", "sub ours"])?;
        let s3 = String::from_utf8_lossy(&read(&main_root.join("sub"), ["rev-parse", "HEAD"])?)
            .trim()
            .to_owned();
        read(&main_root, ["add", "sub"])?;
        read(&main_root, ["commit", "-qm", "main sub"])?;

        run_ignoring_conflict_exit(&main_root, &["merge", "topic"])?;

        let state = RepoState::oneshot(&main_root);
        let session = conflict_session(&state)?.expect("submodule conflict session");
        let entry = &session.unresolved[0];
        assert_eq!(entry.path, "sub");
        assert!(entry.submodule);
        assert!(!entry.binary);
        assert_eq!(entry.ours_mode, "160000");
        assert_eq!(entry.theirs_mode, "160000");

        let data = conflict_file_data(&state, "sub")?;
        assert!(data.disk_text.is_none());
        assert_eq!(data.base.as_ref().unwrap().oid, s1);
        assert_eq!(data.ours.as_ref().unwrap().oid, s3);
        assert_eq!(
            data.ours
                .as_ref()
                .unwrap()
                .submodule_commit
                .as_ref()
                .unwrap()
                .subject,
            "sub ours"
        );
        assert_eq!(data.theirs.as_ref().unwrap().oid, s2);
        assert_eq!(
            data.theirs
                .as_ref()
                .unwrap()
                .submodule_commit
                .as_ref()
                .unwrap()
                .subject,
            "sub theirs"
        );

        resolve_conflict_file(
            &main_root,
            "sub",
            &data.version,
            ConflictFileResolution::CheckoutTheirsAndStage,
        )?;
        let after = conflict_session(&RepoState::oneshot(&main_root))?.unwrap();
        assert!(after.unresolved.is_empty());
        assert_eq!(after.resolved, vec!["sub".to_owned()]);
        let staged = String::from_utf8_lossy(&read(&main_root, ["ls-files", "--stage", "sub"])?)
            .trim()
            .to_owned();
        assert!(staged.starts_with(&format!("160000 {s2} 0\tsub")));
        Ok(())
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn backend_conflict_methods_work_end_to_end() -> Result<()> {
        let repo = Fixture::new()?;
        repo.commit_file("shared.txt", b"base\n", "base")?;
        repo.git(["switch", "-qc", "topic"])?;
        repo.commit_file("shared.txt", b"topic\n", "topic")?;
        repo.git(["switch", "-q", "main"])?;
        repo.commit_file("shared.txt", b"main\n", "main")?;

        run_ignoring_conflict_exit(&repo.root, &["merge", "topic"])?;

        let backend = crate::git::Backend::new(repo.root.clone(), None);
        assert!(backend.supports_conflict_editor());
        let session = backend.conflict_session()?.expect("backend conflict");
        assert_eq!(session.unresolved.len(), 1);
        let data = backend.conflict_file_data("shared.txt")?;
        backend.resolve_conflict_file(
            "shared.txt",
            &data.version,
            ConflictFileResolution::CheckoutTheirsAndStage,
        )?;
        backend.run_conflict_operation(ConflictOperationAction::Continue {
            message: Some("Backend merge".into()),
        })?;
        assert!(backend.conflict_session()?.is_none());
        assert_eq!(repo.git(["log", "-1", "--format=%s"])?, "Backend merge");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn conflict_continue_hook_failure_captures_both_stdout_and_stderr() -> Result<()> {
        use std::os::unix::fs::PermissionsExt as _;

        let repo = Fixture::new()?;
        repo.commit_file("shared.txt", b"base\n", "base")?;
        repo.git(["switch", "-qc", "topic"])?;
        repo.commit_file("shared.txt", b"topic\n", "topic")?;
        repo.git(["switch", "-q", "main"])?;
        repo.commit_file("shared.txt", b"main\n", "main")?;

        run_ignoring_conflict_exit(&repo.root, &["merge", "topic"])?;
        let data = conflict_file_data(&RepoState::oneshot(&repo.root), "shared.txt")?;
        resolve_conflict_file(
            &repo.root,
            "shared.txt",
            &data.version,
            ConflictFileResolution::CheckoutTheirsAndStage,
        )?;

        repo.git(["config", "core.hooksPath", ".git/hooks"])?;
        let hooks = repo.root.join(".git/hooks");
        fs::create_dir_all(&hooks)?;
        let hook = hooks.join("pre-commit");
        fs::write(
            &hook,
            "#!/bin/sh\necho 'merge hook stdout'\necho 'merge hook stderr' >&2\nexit 1\n",
        )?;
        fs::set_permissions(hook, fs::Permissions::from_mode(0o755))?;

        let error = run_conflict_operation(
            &repo.root,
            ConflictOperationAction::Continue {
                message: Some("Merge resolved".into()),
            },
        )
        .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("merge hook stdout"), "{message}");
        assert!(message.contains("merge hook stderr"), "{message}");
        Ok(())
    }
}

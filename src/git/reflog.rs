use std::path::Path;

use anyhow::{Result, ensure};
use rust_i18n::t;
use serde::{Deserialize, Serialize};

use super::{capture, command, text};

const PAGE_SIZE: usize = 60;
const REFLOG_LIMIT: usize = 32 * 1024 * 1024;
const FORMAT: &str = "%gd%x00%H%x00%h%x00%gs%x00%s%x00%an%x00%ct";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReflogEntry {
    pub selector: String,
    pub oid: String,
    pub short: String,
    pub action: String,
    pub message: String,
    pub subject: String,
    pub author: String,
    pub timestamp: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReflogPage {
    pub entries: Vec<ReflogEntry>,
    pub more: bool,
}

fn valid_reflog_reference(root: &Path, reference: &str) -> Result<bool> {
    if reference == "HEAD" {
        return Ok(true);
    }
    if !reference.starts_with("refs/heads/") || reference.contains('\0') {
        return Ok(false);
    }
    Ok(command(root, ["check-ref-format", reference])
        .status()?
        .success())
}

fn split_action(gs: &str) -> (String, String) {
    match gs.split_once(": ") {
        Some((action, message)) => (action.to_owned(), message.to_owned()),
        None => (gs.to_owned(), String::new()),
    }
}

fn parse_entries(bytes: &[u8]) -> Result<Vec<ReflogEntry>> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    let Some(bytes) = bytes.strip_suffix(&[0]) else {
        anyhow::bail!(t!("git.invalid_log"));
    };
    let fields = bytes.split(|&byte| byte == 0).collect::<Vec<_>>();
    let (chunks, remainder) = fields.as_chunks::<7>();
    ensure!(remainder.is_empty(), t!("git.invalid_log"));
    let mut entries = Vec::with_capacity(chunks.len());
    for [selector, oid, short, gs, subject, author, timestamp] in chunks {
        let gs = text(gs);
        let (action, message) = split_action(&gs);
        entries.push(ReflogEntry {
            selector: text(selector),
            oid: text(oid),
            short: text(short),
            action,
            message,
            subject: text(subject),
            author: text(author),
            timestamp: std::str::from_utf8(timestamp)
                .ok()
                .and_then(|value| value.trim().parse().ok())
                .unwrap_or(0),
        });
    }
    Ok(entries)
}

fn matches_query(entry: &ReflogEntry, query: &str) -> bool {
    let query = query.to_ascii_lowercase();
    [
        entry.selector.as_str(),
        entry.oid.as_str(),
        entry.short.as_str(),
        entry.action.as_str(),
        entry.message.as_str(),
        entry.subject.as_str(),
        entry.author.as_str(),
    ]
    .into_iter()
    .any(|field| field.to_ascii_lowercase().contains(&query))
}

pub(crate) fn reflog(
    root: &Path,
    reference: &str,
    query: &str,
    offset: usize,
) -> Result<ReflogPage> {
    ensure!(
        valid_reflog_reference(root, reference)?,
        t!("git.invalid_branch_name")
    );
    let exists = command(
        root,
        [
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            reference,
        ],
    )
    .status()?
    .success();
    if !exists {
        return Ok(ReflogPage {
            entries: Vec::new(),
            more: false,
        });
    }
    let has_reflog = command(root, ["reflog", "exists", reference])
        .status()?
        .success();
    if !has_reflog {
        return Ok(ReflogPage {
            entries: Vec::new(),
            more: false,
        });
    }

    let query = query.trim();
    let format = format!("--format={FORMAT}");
    let mut args = vec![
        "log".to_owned(),
        "-g".into(),
        "--no-notes".into(),
        "--encoding=UTF-8".into(),
        "-z".into(),
        format,
    ];
    if query.is_empty() {
        args.push(format!("--skip={offset}"));
        args.push(format!("-n{}", PAGE_SIZE + 1));
    }
    args.push(reference.to_owned());
    args.push("--".into());

    let (bytes, truncated) = capture(command(root, &args), REFLOG_LIMIT, false)?;
    ensure!(!truncated, t!("git.output_limit"));
    let mut entries = parse_entries(&bytes)?;
    if !query.is_empty() {
        entries.retain(|entry| matches_query(entry, query));
        entries = entries
            .into_iter()
            .skip(offset)
            .take(PAGE_SIZE + 1)
            .collect();
    }
    let more = entries.len() > PAGE_SIZE;
    entries.truncate(PAGE_SIZE);
    Ok(ReflogPage { entries, more })
}

#[cfg(all(test, feature = "desktop"))]
mod tests {
    use std::fs;

    use super::*;

    fn fixture() -> Result<tempfile::TempDir> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        super::super::read(root, ["init", "-q", "-b", "main"])?;
        super::super::read(root, ["config", "user.name", "Reflog Test"])?;
        super::super::read(root, ["config", "user.email", "reflog@example.invalid"])?;
        super::super::read(root, ["config", "commit.gpgsign", "false"])?;
        Ok(temp)
    }

    #[test]
    fn reflog_parses_actions_filters_and_paginates() -> Result<()> {
        let repo = fixture()?;
        let root = repo.path();
        for index in 0..65 {
            fs::write(root.join("file.txt"), format!("line {index}\n"))?;
            super::super::read(root, ["add", "file.txt"])?;
            super::super::read(root, ["commit", "-qm", &format!("Commit number {index}")])?;
        }
        fs::write(root.join("file.txt"), "amended\n")?;
        super::super::read(root, ["add", "file.txt"])?;
        super::super::read(root, ["commit", "--amend", "-qm", "Amended latest commit"])?;

        let first = reflog(root, "HEAD", "", 0)?;
        assert_eq!(first.entries.len(), PAGE_SIZE);
        assert!(first.more);
        assert_eq!(first.entries[0].selector, "HEAD@{0}");
        assert_eq!(first.entries[0].action, "commit (amend)");
        assert_eq!(first.entries[0].message, "Amended latest commit");
        assert_eq!(first.entries[1].action, "commit");

        let second = reflog(root, "HEAD", "", PAGE_SIZE)?;
        assert!(!second.more);
        assert_eq!(second.entries.len(), 6);

        let filtered = reflog(root, "HEAD", "amend", 0)?;
        assert!(!filtered.more);
        assert_eq!(filtered.entries.len(), 1);
        assert_eq!(filtered.entries[0].action, "commit (amend)");

        let branch_log = reflog(root, "refs/heads/main", "", 0)?;
        assert_eq!(branch_log.entries.len(), PAGE_SIZE);
        assert!(branch_log.entries[0].selector.starts_with("main@{"));

        let missing = reflog(root, "refs/heads/nonexistent", "", 0)?;
        assert!(missing.entries.is_empty());
        assert!(!missing.more);
        assert!(reflog(root, "refs/remotes/origin/main", "", 0).is_err());
        Ok(())
    }
}

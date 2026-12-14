use std::{
    collections::HashSet,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use anyhow::{Result, ensure};
use rust_i18n::t;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    Branch, ChangedFile, Comparison, RepoState, capture_repository, changes, command, object_id,
    operations::OperationLock, read, text,
};
use crate::repository::{Worktree, local_worktrees};

mod worktree_removal;
#[cfg(feature = "desktop")]
pub(crate) use worktree_removal::WorktreeRemovalAction;
pub(crate) use worktree_removal::{WorktreeRemovalPreview, preview_worktree_removal};
use worktree_removal::{apply_worktree_removal, remove_worktree, worktree_file_status};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Tracking {
    pub reference: String,
    pub remote: String,
    pub target: String,
    pub ahead: usize,
    pub behind: usize,
    pub gone: bool,
}

impl Tracking {
    pub(super) fn parse(reference: &str, remote: &str, target: &str, status: &str) -> Option<Self> {
        if reference.is_empty() {
            return None;
        }
        let mut tracking = Self {
            reference: reference.into(),
            remote: remote.into(),
            target: target.into(),
            ahead: 0,
            behind: 0,
            gone: status == "gone",
        };
        for count in status.split(", ") {
            if let Some(ahead) = count.strip_prefix("ahead ") {
                tracking.ahead = ahead.parse().unwrap_or_default();
            }
            if let Some(behind) = count.strip_prefix("behind ") {
                tracking.behind = behind.parse().unwrap_or_default();
            }
        }
        Some(tracking)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ManagedTree {
    pub tree: Worktree,
    pub current: bool,
    pub clean: Option<bool>,
    pub detached_unreferenced: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ManagedBranch {
    pub branch: Branch,
    pub worktree: Option<PathBuf>,
    pub merged: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct GitRemote {
    pub name: String,
    pub url: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ManagedTag {
    pub name: String,
    pub oid: String,
    pub annotated: bool,
    pub message: Option<String>,
    pub created_at: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Management {
    pub trees: Vec<ManagedTree>,
    pub branches: Vec<ManagedBranch>,
    #[serde(default)]
    pub remote_branches: Option<Vec<Branch>>,
    #[serde(default)]
    pub tags: Option<Vec<ManagedTag>>,
    pub remotes: Vec<GitRemote>,
}

impl Management {
    #[cfg(feature = "desktop")]
    pub(crate) fn remote_branches(&self) -> &[Branch] {
        self.remote_branches.as_deref().unwrap_or_default()
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn tags(&self) -> &[ManagedTag] {
        self.tags.as_deref().unwrap_or_default()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct UpstreamCommit {
    pub oid: String,
    pub subject: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct UpstreamComparison {
    pub outgoing: Vec<UpstreamCommit>,
    pub incoming: Vec<UpstreamCommit>,
}

pub(crate) fn compare_upstream(
    root: &Path,
    source: &str,
    upstream: &str,
) -> Result<UpstreamComparison> {
    let source = resolve_start(root, source)?;
    let upstream = resolve_start(root, upstream)?;
    let range = format!("{source}...{upstream}");
    let commits = |side: &str| -> Result<Vec<UpstreamCommit>> {
        commit_subjects(root, [side, "--max-count=24", &range])
    };
    Ok(UpstreamComparison {
        outgoing: commits("--left-only")?,
        incoming: commits("--right-only")?,
    })
}

fn commit_subjects<'a>(
    root: &Path,
    revisions: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<UpstreamCommit>> {
    let output = read(
        root,
        ["log", "--format=%h%x00%s"]
            .into_iter()
            .chain(revisions)
            .chain(["--"]),
    )?;
    Ok(text(&output)
        .lines()
        .filter_map(|line| {
            let (oid, subject) = line.split_once('\0')?;
            Some(UpstreamCommit {
                oid: oid.into(),
                subject: subject.into(),
            })
        })
        .collect())
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct PushOptions {
    pub remotes: Vec<String>,
    pub remote: Option<String>,
    pub branch: String,
    pub set_upstream: bool,
}

pub(crate) fn push_options(root: &Path, source: &str) -> Result<PushOptions> {
    let remotes: Vec<String> = text(&read(root, ["remote"])?)
        .lines()
        .map(ToOwned::to_owned)
        .collect();
    if source.is_empty() {
        let remote = read(root, ["config", "--get", "remote.pushDefault"])
            .ok()
            .map(|bytes| text(&bytes).trim_end().to_owned())
            .filter(|name| remotes.contains(name))
            .or_else(|| {
                remotes
                    .iter()
                    .find(|name| *name == "origin" || remotes.len() == 1)
                    .cloned()
            });
        let branch = read(root, ["symbolic-ref", "--quiet", "HEAD"])
            .ok()
            .and_then(|bytes| {
                text(&bytes)
                    .trim_end()
                    .strip_prefix("refs/heads/")
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_default();
        return Ok(PushOptions {
            remotes,
            remote,
            branch,
            set_upstream: false,
        });
    }
    let name = source
        .strip_prefix("refs/heads/")
        .ok_or_else(|| anyhow::anyhow!(t!("git.invalid_branch_name")))?;
    branch_ref(root, name)?;
    let tracking = read_branch_tracking(root, source, "")?
        .filter(|item| remotes.contains(&item.remote) && item.target.starts_with("refs/heads/"));
    let remote = [
        format!("branch.{name}.pushRemote"),
        "remote.pushDefault".into(),
    ]
    .iter()
    .find_map(|key| {
        let result = read(root, ["config", "--get", key]).ok()?;
        let name = text(&result).trim_end().to_owned();
        remotes.contains(&name).then_some(name)
    })
    .or_else(|| tracking.as_ref().map(|item| item.remote.clone()))
    .or_else(|| {
        remotes
            .iter()
            .find(|name| *name == "origin" || remotes.len() == 1)
            .cloned()
    });
    let branch = tracking
        .as_ref()
        .filter(|item| Some(&item.remote) == remote.as_ref())
        .and_then(|item| item.target.strip_prefix("refs/heads/"))
        .unwrap_or(name)
        .to_owned();
    Ok(PushOptions {
        remotes,
        remote,
        branch,
        set_upstream: tracking.is_none(),
    })
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct PushTarget {
    pub source: String,
    pub oid: String,
    pub remote: String,
    pub branch: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct PushPreviewRequest {
    #[serde(flatten)]
    pub target: PushTarget,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_branches: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct PushLease {
    endpoint: [u8; 32],
    pub target_oid: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct PushPreview {
    pub lease: PushLease,
    pub outgoing: Vec<UpstreamCommit>,
    pub files: Vec<ChangedFile>,
    pub overwritten: usize,
    pub new_branch_base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branches: Option<Vec<String>>,
}

fn push_endpoint(root: &Path, remote: &str) -> Result<String> {
    known_remote(root, remote)?;
    let result = text(&read(
        root,
        ["remote", "get-url", "--push", "--all", "--", remote],
    )?);
    let mut urls = result.lines().filter(|url| !url.is_empty());
    let endpoint = urls
        .next()
        .ok_or_else(|| anyhow::anyhow!(t!("git.remote_required")))?;
    ensure!(
        urls.all(|url| url == endpoint),
        t!("git.push_multiple_urls")
    );
    Ok(endpoint.to_owned())
}

pub(crate) fn push_branches(root: &Path, remote: &str) -> Result<Vec<String>> {
    let endpoint = push_endpoint(root, remote)?;
    let output = read(
        root,
        ["ls-remote", "--refs", "--", &endpoint, "refs/heads/*"],
    )?;
    Ok(advertised_branches(&text(&output)))
}

fn advertised_branches(advertised: &str) -> Vec<String> {
    let mut branches: Vec<_> = advertised
        .lines()
        .filter_map(|line| {
            let (oid, reference) = line.split_once('\t')?;
            let branch = reference.strip_prefix("refs/heads/")?;
            object_id(oid).then(|| branch.to_owned())
        })
        .collect();
    branches.sort_unstable();
    branches
}

fn verify_push_source(root: &Path, source: &str, oid: &str) -> Result<()> {
    if source.is_empty() {
        ensure!(object_id(oid), t!("git.invalid_commit_id"));
        ensure!(
            resolve_start(root, oid)? == oid,
            t!("git.management_changed")
        );
        return Ok(());
    }
    let Some(name) = source.strip_prefix("refs/heads/") else {
        anyhow::bail!(t!("git.invalid_branch_name"));
    };
    branch_unchanged(root, name, oid)
}

pub(crate) fn preview_push(root: &Path, request: PushPreviewRequest) -> Result<PushPreview> {
    let PushTarget {
        source,
        oid,
        remote,
        branch,
    } = request.target;
    verify_push_source(root, &source, &oid)?;
    let reference = branch_ref(root, &branch)?;
    let endpoint = push_endpoint(root, &remote)?;
    let mut branches = None;
    let advertised = if request.include_branches {
        let (bytes, truncated) = super::capture(
            command(
                root,
                [
                    "ls-remote",
                    "--symref",
                    "--",
                    &endpoint,
                    "HEAD",
                    "refs/heads/*",
                ],
            ),
            super::METADATA_LIMIT,
            false,
        )?;
        (!truncated).then(|| {
            let advertised = text(&bytes);
            branches = Some(advertised_branches(&advertised));
            advertised
        })
    } else {
        None
    };
    let advertised = match advertised {
        Some(advertised) => advertised,
        // A large branch list must not prevent a review of a single target.
        None => text(&read(
            root,
            ["ls-remote", "--symref", "--", &endpoint, "HEAD", &reference],
        )?),
    };
    let mut remote_oid = None;
    let mut default_oid = None;
    let mut default_branch = None;
    for (value, name) in advertised.lines().filter_map(|line| line.split_once('\t')) {
        if name == reference && object_id(value) {
            remote_oid = Some(value.to_owned());
        } else if name == "HEAD" {
            if object_id(value) {
                default_oid = Some(value);
            } else {
                default_branch = value.strip_prefix("ref: refs/heads/");
            }
        }
    }

    if remote_oid.as_deref() == Some(oid.as_str()) {
        verify_push_source(root, &source, &oid)?;
        return Ok(PushPreview {
            lease: PushLease {
                endpoint: Sha256::digest(endpoint.as_bytes()).into(),
                target_oid: remote_oid,
            },
            outgoing: Vec::new(),
            files: Vec::new(),
            overwritten: 0,
            new_branch_base: None,
            branches,
        });
    }

    let baseline = remote_oid.as_deref().or(default_oid);
    if let Some(base) = baseline
        && resolve_start(root, base).is_err()
    {
        // Import only the objects needed for the comparison. Keep tracking refs and FETCH_HEAD intact.
        read(
            root,
            [
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
                "--no-auto-maintenance",
                "--no-recurse-submodules",
                "--refmap=",
                "--",
                &endpoint,
                base,
            ],
        )?;
    }

    let outgoing = match baseline {
        Some(base) => commit_subjects(root, [format!("{base}..{oid}").as_str()])?,
        None => commit_subjects(root, [oid.as_str()])?,
    };
    let overwritten = if let Some(remote_oid) = &remote_oid {
        let bytes = read(
            root,
            ["rev-list", "--count", &format!("{oid}..{remote_oid}"), "--"],
        )?;
        text(&bytes).trim().parse()?
    } else {
        0
    };
    let diff_base = match (remote_oid.as_ref(), default_oid) {
        (Some(target), _) => Some(target.clone()),
        (None, Some(base)) => {
            let (bytes, _) = super::capture(
                command(root, ["merge-base", &oid, base]),
                super::METADATA_LIMIT,
                true,
            )?;
            let merged_base = text(&bytes).trim().to_owned();
            (!merged_base.is_empty()).then_some(merged_base)
        }
        (None, None) => None,
    };
    let files = changes(
        &RepoState::oneshot(root),
        Comparison::Versions {
            base: diff_base,
            target: Some(oid.clone()),
        },
    )?
    .files;
    verify_push_source(root, &source, &oid)?;

    let new_branch_base = if remote_oid.is_none() {
        default_oid.map(|oid| default_branch.unwrap_or(oid).to_owned())
    } else {
        None
    };
    Ok(PushPreview {
        lease: PushLease {
            endpoint: Sha256::digest(endpoint.as_bytes()).into(),
            target_oid: remote_oid,
        },
        outgoing,
        files,
        overwritten,
        new_branch_base,
        branches,
    })
}

fn push_reviewed(
    root: &Path,
    target: PushTarget,
    lease: PushLease,
    force: bool,
    set_upstream: bool,
) -> Result<()> {
    let PushTarget {
        source,
        oid,
        remote,
        branch,
    } = target;
    ensure!(
        !set_upstream || source.starts_with("refs/heads/"),
        t!("git.invalid_branch_name")
    );
    verify_push_source(root, &source, &oid)?;
    let reference = branch_ref(root, &branch)?;
    let endpoint = push_endpoint(root, &remote)?;
    ensure!(
        <[u8; 32]>::from(Sha256::digest(endpoint.as_bytes())) == lease.endpoint
            && lease.target_oid.as_deref().is_none_or(object_id),
        t!("git.push_preview_changed")
    );
    if !force && let Some(base) = lease.target_oid.as_deref() {
        ensure!(
            command(
                root,
                [
                    "--no-replace-objects",
                    "merge-base",
                    "--is-ancestor",
                    base,
                    &oid
                ]
            )
            .status()?
            .success(),
            t!("git.push_non_fast_forward")
        );
    }
    // An exact lease also protects ordinary pushes from a remote change after review.
    // The fast-forward check above ensures it cannot authorize a rewrite in ordinary mode.
    let guard = format!(
        "--force-with-lease={reference}:{}",
        lease.target_oid.as_deref().unwrap_or("")
    );
    read(
        root,
        [
            "push",
            "--no-mirror",
            "--no-follow-tags",
            "--recurse-submodules=no",
            &guard,
            "--",
            &remote,
            &format!("{oid}:{reference}"),
        ],
    )?;
    if set_upstream {
        let name = source
            .strip_prefix("refs/heads/")
            .ok_or_else(|| anyhow::anyhow!(t!("git.invalid_branch_name")))?;
        // The refspec pins an OID. Git's --set-upstream only sets tracking for a named source ref.
        for (key, value) in [("remote", &remote), ("merge", &reference)] {
            read(
                root,
                [
                    "config",
                    "--local",
                    "--replace-all",
                    &format!("branch.{name}.{key}"),
                    value,
                ],
            )
            .map_err(|_| anyhow::anyhow!(t!("git.push_upstream_failed")))?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) enum WorktreeRemoval {
    #[default]
    Clean,
    Discard,
    MissingDirectory,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum ManageGit {
    AddTree {
        path: String,
        branch: String,
        start: Option<String>,
    },
    AddTrackedTree {
        path: String,
        branch: String,
        upstream: String,
    },
    RemoveTree {
        path: PathBuf,
        reference: String,
        #[serde(default)]
        mode: WorktreeRemoval,
    },
    RemoveReviewedTree(Box<WorktreeRemovalPreview>),
    LockTree {
        path: PathBuf,
        locked: bool,
    },
    AddBranch {
        name: String,
        start: String,
    },
    RenameBranch {
        name: String,
        new_name: String,
        oid: String,
    },
    DeleteBranch {
        name: String,
        oid: String,
    },
    ForceDeleteBranch {
        name: String,
        oid: String,
    },
    DeleteBranches {
        branches: Vec<(String, String, bool)>,
    },
    FastForwardBranch {
        name: String,
        oid: String,
        upstream: String,
    },
    MoveBranch {
        name: String,
        from_oid: String,
        to_oid: String,
    },
    DeleteRemoteBranch {
        remote: String,
        branch: String,
        oid: String,
    },
    CheckoutBranch {
        name: String,
        oid: String,
    },
    CreateAndCheckoutBranch {
        name: String,
        reference: String,
        oid: String,
    },
    CreateBranch {
        name: String,
        reference: Option<String>,
        oid: String,
        checkout: bool,
        track: bool,
    },
    Fetch {
        remote: Option<String>,
        #[serde(default)]
        prune: bool,
    },
    Pull {
        source: String,
        oid: String,
        remote: String,
        upstream: String,
    },
    Push {
        source: String,
        oid: String,
        remote: String,
        branch: String,
        set_upstream: bool,
    },
    PushReviewed {
        target: PushTarget,
        lease: PushLease,
        force: bool,
        set_upstream: bool,
    },
    SetUpstream {
        source: String,
        upstream: String,
    },
    UnsetUpstream {
        source: String,
    },
    AddRemote {
        name: String,
        url: String,
    },
    SetRemoteUrl {
        name: String,
        url: String,
    },
    RemoveRemote {
        name: String,
    },
    CreateTag {
        name: String,
        oid: String,
        message: Option<String>,
    },
    DeleteTag {
        name: String,
        oid: String,
    },
    PushTag {
        name: String,
        oid: String,
        remote: String,
    },
    DeleteRemoteTag {
        name: String,
        remote: String,
    },
}

#[cfg(feature = "desktop")]
impl ManageGit {
    pub(crate) fn switches_branch(&self) -> bool {
        matches!(
            self,
            Self::CheckoutBranch { .. }
                | Self::CreateAndCheckoutBranch { .. }
                | Self::CreateBranch { checkout: true, .. }
        )
    }
}

fn clean_worktree(path: &Path) -> Result<bool> {
    Ok(worktree_file_status(path)?.is_empty())
}

fn worktree_commit_can_be_removed(root: &Path, tree: &Worktree) -> Result<bool> {
    if tree.branch.is_some() {
        return Ok(true);
    }
    let checkout_missing = tree.missing || tree.prunable.is_some();
    let Some(oid) = tree.head.as_deref() else {
        return Ok(checkout_missing);
    };
    if checkout_missing
        && !command(
            root,
            [
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{oid}^{{commit}}"),
            ],
        )
        .output()?
        .status
        .success()
    {
        // A missing checkout can still have an administrative record after its commit has expired.
        return Ok(true);
    }
    let references = read(
        root,
        [
            "for-each-ref",
            "--format=%(refname)",
            "--contains",
            oid,
            "refs/heads",
            "refs/remotes",
            "refs/tags",
        ],
    )?;
    Ok(!references.is_empty())
}

fn ancestor(root: &Path, oid: &str, target: &str) -> bool {
    command(root, ["merge-base", "--is-ancestor", oid, target])
        .output()
        .is_ok_and(|output| output.status.success())
}

pub(crate) fn git_management(root: &Path) -> Result<Management> {
    let history = super::history(root)?;
    let trees: Vec<_> = local_worktrees(root)?
        .into_iter()
        .map(|tree| {
            let current = tree.root == root;
            let detached_unreferenced = (tree.available || tree.missing)
                && !worktree_commit_can_be_removed(root, &tree).unwrap_or(false);
            let clean = (tree.available && !tree.main && !current && !tree.locked)
                .then(|| clean_worktree(&tree.root).ok())
                .flatten();
            ManagedTree {
                tree,
                current,
                clean,
                detached_unreferenced,
            }
        })
        .collect();
    let (remote_branches, local): (Vec<_>, Vec<_>) = history
        .branches
        .into_iter()
        .partition(|branch| branch.remote);
    let branches = local
        .into_iter()
        .map(|branch| {
            let worktree = trees
                .iter()
                .find(|entry| entry.tree.occupied_branch() == Some(&branch.reference))
                .map(|entry| entry.tree.root.clone());
            let target = branch
                .tracking
                .as_ref()
                .filter(|tracking| !tracking.gone)
                .map_or("HEAD", |tracking| tracking.reference.as_str());
            let merged = worktree.is_none() && ancestor(root, &branch.oid, target);
            ManagedBranch {
                branch,
                worktree,
                merged,
            }
        })
        .collect();
    let remotes = text(&read(root, ["remote"])?)
        .lines()
        .filter_map(|name| {
            let key = format!("remote.{name}.url");
            let url = read(root, ["config", "--get", &key]).unwrap_or_default();
            Some(GitRemote {
                name: name.into(),
                url: text(&url).trim_end_matches('\n').into(),
            })
        })
        .collect();
    let tags = managed_tags(root)?;
    Ok(Management {
        trees,
        branches,
        remote_branches: Some(remote_branches),
        tags: Some(tags),
        remotes,
    })
}

fn managed_tags(root: &Path) -> Result<Vec<ManagedTag>> {
    let output = read(
        root,
        [
            "for-each-ref",
            "--sort=-creatordate",
            "--format=%(refname:short)%00%(objectname)%00%(*objectname)%00%(objecttype)%00%(*objecttype)%00%(creatordate:unix)%00%(contents:subject)",
            "refs/tags",
        ],
    )?;
    let mut tags = Vec::new();
    for line in text(&output).lines() {
        let mut fields = line.splitn(7, '\0');
        let (
            Some(name),
            Some(objectname),
            Some(peeled),
            Some(objecttype),
            Some(peeled_type),
            Some(created_at),
            Some(subject),
        ) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        )
        else {
            continue;
        };
        let annotated = objecttype == "tag";
        let commit_target = if annotated {
            peeled_type == "commit"
        } else {
            objecttype == "commit"
        };
        if !commit_target {
            continue;
        }
        let oid = if peeled.is_empty() {
            objectname
        } else {
            peeled
        };
        if !object_id(oid) {
            continue;
        }
        let message = annotated
            .then(|| subject.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let created_at = created_at.parse::<i64>().ok();
        tags.push(ManagedTag {
            name: name.to_owned(),
            oid: oid.to_owned(),
            annotated,
            message,
            created_at,
        });
    }
    Ok(tags)
}

fn tag_ref(root: &Path, name: &str) -> Result<String> {
    let reference = format!("refs/tags/{name}");
    ensure!(
        !name.is_empty() && !name.starts_with('-'),
        t!("git.invalid_tag_name")
    );
    read(root, ["check-ref-format", &reference])
        .map_err(|_| anyhow::anyhow!(t!("git.invalid_tag_name")))?;
    Ok(reference)
}

fn branch_ref(root: &Path, name: &str) -> Result<String> {
    let reference = format!("refs/heads/{name}");
    ensure!(
        !name.is_empty() && !name.starts_with('-'),
        t!("git.invalid_branch_name")
    );
    read(root, ["check-ref-format", &reference])
        .map_err(|_| anyhow::anyhow!(t!("git.invalid_branch_name")))?;
    Ok(reference)
}

fn current_checkout(root: &Path, source: &str, oid: &str) -> Result<()> {
    let actual = read(root, ["symbolic-ref", "--quiet", "HEAD"])?;
    ensure!(
        text(&actual).trim_end() == source,
        t!("git.management_changed")
    );
    ensure!(
        super::head(root)?.as_deref() == Some(oid),
        t!("git.management_changed")
    );
    Ok(())
}

fn branch_unchanged(root: &Path, name: &str, oid: &str) -> Result<()> {
    let reference = branch_ref(root, name)?;
    let actual = read(
        root,
        ["rev-parse", "--verify", "--end-of-options", &reference],
    )?;
    ensure!(
        text(&actual).trim_end() == oid,
        t!("git.management_changed")
    );
    Ok(())
}

fn delete_branch_locked(
    root: &Path,
    trees: &[Worktree],
    name: &str,
    oid: &str,
    force: bool,
) -> Result<()> {
    branch_unchanged(root, name, oid)?;
    let reference = format!("refs/heads/{name}");
    ensure!(
        !trees
            .iter()
            .any(|tree| tree.occupied_branch() == Some(&reference)),
        t!("git.branch_checked_out")
    );
    let result = capture_repository(command(
        root,
        ["branch", if force { "-D" } else { "-d" }, "--", name],
    ));
    match result {
        Err(error) if !force && error.to_string().contains("is not fully merged") => {
            anyhow::bail!(t!("git.branch_delete_requires_force"))
        }
        result => result.map(|_| ()),
    }
}

fn delete_branch(root: &Path, name: &str, oid: &str, force: bool) -> Result<()> {
    let _lock = OperationLock::acquire(root)?;
    let trees = local_worktrees(root)?;
    delete_branch_locked(root, &trees, name, oid, force)
}

pub(super) fn resolve_start(root: &Path, start: &str) -> Result<String> {
    let start = format!("{start}^{{commit}}");
    Ok(text(&read(
        root,
        ["rev-parse", "--verify", "--end-of-options", &start],
    )?)
    .trim_end()
    .into())
}

fn checkout_ready(root: &Path) -> Result<()> {
    ensure!(
        !super::commit_state(root)?.blocked,
        t!("git.history_edit_blocked")
    );
    ensure!(
        super::history_edit_progress(root).is_none(),
        t!("git.history_backup_pending")
    );
    Ok(())
}

fn known_remote(root: &Path, name: &str) -> Result<()> {
    ensure!(name != "." && !name.is_empty(), t!("git.remote_required"));
    ensure!(
        text(&read(root, ["remote"])?)
            .lines()
            .any(|candidate| candidate == name),
        t!("git.management_changed")
    );
    Ok(())
}

fn add_tree(root: &Path, path: &str, branch: &str, start: Option<&str>, track: bool) -> Result<()> {
    let _lock = OperationLock::acquire(root)?;
    let reference = branch_ref(root, branch)?;
    let path = Path::new(path);
    let path = if let Ok(suffix) = path.strip_prefix("~") {
        dirs::home_dir()
            .ok_or_else(|| anyhow::anyhow!(t!("git.worktree_absolute_path")))?
            .join(suffix)
    } else {
        path.to_owned()
    };
    ensure!(path.is_absolute(), t!("git.worktree_absolute_path"));
    let path_text = path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!(t!("git.worktree_absolute_path")))?;

    let trees = local_worktrees(root)?;
    let canonical = crate::paths::simplified(&path.canonicalize().unwrap_or_else(|_| path.clone()));
    ensure!(
        !trees
            .iter()
            .any(|tree| { crate::paths::simplified(&tree.root) == canonical }),
        t!("git.worktree_path_in_use")
    );
    match path.metadata() {
        Ok(metadata) => ensure!(
            metadata.is_dir() && fs::read_dir(&path)?.next().is_none(),
            t!("git.worktree_path_in_use")
        ),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            ensure!(
                path.symlink_metadata().is_err(),
                t!("git.worktree_path_in_use")
            );
        }
        Err(error) => return Err(error.into()),
    }

    if let Some(start) = start {
        let exists = command(
            root,
            [
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &reference,
            ],
        )
        .output()?
        .status
        .success();
        ensure!(!exists, t!("git.worktree_branch_exists"));
        let oid = resolve_start(root, start)
            .map_err(|_| anyhow::anyhow!(t!("git.worktree_invalid_start")))?;
        let (tracking, target) = if track {
            ensure!(
                start.starts_with("refs/remotes/"),
                t!("git.worktree_invalid_start")
            );
            ("--track", start)
        } else {
            ("--no-track", oid.as_str())
        };
        read(
            root,
            [
                "worktree", "add", tracking, "-b", branch, "--", path_text, target,
            ],
        )?;
    } else {
        ensure!(
            trees
                .iter()
                .all(|tree| tree.occupied_branch() != Some(&reference)),
            t!("git.branch_checked_out")
        );
        resolve_start(root, &reference)
            .map_err(|_| anyhow::anyhow!(t!("git.worktree_branch_unavailable")))?;
        read(
            root,
            [
                "worktree",
                "add",
                "--no-guess-remote",
                "--",
                path_text,
                branch,
            ],
        )?;
    }
    Ok(())
}

pub(crate) fn manage_git(root: &Path, operation: ManageGit) -> Result<()> {
    use ManageGit::*;
    match operation {
        AddTree {
            path,
            branch,
            start,
        } => add_tree(root, &path, &branch, start.as_deref(), false)?,
        AddTrackedTree {
            path,
            branch,
            upstream,
        } => add_tree(root, &path, &branch, Some(&upstream), true)?,
        RemoveTree {
            path,
            reference,
            mode,
        } => {
            let tree = local_worktrees(root)?
                .into_iter()
                .find(|tree| tree.root == path && tree.reference == reference)
                .ok_or_else(|| anyhow::anyhow!(t!("git.management_changed")))?;
            ensure!(
                !tree.main
                    && tree.root != root
                    && !tree.locked
                    && match mode {
                        WorktreeRemoval::MissingDirectory => tree.missing,
                        WorktreeRemoval::Clean | WorktreeRemoval::Discard => tree.available,
                    },
                t!("git.management_changed")
            );
            ensure!(
                worktree_commit_can_be_removed(root, &tree)?,
                t!("git.worktree_unreferenced_head")
            );
            if mode == WorktreeRemoval::Clean {
                ensure!(clean_worktree(&path)?, t!("git.worktree_contains_files"));
            }
            remove_worktree(root, &path, mode == WorktreeRemoval::Discard)?;
        }
        RemoveReviewedTree(preview) => apply_worktree_removal(root, &preview)?,
        LockTree { path, locked } => {
            let tree = local_worktrees(root)?
                .into_iter()
                .find(|tree| tree.root == path)
                .ok_or_else(|| anyhow::anyhow!(t!("git.management_changed")))?;
            ensure!(
                tree.available && !tree.main && tree.locked != locked,
                t!("git.management_changed")
            );
            read(
                root,
                [
                    std::ffi::OsStr::new("worktree"),
                    if locked { "lock" } else { "unlock" }.as_ref(),
                    "--".as_ref(),
                    path.as_os_str(),
                ],
            )?;
        }
        AddBranch { name, start } => {
            branch_ref(root, &name)?;
            let oid = resolve_start(root, &start)?;
            read(root, ["branch", "--no-track", "--", &name, &oid])?;
        }
        RenameBranch {
            name,
            new_name,
            oid,
        } => {
            let _lock = OperationLock::acquire(root)?;
            branch_unchanged(root, &name, &oid)?;
            branch_ref(root, &new_name)?;
            read(root, ["branch", "--move", "--", &name, &new_name])?;
        }
        DeleteBranch { name, oid } => delete_branch(root, &name, &oid, false)?,
        ForceDeleteBranch { name, oid } => delete_branch(root, &name, &oid, true)?,
        DeleteBranches { branches } => {
            let _lock = OperationLock::acquire(root)?;
            ensure!(!branches.is_empty(), t!("git.management_changed"));
            let trees = local_worktrees(root)?;
            let mut seen = HashSet::with_capacity(branches.len());
            for (name, oid, _) in &branches {
                ensure!(seen.insert(name.as_str()), t!("git.management_changed"));
                branch_unchanged(root, name, oid)?;
                let reference = format!("refs/heads/{name}");
                ensure!(
                    !trees
                        .iter()
                        .any(|tree| tree.occupied_branch() == Some(&reference)),
                    t!("git.branch_checked_out")
                );
            }
            for (name, oid, force) in &branches {
                delete_branch_locked(root, &trees, name, oid, *force)?;
            }
        }
        FastForwardBranch {
            name,
            oid,
            upstream,
        } => {
            let _lock = OperationLock::acquire(root)?;
            branch_unchanged(root, &name, &oid)?;
            let reference = format!("refs/heads/{name}");
            ensure!(
                !local_worktrees(root)?
                    .iter()
                    .any(|tree| tree.occupied_branch() == Some(&reference)),
                t!("git.branch_checked_out")
            );
            ensure!(
                upstream.starts_with("refs/remotes/") || upstream.starts_with("refs/heads/"),
                t!("git.invalid_branch_name")
            );
            let target = resolve_start(root, &upstream)?;
            ensure!(
                ancestor(root, &oid, &target),
                t!("git.branch_fast_forward_diverged")
            );
            if oid != target {
                read(
                    root,
                    [
                        "update-ref",
                        "-m",
                        &format!("stroll: fast-forward {reference}"),
                        &reference,
                        &target,
                        &oid,
                    ],
                )?;
            }
        }
        MoveBranch {
            name,
            from_oid,
            to_oid,
        } => {
            let _lock = OperationLock::acquire(root)?;
            branch_unchanged(root, &name, &from_oid)?;
            let reference = format!("refs/heads/{name}");
            ensure!(
                !local_worktrees(root)?
                    .iter()
                    .any(|tree| tree.occupied_branch() == Some(&reference)),
                t!("git.branch_checked_out")
            );
            ensure!(
                object_id(&to_oid) && resolve_start(root, &to_oid)? == to_oid,
                t!("git.invalid_commit_id")
            );
            read(
                root,
                [
                    "update-ref",
                    "-m",
                    &format!("stroll: move {reference}"),
                    &reference,
                    &to_oid,
                    &from_oid,
                ],
            )?;
        }
        DeleteRemoteBranch {
            remote,
            branch,
            oid,
        } => {
            known_remote(root, &remote)?;
            let target = branch_ref(root, &branch)?;
            ensure!(object_id(&oid), t!("git.invalid_commit_id"));
            read(
                root,
                [
                    "push",
                    "--no-mirror",
                    "--no-follow-tags",
                    "--recurse-submodules=no",
                    &format!("--force-with-lease={target}:{oid}"),
                    "--",
                    &remote,
                    &format!(":{target}"),
                ],
            )?;
        }
        CheckoutBranch { name, oid } => {
            let _lock = OperationLock::acquire(root)?;
            checkout_ready(root)?;
            branch_unchanged(root, &name, &oid)?;
            capture_repository(command(
                root,
                [
                    "checkout",
                    "--no-guess",
                    "--no-overwrite-ignore",
                    "--no-recurse-submodules",
                    &name,
                    "--",
                ],
            ))?;
        }
        CreateAndCheckoutBranch {
            name,
            reference,
            oid,
        } => {
            let _lock = OperationLock::acquire(root)?;
            checkout_ready(root)?;
            branch_ref(root, &name)?;
            let track = reference.starts_with("refs/remotes/");
            ensure!(
                (track || reference.starts_with("refs/heads/"))
                    && object_id(&oid)
                    && resolve_start(root, &reference)? == oid,
                t!("git.management_changed")
            );
            capture_repository(command(
                root,
                [
                    "checkout",
                    "--no-guess",
                    "--no-overwrite-ignore",
                    "--no-recurse-submodules",
                    if track { "--track" } else { "--no-track" },
                    "-b",
                    &name,
                    if track { &reference } else { &oid },
                    "--",
                ],
            ))?;
        }
        CreateBranch {
            name,
            reference,
            oid,
            checkout,
            track,
        } => {
            let _lock = OperationLock::acquire(root)?;
            if checkout {
                checkout_ready(root)?;
            }
            branch_ref(root, &name)?;
            ensure!(
                object_id(&oid) && resolve_start(root, &oid)? == oid,
                t!("git.management_changed")
            );
            if let Some(reference) = reference.as_deref() {
                ensure!(
                    (reference.starts_with("refs/heads/")
                        || reference.starts_with("refs/remotes/")
                        || reference.starts_with("refs/tags/"))
                        && resolve_start(root, reference)? == oid,
                    t!("git.management_changed")
                );
            }
            if track {
                ensure!(
                    reference
                        .as_deref()
                        .is_some_and(|reference| reference.starts_with("refs/remotes/")),
                    t!("git.management_changed")
                );
            }
            let target = if track {
                reference.as_deref().unwrap()
            } else {
                oid.as_str()
            };
            let tracking = if track { "--track" } else { "--no-track" };
            if checkout {
                capture_repository(command(
                    root,
                    [
                        "checkout",
                        "--no-guess",
                        "--no-overwrite-ignore",
                        "--no-recurse-submodules",
                        tracking,
                        "-b",
                        &name,
                        target,
                        "--",
                    ],
                ))?;
            } else {
                capture_repository(command(root, ["branch", tracking, "--", &name, target]))?;
            }
        }
        Fetch { remote, prune } => {
            let mut args = vec!["fetch"];
            if remote.is_none() {
                args.push("--all");
            }
            if prune {
                args.push("--prune");
            }
            args.push("--no-recurse-submodules");
            if let Some(remote) = remote.as_deref() {
                known_remote(root, remote)?;
                args.push("--");
                args.push(remote);
            }
            read(root, args)?;
        }
        Pull {
            source,
            oid,
            remote,
            upstream,
        } => {
            current_checkout(root, &source, &oid)?;
            let configured = branch_tracking(root, &source)?;
            ensure!(
                configured.is_some_and(|item| item.remote == remote && item.reference == upstream),
                t!("git.management_changed")
            );
            ensure!(
                super::history_edit_progress(root).is_none(),
                t!("git.management_changed")
            );
            manage_git(
                root,
                Fetch {
                    remote: Some(remote),
                    prune: false,
                },
            )?;
            current_checkout(root, &source, &oid)?;
            let target = resolve_start(root, &upstream)?;
            read(
                root,
                [
                    "merge",
                    "--ff-only",
                    "--no-autostash",
                    "--no-edit",
                    "--",
                    &target,
                ],
            )?;
        }
        Push {
            source,
            oid,
            remote,
            branch,
            set_upstream,
        } => {
            current_checkout(root, &source, &oid)?;
            known_remote(root, &remote)?;
            let target = branch_ref(root, &branch)?;
            let from = if set_upstream {
                source.as_str()
            } else {
                oid.as_str()
            };
            let refspec = format!("{from}:{target}");
            if set_upstream {
                read(
                    root,
                    [
                        "push",
                        "--porcelain",
                        "--set-upstream",
                        "--",
                        &remote,
                        &refspec,
                    ],
                )?;
            } else {
                read(root, ["push", "--porcelain", "--", &remote, &refspec])?;
            }
        }
        PushReviewed {
            target,
            lease,
            force,
            set_upstream,
        } => {
            push_reviewed(root, target, lease, force, set_upstream)?;
        }
        SetUpstream { source, upstream } => {
            let name = source
                .strip_prefix("refs/heads/")
                .ok_or_else(|| anyhow::anyhow!(t!("git.invalid_branch_name")))?;
            branch_ref(root, name)?;
            ensure!(
                upstream.starts_with("refs/remotes/"),
                t!("git.remote_required")
            );
            read(root, ["branch", "--set-upstream-to", &upstream, "--", name])?;
        }
        UnsetUpstream { source } => {
            let name = source
                .strip_prefix("refs/heads/")
                .ok_or_else(|| anyhow::anyhow!(t!("git.invalid_branch_name")))?;
            branch_ref(root, name)?;
            read(root, ["branch", "--unset-upstream", "--", name])?;
        }
        AddRemote { name, url } => {
            ensure!(
                !name.starts_with('-') && !url.is_empty(),
                t!("git.remote_required")
            );
            read(root, ["remote", "add", "--", &name, &url])?;
        }
        SetRemoteUrl { name, url } => {
            known_remote(root, &name)?;
            ensure!(!url.is_empty(), t!("git.remote_required"));
            read(root, ["remote", "set-url", "--", &name, &url])?;
        }
        RemoveRemote { name } => {
            known_remote(root, &name)?;
            read(root, ["remote", "remove", "--", &name])?;
        }
        CreateTag { name, oid, message } => {
            let _lock = OperationLock::acquire(root)?;
            let reference = tag_ref(root, &name)?;
            ensure!(
                object_id(&oid) && resolve_start(root, &oid).ok().as_deref() == Some(oid.as_str()),
                t!("git.invalid_commit_id")
            );
            let exists = command(
                root,
                [
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    "--end-of-options",
                    &reference,
                ],
            )
            .output()?
            .status
            .success();
            ensure!(!exists, t!("git.tag_exists"));
            if let Some(message) = message.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
                use std::io::{Seek as _, Write as _};
                let mut file = tempfile::tempfile()?;
                file.write_all(message.as_bytes())?;
                file.rewind()?;
                let mut cmd = command(root, ["tag", "-a", "-F", "-", "--", &name, &oid]);
                cmd.stdin(file);
                capture_repository(cmd)?;
            } else {
                capture_repository(command(root, ["tag", "--", &name, &oid]))?;
            }
        }
        DeleteTag { name, oid } => {
            let _lock = OperationLock::acquire(root)?;
            let reference = tag_ref(root, &name)?;
            ensure!(
                resolve_start(root, &reference).ok().as_deref() == Some(oid.as_str()),
                t!("git.management_changed")
            );
            capture_repository(command(root, ["tag", "-d", "--", &name]))?;
        }
        PushTag { name, oid, remote } => {
            known_remote(root, &remote)?;
            let reference = tag_ref(root, &name)?;
            ensure!(
                resolve_start(root, &reference).ok().as_deref() == Some(oid.as_str()),
                t!("git.management_changed")
            );
            read(
                root,
                [
                    "push",
                    "--no-mirror",
                    "--recurse-submodules=no",
                    "--",
                    &remote,
                    &format!("{reference}:{reference}"),
                ],
            )?;
        }
        DeleteRemoteTag { name, remote } => {
            known_remote(root, &remote)?;
            let reference = tag_ref(root, &name)?;
            let endpoint = push_endpoint(root, &remote)?;
            let output = read(root, ["ls-remote", "--tags", "--", &endpoint, &reference])?;
            let remote_oid = text(&output)
                .lines()
                .find_map(|line| {
                    let (oid, advertised) = line.split_once('\t')?;
                    (advertised == reference && object_id(oid)).then_some(oid)
                })
                .ok_or_else(|| {
                    anyhow::anyhow!(t!("git.remote_tag_missing", tag = name, remote = remote))
                })?
                .to_owned();
            read(
                root,
                [
                    "push",
                    "--no-mirror",
                    "--recurse-submodules=no",
                    &format!("--force-with-lease={reference}:{remote_oid}"),
                    "--",
                    &remote,
                    &format!(":{reference}"),
                ],
            )?;
        }
    }
    Ok(())
}

pub(crate) fn branch_tracking(root: &Path, reference: &str) -> Result<Option<Tracking>> {
    read_branch_tracking(root, reference, "%(upstream:track,nobracket)")
}

fn read_branch_tracking(root: &Path, reference: &str, status: &str) -> Result<Option<Tracking>> {
    let format = format!(
        "--format=%(refname)%00%(upstream)%00%(upstream:remotename)%00%(upstream:remoteref)%00{status}"
    );
    let bytes = read(root, ["for-each-ref", &format, "--", reference])?;
    for line in text(&bytes).lines() {
        if let [actual, upstream, remote, target, status] =
            line.split('\0').collect::<Vec<_>>().as_slice()
            && *actual == reference
        {
            return Ok(Tracking::parse(upstream, remote, target, status));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(root: &Path, args: &[&str]) -> String {
        let output = command(root, args).output().unwrap();
        assert!(
            output.status.success(),
            "git {:?}: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    #[test]
    fn create_branch_handles_commits_tags_tracking_and_unset_upstream() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        fs::create_dir(&root).unwrap();
        git(&root, &["init", "-qb", "main"]);
        git(&root, &["commit", "--allow-empty", "-qm", "First"]);
        let first = git(&root, &["rev-parse", "HEAD"]);
        git(&root, &["tag", "v1.0"]);
        git(&root, &["commit", "--allow-empty", "-qm", "Second"]);
        let second = git(&root, &["rev-parse", "HEAD"]);
        git(&root, &["remote", "add", "origin", "."]);
        git(&root, &["update-ref", "refs/remotes/origin/main", &second]);

        // Create from a historical commit without checking out.
        manage_git(
            &root,
            ManageGit::CreateBranch {
                name: "from-commit-stay".into(),
                reference: None,
                oid: first.clone(),
                checkout: false,
                track: false,
            },
        )
        .unwrap();
        assert_eq!(git(&root, &["branch", "--show-current"]), "main");
        assert_eq!(
            git(&root, &["rev-parse", "refs/heads/from-commit-stay"]),
            first
        );

        // Create from a tag and check out.
        manage_git(
            &root,
            ManageGit::CreateBranch {
                name: "from-tag".into(),
                reference: Some("refs/tags/v1.0".into()),
                oid: first.clone(),
                checkout: true,
                track: false,
            },
        )
        .unwrap();
        assert_eq!(git(&root, &["branch", "--show-current"]), "from-tag");
        assert_eq!(git(&root, &["rev-parse", "HEAD"]), first);

        // Create from remote branch without tracking.
        manage_git(
            &root,
            ManageGit::CreateBranch {
                name: "feat-no-track".into(),
                reference: Some("refs/remotes/origin/main".into()),
                oid: second.clone(),
                checkout: true,
                track: false,
            },
        )
        .unwrap();
        assert_eq!(git(&root, &["branch", "--show-current"]), "feat-no-track");
        assert!(
            branch_tracking(&root, "refs/heads/feat-no-track")
                .unwrap()
                .is_none()
        );

        // Create from remote branch with tracking, without checking out.
        manage_git(
            &root,
            ManageGit::CreateBranch {
                name: "feat-tracked".into(),
                reference: Some("refs/remotes/origin/main".into()),
                oid: second.clone(),
                checkout: false,
                track: true,
            },
        )
        .unwrap();
        assert_eq!(git(&root, &["branch", "--show-current"]), "feat-no-track");
        assert_eq!(
            branch_tracking(&root, "refs/heads/feat-tracked")
                .unwrap()
                .map(|t| t.reference),
            Some("refs/remotes/origin/main".into())
        );

        // Unset upstream tracking.
        manage_git(
            &root,
            ManageGit::UnsetUpstream {
                source: "refs/heads/feat-tracked".into(),
            },
        )
        .unwrap();
        assert!(
            branch_tracking(&root, "refs/heads/feat-tracked")
                .unwrap()
                .is_none()
        );
    }

    fn init_repo_with_bare_origin(dir: &Path) -> (PathBuf, PathBuf) {
        let remote = dir.path_buf("origin.git");
        let root = dir.path_buf("repo");
        fs::create_dir(&remote).unwrap();
        git(&remote, &["init", "--bare", "-qb", "main"]);
        fs::create_dir(&root).unwrap();
        git(&root, &["init", "-qb", "main"]);
        git(&root, &["config", "user.name", "Tester"]);
        git(&root, &["config", "user.email", "tester@example.invalid"]);
        git(&root, &["config", "commit.gpgsign", "false"]);
        fs::write(root.join("file.txt"), "one\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", "First"]);
        git(
            &root,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git(&root, &["push", "-qu", "origin", "main"]);
        (root, remote)
    }

    trait PathJoinExt {
        fn path_buf(&self, name: &str) -> PathBuf;
    }

    impl PathJoinExt for Path {
        fn path_buf(&self, name: &str) -> PathBuf {
            self.join(name)
        }
    }

    #[test]
    fn push_arbitrary_branch_and_commit_oid() {
        let dir = tempfile::tempdir().unwrap();
        let (root, remote) = init_repo_with_bare_origin(dir.path());
        let first = git(&root, &["rev-parse", "HEAD"]);
        git(&root, &["checkout", "-qb", "topic"]);
        fs::write(root.join("topic.txt"), "topic\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", "Topic commit"]);
        let topic_oid = git(&root, &["rev-parse", "HEAD"]);
        git(&root, &["checkout", "-q", "main"]);

        // Push non-checked-out local branch `topic`.
        let options = push_options(&root, "refs/heads/topic").unwrap();
        assert_eq!(options.remote.as_deref(), Some("origin"));
        assert_eq!(options.branch, "topic");
        assert!(options.set_upstream);

        let target = PushTarget {
            source: "refs/heads/topic".into(),
            oid: topic_oid.clone(),
            remote: "origin".into(),
            branch: "topic".into(),
        };
        let preview = preview_push(
            &root,
            PushPreviewRequest {
                target: target.clone(),
                include_branches: false,
            },
        )
        .unwrap();
        assert_eq!(preview.outgoing.len(), 1);
        manage_git(
            &root,
            ManageGit::PushReviewed {
                target,
                lease: preview.lease,
                force: false,
                set_upstream: true,
            },
        )
        .unwrap();
        assert_eq!(git(&remote, &["rev-parse", "refs/heads/topic"]), topic_oid);
        assert_eq!(git(&root, &["branch", "--show-current"]), "main");
        assert_eq!(
            branch_tracking(&root, "refs/heads/topic")
                .unwrap()
                .map(|t| t.reference),
            Some("refs/remotes/origin/topic".into())
        );

        // Push arbitrary commit OID without a source branch.
        let commit_options = push_options(&root, "").unwrap();
        assert_eq!(commit_options.remote.as_deref(), Some("origin"));
        assert_eq!(commit_options.branch, "main");
        assert!(!commit_options.set_upstream);

        let commit_target = PushTarget {
            source: String::new(),
            oid: first.clone(),
            remote: "origin".into(),
            branch: "archived".into(),
        };
        let commit_preview = preview_push(
            &root,
            PushPreviewRequest {
                target: commit_target.clone(),
                include_branches: false,
            },
        )
        .unwrap();
        // Cannot set upstream when pushing a commit without a local branch.
        let err = manage_git(
            &root,
            ManageGit::PushReviewed {
                target: commit_target.clone(),
                lease: commit_preview.lease.clone(),
                force: false,
                set_upstream: true,
            },
        )
        .unwrap_err();
        assert_eq!(err.to_string(), t!("git.invalid_branch_name"));

        manage_git(
            &root,
            ManageGit::PushReviewed {
                target: commit_target,
                lease: commit_preview.lease,
                force: false,
                set_upstream: false,
            },
        )
        .unwrap();
        assert_eq!(git(&remote, &["rev-parse", "refs/heads/archived"]), first);
    }

    #[test]
    fn fast_forward_non_checked_out_branch_and_guards() {
        let dir = tempfile::tempdir().unwrap();
        let (root, remote) = init_repo_with_bare_origin(dir.path());
        let first = git(&root, &["rev-parse", "HEAD"]);
        git(&root, &["branch", "topic", &first]);
        git(&root, &["branch", "diverged", &first]);
        git(&root, &["checkout", "-qb", "work"]);
        fs::write(root.join("next.txt"), "next\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", "Second"]);
        let second = git(&root, &["rev-parse", "HEAD"]);
        git(&root, &["push", "-q", "origin", "HEAD:refs/heads/topic"]);
        git(&root, &["fetch", "-q", "origin"]);

        // Fast-forward non-checked-out `topic` to `refs/remotes/origin/topic`.
        manage_git(
            &root,
            ManageGit::FastForwardBranch {
                name: "topic".into(),
                oid: first.clone(),
                upstream: "refs/remotes/origin/topic".into(),
            },
        )
        .unwrap();
        assert_eq!(git(&root, &["rev-parse", "refs/heads/topic"]), second);

        // Diverged branch cannot be fast-forwarded.
        git(&root, &["checkout", "-q", "diverged"]);
        fs::write(root.join("div.txt"), "div\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", "Diverged"]);
        let diverged_oid = git(&root, &["rev-parse", "HEAD"]);
        git(&root, &["checkout", "-q", "main"]);
        let err = manage_git(
            &root,
            ManageGit::FastForwardBranch {
                name: "diverged".into(),
                oid: diverged_oid,
                upstream: "refs/remotes/origin/topic".into(),
            },
        )
        .unwrap_err();
        assert_eq!(err.to_string(), t!("git.branch_fast_forward_diverged"));

        // Occupied branch cannot be fast-forwarded.
        let main_oid = git(&root, &["rev-parse", "refs/heads/main"]);
        let err = manage_git(
            &root,
            ManageGit::FastForwardBranch {
                name: "main".into(),
                oid: main_oid,
                upstream: "refs/remotes/origin/topic".into(),
            },
        )
        .unwrap_err();
        assert_eq!(err.to_string(), t!("git.branch_checked_out"));
        let _ = remote;
    }

    #[test]
    fn delete_remote_branch_and_fetch_prune() {
        let dir = tempfile::tempdir().unwrap();
        let (root, remote) = init_repo_with_bare_origin(dir.path());
        let first = git(&root, &["rev-parse", "HEAD"]);
        git(&root, &["push", "-q", "origin", "HEAD:refs/heads/feature"]);
        git(&root, &["push", "-q", "origin", "HEAD:refs/heads/stale"]);
        git(&root, &["fetch", "-q", "origin"]);

        // Lease mismatch fails when remote moved.
        git(
            &root,
            &["commit", "--allow-empty", "-qm", "Advance feature"],
        );
        let advanced = git(&root, &["rev-parse", "HEAD"]);
        git(&root, &["push", "-q", "origin", "HEAD:refs/heads/feature"]);
        assert!(
            manage_git(
                &root,
                ManageGit::DeleteRemoteBranch {
                    remote: "origin".into(),
                    branch: "feature".into(),
                    oid: first.clone(),
                },
            )
            .is_err()
        );
        assert_eq!(git(&remote, &["rev-parse", "refs/heads/feature"]), advanced);

        // Matching OID deletes the remote branch.
        manage_git(
            &root,
            ManageGit::DeleteRemoteBranch {
                remote: "origin".into(),
                branch: "feature".into(),
                oid: advanced,
            },
        )
        .unwrap();
        assert!(
            command(&remote, &["rev-parse", "--verify", "refs/heads/feature"])
                .output()
                .unwrap()
                .status
                .code()
                != Some(0)
        );

        // Delete `stale` on remote, then Fetch with prune removes tracking ref.
        git(&remote, &["branch", "-D", "stale"]);
        assert!(
            command(
                &root,
                &["rev-parse", "--verify", "refs/remotes/origin/stale"]
            )
            .output()
            .unwrap()
            .status
            .status_success()
        );
        manage_git(
            &root,
            ManageGit::Fetch {
                remote: Some("origin".into()),
                prune: true,
            },
        )
        .unwrap();
        assert!(
            !command(
                &root,
                &["rev-parse", "--verify", "refs/remotes/origin/stale"]
            )
            .output()
            .unwrap()
            .status
            .success()
        );
    }

    trait ExitStatusExt {
        fn status_success(self) -> bool;
    }

    impl ExitStatusExt for std::process::ExitStatus {
        fn status_success(self) -> bool {
            self.success()
        }
    }

    #[test]
    fn bulk_delete_branches_is_atomic_on_validation_and_deletes_eligible() {
        let dir = tempfile::tempdir().unwrap();
        let (root, _) = init_repo_with_bare_origin(dir.path());
        let first = git(&root, &["rev-parse", "HEAD"]);
        git(&root, &["branch", "merged-b", &first]);
        git(&root, &["checkout", "-qb", "gone-b"]);
        git(&root, &["commit", "--allow-empty", "-qm", "Unmerged"]);
        let gone_oid = git(&root, &["rev-parse", "HEAD"]);
        git(&root, &["checkout", "-q", "main"]);

        // Atomic validation failure when one branch is checked out (`main`): nothing deleted.
        let err = manage_git(
            &root,
            ManageGit::DeleteBranches {
                branches: vec![
                    ("merged-b".into(), first.clone(), false),
                    ("main".into(), first.clone(), false),
                ],
            },
        )
        .unwrap_err();
        assert_eq!(err.to_string(), t!("git.branch_checked_out"));
        assert_eq!(git(&root, &["rev-parse", "refs/heads/merged-b"]), first);

        // Delete both `merged-b` (non-force) and `gone-b` (force).
        manage_git(
            &root,
            ManageGit::DeleteBranches {
                branches: vec![
                    ("merged-b".into(), first, false),
                    ("gone-b".into(), gone_oid, true),
                ],
            },
        )
        .unwrap();
        assert!(
            !command(&root, &["rev-parse", "--verify", "refs/heads/merged-b"])
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(
            !command(&root, &["rev-parse", "--verify", "refs/heads/gone-b"])
                .output()
                .unwrap()
                .status
                .success()
        );
    }

    #[test]
    fn move_branch_updates_unoccupied_and_rejects_checked_out() {
        let dir = tempfile::tempdir().unwrap();
        let (root, _) = init_repo_with_bare_origin(dir.path());
        let first = git(&root, &["rev-parse", "HEAD"]);
        git(&root, &["branch", "movable", &first]);
        git(&root, &["commit", "--allow-empty", "-qm", "Second"]);
        let second = git(&root, &["rev-parse", "HEAD"]);

        manage_git(
            &root,
            ManageGit::MoveBranch {
                name: "movable".into(),
                from_oid: first.clone(),
                to_oid: second.clone(),
            },
        )
        .unwrap();
        assert_eq!(git(&root, &["rev-parse", "refs/heads/movable"]), second);

        // Moving backward is also supported for unoccupied branch.
        manage_git(
            &root,
            ManageGit::MoveBranch {
                name: "movable".into(),
                from_oid: second.clone(),
                to_oid: first.clone(),
            },
        )
        .unwrap();
        assert_eq!(git(&root, &["rev-parse", "refs/heads/movable"]), first);

        // Rejects checked-out branch `main`.
        let err = manage_git(
            &root,
            ManageGit::MoveBranch {
                name: "main".into(),
                from_oid: second,
                to_oid: first,
            },
        )
        .unwrap_err();
        assert_eq!(err.to_string(), t!("git.branch_checked_out"));
    }

    #[test]
    fn tag_management_creates_lists_pushes_and_deletes_local_and_remote_tags() {
        let dir = tempfile::tempdir().unwrap();
        let (root, remote) = init_repo_with_bare_origin(dir.path());
        let first = git(&root, &["rev-parse", "HEAD"]);
        git(&root, &["commit", "--allow-empty", "-qm", "Second"]);
        let second = git(&root, &["rev-parse", "HEAD"]);

        // Blob tag should be ignored by managed_tags.
        let blob = git(&root, &["hash-object", "-w", "--stdin"]);
        let _ = blob;
        let tree = git(&root, &["rev-parse", "HEAD^{tree}"]);
        git(&root, &["tag", "non-commit-tag", &tree]);

        // Lightweight tag.
        manage_git(
            &root,
            ManageGit::CreateTag {
                name: "v0.1.0".into(),
                oid: first.clone(),
                message: None,
            },
        )
        .unwrap();

        // Annotated tag.
        manage_git(
            &root,
            ManageGit::CreateTag {
                name: "v0.2.0".into(),
                oid: second.clone(),
                message: Some("Release 0.2.0".into()),
            },
        )
        .unwrap();

        // Invalid & duplicate tag names fail cleanly.
        assert!(
            manage_git(
                &root,
                ManageGit::CreateTag {
                    name: "-bad".into(),
                    oid: second.clone(),
                    message: None,
                },
            )
            .is_err()
        );
        assert!(
            manage_git(
                &root,
                ManageGit::CreateTag {
                    name: "v0.2.0".into(),
                    oid: second.clone(),
                    message: None,
                },
            )
            .is_err()
        );

        let data = git_management(&root).unwrap();
        let tags = data.tags.as_ref().unwrap();
        assert_eq!(tags.len(), 2);
        let light = tags.iter().find(|t| t.name == "v0.1.0").unwrap();
        assert!(!light.annotated);
        assert_eq!(light.oid, first);
        assert!(light.message.is_none());
        let annot = tags.iter().find(|t| t.name == "v0.2.0").unwrap();
        assert!(annot.annotated);
        assert_eq!(annot.oid, second);
        assert_eq!(annot.message.as_deref(), Some("Release 0.2.0"));

        // Push annotated tag and delete from remote.
        manage_git(
            &root,
            ManageGit::PushTag {
                name: "v0.2.0".into(),
                oid: second.clone(),
                remote: "origin".into(),
            },
        )
        .unwrap();
        assert!(
            git(&remote, &["ls-remote", "--tags", ".", "refs/tags/v0.2.0"])
                .contains("refs/tags/v0.2.0")
        );

        manage_git(
            &root,
            ManageGit::DeleteRemoteTag {
                name: "v0.2.0".into(),
                remote: "origin".into(),
            },
        )
        .unwrap();
        assert!(
            !git(&remote, &["ls-remote", "--tags", ".", "refs/tags/v0.2.0"])
                .contains("refs/tags/v0.2.0")
        );
        // Deleting missing remote tag fails cleanly.
        assert!(
            manage_git(
                &root,
                ManageGit::DeleteRemoteTag {
                    name: "v0.2.0".into(),
                    remote: "origin".into(),
                },
            )
            .is_err()
        );

        // Stale OID check on local delete.
        assert!(
            manage_git(
                &root,
                ManageGit::DeleteTag {
                    name: "v0.2.0".into(),
                    oid: first.clone(),
                },
            )
            .is_err()
        );
        manage_git(
            &root,
            ManageGit::DeleteTag {
                name: "v0.2.0".into(),
                oid: second,
            },
        )
        .unwrap();
        assert_eq!(git_management(&root).unwrap().tags.unwrap().len(), 1);
    }
}

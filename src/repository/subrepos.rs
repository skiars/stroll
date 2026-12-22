use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    path::{Path, PathBuf},
};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::{files, git, selection};

const MAX_SCAN_DEPTH: usize = 4;
const MAX_VISITED_DIRS: usize = 4096;

const SKIPPED_DIRS: &[&str] = &[
    "node_modules",
    "target",
    ".venv",
    "venv",
    "__pycache__",
    "dist",
    "build",
    ".next",
    ".nuxt",
    ".cargo",
    ".gradle",
    ".cache",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum SubRepoKind {
    Submodule,
    Nested,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SubRepository {
    pub rel_path: PathBuf,
    pub kind: SubRepoKind,
    pub branch: String,
    pub changed_count: usize,
}

impl SubRepository {
    #[cfg(any(feature = "desktop", test))]
    pub(crate) fn display_path(&self) -> String {
        self.rel_path
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/")
    }
}

/// Scans submodules (gitlink mode `160000`) and plain nested Git repositories under `root`.
///
/// Does not filter out `.gitignore`-d directories because nested repositories are commonly
/// ignored by the parent repository. Uninitialized/empty submodules and linked worktrees in
/// subdirectories are skipped.
pub(crate) fn scan_subrepositories(root: &Path) -> Result<Vec<SubRepository>> {
    let mut found = BTreeMap::<String, (PathBuf, SubRepoKind)>::new();

    // Track 1: initialized gitlinks (submodules) from the parent index.
    for rel in submodule_gitlinks(root) {
        let abs = root.join(&rel);
        if abs.is_dir() && selection::is_repository_root(&abs) {
            let key = normalize_rel_path(&rel);
            found.insert(key, (rel, SubRepoKind::Submodule));
        }
    }

    // Track 2: bounded BFS for nested `.git` directories or `gitdir:` files.
    let parent_common = selection::common_dir(root).ok();
    let mut visited = 0usize;
    let mut queue = VecDeque::new();
    queue.push_back((root.to_owned(), PathBuf::new(), 0usize));

    while let Some((dir, rel, depth)) = queue.pop_front() {
        if depth >= MAX_SCAN_DEPTH || visited >= MAX_VISITED_DIRS {
            continue;
        }
        visited += 1;
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut child_dirs = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name == ".git" {
                continue;
            }
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if SKIPPED_DIRS.contains(&name_str) {
                continue;
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() || !file_type.is_dir() {
                continue;
            }
            let child_abs = entry.path();
            let child_rel = rel.join(&name);
            child_dirs.push((child_abs, child_rel));
        }
        child_dirs.sort_by(|a, b| a.1.cmp(&b.1));

        for (child_abs, child_rel) in child_dirs {
            let key = normalize_rel_path(&child_rel);
            if !found.contains_key(&key) && child_abs.join(".git").symlink_metadata().is_ok() {
                // Linked worktrees use a gitfile whose target admin dir contains `commondir`.
                // Skip them entirely without descending so copies inside are not surfaced.
                if is_linked_worktree(&child_abs) {
                    continue;
                }
                if selection::is_repository_root(&child_abs) {
                    if parent_common.is_some()
                        && selection::common_dir(&child_abs).ok() == parent_common
                    {
                        continue;
                    }
                    found.insert(key, (child_rel.clone(), SubRepoKind::Nested));
                }
            }
            if depth + 1 < MAX_SCAN_DEPTH {
                queue.push_back((child_abs, child_rel, depth + 1));
            }
        }
    }

    let mut result = Vec::with_capacity(found.len());
    for (_, (rel_path, kind)) in found {
        let sub_root = root.join(&rel_path);
        let branch = files::branch(&sub_root);
        let changed_count = crate::git::worktree_status_at(&sub_root)
            .map(|status| status.len())
            .unwrap_or(0);
        result.push(SubRepository {
            rel_path,
            kind,
            branch,
            changed_count,
        });
    }
    Ok(result)
}

/// Returns the innermost subrepository containing `workspace_path` and the relative path inside it.
#[cfg(any(feature = "desktop", test))]
pub(crate) fn resolve_subrepo_owner<'a>(
    subrepos: &'a [SubRepository],
    workspace_path: &Path,
) -> Option<(&'a SubRepository, PathBuf)> {
    subrepos
        .iter()
        .filter_map(|sub| {
            let inner = workspace_path.strip_prefix(&sub.rel_path).ok()?;
            (!inner.as_os_str().is_empty()).then(|| (sub, inner.to_owned()))
        })
        .max_by_key(|(sub, _)| sub.rel_path.components().count())
}

fn is_linked_worktree(dir: &Path) -> bool {
    let dot_git = dir.join(".git");
    let Ok(meta) = dot_git.symlink_metadata() else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    let Ok(text) = fs::read_to_string(&dot_git) else {
        return false;
    };
    let Some(target) = text
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("gitdir:"))
        .map(str::trim)
    else {
        return false;
    };
    if target.is_empty() {
        return false;
    }
    let target = Path::new(target);
    let gitdir = if target.is_absolute() {
        target.to_path_buf()
    } else {
        dir.join(target)
    };
    gitdir.join("commondir").is_file()
}

fn normalize_rel_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/")
}

fn submodule_gitlinks(root: &Path) -> BTreeSet<PathBuf> {
    let mut paths = BTreeSet::new();
    let Ok(output) = git(root, &["ls-files", "--stage", "-z"]) else {
        return paths;
    };
    for record in output.split(|&byte| byte == 0) {
        let Some(rest) = record.strip_prefix(b"160000 ") else {
            continue;
        };
        let Some(tab) = rest.iter().position(|&byte| byte == b'\t') else {
            continue;
        };
        let Ok(raw_path) = std::str::from_utf8(&rest[tab + 1..]) else {
            continue;
        };
        if !raw_path.is_empty() {
            paths.insert(PathBuf::from(raw_path));
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn run_git(dir: &Path, args: &[&str]) -> Result<()> {
        let output = Command::new("git").current_dir(dir).args(args).output()?;
        anyhow::ensure!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    fn init_repo(dir: &Path) -> Result<()> {
        fs::create_dir_all(dir)?;
        run_git(dir, &["init", "-qb", "main"])?;
        run_git(dir, &["config", "user.name", "Test"])?;
        run_git(dir, &["config", "user.email", "test@example.invalid"])?;
        run_git(dir, &["config", "commit.gpgSign", "false"])?;
        fs::write(dir.join("README.md"), "hello\n")?;
        run_git(dir, &["add", "."])?;
        run_git(dir, &["commit", "-qm", "init"])?;
        Ok(())
    }

    #[test]
    fn scans_empty_repo_returns_empty() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        init_repo(&root)?;
        assert!(scan_subrepositories(&root)?.is_empty());
        Ok(())
    }

    #[test]
    fn scans_submodules_nested_ignored_and_skips_heavy_dirs() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("parent");
        init_repo(&root)?;

        // Prepare external repo for submodule.
        let sub_origin = temp.path().join("sub-origin");
        init_repo(&sub_origin)?;

        // Add initialized submodule.
        run_git(
            &root,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                sub_origin.to_str().unwrap(),
                "vendor/sub",
            ],
        )?;
        run_git(&root, &["commit", "-qm", "add submodule"])?;

        // Modify a file inside the initialized submodule.
        fs::write(root.join("vendor/sub/README.md"), "modified\n")?;

        // Add an uninitialized submodule gitlink (empty directory) — should be skipped.
        let uninit_oid = String::from_utf8(
            Command::new("git")
                .current_dir(&sub_origin)
                .args(["rev-parse", "HEAD"])
                .output()?
                .stdout,
        )?;
        run_git(
            &root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{},vendor/uninit", uninit_oid.trim()),
            ],
        )?;
        fs::create_dir_all(root.join("vendor/uninit"))?;

        // Add a plain nested git repo.
        init_repo(&root.join("packages/nested"))?;

        // Add a .gitignore-d nested git repo — must STILL be discovered!
        fs::write(root.join(".gitignore"), "ignored_repo/\n")?;
        init_repo(&root.join("ignored_repo"))?;

        // Add a nested repo inside node_modules — must be skipped.
        init_repo(&root.join("node_modules/skip_me"))?;

        // Add a nested repo inside a nested repo to test longest-prefix resolution.
        init_repo(&root.join("packages/nested/inner"))?;

        let subrepos = scan_subrepositories(&root)?;
        let summary: Vec<_> = subrepos
            .iter()
            .map(|s| (s.display_path(), s.kind, s.branch.as_str(), s.changed_count))
            .collect();

        assert_eq!(
            summary,
            vec![
                ("ignored_repo".to_owned(), SubRepoKind::Nested, "main", 0),
                ("packages/nested".to_owned(), SubRepoKind::Nested, "main", 0),
                (
                    "packages/nested/inner".to_owned(),
                    SubRepoKind::Nested,
                    "main",
                    0,
                ),
                ("vendor/sub".to_owned(), SubRepoKind::Submodule, "main", 1),
            ]
        );

        let (owner, inner) =
            resolve_subrepo_owner(&subrepos, Path::new("packages/nested/inner/src/lib.rs"))
                .expect("should match innermost subrepo");
        assert_eq!(owner.rel_path, PathBuf::from("packages/nested/inner"));
        assert_eq!(inner, PathBuf::from("src/lib.rs"));

        assert!(resolve_subrepo_owner(&subrepos, Path::new("packages/nested")).is_none());
        assert!(resolve_subrepo_owner(&subrepos, Path::new("README.md")).is_none());
        Ok(())
    }

    #[test]
    fn skips_linked_worktrees_in_subdirectories() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("parent");
        init_repo(&root)?;

        // Add a linked worktree of the parent repository and place a nested repo inside it.
        run_git(
            &root,
            &["worktree", "add", "-q", ".worktrees/wt1", "-b", "wt1"],
        )?;
        init_repo(&root.join(".worktrees/wt1/inner_repo"))?;

        // Add a plain nested repository and a linked worktree of that nested repository.
        let nested = root.join("packages/nested");
        init_repo(&nested)?;
        run_git(
            &nested,
            &["worktree", "add", "-q", ".worktrees/wt2", "-b", "wt2"],
        )?;

        let subrepos = scan_subrepositories(&root)?;
        let summary: Vec<_> = subrepos
            .iter()
            .map(|s| (s.display_path(), s.kind))
            .collect();
        assert_eq!(
            summary,
            vec![("packages/nested".to_owned(), SubRepoKind::Nested)]
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn skips_symlinked_directories() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("parent");
        let outside = temp.path().join("outside");
        init_repo(&root)?;
        init_repo(&outside)?;
        std::os::unix::fs::symlink(&outside, root.join("linked_repo"))?;
        assert!(scan_subrepositories(&root)?.is_empty());
        Ok(())
    }
}

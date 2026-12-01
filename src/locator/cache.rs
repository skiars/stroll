use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

use anyhow::Result;

use crate::repository::{
    Repository, is_markdown, markdown_title::probe_markdown_title_with_meta_at,
};

use super::{Candidate, Priority, valid_path};

#[cfg(feature = "desktop")]
pub(crate) const GLOBAL_PATH_BUDGET_BYTES: usize = 8 * 1024 * 1024;
#[cfg(feature = "desktop")]
pub(crate) const GLOBAL_TITLE_BUDGET_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const PER_REPO_TIER2_MAX_ENTRIES: usize = 25_000;
pub(crate) const PER_REPO_TIER2_MAX_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const PER_REPO_TITLE_MAX_ENTRIES: usize = 8_000;
const FALLBACK_POLL_TTL: Duration = Duration::from_secs(30);

pub(crate) type Catalog = Arc<[Candidate]>;

pub(crate) struct FastSnapshot {
    pub(crate) catalog: Option<Catalog>,
    pub(crate) complete: bool,
    pub(crate) capped: bool,
    pub(crate) needs_tier1: bool,
    pub(crate) needs_tier2: bool,
}

#[derive(Default)]
struct PathCacheState {
    revision: u64,
    tier1: Option<Catalog>,
    tier1_bytes: usize,
    merged: Option<Catalog>,
    merged_bytes: usize,
    tier2_complete: bool,
    tier2_capped: bool,
    stale: bool,
    last_built: Option<Instant>,
    last_used: Option<Instant>,
}

#[derive(Default)]
pub(crate) struct PathCache {
    state: Mutex<PathCacheState>,
    tier1_lock: Mutex<()>,
}

impl PathCache {
    pub(crate) fn load(
        &self,
        repo: &Repository,
        revision: u64,
        cancelled: &impl Fn() -> bool,
    ) -> Result<Catalog> {
        {
            let mut state = self.state.lock().unwrap();
            if state.revision == revision
                && !state.stale
                && state.tier2_complete
                && let Some(merged) = state.merged.clone()
            {
                state.last_used = Some(Instant::now());
                return Ok(merged);
            }
        }
        let tier1 = self.ensure_tier1(repo, revision, cancelled)?;
        if cancelled() || repo.ssh.is_some() {
            return Ok(tier1);
        }
        self.build_tier2(repo, revision, cancelled)
    }

    pub(crate) fn snapshot_fast(&self, revision: u64, watch_active: bool) -> FastSnapshot {
        let mut state = self.state.lock().unwrap();
        state.last_used = Some(Instant::now());
        let age_stale = !watch_active
            && state
                .last_built
                .is_some_and(|t| t.elapsed() >= FALLBACK_POLL_TTL);
        let stale = state.stale || age_stale || state.revision != revision;
        let catalog = state.merged.clone().or_else(|| state.tier1.clone());
        let needs_tier1 = state.tier1.is_none() || stale;
        let needs_tier2 = !state.tier2_complete || stale;
        FastSnapshot {
            catalog,
            complete: state.tier2_complete && !stale,
            capped: state.tier2_capped,
            needs_tier1,
            needs_tier2,
        }
    }

    pub(crate) fn ensure_tier1(
        &self,
        repo: &Repository,
        revision: u64,
        cancelled: &impl Fn() -> bool,
    ) -> Result<Catalog> {
        let _build_guard = self.tier1_lock.lock().unwrap();
        {
            let mut state = self.state.lock().unwrap();
            if !state.stale
                && state.revision == revision
                && let Some(existing) = state.merged.clone().or_else(|| state.tier1.clone())
            {
                state.last_used = Some(Instant::now());
                return Ok(existing);
            }
        }
        let paths: Catalog = if repo.ssh.is_some() {
            #[cfg(feature = "desktop")]
            {
                super::legacy_remote_paths(repo)?.into()
            }
            #[cfg(not(feature = "desktop"))]
            anyhow::bail!("Workspace search runs on the remote helper");
        } else {
            collect_tier1(&repo.root, cancelled)?
        };
        if cancelled() {
            return Ok(paths);
        }
        let bytes = estimate_catalog_bytes(&paths);
        let mut state = self.state.lock().unwrap();
        if state.revision <= revision {
            let remote_complete = repo.ssh.is_some();
            state.revision = revision;
            state.tier1 = Some(paths.clone());
            state.tier1_bytes = bytes;
            state.merged = remote_complete.then(|| paths.clone());
            state.merged_bytes = if remote_complete { bytes } else { 0 };
            state.tier2_complete = remote_complete;
            state.tier2_capped = false;
            state.stale = false;
            let now = Instant::now();
            state.last_built = Some(now);
            state.last_used = Some(now);
        }
        Ok(paths)
    }

    pub(crate) fn build_tier2(
        &self,
        repo: &Repository,
        revision: u64,
        cancelled: &impl Fn() -> bool,
    ) -> Result<Catalog> {
        self.build_tier2_with_limit(
            repo,
            revision,
            PER_REPO_TIER2_MAX_ENTRIES,
            PER_REPO_TIER2_MAX_BYTES,
            cancelled,
        )
    }

    pub(crate) fn build_tier2_with_limit(
        &self,
        repo: &Repository,
        revision: u64,
        max_entries: usize,
        max_bytes: usize,
        cancelled: &impl Fn() -> bool,
    ) -> Result<Catalog> {
        if repo.ssh.is_some() {
            return self.ensure_tier1(repo, revision, cancelled);
        }
        let tier1 = self.ensure_tier1(repo, revision, cancelled)?;
        if cancelled() {
            return Ok(tier1);
        }
        let Some(result) = collect_tier2(&repo.root, &tier1, max_entries, max_bytes, cancelled)?
        else {
            return Ok(tier1);
        };
        let merged_bytes = estimate_catalog_bytes(&result.catalog);
        let mut state = self.state.lock().unwrap();
        if state.revision == revision && !state.stale {
            state.merged = Some(result.catalog.clone());
            state.merged_bytes = merged_bytes;
            state.tier2_complete = true;
            state.tier2_capped = result.capped;
            let now = Instant::now();
            state.last_built = Some(now);
            state.last_used = Some(now);
        }
        Ok(result.catalog)
    }

    pub(crate) fn mark_stale(&self) {
        self.state.lock().unwrap().stale = true;
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn has_warm_catalog(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.merged.is_some() || state.tier1.is_some()
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn estimated_bytes(&self) -> usize {
        let state = self.state.lock().unwrap();
        state.merged_bytes.max(state.tier1_bytes)
    }

    #[cfg(test)]
    pub(crate) fn has_tier2(&self) -> bool {
        self.state.lock().unwrap().merged.is_some()
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn evict_tier2(&self) -> usize {
        let mut state = self.state.lock().unwrap();
        if state.merged.is_none() {
            return 0;
        }
        let before = state.merged_bytes;
        state.merged = None;
        state.merged_bytes = 0;
        state.tier2_complete = false;
        state.tier2_capped = false;
        before.saturating_sub(state.tier1_bytes)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn clear_all(&self) -> usize {
        let mut state = self.state.lock().unwrap();
        let before = state.merged_bytes.max(state.tier1_bytes);
        state.tier1 = None;
        state.tier1_bytes = 0;
        state.merged = None;
        state.merged_bytes = 0;
        state.tier2_complete = false;
        state.tier2_capped = false;
        state.stale = false;
        before
    }
}

pub(crate) fn estimate_catalog_bytes(catalog: &[Candidate]) -> usize {
    catalog.iter().map(Candidate::estimated_bytes).sum()
}

fn git_paths(root: &Path, args: &[&str]) -> Result<HashSet<PathBuf>> {
    let output = crate::repository::git(root, args)?;
    Ok(output
        .split(|&byte| byte == 0)
        .filter_map(|bytes| std::str::from_utf8(bytes).ok())
        // Git can list an embedded repository as a directory ending in a slash.
        .filter(|path| !path.is_empty() && !path.ends_with('/'))
        .map(PathBuf::from)
        .filter(|path| valid_path(path))
        .collect())
}

pub(crate) fn collect_tier1(root: &Path, cancelled: &impl Fn() -> bool) -> Result<Catalog> {
    if cancelled() {
        return Ok(Arc::from([]));
    }
    let mut tracked = git_paths(root, &["ls-files", "--cached", "-z"])?;
    if cancelled() {
        return Ok(Arc::from([]));
    }
    if !tracked.is_empty() {
        let deleted = git_paths(root, &["ls-files", "--deleted", "-z"])?;
        for path in deleted {
            tracked.remove(&path);
        }
    }
    if cancelled() {
        return Ok(Arc::from([]));
    }
    let visible = git_paths(root, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    if cancelled() {
        return Ok(Arc::from([]));
    }

    let mut paths = Vec::with_capacity(tracked.len() + visible.len() + 32);
    let mut dir_priorities: HashMap<PathBuf, Option<Priority>> = HashMap::new();
    let mut markdown_dirs: HashSet<PathBuf> = HashSet::new();
    let mut root_files = HashSet::new();
    let mut root_dirs = HashSet::new();

    // Read only the root directory (depth 1) so top-level ignored dirs/files appear immediately.
    crate::repository::files::visit_tree_directory(root, Path::new(""), |name, kind| {
        if kind.is_dir() {
            let dir = PathBuf::from(name);
            root_dirs.insert(dir.clone());
            dir_priorities.entry(dir).or_insert(None);
        } else if kind.is_file() {
            let file = PathBuf::from(name);
            root_files.insert(file);
        }
    })?;

    // Guard against gitlinks or directories colliding with cached paths at root.
    for dir in &root_dirs {
        tracked.remove(dir);
    }

    let mut insert_file = |path: PathBuf, priority: Priority| {
        let markdown = is_markdown(&path);
        for ancestor in path.ancestors().skip(1) {
            if ancestor.as_os_str().is_empty() {
                break;
            }
            let slot = dir_priorities.entry(ancestor.to_owned()).or_insert(None);
            *slot = Some(slot.map_or(priority, |existing| existing.min(priority)));
            if markdown {
                markdown_dirs.insert(ancestor.to_owned());
            }
        }
        paths.push(Candidate::new(priority, path, false, false));
    };

    for path in &tracked {
        insert_file(path.clone(), Priority::Tracked);
    }
    for path in &visible {
        if !tracked.contains(path) {
            insert_file(path.clone(), Priority::Visible);
        }
    }
    for path in root_files {
        if !tracked.contains(&path) && !visible.contains(&path) {
            insert_file(path, Priority::Other);
        }
    }

    let empty_root_dirs: Vec<PathBuf> = dir_priorities
        .iter()
        .filter(|(_, priority)| priority.is_none())
        .map(|(path, _)| path.clone())
        .collect();
    let ignored_root_dirs = if empty_root_dirs.is_empty() {
        Default::default()
    } else {
        crate::repository::files::check_ignored_paths(root, &empty_root_dirs, false)?
    };
    for (path, priority) in dir_priorities {
        if cancelled() {
            return Ok(Arc::from([]));
        }
        let priority = priority.unwrap_or_else(|| {
            if ignored_root_dirs.contains(&path) {
                Priority::Other
            } else {
                Priority::Visible
            }
        });
        let has_markdown = markdown_dirs.contains(&path);
        paths.push(Candidate::new(priority, path, true, has_markdown));
    }
    paths.sort_unstable_by(|a, b| {
        (a.priority, a.directory, &a.path).cmp(&(b.priority, b.directory, &b.path))
    });
    Ok(paths.into())
}

pub(crate) struct Tier2Result {
    pub(crate) catalog: Catalog,
    pub(crate) capped: bool,
}

pub(crate) fn collect_tier2(
    root: &Path,
    tier1: &[Candidate],
    max_entries: usize,
    max_bytes: usize,
    cancelled: &impl Fn() -> bool,
) -> Result<Option<Tier2Result>> {
    if cancelled() {
        return Ok(None);
    }
    let known_files: HashSet<&Path> = tier1
        .iter()
        .filter(|candidate| !candidate.directory)
        .map(|candidate| candidate.path.as_path())
        .collect();
    let known_dirs: HashSet<&Path> = tier1
        .iter()
        .filter(|candidate| candidate.directory)
        .map(|candidate| candidate.path.as_path())
        .collect();

    let mut pending = VecDeque::new();
    pending.push_back(PathBuf::new());

    let mut extra_files = Vec::new();
    let mut extra_bytes = 0usize;
    let mut extra_dirs: HashMap<PathBuf, Option<Priority>> = HashMap::new();
    let mut markdown_dirs: HashSet<PathBuf> = HashSet::new();
    let mut capped = false;

    while let Some(parent) = pending.pop_front() {
        if cancelled() {
            return Ok(None);
        }
        crate::repository::files::visit_tree_directory(root, &parent, |name, kind| {
            if kind.is_dir() {
                let dir = parent.join(name);
                if !known_dirs.contains(dir.as_path()) {
                    extra_dirs.entry(dir.clone()).or_insert(None);
                }
                pending.push_back(dir);
            } else if kind.is_file() {
                let path = parent.join(name);
                if known_files.contains(path.as_path()) {
                    return;
                }
                if extra_files.len() >= max_entries || extra_bytes >= max_bytes {
                    capped = true;
                    return;
                }
                let markdown = is_markdown(&path);
                for ancestor in path.ancestors().skip(1) {
                    if ancestor.as_os_str().is_empty() {
                        break;
                    }
                    if !known_dirs.contains(ancestor) {
                        let slot = extra_dirs.entry(ancestor.to_owned()).or_insert(None);
                        *slot = Some(slot.map_or(Priority::Other, |p| p.min(Priority::Other)));
                    }
                    if markdown {
                        markdown_dirs.insert(ancestor.to_owned());
                    }
                }
                let candidate = Candidate::new(Priority::Other, path, false, false);
                extra_bytes += candidate.estimated_bytes();
                extra_files.push(candidate);
            }
        })?;
        if capped {
            break;
        }
    }
    if cancelled() {
        return Ok(None);
    }

    let empty_dirs: Vec<PathBuf> = if !capped {
        extra_dirs
            .iter()
            .filter(|(_, priority)| priority.is_none())
            .map(|(path, _)| path.clone())
            .collect()
    } else {
        Vec::new()
    };
    let ignored_dirs = if empty_dirs.is_empty() {
        Default::default()
    } else {
        crate::repository::files::check_ignored_paths(root, &empty_dirs, false)?
    };

    let mut merged = Vec::with_capacity(tier1.len() + extra_files.len() + extra_dirs.len());
    for candidate in tier1 {
        let mut candidate = candidate.clone();
        if candidate.directory && !candidate.has_markdown && markdown_dirs.contains(&candidate.path)
        {
            candidate.has_markdown = true;
        }
        merged.push(candidate);
    }
    merged.extend(extra_files);
    for (path, priority) in extra_dirs {
        if cancelled() {
            return Ok(None);
        }
        let priority = priority.unwrap_or_else(|| {
            if capped || ignored_dirs.contains(&path) {
                Priority::Other
            } else {
                Priority::Visible
            }
        });
        let has_markdown = markdown_dirs.contains(&path);
        merged.push(Candidate::new(priority, path, true, has_markdown));
    }
    merged.sort_unstable_by(|a, b| {
        (a.priority, a.directory, &a.path).cmp(&(b.priority, b.directory, &b.path))
    });
    Ok(Some(Tier2Result {
        catalog: merged.into(),
        capped,
    }))
}

#[derive(Clone)]
pub(crate) struct CachedTitle {
    pub(crate) revision: u64,
    modified: Option<SystemTime>,
    len: u64,
    pub(crate) title: Option<String>,
    pub(crate) lower: Option<String>,
    last_used: u64,
    estimated_bytes: usize,
}

impl CachedTitle {
    fn estimate(path: &Path, title: Option<&str>, lower: Option<&str>) -> usize {
        std::mem::size_of::<Self>()
            + path.as_os_str().len()
            + title.map_or(0, |s| s.len() + 16)
            + lower.map_or(0, |s| s.len() + 16)
            + 32
    }
}

#[derive(Default)]
pub(crate) struct TitleCacheInner {
    pub(crate) entries: HashMap<PathBuf, CachedTitle>,
    total_bytes: usize,
    tick: u64,
}

#[derive(Default)]
pub(crate) struct TitleCache(pub(crate) Mutex<TitleCacheInner>);

impl TitleCache {
    pub(crate) fn invalidate(&self, changed: impl Fn(&Path) -> bool) {
        let mut inner = self.0.lock().unwrap();
        let mut removed_bytes = 0usize;
        inner.entries.retain(|path, entry| {
            let remove = changed(path);
            if remove {
                removed_bytes += entry.estimated_bytes;
            }
            !remove
        });
        inner.total_bytes = inner.total_bytes.saturating_sub(removed_bytes);
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn estimated_bytes(&self) -> usize {
        self.0.lock().unwrap().total_bytes
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn evict_coldest(&self, target_free_bytes: usize) -> usize {
        if target_free_bytes == 0 {
            return 0;
        }
        let mut inner = self.0.lock().unwrap();
        if inner.entries.is_empty() {
            return 0;
        }
        let mut order: Vec<(u64, PathBuf)> = inner
            .entries
            .iter()
            .map(|(path, entry)| (entry.last_used, path.clone()))
            .collect();
        order.sort_unstable_by_key(|(tick, _)| *tick);
        let mut freed = 0usize;
        for (_, path) in order {
            if freed >= target_free_bytes {
                break;
            }
            if let Some(removed) = inner.entries.remove(&path) {
                freed += removed.estimated_bytes;
                inner.total_bytes = inner.total_bytes.saturating_sub(removed.estimated_bytes);
            }
        }
        freed
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn seed_known(&self, path: PathBuf, title: Option<String>, revision: u64) {
        let mut inner = self.0.lock().unwrap();
        if inner
            .entries
            .get(&path)
            .is_some_and(|entry| entry.revision == revision)
        {
            return;
        }
        inner.tick += 1;
        let tick = inner.tick;
        let lower = title.as_deref().map(str::to_lowercase);
        let estimated_bytes = CachedTitle::estimate(&path, title.as_deref(), lower.as_deref());
        insert_title_entry(
            &mut inner,
            path,
            CachedTitle {
                revision,
                modified: None,
                len: 0,
                title,
                lower,
                last_used: tick,
                estimated_bytes,
            },
        );
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn refresh_batch_remote(&self, repo: &Repository, paths: &[PathBuf], revision: u64) {
        if paths.is_empty() {
            return;
        }
        let Ok(titles) =
            crate::repository::markdown_title::probe_markdown_titles(Some(repo), paths)
        else {
            return;
        };
        let mut inner = self.0.lock().unwrap();
        for (path, title) in paths.iter().zip(titles) {
            inner.tick += 1;
            let tick = inner.tick;
            let lower = title.as_deref().map(str::to_lowercase);
            let estimated_bytes = CachedTitle::estimate(path, title.as_deref(), lower.as_deref());
            insert_title_entry(
                &mut inner,
                path.clone(),
                CachedTitle {
                    revision,
                    modified: None,
                    len: 0,
                    title,
                    lower,
                    last_used: tick,
                    estimated_bytes,
                },
            );
        }
    }

    pub(crate) fn refresh_file(&self, repo: &Repository, path: &Path, revision: u64) {
        {
            let mut inner = self.0.lock().unwrap();
            if inner.entries.contains_key(path) {
                inner.tick += 1;
                let tick = inner.tick;
                let entry = inner.entries.get_mut(path).unwrap();
                if entry.revision == revision {
                    entry.last_used = tick;
                    return;
                }
            }
        }
        let Ok(resolved) = repo.resolve(path) else {
            let mut inner = self.0.lock().unwrap();
            inner.tick += 1;
            let tick = inner.tick;
            let estimated_bytes = CachedTitle::estimate(path, None, None);
            insert_title_entry(
                &mut inner,
                path.to_owned(),
                CachedTitle {
                    revision,
                    modified: None,
                    len: 0,
                    title: None,
                    lower: None,
                    last_used: tick,
                    estimated_bytes,
                },
            );
            return;
        };
        let Ok(metadata) = std::fs::metadata(&resolved) else {
            let mut inner = self.0.lock().unwrap();
            if let Some(removed) = inner.entries.remove(path) {
                inner.total_bytes = inner.total_bytes.saturating_sub(removed.estimated_bytes);
            }
            return;
        };
        if !metadata.is_file() {
            let mut inner = self.0.lock().unwrap();
            inner.tick += 1;
            let tick = inner.tick;
            let estimated_bytes = CachedTitle::estimate(path, None, None);
            insert_title_entry(
                &mut inner,
                path.to_owned(),
                CachedTitle {
                    revision,
                    modified: None,
                    len: 0,
                    title: None,
                    lower: None,
                    last_used: tick,
                    estimated_bytes,
                },
            );
            return;
        }
        let modified = metadata.modified().ok();
        let len = metadata.len();
        {
            let mut inner = self.0.lock().unwrap();
            if inner
                .entries
                .get(path)
                .is_some_and(|entry| entry.modified == modified && entry.len == len)
            {
                inner.tick += 1;
                let tick = inner.tick;
                let entry = inner.entries.get_mut(path).unwrap();
                entry.revision = revision;
                entry.last_used = tick;
                return;
            }
        }
        let mut entry = match probe_markdown_title_with_meta_at(&resolved) {
            Ok((modified, len, title)) => {
                let lower = title.as_deref().map(str::to_lowercase);
                let estimated_bytes =
                    CachedTitle::estimate(path, title.as_deref(), lower.as_deref());
                CachedTitle {
                    revision,
                    modified,
                    len,
                    title,
                    lower,
                    last_used: 0,
                    estimated_bytes,
                }
            }
            Err(_) => {
                let estimated_bytes = CachedTitle::estimate(path, None, None);
                CachedTitle {
                    revision,
                    modified,
                    len,
                    title: None,
                    lower: None,
                    last_used: 0,
                    estimated_bytes,
                }
            }
        };
        let mut inner = self.0.lock().unwrap();
        inner.tick += 1;
        entry.last_used = inner.tick;
        insert_title_entry(&mut inner, path.to_owned(), entry);
    }
}

fn insert_title_entry(inner: &mut TitleCacheInner, path: PathBuf, entry: CachedTitle) {
    let added = entry.estimated_bytes;
    if let Some(old) = inner.entries.insert(path, entry) {
        inner.total_bytes = inner.total_bytes.saturating_sub(old.estimated_bytes);
    }
    inner.total_bytes += added;
    if inner.entries.len() > PER_REPO_TITLE_MAX_ENTRIES {
        let excess = inner.entries.len() - PER_REPO_TITLE_MAX_ENTRIES + 64;
        let mut order: Vec<(u64, PathBuf)> = inner
            .entries
            .iter()
            .map(|(path, entry)| (entry.last_used, path.clone()))
            .collect();
        let drop_count = excess.min(order.len());
        if drop_count > 0 {
            if drop_count < order.len() {
                order.select_nth_unstable_by_key(drop_count, |(tick, _)| *tick);
                order.truncate(drop_count);
            }
            for (_, path) in order {
                if let Some(removed) = inner.entries.remove(&path) {
                    inner.total_bytes = inner.total_bytes.saturating_sub(removed.estimated_bytes);
                }
            }
        }
    }
}

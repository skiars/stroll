#[cfg(feature = "desktop")]
use std::collections::BTreeSet;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    ffi::OsString,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::Result;

use super::{
    Candidate, FileType, Priority, damerau_osa_le_1, file_score_parts, is_markdown, typo_leaf_match,
};

const PROBE_CACHE_MAX_DIRS: usize = 64;
const PROBE_CACHE_MAX_BYTES: usize = 512 * 1024;
const PROBE_TIME_BUDGET: Duration = Duration::from_millis(20);
const PROBE_MAX_DIRS: usize = 128;
const PROBE_MAX_RESULTS: usize = 2048;

#[derive(Clone)]
pub(crate) struct ProbeEntry {
    pub(crate) name: OsString,
    pub(crate) lower: Option<Box<str>>,
    pub(crate) directory: bool,
    pub(crate) is_markdown: bool,
}

impl ProbeEntry {
    fn new(name: OsString, directory: bool) -> Self {
        let lower = name.to_str().and_then(|raw| {
            let has_upper = if raw.is_ascii() {
                raw.bytes().any(|b| b.is_ascii_uppercase())
            } else {
                raw.chars().any(char::is_uppercase)
            };
            has_upper.then(|| raw.to_lowercase().into_boxed_str())
        });
        let markdown = !directory && is_markdown(Path::new(&name));
        Self {
            name,
            lower,
            directory,
            is_markdown: markdown,
        }
    }

    pub(crate) fn lower_name(&self) -> Option<&str> {
        self.lower.as_deref().or_else(|| self.name.to_str())
    }

    fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.name.len()
            + self.lower.as_ref().map_or(0, |s| s.len() + 16)
    }
}

struct CachedDir {
    entries: Arc<[ProbeEntry]>,
    estimated_bytes: usize,
    last_used: u64,
}

#[derive(Default)]
struct ProbeCacheInner {
    entries: HashMap<PathBuf, CachedDir>,
    total_bytes: usize,
    tick: u64,
}

#[derive(Default)]
pub(crate) struct ProbeCache(Mutex<ProbeCacheInner>);

impl ProbeCache {
    pub(crate) fn read_dir(&self, root: &Path, dir: &Path) -> Result<Option<Arc<[ProbeEntry]>>> {
        {
            let mut inner = self.0.lock().unwrap();
            if inner.entries.contains_key(dir) {
                inner.tick += 1;
                let tick = inner.tick;
                let cached = inner.entries.get_mut(dir).unwrap();
                cached.last_used = tick;
                return Ok(Some(cached.entries.clone()));
            }
        }
        if !valid_dir_on_disk(root, dir) {
            return Ok(None);
        }
        let mut entries = Vec::new();
        let readable = crate::repository::files::visit_tree_directory(root, dir, |name, kind| {
            if kind.is_dir() || kind.is_file() {
                entries.push(ProbeEntry::new(name, kind.is_dir()));
            }
        })?;
        if !readable {
            return Ok(None);
        }
        entries.sort_unstable_by(|a, b| (!a.directory, &a.name).cmp(&(!b.directory, &b.name)));
        let estimated_bytes = std::mem::size_of::<CachedDir>()
            + dir.as_os_str().len()
            + entries
                .iter()
                .map(ProbeEntry::estimated_bytes)
                .sum::<usize>();
        let entries: Arc<[ProbeEntry]> = entries.into();

        let mut inner = self.0.lock().unwrap();
        inner.tick += 1;
        let tick = inner.tick;
        if let Some(old) = inner.entries.insert(
            dir.to_owned(),
            CachedDir {
                entries: entries.clone(),
                estimated_bytes,
                last_used: tick,
            },
        ) {
            inner.total_bytes = inner.total_bytes.saturating_sub(old.estimated_bytes);
        }
        inner.total_bytes += estimated_bytes;
        evict_if_needed(&mut inner);
        Ok(Some(entries))
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn invalidate_paths(&self, dirs: &BTreeSet<PathBuf>, paths: &BTreeSet<String>) {
        if dirs.is_empty() && paths.is_empty() {
            return;
        }
        let mut inner = self.0.lock().unwrap();
        let mut removed_bytes = 0usize;
        inner.entries.retain(|key, cached| {
            let remove = dirs.contains(key)
                || paths
                    .iter()
                    .any(|changed| !changed.is_empty() && key.starts_with(Path::new(changed)));
            if remove {
                removed_bytes += cached.estimated_bytes;
            }
            !remove
        });
        inner.total_bytes = inner.total_bytes.saturating_sub(removed_bytes);
    }

    pub(crate) fn clear(&self) -> usize {
        let mut inner = self.0.lock().unwrap();
        let freed = inner.total_bytes;
        inner.entries.clear();
        inner.total_bytes = 0;
        freed
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn estimated_bytes(&self) -> usize {
        self.0.lock().unwrap().total_bytes
    }
}

fn evict_if_needed(inner: &mut ProbeCacheInner) {
    while inner.entries.len() > PROBE_CACHE_MAX_DIRS || inner.total_bytes > PROBE_CACHE_MAX_BYTES {
        let Some(oldest_key) = inner
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(key, _)| key.clone())
        else {
            break;
        };
        if let Some(removed) = inner.entries.remove(&oldest_key) {
            inner.total_bytes = inner.total_bytes.saturating_sub(removed.estimated_bytes);
        }
    }
}

fn valid_dir_on_disk(root: &Path, dir: &Path) -> bool {
    if dir.as_os_str().is_empty() {
        return true;
    }
    let mut current = root.to_owned();
    for component in dir.components() {
        let Component::Normal(name) = component else {
            return false;
        };
        if name
            .to_str()
            .is_none_or(|name| name.eq_ignore_ascii_case(".git"))
        {
            return false;
        }
        current.push(name);
        if !current
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_dir())
        {
            return false;
        }
    }
    true
}

fn read_dir_uncached(root: &Path, dir: &Path) -> Option<Vec<ProbeEntry>> {
    if !valid_dir_on_disk(root, dir) {
        return None;
    }
    let mut entries = Vec::new();
    let readable = crate::repository::files::visit_tree_directory(root, dir, |name, kind| {
        if kind.is_dir() || kind.is_file() {
            entries.push(ProbeEntry::new(name, kind.is_dir()));
        }
    })
    .ok()?;
    readable.then_some(entries)
}

fn read_dir_entries(
    root: &Path,
    cache: Option<&ProbeCache>,
    dir: &Path,
) -> Option<Arc<[ProbeEntry]>> {
    if let Some(cache) = cache {
        cache.read_dir(root, dir).ok().flatten()
    } else {
        read_dir_uncached(root, dir).map(Arc::from)
    }
}

pub(crate) fn probe_query(
    root: &Path,
    cache: Option<&ProbeCache>,
    query: &str,
    file_type: FileType,
    include_directories: bool,
    dirs_only: bool,
    catalog_incomplete_or_capped: bool,
    existing: &HashSet<&Path>,
    cancelled: &impl Fn() -> bool,
) -> Vec<Candidate> {
    let trimmed = query.strip_prefix("./").unwrap_or(query);
    if trimmed.is_empty() || cancelled() {
        return Vec::new();
    }
    let has_slash = trimmed.contains('/');
    if !has_slash && !catalog_incomplete_or_capped {
        return Vec::new();
    }

    let started = Instant::now();
    let mut visited = HashSet::<PathBuf>::new();
    let mut dirs_visited = 0usize;
    let mut found_files = Vec::<PathBuf>::new();
    let mut found_dirs = Vec::<PathBuf>::new();
    let mut md_ancestors = HashSet::<PathBuf>::new();

    if !has_slash {
        let Some(root_entries) = read_dir_entries(root, cache, Path::new("")) else {
            return Vec::new();
        };
        dirs_visited += 1;
        let mut shallow_dirs = Vec::new();
        for entry in root_entries.iter() {
            if cancelled() {
                return Vec::new();
            }
            let Some(lower) = entry.lower_name() else {
                continue;
            };
            let rel = PathBuf::from(&entry.name);
            if entry.directory {
                if let Some((quality, score)) = file_score_parts(lower, lower, trimmed) {
                    shallow_dirs.push((quality, score, rel.clone()));
                    if include_directories {
                        found_dirs.push(rel);
                    }
                }
            } else {
                if file_type == FileType::Markdown && entry.is_markdown {
                    record_markdown_ancestors(&rel, &mut md_ancestors);
                }
                if !dirs_only
                    && (file_type == FileType::All || entry.is_markdown)
                    && (file_score_parts(lower, lower, trimmed).is_some()
                        || (trimmed.chars().count() >= 3 && typo_leaf_match(lower, trimmed)))
                {
                    found_files.push(rel);
                }
            }
        }
        shallow_dirs.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        for (_, _, dir) in shallow_dirs.into_iter().take(4) {
            if started.elapsed() >= PROBE_TIME_BUDGET || dirs_visited >= 16 || cancelled() {
                break;
            }
            bfs_collect(
                root,
                cache,
                dir,
                trimmed,
                2,
                16,
                started,
                file_type,
                include_directories,
                dirs_only,
                &mut dirs_visited,
                &mut visited,
                &mut found_files,
                &mut found_dirs,
                &mut md_ancestors,
                cancelled,
            );
        }
        return finalize_probed(
            found_files,
            found_dirs,
            &md_ancestors,
            file_type,
            include_directories,
            existing,
        );
    }

    let (dir_segments, leaf): (Vec<&str>, &str) = if dirs_only {
        (trimmed.split('/').filter(|s| !s.is_empty()).collect(), "")
    } else if let Some((dir_part, leaf_part)) = trimmed.rsplit_once('/') {
        (
            dir_part.split('/').filter(|s| !s.is_empty()).collect(),
            leaf_part,
        )
    } else {
        (Vec::new(), trimmed)
    };

    if dir_segments.is_empty() {
        return Vec::new();
    }

    // Try exact (then case-insensitive) segment resolution first.
    if let Some(target_dir) =
        resolve_exact_dir(root, cache, &dir_segments, &mut dirs_visited, cancelled)
    {
        if include_directories && !target_dir.as_os_str().is_empty() {
            found_dirs.push(target_dir.clone());
        }
        bfs_collect(
            root,
            cache,
            target_dir,
            leaf,
            6,
            PROBE_MAX_DIRS,
            started,
            file_type,
            include_directories,
            dirs_only,
            &mut dirs_visited,
            &mut visited,
            &mut found_files,
            &mut found_dirs,
            &mut md_ancestors,
            cancelled,
        );
    } else {
        // Fuzzy directory-segment beam search for approximate paths like `tmp/prof` or `src/wk/loc`.
        let beam = resolve_fuzzy_dirs(
            root,
            cache,
            &dir_segments,
            started,
            &mut dirs_visited,
            cancelled,
        );
        for target_dir in beam {
            if started.elapsed() >= PROBE_TIME_BUDGET
                || dirs_visited >= PROBE_MAX_DIRS
                || cancelled()
            {
                break;
            }
            if include_directories && !target_dir.as_os_str().is_empty() {
                found_dirs.push(target_dir.clone());
            }
            bfs_collect(
                root,
                cache,
                target_dir,
                leaf,
                3,
                PROBE_MAX_DIRS,
                started,
                file_type,
                include_directories,
                dirs_only,
                &mut dirs_visited,
                &mut visited,
                &mut found_files,
                &mut found_dirs,
                &mut md_ancestors,
                cancelled,
            );
        }
    }

    finalize_probed(
        found_files,
        found_dirs,
        &md_ancestors,
        file_type,
        include_directories,
        existing,
    )
}

fn resolve_exact_dir(
    root: &Path,
    cache: Option<&ProbeCache>,
    segments: &[&str],
    dirs_visited: &mut usize,
    cancelled: &impl Fn() -> bool,
) -> Option<PathBuf> {
    let mut current = PathBuf::new();
    for &segment in segments {
        if cancelled() {
            return None;
        }
        let entries = read_dir_entries(root, cache, &current)?;
        *dirs_visited += 1;
        let matched = entries
            .iter()
            .find(|entry| entry.directory && entry.name.to_str() == Some(segment))
            .or_else(|| {
                entries
                    .iter()
                    .find(|entry| entry.directory && entry.lower_name() == Some(segment))
            })?;
        current.push(&matched.name);
    }
    Some(current)
}

fn resolve_fuzzy_dirs(
    root: &Path,
    cache: Option<&ProbeCache>,
    segments: &[&str],
    started: Instant,
    dirs_visited: &mut usize,
    cancelled: &impl Fn() -> bool,
) -> Vec<PathBuf> {
    const BEAM_WIDTH: usize = 4;
    let mut beam: Vec<(isize, PathBuf)> = vec![(0, PathBuf::new())];
    for &segment in segments {
        let mut next: Vec<(isize, PathBuf)> = Vec::new();
        let mut typo_candidates: Vec<(isize, PathBuf)> = Vec::new();
        for (parent_score, dir) in &beam {
            if started.elapsed() >= PROBE_TIME_BUDGET || *dirs_visited >= 64 || cancelled() {
                break;
            }
            let Some(entries) = read_dir_entries(root, cache, dir) else {
                continue;
            };
            *dirs_visited += 1;
            for entry in entries.iter().filter(|entry| entry.directory) {
                let Some(lower) = entry.lower_name() else {
                    continue;
                };
                if let Some((quality, score)) = file_score_parts(lower, lower, segment) {
                    let combined = parent_score + (quality as isize) * 1024 + score;
                    next.push((combined, dir.join(&entry.name)));
                } else if segment.chars().count() >= 3 && damerau_osa_le_1(lower, segment) {
                    let combined = parent_score - 512 - (lower.len() as isize);
                    typo_candidates.push((combined, dir.join(&entry.name)));
                }
            }
        }
        if next.is_empty() {
            next = typo_candidates;
        }
        if next.is_empty() {
            return Vec::new();
        }
        next.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let mut deduped = Vec::with_capacity(BEAM_WIDTH);
        let mut seen = HashSet::new();
        for item in next {
            if seen.insert(item.1.clone()) {
                deduped.push(item);
                if deduped.len() == BEAM_WIDTH {
                    break;
                }
            }
        }
        beam = deduped;
    }
    beam.into_iter().map(|(_, path)| path).collect()
}

fn record_markdown_ancestors(path: &Path, markdown_dirs: &mut HashSet<PathBuf>) {
    for ancestor in path.ancestors().skip(1) {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        markdown_dirs.insert(ancestor.to_owned());
    }
}

#[allow(clippy::too_many_arguments)]
fn bfs_collect(
    root: &Path,
    cache: Option<&ProbeCache>,
    start_dir: PathBuf,
    leaf: &str,
    max_depth: usize,
    max_dirs: usize,
    started: Instant,
    file_type: FileType,
    include_directories: bool,
    dirs_only: bool,
    dirs_visited: &mut usize,
    visited: &mut HashSet<PathBuf>,
    found_files: &mut Vec<PathBuf>,
    found_dirs: &mut Vec<PathBuf>,
    md_ancestors: &mut HashSet<PathBuf>,
    cancelled: &impl Fn() -> bool,
) {
    let mut queue = VecDeque::new();
    if visited.insert(start_dir.clone()) {
        queue.push_back((start_dir, 0usize));
    }
    let check_typo = leaf.chars().count() >= 3;
    while let Some((dir, depth)) = queue.pop_front() {
        if cancelled()
            || *dirs_visited >= max_dirs
            || found_files.len() + found_dirs.len() >= PROBE_MAX_RESULTS
            || started.elapsed() >= PROBE_TIME_BUDGET
        {
            break;
        }
        let Some(entries) = read_dir_entries(root, cache, &dir) else {
            continue;
        };
        *dirs_visited += 1;
        let mut matched_subdirs = Vec::new();
        let mut other_subdirs = Vec::new();
        for entry in entries.iter() {
            if cancelled() {
                return;
            }
            let rel = dir.join(&entry.name);
            let name_lower = entry.lower_name();
            let leaf_matches = leaf.is_empty()
                || name_lower.is_some_and(|lower| {
                    file_score_parts(lower, lower, leaf).is_some()
                        || (check_typo && typo_leaf_match(lower, leaf))
                });
            if entry.directory {
                if include_directories && leaf_matches {
                    found_dirs.push(rel.clone());
                }
                if depth < max_depth && visited.insert(rel.clone()) {
                    if leaf_matches {
                        matched_subdirs.push((rel, depth + 1));
                    } else {
                        other_subdirs.push((rel, depth + 1));
                    }
                }
            } else {
                if file_type == FileType::Markdown && entry.is_markdown {
                    record_markdown_ancestors(&rel, md_ancestors);
                }
                if !dirs_only && (file_type == FileType::All || entry.is_markdown) && leaf_matches {
                    found_files.push(rel);
                }
            }
        }
        for subdir in matched_subdirs.into_iter().chain(other_subdirs) {
            queue.push_back(subdir);
        }
    }
}

fn finalize_probed(
    found_files: Vec<PathBuf>,
    found_dirs: Vec<PathBuf>,
    md_ancestors: &HashSet<PathBuf>,
    file_type: FileType,
    include_directories: bool,
    existing: &HashSet<&Path>,
) -> Vec<Candidate> {
    let mut results = Vec::new();
    let mut seen = HashSet::new();
    for path in found_files {
        if !existing.contains(path.as_path()) && seen.insert(path.clone()) {
            results.push(Candidate::new(Priority::Other, path, false, false));
        }
    }
    if include_directories {
        for path in found_dirs {
            let has_markdown = md_ancestors.contains(&path);
            if (file_type == FileType::All || has_markdown)
                && !existing.contains(path.as_path())
                && seen.insert(path.clone())
            {
                results.push(Candidate::new(Priority::Other, path, true, has_markdown));
            }
        }
    }
    results
}

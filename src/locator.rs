use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet, VecDeque},
    fs::File,
    ops::Range,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use fancy_regex::{Matches, Regex, RegexBuilder};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use rust_i18n::t;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::repository::{
    Document, FileReadIssue, MAX_FILE_BYTES, Repository, is_markdown, read_document_bytes,
    searchable_snapshot,
};

mod cache;
mod probe;

pub(crate) use cache::{Catalog, PathCache, TitleCache};
#[cfg(feature = "desktop")]
pub(crate) use cache::{GLOBAL_PATH_BUDGET_BYTES, GLOBAL_TITLE_BUDGET_BYTES};
pub(crate) use probe::ProbeCache;

pub(crate) const WORD_CHARACTERS: &str = r"[\p{L}\p{N}\p{M}_$]";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TextQuery {
    pub query: String,
    pub scope: Scope,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
}

impl TextQuery {
    #[cfg(feature = "desktop")]
    pub(crate) fn pattern(&self) -> Result<Regex> {
        anyhow::ensure!(self.query.len() <= 4096, t!("locator.query_length"));
        self.compile_pattern(100_000)
    }

    fn compile_pattern(&self, backtrack_limit: usize) -> Result<Regex> {
        let mut pattern = if self.regex {
            self.query.clone()
        } else {
            regex::escape(&self.query)
        };
        if self.whole_word {
            pattern = format!("(?<!{WORD_CHARACTERS})(?:{pattern})(?!{WORD_CHARACTERS})");
        }
        let flags = if self.case_sensitive { "(?m)" } else { "(?im)" };
        RegexBuilder::new(&format!("{flags}{pattern}"))
            .backtrack_limit(backtrack_limit)
            .build()
            .with_context(|| t!("locator.invalid_regex").into_owned())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Scope {
    pub include: String,
    pub exclude: String,
}

impl Scope {
    fn patterns(&self) -> Result<(GlobSet, GlobSet)> {
        Ok((compile_globs(&self.include)?, compile_globs(&self.exclude)?))
    }
}

fn split_globs(raw: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut braces = 0usize;
    let mut chars = raw.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        match ch {
            '[' => {
                if matches!(chars.peek(), Some((_, '!' | '^'))) {
                    chars.next();
                }
                // The first character in a class can be a literal closing bracket.
                chars.next();
                for (_, ch) in chars.by_ref() {
                    if ch == ']' {
                        break;
                    }
                }
            }
            '{' => braces += 1,
            '}' => braces = braces.saturating_sub(1),
            ',' if braces == 0 => {
                parts.push(&raw[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(&raw[start..]);
    parts
}

fn compile_globs(raw: &str) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for input in split_globs(raw)
        .into_iter()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        let rooted = input == "." || input.starts_with("./");
        let pattern = input
            .strip_prefix("./")
            .unwrap_or(input)
            .trim_end_matches('/');
        let pattern = if rooted && matches!(pattern, "" | ".") {
            "**".to_owned()
        } else if rooted || pattern == "**" || pattern.starts_with("**/") {
            pattern.to_owned()
        } else if pattern.starts_with('.') {
            format!("**/*{pattern}")
        } else {
            format!("**/{pattern}")
        };
        let mut add = |pattern: &str| -> Result<()> {
            builder.add(
                GlobBuilder::new(pattern)
                    .literal_separator(true)
                    .backslash_escape(false)
                    .case_insensitive(cfg!(any(windows, target_os = "macos")))
                    .build()
                    .with_context(|| t!("locator.invalid_glob", pattern = input).into_owned())?,
            );
            Ok(())
        };
        add(&pattern)?;
        if pattern != "**" && !pattern.ends_with("/**") {
            add(&format!("{pattern}/**"))?;
        }
    }
    Ok(builder.build()?)
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum FileType {
    #[default]
    All,
    Markdown,
}

impl FileType {
    fn accepts(self, path: &Path) -> bool {
        match self {
            Self::All => true,
            Self::Markdown => crate::repository::is_markdown(path),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Priority {
    Tracked,
    Visible,
    Other,
}

#[derive(Clone)]
pub(crate) struct Candidate {
    pub(crate) priority: Priority,
    pub(crate) path: PathBuf,
    lower: Option<Box<str>>,
    name_offset: u32,
    pub(crate) directory: bool,
    pub(crate) has_markdown: bool,
}

impl Candidate {
    pub(crate) fn new(
        priority: Priority,
        path: PathBuf,
        directory: bool,
        has_markdown: bool,
    ) -> Self {
        let (lower, name_offset) = normalize_candidate_path(&path);
        Self {
            priority,
            path,
            lower,
            name_offset,
            directory,
            has_markdown,
        }
    }

    pub(crate) fn normalized(&self) -> Option<(&str, &str)> {
        let full = match &self.lower {
            Some(lower) => lower.as_ref(),
            None => self.path.to_str()?,
        };
        let offset = (self.name_offset as usize).min(full.len());
        Some((full, &full[offset..]))
    }

    pub(crate) fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.path.as_os_str().len()
            + self.lower.as_ref().map_or(0, |s| s.len() + 16)
            + 16
    }
}

fn normalize_candidate_path(path: &Path) -> (Option<Box<str>>, u32) {
    let Some(raw) = path.to_str() else {
        return (None, 0);
    };
    let needs_sep = std::path::MAIN_SEPARATOR != '/' && raw.contains(std::path::MAIN_SEPARATOR);
    let has_upper = if raw.is_ascii() {
        raw.bytes().any(|b| b.is_ascii_uppercase())
    } else {
        raw.chars().any(char::is_uppercase)
    };
    if !needs_sep && !has_upper {
        let offset = raw.rfind('/').map_or(0, |index| index + 1) as u32;
        return (None, offset);
    }
    let normalized = if needs_sep {
        raw.replace(std::path::MAIN_SEPARATOR, "/").to_lowercase()
    } else {
        raw.to_lowercase()
    };
    let offset = normalized.rfind('/').map_or(0, |index| index + 1) as u32;
    (Some(normalized.into_boxed_str()), offset)
}

fn valid_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path.components().all(|part| {
            matches!(part, Component::Normal(name) if name.to_str()
                .is_some_and(|name| !name.eq_ignore_ascii_case(".git")))
        })
}

fn visible_candidates(paths: Vec<PathBuf>) -> Vec<Candidate> {
    let mut paths = paths;
    paths.retain(|path| valid_path(path));
    paths.sort_unstable();
    paths.dedup();
    paths
        .into_iter()
        .map(|path| Candidate::new(Priority::Visible, path, false, false))
        .collect()
}

#[cfg(feature = "desktop")]
fn with_ancestor_directories(mut candidates: Vec<Candidate>) -> Vec<Candidate> {
    let mut dirs = std::collections::BTreeSet::new();
    for candidate in &candidates {
        if candidate.directory {
            continue;
        }
        for ancestor in candidate.path.ancestors().skip(1) {
            if ancestor.as_os_str().is_empty() {
                break;
            }
            dirs.insert(ancestor.to_owned());
        }
    }
    candidates.extend(
        dirs.into_iter()
            .map(|dir| Candidate::new(Priority::Visible, dir, true, false)),
    );
    candidates
}

#[cfg(feature = "desktop")]
pub(crate) fn legacy_remote_paths(repo: &Repository) -> Result<Vec<Candidate>> {
    let ssh = repo
        .ssh
        .as_ref()
        .context("A remote workspace is required")?;
    let paths = if ssh.supports_locator() {
        ssh.call(crate::remote::Request::LocatorPaths)?
    } else {
        repo.children
            .values()
            .flatten()
            .filter(|entry| !entry.directory && !entry.symlink)
            .map(|entry| entry.path.clone())
            .collect()
    };
    Ok(with_ancestor_directories(visible_candidates(paths)))
}

#[cfg(test)]
fn collect_paths(root: &Path, cancelled: &impl Fn() -> bool) -> Result<Catalog> {
    let tier1 = cache::collect_tier1(root, cancelled)?;
    if cancelled() {
        return Ok(tier1);
    }
    Ok(cache::collect_tier2(
        root,
        &tier1,
        cache::PER_REPO_TIER2_MAX_ENTRIES,
        cache::PER_REPO_TIER2_MAX_BYTES,
        cancelled,
    )?
    .map_or(tier1, |result| result.catalog))
}

struct PathFilter {
    include: GlobSet,
    exclude: GlobSet,
    file_type: FileType,
}

impl PathFilter {
    fn new(scope: &Scope, file_type: FileType) -> Result<Self> {
        let (include, exclude) = scope.patterns()?;
        Ok(Self {
            include,
            exclude,
            file_type,
        })
    }

    fn accepts(&self, path: &Path) -> bool {
        self.file_type.accepts(path)
            && (self.include.is_empty() || self.include.is_match(path))
            && !self.exclude.is_match(path)
    }

    fn accepts_candidate(&self, candidate: &Candidate, include_directories: bool) -> bool {
        if !candidate.directory {
            return self.accepts(&candidate.path);
        }
        if !include_directories {
            return false;
        }
        if self.file_type == FileType::Markdown && !candidate.has_markdown {
            return false;
        }
        (self.include.is_empty() || self.include.is_match(&candidate.path))
            && !self.exclude.is_match(&candidate.path)
            && !self.exclude.is_match(candidate.path.join("_"))
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct FileQuery {
    pub query: String,
    pub scope: Scope,
    pub recent: Vec<PathBuf>,
    pub file_type: FileType,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_directories: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct FileHit {
    pub path: PathBuf,
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub directory: bool,
}

#[cfg(feature = "desktop")]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct OpenFileCandidate {
    pub path: PathBuf,
    pub match_path: PathBuf,
    pub title: Option<String>,
    pub open_rank: usize,
}

#[cfg(feature = "desktop")]
pub(crate) fn merge_open_file_hits(
    repo_results: Results<FileHit>,
    open_files: &[OpenFileCandidate],
    query: &FileQuery,
) -> Result<Results<FileHit>> {
    const LIMIT: usize = 200;
    if open_files.is_empty() {
        return Ok(repo_results);
    }
    let (dirs_only, needle) = parse_file_query(&query.query);
    let filter = PathFilter::new(&query.scope, query.file_type)?;
    if dirs_only {
        return Ok(repo_results);
    }
    let repo_titles: HashMap<&Path, &str> = repo_results
        .items
        .iter()
        .filter(|hit| !hit.directory)
        .filter_map(|hit| Some((hit.path.as_path(), hit.title.as_deref()?)))
        .collect();
    if needle.is_empty() {
        let mut accepted_open: Vec<&OpenFileCandidate> = open_files
            .iter()
            .filter(|item| filter.accepts(&item.match_path))
            .collect();
        accepted_open.sort_by_key(|item| item.open_rank);
        let mut seen = HashSet::new();
        let mut items = Vec::with_capacity(accepted_open.len() + repo_results.items.len());
        for item in accepted_open {
            if !seen.insert(item.path.clone()) {
                continue;
            }
            let title = item.title.clone().or_else(|| {
                repo_titles
                    .get(item.path.as_path())
                    .map(|t| (*t).to_owned())
            });
            items.push(FileHit {
                path: item.path.clone(),
                title,
                directory: false,
            });
        }
        let open_count = items.len();
        for hit in repo_results.items {
            if !seen.insert(hit.path.clone()) {
                continue;
            }
            items.push(hit);
        }
        let limit = LIMIT.max(open_count);
        let truncated = repo_results.truncated || items.len() > limit;
        if items.len() > limit {
            items.truncate(limit);
        }
        return Ok(Results {
            items,
            truncated,
            skipped: repo_results.skipped,
        });
    }

    struct RankedOpen {
        quality: u8,
        score: isize,
        open_rank: usize,
        hit: FileHit,
    }
    struct RankedRepo {
        quality: u8,
        repo_idx: usize,
        hit: FileHit,
    }

    let mut matched_open = Vec::new();
    let mut matched_open_paths = HashSet::new();
    let mut unmatched_open = Vec::new();
    let mut seen_open = HashSet::new();
    for item in open_files {
        if !filter.accepts(&item.match_path) || !seen_open.insert(item.path.as_path()) {
            continue;
        }
        let candidate = Candidate::new(Priority::Tracked, item.match_path.clone(), false, false);
        let title = item.title.clone().or_else(|| {
            repo_titles
                .get(item.path.as_path())
                .map(|t| (*t).to_owned())
        });
        let title_lower = title.as_deref().map(str::to_lowercase);
        if let Some((quality, score)) = score_candidate(&candidate, title_lower.as_deref(), &needle)
        {
            matched_open_paths.insert(item.path.clone());
            matched_open.push(RankedOpen {
                quality,
                score,
                open_rank: item.open_rank,
                hit: FileHit {
                    path: item.path.clone(),
                    title,
                    directory: false,
                },
            });
        } else {
            unmatched_open.push((item, candidate, title));
        }
    }

    let mut repo_ranked = Vec::new();
    let mut direct_repo_count = 0usize;
    let mut seen_repo = HashSet::new();
    for (repo_idx, hit) in repo_results.items.into_iter().enumerate() {
        if matched_open_paths.contains(hit.path.as_path()) || !seen_repo.insert(hit.path.clone()) {
            continue;
        }
        let candidate = Candidate::new(Priority::Tracked, hit.path.clone(), hit.directory, false);
        let title_lower = (!hit.directory)
            .then(|| hit.title.as_deref().map(str::to_lowercase))
            .flatten();
        let score_hit = if hit.directory {
            candidate_score(&candidate, &needle)
        } else {
            score_candidate(&candidate, title_lower.as_deref(), &needle)
        };
        let (quality, is_typo) = match score_hit {
            Some((quality, _)) => (quality, false),
            None => (0, true),
        };
        if !is_typo {
            direct_repo_count += 1;
        }
        repo_ranked.push(RankedRepo {
            quality,
            repo_idx,
            hit,
        });
    }

    if matched_open.len() + direct_repo_count < 10 && typo_query_eligible(&needle) {
        for (item, candidate, title) in unmatched_open {
            if let Some((quality, score)) = candidate_typo_score(&candidate, &needle) {
                matched_open_paths.insert(item.path.clone());
                matched_open.push(RankedOpen {
                    quality,
                    score,
                    open_rank: item.open_rank,
                    hit: FileHit {
                        path: item.path.clone(),
                        title,
                        directory: false,
                    },
                });
            }
        }
        repo_ranked.retain(|entry| !matched_open_paths.contains(entry.hit.path.as_path()));
    }

    let matched_open_count = matched_open.len();
    let mut merged: Vec<((Reverse<u8>, bool, Reverse<isize>, usize, usize), FileHit)> =
        Vec::with_capacity(matched_open_count + repo_ranked.len());
    for entry in matched_open {
        merged.push((
            (
                Reverse(entry.quality),
                false,
                Reverse(entry.score),
                entry.open_rank,
                0,
            ),
            entry.hit,
        ));
    }
    for entry in repo_ranked {
        merged.push((
            (Reverse(entry.quality), true, Reverse(0), 0, entry.repo_idx),
            entry.hit,
        ));
    }
    merged.sort_unstable_by_key(|(key, _)| *key);
    let limit = LIMIT.max(matched_open_count);
    let truncated = repo_results.truncated || merged.len() > limit;
    if merged.len() > limit {
        merged.truncate(limit);
    }
    Ok(Results {
        items: merged.into_iter().map(|(_, hit)| hit).collect(),
        truncated,
        skipped: repo_results.skipped,
    })
}

#[derive(Serialize, Deserialize)]
pub(crate) struct FileSearchPage {
    pub results: Results<FileHit>,
    pub indexing: bool,
}

pub(crate) struct FileSearch {
    paths: Catalog,
    accepted: Vec<usize>,
    probed: Vec<Candidate>,
    pending: VecDeque<usize>,
    titles: Arc<TitleCache>,
    revision: u64,
    filter: PathFilter,
    include_directories: bool,
    needle: String,
    dirs_only: bool,
    recent: HashMap<PathBuf, usize>,
    probe: Option<Arc<ProbeCache>>,
    catalog_incomplete_or_capped: bool,
    first_page: bool,
}

pub(crate) fn parse_file_query(raw: &str) -> (bool, String) {
    let normalized = raw.replace(std::path::MAIN_SEPARATOR, "/").to_lowercase();
    let trimmed = normalized.trim_end();
    if trimmed.ends_with('/') {
        (true, trimmed.trim_end_matches('/').to_owned())
    } else {
        (false, normalized)
    }
}

#[cfg(feature = "desktop")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QuickPathHit {
    pub path: String,
    pub is_dir: bool,
    pub is_open: bool,
}

#[cfg(feature = "desktop")]
fn normalize_str_path(raw: &str) -> String {
    if std::path::MAIN_SEPARATOR != '/' && raw.contains(std::path::MAIN_SEPARATOR) {
        raw.replace(std::path::MAIN_SEPARATOR, "/").to_lowercase()
    } else {
        raw.to_lowercase()
    }
}

#[cfg(feature = "desktop")]
fn display_path_cow(path: &Path) -> std::borrow::Cow<'_, str> {
    let raw = path.to_string_lossy();
    if std::path::MAIN_SEPARATOR != '/' && raw.contains(std::path::MAIN_SEPARATOR) {
        std::borrow::Cow::Owned(raw.replace(std::path::MAIN_SEPARATOR, "/"))
    } else {
        raw
    }
}

#[cfg(feature = "desktop")]
pub(crate) fn match_path_query(path: &str, raw_query: &str) -> Option<(u8, isize)> {
    let (dirs_only, needle) = parse_file_query(raw_query.trim());
    if dirs_only {
        return None;
    }
    let lower = normalize_str_path(path);
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    file_score_parts(&lower, name, &needle)
}

#[cfg(feature = "desktop")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn rank_catalog_paths<'a>(
    catalog: &'a [Candidate],
    extra_files: &'a [String],
    extra_dirs: &'a [String],
    open_paths: &std::collections::BTreeSet<String>,
    exclude_files: &[&str],
    query: &str,
    limit: usize,
    prefer_open: bool,
) -> Vec<QuickPathHit> {
    if limit == 0 {
        return Vec::new();
    }
    let (dirs_only, needle) = parse_file_query(query.trim());
    let check_typo = typo_query_eligible(&needle);

    let extra_file_lookup: HashSet<&str> = if !dirs_only && !extra_files.is_empty() {
        extra_files.iter().map(String::as_str).collect()
    } else {
        HashSet::new()
    };
    let extra_dir_lookup: HashSet<&str> = if !extra_dirs.is_empty() {
        extra_dirs
            .iter()
            .map(|dir| dir.trim_end_matches('/'))
            .collect()
    } else {
        HashSet::new()
    };
    let mut seen_extra_files: HashSet<&str> = HashSet::new();
    let mut seen_extra_dirs: HashSet<&str> = HashSet::new();

    #[derive(Clone, Copy)]
    enum EntrySource {
        Catalog(usize),
        ExtraFile(usize),
        ExtraDir(usize),
    }

    type RankKey<'a> = (
        Reverse<bool>,
        Reverse<u8>,
        Priority,
        Reverse<isize>,
        bool,
        usize,
        &'a str,
        bool,
        EntrySource,
    );

    let mut ranked: Vec<RankKey<'_>> = Vec::new();
    let mut typo_candidates: Vec<usize> = Vec::new();

    let make_entry = |is_open: bool,
                      quality: u8,
                      priority: Priority,
                      score: isize,
                      is_dir: bool,
                      display_len: usize,
                      sort_key: &'a str,
                      source: EntrySource| {
        let open_rank = prefer_open && is_open;
        (
            Reverse(open_rank),
            Reverse(quality),
            priority,
            Reverse(score),
            is_dir,
            display_len,
            sort_key,
            is_open,
            source,
        )
    };

    for (index, candidate) in catalog.iter().enumerate() {
        if dirs_only && !candidate.directory {
            continue;
        }
        let display = display_path_cow(&candidate.path);
        let raw_str = display.as_ref();
        if candidate.directory {
            if !extra_dir_lookup.is_empty()
                && let Some(&orig) = extra_dir_lookup.get(raw_str)
            {
                seen_extra_dirs.insert(orig);
            }
        } else {
            if exclude_files.contains(&raw_str) {
                continue;
            }
            if !extra_file_lookup.is_empty()
                && let Some(&orig) = extra_file_lookup.get(raw_str)
            {
                seen_extra_files.insert(orig);
            }
        }

        if let Some((quality, score)) = candidate_score(candidate, &needle) {
            let is_open =
                !candidate.directory && !open_paths.is_empty() && open_paths.contains(raw_str);
            let display_len = raw_str.len() + usize::from(candidate.directory);
            let sort_key = candidate.path.to_str().unwrap_or("");
            ranked.push(make_entry(
                is_open,
                quality,
                candidate.priority,
                score,
                candidate.directory,
                display_len,
                sort_key,
                EntrySource::Catalog(index),
            ));
        } else if check_typo {
            typo_candidates.push(index);
        }
    }

    if !dirs_only {
        for (index, path) in extra_files.iter().enumerate() {
            let key = path.as_str();
            if seen_extra_files.contains(key) || exclude_files.contains(&key) {
                continue;
            }
            if let Some((quality, score)) = match_path_query(key, query) {
                let is_open = !open_paths.is_empty() && open_paths.contains(key);
                ranked.push(make_entry(
                    is_open,
                    quality,
                    Priority::Visible,
                    score,
                    false,
                    key.len(),
                    key,
                    EntrySource::ExtraFile(index),
                ));
            }
        }
    }

    for (index, dir) in extra_dirs.iter().enumerate() {
        let trimmed = dir.trim_end_matches('/');
        if trimmed.is_empty() || seen_extra_dirs.contains(trimmed) {
            continue;
        }
        let lower = normalize_str_path(trimmed);
        let name = lower.rsplit('/').next().unwrap_or(&lower);
        if let Some((quality, score)) = file_score_parts(&lower, name, &needle) {
            ranked.push(make_entry(
                false,
                quality,
                Priority::Visible,
                score,
                true,
                trimmed.len() + 1,
                trimmed,
                EntrySource::ExtraDir(index),
            ));
        }
    }

    if ranked.len() < limit && check_typo {
        for index in typo_candidates {
            let candidate = &catalog[index];
            if let Some((quality, score)) = candidate_typo_score(candidate, &needle) {
                let display = display_path_cow(&candidate.path);
                let raw_str = display.as_ref();
                let is_open =
                    !candidate.directory && !open_paths.is_empty() && open_paths.contains(raw_str);
                let display_len = raw_str.len() + usize::from(candidate.directory);
                let sort_key = candidate.path.to_str().unwrap_or("");
                ranked.push(make_entry(
                    is_open,
                    quality,
                    candidate.priority,
                    score,
                    candidate.directory,
                    display_len,
                    sort_key,
                    EntrySource::Catalog(index),
                ));
            }
        }
    }

    let cmp_key = |a: &RankKey<'_>, b: &RankKey<'_>| {
        (a.0, a.1, a.2, a.3, a.4, a.5, a.6).cmp(&(b.0, b.1, b.2, b.3, b.4, b.5, b.6))
    };

    if ranked.len() > limit {
        ranked.select_nth_unstable_by(limit, cmp_key);
        ranked.truncate(limit);
    }
    ranked.sort_unstable_by(cmp_key);

    ranked
        .into_iter()
        .map(|entry| {
            let is_open = entry.7;
            match entry.8 {
                EntrySource::Catalog(index) => {
                    let candidate = &catalog[index];
                    let display = display_path_cow(&candidate.path);
                    let path = if candidate.directory {
                        format!("{display}/")
                    } else {
                        display.into_owned()
                    };
                    QuickPathHit {
                        path,
                        is_dir: candidate.directory,
                        is_open,
                    }
                }
                EntrySource::ExtraFile(index) => QuickPathHit {
                    path: extra_files[index].clone(),
                    is_dir: false,
                    is_open,
                },
                EntrySource::ExtraDir(index) => {
                    let trimmed = extra_dirs[index].trim_end_matches('/');
                    QuickPathHit {
                        path: format!("{trimmed}/"),
                        is_dir: true,
                        is_open: false,
                    }
                }
            }
        })
        .collect()
}

impl FileSearch {
    pub(crate) fn new(
        paths: Catalog,
        query: FileQuery,
        titles: Arc<TitleCache>,
        revision: u64,
        cancelled: impl Fn() -> bool,
    ) -> Result<Self> {
        let filter = PathFilter::new(&query.scope, query.file_type)?;
        let (dirs_only, needle) = parse_file_query(&query.query);
        let recent: HashMap<_, _> = query
            .recent
            .into_iter()
            .enumerate()
            .map(|(i, p)| (p, i))
            .collect();
        let mut accepted = Vec::new();
        let mut pending = VecDeque::new();
        let cache = titles.0.lock().unwrap();
        for (index, candidate) in paths.iter().enumerate() {
            if cancelled() {
                accepted.clear();
                pending.clear();
                break;
            }
            if filter.accepts_candidate(candidate, query.include_directories)
                && (!dirs_only || candidate.directory)
            {
                accepted.push(index);
                if !candidate.directory
                    && candidate.priority != Priority::Other
                    && is_markdown(&candidate.path)
                    && cache
                        .entries
                        .get(&candidate.path)
                        .is_none_or(|entry| entry.revision != revision)
                {
                    pending.push_back(index);
                }
            }
        }
        drop(cache);
        Ok(Self {
            paths,
            accepted,
            probed: Vec::new(),
            pending,
            titles,
            revision,
            filter,
            include_directories: query.include_directories,
            needle,
            dirs_only,
            recent,
            probe: None,
            catalog_incomplete_or_capped: false,
            first_page: true,
        })
    }

    pub(crate) fn with_probe(
        mut self,
        probe: Option<Arc<ProbeCache>>,
        catalog_incomplete_or_capped: bool,
    ) -> Self {
        self.probe = probe;
        self.catalog_incomplete_or_capped = catalog_incomplete_or_capped;
        self
    }

    pub(crate) fn next_page(
        &mut self,
        repo: &Repository,
        cancelled: impl Fn() -> bool,
    ) -> Result<FileSearchPage> {
        if self.first_page {
            self.first_page = false;
            if repo.ssh.is_none()
                && !self.needle.is_empty()
                && (self.needle.contains('/') || self.catalog_incomplete_or_capped)
            {
                let existing: HashSet<&Path> =
                    self.paths.iter().map(|c| c.path.as_path()).collect();
                let probed = probe::probe_query(
                    &repo.root,
                    self.probe.as_deref(),
                    &self.needle,
                    self.filter.file_type,
                    self.include_directories,
                    self.dirs_only,
                    self.catalog_incomplete_or_capped,
                    &existing,
                    &cancelled,
                );
                self.probed = probed
                    .into_iter()
                    .filter(|candidate| {
                        self.filter
                            .accepts_candidate(candidate, self.include_directories)
                            && (!self.dirs_only || candidate.directory)
                    })
                    .collect();
            }
            let page = self.rank_page(&cancelled)?;
            if !page.results.items.is_empty() || self.pending.is_empty() || cancelled() {
                return Ok(page);
            }
            // No path/cached-title match yet: probe a small batch synchronously so title matches appear on page 1.
            self.probe_titles_batch(repo, &cancelled, 64, Duration::from_millis(40))?;
            return self.rank_page(&cancelled);
        }
        self.page_with_limit(repo, cancelled, 256, Duration::from_millis(120))
    }

    fn probe_titles_batch(
        &mut self,
        repo: &Repository,
        cancelled: &impl Fn() -> bool,
        batch_limit: usize,
        time_budget: Duration,
    ) -> Result<()> {
        if repo.ssh.is_some() {
            #[cfg(feature = "desktop")]
            {
                let mut batch = Vec::new();
                while batch.len() < crate::repository::markdown_title::MARKDOWN_TITLE_BATCH
                    && batch.len() < batch_limit
                {
                    let Some(index) = self.pending.pop_front() else {
                        break;
                    };
                    if cancelled() {
                        self.pending.push_front(index);
                        return Ok(());
                    }
                    batch.push(self.paths[index].path.clone());
                }
                self.titles
                    .refresh_batch_remote(repo, &batch, self.revision);
            }
            return Ok(());
        }
        let started = Instant::now();
        let mut processed = 0usize;
        while let Some(index) = self.pending.pop_front() {
            if cancelled() {
                self.pending.push_front(index);
                return Ok(());
            }
            self.titles
                .refresh_file(repo, &self.paths[index].path, self.revision);
            processed += 1;
            if processed >= batch_limit || started.elapsed() >= time_budget {
                break;
            }
        }
        Ok(())
    }

    fn page_with_limit(
        &mut self,
        repo: &Repository,
        cancelled: impl Fn() -> bool,
        batch_limit: usize,
        time_budget: Duration,
    ) -> Result<FileSearchPage> {
        self.first_page = false;
        self.probe_titles_batch(repo, &cancelled, batch_limit, time_budget)?;
        if cancelled() {
            return Ok(FileSearchPage {
                results: Results::default(),
                indexing: false,
            });
        }
        self.rank_page(&cancelled)
    }

    fn rank_page(&self, cancelled: &impl Fn() -> bool) -> Result<FileSearchPage> {
        const LIMIT: usize = 200;
        let cache = self.titles.0.lock().unwrap();
        let mut ranked = Vec::new();
        let mut seen_paths = HashSet::new();
        for candidate in self
            .accepted
            .iter()
            .map(|&index| &self.paths[index])
            .chain(self.probed.iter())
        {
            if cancelled() {
                return Ok(FileSearchPage {
                    results: Results::default(),
                    indexing: false,
                });
            }
            let Candidate {
                priority,
                path,
                directory,
                ..
            } = candidate;
            if self.dirs_only && !*directory {
                continue;
            }
            let cached = (!*directory && *priority != Priority::Other && is_markdown(path))
                .then(|| cache.entries.get(path))
                .flatten();
            let title_lower = cached.and_then(|entry| entry.lower.as_deref());
            let score_hit = if *directory {
                candidate_score(candidate, &self.needle)
            } else {
                score_candidate(candidate, title_lower, &self.needle)
            };
            if let Some((quality, score)) = score_hit {
                if !seen_paths.insert(path.as_path()) {
                    continue;
                }
                let visit = self.recent.get(path).copied().unwrap_or(usize::MAX);
                let title = cached.and_then(|entry| entry.title.as_deref());
                ranked.push((
                    Reverse(quality),
                    *priority,
                    Reverse(score),
                    visit,
                    *directory,
                    path,
                    title,
                ));
            }
        }
        if ranked.len() < 10 && typo_query_eligible(&self.needle) {
            for candidate in self
                .accepted
                .iter()
                .map(|&index| &self.paths[index])
                .chain(self.probed.iter())
            {
                if cancelled() {
                    return Ok(FileSearchPage {
                        results: Results::default(),
                        indexing: false,
                    });
                }
                if self.dirs_only && !candidate.directory {
                    continue;
                }
                if seen_paths.contains(candidate.path.as_path()) {
                    continue;
                }
                if let Some((quality, score)) = candidate_typo_score(candidate, &self.needle) {
                    if !seen_paths.insert(candidate.path.as_path()) {
                        continue;
                    }
                    let visit = self
                        .recent
                        .get(&candidate.path)
                        .copied()
                        .unwrap_or(usize::MAX);
                    let cached = (!candidate.directory
                        && candidate.priority != Priority::Other
                        && is_markdown(&candidate.path))
                    .then(|| cache.entries.get(&candidate.path))
                    .flatten();
                    let title = cached.and_then(|entry| entry.title.as_deref());
                    ranked.push((
                        Reverse(quality),
                        candidate.priority,
                        Reverse(score),
                        visit,
                        candidate.directory,
                        &candidate.path,
                        title,
                    ));
                }
            }
        }
        let truncated = ranked.len() > LIMIT;
        if truncated {
            ranked.select_nth_unstable(LIMIT);
            ranked.truncate(LIMIT);
        }
        ranked.sort_unstable();
        let items = ranked
            .into_iter()
            .map(|(_, _, _, _, directory, path, title)| FileHit {
                path: path.clone(),
                title: title.map(str::to_owned),
                directory,
            })
            .collect();
        Ok(FileSearchPage {
            results: Results {
                items,
                truncated,
                skipped: 0,
            },
            indexing: !self.pending.is_empty(),
        })
    }
}

pub(crate) fn search_files(
    paths: &[Candidate],
    query: &FileQuery,
    cancelled: impl Fn() -> bool,
) -> Result<Results<PathBuf>> {
    const LIMIT: usize = 200;
    let filter = PathFilter::new(&query.scope, query.file_type)?;
    let (dirs_only, needle) = parse_file_query(&query.query);
    let recent: HashMap<_, _> = query
        .recent
        .iter()
        .enumerate()
        .map(|(i, p)| (p, i))
        .collect();
    let mut ranked = Vec::new();
    let mut accepted = Vec::new();
    let check_typo = typo_query_eligible(&needle);
    for candidate in paths {
        if cancelled() {
            return Ok(Results::default());
        }
        if filter.accepts_candidate(candidate, query.include_directories)
            && (!dirs_only || candidate.directory)
        {
            if let Some((quality, score)) = candidate_score(candidate, &needle) {
                let visit = recent.get(&candidate.path).copied().unwrap_or(usize::MAX);
                ranked.push((
                    Reverse(quality),
                    candidate.priority,
                    Reverse(score),
                    visit,
                    candidate.directory,
                    &candidate.path,
                ));
            } else if check_typo {
                accepted.push(candidate);
            }
        }
    }
    if ranked.len() < 10 && check_typo {
        for candidate in accepted {
            if cancelled() {
                return Ok(Results::default());
            }
            if let Some((quality, score)) = candidate_typo_score(candidate, &needle) {
                let visit = recent.get(&candidate.path).copied().unwrap_or(usize::MAX);
                ranked.push((
                    Reverse(quality),
                    candidate.priority,
                    Reverse(score),
                    visit,
                    candidate.directory,
                    &candidate.path,
                ));
            }
        }
    }
    let truncated = ranked.len() > LIMIT;
    if truncated {
        ranked.select_nth_unstable(LIMIT);
        ranked.truncate(LIMIT);
    }
    ranked.sort_unstable();
    Ok(Results {
        truncated,
        skipped: 0,
        items: ranked
            .into_iter()
            .map(|(_, _, _, _, _, path)| path.clone())
            .collect(),
    })
}

fn subsequence_gaps(haystack: &str, query: &str) -> Option<usize> {
    if query.is_ascii() {
        let bytes = haystack.as_bytes();
        let mut start = 0;
        let mut gaps = 0;
        for &needle in query.as_bytes() {
            let next = memchr::memchr(needle, &bytes[start..])?;
            gaps += next;
            start += next + 1;
        }
        return Some(gaps);
    }
    let mut start = 0;
    let mut gaps = 0;
    for needle in query.chars() {
        let next = haystack[start..].find(needle)?;
        gaps += next;
        start += next + needle.len_utf8();
    }
    Some(gaps)
}

fn subsequence_gaps_combined(path: &str, title: &str, query: &str) -> Option<usize> {
    let mut start = 0usize;
    let mut gaps = 0usize;
    let sep_start = path.len();
    let title_start = path.len() + 1;
    let find_next = |from: usize, needle: char| -> Option<(usize, usize)> {
        if from < sep_start {
            if let Some(pos) = path[from..].find(needle) {
                return Some((from + pos, needle.len_utf8()));
            }
            if needle == ' ' {
                return Some((sep_start, 1));
            }
            let pos = title.find(needle)?;
            Some((title_start + pos, needle.len_utf8()))
        } else if from == sep_start {
            if needle == ' ' {
                return Some((sep_start, 1));
            }
            let pos = title.find(needle)?;
            Some((title_start + pos, needle.len_utf8()))
        } else {
            let local = from - title_start;
            let pos = title[local..].find(needle)?;
            Some((from + pos, needle.len_utf8()))
        }
    };
    for needle in query.chars() {
        let (pos, len) = find_next(start, needle)?;
        gaps += pos - start;
        start = pos + len;
    }
    Some(gaps)
}

fn segment_prefix_match(path: &str, query: &str) -> bool {
    let mut q_iter = query.split('/').filter(|part| !part.is_empty());
    let Some(first_q) = q_iter.next() else {
        return false;
    };
    let rest_q: Vec<&str> = q_iter.collect();
    if rest_q.is_empty() {
        return false;
    }
    let segments: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    let needed = 1 + rest_q.len();
    if segments.len() < needed {
        return false;
    }
    for start in 0..=segments.len() - needed {
        if !segments[start].starts_with(first_q) {
            continue;
        }
        if rest_q
            .iter()
            .enumerate()
            .all(|(i, q)| segments[start + 1 + i].starts_with(q))
        {
            return true;
        }
    }
    false
}

pub(crate) fn file_score_parts(path: &str, name: &str, query: &str) -> Option<(u8, isize)> {
    if query.is_empty() {
        return Some((0, 0));
    }
    if path == query {
        return Some((6, 0));
    }
    if name == query {
        return Some((5, 0));
    }
    if name.starts_with(query) {
        return Some((4, -(name.len() as isize)));
    }
    if name.contains(query) {
        return Some((3, -(name.len() as isize)));
    }
    if query.contains('/') {
        let trimmed = query.strip_prefix("./").unwrap_or(query);
        if !trimmed.is_empty() {
            if path == trimmed {
                return Some((6, 0));
            }
            if path.starts_with(trimmed) {
                return Some((4, -(path.len() as isize)));
            }
            if segment_prefix_match(path, trimmed) {
                return Some((3, -(path.len() as isize)));
            }
            if path.contains(trimmed) {
                return Some((2, -(path.len() as isize)));
            }
        }
    }
    if path.contains(query) {
        return Some((2, -(path.len() as isize)));
    }
    let gaps = subsequence_gaps(path, query)?;
    Some((1, -((path.len() + gaps) as isize)))
}

#[cfg(test)]
fn file_score_lower(path: &str, query: &str) -> Option<(u8, isize)> {
    let name = path.rsplit('/').next()?;
    file_score_parts(path, name, query)
}

fn typo_query_eligible(query: &str) -> bool {
    let trimmed = query.strip_prefix("./").unwrap_or(query);
    !trimmed.is_empty() && trimmed.chars().count() >= 3
}

pub(crate) fn damerau_osa_le_1(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if a.is_ascii() && b.is_ascii() {
        let ab = a.as_bytes();
        let bb = b.as_bytes();
        if ab.len().abs_diff(bb.len()) > 1 {
            return false;
        }
        let min_len = ab.len().min(bb.len());
        let mut p = 0;
        while p < min_len && ab[p] == bb[p] {
            p += 1;
        }
        let mut s = 0;
        while s < min_len - p && ab[ab.len() - 1 - s] == bb[bb.len() - 1 - s] {
            s += 1;
        }
        let ra = &ab[p..ab.len() - s];
        let rb = &bb[p..bb.len() - s];
        return match (ra.len(), rb.len()) {
            (0, 1) | (1, 0) | (1, 1) => true,
            (2, 2) => ra[0] == rb[1] && ra[1] == rb[0],
            _ => false,
        };
    }
    let ac: Vec<char> = a.chars().take(65).collect();
    let bc: Vec<char> = b.chars().take(65).collect();
    if ac.len() > 64 || bc.len() > 64 || ac.len().abs_diff(bc.len()) > 1 {
        return false;
    }
    let min_len = ac.len().min(bc.len());
    let mut p = 0;
    while p < min_len && ac[p] == bc[p] {
        p += 1;
    }
    let mut s = 0;
    while s < min_len - p && ac[ac.len() - 1 - s] == bc[bc.len() - 1 - s] {
        s += 1;
    }
    let ra = &ac[p..ac.len() - s];
    let rb = &bc[p..bc.len() - s];
    match (ra.len(), rb.len()) {
        (0, 1) | (1, 0) | (1, 1) => true,
        (2, 2) => ra[0] == rb[1] && ra[1] == rb[0],
        _ => false,
    }
}

fn typo_leaf_match(name: &str, query: &str) -> bool {
    if query.chars().count() < 3 {
        return false;
    }
    if damerau_osa_le_1(name, query) {
        return true;
    }
    let stem = name.split('.').next().unwrap_or(name);
    if stem != name && damerau_osa_le_1(stem, query) {
        return true;
    }
    let q_chars = query.chars().count();
    let n_chars = name.chars().count();
    for target_chars in [q_chars.saturating_sub(1), q_chars, q_chars + 1] {
        if target_chars >= 2 && target_chars <= n_chars {
            let prefix = match name.char_indices().nth(target_chars) {
                Some((idx, _)) => &name[..idx],
                None => name,
            };
            if damerau_osa_le_1(prefix, query) {
                return true;
            }
        }
    }
    false
}

fn typo_dir_match(dir: &str, query_dir: &str) -> bool {
    if file_score_parts(dir, dir.rsplit('/').next().unwrap_or(dir), query_dir).is_some() {
        return true;
    }
    let last_q = query_dir.rsplit('/').next().unwrap_or(query_dir);
    let last_d = dir.rsplit('/').next().unwrap_or(dir);
    last_q.chars().count() >= 3 && damerau_osa_le_1(last_d, last_q)
}

fn candidate_typo_score(candidate: &Candidate, query: &str) -> Option<(u8, isize)> {
    let query = query.strip_prefix("./").unwrap_or(query);
    if query.is_empty() {
        return None;
    }
    let (path, name) = candidate.normalized()?;
    if let Some((q_dir, q_leaf)) = query.rsplit_once('/') {
        if q_leaf.is_empty() {
            return typo_dir_match(path, q_dir).then_some((0, -(path.len() as isize)));
        }
        let (p_dir, _) = path.rsplit_once('/')?;
        if typo_dir_match(p_dir, q_dir)
            && (file_score_parts(name, name, q_leaf).is_some() || typo_leaf_match(name, q_leaf))
        {
            return Some((0, -(path.len() as isize)));
        }
        return None;
    }
    typo_leaf_match(name, query).then_some((0, -(name.len() as isize)))
}

fn candidate_score(candidate: &Candidate, query: &str) -> Option<(u8, isize)> {
    if query.is_empty() {
        return Some((0, 0));
    }
    let (path, name) = candidate.normalized()?;
    file_score_parts(path, name, query)
}

fn title_score(title: &str, query: &str) -> Option<(u8, isize)> {
    if query.is_empty() {
        return Some((0, 0));
    }
    if title == query {
        return Some((5, 0));
    }
    if title.starts_with(query) {
        return Some((4, -(title.len() as isize)));
    }
    if title.contains(query) {
        return Some((3, -(title.len() as isize)));
    }
    let gaps = subsequence_gaps(title, query)?;
    Some((1, -((title.len() + gaps) as isize)))
}

fn score_candidate(
    candidate: &Candidate,
    title_lower: Option<&str>,
    query: &str,
) -> Option<(u8, isize)> {
    if query.is_empty() {
        return Some((0, 0));
    }
    let (path_lower, name_lower) = candidate.normalized()?;
    let mut best = file_score_parts(path_lower, name_lower, query);
    let Some(title) = title_lower else {
        return best;
    };
    if let Some(title_match) = title_score(title, query) {
        best = best.max(Some(title_match));
    }
    if best.is_none_or(|(quality, _)| quality <= 1)
        && let Some(gaps) = subsequence_gaps_combined(path_lower, title, query)
    {
        let combined_len = path_lower.len() + 1 + title.len();
        best = best.max(Some((1, -((combined_len + gaps) as isize))));
    }
    best
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Results<T> {
    pub items: Vec<T>,
    pub truncated: bool,
    pub skipped: usize,
}

impl<T> Default for Results<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            truncated: false,
            skipped: 0,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct TextHit {
    pub path: PathBuf,
    pub fingerprint: [u8; 32],
    pub range: Range<usize>,
    pub line: u32,
    pub snippet: String,
    pub mark: Range<usize>,
    pub clipped: bool,
}

pub(crate) fn fingerprint(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

pub(crate) fn search_visible_text(
    repo: &Repository,
    query: &TextQuery,
) -> Result<Results<TextHit>> {
    if query.query.is_empty() {
        return Ok(Results::default());
    }
    let paths = visible_candidates(crate::repository::worktree_paths(&repo.root)?);
    TextSearch::new(paths.into(), query, FileType::All, || false)?.page(repo, || false, 5000, false)
}

struct FileMatches<'a> {
    text: &'a str,
    hits: Matches<'a, 'a, str>,
    lines: std::iter::Peekable<memchr::Memchr<'a>>,
    line: u32,
    line_start: usize,
}

enum SearchText {
    Buffered(String),
    Snapshot(memmap2::Mmap),
}

self_cell::self_cell! {
    struct SearchFile {
        owner: (Arc<Regex>, SearchText),

        #[not_covariant]
        dependent: FileMatches,
    }
}

enum MatchStep {
    End,
    Empty,
    Hit(TextHit),
}

impl SearchFile {
    fn open(pattern: Arc<Regex>, text: SearchText) -> Result<Self> {
        Self::try_new((pattern, text), |(pattern, text)| {
            let text = match text {
                SearchText::Buffered(text) => text,
                SearchText::Snapshot(snapshot) => std::str::from_utf8(snapshot)?,
            };
            Ok(FileMatches {
                text,
                hits: pattern.find_iter(text),
                lines: memchr::memchr_iter(b'\n', text.as_bytes()).peekable(),
                line: 0,
                line_start: 0,
            })
        })
    }

    fn next_hit(&mut self, path: &Path, hash: &mut Option<[u8; 32]>) -> Result<MatchStep> {
        self.with_dependent_mut(|_, file| {
            let text = file.text;
            let Some(hit) = file.hits.next() else {
                return Ok(MatchStep::End);
            };
            let hit = hit.with_context(|| {
                t!("locator.regex_match_failed", path = path.display()).into_owned()
            })?;
            if hit.start() == hit.end() {
                return Ok(MatchStep::Empty);
            }
            while let Some(offset) = file.lines.next_if(|offset| *offset < hit.start()) {
                file.line_start = offset + 1;
                file.line = file.line.saturating_add(1);
            }
            let line_end = file.lines.peek().copied().unwrap_or(text.len());
            let left =
                text.ceil_char_boundary(file.line_start.max(hit.start().saturating_sub(100)));
            let right = text.floor_char_boundary(line_end.min(hit.start() + 400));
            Ok(MatchStep::Hit(TextHit {
                path: path.to_owned(),
                fingerprint: *hash.get_or_insert_with(|| fingerprint(text)),
                range: hit.range(),
                line: file.line,
                snippet: text[left..right].to_owned(),
                mark: hit.start() - left..hit.end().min(right) - left,
                clipped: left > file.line_start || right < line_end || hit.end() > line_end,
            }))
        })
    }
}

pub(crate) struct TextSearch {
    pattern: Arc<Regex>,
    paths: Catalog,
    matching: std::vec::IntoIter<usize>,
    deferred: VecDeque<usize>,
    current: Option<(usize, SearchFile, Option<[u8; 32]>)>,
}

impl TextSearch {
    pub(crate) fn new(
        paths: Catalog,
        query: &TextQuery,
        file_type: FileType,
        cancelled: impl Fn() -> bool,
    ) -> Result<Self> {
        let filter = PathFilter::new(&query.scope, file_type)?;
        let pattern = Arc::new(query.compile_pattern(usize::MAX)?);
        let mut matching = Vec::new();
        if !query.query.is_empty() {
            for (index, candidate) in paths.iter().enumerate() {
                if cancelled() {
                    matching.clear();
                    break;
                }
                if !candidate.directory && filter.accepts(&candidate.path) {
                    matching.push(index);
                }
            }
        }
        Ok(Self {
            pattern,
            paths,
            matching: matching.into_iter(),
            deferred: VecDeque::new(),
            current: None,
        })
    }

    pub(crate) fn next_page(
        &mut self,
        repo: &Repository,
        cancelled: impl Fn() -> bool,
    ) -> Result<Results<TextHit>> {
        self.page(repo, cancelled, 256, true)
    }

    fn page(
        &mut self,
        repo: &Repository,
        cancelled: impl Fn() -> bool,
        file_batch: usize,
        yield_before_large: bool,
    ) -> Result<Results<TextHit>> {
        let mut result = Results::default();
        let mut files = 0;
        let mut bytes = 0u64;
        loop {
            if cancelled() {
                break;
            }
            if self.current.is_none() && self.matching.len() == 0 && self.deferred.is_empty() {
                break;
            }
            if result.items.len() == 500 {
                result.truncated = true;
                break;
            }
            if let Some((index, file, hash)) = &mut self.current {
                match file.next_hit(&self.paths[*index].path, hash)? {
                    MatchStep::Hit(hit) => result.items.push(hit),
                    MatchStep::Empty => {}
                    MatchStep::End => self.current = None,
                }
            } else {
                // Yield between batches so the client can show results and cancel the search.
                let large = self.matching.len() == 0;
                if files >= file_batch
                    || bytes >= 32 * 1024 * 1024
                    || (large && yield_before_large && !result.items.is_empty())
                {
                    result.truncated = true;
                    break;
                }
                let index = if large {
                    self.deferred.pop_front().unwrap()
                } else {
                    self.matching.next().unwrap()
                };
                files += 1;
                let path = &self.paths[index].path;
                let Ok((file, size)) = repo.resolve(path).and_then(|path| {
                    let file = File::open(path)?;
                    let size = file.metadata()?.len();
                    Ok((file, size))
                }) else {
                    result.skipped += 1;
                    continue;
                };
                if !large && size > MAX_FILE_BYTES {
                    self.deferred.push_back(index);
                    continue;
                }
                bytes = bytes.saturating_add(size);
                let text = if size > MAX_FILE_BYTES {
                    match searchable_snapshot(file, size, &cancelled) {
                        Ok(Some(snapshot)) => Ok(SearchText::Snapshot(snapshot)),
                        Ok(None) => continue,
                        Err(error) => Err(error),
                    }
                } else {
                    read_document_bytes(file)
                        .and_then(Document::decode)
                        .map(|document| SearchText::Buffered(document.into_text()))
                };
                match text.and_then(|text| SearchFile::open(self.pattern.clone(), text)) {
                    Ok(file) => self.current = Some((index, file, None)),
                    Err(error)
                        if !large
                            && matches!(error.downcast_ref(), Some(FileReadIssue::TooLarge(_))) =>
                    {
                        self.deferred.push_back(index);
                    }
                    Err(_) => result.skipped += 1,
                }
            }
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init(root: &Path, args: &[&str]) -> Result<()> {
        assert!(
            std::process::Command::new("git")
                .current_dir(root)
                .args(args)
                .status()?
                .success()
        );
        Ok(())
    }

    #[test]
    fn glob_search_matches_folders_at_each_depth_and_preserves_groups() -> Result<()> {
        let globs = compile_globs("*.{md,rs}, configs/, file[,].toml, []]file")?;
        for path in [
            "README.md",
            "src/lib.rs",
            "nested/configs/settings.toml",
            "file,.toml",
            "nested/]file",
        ] {
            assert!(globs.is_match(path), "missing {path}");
        }
        assert!(!globs.is_match("README.md.bak"));
        assert!(!globs.is_match("nested/configs-other/settings.toml"));
        let globs = compile_globs("./docs, .toml")?;
        assert!(globs.is_match("docs/nested/guide.md"));
        assert!(globs.is_match("deep/config.toml"));
        assert!(!globs.is_match("nested/docs/guide.md"));
        assert!(compile_globs("./")?.is_match("nested/docs/guide.md"));
        assert!(compile_globs("*.{md,rs").is_err());
        assert_eq!(
            compile_globs("*.MD")?.is_match("nested/file.md"),
            cfg!(any(windows, target_os = "macos"))
        );
        Ok(())
    }

    #[test]
    fn locator_regex_continues_past_the_editor_backtracking_budget() -> Result<()> {
        let query = TextQuery {
            query: r"^(?:(a)|(aa))+\1b".into(),
            regex: true,
            ..Default::default()
        };
        let text = format!("{}!", "a".repeat(25));
        assert!(query.compile_pattern(100_000)?.find(&text).is_err());
        assert!(query.compile_pattern(usize::MAX)?.find(&text)?.is_none());
        Ok(())
    }

    #[test]
    fn file_matches_include_ignored_paths_and_prefer_git_on_equal_quality() -> Result<()> {
        use std::fs;

        let folder = tempfile::tempdir()?;
        let root = folder.path();
        init(root, &["init", "-q"])?;
        fs::write(root.join(".gitignore"), "build/\ntracked/\n")?;
        fs::write(root.join(".git/info/exclude"), "*.local.MDX\n")?;
        for dir in ["build", "tracked", "notes", "nested"] {
            fs::create_dir(root.join(dir))?;
        }
        init(&root.join("nested"), &["init", "-q"])?;
        for path in [
            "tracked/guide.MDX",
            "notes/guide.MDX",
            "notes/guide.MDX.rs",
            "build/guide.MDX",
            "build/.hidden.local.MDX",
            "nested/guide.MDX",
            "nested/.git/internal.MDX",
        ] {
            fs::write(root.join(path), "")?;
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink("notes", root.join("alias"))?;
        init(
            root,
            &["add", "-f", "tracked/guide.MDX", "notes/guide.MDX.rs"],
        )?;
        let repo = Repository::open(root)?;
        let cache = PathCache::default();
        let paths = cache.load(&repo, 0, &|| false)?;
        let mut query = FileQuery {
            query: "guide.MDX".into(),
            scope: Scope::default(),
            recent: vec![PathBuf::from("build/guide.MDX")],
            file_type: FileType::All,
            include_directories: false,
        };
        assert_eq!(
            search_files(&paths, &query, || false)?.items,
            [
                "tracked/guide.MDX",
                "notes/guide.MDX",
                "build/guide.MDX",
                "nested/guide.MDX",
                "notes/guide.MDX.rs",
            ]
            .map(PathBuf::from)
        );

        query.query = "build/guide.MDX".into();
        assert_eq!(
            search_files(&paths, &query, || false)?.items.first(),
            Some(&PathBuf::from("build/guide.MDX"))
        );

        query.query.clear();
        query.file_type = FileType::Markdown;
        query.scope.exclude = "nested/**".into();
        assert_eq!(
            search_files(&paths, &query, || false)?.items,
            [
                "tracked/guide.MDX",
                "notes/guide.MDX",
                "build/guide.MDX",
                "build/.hidden.local.MDX",
            ]
            .map(PathBuf::from)
        );
        query.scope.exclude.clear();
        query.scope.include = "build/**".into();
        assert_eq!(search_files(&paths, &query, || false)?.items.len(), 2);
        fs::rename(
            root.join("build/.hidden.local.MDX"),
            root.join("build/new.MD"),
        )?;
        let refreshed = cache.load(&repo, 1, &|| false)?;
        assert_eq!(
            search_files(&refreshed, &query, || false)?.items,
            ["build/guide.MDX", "build/new.MD",].map(PathBuf::from)
        );
        Ok(())
    }

    #[test]
    fn text_pages_resume_inside_a_file_and_markdown_filters_before_search() -> Result<()> {
        use std::fs;

        let folder = tempfile::tempdir()?;
        let root = folder.path();
        init(root, &["init", "-q"])?;
        fs::write(root.join(".gitignore"), "build/\n")?;
        fs::create_dir(root.join("build"))?;
        fs::write(root.join("src.rs"), "needle\n".repeat(501))?;
        fs::write(root.join("build/guide.MD"), "first\nneedle\n")?;
        init(root, &["add", "src.rs"])?;
        let repo = Repository::open(root)?;
        let paths = collect_paths(&repo.root, &|| false)?;
        let query = TextQuery {
            query: "needle".into(),
            ..Default::default()
        };
        let mut all = TextSearch::new(paths.clone(), &query, FileType::All, || false)?;
        let first = all.next_page(&repo, || false)?;
        assert!(first.truncated);
        assert_eq!(first.items.len(), 500);
        assert!(
            first
                .items
                .iter()
                .all(|hit| hit.path == Path::new("src.rs"))
        );
        assert_eq!(first.items.last().unwrap().line, 499);
        let second = all.next_page(&repo, || false)?;
        assert!(!second.truncated);
        assert_eq!(second.items.len(), 2);
        assert_eq!(second.items[0].path, Path::new("src.rs"));
        assert_eq!(second.items[0].line, 500);
        assert_eq!(second.items[0].range, 3500..3506);
        assert_eq!(second.items[1].path, Path::new("build/guide.MD"));
        let docs = TextSearch::new(paths, &query, FileType::Markdown, || false)?
            .next_page(&repo, || false)?;
        assert!(!docs.truncated);
        assert_eq!(docs.items.len(), 1);
        assert_eq!(docs.items[0].path, Path::new("build/guide.MD"));
        assert_eq!(docs.items[0].line, 1);
        Ok(())
    }

    #[test]
    fn searches_scoped_utf8_crlf_text_with_unicode_word_boundaries() -> Result<()> {
        let folder = tempfile::tempdir()?;
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(folder.path())
                .status()?
                .success()
        );
        let root = folder.path();
        std::fs::create_dir(root.join("src"))?;
        std::fs::write(
            root.join("src/main.rs"),
            "\u{feff}🙂 Alpha\r\nAlphaβ\r\nALPHA\r\n",
        )?;
        std::fs::write(root.join("src/excluded.rs"), "Alpha")?;
        std::fs::write(root.join("README.md"), "Alpha")?;
        std::fs::write(root.join("src/binary.rs"), [0])?;
        let repo = Repository::open(root)?;
        let query = TextQuery {
            query: "alpha".to_owned(),
            scope: Scope {
                include: "src/**".into(),
                exclude: "**/excluded.rs".into(),
            },
            whole_word: true,
            ..Default::default()
        };
        let paths = collect_paths(&repo.root, &|| false)?;
        let result = TextSearch::new(paths.clone(), &query, FileType::All, || false)?
            .next_page(&repo, || false)?;
        assert_eq!(result.skipped, 1);
        assert_eq!(
            result
                .items
                .iter()
                .map(|item| item.line)
                .collect::<Vec<_>>(),
            [0, 2]
        );
        let hit = &result.items[0];
        assert_eq!(&hit.snippet[hit.mark.clone()], "Alpha");
        assert_eq!(hit.range, 5..10);
        assert!(
            TextSearch::new(paths, &query, FileType::All, || false)?
                .next_page(&repo, || true)?
                .items
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn returns_multiline_ranges_and_reports_invalid_expressions() -> Result<()> {
        let query = TextQuery {
            query: "(?<=x)foo\\nbar".into(),
            regex: true,
            ..Default::default()
        };
        let found = query
            .compile_pattern(usize::MAX)?
            .find("xfoo\nbar")?
            .unwrap();
        assert_eq!(found.range(), 1..8);
        let invalid = TextQuery {
            query: "[".into(),
            ..query
        };
        assert!(invalid.compile_pattern(usize::MAX).is_err());
        Ok(())
    }

    #[test]
    fn file_search_indexes_non_ignored_markdown_titles_and_fuzzy_matches() -> Result<()> {
        use std::fs;

        let folder = tempfile::tempdir()?;
        let root = folder.path();
        init(root, &["init", "-q"])?;
        fs::write(root.join(".gitignore"), "ignored/\n")?;
        fs::create_dir_all(root.join("plans"))?;
        fs::create_dir_all(root.join("ignored"))?;
        fs::write(
            root.join("plans/2026-11-30-a1b2.md"),
            "# 用户鉴权与会话设计方案\n",
        )?;
        fs::write(
            root.join("plans/2026-11-30-c3d4.md"),
            "---\ntitle: Architecture Overview\n---\n# Details\n",
        )?;
        fs::write(root.join("ignored/secret.md"), "# 用户鉴权与会话设计方案\n")?;
        fs::write(root.join("notes.txt"), "用户鉴权与会话设计方案")?;
        init(root, &["add", "plans/2026-11-30-a1b2.md"])?;

        let repo = Repository::open(root)?;
        let paths = collect_paths(&repo.root, &|| false)?;
        let titles = Arc::new(TitleCache::default());

        // Progressive batching: batch_limit = 1 loads one file per page.
        let mut search = FileSearch::new(
            paths.clone(),
            FileQuery {
                query: "鉴权方案".into(),
                scope: Scope::default(),
                recent: Vec::new(),
                file_type: FileType::All,
                include_directories: false,
            },
            titles.clone(),
            1,
            || false,
        )?;
        let first = search.page_with_limit(&repo, || false, 1, Duration::from_secs(5))?;
        assert!(first.indexing);
        assert_eq!(first.results.items.len(), 1);
        assert_eq!(
            first.results.items[0],
            FileHit {
                path: PathBuf::from("plans/2026-11-30-a1b2.md"),
                title: Some("用户鉴权与会话设计方案".into()),
                directory: false,
            }
        );

        let second = search.page_with_limit(&repo, || false, 10, Duration::from_secs(5))?;
        assert!(!second.indexing);
        // Ignored files must not be scanned for titles.
        assert_eq!(second.results.items.len(), 1);

        // Combined path + title subsequence match.
        let combined = FileSearch::new(
            paths.clone(),
            FileQuery {
                query: "plans/arch".into(),
                scope: Scope::default(),
                recent: Vec::new(),
                file_type: FileType::Markdown,
                include_directories: false,
            },
            titles.clone(),
            1,
            || false,
        )?
        .next_page(&repo, || false)?;
        assert!(!combined.indexing);
        assert_eq!(
            combined.results.items,
            vec![FileHit {
                path: PathBuf::from("plans/2026-11-30-c3d4.md"),
                title: Some("Architecture Overview".into()),
                directory: false,
            }]
        );

        // Ignored file is still searchable by path.
        let ignored_by_path = FileSearch::new(
            paths.clone(),
            FileQuery {
                query: "ignored/secret".into(),
                scope: Scope::default(),
                recent: Vec::new(),
                file_type: FileType::Markdown,
                include_directories: false,
            },
            titles.clone(),
            1,
            || false,
        )?
        .next_page(&repo, || false)?;
        assert_eq!(
            ignored_by_path.results.items,
            vec![FileHit {
                path: PathBuf::from("ignored/secret.md"),
                title: None,
                directory: false,
            }]
        );

        // Editing the file on disk updates the title when revision advances.
        fs::write(
            root.join("plans/2026-11-30-a1b2.md"),
            "# Updated Auth Design\n",
        )?;
        let updated = FileSearch::new(
            paths,
            FileQuery {
                query: "updated auth".into(),
                scope: Scope::default(),
                recent: Vec::new(),
                file_type: FileType::Markdown,
                include_directories: false,
            },
            titles,
            2,
            || false,
        )?
        .next_page(&repo, || false)?;
        assert_eq!(
            updated.results.items,
            vec![FileHit {
                path: PathBuf::from("plans/2026-11-30-a1b2.md"),
                title: Some("Updated Auth Design".into()),
                directory: false,
            }]
        );
        Ok(())
    }

    #[test]
    fn locator_includes_directories_empty_dirs_and_trailing_slash_filter() -> Result<()> {
        use std::fs;

        let folder = tempfile::tempdir()?;
        let root = folder.path();
        init(root, &["init", "-q"])?;
        fs::write(root.join(".gitignore"), "ignored_empty/\n")?;
        fs::create_dir_all(root.join("docs/api"))?;
        fs::create_dir_all(root.join("empty_dir"))?;
        fs::create_dir_all(root.join("ignored_empty"))?;
        fs::create_dir_all(root.join("code"))?;
        fs::write(root.join("docs/api/readme.md"), "# API\n")?;
        fs::write(root.join("code/lib.rs"), "pub fn empty_dir() {}\n")?;
        init(root, &["add", "docs/api/readme.md", "code/lib.rs"])?;

        let repo = Repository::open(root)?;
        let paths = collect_paths(&repo.root, &|| false)?;
        let titles = Arc::new(TitleCache::default());

        // Directories (including empty ones) appear when include_directories is enabled.
        let dir_hits = FileSearch::new(
            paths.clone(),
            FileQuery {
                query: "empty_dir/".into(),
                scope: Scope::default(),
                recent: Vec::new(),
                file_type: FileType::All,
                include_directories: true,
            },
            titles.clone(),
            1,
            || false,
        )?
        .next_page(&repo, || false)?;
        assert_eq!(
            dir_hits.results.items,
            vec![FileHit {
                path: PathBuf::from("empty_dir"),
                title: None,
                directory: true,
            }]
        );

        // Trailing '/' restricts to directories even if a file matches without '/'.
        let docs_dirs = FileSearch::new(
            paths.clone(),
            FileQuery {
                query: "docs/".into(),
                scope: Scope::default(),
                recent: Vec::new(),
                file_type: FileType::All,
                include_directories: true,
            },
            titles.clone(),
            1,
            || false,
        )?
        .next_page(&repo, || false)?;
        assert!(docs_dirs.results.items.iter().all(|hit| hit.directory));
        assert!(
            docs_dirs
                .results
                .items
                .iter()
                .any(|hit| hit.path == Path::new("docs"))
        );

        // Markdown mode includes ancestor directories containing markdown files, not code/empty dirs.
        let markdown_hits = FileSearch::new(
            paths.clone(),
            FileQuery {
                query: String::new(),
                scope: Scope::default(),
                recent: Vec::new(),
                file_type: FileType::Markdown,
                include_directories: true,
            },
            titles,
            1,
            || false,
        )?
        .next_page(&repo, || false)?;
        assert!(
            markdown_hits
                .results
                .items
                .iter()
                .any(|hit| hit.directory && hit.path == Path::new("docs/api"))
        );
        assert!(
            !markdown_hits
                .results
                .items
                .iter()
                .any(|hit| hit.path == Path::new("empty_dir") || hit.path == Path::new("code"))
        );

        // Text search skips directories.
        let text_hits = TextSearch::new(
            paths,
            &TextQuery {
                query: "empty_dir".into(),
                ..Default::default()
            },
            FileType::All,
            || false,
        )?
        .next_page(&repo, || false)?;
        assert_eq!(text_hits.items.len(), 1);
        assert_eq!(text_hits.items[0].path, Path::new("code/lib.rs"));
        Ok(())
    }

    #[test]
    fn direct_path_probe_finds_ignored_files_even_when_tier2_is_capped() -> Result<()> {
        use std::fs;

        let folder = tempfile::tempdir()?;
        let root = folder.path();
        init(root, &["init", "-q"])?;
        fs::write(root.join(".gitignore"), "temp/\nbulk/\n")?;
        fs::create_dir_all(root.join("temp/nested"))?;
        fs::create_dir_all(root.join("bulk"))?;
        fs::create_dir_all(root.join("outside_target"))?;
        fs::write(root.join("temp/profile.log"), "profile")?;
        fs::write(root.join("outside_target/profile_sym.log"), "sym")?;
        for idx in 0..10 {
            fs::write(root.join(format!("bulk/item_{idx:02}.txt")), "bulk")?;
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("outside_target"), root.join("temp/symlink_dir"))?;

        let repo = Repository::open(root)?;
        let cache = PathCache::default();
        let tier1 = cache.ensure_tier1(&repo, 1, &|| false)?;
        assert!(
            !tier1
                .iter()
                .any(|c| c.path == Path::new("temp/profile.log"))
        );

        let probe = Arc::new(ProbeCache::default());
        let titles = Arc::new(TitleCache::default());
        let page = FileSearch::new(
            tier1,
            FileQuery {
                query: "temp/prof".into(),
                scope: Scope::default(),
                recent: Vec::new(),
                file_type: FileType::All,
                include_directories: true,
            },
            titles.clone(),
            1,
            || false,
        )?
        .with_probe(Some(probe.clone()), true)
        .next_page(&repo, || false)?;
        assert_eq!(
            page.results.items.first().map(|hit| &hit.path),
            Some(&PathBuf::from("temp/profile.log"))
        );
        // Symlinked directories must not be traversed.
        assert!(
            !page
                .results
                .items
                .iter()
                .any(|hit| hit.path == Path::new("temp/symlink_dir/profile_sym.log"))
        );

        // Even with a tiny Tier 2 cap of 2 entries, probe still finds temp/profile.log and temp/.
        let capped = cache.build_tier2_with_limit(&repo, 1, 2, 1024 * 1024, &|| false)?;
        let snapshot = cache.snapshot_fast(1, true);
        assert!(snapshot.capped);
        let dir_page = FileSearch::new(
            capped,
            FileQuery {
                query: "temp/".into(),
                scope: Scope::default(),
                recent: Vec::new(),
                file_type: FileType::All,
                include_directories: true,
            },
            titles,
            1,
            || false,
        )?
        .with_probe(Some(probe), snapshot.capped)
        .next_page(&repo, || false)?;
        assert!(
            dir_page
                .results
                .items
                .iter()
                .any(|hit| hit.directory && hit.path == Path::new("temp"))
        );
        Ok(())
    }

    #[test]
    fn fuzzy_segment_probe_and_typo_fallback_rank_below_exact_matches() -> Result<()> {
        use std::fs;

        let folder = tempfile::tempdir()?;
        let root = folder.path();
        init(root, &["init", "-q"])?;
        fs::write(root.join(".gitignore"), "temp/\n")?;
        fs::create_dir_all(root.join("temp"))?;
        fs::write(root.join("temp/profile.log"), "profile")?;
        fs::write(root.join("temp/profi_exact.log"), "exact")?;

        let repo = Repository::open(root)?;
        let cache = PathCache::default();
        let tier1 = cache.ensure_tier1(&repo, 1, &|| false)?;
        let probe = Arc::new(ProbeCache::default());
        let titles = Arc::new(TitleCache::default());

        // Fuzzy segment query ("tmp/prof") resolves `temp/` and matches `temp/profile.log`.
        let fuzzy = FileSearch::new(
            tier1.clone(),
            FileQuery {
                query: "tmp/prof".into(),
                scope: Scope::default(),
                recent: Vec::new(),
                file_type: FileType::All,
                include_directories: false,
            },
            titles.clone(),
            1,
            || false,
        )?
        .with_probe(Some(probe.clone()), true)
        .next_page(&repo, || false)?;
        assert!(
            fuzzy
                .results
                .items
                .iter()
                .any(|hit| hit.path == Path::new("temp/profile.log"))
        );

        // Transposition typo ("temp/prfo") still finds `temp/profile.log`.
        let typo = FileSearch::new(
            tier1,
            FileQuery {
                query: "temp/prfo".into(),
                scope: Scope::default(),
                recent: Vec::new(),
                file_type: FileType::All,
                include_directories: false,
            },
            titles.clone(),
            1,
            || false,
        )?
        .with_probe(Some(probe), true)
        .next_page(&repo, || false)?;
        assert!(
            typo.results
                .items
                .iter()
                .any(|hit| hit.path == Path::new("temp/profile.log"))
        );

        // Normal exact/prefix match ranks strictly ahead of typo match.
        let candidates = vec![
            Candidate::new(
                Priority::Tracked,
                PathBuf::from("src/profi.rs"),
                false,
                false,
            ),
            Candidate::new(
                Priority::Tracked,
                PathBuf::from("src/prfo.rs"),
                false,
                false,
            ),
        ];
        let ranked = search_files(
            &candidates,
            &FileQuery {
                query: "prfo".into(),
                scope: Scope::default(),
                recent: Vec::new(),
                file_type: FileType::All,
                include_directories: false,
            },
            || false,
        )?;
        assert_eq!(ranked.items[0], PathBuf::from("src/prfo.rs"));
        assert!(file_score_lower("src/profi.rs", "prof").unwrap().0 >= 3);
        Ok(())
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn two_tier_path_cache_stale_while_revalidate_and_tier2_eviction() -> Result<()> {
        use std::fs;

        let folder = tempfile::tempdir()?;
        let root = folder.path();
        init(root, &["init", "-q"])?;
        fs::write(root.join(".gitignore"), "ignored/\n")?;
        fs::create_dir_all(root.join("src"))?;
        fs::create_dir_all(root.join("ignored/sub"))?;
        fs::write(root.join("src/main.rs"), "fn main() {}\n")?;
        fs::write(root.join("ignored/sub/data.bin"), "bin")?;
        init(root, &["add", ".gitignore", "src/main.rs"])?;

        let repo = Repository::open(root)?;
        let cache = PathCache::default();
        let tier1 = cache.ensure_tier1(&repo, 1, &|| false)?;
        assert!(tier1.iter().any(|c| c.path == Path::new("src/main.rs")));
        assert!(
            !tier1
                .iter()
                .any(|c| c.path == Path::new("ignored/sub/data.bin"))
        );
        assert!(!cache.has_tier2());

        let merged = cache.build_tier2(&repo, 1, &|| false)?;
        assert!(cache.has_tier2());
        assert!(
            merged
                .iter()
                .any(|c| c.path == Path::new("ignored/sub/data.bin"))
        );

        // Stale-while-revalidate preserves the warm catalog while marking needs_tier1/needs_tier2.
        cache.mark_stale();
        let stale_snap = cache.snapshot_fast(1, true);
        assert!(stale_snap.catalog.is_some());
        assert!(stale_snap.needs_tier1);
        assert!(stale_snap.needs_tier2);

        // Evicting Tier 2 drops ignored entries while keeping Tier 1 warm.
        cache.ensure_tier1(&repo, 2, &|| false)?;
        cache.build_tier2(&repo, 2, &|| false)?;
        let full_bytes = cache.estimated_bytes();
        let freed = cache.evict_tier2();
        assert!(freed > 0);
        assert!(!cache.has_tier2());
        assert!(cache.has_warm_catalog());
        assert!(cache.estimated_bytes() < full_bytes);
        Ok(())
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn document_tree_to_locator_catalog_preserves_visibility_priority() {
        let mut fast = HashSet::new();
        fast.insert(PathBuf::from("docs/guide.md"));
        let tree = crate::docs::DocumentTree::from_paths_with_fast(
            vec![
                PathBuf::from("docs/guide.md"),
                PathBuf::from("ignored_docs/secret.md"),
            ],
            Some(Arc::new(fast)),
        );
        let catalog = tree.to_locator_catalog();
        let guide = catalog
            .iter()
            .find(|c| c.path == Path::new("docs/guide.md"))
            .unwrap();
        let secret = catalog
            .iter()
            .find(|c| c.path == Path::new("ignored_docs/secret.md"))
            .unwrap();
        let docs_dir = catalog
            .iter()
            .find(|c| c.path == Path::new("docs"))
            .unwrap();
        let ignored_dir = catalog
            .iter()
            .find(|c| c.path == Path::new("ignored_docs"))
            .unwrap();
        assert_eq!(guide.priority, Priority::Visible);
        assert_eq!(secret.priority, Priority::Other);
        assert!(docs_dir.directory && docs_dir.has_markdown);
        assert_eq!(docs_dir.priority, Priority::Visible);
        assert!(ignored_dir.directory && ignored_dir.has_markdown);
        assert_eq!(ignored_dir.priority, Priority::Other);
    }

    #[test]
    fn first_page_returns_path_hits_without_blocking_on_cold_markdown_titles() -> Result<()> {
        use std::fs;

        let folder = tempfile::tempdir()?;
        let root = folder.path();
        init(root, &["init", "-q"])?;
        fs::create_dir_all(root.join("docs"))?;
        fs::write(root.join("docs/notes.md"), "# Notes Title\n")?;
        fs::write(root.join("docs/2026-x.md"), "# 用户鉴权与会话设计方案\n")?;
        init(root, &["add", "docs/notes.md", "docs/2026-x.md"])?;

        let repo = Repository::open(root)?;
        let paths = collect_paths(&repo.root, &|| false)?;
        let titles = Arc::new(TitleCache::default());

        // Path hit on page 1 must NOT probe disk titles synchronously.
        let path_page = FileSearch::new(
            paths.clone(),
            FileQuery {
                query: "notes.md".into(),
                scope: Scope::default(),
                recent: Vec::new(),
                file_type: FileType::All,
                include_directories: false,
            },
            titles.clone(),
            1,
            || false,
        )?
        .next_page(&repo, || false)?;
        assert!(path_page.indexing);
        assert_eq!(path_page.results.items.len(), 1);
        assert_eq!(path_page.results.items[0].path, Path::new("docs/notes.md"));
        assert!(titles.0.lock().unwrap().entries.is_empty());

        // Cold title-only query (0 path hits) still probes immediately so page 1 returns the hit.
        let title_page = FileSearch::new(
            paths,
            FileQuery {
                query: "鉴权方案".into(),
                scope: Scope::default(),
                recent: Vec::new(),
                file_type: FileType::Markdown,
                include_directories: false,
            },
            titles,
            1,
            || false,
        )?
        .next_page(&repo, || false)?;
        assert_eq!(title_page.results.items.len(), 1);
        assert_eq!(
            title_page.results.items[0],
            FileHit {
                path: PathBuf::from("docs/2026-x.md"),
                title: Some("用户鉴权与会话设计方案".into()),
                directory: false,
            }
        );
        Ok(())
    }

    #[test]
    #[cfg(feature = "desktop")]
    fn merge_open_file_hits_orders_empty_query_with_active_first_and_mru() -> Result<()> {
        let query = FileQuery {
            query: String::new(),
            scope: Scope::default(),
            recent: Vec::new(),
            file_type: FileType::All,
            include_directories: false,
        };
        let repo = Results {
            items: vec![
                FileHit {
                    path: PathBuf::from("src/a.rs"),
                    title: None,
                    directory: false,
                },
                FileHit {
                    path: PathBuf::from("src/b.rs"),
                    title: None,
                    directory: false,
                },
                FileHit {
                    path: PathBuf::from("docs/guide.md"),
                    title: Some("Guide Title".into()),
                    directory: false,
                },
            ],
            truncated: false,
            skipped: 1,
        };
        let open = vec![
            OpenFileCandidate {
                path: PathBuf::from("/outside/notes.txt"),
                match_path: PathBuf::from("/outside/notes.txt"),
                title: None,
                open_rank: 2,
            },
            OpenFileCandidate {
                path: PathBuf::from("stroll-untitled:1"),
                match_path: PathBuf::from("Untitled"),
                title: None,
                open_rank: 0,
            },
            OpenFileCandidate {
                path: PathBuf::from("docs/guide.md"),
                match_path: PathBuf::from("docs/guide.md"),
                title: None,
                open_rank: 1,
            },
            OpenFileCandidate {
                path: PathBuf::from(".env"),
                match_path: PathBuf::from(".env"),
                title: None,
                open_rank: 3,
            },
        ];
        let merged = merge_open_file_hits(repo, &open, &query)?;
        assert_eq!(merged.skipped, 1);
        assert!(!merged.truncated);
        assert_eq!(
            merged
                .items
                .iter()
                .map(|hit| hit.path.as_path())
                .collect::<Vec<_>>(),
            vec![
                Path::new("stroll-untitled:1"),
                Path::new("docs/guide.md"),
                Path::new("/outside/notes.txt"),
                Path::new(".env"),
                Path::new("src/a.rs"),
                Path::new("src/b.rs"),
            ]
        );
        assert_eq!(merged.items[1].title.as_deref(), Some("Guide Title"));
        Ok(())
    }

    #[test]
    #[cfg(feature = "desktop")]
    fn merge_open_file_hits_respects_quality_and_filters() -> Result<()> {
        let query = FileQuery {
            query: "main.rs".into(),
            scope: Scope::default(),
            recent: Vec::new(),
            file_type: FileType::All,
            include_directories: false,
        };
        let repo = Results {
            items: vec![
                FileHit {
                    path: PathBuf::from("src/main.rs"),
                    title: None,
                    directory: false,
                },
                FileHit {
                    path: PathBuf::from("bin/main.rs"),
                    title: None,
                    directory: false,
                },
            ],
            truncated: false,
            skipped: 0,
        };
        let open = vec![
            // Subsequence match only (quality 1) should stay below exact filename matches (quality 5).
            OpenFileCandidate {
                path: PathBuf::from("domain_notes.rs"),
                match_path: PathBuf::from("domain_notes.rs"),
                title: None,
                open_rank: 0,
            },
            // Same quality (5) as src/main.rs should win above closed repo match.
            OpenFileCandidate {
                path: PathBuf::from("bin/main.rs"),
                match_path: PathBuf::from("bin/main.rs"),
                title: None,
                open_rank: 1,
            },
        ];
        let merged = merge_open_file_hits(repo, &open, &query)?;
        assert_eq!(
            merged
                .items
                .iter()
                .map(|hit| hit.path.as_path())
                .collect::<Vec<_>>(),
            vec![
                Path::new("bin/main.rs"),
                Path::new("src/main.rs"),
                Path::new("domain_notes.rs"),
            ]
        );

        // Trailing slash (dirs_only) excludes open files.
        let dirs_query = FileQuery {
            query: "src/".into(),
            ..query.clone()
        };
        let dir_repo = Results {
            items: vec![FileHit {
                path: PathBuf::from("src"),
                title: None,
                directory: true,
            }],
            truncated: false,
            skipped: 0,
        };
        let dir_merged = merge_open_file_hits(dir_repo, &open, &dirs_query)?;
        assert_eq!(dir_merged.items.len(), 1);
        assert!(dir_merged.items[0].directory);

        // Markdown filter + scope exclude apply to open files.
        let md_query = FileQuery {
            query: String::new(),
            scope: Scope {
                include: String::new(),
                exclude: "ignored/**".into(),
            },
            recent: Vec::new(),
            file_type: FileType::Markdown,
            include_directories: false,
        };
        let md_open = vec![
            OpenFileCandidate {
                path: PathBuf::from("src/main.rs"),
                match_path: PathBuf::from("src/main.rs"),
                title: None,
                open_rank: 0,
            },
            OpenFileCandidate {
                path: PathBuf::from("ignored/draft.md"),
                match_path: PathBuf::from("ignored/draft.md"),
                title: None,
                open_rank: 1,
            },
            OpenFileCandidate {
                path: PathBuf::from("/outside/notes.md"),
                match_path: PathBuf::from("/outside/notes.md"),
                title: Some("External Notes".into()),
                open_rank: 2,
            },
        ];
        let md_merged = merge_open_file_hits(Results::default(), &md_open, &md_query)?;
        assert_eq!(
            md_merged
                .items
                .iter()
                .map(|hit| hit.path.as_path())
                .collect::<Vec<_>>(),
            vec![Path::new("/outside/notes.md")]
        );
        Ok(())
    }

    #[test]
    #[cfg(feature = "desktop")]
    fn merge_open_file_hits_matches_titles_and_typo_fallback() -> Result<()> {
        let open = vec![
            OpenFileCandidate {
                path: PathBuf::from("/outside/spec.md"),
                match_path: PathBuf::from("/outside/spec.md"),
                title: Some("Architecture Overview".into()),
                open_rank: 0,
            },
            OpenFileCandidate {
                path: PathBuf::from("docs/guide.md"),
                match_path: PathBuf::from("docs/guide.md"),
                title: None,
                open_rank: 1,
            },
        ];
        // Pre-supplied title matches external doc; repo-supplied title matches in-repo doc.
        let title_query = FileQuery {
            query: "architecture".into(),
            scope: Scope::default(),
            recent: Vec::new(),
            file_type: FileType::Markdown,
            include_directories: false,
        };
        let merged = merge_open_file_hits(Results::default(), &open, &title_query)?;
        assert_eq!(merged.items.len(), 1);
        assert_eq!(merged.items[0].path, Path::new("/outside/spec.md"));

        let repo_with_title = Results {
            items: vec![FileHit {
                path: PathBuf::from("docs/guide.md"),
                title: Some("Getting Started".into()),
                directory: false,
            }],
            truncated: false,
            skipped: 0,
        };
        let inherited_query = FileQuery {
            query: "started".into(),
            scope: Scope::default(),
            recent: Vec::new(),
            file_type: FileType::Markdown,
            include_directories: false,
        };
        let inherited = merge_open_file_hits(repo_with_title, &open, &inherited_query)?;
        assert_eq!(inherited.items.len(), 1);
        assert_eq!(inherited.items[0].path, Path::new("docs/guide.md"));

        // Typo fallback matches open file when total direct hits < 10.
        let typo_query = FileQuery {
            query: "guied".into(),
            scope: Scope::default(),
            recent: Vec::new(),
            file_type: FileType::Markdown,
            include_directories: false,
        };
        let typo_repo = Results {
            items: vec![FileHit {
                path: PathBuf::from("docs/guide.md"),
                title: None,
                directory: false,
            }],
            truncated: false,
            skipped: 0,
        };
        let typo_merged = merge_open_file_hits(typo_repo, &open, &typo_query)?;
        assert_eq!(typo_merged.items.len(), 1);
        assert_eq!(typo_merged.items[0].path, Path::new("docs/guide.md"));

        // Open ties broken by tighter score then open_rank.
        let tie_query = FileQuery {
            query: "note".into(),
            scope: Scope::default(),
            recent: Vec::new(),
            file_type: FileType::All,
            include_directories: false,
        };
        let tie_open = vec![
            OpenFileCandidate {
                path: PathBuf::from("a/notes_long_name.rs"),
                match_path: PathBuf::from("a/notes_long_name.rs"),
                title: None,
                open_rank: 0,
            },
            OpenFileCandidate {
                path: PathBuf::from("b/note1.rs"),
                match_path: PathBuf::from("b/note1.rs"),
                title: None,
                open_rank: 1,
            },
        ];
        let tie_merged = merge_open_file_hits(Results::default(), &tie_open, &tie_query)?;
        assert_eq!(
            tie_merged
                .items
                .iter()
                .map(|hit| hit.path.as_path())
                .collect::<Vec<_>>(),
            vec![Path::new("b/note1.rs"), Path::new("a/notes_long_name.rs")]
        );
        Ok(())
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn match_path_query_and_rank_catalog_paths() {
        assert!(match_path_query("src/lib.rs:12", "lib").is_some());
        assert!(match_path_query("src/lib.rs:12-20", "src/lib.rs").is_some());
        assert!(match_path_query("src/lib.rs:12", "lib.rs:12").is_some());
        assert!(match_path_query("src/lib.rs", "lib.rs:12").is_none());
        assert!(match_path_query("src/lib.rs", "alpha").is_none());
        assert!(match_path_query("src/lib.rs", "src/").is_none());

        let catalog = with_ancestor_directories(vec![
            Candidate::new(
                Priority::Other,
                PathBuf::from("target/foo.rs"),
                false,
                false,
            ),
            Candidate::new(Priority::Tracked, PathBuf::from("src/foo.rs"), false, false),
            Candidate::new(
                Priority::Tracked,
                PathBuf::from("src/alpha.rs"),
                false,
                false,
            ),
            Candidate::new(
                Priority::Tracked,
                PathBuf::from("src/beta.rs"),
                false,
                false,
            ),
            Candidate::new(Priority::Tracked, PathBuf::from("README.md"), false, false),
        ]);
        let empty_open = std::collections::BTreeSet::new();

        // Priority::Tracked outranks Priority::Other (ignored target/ files).
        let hits = rank_catalog_paths(&catalog, &[], &[], &empty_open, &[], "foo", 10, false);
        assert_eq!(hits[0].path, "src/foo.rs");
        assert_eq!(hits[1].path, "target/foo.rs");

        // Top-K truncation returns exact top limit entries.
        let top2 = rank_catalog_paths(&catalog, &[], &[], &empty_open, &[], "", 2, false);
        assert_eq!(top2.len(), 2);
        assert!(top2.iter().all(|h| h.path != "target/foo.rs"));

        // Trailing slash filters to directories only and formats with trailing slash.
        let dirs = rank_catalog_paths(&catalog, &[], &[], &empty_open, &[], "src/", 10, false);
        assert_eq!(dirs.len(), 1);
        assert_eq!(dirs[0].path, "src/");
        assert!(dirs[0].is_dir);

        // prefer_open promotes open files and marks is_open.
        let mut open = std::collections::BTreeSet::new();
        open.insert("README.md".to_owned());
        let open_hits = rank_catalog_paths(&catalog, &[], &[], &open, &[], "", 3, true);
        assert_eq!(open_hits[0].path, "README.md");
        assert!(open_hits[0].is_open);

        // exclude_files omits the excluded file without losing a result slot.
        let excluded = rank_catalog_paths(
            &catalog,
            &[],
            &[],
            &empty_open,
            &["src/foo.rs"],
            "foo",
            1,
            false,
        );
        assert_eq!(excluded.len(), 1);
        assert_eq!(excluded[0].path, "target/foo.rs");
    }
}

use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    ops::Range,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result};
use fancy_regex::{Matches, Regex, RegexBuilder};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use rust_i18n::t;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::repository::{
    Document, Repository, is_markdown, markdown_title::probe_markdown_title_with_meta_at,
};

pub(crate) const WORD_CHARACTERS: &str = r"[\p{L}\p{N}\p{M}_$]";

#[derive(Clone, Default, Serialize, Deserialize)]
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

#[derive(Clone, Default, Serialize, Deserialize)]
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

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Priority {
    Tracked,
    Visible,
    Other,
}

pub(crate) struct Candidate {
    priority: Priority,
    path: PathBuf,
    directory: bool,
    has_markdown: bool,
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
        .map(|path| Candidate {
            priority: Priority::Visible,
            path,
            directory: false,
            has_markdown: false,
        })
        .collect()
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
    Ok(visible_candidates(paths))
}

pub(crate) type Catalog = Arc<[Candidate]>;

#[derive(Default)]
pub(crate) struct PathCache(Mutex<Option<(u64, Instant, Catalog)>>);

impl PathCache {
    pub(crate) fn load(
        &self,
        repo: &Repository,
        revision: u64,
        cancelled: &impl Fn() -> bool,
    ) -> Result<Catalog> {
        if let Some((_, _, paths)) =
            self.0.lock().unwrap().as_ref().filter(|(key, time, _)| {
                *key == revision && time.elapsed() < Duration::from_secs(3)
            })
        {
            return Ok(paths.clone());
        }
        let paths = if repo.ssh.is_some() {
            #[cfg(feature = "desktop")]
            {
                legacy_remote_paths(repo)?.into()
            }
            #[cfg(not(feature = "desktop"))]
            anyhow::bail!("Workspace search runs on the remote helper");
        } else {
            collect_paths(&repo.root, cancelled)?
        };
        let mut cache = self.0.lock().unwrap();
        if !cancelled() && cache.as_ref().is_none_or(|(key, _, _)| *key <= revision) {
            *cache = Some((revision, Instant::now(), paths.clone()));
        }
        Ok(paths)
    }
}

fn git_paths(root: &Path, args: &[&str]) -> Result<HashSet<PathBuf>> {
    let output = crate::repository::git(root, args)?;
    Ok(output
        .split(|&byte| byte == 0)
        .filter_map(|bytes| std::str::from_utf8(bytes).ok())
        // Git can list an embedded repository as a directory ending in a slash.
        .filter(|path| !path.ends_with('/'))
        .map(PathBuf::from)
        .collect())
}

fn collect_paths(root: &Path, cancelled: &impl Fn() -> bool) -> Result<Catalog> {
    if cancelled() {
        return Ok(Arc::from([]));
    }
    let tracked = git_paths(root, &["ls-files", "--cached", "-z"])?;
    if cancelled() {
        return Ok(Arc::from([]));
    }
    let visible = git_paths(root, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    let mut pending = vec![PathBuf::new()];
    let mut paths = Vec::new();
    let mut dir_priorities: BTreeMap<PathBuf, Option<Priority>> = BTreeMap::new();
    let mut markdown_dirs: HashSet<PathBuf> = HashSet::new();
    while let Some(parent) = pending.pop() {
        if cancelled() {
            return Ok(Arc::from([]));
        }
        if !parent.as_os_str().is_empty() {
            let directory = root.join(&parent);
            if directory.canonicalize().as_ref().ok() != Some(&directory) {
                continue;
            }
        }
        crate::repository::files::visit_tree_directory(root, &parent, |name, kind| {
            if kind.is_dir() {
                let dir = parent.join(name);
                dir_priorities.entry(dir.clone()).or_insert(None);
                pending.push(dir);
            } else if kind.is_file() {
                let path = parent.join(name);
                let priority = if tracked.contains(&path) {
                    Priority::Tracked
                } else if visible.contains(&path) {
                    Priority::Visible
                } else {
                    Priority::Other
                };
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
                paths.push(Candidate {
                    priority,
                    path,
                    directory: false,
                    has_markdown: false,
                });
            }
        })?;
    }
    if cancelled() {
        return Ok(Arc::from([]));
    }
    let empty_dirs: Vec<_> = dir_priorities
        .iter()
        .filter(|(_, priority)| priority.is_none())
        .map(|(path, _)| path.clone())
        .collect();
    let ignored_dirs = if empty_dirs.is_empty() {
        Default::default()
    } else {
        crate::repository::files::check_ignored_paths(root, &empty_dirs, false)?
    };
    for (path, priority) in dir_priorities {
        if cancelled() {
            return Ok(Arc::from([]));
        }
        let priority = priority.unwrap_or_else(|| {
            if ignored_dirs.contains(&path) {
                Priority::Other
            } else {
                Priority::Visible
            }
        });
        let has_markdown = markdown_dirs.contains(&path);
        paths.push(Candidate {
            priority,
            path,
            directory: true,
            has_markdown,
        });
    }
    paths.sort_unstable_by(|a, b| {
        (a.priority, a.directory, &a.path).cmp(&(b.priority, b.directory, &b.path))
    });
    Ok(paths.into())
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

#[derive(Serialize, Deserialize)]
pub(crate) struct FileSearchPage {
    pub results: Results<FileHit>,
    pub indexing: bool,
}

#[derive(Clone)]
struct CachedTitle {
    revision: u64,
    modified: Option<SystemTime>,
    len: u64,
    title: Option<String>,
    lower: Option<String>,
}

#[derive(Default)]
pub(crate) struct TitleCache(Mutex<HashMap<PathBuf, CachedTitle>>);

impl TitleCache {
    pub(crate) fn invalidate(&self, changed: impl Fn(&Path) -> bool) {
        self.0.lock().unwrap().retain(|path, _| !changed(path));
    }

    fn refresh_file(&self, repo: &Repository, path: &Path, revision: u64) {
        if self
            .0
            .lock()
            .unwrap()
            .get(path)
            .is_some_and(|entry| entry.revision == revision)
        {
            return;
        }
        let Ok(resolved) = repo.resolve(path) else {
            self.0.lock().unwrap().insert(
                path.to_owned(),
                CachedTitle {
                    revision,
                    modified: None,
                    len: 0,
                    title: None,
                    lower: None,
                },
            );
            return;
        };
        let Ok(metadata) = std::fs::metadata(&resolved) else {
            self.0.lock().unwrap().remove(path);
            return;
        };
        if !metadata.is_file() {
            self.0.lock().unwrap().insert(
                path.to_owned(),
                CachedTitle {
                    revision,
                    modified: None,
                    len: 0,
                    title: None,
                    lower: None,
                },
            );
            return;
        }
        let modified = metadata.modified().ok();
        let len = metadata.len();
        {
            let mut cache = self.0.lock().unwrap();
            if let Some(entry) = cache.get_mut(path)
                && entry.modified == modified
                && entry.len == len
            {
                entry.revision = revision;
                return;
            }
        }
        let entry = match probe_markdown_title_with_meta_at(&resolved) {
            Ok((modified, len, title)) => {
                let lower = title.as_deref().map(str::to_lowercase);
                CachedTitle {
                    revision,
                    modified,
                    len,
                    title,
                    lower,
                }
            }
            Err(_) => CachedTitle {
                revision,
                modified,
                len,
                title: None,
                lower: None,
            },
        };
        self.0.lock().unwrap().insert(path.to_owned(), entry);
    }
}

pub(crate) struct FileSearch {
    paths: Catalog,
    accepted: Vec<usize>,
    pending: VecDeque<usize>,
    titles: Arc<TitleCache>,
    revision: u64,
    needle: String,
    dirs_only: bool,
    recent: HashMap<PathBuf, usize>,
}

fn parse_file_query(raw: &str) -> (bool, String) {
    let normalized = raw.replace(std::path::MAIN_SEPARATOR, "/").to_lowercase();
    let trimmed = normalized.trim_end();
    if trimmed.ends_with('/') {
        (true, trimmed.trim_end_matches('/').to_owned())
    } else {
        (false, normalized)
    }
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
            pending,
            titles,
            revision,
            needle,
            dirs_only,
            recent,
        })
    }

    pub(crate) fn next_page(
        &mut self,
        repo: &Repository,
        cancelled: impl Fn() -> bool,
    ) -> Result<FileSearchPage> {
        self.page_with_limit(repo, cancelled, 256, Duration::from_millis(120))
    }

    fn page_with_limit(
        &mut self,
        repo: &Repository,
        cancelled: impl Fn() -> bool,
        batch_limit: usize,
        time_budget: Duration,
    ) -> Result<FileSearchPage> {
        const LIMIT: usize = 200;
        let started = Instant::now();
        let mut processed = 0usize;
        while let Some(index) = self.pending.pop_front() {
            if cancelled() {
                self.pending.push_front(index);
                return Ok(FileSearchPage {
                    results: Results::default(),
                    indexing: false,
                });
            }
            self.titles
                .refresh_file(repo, &self.paths[index].path, self.revision);
            processed += 1;
            if processed >= batch_limit || started.elapsed() >= time_budget {
                break;
            }
        }
        if cancelled() {
            return Ok(FileSearchPage {
                results: Results::default(),
                indexing: false,
            });
        }
        let cache = self.titles.0.lock().unwrap();
        let mut ranked = Vec::new();
        for &index in &self.accepted {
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
            } = &self.paths[index];
            if self.dirs_only && !*directory {
                continue;
            }
            let cached = (!*directory && *priority != Priority::Other && is_markdown(path))
                .then(|| cache.get(path))
                .flatten();
            let title_lower = cached.and_then(|entry| entry.lower.as_deref());
            let score_hit = if *directory {
                file_score(path, &self.needle)
            } else {
                score_file(path, title_lower, &self.needle)
            };
            if let Some((quality, score)) = score_hit {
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
    for candidate in paths {
        if cancelled() {
            return Ok(Results::default());
        }
        if filter.accepts_candidate(candidate, query.include_directories)
            && (!dirs_only || candidate.directory)
            && let Some((quality, score)) = file_score(&candidate.path, &needle)
        {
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
    let mut start = 0;
    let mut gaps = 0;
    for needle in query.chars() {
        let next = haystack[start..].find(needle)?;
        gaps += next;
        start += next + needle.len_utf8();
    }
    Some(gaps)
}

fn file_score_lower(path: &str, query: &str) -> Option<(u8, isize)> {
    if query.is_empty() {
        return Some((0, 0));
    }
    let name = path.rsplit('/').next()?;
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
    if path.contains(query) {
        return Some((2, -(path.len() as isize)));
    }
    let gaps = subsequence_gaps(path, query)?;
    Some((1, -((path.len() + gaps) as isize)))
}

fn file_score(path: &Path, query: &str) -> Option<(u8, isize)> {
    if query.is_empty() {
        return Some((0, 0));
    }
    let path = path
        .to_str()?
        .replace(std::path::MAIN_SEPARATOR, "/")
        .to_lowercase();
    file_score_lower(&path, query)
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

fn score_file(path: &Path, title_lower: Option<&str>, query: &str) -> Option<(u8, isize)> {
    if query.is_empty() {
        return Some((0, 0));
    }
    let path_lower = path
        .to_str()?
        .replace(std::path::MAIN_SEPARATOR, "/")
        .to_lowercase();
    let mut best = file_score_lower(&path_lower, query);
    let Some(title) = title_lower else {
        return best;
    };
    if let Some(title_match) = title_score(title, query) {
        best = best.max(Some(title_match));
    }
    if best.is_none_or(|(quality, _)| quality <= 1) {
        let combined = format!("{path_lower} {title}");
        if let Some(gaps) = subsequence_gaps(&combined, query) {
            best = best.max(Some((1, -((combined.len() + gaps) as isize))));
        }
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
    TextSearch::new(paths.into(), query, FileType::All, || false)?.page(repo, || false, 5000)
}

struct FileMatches<'a> {
    hits: Matches<'a, 'a>,
    lines: std::iter::Peekable<std::str::MatchIndices<'a, char>>,
    line: u32,
    line_start: usize,
}

self_cell::self_cell! {
    struct SearchFile {
        owner: (Arc<Regex>, String),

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
    fn open(pattern: Arc<Regex>, text: String) -> Self {
        Self::new((pattern, text), |(pattern, text)| FileMatches {
            hits: pattern.find_iter(text),
            lines: text.match_indices('\n').peekable(),
            line: 0,
            line_start: 0,
        })
    }

    fn next_hit(&mut self, path: &Path, hash: &mut Option<[u8; 32]>) -> Result<MatchStep> {
        self.with_dependent_mut(|(_, text), file| {
            let Some(hit) = file.hits.next() else {
                return Ok(MatchStep::End);
            };
            let hit = hit.with_context(|| {
                t!("locator.regex_match_failed", path = path.display()).into_owned()
            })?;
            if hit.start() == hit.end() {
                return Ok(MatchStep::Empty);
            }
            while let Some((offset, _)) = file.lines.next_if(|(offset, _)| *offset < hit.start()) {
                file.line_start = offset + 1;
                file.line += 1;
            }
            let line_end = file.lines.peek().map_or(text.len(), |(offset, _)| *offset);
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
            current: None,
        })
    }

    pub(crate) fn next_page(
        &mut self,
        repo: &Repository,
        cancelled: impl Fn() -> bool,
    ) -> Result<Results<TextHit>> {
        self.page(repo, cancelled, 256)
    }

    fn page(
        &mut self,
        repo: &Repository,
        cancelled: impl Fn() -> bool,
        file_batch: usize,
    ) -> Result<Results<TextHit>> {
        let mut result = Results::default();
        let mut files = 0;
        let mut bytes = 0;
        loop {
            if cancelled() {
                break;
            }
            if self.current.is_none() && self.matching.len() == 0 {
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
                if files >= file_batch || bytes >= 32 * 1024 * 1024 {
                    result.truncated = true;
                    break;
                }
                let index = self.matching.next().unwrap();
                files += 1;
                let Ok(document) = Document::read(repo, &self.paths[index].path) else {
                    result.skipped += 1;
                    continue;
                };
                bytes += document.text.len();
                self.current = Some((
                    index,
                    SearchFile::open(self.pattern.clone(), document.text),
                    None,
                ));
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
}

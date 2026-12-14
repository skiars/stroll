use std::{
    env,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    Selectable as _, ThemeStyled as _, input::InputState, scroll::ScrollbarViewport as _, v_flex,
};
use gpui_kit_assets::IconName;

use crate::{
    paths,
    remote::{Request, SshSession},
    repository::{DirectoryEntry, directory_name},
};

use super::{Palette, icon, quiet_button};

const LOCAL_DEBOUNCE: Duration = Duration::from_millis(50);
const REMOTE_DEBOUNCE: Duration = Duration::from_millis(120);
const CACHE_TTL: Duration = Duration::from_secs(3);
const MAX_CACHE_ENTRIES: usize = 16;
const PREFIX_RESULT_LIMIT: usize = 64;

type CacheKey = (bool, String, String);

/// Source of directory completion candidates.
pub(super) enum PathCompletionSource {
    Local {
        home: Option<PathBuf>,
        base: Option<PathBuf>,
    },
    Remote {
        session: SshSession,
        base: Option<String>,
    },
}

/// Formatting mode when applying a selected directory completion into an input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PathCompletionMode {
    Absolute,
    RelativeToBase,
}

/// Shared state and dropdown renderer for directory path auto-completion.
pub(super) struct PathCompletion {
    entries: Vec<DirectoryEntry>,
    index: usize,
    scroll: ScrollHandle,
    task: Task<()>,
    stale: bool,
    active_parent: Option<(bool, String)>,
    active_prefix: String,
    active_truncated: bool,
    cache: Vec<(CacheKey, Instant, Vec<DirectoryEntry>)>,
}

impl PathCompletion {
    /// Creates an empty, closed path completion state.
    pub(super) fn new() -> Self {
        Self {
            entries: Vec::new(),
            index: 0,
            scroll: ScrollHandle::new(),
            task: Task::ready(()),
            stale: false,
            active_parent: None,
            active_prefix: String::new(),
            active_truncated: false,
            cache: Vec::new(),
        }
    }

    /// Returns whether any completion candidates are currently available.
    pub(super) fn is_open(&self) -> bool {
        !self.entries.is_empty()
    }

    /// Returns the current completion candidates.
    #[allow(dead_code)]
    pub(super) fn entries(&self) -> &[DirectoryEntry] {
        &self.entries
    }

    /// Returns the currently highlighted completion entry, if any and not stale.
    pub(super) fn selected_entry(&self) -> Option<&DirectoryEntry> {
        (!self.stale)
            .then(|| self.entries.get(self.index))
            .flatten()
    }

    /// Clears active suggestions and cancels any pending completion query.
    pub(super) fn clear(&mut self) {
        self.task = Task::ready(());
        self.entries.clear();
        self.index = 0;
        self.stale = false;
        self.active_parent = None;
        self.active_prefix.clear();
        self.active_truncated = false;
    }

    /// Clears active suggestions, cancels pending queries, and drops cached results.
    pub(super) fn clear_cache(&mut self) {
        self.clear();
        self.cache.clear();
    }

    /// Moves the selection cursor up or down, wrapping around the candidate list.
    pub(super) fn move_selection(&mut self, next: bool) -> bool {
        if self.stale {
            return false;
        }
        let count = self.entries.len();
        if count == 0 {
            return false;
        }
        let step = if next { 1 } else { count - 1 };
        self.index = (self.index + step) % count;
        self.scroll.scroll_to_item(self.index);
        true
    }

    /// Formats a completed directory `entry` for insertion into a path input.
    pub(super) fn format_completion(
        current_value: &str,
        entry: &Path,
        remote: bool,
        mode: PathCompletionMode,
        home: Option<&Path>,
        base: Option<&Path>,
    ) -> String {
        match mode {
            PathCompletionMode::Absolute => {
                let mut completed = if current_value.trim_start().starts_with('~') && !remote {
                    paths::display_from_home(entry, home)
                } else {
                    paths::display(entry)
                };
                let separator = if remote {
                    '/'
                } else {
                    std::path::MAIN_SEPARATOR
                };
                if !completed.ends_with(separator)
                    && !(!remote && completed.ends_with(std::path::is_separator))
                {
                    completed.push(separator);
                }
                completed
            }
            PathCompletionMode::RelativeToBase => {
                if let Some(base) = base
                    && let Some(relative) = relative_to_base(entry, base, remote)
                {
                    if relative.is_empty() || relative.ends_with('/') {
                        relative
                    } else {
                        format!("{relative}/")
                    }
                } else {
                    paths::display(entry)
                }
            }
        }
    }

    fn apply_entries(
        &mut self,
        parent: (bool, String),
        prefix_lower: String,
        truncated: bool,
        matches: Vec<DirectoryEntry>,
    ) -> bool {
        let was_stale = self.stale;
        self.stale = false;
        self.active_parent = Some(parent);
        self.active_prefix = prefix_lower;
        self.active_truncated = truncated;
        if self.entries == matches {
            return was_stale;
        }
        let selected_path = self.entries.get(self.index).map(|entry| &entry.path);
        let next_index = selected_path
            .and_then(|path| matches.iter().position(|entry| &entry.path == path))
            .unwrap_or(0);
        let reset_scroll = next_index == 0 && selected_path != matches.first().map(|e| &e.path);
        self.index = next_index;
        self.entries = matches;
        if reset_scroll {
            self.scroll.set_offset(point(px(0.), px(0.)));
        }
        true
    }

    fn insert_cache(&mut self, key: CacheKey, entries: Vec<DirectoryEntry>) {
        self.cache
            .retain(|(existing, at, _)| existing != &key && at.elapsed() < CACHE_TTL);
        if self.cache.len() >= MAX_CACHE_ENTRIES {
            self.cache.remove(0);
        }
        self.cache.push((key, Instant::now(), entries));
    }

    fn cached_entries(&mut self, key: &CacheKey) -> Option<Vec<DirectoryEntry>> {
        self.cache.retain(|(_, at, _)| at.elapsed() < CACHE_TTL);
        self.cache
            .iter()
            .find(|(existing, _, _)| existing == key)
            .map(|(_, _, entries)| entries.clone())
    }

    /// Schedules a debounced directory completion query and updates state if `can_apply` holds.
    pub(super) fn refresh<T: 'static>(
        &mut self,
        query: String,
        source: PathCompletionSource,
        can_apply: impl Fn(&T, &Window, &App) -> bool + 'static,
        access: impl Fn(&mut T) -> &mut PathCompletion + 'static,
        window: &Window,
        cx: &mut Context<T>,
    ) {
        self.task = Task::ready(());
        let query = query.trim().to_owned();
        let (parent_key, prefix) = query_parent_and_prefix(&query, &source);
        let prefix_lower = prefix.to_lowercase();
        let cache_key = (parent_key.0, parent_key.1.clone(), prefix_lower.clone());

        if let Some(cached) = self.cached_entries(&cache_key) {
            let truncated = !prefix_lower.is_empty() && cached.len() >= PREFIX_RESULT_LIMIT;
            if self.apply_entries(parent_key, prefix_lower, truncated, cached) {
                cx.notify();
            }
            return;
        }

        if !prefix_lower.is_empty() {
            let full_key = (parent_key.0, parent_key.1.clone(), String::new());
            if let Some(full) = self.cached_entries(&full_key) {
                let filtered = filter_directory_entries(&full, &prefix_lower);
                self.insert_cache(cache_key, filtered.clone());
                if self.apply_entries(parent_key, prefix_lower, false, filtered) {
                    cx.notify();
                }
                return;
            }
        }

        if self.active_parent.as_ref() == Some(&parent_key)
            && !self.entries.is_empty()
            && !self.stale
            && prefix_lower.starts_with(&self.active_prefix)
        {
            let narrowed = filter_directory_entries(&self.entries, &prefix_lower);
            if !self.active_truncated && !narrowed.is_empty() {
                self.insert_cache(cache_key, narrowed.clone());
                if self.apply_entries(parent_key, prefix_lower, false, narrowed) {
                    cx.notify();
                }
                return;
            }
            if !narrowed.is_empty()
                && self.apply_entries(parent_key.clone(), prefix_lower.clone(), true, narrowed)
            {
                cx.notify();
            }
        }

        if !self.entries.is_empty() {
            self.stale = true;
        }
        let debounce = match &source {
            PathCompletionSource::Local { .. } => LOCAL_DEBOUNCE,
            PathCompletionSource::Remote { .. } => REMOTE_DEBOUNCE,
        };
        self.task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(debounce).await;
            let matches = cx
                .background_spawn(async move {
                    match source {
                        PathCompletionSource::Remote { session, base } => session
                            .call(Request::Complete { path: query, base })
                            .unwrap_or_default(),
                        PathCompletionSource::Local { home, base } => {
                            let (parent, prefix) =
                                local_completion_query(&query, home.as_deref(), base.as_deref());
                            DirectoryEntry::complete(&parent, &prefix).unwrap_or_default()
                        }
                    }
                })
                .await;
            _ = this.update_in(cx, |this, window, cx| {
                if can_apply(this, window, cx) {
                    let completion = access(this);
                    let truncated =
                        !prefix_lower.is_empty() && matches.len() >= PREFIX_RESULT_LIMIT;
                    completion.insert_cache(cache_key, matches.clone());
                    if completion.apply_entries(parent_key, prefix_lower, truncated, matches) {
                        cx.notify();
                    }
                }
            });
        });
    }

    /// Renders the floating completion dropdown anchored below an input.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_dropdown(
        &self,
        popup_id: &'static str,
        list_id: &'static str,
        option_id_prefix: &'static str,
        option_selector_prefix: Option<&str>,
        aria_label: SharedString,
        priority: usize,
        colors: Palette,
        input: &Entity<InputState>,
        on_select: impl Fn(PathBuf, &mut Window, &mut App) + Clone + 'static,
        on_dismiss: impl Fn(&mut Window, &mut App) + Clone + 'static,
        cx: &App,
    ) -> impl IntoElement {
        let input = input.clone();
        deferred(
            v_flex()
                .id(popup_id)
                .debug_selector(move || popup_id.to_owned())
                .absolute()
                .top_full()
                .mt_1()
                .left_0()
                .w_full()
                .role(Role::ListBox)
                .aria_label(aria_label)
                .occlude()
                .popover_style(cx)
                .p_1()
                .child(
                    v_flex()
                        .id(list_id)
                        .max_h(px(186.))
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .children(self.entries.iter().enumerate().map(|(index, entry)| {
                            let path = entry.path.clone();
                            let title = directory_name(&path);
                            let glyph = if entry.repository {
                                IconName::FolderGit2
                            } else {
                                IconName::Folder
                            };
                            let active = index == self.index;
                            let on_select = on_select.clone();
                            let selector =
                                option_selector_prefix.map(|prefix| format!("{prefix}:{index}"));
                            quiet_button((option_id_prefix, index))
                                .when_some(selector, |button, selector| {
                                    button.debug_selector(move || selector.clone())
                                })
                                .w_full()
                                .h(px(31.))
                                .px_2()
                                .selected(active)
                                .when(active, |button| {
                                    button
                                        .bg(colors.accent.opacity(0.14))
                                        .text_color(colors.accent)
                                })
                                .role(Role::ListBoxOption)
                                .tab_stop(false)
                                .accessibility_label(title.clone())
                                .child(icon(
                                    glyph,
                                    if active { colors.accent } else { colors.muted },
                                    15.,
                                ))
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .items_start()
                                        .child(div().w_full().truncate().child(title)),
                                )
                                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                    on_select(path.clone(), window, cx);
                                    cx.stop_propagation();
                                })
                        }))
                        .vertical_popup_scrollbar(&self.scroll),
                )
                .on_mouse_down_out(move |event: &MouseDownEvent, window, cx| {
                    if !input.read(cx).input_bounds().contains(&event.position) {
                        on_dismiss(window, cx);
                    }
                }),
        )
        .with_priority(priority)
    }
}

/// Resolves a user-entered local path, expanding `~` against `home` and Windows drives.
pub(super) fn resolve_typed_path(value: &str, home: Option<&Path>) -> PathBuf {
    #[cfg(windows)]
    let value = paths::unquote_windows_path(value);
    #[cfg(windows)]
    if is_windows_drive(value) {
        return PathBuf::from(format!("{value}\\"));
    }

    let tilde = value
        .strip_prefix('~')
        .filter(|tail| tail.is_empty() || tail.starts_with(std::path::is_separator));
    match (tilde, home) {
        (Some(tail), Some(home)) => home.join(tail.trim_start_matches(std::path::is_separator)),
        _ => PathBuf::from(value),
    }
}

/// Splits a typed path into the parent directory to scan and the filename prefix to match.
pub(super) fn completion_query(value: &str, home: Option<&Path>) -> (PathBuf, String) {
    #[cfg(windows)]
    let value = paths::unquote_windows_path(value);
    if value == "~" || is_windows_drive(value) {
        return (resolve_typed_path(value, home), String::new());
    }
    if let Some(index) = value.rfind(std::path::is_separator) {
        let (parent, prefix) = value.split_at(index + 1);
        return (resolve_typed_path(parent, home), prefix.to_owned());
    }
    (
        env::current_dir().unwrap_or_else(|_| home.unwrap_or(Path::new(".")).to_owned()),
        value.to_owned(),
    )
}

/// Normalizes a worktree path for comparison by expanding local `~` and trimming trailing separators.
pub(super) fn normalize_worktree_path(value: &str, home: Option<&Path>, ssh: bool) -> String {
    let value = value.trim();
    if value.is_empty() {
        return String::new();
    }
    if ssh {
        let stripped = value.trim_end_matches('/');
        if stripped.is_empty() && value.starts_with('/') {
            return "/".to_owned();
        }
        return stripped.to_owned();
    }
    let resolved = resolve_typed_path(value, home);
    let display = paths::display(&resolved);
    let stripped = display.trim_end_matches(std::path::is_separator);
    if stripped.is_empty() && display.starts_with(std::path::is_separator) {
        return std::path::MAIN_SEPARATOR.to_string();
    }
    #[cfg(windows)]
    if is_windows_drive(stripped) && display.len() > stripped.len() {
        return format!("{stripped}\\");
    }
    stripped.to_owned()
}

fn local_completion_query(
    value: &str,
    home: Option<&Path>,
    base: Option<&Path>,
) -> (PathBuf, String) {
    #[cfg(windows)]
    let value = paths::unquote_windows_path(value);
    if let Some(base) = base
        && is_relative_query(value)
    {
        if let Some(index) = value.rfind(std::path::is_separator) {
            let (parent, prefix) = value.split_at(index + 1);
            return (base.join(parent), prefix.to_owned());
        }
        return (base.to_path_buf(), value.to_owned());
    }
    completion_query(value, home)
}

fn is_relative_query(value: &str) -> bool {
    let is_tilde = value == "~"
        || value
            .strip_prefix('~')
            .is_some_and(|tail| tail.starts_with(std::path::is_separator));
    let has_drive = cfg!(windows)
        && value.as_bytes().get(1) == Some(&b':')
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic);
    !value.starts_with(std::path::is_separator) && !is_tilde && !has_drive
}

fn relative_to_base(entry: &Path, base: &Path, remote: bool) -> Option<String> {
    if remote {
        let entry_str = entry.to_string_lossy();
        let base_str = base.to_string_lossy();
        let base_clean = base_str.trim_end_matches('/');
        if base_clean.is_empty() {
            if base_str.starts_with('/') {
                return entry_str
                    .strip_prefix('/')
                    .map(|tail| tail.trim_start_matches('/').to_owned());
            }
            return None;
        }
        if entry_str.trim_end_matches('/') == base_clean {
            return Some(String::new());
        }
        let tail = entry_str.strip_prefix(base_clean)?.strip_prefix('/')?;
        return Some(tail.trim_start_matches('/').to_owned());
    }
    let entry = paths::simplified(entry);
    let base = paths::simplified(base);
    let rel = entry.strip_prefix(&base).ok()?;
    let parts: Vec<_> = rel
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    Some(parts.join("/"))
}

fn filter_directory_entries(entries: &[DirectoryEntry], prefix: &str) -> Vec<DirectoryEntry> {
    let prefix = prefix.to_lowercase();
    let mut filtered: Vec<_> = entries
        .iter()
        .filter_map(|entry| {
            let lower = directory_name(&entry.path).to_lowercase();
            lower
                .contains(&prefix)
                .then(|| (lower.starts_with(&prefix), entry.clone()))
        })
        .collect();
    if filtered.iter().any(|(starts, _)| *starts) {
        filtered.retain(|(starts, _)| *starts);
    }
    let mut filtered: Vec<_> = filtered.into_iter().map(|(_, entry)| entry).collect();
    if !prefix.is_empty() {
        filtered.truncate(PREFIX_RESULT_LIMIT);
    }
    filtered
}

fn query_parent_and_prefix(query: &str, source: &PathCompletionSource) -> ((bool, String), String) {
    match source {
        PathCompletionSource::Local { home, base } => {
            let (parent, prefix) = local_completion_query(query, home.as_deref(), base.as_deref());
            let parent_display = paths::display(&paths::simplified(&parent));
            let key = normalize_worktree_path(&parent_display, home.as_deref(), false);
            ((false, key), prefix)
        }
        PathCompletionSource::Remote { base, .. } => {
            let (parent, prefix) =
                query
                    .rsplit_once('/')
                    .map_or(("", query), |(parent, prefix)| {
                        if parent.is_empty() {
                            ("/", prefix)
                        } else {
                            (parent, prefix)
                        }
                    });
            let key = if parent.starts_with('/') || parent == "~" || parent.starts_with("~/") {
                normalize_worktree_path(parent, None, true)
            } else {
                let base_clean = base.as_deref().unwrap_or("").trim_end_matches('/');
                let parent_clean = parent.trim_matches('/');
                match (base_clean.is_empty(), parent_clean.is_empty()) {
                    (false, false) => format!("{base_clean}/{parent_clean}"),
                    (false, true) => base_clean.to_owned(),
                    (true, false) => parent_clean.to_owned(),
                    (true, true) => String::new(),
                }
            };
            ((true, key), prefix.to_owned())
        }
    }
}

fn is_windows_drive(value: &str) -> bool {
    cfg!(windows) && matches!(value.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[::core::prelude::v1::test]
    fn local_repository_picker_resolves_windows_drive_and_copied_path() {
        assert_eq!(
            completion_query("D:", None),
            (PathBuf::from(r"D:\"), String::new())
        );
        assert_eq!(
            completion_query(r#""D:\Work Trees\str""#, None),
            (PathBuf::from(r"D:\Work Trees\"), "str".into())
        );
        assert_eq!(
            resolve_typed_path(r#""D:\Work Trees\stroll""#, None),
            PathBuf::from(r"D:\Work Trees\stroll")
        );
    }

    #[::core::prelude::v1::test]
    fn resolve_typed_path_expands_tilde_only_at_separator_boundary() {
        let home = Path::new("/home/sam");
        assert_eq!(resolve_typed_path("~", Some(home)), home.join(""));
        assert_eq!(
            resolve_typed_path("~/projects/stroll", Some(home)),
            home.join("projects/stroll")
        );
        assert_eq!(
            resolve_typed_path("~other/projects", Some(home)),
            PathBuf::from("~other/projects")
        );
        assert_eq!(
            resolve_typed_path("~/projects", None),
            PathBuf::from("~/projects")
        );
    }

    #[::core::prelude::v1::test]
    fn completion_query_splits_parent_and_prefix_and_respects_local_base() {
        let home = Path::new("/home/sam");
        assert_eq!(
            completion_query("~", Some(home)),
            (home.join(""), String::new())
        );
        assert_eq!(
            completion_query("~/proj/str", Some(home)),
            (home.join("proj/"), "str".to_owned())
        );
        assert_eq!(
            completion_query("/var/log/sys", Some(home)),
            (PathBuf::from("/var/log/"), "sys".to_owned())
        );

        let base = Path::new("/srv/repo");
        assert_eq!(
            local_completion_query("docs/sub", Some(home), Some(base)),
            (base.join("docs/"), "sub".to_owned())
        );
        assert_eq!(
            local_completion_query("docs", Some(home), Some(base)),
            (base.to_path_buf(), "docs".to_owned())
        );
        assert_eq!(
            local_completion_query("~/proj/str", Some(home), Some(base)),
            (home.join("proj/"), "str".to_owned())
        );
        assert_eq!(
            local_completion_query("/etc/hos", Some(home), Some(base)),
            (PathBuf::from("/etc/"), "hos".to_owned())
        );
    }

    #[::core::prelude::v1::test]
    fn format_completion_handles_absolute_and_relative_modes() {
        let home = Path::new("/home/sam");
        let sep = std::path::MAIN_SEPARATOR;
        assert_eq!(
            PathCompletion::format_completion(
                "~/pro",
                &home.join("projects"),
                false,
                PathCompletionMode::Absolute,
                Some(home),
                None,
            ),
            format!("~/projects{sep}")
        );
        assert_eq!(
            PathCompletion::format_completion(
                "/home/sam/pro",
                &home.join("projects"),
                false,
                PathCompletionMode::Absolute,
                Some(home),
                None,
            ),
            format!("/home/sam/projects{sep}")
        );
        assert_eq!(
            PathCompletion::format_completion(
                "/srv/pro",
                Path::new("/srv/projects"),
                true,
                PathCompletionMode::Absolute,
                Some(home),
                None,
            ),
            "/srv/projects/"
        );

        let remote_base = Path::new("/srv/repo");
        assert_eq!(
            PathCompletion::format_completion(
                "doc",
                Path::new("/srv/repo/docs"),
                true,
                PathCompletionMode::RelativeToBase,
                None,
                Some(remote_base),
            ),
            "docs/"
        );
        assert_eq!(
            PathCompletion::format_completion(
                "docs/su",
                Path::new("/srv/repo/docs/sub"),
                true,
                PathCompletionMode::RelativeToBase,
                None,
                Some(remote_base),
            ),
            "docs/sub/"
        );
        assert_eq!(
            PathCompletion::format_completion(
                "/",
                Path::new("/srv/repo"),
                true,
                PathCompletionMode::RelativeToBase,
                None,
                Some(remote_base),
            ),
            ""
        );
        assert_eq!(
            PathCompletion::format_completion(
                "/srv/repo-other/x",
                Path::new("/srv/repo-other/x"),
                true,
                PathCompletionMode::RelativeToBase,
                None,
                Some(remote_base),
            ),
            "/srv/repo-other/x"
        );
    }

    #[::core::prelude::v1::test]
    fn normalize_worktree_path_expands_tilde_and_preserves_roots() {
        let home = Path::new("/home/sam");
        assert_eq!(
            normalize_worktree_path(" ~/trees/feat/ ", Some(home), false),
            normalize_worktree_path("/home/sam/trees/feat", Some(home), false)
        );
        assert_eq!(normalize_worktree_path("~", Some(home), false), "/home/sam");
        assert_eq!(
            normalize_worktree_path("~/", Some(home), false),
            "/home/sam"
        );
        assert_eq!(normalize_worktree_path("/", Some(home), false), "/");
        assert_eq!(normalize_worktree_path("///", Some(home), false), "/");
        assert_eq!(normalize_worktree_path("", Some(home), false), "");

        assert_eq!(
            normalize_worktree_path("/srv/trees/feat/", None, true),
            "/srv/trees/feat"
        );
        assert_eq!(normalize_worktree_path("/", None, true), "/");
        assert_eq!(normalize_worktree_path("///", None, true), "/");
        assert_eq!(
            normalize_worktree_path("~/trees/feat/", None, true),
            "~/trees/feat"
        );
    }

    #[::core::prelude::v1::test]
    fn filter_directory_entries_matches_case_insensitively_and_prefers_prefix() {
        let entry = |name: &str, repository: bool| DirectoryEntry {
            path: PathBuf::from(format!("/tmp/{name}")),
            repository,
        };
        let entries = vec![
            entry("Alpha", true),
            entry("beta-sandbox", true),
            entry("Sandbox", false),
            entry("sandbox-2", false),
        ];
        let matched = filter_directory_entries(&entries, "sand");
        assert_eq!(
            matched
                .iter()
                .map(|item| directory_name(&item.path))
                .collect::<Vec<_>>(),
            vec!["Sandbox", "sandbox-2"]
        );

        let substring_only = filter_directory_entries(&entries, "box");
        assert_eq!(
            substring_only
                .iter()
                .map(|item| directory_name(&item.path))
                .collect::<Vec<_>>(),
            vec!["beta-sandbox", "Sandbox", "sandbox-2"]
        );

        let many: Vec<_> = (0..80)
            .map(|ix| entry(&format!("dir-{ix:02}"), false))
            .collect();
        assert_eq!(filter_directory_entries(&many, "dir").len(), 64);
    }

    #[::core::prelude::v1::test]
    fn apply_entries_preserves_selection_and_stale_guards_acceptance() {
        let entry = |name: &str| DirectoryEntry {
            path: PathBuf::from(format!("/tmp/{name}")),
            repository: false,
        };
        let parent = (false, "/tmp".to_owned());
        let mut completion = PathCompletion::new();
        let initial = vec![entry("alpha"), entry("beta"), entry("gamma")];
        assert!(completion.apply_entries(parent.clone(), String::new(), false, initial.clone()));
        assert!(completion.move_selection(true));
        assert_eq!(
            completion.selected_entry().map(|e| e.path.as_path()),
            Some(Path::new("/tmp/beta"))
        );

        // Identical results keep index without signaling a visual change.
        assert!(!completion.apply_entries(parent.clone(), String::new(), false, initial));
        assert_eq!(completion.index, 1);

        // Narrowed results preserve the selected item's new index.
        let narrowed = vec![entry("alpha"), entry("beta")];
        assert!(completion.apply_entries(parent.clone(), "a".into(), false, narrowed));
        assert_eq!(
            completion.selected_entry().map(|e| e.path.as_path()),
            Some(Path::new("/tmp/beta"))
        );

        // Stale state keeps popup mounted (is_open) while blocking stale acceptance.
        completion.stale = true;
        assert!(completion.is_open());
        assert!(completion.selected_entry().is_none());
        assert!(!completion.move_selection(true));

        // Clearing stale state restores selection.
        assert!(completion.apply_entries(parent, "be".into(), false, vec![entry("beta")]));
        assert_eq!(
            completion.selected_entry().map(|e| e.path.as_path()),
            Some(Path::new("/tmp/beta"))
        );
    }
}

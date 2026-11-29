use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const UNTITLED_PREFIX: &str = "stroll-untitled:";

static NEXT_UNTITLED_ID: AtomicU64 = AtomicU64::new(1);

/// Returns whether `path` is a synthetic key for an unsaved untitled buffer.
pub(crate) fn is_untitled(path: &Path) -> bool {
    path.to_str()
        .is_some_and(|text| text.starts_with(UNTITLED_PREFIX))
}

/// Allocates a unique synthetic key for a new untitled buffer.
pub(crate) fn next_untitled_path() -> PathBuf {
    let id = NEXT_UNTITLED_ID.fetch_add(1, Ordering::Relaxed);
    PathBuf::from(format!("{UNTITLED_PREFIX}{id}"))
}

/// Chooses the lowest unused display title (`Untitled`, `Untitled 2`, `Untitled 3`, ...).
pub(crate) fn allocate_title(existing: &HashMap<PathBuf, String>) -> String {
    let used: HashSet<&str> = existing.values().map(String::as_str).collect();
    if !used.contains("Untitled") {
        return "Untitled".to_owned();
    }
    for index in 2.. {
        let candidate = format!("Untitled {index}");
        if !used.contains(candidate.as_str()) {
            return candidate;
        }
    }
    unreachable!()
}

pub(crate) fn title<'a>(path: &Path, existing: &'a HashMap<PathBuf, String>) -> Option<&'a str> {
    is_untitled(path).then(|| existing.get(path).map(String::as_str).unwrap_or("Untitled"))
}

#[cfg(any(feature = "desktop", test))]
use std::collections::HashMap;

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TabSession {
    paths: Vec<PathBuf>,
    active: Option<PathBuf>,
    #[serde(skip)]
    previous: Option<PathBuf>,
    preview: Option<PathBuf>,
}

impl PartialEq for TabSession {
    fn eq(&self, other: &Self) -> bool {
        self.paths == other.paths && self.active == other.active && self.preview == other.preview
    }
}

impl Eq for TabSession {}

impl TabSession {
    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    pub fn active(&self) -> Option<&Path> {
        self.active.as_deref()
    }

    #[cfg(feature = "desktop")]
    pub fn previous(&self) -> Option<&Path> {
        self.previous
            .as_deref()
            .filter(|path| Some(*path) != self.active.as_deref() && self.index(path).is_some())
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn deselect(&mut self) -> Option<PathBuf> {
        self.active.take()
    }

    pub fn is_preview(&self, path: &Path) -> bool {
        self.preview.as_deref() == Some(path)
    }

    pub fn index(&self, path: &Path) -> Option<usize> {
        self.paths.iter().position(|tab| tab == path)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn move_to_slot(&mut self, path: &Path, slot: usize) -> bool {
        let Some(index) = self.index(path) else {
            return false;
        };
        if slot > self.paths.len() || slot == index || slot == index + 1 {
            return false;
        }
        let tab = self.paths.remove(index);
        self.paths.insert(slot - usize::from(index < slot), tab);
        true
    }

    /// Opens or selects a file and returns the previous preview if it was replaced.
    pub fn open(&mut self, path: PathBuf, preview: bool) -> Option<PathBuf> {
        let prev = self.active.clone();
        let mut replaced = None;
        if self.index(&path).is_none() {
            if preview {
                if let Some(index) = self.preview.as_deref().and_then(|path| self.index(path)) {
                    replaced = Some(std::mem::replace(&mut self.paths[index], path.clone()));
                } else {
                    self.paths.push(path.clone());
                }
                self.preview = Some(path.clone());
            } else {
                self.paths.push(path.clone());
            }
        } else if !preview {
            self.keep(&path);
        }
        self.active = Some(path.clone());
        if prev.as_deref() != Some(path.as_path())
            && prev.as_deref().is_some_and(|p| self.index(p).is_some())
        {
            self.previous = prev;
        }
        replaced
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn open_in_background(&mut self, path: PathBuf) {
        if self.index(&path).is_none() {
            self.paths.push(path);
        } else {
            self.keep(&path);
        }
    }

    pub fn keep(&mut self, path: &Path) -> bool {
        if !self.is_preview(path) {
            return false;
        }
        self.preview = None;
        true
    }

    pub fn close(&mut self, path: &Path) {
        let Some(index) = self.index(path) else {
            return;
        };
        self.paths.remove(index);
        self.keep(path);
        if self.active() == Some(path) {
            self.active = self.paths.get(index).or_else(|| self.paths.last()).cloned();
        }
        if self.previous.as_deref() == Some(path) || self.previous == self.active {
            self.previous = None;
        }
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn remap(&mut self, map: impl Fn(&Path) -> PathBuf) {
        self.paths = self.paths.iter().map(|path| map(path)).collect();
        self.active = self.active.as_deref().map(&map);
        self.previous = self.previous.as_deref().map(&map);
        self.preview = self.preview.as_deref().map(&map);
        self.restore(|_| true);
    }

    pub(crate) fn restore(&mut self, mut exists: impl FnMut(&Path) -> bool) {
        let mut seen = BTreeSet::new();
        let active_index = self.active().and_then(|path| self.index(path));
        let mut fallback = 0;
        let mut index = 0;
        self.paths.retain(|path| {
            let keep = exists(path) && seen.insert(path.clone());
            if keep && active_index.is_some_and(|active| index < active) {
                fallback += 1;
            }
            index += 1;
            keep
        });
        if self.active().is_none_or(|path| self.index(path).is_none()) {
            self.active = self
                .paths
                .get(fallback)
                .or_else(|| self.paths.last())
                .cloned();
        }
        if self
            .previous
            .as_deref()
            .is_some_and(|path| Some(path) == self.active() || self.index(path).is_none())
        {
            self.previous = None;
        }
        if self
            .preview
            .as_deref()
            .is_some_and(|path| self.index(path).is_none())
        {
            self.preview = None;
        }
    }
}

#[cfg(any(feature = "desktop", test))]
pub(crate) fn labels(paths: &[PathBuf]) -> Vec<String> {
    let mut groups = HashMap::<_, Vec<_>>::new();
    for path in paths {
        groups.entry(path.file_name()).or_default().push(path);
    }
    paths
        .iter()
        .map(|path| {
            let group = &groups[&path.file_name()];
            let mut suffix = PathBuf::from(path.file_name().unwrap_or_default());
            if group.len() > 1 {
                for component in path
                    .parent()
                    .into_iter()
                    .flat_map(|parent| parent.components().rev())
                {
                    suffix = Path::new(component.as_os_str()).join(suffix);
                    if group
                        .iter()
                        .filter(|other| other.ends_with(&suffix))
                        .take(2)
                        .count()
                        == 1
                    {
                        break;
                    }
                }
            }
            crate::paths::display(&suffix)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_labels_use_the_shortest_distinct_parent_suffix() {
        let paths = [
            "index.ts",
            "client/index.ts",
            "a/src/index.ts",
            "b/src/index.ts",
            "README.md",
        ]
        .map(PathBuf::from);
        assert_eq!(
            labels(&paths),
            paths.map(|path| path
                .components()
                .collect::<PathBuf>()
                .to_string_lossy()
                .into_owned())
        );
        let paths = ["a/client/main.ts", "b/server/main.ts"].map(PathBuf::from);
        assert_eq!(
            labels(&paths),
            ["client", "server"].map(|dir| Path::new(dir)
                .join("main.ts")
                .to_string_lossy()
                .into_owned())
        );
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn previous_tab_tracks_mru_across_open_preview_close_and_remap() {
        let mut tabs = TabSession::default();
        assert_eq!(tabs.previous(), None);

        tabs.open(PathBuf::from("a.rs"), false);
        assert_eq!(tabs.previous(), None);

        tabs.open(PathBuf::from("b.rs"), false);
        assert_eq!(tabs.previous(), Some(Path::new("a.rs")));

        // Opening the same tab leaves previous intact.
        tabs.open(PathBuf::from("b.rs"), false);
        assert_eq!(tabs.previous(), Some(Path::new("a.rs")));

        // Switching back flips active and previous.
        tabs.open(PathBuf::from("a.rs"), false);
        assert_eq!(tabs.active(), Some(Path::new("a.rs")));
        assert_eq!(tabs.previous(), Some(Path::new("b.rs")));

        // Replacing a preview tab does not keep the evicted preview as previous.
        tabs.open(PathBuf::from("p1.rs"), true);
        assert_eq!(tabs.previous(), Some(Path::new("a.rs")));
        tabs.open(PathBuf::from("p2.rs"), true);
        assert_eq!(tabs.active(), Some(Path::new("p2.rs")));
        assert_eq!(tabs.previous(), Some(Path::new("a.rs")));

        // Remapping updates previous path as well.
        tabs.remap(|p| {
            if p == Path::new("a.rs") {
                PathBuf::from("renamed_a.rs")
            } else {
                p.to_owned()
            }
        });
        assert_eq!(tabs.previous(), Some(Path::new("renamed_a.rs")));

        // Closing previous clears it.
        tabs.close(Path::new("renamed_a.rs"));
        assert_eq!(tabs.previous(), None);

        // Closing active when previous would equal new active clears previous.
        tabs.open(PathBuf::from("b.rs"), false);
        assert_eq!(tabs.active(), Some(Path::new("b.rs")));
        assert_eq!(tabs.previous(), Some(Path::new("p2.rs")));
        tabs.close(Path::new("b.rs"));
        assert_eq!(tabs.active(), Some(Path::new("p2.rs")));
        assert_eq!(tabs.previous(), None);
    }
}

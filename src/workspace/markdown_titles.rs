use crate::repository::markdown_title::{
    MARKDOWN_TITLE_BATCH, MARKDOWN_TITLE_PROBE_BYTES, extract_markdown_title, probe_markdown_titles,
};

use super::*;

#[derive(Default)]
pub(super) struct MarkdownTitles {
    pub(super) cache: Rc<HashMap<PathBuf, Option<SharedString>>>,
    pub(super) version: u64,
    queued: HashSet<PathBuf>,
    running: Vec<PathBuf>,
    task: Option<Task<()>>,
}

impl MarkdownTitles {
    pub(super) fn get(&self, path: &Path) -> Option<Option<&SharedString>> {
        self.cache.get(path).map(|title| title.as_ref())
    }

    pub(super) fn set_known(&mut self, path: PathBuf, title: Option<String>) -> bool {
        self.queued.remove(&path);
        let next = title.map(SharedString::from);
        if self.cache.get(&path) == Some(&next) {
            return false;
        }
        Rc::make_mut(&mut self.cache).insert(path, next);
        self.version += 1;
        true
    }

    pub(super) fn invalidate(&mut self, changed: impl Fn(&Path) -> bool) {
        let mut removed = false;
        if self.cache.keys().any(|path| changed(path)) {
            Rc::make_mut(&mut self.cache).retain(|path, _| !changed(path));
            removed = true;
        }
        self.queued.retain(|path| !changed(path));
        if self.running.iter().any(|path| changed(path)) {
            self.task = None;
            self.queued.extend(self.running.drain(..));
        }
        if removed {
            self.version += 1;
        }
    }

    pub(super) fn clear(&mut self) {
        if !self.cache.is_empty() {
            self.cache = Rc::default();
            self.version += 1;
        }
        self.queued.clear();
        self.running.clear();
        self.task = None;
    }
}

pub(super) fn extract_rope_markdown_title(text: &Rope) -> Option<String> {
    let limit = text.len().min(MARKDOWN_TITLE_PROBE_BYTES as usize);
    let mut prefix = String::with_capacity(limit);
    for chunk in text.chunks() {
        let remaining = limit.saturating_sub(prefix.len());
        if remaining == 0 {
            break;
        }
        if chunk.len() <= remaining {
            prefix.push_str(chunk);
        } else {
            let end = chunk.floor_char_boundary(remaining);
            prefix.push_str(&chunk[..end]);
            break;
        }
    }
    extract_markdown_title(&prefix)
}

impl Workspace {
    pub(super) fn seed_markdown_titles_from_session(&mut self) {
        let Some(documents) = &self.session.open_documents else {
            return;
        };
        for document in documents {
            if !document.path.is_absolute()
                && let Some(title) = &document.title
            {
                self.markdown_titles
                    .set_known(document.path.clone(), Some(title.clone()));
            }
        }
    }

    pub(super) fn probe_visible_markdown_titles(
        &mut self,
        paths: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let mut updated = false;
        let mut pending = HashSet::new();
        for path in paths {
            if let Some(file) = self.files.get(&path) {
                let title = extract_rope_markdown_title(file.editor.read(cx).text());
                updated |= self.markdown_titles.set_known(path, title);
                continue;
            }
            if !self.markdown_titles.cache.contains_key(&path)
                && !self.markdown_titles.running.contains(&path)
            {
                pending.insert(path);
            }
        }
        // Prefer the newest visible rows while a previous batch is in flight.
        self.markdown_titles.queued = pending;
        if updated {
            cx.notify();
        }
        self.start_markdown_title_probe(cx);
    }

    fn start_markdown_title_probe(&mut self, cx: &mut Context<Self>) {
        let titles = &mut self.markdown_titles;
        if titles.task.is_some() || titles.queued.is_empty() {
            return;
        }
        let Some(repo) = self.repository.clone() else {
            return;
        };
        let paths = titles
            .queued
            .iter()
            .take(MARKDOWN_TITLE_BATCH)
            .cloned()
            .collect::<Vec<_>>();
        for path in &paths {
            titles.queued.remove(path);
        }
        titles.running.clone_from(&paths);
        let load = cx.background_spawn(async move {
            let matches = probe_markdown_titles(Some(&repo), &paths);
            (repo, paths, matches)
        });
        titles.task = Some(cx.spawn(async move |this, cx| {
            let (repo, paths, matches) = load.await;
            _ = this.update(cx, |this, cx| {
                if !this
                    .repository
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &repo))
                {
                    return;
                }
                let titles = &mut this.markdown_titles;
                titles.running.clear();
                titles.task = None;
                let mut updated = false;
                if let Ok(matches) = matches {
                    for (path, title) in paths.into_iter().zip(matches) {
                        if this.files.contains_key(&path) {
                            let live = extract_rope_markdown_title(
                                this.files[&path].editor.read(cx).text(),
                            );
                            updated |= titles.set_known(path, live);
                        } else {
                            updated |= titles.set_known(path, title);
                        }
                    }
                }
                if updated {
                    cx.notify();
                }
                this.start_markdown_title_probe(cx);
            });
        }));
    }
}

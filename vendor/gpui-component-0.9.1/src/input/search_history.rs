/// Storage supplied by the application for a search surface.
pub trait SearchHistory<T> {
    fn entries(&self) -> Vec<T>;
    fn record(&self, entry: T);
}

pub struct SearchHistoryCursor<T> {
    draft: Option<(T, bool)>,
    entries: Vec<T>,
    index: usize,
}

impl<T> Default for SearchHistoryCursor<T> {
    fn default() -> Self {
        Self {
            draft: None,
            entries: Vec::new(),
            index: 0,
        }
    }
}

impl<T: Clone + PartialEq> SearchHistoryCursor<T> {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn recall(
        &mut self,
        previous: bool,
        current: T,
        changed: bool,
        entries: impl FnOnce() -> Vec<T>,
    ) -> Option<(T, bool)> {
        if previous {
            if self.draft.is_none() {
                self.entries = entries();
                self.entries.retain(|entry| *entry != current);
                let first = self.entries.first()?.clone();
                self.draft = Some((current, changed));
                return Some((first, false));
            }
            if self.index + 1 < self.entries.len() {
                self.index += 1;
                return self
                    .entries
                    .get(self.index)
                    .cloned()
                    .map(|entry| (entry, false));
            }
        } else if self.index > 0 {
            self.index -= 1;
            return self
                .entries
                .get(self.index)
                .cloned()
                .map(|entry| (entry, false));
        } else if let Some(draft) = self.draft.take() {
            self.reset();
            return Some(draft);
        }
        None
    }
}

use std::{collections::HashMap, marker::PhantomData, rc::Rc, sync::Arc};

use anyhow::Result;
use gpui_component::input::SearchHistory;
use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior, params};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

use super::Store;

const LIMIT: usize = 50;
type Scope = (Option<Vec<u8>>, String);
pub(super) type SearchHistories = HashMap<Scope, Vec<Value>>;

struct ScopedHistory<T> {
    store: Arc<Store>,
    scope: Scope,
    entry: PhantomData<T>,
}

impl Store {
    pub(crate) fn search_history<T>(
        self: &Arc<Self>,
        worktree: Option<&[u8]>,
        kind: &str,
    ) -> Rc<dyn SearchHistory<T>>
    where
        T: Serialize + DeserializeOwned + 'static,
    {
        Rc::new(ScopedHistory {
            store: self.clone(),
            scope: (worktree.map(<[u8]>::to_vec), kind.to_owned()),
            entry: PhantomData,
        })
    }
}

impl<T: Serialize + DeserializeOwned> SearchHistory<T> for ScopedHistory<T> {
    fn entries(&self) -> Vec<T> {
        let values = self.read_entries();
        values
            .into_iter()
            .filter_map(|value| serde_json::from_value(value).ok())
            .collect()
    }

    fn record(&self, entry: T) {
        match serde_json::to_value(entry) {
            Ok(entry) => self.record_entry(entry),
            Err(error) => eprintln!("Could not encode a search history entry: {error:#}"),
        }
    }
}

impl<T> ScopedHistory<T> {
    fn read_entries(&self) -> Vec<Value> {
        if let Some(worktree) = self.scope.0.as_ref() {
            match self
                .store
                .with_state(|db| read(db, worktree, &self.scope.1))
            {
                Ok(entries) => return entries,
                Err(error) => eprintln!("Could not load search history: {error:#}"),
            }
        }
        self.store
            .search_histories
            .lock()
            .unwrap()
            .get(&self.scope)
            .cloned()
            .unwrap_or_default()
    }

    fn record_entry(&self, entry: Value) {
        if let Some(worktree) = self.scope.0.as_ref() {
            let result = self.store.with_state(|db| {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let mut entries = read(&tx, worktree, &self.scope.1)?;
                if entries.first() != Some(&entry) {
                    remember(&mut entries, entry.clone());
                    tx.execute(
                        "INSERT INTO search_histories (worktree, kind, entries) VALUES (?1, ?2, ?3)
                         ON CONFLICT (worktree, kind) DO UPDATE SET entries = excluded.entries",
                        params![worktree, self.scope.1, serde_json::to_vec(&entries)?],
                    )?;
                }
                tx.commit()?;
                Ok(())
            });
            match result {
                Ok(()) => return,
                Err(error) => eprintln!("Could not update search history: {error:#}"),
            }
        }
        let mut memory = self.store.search_histories.lock().unwrap();
        remember(memory.entry(self.scope.clone()).or_default(), entry);
    }
}

fn remember(entries: &mut Vec<Value>, entry: Value) {
    entries.retain(|existing| *existing != entry);
    entries.insert(0, entry);
    entries.truncate(LIMIT);
}

fn read(db: &Connection, worktree: &[u8], kind: &str) -> Result<Vec<Value>> {
    let entries: Option<Vec<u8>> = db
        .query_row(
            "SELECT entries FROM search_histories WHERE worktree = ?1 AND kind = ?2",
            params![worktree, kind],
            |row| row.get(0),
        )
        .optional()?;
    Ok(entries
        .map(|entries| serde_json::from_slice(&entries))
        .transpose()?
        .unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_is_bounded_deduplicated_and_scoped_across_restarts() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let store = Arc::new(Store::new(temporary.path().to_owned())?);
        let history = store.search_history(Some(b"worktree"), "text");
        for entry in 0..60 {
            history.record(entry);
        }
        history.record(42);
        assert_eq!(history.entries().len(), 50);
        let file = store.search_history(Some(b"worktree"), "file");
        file.record(7);
        let standalone = store.search_history(None, "file");
        standalone.record(9);
        assert_eq!(standalone.entries(), [9]);
        drop((history, file, standalone, store));

        let store = Arc::new(Store::new(temporary.path().to_owned())?);
        let history = store.search_history::<i32>(Some(b"worktree"), "text");
        assert_eq!(history.entries()[..2], [42, 59]);
        assert_eq!(history.entries().iter().filter(|&&n| n == 42).count(), 1);
        assert_eq!(
            store
                .search_history::<i32>(Some(b"worktree"), "file")
                .entries(),
            [7]
        );
        assert!(
            store
                .search_history::<i32>(Some(b"other"), "text")
                .entries()
                .is_empty()
        );
        assert!(
            store
                .search_history::<i32>(None, "file")
                .entries()
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn history_migrates_without_a_persistence_preference() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let store = Arc::new(Store::new(temporary.path().to_owned())?);
        let history = store.search_history(Some(b"worktree"), "file");
        history.record(1);
        store.with_state(|db| {
            db.execute_batch(
                "CREATE TABLE search_history_settings (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    persistent INTEGER NOT NULL
                 );
                 INSERT INTO search_history_settings VALUES (1, 0);
                 ALTER TABLE locator_layout DROP COLUMN last_tab;
                 DROP TABLE commit_message_dialog;
                 PRAGMA user_version = 9;",
            )?;
            Ok(())
        })?;
        drop((history, store));

        let store = Arc::new(Store::new(temporary.path().to_owned())?);
        let history = store.search_history::<i32>(Some(b"worktree"), "file");
        history.record(2);
        assert_eq!(history.entries(), [2, 1]);
        let preference_tables: i64 = store.with_state(|db| {
            Ok(db.query_row(
                "SELECT COUNT(*) FROM sqlite_schema WHERE name = 'search_history_settings'",
                [],
                |row| row.get(0),
            )?)
        })?;
        assert_eq!(preference_tables, 0);
        Ok(())
    }
}

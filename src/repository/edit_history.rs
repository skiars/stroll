#[cfg(feature = "desktop")]
use super::{Arc, InvalidUtf8, PathBuf};
use super::{Draft, Path, Repository, Result, Store, digest};
use rusqlite::{Connection, OptionalExtension as _, params};
use sha2::{Digest as _, Sha256};

#[cfg(feature = "desktop")]
pub(crate) struct SavedEditHistory {
    pub key: String,
    pub baseline: [u8; 32],
    pub buffer: [u8; 32],
    pub draft: Option<String>,
    pub draft_invalid_utf8: Arc<Vec<InvalidUtf8>>,
    pub format: u8,
    pub history: Vec<u8>,
    pub undo_group: Option<u64>,
    pub redo_group: Option<u64>,
}

impl Store {
    pub(crate) fn edit_history_key(&self, repo: Option<&Repository>, path: &Path) -> String {
        if path.is_absolute() || repo.is_none() {
            return hex::encode(digest(path.as_os_str().as_encoded_bytes()));
        }
        let repo = repo.unwrap();
        if repo.ssh.is_none() && repo.storage_key() == repo.root.as_os_str().as_encoded_bytes() {
            return hex::encode(digest(repo.root.join(path).as_os_str().as_encoded_bytes()));
        }
        let remote = crate::remote::RepoPath::from_local(path).ok();
        let path = remote.as_ref().map_or(path, |path| path.as_path());
        let mut hash = Sha256::new();
        hash.update(repo.storage_key());
        hash.update([0]);
        hash.update(path.as_os_str().as_encoded_bytes());
        hex::encode(hash.finalize())
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn draft_relocation(
        &self,
        repo: Option<&Repository>,
        from: &Path,
        to: &Path,
        current: Option<([u8; 32], Option<String>, Arc<Vec<InvalidUtf8>>)>,
    ) -> DraftRelocation {
        DraftRelocation {
            from: self.edit_history_key(repo, from),
            to: self.edit_history_key(repo, to),
            current,
        }
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn read_editor_history(
        &self,
        repo: Option<&Repository>,
        path: &Path,
    ) -> Result<Option<SavedEditHistory>> {
        self.with_state(|db| {
            let key = self.edit_history_key(repo, path);
            Ok(db
                .query_row(
                    "SELECT baseline, buffer, draft, history, undo_group, redo_group, format, draft_invalid_utf8 FROM documents WHERE key = ?1 AND history IS NOT NULL",
                    [&key],
                    |row| {
                        Ok(SavedEditHistory {
                            key: key.clone(),
                            baseline: row.get(0)?,
                            buffer: row.get(1)?,
                            draft: row.get(2)?,
                            draft_invalid_utf8: row
                                .get::<_, Option<Vec<u8>>>(7)?
                                .map(|bytes| serde_json::from_slice(&bytes).map(Arc::new))
                                .transpose()
                                .map_err(|err| rusqlite::Error::FromSqlConversionFailure(
                                    7, rusqlite::types::Type::Blob, Box::new(err)
                                ))?
                                .unwrap_or_default(),
                            history: row.get(3)?,
                            undo_group: row.get::<_, Option<i64>>(4)?.map(|id| id as u64),
                            redo_group: row.get::<_, Option<i64>>(5)?.map(|id| id as u64),
                            format: row.get(6)?,
                        })
                    },
                )
                .optional()?)
        })
    }

    pub(crate) fn editor_draft(
        &self,
        repo: Option<&Repository>,
        path: &Path,
    ) -> Result<Option<Draft>> {
        self.with_state(|db| read_draft(db, &self.edit_history_key(repo, path)))
    }

    pub(crate) fn update_editor_draft(
        &self,
        repo: Option<&Repository>,
        path: &Path,
        baseline: Option<[u8; 32]>,
        draft: Option<&str>,
    ) -> Result<()> {
        self.with_state(|db| {
            let key = self.edit_history_key(repo, path);
            update_draft(db, &key, baseline, draft, None)
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn update_editor_buffer_draft(
        &self,
        repo: Option<&Repository>,
        path: &Path,
        baseline: [u8; 32],
        draft: Option<&str>,
        invalid_utf8: &[InvalidUtf8],
    ) -> Result<()> {
        let markers = encode_markers(draft, invalid_utf8)?;
        self.with_state(|db| {
            let key = self.edit_history_key(repo, path);
            update_draft(db, &key, Some(baseline), draft, markers.as_deref())
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn write_editor_histories(
        &self,
        files: impl IntoIterator<Item = SavedEditHistory>,
        restore: Option<(&Repository, u64, &Path)>,
    ) -> Result<()> {
        self.with_state(|db| {
            let tx = db.transaction()?;
            {
                let mut update = tx.prepare_cached(
                    "INSERT INTO documents (key, baseline, buffer, draft, history, undo_group, redo_group, format, draft_invalid_utf8) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                    ON CONFLICT(key) DO UPDATE SET baseline = excluded.baseline, buffer = excluded.buffer,
                        draft = excluded.draft, history = excluded.history,
                        undo_group = excluded.undo_group, redo_group = excluded.redo_group, format = excluded.format, draft_invalid_utf8 = excluded.draft_invalid_utf8",
                )?;
                for file in files {
                    update.execute(params![
                        file.key,
                        file.baseline,
                        file.buffer,
                        file.draft,
                        file.history,
                        file.undo_group.map(|id| id as i64),
                        file.redo_group.map(|id| id as i64),
                        file.format,
                        encode_markers(file.draft.as_deref(), &file.draft_invalid_utf8)?,
                    ])?;
                }
            }
            if let Some((repo, id, path)) = restore {
                tx.execute(
                    "INSERT OR IGNORE INTO recorded_restores (worktree, id, document, path) VALUES (?1, ?2, ?3, ?4)",
                    params![repo.storage_key(), id as i64, self.edit_history_key(Some(repo), path),
                            serde_json::to_vec(path)?],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn register_edit_group(&self, paths: &[PathBuf]) -> Result<u64> {
        self.with_state(|db| {
            db.execute(
                "INSERT INTO edit_groups (paths) VALUES (?1)",
                [serde_json::to_vec(paths)?],
            )?;
            Ok(db.last_insert_rowid() as u64)
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn edit_group_paths(&self, id: u64) -> Result<Option<Vec<PathBuf>>> {
        self.with_state(|db| {
            let paths: Option<Vec<u8>> = db
                .query_row(
                    "SELECT paths FROM edit_groups WHERE id = ?1",
                    [id as i64],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(paths.as_deref().map(serde_json::from_slice).transpose()?)
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn text_restore_tips(
        &self,
        repo: &Repository,
        undo: bool,
    ) -> Result<(std::collections::HashSet<u64>, Vec<(u64, PathBuf)>)> {
        self.with_state(|db| {
            let mut statement = db.prepare_cached(
                "SELECT records.id, records.path, documents.undo_group, documents.redo_group
                 FROM recorded_restores records JOIN documents ON records.document = documents.key
                 WHERE records.worktree = ?1 ORDER BY records.id DESC",
            )?;
            let mut rows = statement.query([repo.storage_key()])?;
            let mut recorded = std::collections::HashSet::new();
            let mut tips = Vec::new();
            while let Some(row) = rows.next()? {
                let id = row.get::<_, i64>(0)? as u64;
                let group = row.get::<_, Option<i64>>(if undo { 2 } else { 3 })?;
                recorded.insert(id);
                if group.is_some_and(|group| group as u64 == id | (1_u64 << 63)) {
                    let path: Vec<u8> = row.get(1)?;
                    tips.push((id, serde_json::from_slice(&path)?));
                }
            }
            Ok((recorded, tips))
        })
    }
}

fn read_draft(db: &Connection, key: &str) -> Result<Option<Draft>> {
    let row = db
        .query_row(
            "SELECT baseline, draft, format, draft_invalid_utf8 FROM documents WHERE key = ?1 AND draft IS NOT NULL",
            [key],
            |row| {
                Ok((row.get(0)?, row.get::<_, String>(1)?, row.get(2)?, row.get::<_, Option<Vec<u8>>>(3)?))
            },
        )
        .optional()?;
    let Some((baseline, text, format, markers)) = row else {
        return Ok(None);
    };
    #[cfg(feature = "desktop")]
    let invalid_utf8 = if let Some(markers) = markers {
        let markers: Vec<InvalidUtf8> = serde_json::from_slice(&markers)?;
        let mut end = 0;
        for marker in &markers {
            let start = marker.offset();
            let next = start.saturating_add('�'.len_utf8());
            anyhow::ensure!(
                start >= end
                    && text.get(start..next) == Some("�")
                    && std::str::from_utf8(marker.bytes()).is_err(),
                "Invalid UTF-8 marker in editor draft"
            );
            end = next;
        }
        markers
    } else {
        Vec::new()
    };
    #[cfg(not(feature = "desktop"))]
    if markers.is_some() {
        return Err(super::FileReadIssue::UnsupportedEncoding.into());
    }
    Ok(Some(Draft {
        baseline,
        text,
        format,
        #[cfg(feature = "desktop")]
        invalid_utf8,
    }))
}

#[cfg(feature = "desktop")]
fn encode_markers(draft: Option<&str>, markers: &[InvalidUtf8]) -> Result<Option<Vec<u8>>> {
    if draft.is_some() && !markers.is_empty() {
        Ok(Some(serde_json::to_vec(markers)?))
    } else {
        Ok(None)
    }
}

fn update_draft(
    db: &Connection,
    key: &str,
    baseline: Option<[u8; 32]>,
    draft: Option<&str>,
    markers: Option<&[u8]>,
) -> Result<()> {
    if let Some(text) = draft {
        let baseline = baseline.expect("a draft requires a disk baseline");
        db.execute(
            "INSERT INTO documents (key, baseline, buffer, draft, draft_invalid_utf8) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(key) DO UPDATE SET baseline = excluded.baseline, draft = excluded.draft,
                 draft_invalid_utf8 = excluded.draft_invalid_utf8",
            params![key, baseline, digest(text.as_bytes()), text, markers],
        )?;
    } else {
        db.execute(
            "UPDATE documents SET baseline = COALESCE(?2, baseline), draft = NULL, draft_invalid_utf8 = NULL WHERE key = ?1",
            params![key, baseline],
        )?;
    }
    Ok(())
}

#[cfg(feature = "desktop")]
pub(crate) struct DraftRelocation {
    from: String,
    to: String,
    current: Option<([u8; 32], Option<String>, Arc<Vec<InvalidUtf8>>)>,
}

#[cfg(feature = "desktop")]
impl DraftRelocation {
    pub(super) fn apply(&self, db: &Connection) -> Result<()> {
        if self.from == self.to {
            return Ok(());
        }
        db.execute(
            "INSERT INTO documents (key, baseline, buffer, draft, history, undo_group, redo_group, format, draft_invalid_utf8)
             SELECT ?1, baseline, buffer, draft, history, undo_group, redo_group, format, draft_invalid_utf8 FROM documents
             WHERE key = ?2 AND (draft IS NOT NULL OR history IS NOT NULL)
             ON CONFLICT(key) DO UPDATE SET baseline = excluded.baseline, buffer = excluded.buffer,
                 draft = excluded.draft, history = excluded.history,
                 undo_group = excluded.undo_group, redo_group = excluded.redo_group, format = excluded.format, draft_invalid_utf8 = excluded.draft_invalid_utf8",
            params![self.to, self.from],
        )?;
        if let Some((baseline, text, markers)) = &self.current {
            let markers = encode_markers(text.as_deref(), markers)?;
            update_draft(
                db,
                &self.to,
                Some(*baseline),
                text.as_deref(),
                markers.as_deref(),
            )?;
        }
        db.execute(
            "UPDATE documents SET draft = NULL, draft_invalid_utf8 = NULL, history = NULL, undo_group = NULL, redo_group = NULL
             WHERE key = ?1 AND (draft IS NOT NULL OR history IS NOT NULL)",
            [&self.from],
        )?;
        Ok(())
    }
}

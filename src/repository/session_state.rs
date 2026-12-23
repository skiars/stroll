use std::{collections::BTreeMap, path::PathBuf};

use anyhow::Result;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::{Repository, Store};
use crate::{session::WorktreeSession, tabs::TabSession};

#[cfg(feature = "desktop")]
use {
    super::{DraftRelocation, WindowGeometry, WindowSlot},
    crate::session::{
        EditorPreviewMode, LocatorLayout, LocatorLayoutChange, StandaloneSession, TerminalSession,
        WorkspaceView,
    },
    rusqlite::{OptionalExtension as _, TransactionBehavior},
    std::{
        path::Path,
        time::{SystemTime, UNIX_EPOCH},
    },
};

#[cfg(feature = "desktop")]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AppSession {
    pub windows: Vec<SavedWindow>,
    pub active_index: Option<usize>,
}

#[cfg(feature = "desktop")]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SavedWindow {
    Repository {
        root: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<WorkspaceView>,
    },
    Standalone {
        #[serde(default)]
        paths: Vec<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<WorkspaceView>,
    },
}

macro_rules! session_fields {
    ($apply:ident) => {
        $apply!(
            view,
            tabs,
            source_history,
            document,
            open_documents,
            git,
            panels,
            editor_tree_expanded,
            docs_tree_expanded,
            terminal,
            commit_draft,
            editor_markdown_split,
            editor_svg_split,
            lean_infoview_open,
            lean_infoview_split,
            agent_open,
            agent_width,
            agent_expanded,
            agent_lean_layout,
            agent_lean_split,
            agent_lean_active_tab,
            agent_session_path,
            agent_profile,
            agent_session_titles,
            agent_starred_sessions,
            agent_last_sessions,
            agent_new_session_draft,
            agent_session_drafts
        )
    };
}

impl Store {
    pub(super) fn read_worktree_session(&self, repo: &Repository) -> Result<WorktreeSession> {
        self.with_state(|db| {
            let tx = db.transaction()?;
            let session = read_worktree_session(&tx, repo.storage_key())?;
            #[cfg(feature = "desktop")]
            let session = WorktreeSession {
                worktree_lsp_trusted: tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM lsp_trust WHERE checkout = ?1)",
                    [repo.checkout_key()],
                    |row| row.get(0),
                )?,
                ..session
            };
            tx.commit()?;
            Ok(session)
        })
    }

    pub fn save_tabs(&self, repo: &Repository, tabs: &TabSession) -> Result<()> {
        self.with_state(|db| write_field(db, repo.storage_key(), "tabs", tabs))
    }

    #[cfg(all(test, feature = "desktop"))]
    pub(crate) fn save_session(&self, repo: &Repository, session: &WorktreeSession) -> Result<()> {
        let previous = self.read_worktree_session(repo)?;
        self.update_worktree_session(
            repo.storage_key(),
            repo.checkout_key(),
            &previous,
            session,
            [],
        )
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn update_worktree_session<'a>(
        &self,
        key: &[u8],
        checkout: &[u8],
        previous: &WorktreeSession,
        session: &WorktreeSession,
        relocations: impl IntoIterator<Item = &'a DraftRelocation>,
    ) -> Result<()> {
        self.with_state(|db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            // A window publishes its local changes, leaving untouched parts at their latest values.
            macro_rules! write_fields {
                ($($field:ident),*) => {
                    $(if session.$field != previous.$field {
                        write_field(&tx, key, stringify!($field), &session.$field)?;
                    })*
                };
            }
            session_fields!(write_fields);
            write_positions(&tx, key, "file", &previous.files, &session.files)?;
            write_positions(
                &tx,
                key,
                "file_wrap",
                &previous.file_wraps,
                &session.file_wraps,
            )?;
            write_positions(
                &tx,
                key,
                "editor_preview",
                &previous.editor_previews,
                &session.editor_previews,
            )?;
            write_positions(
                &tx,
                key,
                "document",
                &previous.documents,
                &session.documents,
            )?;
            if session.worktree_lsp_trusted != previous.worktree_lsp_trusted {
                if session.worktree_lsp_trusted {
                    tx.execute("INSERT OR IGNORE INTO lsp_trust VALUES (?1)", [checkout])?;
                } else {
                    tx.execute("DELETE FROM lsp_trust WHERE checkout = ?1", [checkout])?;
                }
            }
            for relocation in relocations {
                relocation.apply(&tx)?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn save_terminal_session(
        &self,
        key: &[u8],
        terminal: &Option<TerminalSession>,
    ) -> Result<()> {
        self.with_state(|db| write_field(db, key, "terminal", terminal))
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn standalone_session(&self, path: &Path) -> Result<StandaloneSession> {
        self.with_state(|db| read_standalone(db, path))
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn update_standalone_session<'a>(
        &self,
        path: &Path,
        previous: &StandaloneSession,
        session: &StandaloneSession,
        relocations: impl IntoIterator<Item = &'a DraftRelocation>,
    ) -> Result<()> {
        let mut relocations = relocations.into_iter().peekable();
        if previous == session && relocations.peek().is_none() {
            return Ok(());
        }
        self.with_state(|db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut current = read_standalone(&tx, path)?;
            if session.view != previous.view {
                current.view = session.view;
            }
            if session.panels != previous.panels {
                current.panels = session.panels;
            }
            if session.file_position != previous.file_position {
                current.file_position = session.file_position;
            }
            if session.document_position != previous.document_position {
                current.document_position = session.document_position;
            }
            if session.editor_preview != previous.editor_preview {
                current.editor_preview = session.editor_preview;
            }
            if session.editor_markdown_split != previous.editor_markdown_split {
                current.editor_markdown_split = session.editor_markdown_split;
            }
            if session.editor_svg_split != previous.editor_svg_split {
                current.editor_svg_split = session.editor_svg_split;
            }
            write_standalone(&tx, path, &current)?;
            for relocation in relocations {
                relocation.apply(&tx)?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn set_standalone_file_wrap(&self, path: &Path, wrap: Option<bool>) -> Result<()> {
        self.with_state(|db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut session = read_standalone(&tx, path)?;
            if session.file_wrap != wrap {
                session.file_wrap = wrap;
                write_standalone(&tx, path, &session)?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn record_standalone_opened(&self, path: &Path) -> Result<()> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        self.with_state(|db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let value = serde_json::to_vec(&StandaloneSession::default())?;
            let max_opened: i64 = db_max_standalone_opened(&tx)?;
            let opened = now.max(max_opened.saturating_add(1));
            tx.execute(
                "INSERT INTO standalone_sessions (path, value, opened) VALUES (?1, ?2, ?3)
                 ON CONFLICT(path) DO UPDATE SET opened = excluded.opened",
                params![path.as_os_str().as_encoded_bytes(), value, opened],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn recent_standalone_files(&self, limit: usize) -> Result<Vec<PathBuf>> {
        self.with_state(|db| {
            let mut statement = db.prepare_cached(
                "SELECT path FROM standalone_sessions WHERE opened > 0 ORDER BY opened DESC LIMIT ?1",
            )?;
            let rows = statement.query_map([limit as i64], |row| row.get::<_, Vec<u8>>(0))?;
            let mut paths = Vec::new();
            for row in rows {
                let bytes = row?;
                #[cfg(unix)]
                let path = {
                    use std::os::unix::ffi::OsStringExt as _;
                    PathBuf::from(std::ffi::OsString::from_vec(bytes))
                };
                #[cfg(not(unix))]
                let path = PathBuf::from(String::from_utf8_lossy(&bytes).into_owned());
                paths.push(path);
            }
            Ok(paths)
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn clear_recent_standalone_files(&self) -> Result<()> {
        self.with_state(|db| {
            db.execute(
                "UPDATE standalone_sessions SET opened = 0 WHERE opened > 0",
                [],
            )?;
            Ok(())
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn clear_recent_repositories(&self) -> Result<()> {
        self.with_state(|db| {
            db.execute("DELETE FROM recent_repositories", [])?;
            Ok(())
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn app_session(&self) -> Result<Option<AppSession>> {
        self.with_state(|db| {
            let value: Option<Vec<u8>> = db
                .query_row("SELECT value FROM app_session WHERE id = 1", [], |row| {
                    row.get(0)
                })
                .optional()?;
            Ok(value.as_deref().map(serde_json::from_slice).transpose()?)
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn save_app_session(&self, session: &AppSession) -> Result<()> {
        self.with_state(|db| {
            db.execute(
                "INSERT INTO app_session (id, value) VALUES (1, ?1)
                 ON CONFLICT(id) DO UPDATE SET value = excluded.value",
                [serde_json::to_vec(session)?],
            )?;
            Ok(())
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn clear_app_session(&self) -> Result<()> {
        self.with_state(|db| {
            db.execute("DELETE FROM app_session WHERE id = 1", [])?;
            Ok(())
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn window_geometry(&self, slot: WindowSlot) -> Result<Option<WindowGeometry>> {
        self.with_state(|db| {
            let value: Option<Vec<u8>> = db
                .query_row(
                    "SELECT value FROM window_geometry WHERE slot = ?1",
                    [slot.key()],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(value.as_deref().map(serde_json::from_slice).transpose()?)
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn save_window_geometry(
        &self,
        slot: WindowSlot,
        geometry: WindowGeometry,
    ) -> Result<()> {
        self.with_state(|db| {
            db.execute(
                "INSERT INTO window_geometry VALUES (?1, ?2)
                 ON CONFLICT(slot) DO UPDATE SET value = excluded.value",
                params![slot.key(), serde_json::to_vec(&geometry)?],
            )?;
            Ok(())
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn terminal_height(&self) -> Result<Option<f32>> {
        self.with_state(|db| {
            Ok(db
                .query_row(
                    "SELECT height FROM terminal_height WHERE id = 1",
                    [],
                    |row| row.get(0),
                )
                .optional()?)
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn save_terminal_height(&self, height: f32) -> Result<()> {
        self.with_state(|db| {
            db.execute(
                "INSERT INTO terminal_height VALUES (1, ?1)
                 ON CONFLICT(id) DO UPDATE SET height = excluded.height",
                [height],
            )?;
            Ok(())
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn commit_message_dialog_size(&self) -> Result<Option<(f32, f32)>> {
        self.with_state(|db| {
            Ok(db
                .query_row(
                    "SELECT width, height FROM commit_message_dialog WHERE id = 1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?)
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn save_commit_message_dialog_size(&self, size: Option<(f32, f32)>) -> Result<()> {
        self.with_state(|db| {
            if let Some((width, height)) = size {
                db.execute(
                    "INSERT INTO commit_message_dialog VALUES (1, ?1, ?2)
                     ON CONFLICT(id) DO UPDATE SET width = excluded.width, height = excluded.height",
                    params![width, height],
                )?;
            } else {
                db.execute("DELETE FROM commit_message_dialog WHERE id = 1", [])?;
            }
            Ok(())
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn locator_layout(&self) -> Result<LocatorLayout> {
        self.with_state(|db| {
            Ok(db
                .query_row(
                    "SELECT width, height, split FROM locator_layout WHERE id = 1",
                    [],
                    |row| {
                        let width = row.get::<_, Option<f32>>(0)?;
                        let height = row.get::<_, Option<f32>>(1)?;
                        Ok(LocatorLayout {
                            size: width.zip(height),
                            split: row.get(2)?,
                        })
                    },
                )
                .optional()?
                .unwrap_or_default())
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn save_locator_layout(&self, change: LocatorLayoutChange) -> Result<()> {
        self.with_state(|db| {
            match change {
                LocatorLayoutChange::Size(size) => db.execute(
                    "INSERT INTO locator_layout (id, width, height) VALUES (1, ?1, ?2)
                     ON CONFLICT(id) DO UPDATE SET width = excluded.width, height = excluded.height",
                    params![size.map(|size| size.0), size.map(|size| size.1)],
                )?,
                LocatorLayoutChange::Split(split) => db.execute(
                    "INSERT INTO locator_layout (id, split) VALUES (1, ?1)
                     ON CONFLICT(id) DO UPDATE SET split = excluded.split",
                    [split],
                )?,
            };
            Ok(())
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn last_locator_tab(&self) -> Result<Option<String>> {
        self.with_state(|db| {
            Ok(db
                .query_row(
                    "SELECT last_tab FROM locator_layout WHERE id = 1",
                    [],
                    |row| row.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten())
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn save_last_locator_tab(&self, tab: &str) -> Result<()> {
        self.with_state(|db| {
            db.execute(
                "INSERT INTO locator_layout (id, last_tab) VALUES (1, ?1)
                 ON CONFLICT(id) DO UPDATE SET last_tab = excluded.last_tab
                 WHERE locator_layout.last_tab IS NOT excluded.last_tab",
                [tab],
            )?;
            Ok(())
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn editor_preview_preference(&self, format: &str) -> Result<EditorPreviewMode> {
        self.with_state(|db| {
            let value: Option<Vec<u8>> = db
                .query_row(
                    "SELECT value FROM editor_preview_preferences WHERE format = ?1",
                    [format],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(value
                .map(|value| serde_json::from_slice(&value))
                .transpose()?
                .unwrap_or_default())
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn save_editor_preview_preference(
        &self,
        format: &str,
        mode: EditorPreviewMode,
    ) -> Result<()> {
        self.with_state(|db| {
            db.execute(
                "INSERT INTO editor_preview_preferences VALUES (?1, ?2)
                 ON CONFLICT(format) DO UPDATE SET value = excluded.value",
                params![format, serde_json::to_vec(&mode)?],
            )?;
            Ok(())
        })
    }
}

#[cfg(feature = "desktop")]
impl WindowSlot {
    fn key(self) -> &'static str {
        match self {
            Self::Document => "document",
            Self::Editor => "editor",
            Self::Repository => "repository",
        }
    }
}

#[cfg(feature = "desktop")]
fn read_standalone(db: &Connection, path: &Path) -> Result<StandaloneSession> {
    let value: Option<Vec<u8>> = db
        .query_row(
            "SELECT value FROM standalone_sessions WHERE path = ?1",
            [path.as_os_str().as_encoded_bytes()],
            |row| row.get(0),
        )
        .optional()?;
    Ok(value
        .as_deref()
        .map(serde_json::from_slice)
        .transpose()?
        .unwrap_or_default())
}

fn read_worktree_session(db: &Connection, key: &[u8]) -> Result<WorktreeSession> {
    let mut session = WorktreeSession::default();
    let mut statement =
        db.prepare_cached("SELECT field, value FROM worktree_session_fields WHERE session = ?1")?;
    let mut rows = statement.query([key])?;
    while let Some(row) = rows.next()? {
        let field: String = row.get(0)?;
        let value: Vec<u8> = row.get(1)?;
        macro_rules! read_fields {
            ($($field:ident),*) => {
                match field.as_str() {
                    $(stringify!($field) => session.$field = serde_json::from_slice(&value)?,)*
                    _ => anyhow::bail!("Unknown worktree session field: {field}"),
                }
            };
        }
        session_fields!(read_fields);
    }
    session.files = read_positions(db, key, "file")?;
    session.file_wraps = read_positions(db, key, "file_wrap")?;
    session.editor_previews = read_positions(db, key, "editor_preview")?;
    session.documents = read_positions(db, key, "document")?;
    Ok(session)
}

#[cfg(feature = "desktop")]
fn db_max_standalone_opened(db: &Connection) -> Result<i64> {
    Ok(db.query_row(
        "SELECT coalesce(max(opened), 0) FROM standalone_sessions",
        [],
        |row| row.get(0),
    )?)
}

#[cfg(feature = "desktop")]
fn write_standalone(db: &Connection, path: &Path, session: &StandaloneSession) -> Result<()> {
    db.execute(
        "INSERT INTO standalone_sessions (path, value) VALUES (?1, ?2)
         ON CONFLICT(path) DO UPDATE SET value = excluded.value",
        params![
            path.as_os_str().as_encoded_bytes(),
            serde_json::to_vec(session)?
        ],
    )?;
    Ok(())
}

fn write_field(db: &Connection, key: &[u8], field: &str, value: &impl Serialize) -> Result<()> {
    db.prepare_cached(
        "INSERT INTO worktree_session_fields VALUES (?1, ?2, ?3)
         ON CONFLICT(session, field) DO UPDATE SET value = excluded.value
         WHERE value != excluded.value",
    )?
    .execute(params![key, field, serde_json::to_vec(value)?])?;
    Ok(())
}

fn read_positions<T: DeserializeOwned>(
    db: &Connection,
    key: &[u8],
    kind: &str,
) -> Result<BTreeMap<PathBuf, T>> {
    let mut statement = db.prepare_cached(
        "SELECT path, value FROM session_positions WHERE session = ?1 AND kind = ?2",
    )?;
    let mut rows = statement.query(params![key, kind])?;
    let mut positions = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let path: Vec<u8> = row.get(0)?;
        let value: Vec<u8> = row.get(1)?;
        positions.insert(
            serde_json::from_slice(&path)?,
            serde_json::from_slice(&value)?,
        );
    }
    Ok(positions)
}

#[cfg(feature = "desktop")]
fn write_positions<T: PartialEq + Serialize>(
    db: &Connection,
    key: &[u8],
    kind: &str,
    previous: &BTreeMap<PathBuf, T>,
    positions: &BTreeMap<PathBuf, T>,
) -> Result<()> {
    if previous == positions {
        return Ok(());
    }
    let mut delete = db.prepare_cached(
        "DELETE FROM session_positions WHERE session = ?1 AND kind = ?2 AND path = ?3",
    )?;
    for path in previous
        .keys()
        .filter(|path| !positions.contains_key(*path))
    {
        delete.execute(params![key, kind, serde_json::to_vec(path)?])?;
    }
    let mut upsert = db.prepare_cached(
        "INSERT INTO session_positions VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(session, kind, path) DO UPDATE SET value = excluded.value",
    )?;
    for (path, position) in positions
        .iter()
        .filter(|(path, value)| previous.get(*path) != Some(*value))
    {
        upsert.execute(params![
            key,
            kind,
            serde_json::to_vec(path)?,
            serde_json::to_vec(position)?
        ])?;
    }
    Ok(())
}

#[cfg(all(test, feature = "desktop"))]
mod tests {
    use std::fs;

    use super::*;
    use crate::session::{FilePosition, WorkspaceView};

    fn repository(root: &Path) -> Result<Repository> {
        fs::create_dir(root)?;
        super::super::git(root, &["init", "-q"])?;
        Repository::open(root)
    }

    fn position(line: u32) -> FilePosition {
        FilePosition {
            selection_start: (line, 0),
            selection_end: (line, 0),
            reversed: false,
            top: (line, 0),
            inset: 0.,
            horizontal: 0.,
        }
    }

    #[test]
    fn stale_sessions_update_only_changed_fields_and_paths() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let repo = repository(&fixture.path().join("repo"))?;
        let state = fixture.path().join("state");
        let first = Store::new(state.clone())?;
        let second = Store::new(state)?;
        let a = PathBuf::from("a.rs");
        let b = PathBuf::from("b.rs");
        let baseline = first.read_worktree_session(&repo)?;
        let mut tabs_and_position = baseline.clone();
        tabs_and_position.tabs.open(a.clone(), false);
        tabs_and_position.files.insert(a.clone(), position(10));
        tabs_and_position.file_wraps.insert(a.clone(), false);

        first.update_worktree_session(
            repo.storage_key(),
            repo.checkout_key(),
            &baseline,
            &tabs_and_position,
            [],
        )?;
        let terminal = Some(TerminalSession {
            open: true,
            ..Default::default()
        });
        second.save_terminal_session(repo.storage_key(), &terminal)?;

        let mut view_and_position = baseline.clone();
        view_and_position.view = Some(WorkspaceView::Docs);
        view_and_position.files.insert(b.clone(), position(20));
        view_and_position.file_wraps.insert(b.clone(), true);
        second.update_worktree_session(
            repo.storage_key(),
            repo.checkout_key(),
            &baseline,
            &view_and_position,
            [],
        )?;
        let result = first.read_worktree_session(&repo)?;
        assert_eq!(result.tabs.active(), Some(a.as_path()));
        assert_eq!(result.terminal, terminal);
        assert_eq!(result.view, Some(WorkspaceView::Docs));
        assert_eq!(
            result.file_wraps,
            [(a.clone(), false), (b.clone(), true)].into()
        );
        assert_eq!(result.files, [(a, position(10)), (b, position(20))].into());
        Ok(())
    }

    #[test]
    fn session_and_draft_relocation_commit_or_roll_back_together() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let repo = repository(&fixture.path().join("repo"))?;
        let store = Store::new(fixture.path().join("state"))?;
        let old = Path::new("old.rs");
        let renamed = Path::new("renamed.rs");
        let mut previous = WorktreeSession::default();
        previous.tabs.open(old.to_owned(), false);
        previous.files.insert(old.to_owned(), position(10));
        store.save_session(&repo, &previous)?;
        store.write_draft(&repo, old, [0; 32], "draft", true)?;

        let mut session = previous.clone();
        session.tabs = TabSession::default();
        session.tabs.open(renamed.to_owned(), false);
        session.files.remove(old);
        session.files.insert(renamed.to_owned(), position(10));
        let relocation = store.draft_relocation(Some(&repo), old, renamed, None);
        let save = || {
            store.update_worktree_session(
                repo.storage_key(),
                repo.checkout_key(),
                &previous,
                &session,
                [&relocation],
            )
        };
        store.with_state(|db| {
            db.execute_batch(
                "CREATE TEMP TRIGGER reject_draft_removal BEFORE UPDATE OF draft ON documents
                 WHEN NEW.draft IS NULL BEGIN SELECT RAISE(ABORT, 'draft removal failed'); END;",
            )?;
            Ok(())
        })?;

        assert!(save().is_err());
        assert_eq!(store.read_worktree_session(&repo)?, previous);
        assert!(store.has_draft(&repo, old));
        assert!(!store.has_draft(&repo, renamed));

        store.with_state(|db| {
            db.execute_batch("DROP TRIGGER reject_draft_removal;")?;
            Ok(())
        })?;
        save()?;
        save()?;
        assert_eq!(store.read_worktree_session(&repo)?, session);
        assert!(!store.has_draft(&repo, old));
        assert_eq!(
            store.editor_draft(Some(&repo), renamed)?.unwrap().text,
            "draft"
        );
        Ok(())
    }

    #[test]
    fn agent_session_titles_and_last_sessions_persist_across_reopen() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let repo = repository(&fixture.path().join("repo"))?;
        let state = fixture.path().join("state");
        let store = Store::new(state.clone())?;

        let mut session = WorktreeSession::default();
        session
            .agent_session_titles
            .insert("acp-session-1".into(), "Investigate persistence".into());
        session
            .agent_starred_sessions
            .insert("acp-session-1".into());
        session
            .agent_last_sessions
            .insert("pi".into(), PathBuf::from("/tmp/pi-last.jsonl"));
        session
            .agent_last_sessions
            .insert("claude".into(), PathBuf::from("/tmp/claude-last.jsonl"));
        store.save_session(&repo, &session)?;
        drop(store);

        let reopened = Store::new(state)?;
        let restored = reopened.read_worktree_session(&repo)?;
        assert_eq!(restored.agent_session_titles, session.agent_session_titles);
        assert_eq!(
            restored.agent_starred_sessions,
            session.agent_starred_sessions
        );
        assert_eq!(restored.agent_last_sessions, session.agent_last_sessions);
        Ok(())
    }

    #[test]
    fn agent_composer_drafts_persist_across_reopen() -> Result<()> {
        use crate::session::{AgentComposerDraft, AgentDraftAttachment};

        let fixture = tempfile::tempdir()?;
        let repo = repository(&fixture.path().join("repo"))?;
        let state = fixture.path().join("state");
        let store = Store::new(state.clone())?;

        let mut session = WorktreeSession {
            agent_new_session_draft: Some(AgentComposerDraft {
                text: "Draft for new session".into(),
                attachments: vec![AgentDraftAttachment::File {
                    path: "src/main.rs".into(),
                }],
            }),
            ..WorktreeSession::default()
        };
        session.agent_session_drafts.insert(
            "acp-session-42".into(),
            AgentComposerDraft {
                text: "Follow-up question".into(),
                attachments: vec![
                    AgentDraftAttachment::Selection {
                        path: "src/lib.rs".into(),
                        start_line: 10,
                        end_line: 14,
                        text: "fn hello() {}".into(),
                    },
                    AgentDraftAttachment::LeanGoal {
                        path: "Proof.lean".into(),
                        line: 7,
                        state_text: "⊢ True".into(),
                    },
                ],
            },
        );
        store.save_session(&repo, &session)?;
        drop(store);

        let reopened = Store::new(state.clone())?;
        let restored = reopened.read_worktree_session(&repo)?;
        assert_eq!(
            restored.agent_new_session_draft,
            session.agent_new_session_draft
        );
        assert_eq!(restored.agent_session_drafts, session.agent_session_drafts);

        let mut cleared = restored;
        cleared.agent_new_session_draft = None;
        cleared.agent_session_drafts.remove("acp-session-42");
        reopened.save_session(&repo, &cleared)?;
        drop(reopened);

        let reopened_again = Store::new(state)?;
        let after_clear = reopened_again.read_worktree_session(&repo)?;
        assert_eq!(after_clear.agent_new_session_draft, None);
        assert!(after_clear.agent_session_drafts.is_empty());
        Ok(())
    }
}

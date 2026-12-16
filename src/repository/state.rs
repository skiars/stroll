use std::{fs, time::Duration};

use anyhow::{Context as _, Result, ensure};
#[cfg(feature = "desktop")]
use rusqlite::OptionalExtension as _;
use rusqlite::{Connection, TransactionBehavior};

use super::Store;

const SCHEMA_VERSION: i64 = 13;

impl Store {
    #[cfg(feature = "desktop")]
    pub(crate) fn lsp_prompt_dismissed(&self, host: &str, server: &str) -> Result<bool> {
        self.with_state(|db| {
            Ok(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM lsp_prompt_dismissals WHERE host = ?1 AND server = ?2 AND explicit = 1)",
                (host, server),
                |row| row.get(0),
            )?)
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn dismiss_lsp_prompt(&self, host: &str, server: &str) -> Result<()> {
        self.with_state(|db| {
            db.execute(
                "INSERT INTO lsp_prompt_dismissals (host, server, explicit) VALUES (?1, ?2, 1)
                 ON CONFLICT (host, server) DO UPDATE SET explicit = 1",
                (host, server),
            )?;
            Ok(())
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn agent_profile_preferences(
        &self,
        profile_id: &str,
    ) -> Result<Option<crate::session::AgentProfilePreferences>> {
        self.with_state(|db| {
            let value: Option<Vec<u8>> = db
                .query_row(
                    "SELECT value FROM agent_profile_preferences WHERE profile_id = ?1",
                    [profile_id],
                    |row| row.get(0),
                )
                .optional()?;
            value
                .as_deref()
                .map(serde_json::from_slice)
                .transpose()
                .map_err(Into::into)
        })
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn set_agent_profile_preferences(
        &self,
        profile_id: &str,
        prefs: &crate::session::AgentProfilePreferences,
    ) -> Result<()> {
        let value = serde_json::to_vec(prefs)?;
        self.with_state(|db| {
            db.execute(
                "INSERT INTO agent_profile_preferences (profile_id, value) VALUES (?1, ?2)
                 ON CONFLICT(profile_id) DO UPDATE SET value = excluded.value",
                (profile_id, value),
            )?;
            Ok(())
        })
    }

    pub(super) fn with_state<T>(
        &self,
        operation: impl FnOnce(&mut Connection) -> Result<T>,
    ) -> Result<T> {
        let mut connection = self.state.lock().unwrap();
        if connection.is_none() {
            *connection = Some(self.open_state()?);
        }
        operation(connection.as_mut().unwrap())
    }

    fn open_state(&self) -> Result<Connection> {
        let path = self.root.join("state.sqlite3");
        let mut options = fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        options.open(&path)?;
        let mut db = Connection::open(&path)
            .with_context(|| format!("Could not open application state at {}", path.display()))?;
        db.busy_timeout(Duration::from_secs(3))?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        ensure!(
            (0..=SCHEMA_VERSION).contains(&version),
            "Unsupported application state version {version}"
        );
        if version == 0 {
            tx.execute_batch(include_str!("state.sql"))?;
        }
        if version < 2 {
            tx.execute_batch(
                "CREATE TABLE editor_preview_preferences (
                    format TEXT PRIMARY KEY NOT NULL,
                    value BLOB NOT NULL
                )",
            )?;
        }
        if version < 3 {
            tx.execute_batch(
                "CREATE TABLE lsp_prompt_dismissals (
                    host TEXT NOT NULL,
                    server TEXT NOT NULL,
                    PRIMARY KEY (host, server)
                )",
            )?;
        }
        if version < 4 {
            // Earlier versions recorded the notification close control as a dismissal.
            tx.execute_batch(
                "ALTER TABLE lsp_prompt_dismissals ADD COLUMN explicit INTEGER NOT NULL DEFAULT 0",
            )?;
        }
        if version < 5 {
            tx.execute_batch("ALTER TABLE documents ADD COLUMN format INTEGER NOT NULL DEFAULT 0")?;
        }
        if version < 6 {
            tx.execute_batch(
                "ALTER TABLE standalone_sessions ADD COLUMN opened INTEGER NOT NULL DEFAULT 0;
                CREATE INDEX IF NOT EXISTS standalone_sessions_by_opened ON standalone_sessions (opened DESC);
                CREATE TABLE IF NOT EXISTS app_session (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    value BLOB NOT NULL
                );",
            )?;
        }
        if version < 7 {
            tx.execute_batch(
                "CREATE TABLE locator_layout (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    width REAL,
                    height REAL,
                    split REAL
                )",
            )?;
        }
        if version < 8 {
            tx.execute_batch("ALTER TABLE documents ADD COLUMN draft_invalid_utf8 BLOB")?;
        }
        if version < 9 {
            tx.execute_batch(
                "CREATE TABLE search_histories (
                    worktree BLOB NOT NULL,
                    kind TEXT NOT NULL,
                    entries BLOB NOT NULL,
                    PRIMARY KEY (worktree, kind)
                );",
            )?;
        }
        if version < 10 {
            tx.execute_batch("DROP TABLE IF EXISTS search_history_settings")?;
        }
        if version < 11 {
            tx.execute_batch("ALTER TABLE locator_layout ADD COLUMN last_tab TEXT")?;
        }
        if version < 12 {
            tx.execute_batch(
                "CREATE TABLE commit_message_dialog (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    width REAL NOT NULL,
                    height REAL NOT NULL
                )",
            )?;
        }
        if version < 13 {
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS agent_profile_preferences (
                    profile_id TEXT PRIMARY KEY NOT NULL,
                    value BLOB NOT NULL
                )",
            )?;
        }
        if version < SCHEMA_VERSION {
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        tx.commit()?;
        Ok(db)
    }
}

#[cfg(all(test, feature = "desktop"))]
mod tests {
    use super::*;

    #[test]
    fn only_the_dismiss_action_suppresses_future_lsp_prompts() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let db = Connection::open(temporary.path().join("state.sqlite3"))?;
        db.execute_batch(include_str!("state.sql"))?;
        db.execute_batch(
            "CREATE TABLE lsp_prompt_dismissals (
                host TEXT NOT NULL,
                server TEXT NOT NULL,
                PRIMARY KEY (host, server)
            );
            INSERT INTO lsp_prompt_dismissals (host, server) VALUES ('local', 'tsc');
            PRAGMA user_version = 3;",
        )?;
        drop(db);
        let store = Store::new(temporary.path().to_owned())?;
        assert!(!store.lsp_prompt_dismissed("local", "tsc")?);
        store.dismiss_lsp_prompt("local", "tsc")?;
        drop(store);
        let reopened = Store::new(temporary.path().to_owned())?;
        assert!(reopened.lsp_prompt_dismissed("local", "tsc")?);
        assert!(!reopened.lsp_prompt_dismissed("another host", "tsc")?);
        assert!(!reopened.lsp_prompt_dismissed("local", "json")?);
        Ok(())
    }

    #[test]
    fn migrates_v12_to_v13_and_persists_agent_profile_preferences() -> Result<()> {
        use std::collections::BTreeMap;

        use crate::session::AgentProfilePreferences;

        let temporary = tempfile::tempdir()?;
        let db = Connection::open(temporary.path().join("state.sqlite3"))?;
        db.execute_batch(include_str!("state.sql"))?;
        db.execute_batch("PRAGMA user_version = 12;")?;
        drop(db);

        let store = Store::new(temporary.path().to_owned())?;
        let version: i64 = store
            .with_state(|db| Ok(db.pragma_query_value(None, "user_version", |row| row.get(0))?))?;
        assert_eq!(version, 13);
        assert_eq!(store.agent_profile_preferences("pi")?, None);

        let initial = AgentProfilePreferences {
            model_provider: Some("anthropic".into()),
            model_id: Some("claude-sonnet-4".into()),
            thinking_level: Some("medium".into()),
            mode_id: Some("code".into()),
            config_options: BTreeMap::from([("reasoning".into(), "enabled".into())]),
        };
        store.set_agent_profile_preferences("pi", &initial)?;
        assert_eq!(
            store.agent_profile_preferences("pi")?.as_ref(),
            Some(&initial)
        );
        drop(store);

        let reopened = Store::new(temporary.path().to_owned())?;
        assert_eq!(
            reopened.agent_profile_preferences("pi")?.as_ref(),
            Some(&initial)
        );

        let updated = AgentProfilePreferences {
            model_provider: Some("openai".into()),
            model_id: Some("gpt-5".into()),
            thinking_level: Some("high".into()),
            mode_id: None,
            config_options: BTreeMap::new(),
        };
        reopened.set_agent_profile_preferences("pi", &updated)?;
        assert_eq!(
            reopened.agent_profile_preferences("pi")?.as_ref(),
            Some(&updated)
        );
        assert_eq!(reopened.agent_profile_preferences("claude")?, None);
        Ok(())
    }
}

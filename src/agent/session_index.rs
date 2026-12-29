use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::OpenOptions,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    AgentEndpoint, AgentSessionSummary,
    protocol::{AssistantBlock, TranscriptItem},
};

const MAX_TAIL_MESSAGES: usize = 8;
const MAX_TAIL_MESSAGE_CHARS: usize = 800;
const MAX_EDITED_FILES: usize = 12;
const MAX_SEARCH_TEXT_BYTES: usize = 256 * 1024;
const SNIPPET_BEFORE_CHARS: usize = 36;
const SNIPPET_AFTER_CHARS: usize = 96;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PreviewRole {
    User,
    Assistant,
    Summary,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct SessionPreviewMessage {
    pub role: PreviewRole,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct TurnTimingRecord {
    #[serde(rename = "i")]
    pub turn_index: usize,
    #[serde(rename = "h")]
    pub text_hash: u64,
    #[serde(rename = "ts", default, skip_serializing_if = "Option::is_none")]
    pub user_timestamp_ms: Option<u64>,
    #[serde(rename = "dur", default, skip_serializing_if = "Option::is_none")]
    pub assistant_duration_ms: Option<u64>,
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn collect_user_turns(transcript: &[TranscriptItem]) -> Vec<(usize, usize, usize, u64)> {
    let mut turns = Vec::new();
    let mut current: Option<(usize, usize, u64)> = None;
    let mut next_turn_idx = 0usize;
    for (idx, item) in transcript.iter().enumerate() {
        if let TranscriptItem::User { text, .. } = item {
            if let Some((turn_idx, user_idx, hash)) = current.take() {
                turns.push((turn_idx, user_idx, idx, hash));
            }
            let hash = fnv1a_64(text.trim().as_bytes());
            current = Some((next_turn_idx, idx, hash));
            next_turn_idx += 1;
        }
    }
    if let Some((turn_idx, user_idx, hash)) = current {
        turns.push((turn_idx, user_idx, transcript.len(), hash));
    }
    turns
}

pub(crate) fn extract_turn_timings(transcript: &[TranscriptItem]) -> Vec<TurnTimingRecord> {
    let mut out = Vec::new();
    for (turn_index, user_idx, turn_end, text_hash) in collect_user_turns(transcript) {
        let user_timestamp_ms = match &transcript[user_idx] {
            TranscriptItem::User { timestamp_ms, .. } => *timestamp_ms,
            _ => None,
        };
        let assistant_duration_ms =
            transcript[user_idx + 1..turn_end]
                .iter()
                .rev()
                .find_map(|item| match item {
                    TranscriptItem::Assistant {
                        duration_ms: Some(ms),
                        ..
                    } => Some(*ms),
                    _ => None,
                });
        if user_timestamp_ms.is_some() || assistant_duration_ms.is_some() {
            out.push(TurnTimingRecord {
                turn_index,
                text_hash,
                user_timestamp_ms,
                assistant_duration_ms,
            });
        }
    }
    out
}

pub(crate) fn merge_turn_timings(
    transcript: &[TranscriptItem],
    existing: &[TurnTimingRecord],
) -> Vec<TurnTimingRecord> {
    let mut out = Vec::new();
    for (turn_index, user_idx, turn_end, text_hash) in collect_user_turns(transcript) {
        let old = existing
            .iter()
            .find(|rec| rec.turn_index == turn_index && rec.text_hash == text_hash);
        let new_ts = match &transcript[user_idx] {
            TranscriptItem::User { timestamp_ms, .. } => *timestamp_ms,
            _ => None,
        };
        let new_dur = transcript[user_idx + 1..turn_end]
            .iter()
            .rev()
            .find_map(|item| match item {
                TranscriptItem::Assistant {
                    duration_ms: Some(ms),
                    ..
                } => Some(*ms),
                _ => None,
            });
        let user_timestamp_ms = new_ts.or_else(|| old.and_then(|o| o.user_timestamp_ms));
        let assistant_duration_ms = new_dur.or_else(|| old.and_then(|o| o.assistant_duration_ms));
        if user_timestamp_ms.is_some() || assistant_duration_ms.is_some() {
            out.push(TurnTimingRecord {
                turn_index,
                text_hash,
                user_timestamp_ms,
                assistant_duration_ms,
            });
        }
    }
    out
}

pub(crate) fn apply_turn_timings(
    transcript: &mut [TranscriptItem],
    timings: &[TurnTimingRecord],
) -> bool {
    if timings.is_empty() {
        return false;
    }
    let mut changed = false;
    let turns = collect_user_turns(transcript);
    for (turn_index, user_idx, turn_end, text_hash) in turns {
        let Some(rec) = timings
            .iter()
            .find(|rec| rec.turn_index == turn_index && rec.text_hash == text_hash)
        else {
            continue;
        };
        if let Some(ts) = rec.user_timestamp_ms
            && let TranscriptItem::User { timestamp_ms, .. } = &mut transcript[user_idx]
            && timestamp_ms.is_none()
        {
            *timestamp_ms = Some(ts);
            changed = true;
        }
        if let Some(dur) = rec.assistant_duration_ms
            && let Some(asst_idx) = (user_idx + 1..turn_end).rev().find(|&idx| {
                matches!(
                    transcript[idx],
                    TranscriptItem::Assistant {
                        streaming: false,
                        ..
                    }
                )
            })
            && let TranscriptItem::Assistant { duration_ms, .. } = &mut transcript[asst_idx]
            && duration_ms.is_none()
        {
            *duration_ms = Some(dur);
            changed = true;
        }
    }
    changed
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct IndexedSessionRecord {
    pub summary: AgentSessionSummary,
    pub content_indexed: bool,
    pub tail_messages: Vec<SessionPreviewMessage>,
    pub edited_files: Vec<String>,
    pub match_snippet: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SessionDiskFingerprint {
    pub source_mtime_ms: u64,
    pub source_size: u64,
    pub content_indexed: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct SessionIndexStats {
    pub total_count: usize,
    pub content_indexed_count: usize,
}

#[derive(Clone)]
pub(crate) struct AgentSessionIndex {
    path: Arc<PathBuf>,
    connection: Arc<Mutex<Option<Connection>>>,
}

pub(crate) fn endpoint_key_for_endpoint(endpoint: &AgentEndpoint) -> String {
    match endpoint {
        AgentEndpoint::Local => "local".to_owned(),
        AgentEndpoint::Remote(ssh) => {
            let target = ssh.target();
            match target.port {
                Some(port) => format!("ssh:{}:{port}", target.host),
                None => format!("ssh:{}", target.host),
            }
        }
    }
}

pub(crate) fn endpoint_key_for_repository(repo: &crate::repository::Repository) -> String {
    match &repo.ssh {
        None => "local".to_owned(),
        Some(ssh) => {
            let target = ssh.target();
            match target.port {
                Some(port) => format!("ssh:{}:{port}", target.host),
                None => format!("ssh:{}", target.host),
            }
        }
    }
}

impl AgentSessionIndex {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path: Arc::new(path),
            connection: Arc::default(),
        }
    }

    pub(crate) fn upsert_catalog_metadata(
        &self,
        endpoint_key: &str,
        profile_id: &str,
        sessions: &[AgentSessionSummary],
    ) -> Result<()> {
        if sessions.is_empty() {
            return Ok(());
        }
        self.database(|db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            {
                let mut existing_stmt = tx.prepare_cached(
                    "SELECT id, title, path, cwd, updated_at_ms, message_count, worktree_name,
                            is_main_worktree, edited_files_json, search_text
                     FROM agent_sessions
                     WHERE endpoint_key = ?1 AND profile_id = ?2 AND session_id = ?3",
                )?;
                let mut insert_stmt = tx.prepare_cached(
                    "INSERT INTO agent_sessions (
                        endpoint_key, profile_id, session_id, path, cwd, title,
                        updated_at_ms, message_count, worktree_name, is_main_worktree,
                        content_indexed, source_mtime_ms, source_size,
                        tail_preview_json, edited_files_json, search_text
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0, 0, 0, '[]', '[]', '')",
                )?;
                let mut update_stmt = tx.prepare_cached(
                    "UPDATE agent_sessions
                     SET path = ?2,
                         cwd = ?3,
                         title = ?4,
                         updated_at_ms = ?5,
                         message_count = ?6,
                         worktree_name = ?7,
                         is_main_worktree = ?8
                     WHERE id = ?1",
                )?;
                let mut fts_delete_stmt =
                    tx.prepare_cached("DELETE FROM agent_sessions_fts WHERE rowid = ?1")?;
                let mut fts_insert_stmt = tx.prepare_cached(
                    "INSERT INTO agent_sessions_fts (rowid, session_id, title, cwd, edited_files_text, search_text)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )?;

                for session in sessions {
                    let path_str = session.path.to_string_lossy().into_owned();
                    let cwd_str = session.cwd.to_string_lossy().into_owned();
                    let updated_at = session.updated_at_ms.min(i64::MAX as u64) as i64;
                    let msg_count = session.message_count.min(i64::MAX as usize) as i64;
                    let is_main = i64::from(session.is_main_worktree);

                    let existing: Option<(
                        i64,
                        String,
                        String,
                        String,
                        i64,
                        i64,
                        Option<String>,
                        i64,
                        String,
                        String,
                    )> = existing_stmt
                        .query_row(
                            params![endpoint_key, profile_id, &session.id],
                            |row| {
                                Ok((
                                    row.get(0)?,
                                    row.get(1)?,
                                    row.get(2)?,
                                    row.get(3)?,
                                    row.get(4)?,
                                    row.get(5)?,
                                    row.get(6)?,
                                    row.get(7)?,
                                    row.get(8)?,
                                    row.get(9)?,
                                ))
                            },
                        )
                        .optional()?;

                    if let Some((
                        row_id,
                        old_title,
                        old_path,
                        old_cwd,
                        old_updated,
                        old_msg_count,
                        old_worktree,
                        old_is_main,
                        edited_files_json,
                        search_text,
                    )) = existing
                    {
                        let effective_msg_count = if msg_count > 0 {
                            msg_count
                        } else {
                            old_msg_count
                        };
                        let effective_worktree = session.worktree_name.clone().or(old_worktree.clone());
                        let effective_cwd = if cwd_str.is_empty() {
                            old_cwd.clone()
                        } else {
                            cwd_str.clone()
                        };
                        let effective_title =
                            if session.title == "Untitled session" && !old_title.is_empty() {
                                old_title.clone()
                            } else {
                                session.title.clone()
                            };
                        let effective_updated = updated_at.max(old_updated);

                        if old_path != path_str
                            || old_cwd != effective_cwd
                            || old_title != effective_title
                            || old_updated != effective_updated
                            || old_msg_count != effective_msg_count
                            || old_worktree != effective_worktree
                            || old_is_main != is_main
                        {
                            update_stmt.execute(params![
                                row_id,
                                &path_str,
                                &effective_cwd,
                                &effective_title,
                                effective_updated,
                                effective_msg_count,
                                &effective_worktree,
                                is_main,
                            ])?;
                            if old_title != effective_title || old_cwd != effective_cwd {
                                let edited_files: Vec<String> =
                                    serde_json::from_str(&edited_files_json).unwrap_or_default();
                                let edited_files_text = edited_files.join(" ");
                                fts_delete_stmt.execute([row_id])?;
                                fts_insert_stmt.execute(params![
                                    row_id,
                                    &session.id,
                                    &effective_title,
                                    &effective_cwd,
                                    &edited_files_text,
                                    &search_text,
                                ])?;
                            }
                        }
                    } else {
                        insert_stmt.execute(params![
                            endpoint_key,
                            profile_id,
                            &session.id,
                            &path_str,
                            &cwd_str,
                            &session.title,
                            updated_at,
                            msg_count,
                            &session.worktree_name,
                            is_main,
                        ])?;
                        let row_id = tx.last_insert_rowid();
                        fts_insert_stmt.execute(params![
                            row_id,
                            &session.id,
                            &session.title,
                            &cwd_str,
                            "",
                            "",
                        ])?;
                    }
                }
            }
            tx.commit()?;
            Ok(())
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn upsert_transcript(
        &self,
        endpoint_key: &str,
        profile_id: &str,
        summary: &AgentSessionSummary,
        transcript: &[TranscriptItem],
        source_path: Option<&Path>,
        source_mtime_ms: Option<u64>,
        source_size: Option<u64>,
    ) -> Result<()> {
        let extracted = extract_transcript_index_data(transcript);
        let tail_json = serde_json::to_string(&extracted.tail_messages)?;
        let edited_json = serde_json::to_string(&extracted.edited_files)?;
        let edited_files_text = extracted.edited_files.join(" ");
        let path_str = summary.path.to_string_lossy().into_owned();
        let source_path_str = source_path
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let cwd_str = summary.cwd.to_string_lossy().into_owned();
        let updated_at = summary.updated_at_ms.min(i64::MAX as u64) as i64;
        let effective_msg_count = if summary.message_count > 0 {
            summary.message_count
        } else {
            extracted.meaningful_message_count
        };
        let msg_count = effective_msg_count.min(i64::MAX as usize) as i64;
        let mtime = source_mtime_ms.unwrap_or(0).min(i64::MAX as u64) as i64;
        let size = source_size.unwrap_or(0).min(i64::MAX as u64) as i64;
        let is_main = i64::from(summary.is_main_worktree);

        self.database(|db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let existing: Option<(i64, String, Option<String>, i64, String, String)> = tx
                .query_row(
                    "SELECT id, cwd, worktree_name, updated_at_ms, title, turn_timings_json
                     FROM agent_sessions
                     WHERE endpoint_key = ?1 AND profile_id = ?2 AND session_id = ?3",
                    params![endpoint_key, profile_id, &summary.id],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                        ))
                    },
                )
                .optional()?;

            let row_id = if let Some((id, old_cwd, old_wt, old_updated, old_title, old_timings_json)) =
                existing
            {
                let old_timings: Vec<TurnTimingRecord> =
                    serde_json::from_str(&old_timings_json).unwrap_or_default();
                let merged_timings = merge_turn_timings(transcript, &old_timings);
                let timings_json = serde_json::to_string(&merged_timings)?;
                let effective_cwd = if cwd_str.is_empty() { old_cwd } else { cwd_str };
                let effective_wt = summary.worktree_name.clone().or(old_wt);
                let effective_updated = updated_at.max(old_updated);
                let effective_title = if summary.title == "Untitled session" && !old_title.is_empty()
                {
                    old_title
                } else {
                    summary.title.clone()
                };
                tx.execute(
                    "UPDATE agent_sessions
                     SET path = ?2,
                         cwd = ?3,
                         title = ?4,
                         updated_at_ms = ?5,
                         message_count = ?6,
                         worktree_name = ?7,
                         is_main_worktree = ?8,
                         content_indexed = 1,
                         source_path = CASE WHEN ?9 != '' THEN ?9 ELSE source_path END,
                         source_mtime_ms = CASE WHEN ?10 > 0 THEN ?10 ELSE source_mtime_ms END,
                         source_size = CASE WHEN ?11 > 0 THEN ?11 ELSE source_size END,
                         tail_preview_json = ?12,
                         edited_files_json = ?13,
                         search_text = ?14,
                         turn_timings_json = ?15
                     WHERE id = ?1",
                    params![
                        id,
                        &path_str,
                        &effective_cwd,
                        &effective_title,
                        effective_updated,
                        msg_count,
                        &effective_wt,
                        is_main,
                        &source_path_str,
                        mtime,
                        size,
                        &tail_json,
                        &edited_json,
                        &extracted.search_text,
                        &timings_json,
                    ],
                )?;
                tx.execute("DELETE FROM agent_sessions_fts WHERE rowid = ?1", [id])?;
                tx.execute(
                    "INSERT INTO agent_sessions_fts (rowid, session_id, title, cwd, edited_files_text, search_text)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        id,
                        &summary.id,
                        &effective_title,
                        &effective_cwd,
                        &edited_files_text,
                        &extracted.search_text,
                    ],
                )?;
                id
            } else {
                let timings_json = serde_json::to_string(&extract_turn_timings(transcript))?;
                tx.execute(
                    "INSERT INTO agent_sessions (
                        endpoint_key, profile_id, session_id, path, cwd, title,
                        updated_at_ms, message_count, worktree_name, is_main_worktree,
                        content_indexed, source_path, source_mtime_ms, source_size,
                        tail_preview_json, edited_files_json, search_text, turn_timings_json
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 1, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
                    params![
                        endpoint_key,
                        profile_id,
                        &summary.id,
                        &path_str,
                        &cwd_str,
                        &summary.title,
                        updated_at,
                        msg_count,
                        &summary.worktree_name,
                        is_main,
                        &source_path_str,
                        mtime,
                        size,
                        &tail_json,
                        &edited_json,
                        &extracted.search_text,
                        &timings_json,
                    ],
                )?;
                let id = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO agent_sessions_fts (rowid, session_id, title, cwd, edited_files_text, search_text)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        id,
                        &summary.id,
                        &summary.title,
                        &cwd_str,
                        &edited_files_text,
                        &extracted.search_text,
                    ],
                )?;
                id
            };
            let _ = row_id;
            tx.commit()?;
            Ok(())
        })
    }

    pub(crate) fn load_disk_fingerprints(
        &self,
        endpoint_key: &str,
        profile_id: &str,
    ) -> Result<HashMap<PathBuf, SessionDiskFingerprint>> {
        self.database(|db| {
            let mut stmt = db.prepare_cached(
                "SELECT CASE WHEN source_path != '' THEN source_path ELSE path END,
                        source_mtime_ms, source_size, content_indexed
                 FROM agent_sessions
                 WHERE endpoint_key = ?1 AND profile_id = ?2",
            )?;
            let rows = stmt.query_map(params![endpoint_key, profile_id], |row| {
                let path: String = row.get(0)?;
                let mtime: i64 = row.get(1)?;
                let size: i64 = row.get(2)?;
                let indexed: i64 = row.get(3)?;
                Ok((
                    PathBuf::from(path),
                    SessionDiskFingerprint {
                        source_mtime_ms: mtime.max(0) as u64,
                        source_size: size.max(0) as u64,
                        content_indexed: indexed != 0,
                    },
                ))
            })?;
            let mut out = HashMap::new();
            for row in rows {
                let (path, fp) = row?;
                out.insert(path, fp);
            }
            Ok(out)
        })
    }

    pub(crate) fn delete_sessions(
        &self,
        endpoint_key: &str,
        profile_id: &str,
        ids_or_paths: &[String],
    ) -> Result<()> {
        if ids_or_paths.is_empty() {
            return Ok(());
        }
        self.database(|db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            {
                let mut select_stmt = tx.prepare_cached(
                    "SELECT id FROM agent_sessions
                     WHERE endpoint_key = ?1 AND profile_id = ?2
                       AND (session_id = ?3 OR path = ?3 OR source_path = ?3)",
                )?;
                let mut delete_fts =
                    tx.prepare_cached("DELETE FROM agent_sessions_fts WHERE rowid = ?1")?;
                let mut delete_row =
                    tx.prepare_cached("DELETE FROM agent_sessions WHERE id = ?1")?;
                for key in ids_or_paths {
                    let row_ids: Vec<i64> = select_stmt
                        .query_map(params![endpoint_key, profile_id, key], |row| row.get(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    for id in row_ids {
                        delete_fts.execute([id])?;
                        delete_row.execute([id])?;
                    }
                }
            }
            tx.commit()?;
            Ok(())
        })
    }

    #[allow(dead_code)]
    pub(crate) fn prune_missing_paths(
        &self,
        endpoint_key: &str,
        profile_id: &str,
        present_paths: &HashSet<PathBuf>,
    ) -> Result<()> {
        self.database(|db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let stale_ids: Vec<i64> = {
                let mut stmt = tx.prepare_cached(
                    "SELECT id, path FROM agent_sessions
                     WHERE endpoint_key = ?1 AND profile_id = ?2",
                )?;
                let rows = stmt.query_map(params![endpoint_key, profile_id], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })?;
                let mut stale = Vec::new();
                for row in rows {
                    let (id, path) = row?;
                    if !present_paths.contains(Path::new(&path)) {
                        stale.push(id);
                    }
                }
                stale
            };
            if !stale_ids.is_empty() {
                let mut delete_fts =
                    tx.prepare_cached("DELETE FROM agent_sessions_fts WHERE rowid = ?1")?;
                let mut delete_row =
                    tx.prepare_cached("DELETE FROM agent_sessions WHERE id = ?1")?;
                for id in stale_ids {
                    delete_fts.execute([id])?;
                    delete_row.execute([id])?;
                }
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub(crate) fn get_records_for_ids(
        &self,
        endpoint_key: &str,
        profile_id: &str,
        session_ids: &[String],
    ) -> Result<HashMap<String, IndexedSessionRecord>> {
        if session_ids.is_empty() {
            return Ok(HashMap::new());
        }
        self.database(|db| {
            let mut out = HashMap::new();
            for chunk in session_ids.chunks(200) {
                let placeholders = vec!["?"; chunk.len()].join(", ");
                let sql = format!(
                    "SELECT session_id, path, cwd, title, updated_at_ms, message_count,
                            worktree_name, is_main_worktree, content_indexed,
                            tail_preview_json, edited_files_json
                     FROM agent_sessions
                     WHERE endpoint_key = ?1 AND profile_id = ?2 AND session_id IN ({placeholders})"
                );
                let mut stmt = db.prepare(&sql)?;
                let mut params_vec: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(2 + chunk.len());
                params_vec.push(&endpoint_key);
                params_vec.push(&profile_id);
                for id in chunk {
                    params_vec.push(id);
                }
                let rows = stmt.query_map(rusqlite::params_from_iter(params_vec), |row| {
                    parse_record_row(row, None)
                })?;
                for row in rows {
                    let record = row?;
                    out.insert(record.summary.id.clone(), record);
                }
            }
            Ok(out)
        })
    }

    pub(crate) fn load_recent_sessions(
        &self,
        endpoint_key: &str,
        profile_id: &str,
        limit: usize,
    ) -> Result<Vec<IndexedSessionRecord>> {
        self.database(|db| {
            let mut stmt = db.prepare_cached(
                "SELECT session_id, path, cwd, title, updated_at_ms, message_count,
                        worktree_name, is_main_worktree, content_indexed,
                        tail_preview_json, edited_files_json
                 FROM agent_sessions
                 WHERE endpoint_key = ?1 AND profile_id = ?2
                 ORDER BY updated_at_ms DESC, session_id ASC
                 LIMIT ?3",
            )?;
            let rows = stmt.query_map(
                params![
                    endpoint_key,
                    profile_id,
                    limit.min(i64::MAX as usize) as i64
                ],
                |row| parse_record_row(row, None),
            )?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        })
    }

    pub(crate) fn query_sessions(
        &self,
        endpoint_key: &str,
        profile_id: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<IndexedSessionRecord>> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return self.load_recent_sessions(endpoint_key, profile_id, limit);
        }

        let tokens: Vec<String> = trimmed
            .split_whitespace()
            .filter(|t| !t.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        if tokens.is_empty() {
            return self.load_recent_sessions(endpoint_key, profile_id, limit);
        }

        let fts_tokens: Vec<&str> = tokens
            .iter()
            .map(String::as_str)
            .filter(|t| t.chars().count() >= 3)
            .collect();
        let query_lower = trimmed.to_lowercase();
        let lower_tokens: Vec<String> = tokens.iter().map(|t| t.to_lowercase()).collect();

        self.database(|db| {
            let mut records = Vec::new();
            let fetch_limit = if fts_tokens.len() == tokens.len() {
                limit
            } else {
                (limit * 4).max(200)
            };

            if !fts_tokens.is_empty() {
                let fts_expr = fts_tokens
                    .iter()
                    .map(|t| escape_fts_trigram_token(t))
                    .collect::<Vec<_>>()
                    .join(" AND ");
                let mut stmt = db.prepare_cached(
                    "SELECT s.session_id, s.path, s.cwd, s.title, s.updated_at_ms, s.message_count,
                            s.worktree_name, s.is_main_worktree, s.content_indexed,
                            s.tail_preview_json, s.edited_files_json, s.search_text
                     FROM agent_sessions s
                     JOIN agent_sessions_fts f ON f.rowid = s.id
                     WHERE s.endpoint_key = ?1
                       AND s.profile_id = ?2
                       AND agent_sessions_fts MATCH ?3
                     ORDER BY s.updated_at_ms DESC, s.session_id ASC
                     LIMIT ?4",
                )?;
                let rows = stmt.query_map(
                    params![
                        endpoint_key,
                        profile_id,
                        fts_expr,
                        fetch_limit.min(i64::MAX as usize) as i64
                    ],
                    |row| {
                        let search_text: String = row.get(11)?;
                        let record = parse_record_row(row, None)?;
                        Ok((record, search_text))
                    },
                )?;
                for row in rows {
                    let (mut record, search_text) = row?;
                    if !record_matches_all_tokens(
                        &record,
                        &search_text,
                        &query_lower,
                        &lower_tokens,
                    ) {
                        continue;
                    }
                    record.match_snippet =
                        extract_match_snippet(&search_text, &record.edited_files, &lower_tokens);
                    records.push(record);
                    if records.len() >= limit {
                        break;
                    }
                }
            } else {
                let first_lower = &lower_tokens[0];
                let mut stmt = db.prepare_cached(
                    "SELECT session_id, path, cwd, title, updated_at_ms, message_count,
                            worktree_name, is_main_worktree, content_indexed,
                            tail_preview_json, edited_files_json, search_text
                     FROM agent_sessions
                     WHERE endpoint_key = ?1
                       AND profile_id = ?2
                       AND (
                           instr(lower(title), ?3) > 0
                           OR instr(lower(search_text), ?3) > 0
                           OR instr(lower(cwd), ?3) > 0
                           OR instr(lower(session_id), ?3) > 0
                           OR instr(lower(edited_files_json), ?3) > 0
                       )
                     ORDER BY updated_at_ms DESC, session_id ASC
                     LIMIT ?4",
                )?;
                let rows = stmt.query_map(
                    params![
                        endpoint_key,
                        profile_id,
                        first_lower,
                        fetch_limit.min(i64::MAX as usize) as i64
                    ],
                    |row| {
                        let search_text: String = row.get(11)?;
                        let record = parse_record_row(row, None)?;
                        Ok((record, search_text))
                    },
                )?;
                for row in rows {
                    let (mut record, search_text) = row?;
                    if !record_matches_all_tokens(
                        &record,
                        &search_text,
                        &query_lower,
                        &lower_tokens,
                    ) {
                        continue;
                    }
                    record.match_snippet =
                        extract_match_snippet(&search_text, &record.edited_files, &lower_tokens);
                    records.push(record);
                    if records.len() >= limit {
                        break;
                    }
                }
            }

            Ok(records)
        })
    }

    pub(crate) fn load_turn_timings(
        &self,
        endpoint_key: &str,
        profile_id: &str,
        session_id: &str,
    ) -> Result<Vec<TurnTimingRecord>> {
        if session_id.trim().is_empty() {
            return Ok(Vec::new());
        }
        self.database(|db| {
            let json: Option<String> = db
                .query_row(
                    "SELECT turn_timings_json
                     FROM agent_sessions
                     WHERE endpoint_key = ?1 AND profile_id = ?2 AND session_id = ?3",
                    params![endpoint_key, profile_id, session_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(json) = json.filter(|s| !s.trim().is_empty()) else {
                return Ok(Vec::new());
            };
            Ok(serde_json::from_str(&json).unwrap_or_default())
        })
    }

    pub(crate) fn index_stats(
        &self,
        endpoint_key: &str,
        profile_id: &str,
    ) -> Result<SessionIndexStats> {
        self.database(|db| {
            let (total, indexed): (i64, i64) = db.query_row(
                "SELECT count(*), coalesce(sum(content_indexed), 0)
                 FROM agent_sessions
                 WHERE endpoint_key = ?1 AND profile_id = ?2",
                params![endpoint_key, profile_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            Ok(SessionIndexStats {
                total_count: total.max(0) as usize,
                content_indexed_count: indexed.max(0) as usize,
            })
        })
    }

    fn database<T>(&self, operation: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut connection = self.connection.lock().unwrap();
        if connection.is_none() {
            *connection = Some(open(&self.path)?);
        }
        operation(connection.as_mut().unwrap())
    }
}

fn open(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)?;
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_millis(500))?;
    db.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         CREATE TABLE IF NOT EXISTS agent_sessions (
             id INTEGER PRIMARY KEY,
             endpoint_key TEXT NOT NULL,
             profile_id TEXT NOT NULL,
             session_id TEXT NOT NULL,
             path TEXT NOT NULL,
             cwd TEXT NOT NULL DEFAULT '',
             title TEXT NOT NULL DEFAULT '',
             updated_at_ms INTEGER NOT NULL DEFAULT 0,
             message_count INTEGER NOT NULL DEFAULT 0,
             worktree_name TEXT,
             is_main_worktree INTEGER NOT NULL DEFAULT 1,
             content_indexed INTEGER NOT NULL DEFAULT 0,
             source_path TEXT NOT NULL DEFAULT '',
             source_mtime_ms INTEGER NOT NULL DEFAULT 0,
             source_size INTEGER NOT NULL DEFAULT 0,
             tail_preview_json TEXT NOT NULL DEFAULT '[]',
             edited_files_json TEXT NOT NULL DEFAULT '[]',
             search_text TEXT NOT NULL DEFAULT '',
             turn_timings_json TEXT NOT NULL DEFAULT '[]',
             UNIQUE(endpoint_key, profile_id, session_id)
         );
         CREATE INDEX IF NOT EXISTS agent_sessions_lookup
             ON agent_sessions (endpoint_key, profile_id, updated_at_ms DESC);
         CREATE VIRTUAL TABLE IF NOT EXISTS agent_sessions_fts USING fts5(
             session_id,
             title,
             cwd,
             edited_files_text,
             search_text,
             tokenize='trigram'
         );",
    )?;
    let has_turn_timings: bool = {
        let mut stmt = db.prepare("PRAGMA table_info(agent_sessions)")?;
        let mut rows = stmt.query([])?;
        let mut found = false;
        while let Some(row) = rows.next()? {
            let name: String = row.get(1)?;
            if name == "turn_timings_json" {
                found = true;
                break;
            }
        }
        found
    };
    if !has_turn_timings {
        db.execute(
            "ALTER TABLE agent_sessions ADD COLUMN turn_timings_json TEXT NOT NULL DEFAULT '[]'",
            [],
        )?;
    }
    Ok(db)
}

fn parse_record_row(
    row: &rusqlite::Row<'_>,
    match_snippet: Option<String>,
) -> rusqlite::Result<IndexedSessionRecord> {
    let id: String = row.get(0)?;
    let path: String = row.get(1)?;
    let cwd: String = row.get(2)?;
    let title: String = row.get(3)?;
    let updated_at_ms: i64 = row.get(4)?;
    let message_count: i64 = row.get(5)?;
    let worktree_name: Option<String> = row.get(6)?;
    let is_main_worktree: i64 = row.get(7)?;
    let content_indexed: i64 = row.get(8)?;
    let tail_json: String = row.get(9)?;
    let edited_json: String = row.get(10)?;

    let tail_messages = serde_json::from_str(&tail_json).unwrap_or_default();
    let edited_files = serde_json::from_str(&edited_json).unwrap_or_default();

    Ok(IndexedSessionRecord {
        summary: AgentSessionSummary {
            id,
            path: PathBuf::from(path),
            cwd: PathBuf::from(cwd),
            title,
            updated_at_ms: updated_at_ms.max(0) as u64,
            message_count: message_count.max(0) as usize,
            worktree_name,
            is_main_worktree: is_main_worktree != 0,
        },
        content_indexed: content_indexed != 0,
        tail_messages,
        edited_files,
        match_snippet,
    })
}

fn escape_fts_trigram_token(token: &str) -> String {
    let escaped = token.replace('"', "\"\"");
    format!("\"{escaped}\"")
}

fn record_matches_all_tokens(
    record: &IndexedSessionRecord,
    search_text: &str,
    query_lower: &str,
    lower_tokens: &[String],
) -> bool {
    let title_lower = record.summary.title.to_lowercase();
    let id_lower = record.summary.id.to_lowercase();
    let cwd_lower = record.summary.cwd.to_string_lossy().to_lowercase();
    let wt_lower = record
        .summary
        .worktree_name
        .as_deref()
        .unwrap_or("")
        .to_lowercase();
    let edited_lower = record.edited_files.join(" ").to_lowercase();
    let body_lower = search_text.to_lowercase();

    title_lower.contains(query_lower)
        || id_lower.contains(query_lower)
        || cwd_lower.contains(query_lower)
        || wt_lower.contains(query_lower)
        || ((!body_lower.is_empty() || !edited_lower.is_empty())
            && lower_tokens
                .iter()
                .all(|tok| body_lower.contains(tok) || edited_lower.contains(tok)))
}

pub(crate) fn extract_match_snippet(
    search_text: &str,
    edited_files: &[String],
    lower_tokens: &[String],
) -> Option<String> {
    if lower_tokens.is_empty() {
        return None;
    }
    if !search_text.is_empty() {
        let lower_body = search_text.to_lowercase();
        for tok in lower_tokens {
            if let Some(byte_pos) = lower_body.find(tok) {
                return Some(slice_collapsed_snippet(
                    search_text,
                    &lower_body,
                    byte_pos,
                    tok.len(),
                ));
            }
        }
    }
    let edited_joined = edited_files.join(" · ");
    if !edited_joined.is_empty() {
        let lower_edited = edited_joined.to_lowercase();
        for tok in lower_tokens {
            if lower_edited.contains(tok) {
                return Some(truncate_chars(&edited_joined, 120));
            }
        }
    }
    None
}

fn slice_collapsed_snippet(
    original: &str,
    lower_body: &str,
    lower_match_byte: usize,
    lower_match_len: usize,
) -> String {
    // Map character index in lower_body back to original when byte lengths differ (rare Unicode).
    let target_char_start = lower_body[..lower_match_byte].chars().count();
    let target_char_len = lower_body[lower_match_byte..lower_match_byte + lower_match_len]
        .chars()
        .count()
        .max(1);

    let total_chars = original.chars().count();
    let start_char = target_char_start.saturating_sub(SNIPPET_BEFORE_CHARS);
    let end_char = (target_char_start + target_char_len + SNIPPET_AFTER_CHARS).min(total_chars);

    let start_byte = char_to_byte_idx(original, start_char);
    let end_byte = char_to_byte_idx(original, end_char);
    let collapsed = collapse_whitespace(&original[start_byte..end_byte]);
    let mut out = String::new();
    if start_char > 0 {
        out.push('…');
    }
    out.push_str(&collapsed);
    if end_char < total_chars {
        out.push('…');
    }
    out
}

fn char_to_byte_idx(s: &str, char_idx: usize) -> usize {
    if char_idx == 0 {
        return 0;
    }
    s.char_indices()
        .nth(char_idx)
        .map_or(s.len(), |(byte_idx, _)| byte_idx)
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

struct ExtractedTranscriptData {
    tail_messages: Vec<SessionPreviewMessage>,
    edited_files: Vec<String>,
    search_text: String,
    meaningful_message_count: usize,
}

fn extract_transcript_index_data(transcript: &[TranscriptItem]) -> ExtractedTranscriptData {
    let mut preview_candidates: Vec<SessionPreviewMessage> = Vec::new();
    let mut edited_files: Vec<String> = Vec::new();
    let mut seen_files: HashSet<String> = HashSet::new();
    let mut search_buf = String::new();
    let mut meaningful_message_count = 0usize;

    let mut push_search = |chunk: &str| {
        let trimmed = chunk.trim();
        if trimmed.is_empty() || search_buf.len() >= MAX_SEARCH_TEXT_BYTES {
            return;
        }
        if !search_buf.is_empty() {
            search_buf.push('\n');
        }
        let remaining = MAX_SEARCH_TEXT_BYTES.saturating_sub(search_buf.len());
        if trimmed.len() <= remaining {
            search_buf.push_str(trimmed);
        } else {
            let end = trimmed.floor_char_boundary(remaining);
            search_buf.push_str(&trimmed[..end]);
        }
    };

    for item in transcript {
        match item {
            TranscriptItem::User {
                text, timestamp_ms, ..
            } => {
                meaningful_message_count += 1;
                let cleaned = strip_user_context_wrappers(text);
                let display = if cleaned.is_empty() {
                    text.trim().to_owned()
                } else {
                    cleaned
                };
                if !display.is_empty() {
                    push_search(&display);
                    preview_candidates.push(SessionPreviewMessage {
                        role: PreviewRole::User,
                        text: truncate_preview_body(&display, MAX_TAIL_MESSAGE_CHARS),
                        timestamp_ms: *timestamp_ms,
                    });
                }
            }
            TranscriptItem::Assistant {
                blocks,
                error_message,
                timestamp_ms,
                ..
            } => {
                meaningful_message_count += 1;
                let mut text_parts = Vec::new();
                for block in blocks {
                    match block {
                        AssistantBlock::Text { text } => {
                            let t = text.trim();
                            if !t.is_empty() {
                                text_parts.push(t.to_owned());
                            }
                        }
                        AssistantBlock::ToolCall {
                            name,
                            repo_paths,
                            arguments,
                            is_error,
                            ..
                        } => {
                            if !*is_error && is_file_modifying_tool_name(name) {
                                if !repo_paths.is_empty() {
                                    for path in repo_paths {
                                        push_unique_edited_file(
                                            &mut edited_files,
                                            &mut seen_files,
                                            path,
                                        );
                                    }
                                } else {
                                    for path in extract_tool_paths_fallback(arguments) {
                                        push_unique_edited_file(
                                            &mut edited_files,
                                            &mut seen_files,
                                            &path,
                                        );
                                    }
                                }
                            }
                            if !repo_paths.is_empty() {
                                push_search(&format!("{name} {}", repo_paths.join(" ")));
                            }
                        }
                        AssistantBlock::SessionMessage { text, .. } => {
                            let t = text.trim();
                            if !t.is_empty() {
                                push_search(t);
                            }
                        }
                        AssistantBlock::Thinking { .. } | AssistantBlock::Subagent { .. } => {}
                    }
                }
                let joined = text_parts.join("\n\n");
                if !joined.is_empty() {
                    push_search(&joined);
                    preview_candidates.push(SessionPreviewMessage {
                        role: PreviewRole::Assistant,
                        text: truncate_preview_body(&joined, MAX_TAIL_MESSAGE_CHARS),
                        timestamp_ms: *timestamp_ms,
                    });
                } else if let Some(err) = error_message
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    push_search(err);
                }
            }
            TranscriptItem::CompactionSummary {
                summary,
                timestamp_ms,
                ..
            } => {
                let s = summary.trim();
                if !s.is_empty() {
                    push_search(s);
                    preview_candidates.push(SessionPreviewMessage {
                        role: PreviewRole::Summary,
                        text: truncate_preview_body(s, MAX_TAIL_MESSAGE_CHARS),
                        timestamp_ms: *timestamp_ms,
                    });
                }
            }
            TranscriptItem::BranchSummary {
                summary,
                timestamp_ms,
                ..
            } => {
                let s = summary.trim();
                if !s.is_empty() {
                    push_search(s);
                    preview_candidates.push(SessionPreviewMessage {
                        role: PreviewRole::Summary,
                        text: truncate_preview_body(s, MAX_TAIL_MESSAGE_CHARS),
                        timestamp_ms: *timestamp_ms,
                    });
                }
            }
            TranscriptItem::BashExecution {
                command, output, ..
            } => {
                let cmd = command.trim();
                if !cmd.is_empty() {
                    push_search(cmd);
                }
                let out = output.trim();
                if !out.is_empty() {
                    push_search(&truncate_chars(out, 2000));
                }
            }
            TranscriptItem::Custom { content, .. }
            | TranscriptItem::SessionMessage { text: content, .. } => {
                push_search(content);
            }
            TranscriptItem::SystemNotice { .. } | TranscriptItem::SubagentCard { .. } => {}
        }
    }

    let start = preview_candidates.len().saturating_sub(MAX_TAIL_MESSAGES);
    let tail_messages = preview_candidates.split_off(start);

    ExtractedTranscriptData {
        tail_messages,
        edited_files,
        search_text: search_buf,
        meaningful_message_count,
    }
}

fn push_unique_edited_file(edited_files: &mut Vec<String>, seen: &mut HashSet<String>, raw: &str) {
    if edited_files.len() >= MAX_EDITED_FILES {
        return;
    }
    let clean = raw.trim().trim_start_matches("./");
    if !clean.is_empty() && seen.insert(clean.to_owned()) {
        edited_files.push(clean.to_owned());
    }
}

fn is_file_modifying_tool_name(tool_name: &str) -> bool {
    let lower = tool_name.to_ascii_lowercase();
    matches!(lower.as_str(), "edit" | "write" | "bash")
        || ["edit", "write", "delete", "move", "execute", "bash"]
            .iter()
            .any(|kw| lower.contains(kw))
}

fn extract_tool_paths_fallback(args: &Value) -> Vec<String> {
    const PATH_KEYS: &[&str] = &["path", "file_path", "filePath", "target", "file"];
    let Some(obj) = args.as_object() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for key in PATH_KEYS {
        if let Some(val) = obj.get(*key).and_then(Value::as_str) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_owned());
            }
        }
    }
    out
}

fn strip_user_context_wrappers(text: &str) -> String {
    let mut remaining = text;
    loop {
        let trimmed = remaining.trim_start();
        if let Some(rest) = trimmed.strip_prefix("[Context File: ")
            && let Some(end) = rest.find(']')
        {
            remaining = &rest[end + 1..];
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("[Context Selection: ")
            && let Some(end) = rest.find(']')
            && let Some(after_fence) = skip_fenced_block(rest[end + 1..].trim_start())
        {
            remaining = after_fence;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("[Context Lean Goal: ")
            && let Some(end) = rest.find(']')
            && let Some(after_fence) = skip_fenced_block(rest[end + 1..].trim_start())
        {
            remaining = after_fence;
            continue;
        }
        break;
    }
    remaining.trim().to_owned()
}

fn skip_fenced_block(input: &str) -> Option<&str> {
    let rest = input.strip_prefix("```")?;
    let after_open = rest.find('\n').map(|idx| &rest[idx + 1..])?;
    let close = after_open.find("\n```")?;
    let after_close = &after_open[close + 4..];
    Some(after_close.strip_prefix('\n').unwrap_or(after_close))
}

fn truncate_preview_body(text: &str, max_chars: usize) -> String {
    let mut normalized = String::with_capacity(text.len().min(max_chars * 4));
    let mut blank_run = 0usize;
    for line in text.lines() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !normalized.is_empty() {
                normalized.push('\n');
            }
        } else {
            blank_run = 0;
            if !normalized.is_empty() {
                normalized.push('\n');
            }
            normalized.push_str(trimmed);
        }
    }
    truncate_chars(normalized.trim(), max_chars)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{}…", prefix.trim_end())
    } else {
        prefix
    }
}

/// Derives a clean session title fallback from transcript items when the session has no explicit name.
#[allow(dead_code)]
pub(crate) fn fallback_title_from_transcript(transcript: &[TranscriptItem]) -> Option<String> {
    for item in transcript {
        if let TranscriptItem::User { text, .. } = item {
            let cleaned = strip_user_context_wrappers(text);
            let collapsed = collapse_whitespace(if cleaned.is_empty() { text } else { &cleaned });
            if !collapsed.is_empty() {
                return Some(truncate_chars(&collapsed, 80));
            }
        }
    }
    None
}

/// Utility helper to compute a `BTreeMap` of `session_id -> IndexedSessionRecord` for fast UI lookups.
#[allow(dead_code)]
pub(crate) fn records_by_id(
    records: Vec<IndexedSessionRecord>,
) -> BTreeMap<String, IndexedSessionRecord> {
    records
        .into_iter()
        .map(|rec| (rec.summary.id.clone(), rec))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_summary(id: &str, title: &str, updated_at_ms: u64) -> AgentSessionSummary {
        AgentSessionSummary {
            id: id.into(),
            path: PathBuf::from(format!("/repo/.sessions/{id}.jsonl")),
            cwd: PathBuf::from("/repo"),
            title: title.into(),
            updated_at_ms,
            message_count: 2,
            worktree_name: Some("main".into()),
            is_main_worktree: true,
        }
    }

    fn make_transcript(
        user: &str,
        assistant: &str,
        edited_file: Option<&str>,
    ) -> Vec<TranscriptItem> {
        let mut blocks = vec![AssistantBlock::Text {
            text: assistant.into(),
        }];
        if let Some(path) = edited_file {
            blocks.push(AssistantBlock::ToolCall {
                id: "call-1".into(),
                name: "edit".into(),
                arguments: serde_json::json!({ "path": path }),
                arguments_raw: String::new(),
                status: super::super::protocol::ToolCallStatus::Completed,
                partial_output: None,
                output: Some("ok".into()),
                is_error: false,
                duration_ms: None,
                repo_paths: vec![path.into()],
            });
        }
        vec![
            TranscriptItem::User {
                id: "u1".into(),
                text: user.into(),
                timestamp_ms: Some(1000),
            },
            TranscriptItem::Assistant {
                id: "a1".into(),
                blocks,
                model: None,
                provider: None,
                usage: None,
                stop_reason: None,
                error_message: None,
                streaming: false,
                timestamp_ms: Some(2000),
                duration_ms: None,
            },
        ]
    }

    #[test]
    fn indexes_searches_cjk_english_short_tokens_and_preserves_content_on_catalog_upsert()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let index = AgentSessionIndex::new(dir.path().join("agent_sessions.sqlite3"));

        let s1 = make_summary("sess-1", "Refactor auth", 10_000);
        let t1 = make_transcript(
            "[Context File: src/auth.rs]\nPlease fix the token refresh race condition.",
            "Updated refresh_access_token to use a mutex around the renewal.",
            Some("src/auth.rs"),
        );
        index.upsert_transcript(
            "local",
            "pi",
            &s1,
            &t1,
            Some(&s1.path),
            Some(111),
            Some(222),
        )?;

        let s2 = make_summary("sess-2", "中文会话标题", 20_000);
        let t2 = make_transcript(
            "帮我排查会话列表分页和缓存问题",
            "已经添加了本地 SQLite 全文索引支持，并且支持 ui 快速预览。",
            Some("src/agent/session_index.rs"),
        );
        index.upsert_transcript(
            "local",
            "pi",
            &s2,
            &t2,
            Some(&s2.path),
            Some(333),
            Some(444),
        )?;

        // Catalog upsert with metadata only must NOT wipe content_indexed or tail_messages.
        let mut s1_meta = make_summary("sess-1", "Refactor auth", 12_000);
        s1_meta.message_count = 0;
        index.upsert_catalog_metadata("local", "pi", &[s1_meta])?;

        let recs = index.get_records_for_ids("local", "pi", &["sess-1".into()])?;
        let r1 = recs.get("sess-1").expect("sess-1 indexed");
        assert!(r1.content_indexed);
        assert_eq!(r1.summary.updated_at_ms, 12_000);
        assert_eq!(r1.summary.message_count, 2);
        assert_eq!(r1.tail_messages.len(), 2);
        assert_eq!(
            r1.tail_messages[0].text,
            "Please fix the token refresh race condition."
        );
        assert_eq!(r1.edited_files, vec!["src/auth.rs"]);

        // English FTS5 trigram search on body text (with punctuation/underscore).
        let hits = index.query_sessions("local", "pi", "refresh_access_token", 50)?;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].summary.id, "sess-1");
        assert!(
            hits[0]
                .match_snippet
                .as_deref()
                .is_some_and(|s| s.contains("refresh_access_token"))
        );

        // Multi-token + CJK search.
        let cjk_hits = index.query_sessions("local", "pi", "全文索引 分页", 50)?;
        assert_eq!(cjk_hits.len(), 1);
        assert_eq!(cjk_hits[0].summary.id, "sess-2");
        assert!(cjk_hits[0].match_snippet.is_some());

        // Short (<3 char) query token fallback.
        let short_hits = index.query_sessions("local", "pi", "ui", 50)?;
        assert_eq!(short_hits.len(), 1);
        assert_eq!(short_hits[0].summary.id, "sess-2");

        // Special FTS characters like '-' or quotes should never fail SQLite.
        let special_hits = index.query_sessions("local", "pi", "session_index.rs \"mutex\"", 50)?;
        assert!(special_hits.is_empty());
        let path_hits = index.query_sessions("local", "pi", "session_index.rs", 50)?;
        assert_eq!(path_hits.len(), 1);
        assert_eq!(path_hits[0].summary.id, "sess-2");

        // Stats and deletion.
        let stats = index.index_stats("local", "pi")?;
        assert_eq!(
            stats,
            SessionIndexStats {
                total_count: 2,
                content_indexed_count: 2,
            }
        );

        index.delete_sessions("local", "pi", &["sess-1".into()])?;
        assert!(
            index
                .query_sessions("local", "pi", "refresh_access_token", 50)?
                .is_empty()
        );
        let stats_after = index.index_stats("local", "pi")?;
        assert_eq!(stats_after.total_count, 1);

        Ok(())
    }

    #[test]
    fn truncates_tail_messages_and_tracks_disk_fingerprints() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let index = AgentSessionIndex::new(dir.path().join("agent_sessions.sqlite3"));

        let mut transcript = Vec::new();
        for i in 0..12 {
            transcript.push(TranscriptItem::User {
                id: format!("u-{i}"),
                text: format!("Question {i} {}", "x".repeat(900)),
                timestamp_ms: Some(i as u64 * 100),
            });
        }
        let s = make_summary("sess-long", "Long session", 5_000);
        index.upsert_transcript(
            "local",
            "codex",
            &s,
            &transcript,
            Some(&s.path),
            Some(777),
            Some(888),
        )?;

        let fps = index.load_disk_fingerprints("local", "codex")?;
        assert_eq!(
            fps.get(&s.path).copied(),
            Some(SessionDiskFingerprint {
                source_mtime_ms: 777,
                source_size: 888,
                content_indexed: true,
            })
        );

        let rec = index
            .get_records_for_ids("local", "codex", &["sess-long".into()])?
            .remove("sess-long")
            .unwrap();
        assert_eq!(rec.tail_messages.len(), MAX_TAIL_MESSAGES);
        assert!(rec.tail_messages[0].text.starts_with("Question 4 "));
        assert!(
            rec.tail_messages
                .last()
                .unwrap()
                .text
                .starts_with("Question 11 ")
        );
        assert!(rec.tail_messages[0].text.ends_with('…'));

        Ok(())
    }

    #[test]
    fn turn_timings_migrate_merge_preserve_and_drop_on_mismatch() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("legacy.sqlite3");
        {
            let db = Connection::open(&db_path)?;
            db.execute_batch(
                "CREATE TABLE agent_sessions (
                    id INTEGER PRIMARY KEY,
                    endpoint_key TEXT NOT NULL,
                    profile_id TEXT NOT NULL,
                    session_id TEXT NOT NULL,
                    path TEXT NOT NULL,
                    cwd TEXT NOT NULL DEFAULT '',
                    title TEXT NOT NULL DEFAULT '',
                    updated_at_ms INTEGER NOT NULL DEFAULT 0,
                    message_count INTEGER NOT NULL DEFAULT 0,
                    worktree_name TEXT,
                    is_main_worktree INTEGER NOT NULL DEFAULT 1,
                    content_indexed INTEGER NOT NULL DEFAULT 0,
                    source_path TEXT NOT NULL DEFAULT '',
                    source_mtime_ms INTEGER NOT NULL DEFAULT 0,
                    source_size INTEGER NOT NULL DEFAULT 0,
                    tail_preview_json TEXT NOT NULL DEFAULT '[]',
                    edited_files_json TEXT NOT NULL DEFAULT '[]',
                    search_text TEXT NOT NULL DEFAULT '',
                    UNIQUE(endpoint_key, profile_id, session_id)
                );",
            )?;
        }

        let index = AgentSessionIndex::new(db_path);
        let summary = make_summary("acp-1", "ACP session", 50_000);
        let live_transcript = vec![
            TranscriptItem::User {
                id: "u1".into(),
                text: "First prompt".into(),
                timestamp_ms: Some(1_700_000_000_000),
            },
            TranscriptItem::Assistant {
                id: "a1".into(),
                blocks: vec![AssistantBlock::Text {
                    text: "First reply".into(),
                }],
                model: None,
                provider: None,
                usage: None,
                stop_reason: Some("end_turn".into()),
                error_message: None,
                streaming: false,
                timestamp_ms: Some(1_700_000_004_200),
                duration_ms: Some(4_200),
            },
            TranscriptItem::User {
                id: "u2".into(),
                text: "Second prompt".into(),
                timestamp_ms: Some(1_700_000_010_000),
            },
            TranscriptItem::Assistant {
                id: "a2".into(),
                blocks: vec![AssistantBlock::Text {
                    text: "Second reply".into(),
                }],
                model: None,
                provider: None,
                usage: None,
                stop_reason: Some("end_turn".into()),
                error_message: None,
                streaming: false,
                timestamp_ms: Some(1_700_000_011_500),
                duration_ms: Some(1_500),
            },
        ];
        index.upsert_transcript("local", "agy", &summary, &live_transcript, None, None, None)?;

        let loaded = index.load_turn_timings("local", "agy", "acp-1")?;
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].user_timestamp_ms, Some(1_700_000_000_000));
        assert_eq!(loaded[0].assistant_duration_ms, Some(4_200));
        assert_eq!(loaded[1].user_timestamp_ms, Some(1_700_000_010_000));
        assert_eq!(loaded[1].assistant_duration_ms, Some(1_500));

        // Re-index with stripped timings (simulating ACP replay) -> stored timings preserved.
        let mut replay = vec![
            TranscriptItem::User {
                id: "r-u1".into(),
                text: "First prompt".into(),
                timestamp_ms: None,
            },
            TranscriptItem::Assistant {
                id: "r-a1".into(),
                blocks: vec![AssistantBlock::Text {
                    text: "First reply".into(),
                }],
                model: None,
                provider: None,
                usage: None,
                stop_reason: None,
                error_message: None,
                streaming: false,
                timestamp_ms: None,
                duration_ms: None,
            },
            TranscriptItem::User {
                id: "r-u2".into(),
                text: "Second prompt".into(),
                timestamp_ms: None,
            },
            TranscriptItem::Assistant {
                id: "r-a2".into(),
                blocks: vec![AssistantBlock::Text {
                    text: "Second reply".into(),
                }],
                model: None,
                provider: None,
                usage: None,
                stop_reason: None,
                error_message: None,
                streaming: false,
                timestamp_ms: None,
                duration_ms: None,
            },
        ];
        index.upsert_transcript("local", "agy", &summary, &replay, None, None, None)?;
        let preserved = index.load_turn_timings("local", "agy", "acp-1")?;
        assert_eq!(preserved, loaded);
        assert!(apply_turn_timings(&mut replay, &preserved));
        assert!(matches!(
            &replay[0],
            TranscriptItem::User {
                timestamp_ms: Some(1_700_000_000_000),
                ..
            }
        ));
        assert!(matches!(
            &replay[1],
            TranscriptItem::Assistant {
                duration_ms: Some(4_200),
                ..
            }
        ));
        assert!(matches!(
            &replay[2],
            TranscriptItem::User {
                timestamp_ms: Some(1_700_000_010_000),
                ..
            }
        ));
        assert!(matches!(
            &replay[3],
            TranscriptItem::Assistant {
                duration_ms: Some(1_500),
                ..
            }
        ));

        // Rewind/edit changes turn 1 text -> old turn 1 timing is dropped, turn 0 kept.
        let edited = vec![
            TranscriptItem::User {
                id: "e-u1".into(),
                text: "First prompt".into(),
                timestamp_ms: None,
            },
            TranscriptItem::Assistant {
                id: "e-a1".into(),
                blocks: vec![],
                model: None,
                provider: None,
                usage: None,
                stop_reason: None,
                error_message: None,
                streaming: false,
                timestamp_ms: None,
                duration_ms: None,
            },
            TranscriptItem::User {
                id: "e-u2".into(),
                text: "Rewritten second prompt".into(),
                timestamp_ms: None,
            },
        ];
        let merged = merge_turn_timings(&edited, &preserved);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].turn_index, 0);
        assert_eq!(merged[0].assistant_duration_ms, Some(4_200));

        Ok(())
    }
}

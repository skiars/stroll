use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::Stdio,
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

use serde::Deserialize;
use serde_json::Value;

use super::{AgentProbeResult, AgentProfile, AgentProtocol, AgentSessionSummary};

const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const PROBE_OUTPUT_LIMIT: u64 = 64 * 1024;
const TITLE_SNIPPET_CHARS: usize = 80;

/// Probes configured agent profiles concurrently by resolving their executables and running
/// `--version`, preserving the input slice order.
pub(crate) fn probe_profiles(
    profiles: &[AgentProfile],
    env: Option<&HashMap<OsString, OsString>>,
) -> Vec<AgentProbeResult> {
    if profiles.len() <= 1 {
        return profiles
            .iter()
            .map(|profile| probe_profile(profile, env))
            .collect();
    }
    thread::scope(|scope| {
        let handles: Vec<_> = profiles
            .iter()
            .map(|profile| scope.spawn(move || probe_profile(profile, env)))
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("probe_profile thread panicked"))
            .collect()
    })
}

fn probe_profile(
    profile: &AgentProfile,
    env: Option<&HashMap<OsString, OsString>>,
) -> AgentProbeResult {
    let command = profile.command.trim();
    if command.is_empty() {
        return AgentProbeResult {
            profile_id: profile.id.clone(),
            available: false,
            executable_path: None,
            version: None,
            error: Some("Agent command is empty".into()),
        };
    }

    let Some(executable) = resolve_executable(command, env, &profile.env) else {
        return AgentProbeResult {
            profile_id: profile.id.clone(),
            available: false,
            executable_path: None,
            version: None,
            error: Some(format!("Executable not found: {command}")),
        };
    };

    match run_flag_probe(&executable, "--version", env, &profile.env, PROBE_TIMEOUT) {
        Ok(version) => AgentProbeResult {
            profile_id: profile.id.clone(),
            available: true,
            executable_path: Some(executable),
            version,
            error: None,
        },
        Err(ProbeFailure::NonZeroExit(version_err)) if profile.protocol == AgentProtocol::Acp => {
            match run_flag_probe(&executable, "--help", env, &profile.env, PROBE_TIMEOUT) {
                Ok(_) => AgentProbeResult {
                    profile_id: profile.id.clone(),
                    available: true,
                    executable_path: Some(executable),
                    version: None,
                    error: None,
                },
                Err(_) => AgentProbeResult {
                    profile_id: profile.id.clone(),
                    available: false,
                    executable_path: Some(executable),
                    version: None,
                    error: Some(version_err),
                },
            }
        }
        Err(failure) => AgentProbeResult {
            profile_id: profile.id.clone(),
            available: false,
            executable_path: Some(executable),
            version: None,
            error: Some(failure.into_message()),
        },
    }
}

/// Resolves an agent executable from an explicit path or `PATH`.
pub(crate) fn resolve_executable(
    command: &str,
    env: Option<&HashMap<OsString, OsString>>,
    profile_env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    crate::process::resolve_executable_in_env(OsStr::new(command), env, Some(profile_env))
}

enum ProbeFailure {
    NonZeroExit(String),
    Other(String),
}

impl ProbeFailure {
    fn into_message(self) -> String {
        match self {
            Self::NonZeroExit(msg) | Self::Other(msg) => msg,
        }
    }
}

fn run_flag_probe(
    executable: &Path,
    flag: &str,
    env: Option<&HashMap<OsString, OsString>>,
    profile_env: &BTreeMap<String, String>,
    timeout: Duration,
) -> Result<Option<String>, ProbeFailure> {
    let mut cmd = crate::process::background(executable);
    cmd.arg(flag)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(env) = env {
        cmd.env_clear().envs(env);
    }
    if !profile_env.is_empty() {
        cmd.envs(profile_env);
    }

    let mut child = cmd.spawn().map_err(|error| {
        ProbeFailure::Other(format!("Could not run {}: {error}", executable.display()))
    })?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let stdout_thread = thread::spawn(move || read_limited(stdout));
    let stderr_thread = thread::spawn(move || read_limited(stderr));

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    _ = child.kill();
                    _ = child.wait();
                    break Err(ProbeFailure::Other(format!(
                        "Timed out waiting for {} {flag}",
                        executable.display()
                    )));
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(error) => {
                _ = child.kill();
                break Err(ProbeFailure::Other(format!(
                    "Failed waiting for {}: {error}",
                    executable.display()
                )));
            }
        }
    };

    let stdout_text = stdout_thread.join().unwrap_or_default();
    let stderr_text = stderr_thread.join().unwrap_or_default();

    let status = status?;
    if !status.success() {
        let detail = first_non_empty_line(&stderr_text)
            .or_else(|| first_non_empty_line(&stdout_text))
            .unwrap_or_else(|| format!("exited with {status}"));
        return Err(ProbeFailure::NonZeroExit(detail));
    }

    Ok(first_non_empty_line(&stdout_text).or_else(|| first_non_empty_line(&stderr_text)))
}

fn read_limited(pipe: Option<impl Read>) -> String {
    let Some(pipe) = pipe else {
        return String::new();
    };
    let mut buf = Vec::new();
    let _ = pipe.take(PROBE_OUTPUT_LIMIT).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

fn first_non_empty_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(ToOwned::to_owned)
}

fn env_var(name: &str, env: Option<&HashMap<OsString, OsString>>) -> Option<OsString> {
    let value = match env {
        Some(env) => env.get(OsStr::new(name)).cloned(),
        None => std::env::var_os(name),
    };
    value.filter(|value| !value.is_empty())
}

/// Encodes a working directory path using Pi's `--<encoded>--` directory naming rule.
///
/// Pi removes the leading path separator and replaces `/`, `\`, and `:` with `-`.
pub(crate) fn encode_pi_cwd(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let trimmed = raw.strip_prefix(['/', '\\']).unwrap_or(&raw);
    let encoded: String = trimmed
        .chars()
        .map(|ch| match ch {
            '/' | '\\' | ':' => '-',
            _ => ch,
        })
        .collect();
    format!("--{encoded}--")
}

/// Resolves Pi's sessions root directory (`PI_CODING_AGENT_SESSION_DIR`, then
/// `PI_CODING_AGENT_DIR/sessions`, then `~/.pi/agent/sessions`).
pub(crate) fn pi_sessions_root(env: Option<&HashMap<OsString, OsString>>) -> Option<PathBuf> {
    if let Some(session_dir) = env_var("PI_CODING_AGENT_SESSION_DIR", env) {
        return Some(PathBuf::from(session_dir));
    }
    if let Some(agent_dir) = env_var("PI_CODING_AGENT_DIR", env) {
        return Some(PathBuf::from(agent_dir).join("sessions"));
    }
    let home = env_var("HOME", env)
        .map(PathBuf::from)
        .or_else(|| {
            #[cfg(windows)]
            {
                env_var("USERPROFILE", env).map(PathBuf::from)
            }
            #[cfg(not(windows))]
            {
                None
            }
        })
        .or_else(dirs::home_dir)?;
    Some(home.join(".pi").join("agent").join("sessions"))
}

/// Discovers Pi sessions across all worktree roots of a repository and returns a single flat
/// list sorted by `updated_at_ms` descending.
pub(crate) fn list_pi_sessions(
    worktree_roots: &[(PathBuf, Option<String>, bool)],
    env: Option<&HashMap<OsString, OsString>>,
) -> Vec<AgentSessionSummary> {
    let Some(sessions_root) = pi_sessions_root(env) else {
        return Vec::new();
    };
    if !sessions_root.is_dir() {
        return Vec::new();
    }

    let mut seen_dirs = HashSet::new();
    let mut seen_files = HashSet::new();
    let mut summaries = Vec::new();

    for (worktree_root, worktree_name, is_main_worktree) in worktree_roots {
        let mut candidate_roots = vec![worktree_root.clone()];
        if let Ok(canonical) = fs::canonicalize(worktree_root)
            && canonical != *worktree_root
        {
            candidate_roots.push(canonical);
        }

        for candidate in candidate_roots {
            let dir = sessions_root.join(encode_pi_cwd(&candidate));
            if !seen_dirs.insert(dir.clone()) || !dir.is_dir() {
                continue;
            }
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(OsStr::to_str) != Some("jsonl") {
                    continue;
                }
                let canonical_file = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                if !seen_files.insert(canonical_file) {
                    continue;
                }
                if let Some(summary) =
                    parse_pi_session_file(&path, worktree_root, worktree_name, *is_main_worktree)
                {
                    summaries.push(summary);
                }
            }
        }
    }

    summaries.sort_by(|a, b| {
        b.updated_at_ms
            .cmp(&a.updated_at_ms)
            .then_with(|| a.path.cmp(&b.path))
    });
    summaries
}

#[derive(Deserialize)]
struct SessionHeader {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    cwd: Option<PathBuf>,
}

fn parse_pi_session_file(
    path: &Path,
    fallback_cwd: &Path,
    worktree_name: &Option<String>,
    is_main_worktree: bool,
) -> Option<AgentSessionSummary> {
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let updated_at_ms = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_millis() as u64);

    let file = File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    let mut line_buf = Vec::new();

    // Read the first non-empty line for SessionHeader using strict LF splitting.
    let header: SessionHeader = loop {
        line_buf.clear();
        let bytes = reader.read_until(b'\n', &mut line_buf).ok()?;
        if bytes == 0 {
            return None;
        }
        trim_crlf(&mut line_buf);
        if line_buf.is_empty() {
            continue;
        }
        let header: SessionHeader = serde_json::from_slice(&line_buf).ok()?;
        if header.kind != "session" {
            return None;
        }
        break header;
    };

    let id = header
        .id
        .filter(|id| !id.trim().is_empty())
        .or_else(|| {
            path.file_stem()
                .and_then(OsStr::to_str)
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| "unknown".into());
    let cwd = header.cwd.unwrap_or_else(|| fallback_cwd.to_path_buf());

    let mut session_name: Option<String> = None;
    let mut first_user_prompt: Option<String> = None;
    let mut message_count: usize = 0;

    loop {
        line_buf.clear();
        let Ok(bytes) = reader.read_until(b'\n', &mut line_buf) else {
            break;
        };
        if bytes == 0 {
            break;
        }
        trim_crlf(&mut line_buf);
        if line_buf.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_slice::<Value>(&line_buf) else {
            continue;
        };
        match entry.get("type").and_then(Value::as_str) {
            Some("session_info") => {
                session_name = entry
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(ToOwned::to_owned);
            }
            Some("message") => {
                let Some(message) = entry.get("message") else {
                    continue;
                };
                let role = message.get("role").and_then(Value::as_str).unwrap_or("");
                if role != "system" && !role.is_empty() {
                    message_count += 1;
                }
                if first_user_prompt.is_none()
                    && role == "user"
                    && let Some(content) = message.get("content")
                {
                    first_user_prompt = extract_prompt_snippet(content);
                }
            }
            _ => {}
        }
    }

    let title = session_name
        .or(first_user_prompt)
        .unwrap_or_else(|| "Untitled session".into());

    Some(AgentSessionSummary {
        id,
        path: path.to_path_buf(),
        cwd,
        title,
        updated_at_ms,
        message_count,
        worktree_name: worktree_name.clone(),
        is_main_worktree,
    })
}

/// Parses a Pi `.jsonl` session file into both its summary and full normalized transcript items.
#[cfg(feature = "desktop")]
pub(crate) fn parse_pi_session_transcript(
    path: &Path,
    fallback_cwd: &Path,
    worktree_name: &Option<String>,
    is_main_worktree: bool,
) -> Option<(
    AgentSessionSummary,
    Vec<super::protocol::TranscriptItem>,
    u64,
    u64,
)> {
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let size = metadata.len();
    let updated_at_ms = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_millis() as u64);

    let file = File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    let mut line_buf = Vec::new();

    let header: SessionHeader = loop {
        line_buf.clear();
        let bytes = reader.read_until(b'\n', &mut line_buf).ok()?;
        if bytes == 0 {
            return None;
        }
        trim_crlf(&mut line_buf);
        if line_buf.is_empty() {
            continue;
        }
        let header: SessionHeader = serde_json::from_slice(&line_buf).ok()?;
        if header.kind != "session" {
            return None;
        }
        break header;
    };

    let id = header
        .id
        .filter(|id| !id.trim().is_empty())
        .or_else(|| {
            path.file_stem()
                .and_then(OsStr::to_str)
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| "unknown".into());
    let cwd = header.cwd.unwrap_or_else(|| fallback_cwd.to_path_buf());

    let mut session_name: Option<String> = None;
    let mut first_user_prompt: Option<String> = None;
    let mut message_count: usize = 0;
    let mut items = Vec::new();
    let mut seq: u64 = 1;

    loop {
        line_buf.clear();
        let Ok(bytes) = reader.read_until(b'\n', &mut line_buf) else {
            break;
        };
        if bytes == 0 {
            break;
        }
        trim_crlf(&mut line_buf);
        if line_buf.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_slice::<Value>(&line_buf) else {
            continue;
        };
        let entry_ts = parse_pi_timestamp_ms(entry.get("timestamp"));
        match entry.get("type").and_then(Value::as_str) {
            Some("session_info") => {
                session_name = entry
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(ToOwned::to_owned);
            }
            Some("message") => {
                let Some(message) = entry.get("message") else {
                    continue;
                };
                let role = message.get("role").and_then(Value::as_str).unwrap_or("");
                if role != "system" && !role.is_empty() {
                    message_count += 1;
                }
                if first_user_prompt.is_none()
                    && role == "user"
                    && let Some(content) = message.get("content")
                {
                    first_user_prompt = extract_prompt_snippet(content);
                }
                let msg_id = format!("pi-disk-{seq}");
                seq += 1;
                if let Some(item) = super::pi::parse_agent_message(message, &msg_id, false, &cwd) {
                    items.push(item);
                }
            }
            Some("compaction") => {
                let summary = entry
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if !summary.trim().is_empty() {
                    let msg_id = format!("pi-disk-{seq}");
                    seq += 1;
                    items.push(super::protocol::TranscriptItem::CompactionSummary {
                        id: msg_id,
                        summary,
                        tokens_before: entry
                            .get("tokensBefore")
                            .and_then(Value::as_u64)
                            .unwrap_or(0),
                        timestamp_ms: entry_ts,
                    });
                }
            }
            Some("branch_summary") => {
                let summary = entry
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if !summary.trim().is_empty() {
                    let msg_id = format!("pi-disk-{seq}");
                    seq += 1;
                    items.push(super::protocol::TranscriptItem::BranchSummary {
                        id: msg_id,
                        summary,
                        timestamp_ms: entry_ts,
                    });
                }
            }
            _ => {}
        }
    }

    let title = session_name
        .or(first_user_prompt)
        .unwrap_or_else(|| "Untitled session".into());

    let summary = AgentSessionSummary {
        id,
        path: path.to_path_buf(),
        cwd,
        title,
        updated_at_ms,
        message_count,
        worktree_name: worktree_name.clone(),
        is_main_worktree,
    };
    Some((summary, items, updated_at_ms, size))
}

#[cfg(feature = "desktop")]
fn parse_pi_timestamp_ms(val: Option<&Value>) -> Option<u64> {
    let val = val?;
    if let Some(ms) = val.as_u64() {
        return Some(ms);
    }
    val.as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.timestamp_millis().max(0) as u64)
}

/// Incrementally indexes local Pi `.jsonl` sessions into `AgentSessionIndex`.
#[cfg(feature = "desktop")]
pub(crate) fn index_local_pi_sessions(
    index: &super::session_index::AgentSessionIndex,
    profile_id: &str,
    worktree_roots: &[(PathBuf, Option<String>, bool)],
    scan_all_projects: bool,
    env: Option<&HashMap<OsString, OsString>>,
) -> anyhow::Result<usize> {
    let Some(sessions_root) = pi_sessions_root(env) else {
        return Ok(0);
    };
    if !sessions_root.is_dir() {
        return Ok(0);
    }

    let fingerprints = index.load_disk_fingerprints("local", profile_id)?;
    let mut missing_paths: Vec<String> = fingerprints
        .keys()
        .filter(|path| path.extension().and_then(OsStr::to_str) == Some("jsonl") && !path.exists())
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    if !missing_paths.is_empty() {
        missing_paths.sort();
        missing_paths.dedup();
        let _ = index.delete_sessions("local", profile_id, &missing_paths);
    }

    let mut seen_dirs = HashSet::new();
    let mut seen_files = HashSet::new();
    let mut indexed_count = 0usize;

    let mut scan_dir = |dir: &Path,
                        fallback_cwd: &Path,
                        worktree_name: &Option<String>,
                        is_main_worktree: bool| {
        if !seen_dirs.insert(dir.to_path_buf()) || !dir.is_dir() {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(OsStr::to_str) != Some("jsonl") {
                continue;
            }
            let canonical_file = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if !seen_files.insert(canonical_file) {
                continue;
            }
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_millis() as u64);
            let size = meta.len();
            if fingerprints.get(&path).is_some_and(|fp| {
                fp.content_indexed && fp.source_mtime_ms == mtime_ms && fp.source_size == size
            }) {
                continue;
            }
            if let Some((summary, items, mtime, sz)) =
                parse_pi_session_transcript(&path, fallback_cwd, worktree_name, is_main_worktree)
                && index
                    .upsert_transcript(
                        "local",
                        profile_id,
                        &summary,
                        &items,
                        Some(&path),
                        Some(mtime),
                        Some(sz),
                    )
                    .is_ok()
            {
                indexed_count += 1;
            }
        }
    };

    for (worktree_root, worktree_name, is_main_worktree) in worktree_roots {
        let mut candidate_roots = vec![worktree_root.clone()];
        if let Ok(canonical) = fs::canonicalize(worktree_root)
            && canonical != *worktree_root
        {
            candidate_roots.push(canonical);
        }
        for candidate in candidate_roots {
            let dir = sessions_root.join(encode_pi_cwd(&candidate));
            scan_dir(&dir, worktree_root, worktree_name, *is_main_worktree);
        }
    }

    if scan_all_projects && let Ok(entries) = fs::read_dir(&sessions_root) {
        for entry in entries.flatten() {
            let dir = entry.path();
            if dir.is_dir() {
                scan_dir(&dir, Path::new(""), &None, false);
            }
        }
    }

    Ok(indexed_count)
}

fn trim_crlf(buf: &mut Vec<u8>) {
    if buf.ends_with(b"\n") {
        buf.pop();
    }
    if buf.ends_with(b"\r") {
        buf.pop();
    }
}

fn extract_prompt_snippet(content: &Value) -> Option<String> {
    let raw = match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => {
            let mut joined = String::new();
            for block in blocks {
                if block.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(text) = block.get("text").and_then(Value::as_str)
                {
                    if !joined.is_empty() && !text.is_empty() {
                        joined.push(' ');
                    }
                    joined.push_str(text);
                }
            }
            joined
        }
        _ => return None,
    };

    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let mut chars = collapsed.chars();
    let snippet: String = chars.by_ref().take(TITLE_SNIPPET_CHARS).collect();
    if chars.next().is_some() {
        Some(format!("{snippet}..."))
    } else {
        Some(snippet)
    }
}

/// Safely deletes a persisted Pi `.jsonl` session file inside `pi_sessions_root(env)`.
#[cfg(feature = "desktop")]
pub(crate) fn delete_pi_session_file(
    path: &Path,
    env: Option<&HashMap<OsString, OsString>>,
) -> anyhow::Result<()> {
    if path.extension().and_then(OsStr::to_str) != Some("jsonl") {
        anyhow::bail!("Refusing to delete non-session file: {}", path.display());
    }
    let Some(sessions_root) = pi_sessions_root(env) else {
        return Ok(());
    };
    if !sessions_root.is_dir() {
        return Ok(());
    }
    let canonical_root = fs::canonicalize(&sessions_root)?;
    let Some(parent) = path.parent() else {
        anyhow::bail!("Session file has no parent directory: {}", path.display());
    };
    if !parent.exists() {
        return Ok(());
    }
    let canonical_parent = fs::canonicalize(parent)?;
    anyhow::ensure!(
        canonical_parent.starts_with(&canonical_root),
        "Refusing to delete session file outside Pi sessions root: {}",
        path.display()
    );
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Scans repo-local and user-home skill directories for `<skill>/SKILL.md` files.
///
/// Repo-local skills take precedence over user-home skills when names collide.
#[cfg(feature = "desktop")]
#[allow(dead_code)]
pub(crate) fn scan_local_skills(repo_root: &Path) -> Vec<super::protocol::AgentCommandInfo> {
    scan_local_skills_with_home(repo_root, dirs::home_dir().as_deref())
}

#[cfg(feature = "desktop")]
#[allow(dead_code)]
pub(crate) fn scan_local_skills_with_home(
    repo_root: &Path,
    home_dir: Option<&Path>,
) -> Vec<super::protocol::AgentCommandInfo> {
    let mut roots = vec![
        repo_root.join(".agents").join("skills"),
        repo_root.join(".codex").join("skills"),
    ];
    if let Some(home) = home_dir {
        roots.push(home.join(".agents").join("skills"));
        roots.push(home.join(".codex").join("skills"));
    }

    let mut seen_names = HashSet::new();
    let mut skills = Vec::new();

    for root in roots {
        if !root.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        let mut subdirs: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        subdirs.sort();

        for subdir in subdirs {
            let skill_md = subdir.join("SKILL.md");
            if !skill_md.is_file() {
                continue;
            }
            let Ok(content) = fs::read_to_string(&skill_md) else {
                continue;
            };
            let fallback_name = subdir
                .file_name()
                .and_then(OsStr::to_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or("skill");
            let (parsed_name, description) = parse_skill_frontmatter(&content);
            let name = parsed_name
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| fallback_name.to_owned());
            if !seen_names.insert(name.clone()) {
                continue;
            }
            skills.push(super::protocol::AgentCommandInfo {
                name,
                description: description.unwrap_or_default(),
                input_hint: None,
                is_skill: true,
            });
        }
    }

    skills
}

#[cfg(feature = "desktop")]
fn parse_skill_frontmatter(content: &str) -> (Option<String>, Option<String>) {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut lines = content.lines();
    let Some(first) = lines.next() else {
        return (None, None);
    };
    if first.trim() != "---" {
        return (None, None);
    }

    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut active_multiline_key: Option<&str> = None;
    let mut multiline_buf = String::new();

    for raw_line in lines {
        let trimmed = raw_line.trim();
        if trimmed == "---" || trimmed == "..." {
            break;
        }

        if let Some(key) = active_multiline_key {
            if raw_line.starts_with(' ') || raw_line.starts_with('\t') || trimmed.is_empty() {
                if !trimmed.is_empty() {
                    if !multiline_buf.is_empty() {
                        multiline_buf.push(' ');
                    }
                    multiline_buf.push_str(trimmed);
                }
                continue;
            }
            let val = multiline_buf.trim().to_owned();
            if !val.is_empty() {
                match key {
                    "name" => name = Some(val),
                    "description" => description = Some(val),
                    _ => {}
                }
            }
            multiline_buf.clear();
            active_multiline_key = None;
        }

        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, rest)) = raw_line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let val = rest.trim();
        if val == "|" || val == ">" || val == "|-" || val == ">-" || val.is_empty() {
            if matches!(key, "name" | "description") {
                active_multiline_key = Some(key);
                multiline_buf.clear();
            }
            continue;
        }
        let cleaned = strip_yaml_quotes(val);
        if cleaned.is_empty() {
            continue;
        }
        match key {
            "name" => name = Some(cleaned),
            "description" => description = Some(cleaned),
            _ => {}
        }
    }

    if let Some(key) = active_multiline_key {
        let val = multiline_buf.trim().to_owned();
        if !val.is_empty() {
            match key {
                "name" => name = Some(val),
                "description" => description = Some(val),
                _ => {}
            }
        }
    }

    (name, description)
}

#[cfg(feature = "desktop")]
fn strip_yaml_quotes(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].trim().to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[cfg(feature = "desktop")]
#[allow(dead_code)]
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CodexReadOnlySession {
    pub title: Option<String>,
    pub messages: Vec<super::protocol::TranscriptItem>,
    pub usage: Option<super::protocol::AgentUsage>,
}

/// Reads a persisted Codex rollout `.jsonl` file from `$CODEX_HOME/{sessions,archived_sessions}`
/// and converts it into normalized transcript items and usage for read-only viewing.
#[cfg(feature = "desktop")]
#[allow(dead_code)]
pub(crate) fn read_codex_session_rollout(
    session_id: &str,
    env: Option<&HashMap<OsString, OsString>>,
) -> anyhow::Result<Option<CodexReadOnlySession>> {
    let trimmed_id = session_id.trim();
    if trimmed_id.is_empty() {
        return Ok(None);
    }
    let Some(codex_home) = codex_home_dir(env) else {
        return Ok(None);
    };
    let Some(path) = find_codex_rollout_file(&codex_home, trimmed_id) else {
        return Ok(None);
    };
    let parsed = parse_codex_rollout_file(&path)?;
    Ok(Some(CodexReadOnlySession {
        title: parsed.title,
        messages: parsed.messages,
        usage: parsed.usage,
    }))
}

#[cfg(feature = "desktop")]
struct CodexRolloutParsed {
    session_id: Option<String>,
    cwd: Option<PathBuf>,
    title: Option<String>,
    messages: Vec<super::protocol::TranscriptItem>,
    usage: Option<super::protocol::AgentUsage>,
    updated_at_ms: u64,
}

#[cfg(feature = "desktop")]
fn parse_codex_rollout_file(path: &Path) -> anyhow::Result<CodexRolloutParsed> {
    let metadata = fs::metadata(path)?;
    let mtime_ms = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as u64);

    let file = File::open(path)?;
    let mut reader = BufReader::new(file);
    let mut line_buf = Vec::new();

    let mut session_id: Option<String> = None;
    let mut title: Option<String> = None;
    let mut cwd: Option<PathBuf> = None;
    let mut usage: Option<super::protocol::AgentUsage> = None;
    let mut messages: Vec<super::protocol::TranscriptItem> = Vec::new();
    let mut pending_blocks: Vec<super::protocol::AssistantBlock> = Vec::new();
    let mut pending_ts: Option<u64> = None;
    let mut last_ts: Option<u64> = None;
    let mut seq: u64 = 1;

    loop {
        line_buf.clear();
        let bytes = reader.read_until(b'\n', &mut line_buf)?;
        if bytes == 0 {
            break;
        }
        trim_crlf(&mut line_buf);
        if line_buf.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_slice::<Value>(&line_buf) else {
            continue;
        };

        let timestamp_ms = parse_codex_timestamp_ms(entry.get("timestamp"));
        if let Some(ts) = timestamp_ms {
            last_ts = Some(last_ts.map_or(ts, |prev| prev.max(ts)));
        }
        let entry_type = entry.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = entry.get("payload").unwrap_or(&Value::Null);

        match entry_type {
            "session_meta" => {
                if session_id.is_none() {
                    session_id = payload
                        .get("id")
                        .or_else(|| payload.get("session_id"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);
                }
                if cwd.is_none() {
                    cwd = payload
                        .get("cwd")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(PathBuf::from);
                }
                let _git_branch = payload
                    .get("git")
                    .and_then(|g| g.get("branch"))
                    .and_then(Value::as_str);
                if title.is_none() {
                    title = payload
                        .get("title")
                        .or_else(|| payload.get("thread_name"))
                        .or_else(|| payload.get("name"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);
                }
            }
            "response_item" => {
                let payload_type = payload.get("type").and_then(Value::as_str).unwrap_or("");
                match payload_type {
                    "message" => {
                        let role = payload.get("role").and_then(Value::as_str).unwrap_or("");
                        let text = payload
                            .get("content")
                            .map(extract_codex_message_text)
                            .unwrap_or_default();
                        if role == "user" {
                            flush_codex_assistant(
                                &mut messages,
                                &mut pending_blocks,
                                &mut pending_ts,
                                &mut seq,
                            );
                            if !text.is_empty() {
                                messages.push(super::protocol::TranscriptItem::User {
                                    id: alloc_codex_msg_id(&mut seq),
                                    text,
                                    timestamp_ms,
                                });
                            }
                        } else if matches!(role, "assistant" | "agent_message") && !text.is_empty()
                        {
                            if pending_ts.is_none() {
                                pending_ts = timestamp_ms;
                            }
                            if let Some(super::protocol::AssistantBlock::Text { text: existing }) =
                                pending_blocks.last_mut()
                            {
                                if !existing.is_empty() {
                                    existing.push('\n');
                                }
                                existing.push_str(&text);
                            } else {
                                pending_blocks.push(super::protocol::AssistantBlock::Text { text });
                            }
                        }
                    }
                    "reasoning" => {
                        let thinking = extract_codex_reasoning_text(payload);
                        if !thinking.is_empty() {
                            if pending_ts.is_none() {
                                pending_ts = timestamp_ms;
                            }
                            pending_blocks.push(super::protocol::AssistantBlock::Thinking {
                                thinking,
                                redacted: false,
                            });
                        }
                    }
                    "function_call" | "custom_tool_call" => {
                        let call_id = payload
                            .get("call_id")
                            .or_else(|| payload.get("id"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        let name = payload
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("tool")
                            .to_owned();
                        let raw_arg_val = payload.get("arguments").or_else(|| payload.get("input"));
                        let (arguments, arguments_raw) = match raw_arg_val {
                            Some(Value::String(s)) => {
                                let parsed = serde_json::from_str::<Value>(s)
                                    .unwrap_or_else(|_| Value::String(s.clone()));
                                (parsed, s.clone())
                            }
                            Some(v) if !v.is_null() => {
                                (v.clone(), serde_json::to_string(v).unwrap_or_default())
                            }
                            _ => (Value::Null, String::new()),
                        };
                        let repo_paths = cwd
                            .as_deref()
                            .map(|root| super::pi::extract_repo_paths(&arguments, root))
                            .unwrap_or_default();
                        if pending_ts.is_none() {
                            pending_ts = timestamp_ms;
                        }
                        pending_blocks.push(super::protocol::AssistantBlock::ToolCall {
                            id: call_id,
                            name,
                            arguments,
                            arguments_raw,
                            status: super::protocol::ToolCallStatus::Completed,
                            partial_output: None,
                            output: None,
                            is_error: false,
                            duration_ms: None,
                            repo_paths,
                        });
                    }
                    "function_call_output" | "custom_tool_call_output" => {
                        let call_id = payload
                            .get("call_id")
                            .or_else(|| payload.get("id"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if !call_id.is_empty() {
                            let (output_text, is_err) = parse_codex_tool_output(payload);
                            apply_codex_tool_output(
                                &mut pending_blocks,
                                &mut messages,
                                call_id,
                                output_text,
                                is_err,
                            );
                        }
                    }
                    _ => {}
                }
            }
            "event_msg" => {
                let payload_type = payload.get("type").and_then(Value::as_str).unwrap_or("");
                match payload_type {
                    "token_count" => {
                        if let Some(parsed) = parse_codex_token_count(payload) {
                            usage = Some(parsed);
                        }
                    }
                    "context_compacted" => {
                        flush_codex_assistant(
                            &mut messages,
                            &mut pending_blocks,
                            &mut pending_ts,
                            &mut seq,
                        );
                        let summary = payload
                            .get("summary")
                            .or_else(|| payload.get("message"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("Context compacted")
                            .to_owned();
                        messages.push(super::protocol::TranscriptItem::CompactionSummary {
                            id: alloc_codex_msg_id(&mut seq),
                            summary,
                            tokens_before: 0,
                            timestamp_ms,
                        });
                    }
                    "item_completed"
                        if payload
                            .get("item")
                            .and_then(|item| item.get("type"))
                            .and_then(Value::as_str)
                            == Some("contextCompaction") =>
                    {
                        flush_codex_assistant(
                            &mut messages,
                            &mut pending_blocks,
                            &mut pending_ts,
                            &mut seq,
                        );
                        let summary = payload
                            .get("item")
                            .and_then(|item| item.get("summary").or_else(|| item.get("text")))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("Context compacted")
                            .to_owned();
                        messages.push(super::protocol::TranscriptItem::CompactionSummary {
                            id: alloc_codex_msg_id(&mut seq),
                            summary,
                            tokens_before: 0,
                            timestamp_ms,
                        });
                    }
                    "thread_name_updated" => {
                        if let Some(next_title) = payload
                            .get("thread_name")
                            .or_else(|| payload.get("title"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            title = Some(next_title.to_owned());
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    flush_codex_assistant(
        &mut messages,
        &mut pending_blocks,
        &mut pending_ts,
        &mut seq,
    );

    Ok(CodexRolloutParsed {
        session_id,
        cwd,
        title,
        messages,
        usage,
        updated_at_ms: mtime_ms.max(last_ts.unwrap_or(0)),
    })
}

/// Incrementally indexes local Codex rollout `.jsonl` files under `$CODEX_HOME/{sessions,archived_sessions}`.
#[cfg(all(feature = "desktop", test))]
pub(crate) fn index_local_codex_sessions(
    index: &super::session_index::AgentSessionIndex,
    profile_id: &str,
    env: Option<&HashMap<OsString, OsString>>,
) -> anyhow::Result<usize> {
    index_local_codex_sessions_batch(index, profile_id, env, None).map(|(count, _)| count)
}

#[cfg(feature = "desktop")]
pub(crate) fn index_local_codex_sessions_batch(
    index: &super::session_index::AgentSessionIndex,
    profile_id: &str,
    env: Option<&HashMap<OsString, OsString>>,
    max_files: Option<usize>,
) -> anyhow::Result<(usize, bool)> {
    let Some(codex_home) = codex_home_dir(env) else {
        return Ok((0, false));
    };
    let fingerprints = index.load_disk_fingerprints("local", profile_id)?;
    let mut missing_paths: Vec<String> = fingerprints
        .keys()
        .filter(|path| path.extension().and_then(OsStr::to_str) == Some("jsonl") && !path.exists())
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    if !missing_paths.is_empty() {
        missing_paths.sort();
        missing_paths.dedup();
        let _ = index.delete_sessions("local", profile_id, &missing_paths);
    }

    let mut candidates: Vec<(PathBuf, u64, u64)> = Vec::new();
    for subdir in ["sessions", "archived_sessions"] {
        let root = codex_home.join(subdir);
        if !root.is_dir() {
            continue;
        }
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                if path.extension().and_then(OsStr::to_str) != Some("jsonl") {
                    continue;
                }
                let Ok(meta) = fs::metadata(&path) else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                let mtime_ms = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_millis() as u64);
                let size = meta.len();
                if fingerprints.get(&path).is_some_and(|fp| {
                    fp.content_indexed && fp.source_mtime_ms == mtime_ms && fp.source_size == size
                }) {
                    continue;
                }
                candidates.push((path, mtime_ms, size));
            }
        }
    }

    candidates.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let limit = max_files.unwrap_or(usize::MAX);
    let has_more = candidates.len() > limit;
    let mut indexed_count = 0usize;

    for (path, mtime_ms, size) in candidates.into_iter().take(limit) {
        let Ok(parsed) = parse_codex_rollout_file(&path) else {
            continue;
        };
        let sid = parsed
            .session_id
            .unwrap_or_else(|| extract_codex_session_id_from_path(&path));
        if sid.is_empty() {
            continue;
        }
        let title = parsed
            .title
            .or_else(|| super::session_index::fallback_title_from_transcript(&parsed.messages))
            .unwrap_or_else(|| "Untitled session".into());
        let msg_count = parsed
            .messages
            .iter()
            .filter(|item| {
                matches!(
                    item,
                    super::protocol::TranscriptItem::User { .. }
                        | super::protocol::TranscriptItem::Assistant { .. }
                )
            })
            .count();
        let summary = AgentSessionSummary {
            id: sid.clone(),
            path: PathBuf::from(sid),
            cwd: parsed.cwd.unwrap_or_default(),
            title,
            updated_at_ms: parsed.updated_at_ms,
            message_count: msg_count,
            worktree_name: None,
            is_main_worktree: true,
        };
        if index
            .upsert_transcript(
                "local",
                profile_id,
                &summary,
                &parsed.messages,
                Some(&path),
                Some(mtime_ms),
                Some(size),
            )
            .is_ok()
        {
            indexed_count += 1;
        }
    }

    Ok((indexed_count, has_more))
}

#[cfg(feature = "desktop")]
fn extract_codex_session_id_from_path(path: &Path) -> String {
    let stem = path
        .file_stem()
        .and_then(OsStr::to_str)
        .unwrap_or("")
        .trim();
    if stem.is_empty() {
        return String::new();
    }
    // Codex filenames are typically `rollout-<timestamp>-<uuid>.jsonl` (UUID is 36 chars).
    if stem.len() > 37 && stem.as_bytes()[stem.len() - 37] == b'-' {
        let candidate = &stem[stem.len() - 36..];
        if candidate.bytes().filter(|&b| b == b'-').count() == 4 {
            return candidate.to_owned();
        }
    }
    stem.to_owned()
}

#[cfg(feature = "desktop")]
fn codex_home_dir(env: Option<&HashMap<OsString, OsString>>) -> Option<PathBuf> {
    if let Some(codex_home) = env_var("CODEX_HOME", env) {
        return Some(PathBuf::from(codex_home));
    }
    let home = env_var("HOME", env)
        .map(PathBuf::from)
        .or_else(|| {
            #[cfg(windows)]
            {
                env_var("USERPROFILE", env).map(PathBuf::from)
            }
            #[cfg(not(windows))]
            {
                None
            }
        })
        .or_else(dirs::home_dir)?;
    Some(home.join(".codex"))
}

#[cfg(feature = "desktop")]
fn find_codex_rollout_file(codex_home: &Path, session_id: &str) -> Option<PathBuf> {
    let exact_name = format!("{session_id}.jsonl");
    let suffix = format!("-{session_id}.jsonl");
    for subdir in ["sessions", "archived_sessions"] {
        let root = codex_home.join(subdir);
        if !root.is_dir() {
            continue;
        }
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            paths.sort();
            for path in paths {
                if path.is_dir() {
                    stack.push(path);
                } else if path.is_file()
                    && let Some(name) = path.file_name().and_then(OsStr::to_str)
                    && (name == exact_name || name.ends_with(&suffix))
                {
                    return Some(path);
                }
            }
        }
    }
    None
}

#[cfg(feature = "desktop")]
fn alloc_codex_msg_id(seq: &mut u64) -> String {
    let id = format!("codex-msg-{}", *seq);
    *seq += 1;
    id
}

#[cfg(feature = "desktop")]
fn parse_codex_timestamp_ms(val: Option<&Value>) -> Option<u64> {
    let val = val?;
    if let Some(ms) = val.as_u64() {
        return Some(ms);
    }
    val.as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.timestamp_millis().max(0) as u64)
}

#[cfg(feature = "desktop")]
fn flush_codex_assistant(
    messages: &mut Vec<super::protocol::TranscriptItem>,
    pending_blocks: &mut Vec<super::protocol::AssistantBlock>,
    pending_ts: &mut Option<u64>,
    seq: &mut u64,
) {
    if pending_blocks.is_empty() {
        *pending_ts = None;
        return;
    }
    let blocks = std::mem::take(pending_blocks);
    let timestamp_ms = pending_ts.take();
    messages.push(super::protocol::TranscriptItem::Assistant {
        id: alloc_codex_msg_id(seq),
        blocks,
        model: None,
        provider: None,
        usage: None,
        stop_reason: None,
        error_message: None,
        streaming: false,
        timestamp_ms,
        duration_ms: None,
    });
}

#[cfg(feature = "desktop")]
fn extract_codex_message_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                if let Some(s) = item.as_str() {
                    return (!s.is_empty()).then(|| s.to_owned());
                }
                let kind = item.get("type").and_then(Value::as_str);
                if matches!(kind, None | Some("input_text" | "output_text" | "text")) {
                    item.get("text")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

#[cfg(feature = "desktop")]
fn extract_codex_reasoning_text(payload: &Value) -> String {
    if let Some(summary) = payload.get("summary").and_then(Value::as_array) {
        let parts: Vec<String> = summary
            .iter()
            .filter_map(|item| {
                item.as_str()
                    .or_else(|| item.get("text").and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
            })
            .collect();
        if !parts.is_empty() {
            return parts.join("\n");
        }
    }
    payload
        .get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_owned()
}

#[cfg(feature = "desktop")]
fn parse_codex_tool_output(payload: &Value) -> (Option<String>, bool) {
    let mut is_error = payload.get("is_error").and_then(Value::as_bool) == Some(true)
        || matches!(
            payload.get("status").and_then(Value::as_str),
            Some("error" | "failed")
        )
        || payload
            .get("metadata")
            .and_then(|m| m.get("exit_code"))
            .and_then(Value::as_i64)
            .is_some_and(|code| code != 0);

    let Some(output_val) = payload.get("output") else {
        return (None, is_error);
    };
    let text = match output_val {
        Value::Null => None,
        Value::String(s) => {
            if s.trim_start().starts_with('{')
                && let Ok(parsed) = serde_json::from_str::<Value>(s)
                && let Some(obj) = parsed.as_object()
            {
                if obj
                    .get("metadata")
                    .and_then(|m| m.get("exit_code"))
                    .and_then(Value::as_i64)
                    .is_some_and(|code| code != 0)
                    || obj
                        .get("exit_code")
                        .and_then(Value::as_i64)
                        .is_some_and(|code| code != 0)
                    || obj.get("error").is_some_and(|e| !e.is_null())
                {
                    is_error = true;
                }
                obj.get("output")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
                    .or_else(|| Some(s.clone()))
            } else {
                if let Some(rest) = s.trim_start().strip_prefix("Exit code:")
                    && let Some(code_str) = rest.split_whitespace().next()
                    && let Ok(code) = code_str.parse::<i64>()
                    && code != 0
                {
                    is_error = true;
                }
                (!s.is_empty()).then(|| s.clone())
            }
        }
        Value::Array(_) => {
            let joined = extract_codex_message_text(output_val);
            (!joined.is_empty()).then_some(joined)
        }
        Value::Object(obj) => {
            if obj
                .get("metadata")
                .and_then(|m| m.get("exit_code"))
                .and_then(Value::as_i64)
                .is_some_and(|code| code != 0)
                || obj
                    .get("exit_code")
                    .and_then(Value::as_i64)
                    .is_some_and(|code| code != 0)
                || obj.get("error").is_some_and(|e| !e.is_null())
            {
                is_error = true;
            }
            obj.get("output")
                .or_else(|| obj.get("text"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .or_else(|| serde_json::to_string_pretty(output_val).ok())
        }
        other => Some(other.to_string()),
    };

    (text, is_error)
}

#[cfg(feature = "desktop")]
fn apply_codex_tool_output(
    pending_blocks: &mut [super::protocol::AssistantBlock],
    messages: &mut [super::protocol::TranscriptItem],
    call_id: &str,
    output_text: Option<String>,
    is_err: bool,
) {
    let apply = |blocks: &mut [super::protocol::AssistantBlock]| -> bool {
        for block in blocks.iter_mut().rev() {
            if let super::protocol::AssistantBlock::ToolCall {
                id,
                status,
                output,
                is_error,
                ..
            } = block
                && id == call_id
            {
                *output = output_text.clone();
                *is_error = is_err;
                *status = if is_err {
                    super::protocol::ToolCallStatus::Error
                } else {
                    super::protocol::ToolCallStatus::Completed
                };
                return true;
            }
        }
        false
    };

    if apply(pending_blocks) {
        return;
    }
    for msg in messages.iter_mut().rev() {
        if let super::protocol::TranscriptItem::Assistant { blocks, .. } = msg
            && apply(blocks)
        {
            return;
        }
    }
}

#[cfg(feature = "desktop")]
fn parse_codex_token_count(payload: &Value) -> Option<super::protocol::AgentUsage> {
    let info = payload.get("info")?;
    let total = info.get("total_token_usage")?;
    let input = total
        .get("input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output = total
        .get("output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_read = total
        .get("cached_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total_tokens = total
        .get("total_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(input + output);
    let context_window = info
        .get("model_context_window")
        .and_then(Value::as_u64)
        .filter(|w| *w > 0);
    let context_tokens = info
        .get("last_token_usage")
        .and_then(|u| u.get("total_tokens").or_else(|| u.get("input_tokens")))
        .and_then(Value::as_u64)
        .or_else(|| (total_tokens > 0).then_some(total_tokens));
    let context_percent = match (context_tokens, context_window) {
        (Some(c), Some(w)) if w > 0 => Some((c as f64 / w as f64) * 100.0),
        _ => None,
    };

    Some(super::protocol::AgentUsage {
        input,
        output,
        thought_tokens: 0,
        cache_read,
        cache_write: 0,
        total_tokens,
        cost_total: 0.0,
        context_tokens,
        context_window,
        context_percent,
    })
}

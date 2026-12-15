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
    let candidate = Path::new(command);
    let has_separator = command.contains(['/', '\\']) || candidate.components().count() > 1;
    if has_separator {
        return is_executable_file(candidate).then(|| candidate.to_path_buf());
    }

    let path_var = profile_env
        .get("PATH")
        .map(OsString::from)
        .or_else(|| env_var("PATH", env))?;

    for directory in std::env::split_paths(&path_var) {
        if directory.as_os_str().is_empty() {
            continue;
        }
        let joined = directory.join(command);
        if is_executable_file(&joined) {
            return Some(joined);
        }
        #[cfg(windows)]
        if candidate.extension().is_none() {
            let pathext = profile_env
                .get("PATHEXT")
                .map(OsString::from)
                .or_else(|| env_var("PATHEXT", env))
                .unwrap_or_else(|| OsString::from(".EXE;.CMD;.BAT;.COM"));
            for ext in pathext.to_string_lossy().split(';') {
                let ext = ext.trim();
                if ext.is_empty() {
                    continue;
                }
                let with_ext = directory.join(format!("{command}{ext}"));
                if is_executable_file(&with_ext) {
                    return Some(with_ext);
                }
            }
        }
    }

    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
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

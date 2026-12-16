use std::{
    collections::{BTreeMap, HashMap},
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[cfg(unix)]
use std::{
    io::{Read as _, Seek as _},
    os::unix::process::CommandExt as _,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

#[cfg(all(feature = "desktop", unix))]
use std::sync::{Arc, Condvar, Mutex, OnceLock};

pub(crate) type Environment = HashMap<OsString, OsString>;

#[cfg(all(feature = "desktop", unix))]
enum ShellEnvSlot {
    Pending,
    Ready(Option<Arc<Environment>>),
}

#[cfg(all(feature = "desktop", unix))]
static SHELL_ENV: OnceLock<Arc<(Mutex<ShellEnvSlot>, Condvar)>> = OnceLock::new();

pub(crate) fn background(program: impl AsRef<OsStr>) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut command = Command::new(program);
        command.creation_flags(CREATE_NO_WINDOW);
        command
    }
    #[cfg(not(windows))]
    Command::new(program)
}

#[cfg(unix)]
pub(crate) fn user_shell() -> OsString {
    use std::{ffi::CStr, mem::MaybeUninit, os::unix::ffi::OsStrExt as _, ptr};

    if let Some(shell) = std::env::var_os("SHELL").filter(|value| !value.is_empty()) {
        return shell;
    }
    // getpwuid_r writes only to this thread's buffers.
    let mut account = MaybeUninit::uninit();
    let mut result = ptr::null_mut();
    let mut buffer = vec![0; 16 * 1024];
    unsafe {
        if libc::getpwuid_r(
            libc::getuid(),
            account.as_mut_ptr(),
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut result,
        ) == 0
            && !result.is_null()
            && !(*result).pw_shell.is_null()
        {
            let shell = CStr::from_ptr((*result).pw_shell).to_bytes();
            if !shell.is_empty() {
                return OsStr::from_bytes(shell).to_owned();
            }
        }
    }
    "/bin/sh".into()
}

#[cfg(unix)]
pub(crate) fn login_shell(shell: &OsStr, directory: &Path, flags: &str) -> Command {
    let mut command = Command::new(shell);
    command
        .args([flags, r"printf '\0stroll-env\0'; exec env -0"])
        .current_dir(directory)
        .stdin(std::process::Stdio::null());
    command
}

#[cfg(unix)]
pub(crate) fn parse_login_environment(output: &[u8]) -> anyhow::Result<Environment> {
    use anyhow::{Context as _, ensure};
    use std::os::unix::ffi::OsStrExt as _;

    // Startup files can write to stdout before the environment is printed.
    let marker = b"\0stroll-env\0";
    let start = output
        .windows(marker.len())
        .position(|part| part == marker)
        .context("The login shell did not return environment variables")?
        + marker.len();
    let mut environment = HashMap::new();
    for entry in output[start..].split(|&byte| byte == 0) {
        if let Some(separator) = entry.iter().position(|&byte| byte == b'=') {
            environment.insert(
                OsStr::from_bytes(&entry[..separator]).to_owned(),
                OsStr::from_bytes(&entry[separator + 1..]).to_owned(),
            );
        }
    }
    ensure!(
        environment.contains_key(OsStr::new("PATH")),
        "The login shell did not provide PATH"
    );
    Ok(environment)
}

#[cfg(unix)]
#[allow(dead_code)]
pub(crate) fn probe_shell_environment(
    shell: &OsStr,
    directory: &Path,
    flags: &str,
    timeout: Duration,
    stopping: Option<&AtomicBool>,
) -> Option<Environment> {
    let mut output = tempfile::tempfile().ok()?;
    let mut child = login_shell(shell, directory, flags)
        .stdout(output.try_clone().ok()?)
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return None,
            Ok(None)
                if stopping.is_none_or(|flag| !flag.load(Ordering::Relaxed))
                    && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(10));
            }
            _ => {
                // The probe owns its process group, including startup commands it spawns.
                unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
                _ = child.wait();
                return None;
            }
        }
    }
    output.rewind().ok()?;
    let mut bytes = Vec::new();
    output.take(1024 * 1024).read_to_end(&mut bytes).ok()?;
    let mut environment = parse_login_environment(&bytes).ok()?;
    for name in ["PWD", "OLDPWD", "SHLVL", "_", "TERM"] {
        environment.remove(OsStr::new(name));
    }
    Some(environment)
}

#[cfg(all(feature = "desktop", unix))]
fn skip_shell_environment() -> bool {
    std::env::var_os("STROLL_SKIP_SHELL_ENV").is_some_and(|value| {
        let text = value.to_string_lossy();
        let trimmed = text.trim();
        !trimmed.is_empty() && trimmed != "0" && !trimmed.eq_ignore_ascii_case("false")
    })
}

#[cfg(all(feature = "desktop", unix))]
fn resolve_desktop_shell_environment() -> Option<Environment> {
    let shell = user_shell();
    let dir = dirs::home_dir()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("/"));
    let mut env = probe_shell_environment(&shell, &dir, "-ilc", Duration::from_secs(5), None)
        .or_else(|| probe_shell_environment(&shell, &dir, "-lc", Duration::from_secs(3), None))?;
    // Explicit STROLL_* overrides passed to the desktop launcher must remain authoritative.
    for (key, value) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("STROLL_") {
            env.insert(key, value);
        }
    }
    Some(env)
}

/// Starts asynchronous background resolution of the user's interactive login shell environment.
///
/// Safe to call multiple times; only the first call spawns the probe thread.
#[cfg(feature = "desktop")]
pub fn warm_shell_environment() {
    #[cfg(unix)]
    {
        static WARM_ONCE: std::sync::Once = std::sync::Once::new();
        WARM_ONCE.call_once(|| {
            if skip_shell_environment() {
                let slot = Arc::new((Mutex::new(ShellEnvSlot::Ready(None)), Condvar::new()));
                _ = SHELL_ENV.set(slot);
                return;
            }
            let slot = Arc::new((Mutex::new(ShellEnvSlot::Pending), Condvar::new()));
            _ = SHELL_ENV.set(slot.clone());
            let thread_slot = slot.clone();
            if thread::Builder::new()
                .name("stroll-shell-env".into())
                .spawn(move || {
                    let resolved = resolve_desktop_shell_environment().map(Arc::new);
                    let (lock, condvar) = &*thread_slot;
                    let mut guard = lock.lock().unwrap();
                    *guard = ShellEnvSlot::Ready(resolved);
                    condvar.notify_all();
                })
                .is_err()
            {
                let (lock, condvar) = &*slot;
                let mut guard = lock.lock().unwrap();
                *guard = ShellEnvSlot::Ready(None);
                condvar.notify_all();
            }
        });
    }
}

/// Returns the cached shell environment once ready, waiting if warming is in progress.
///
/// Returns `None` immediately when `warm_shell_environment()` was never called (e.g. in tests).
#[cfg(feature = "desktop")]
pub(crate) fn shell_environment() -> Option<std::sync::Arc<Environment>> {
    #[cfg(unix)]
    {
        let slot = SHELL_ENV.get()?;
        let (lock, condvar) = &**slot;
        let mut guard = lock.lock().unwrap();
        while matches!(&*guard, ShellEnvSlot::Pending) {
            guard = condvar.wait(guard).unwrap();
        }
        match &*guard {
            ShellEnvSlot::Ready(env) => env.clone(),
            ShellEnvSlot::Pending => unreachable!(),
        }
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Non-blocking snapshot of the cached shell environment for UI-thread callers.
#[cfg(feature = "desktop")]
pub(crate) fn try_shell_environment() -> Option<std::sync::Arc<Environment>> {
    #[cfg(unix)]
    {
        let slot = SHELL_ENV.get()?;
        let (lock, _) = &**slot;
        let guard = lock.lock().ok()?;
        match &*guard {
            ShellEnvSlot::Ready(env) => env.clone(),
            ShellEnvSlot::Pending => None,
        }
    }
    #[cfg(not(unix))]
    {
        None
    }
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

fn env_var(name: &str, env: Option<&Environment>) -> Option<OsString> {
    let value = match env {
        Some(env) => env.get(OsStr::new(name)).cloned(),
        None => std::env::var_os(name),
    };
    value.filter(|value| !value.is_empty())
}

fn resolve_executable_with_path(
    program: &OsStr,
    path_override: Option<&OsStr>,
    env: Option<&Environment>,
) -> Option<PathBuf> {
    let candidate = Path::new(program);
    let lossy = program.to_string_lossy();
    let has_separator = lossy.contains(['/', '\\']) || candidate.components().count() > 1;
    if has_separator {
        return is_executable_file(candidate).then(|| candidate.to_path_buf());
    }

    let path_var = path_override
        .filter(|path| !path.is_empty())
        .map(OsStr::to_os_string)
        .or_else(|| env_var("PATH", env))?;

    for directory in std::env::split_paths(&path_var) {
        if directory.as_os_str().is_empty() {
            continue;
        }
        let joined = directory.join(program);
        if is_executable_file(&joined) {
            return Some(joined);
        }
        #[cfg(windows)]
        if candidate.extension().is_none() {
            let pathext =
                env_var("PATHEXT", env).unwrap_or_else(|| OsString::from(".EXE;.CMD;.BAT;.COM"));
            for ext in pathext.to_string_lossy().split(';') {
                let ext = ext.trim();
                if ext.is_empty() {
                    continue;
                }
                let with_ext = directory.join(format!("{}{ext}", program.to_string_lossy()));
                if is_executable_file(&with_ext) {
                    return Some(with_ext);
                }
            }
        }
    }

    None
}

/// Resolves an executable from an explicit path or `PATH` in `extra_env` / `env` / process env.
pub(crate) fn resolve_executable_in_env(
    program: &OsStr,
    env: Option<&Environment>,
    extra_env: Option<&BTreeMap<String, String>>,
) -> Option<PathBuf> {
    let extra_path = extra_env.and_then(|map| map.get("PATH")).map(OsStr::new);
    #[cfg(windows)]
    if let Some(extra) = extra_env
        && let Some(extra_pathext) = extra.get("PATHEXT").filter(|v| !v.is_empty())
    {
        let mut merged = env.cloned().unwrap_or_default();
        merged.insert(OsString::from("PATHEXT"), OsString::from(extra_pathext));
        return resolve_executable_with_path(program, extra_path, Some(&merged));
    }
    resolve_executable_with_path(program, extra_path, env)
}

/// Applies `environment` and `extra_env` to `command`, resolving bare executables against `PATH`
/// and preserving existing arguments, working directory, and explicit per-command env overrides.
pub(crate) fn apply_environment(
    command: Command,
    environment: Option<&Environment>,
    extra_env: Option<&BTreeMap<String, String>>,
) -> Command {
    if environment.is_none() && extra_env.is_none_or(BTreeMap::is_empty) {
        return command;
    }

    let existing_envs: Vec<(OsString, Option<OsString>)> = command
        .get_envs()
        .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
        .collect();

    let cmd_path_override = existing_envs
        .iter()
        .rev()
        .find(|(k, _)| k.as_os_str() == OsStr::new("PATH"))
        .and_then(|(_, v)| v.as_deref());
    let extra_path = extra_env.and_then(|map| map.get("PATH")).map(OsStr::new);
    let effective_path = extra_path.or(cmd_path_override);

    let resolved_program =
        resolve_executable_with_path(command.get_program(), effective_path, environment)
            .unwrap_or_else(|| PathBuf::from(command.get_program()));

    let mut rebuilt = background(&resolved_program);
    rebuilt.args(command.get_args());
    if let Some(dir) = command.get_current_dir() {
        rebuilt.current_dir(dir);
    }
    if let Some(environment) = environment {
        rebuilt.env_clear().envs(environment);
    }
    for (key, value) in existing_envs {
        match value {
            Some(value) => {
                rebuilt.env(key, value);
            }
            None => {
                rebuilt.env_remove(key);
            }
        }
    }
    if let Some(extra_env) = extra_env {
        rebuilt.envs(extra_env);
    }
    rebuilt
}

/// Creates a background `Command` running with the desktop shell environment when available.
#[allow(dead_code)]
pub(crate) fn background_in_shell(program: impl AsRef<OsStr>) -> Command {
    #[cfg(feature = "desktop")]
    {
        let env = shell_environment();
        apply_environment(background(program), env.as_deref(), None)
    }
    #[cfg(not(feature = "desktop"))]
    {
        background(program)
    }
}

/// Creates a background `Command` with explicit `env` and `extra_env` applied.
#[allow(dead_code)]
pub(crate) fn background_with_env(
    program: impl AsRef<OsStr>,
    env: Option<&Environment>,
    extra_env: Option<&BTreeMap<String, String>>,
) -> Command {
    apply_environment(background(program), env, extra_env)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn probe_shell_environment_parses_env_and_strips_transient_vars() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("mock-shell.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\necho 'banner before marker'\nexport PATH=\"/mock/bin:/usr/bin\"\nexport CUSTOM_SHELL_VAR=\"hello\"\nexport TERM=\"vt100\"\nprintf '\\0stroll-env\\0'\nexec env -0\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let env = probe_shell_environment(
            script.as_os_str(),
            dir.path(),
            "-ilc",
            Duration::from_secs(2),
            None,
        )
        .expect("probe should succeed");

        assert_eq!(
            env.get(OsStr::new("PATH")).map(|v| v.as_os_str()),
            Some(OsStr::new("/mock/bin:/usr/bin"))
        );
        assert_eq!(
            env.get(OsStr::new("CUSTOM_SHELL_VAR"))
                .map(|v| v.as_os_str()),
            Some(OsStr::new("hello"))
        );
        for transient in ["PWD", "OLDPWD", "SHLVL", "_", "TERM"] {
            assert!(
                !env.contains_key(OsStr::new(transient)),
                "transient variable {transient} should be stripped"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn probe_shell_environment_kills_timed_out_shell() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("slow-shell.sh");
        std::fs::write(&script, "#!/bin/sh\nsleep 10\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let start = Instant::now();
        let env = probe_shell_environment(
            script.as_os_str(),
            dir.path(),
            "-ilc",
            Duration::from_millis(80),
            None,
        );
        assert!(env.is_none());
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[cfg(unix)]
    #[test]
    fn apply_environment_resolves_executable_and_preserves_overrides() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let shell_bin = dir.path().join("shell-bin");
        let extra_bin = dir.path().join("extra-bin");
        std::fs::create_dir_all(&shell_bin).unwrap();
        std::fs::create_dir_all(&extra_bin).unwrap();

        let tool_in_shell = shell_bin.join("my-tool");
        let tool_in_extra = extra_bin.join("my-tool");
        std::fs::write(&tool_in_shell, "#!/bin/sh\n").unwrap();
        std::fs::write(&tool_in_extra, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&tool_in_shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&tool_in_extra, std::fs::Permissions::from_mode(0o755)).unwrap();

        let env = Environment::from([
            (OsString::from("PATH"), shell_bin.as_os_str().to_os_string()),
            (OsString::from("FOO"), OsString::from("from-shell")),
            (OsString::from("REMOVE_ME"), OsString::from("1")),
        ]);

        let mut cmd = Command::new("my-tool");
        cmd.arg("--flag")
            .current_dir(dir.path())
            .env("FOO", "from-cmd")
            .env_remove("REMOVE_ME");

        let applied = apply_environment(cmd, Some(&env), None);
        assert_eq!(applied.get_program(), tool_in_shell.as_os_str());
        assert_eq!(
            applied.get_args().collect::<Vec<_>>(),
            vec![OsStr::new("--flag")]
        );
        assert_eq!(applied.get_current_dir(), Some(dir.path()));
        let applied_envs: HashMap<_, _> = applied
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_os_string(), v?.to_os_string())))
            .collect();
        assert_eq!(
            applied_envs.get(OsStr::new("FOO")),
            Some(&OsString::from("from-cmd"))
        );
        assert!(!applied_envs.contains_key(OsStr::new("REMOVE_ME")));

        let extra = BTreeMap::from([
            ("PATH".to_owned(), extra_bin.to_string_lossy().into_owned()),
            ("FOO".to_owned(), "from-extra".to_owned()),
        ]);
        let applied_extra = apply_environment(Command::new("my-tool"), Some(&env), Some(&extra));
        assert_eq!(applied_extra.get_program(), tool_in_extra.as_os_str());
        let extra_envs: HashMap<_, _> = applied_extra
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_os_string(), v?.to_os_string())))
            .collect();
        assert_eq!(
            extra_envs.get(OsStr::new("FOO")),
            Some(&OsString::from("from-extra"))
        );
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn shell_environment_is_none_when_unwarmed() {
        if SHELL_ENV.get().is_none() {
            assert!(shell_environment().is_none());
            assert!(try_shell_environment().is_none());
        }
    }
}

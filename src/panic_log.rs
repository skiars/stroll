use std::{
    any::Any,
    backtrace::Backtrace,
    fs::{self, OpenOptions},
    io::Write as _,
    panic::{self, AssertUnwindSafe, PanicHookInfo},
    path::{Path, PathBuf},
    sync::Mutex,
    time::SystemTime,
};

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt as _;

use crate::repository::Store;

const PANIC_LOG_FILE: &str = "panic.log";
const MAX_LOG_BYTES: u64 = 1024 * 1024;

static LOG_LOCK: Mutex<()> = Mutex::new(());

/// Returns the default persistent panic log path under the Stroll state directory.
pub fn default_log_path() -> Option<PathBuf> {
    Store::default_root()
        .ok()
        .map(|root| root.join(PANIC_LOG_FILE))
}

/// Installs a process-wide panic hook that appends crash details and backtraces to `panic.log`.
pub fn install() {
    let Some(path) = default_log_path() else {
        return;
    };
    let prev_hook = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        let _ = panic::catch_unwind(AssertUnwindSafe(|| {
            let report = format_panic_report(info, &Backtrace::force_capture());
            if append_entry_with_limit(&path, &report, MAX_LOG_BYTES).is_ok() {
                eprintln!("stroll: panic log written to {}", path.display());
            }
        }));
        prev_hook(info);
    }));
}

fn payload_message(payload: &(dyn Any + Send)) -> &str {
    if let Some(s) = payload.downcast_ref::<&str>() {
        s
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.as_str()
    } else {
        "<non-string panic payload>"
    }
}

fn format_panic_report(info: &PanicHookInfo<'_>, backtrace: &Backtrace) -> String {
    let timestamp = chrono::DateTime::<chrono::Local>::from(SystemTime::now())
        .format("%Y-%m-%dT%H:%M:%S%.3f%:z")
        .to_string();
    let current = std::thread::current();
    let thread_name = current.name().unwrap_or("<unnamed>");
    let thread_id = format!("{:?}", current.id());
    let location = info
        .location()
        .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()))
        .unwrap_or_else(|| "<unknown>".to_owned());
    let message = payload_message(info.payload());

    format_report_fields(
        &timestamp,
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::process::id(),
        thread_name,
        &thread_id,
        &location,
        message,
        backtrace,
    )
}

#[allow(clippy::too_many_arguments)]
fn format_report_fields(
    timestamp: &str,
    version: &str,
    os: &str,
    arch: &str,
    pid: u32,
    thread_name: &str,
    thread_id: &str,
    location: &str,
    message: &str,
    backtrace: &Backtrace,
) -> String {
    format!(
        "=== PANIC {timestamp} ===\n\
         version: {version} ({os}/{arch}) pid={pid}\n\
         thread: {thread_name} ({thread_id})\n\
         location: {location}\n\
         message: {message}\n\
         backtrace:\n\
         {backtrace}\n\n"
    )
}

fn rotated_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".1");
    PathBuf::from(os)
}

fn append_entry_with_limit(path: &Path, entry: &str, max_bytes: u64) -> std::io::Result<()> {
    let _guard = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if let Ok(meta) = fs::metadata(path)
        && meta.len() >= max_bytes
    {
        let backup = rotated_path(path);
        let _ = fs::remove_file(&backup);
        let _ = fs::rename(path, &backup);
    }

    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(path)?;
    file.write_all(entry.as_bytes())?;
    file.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_panic_report_with_metadata_and_backtrace() {
        let bt = Backtrace::force_capture();
        let report = format_report_fields(
            "2026-12-14T16:45:00.123+08:00",
            "0.1.0",
            "linux",
            "x86_64",
            4242,
            "main",
            "ThreadId(1)",
            "src/example.rs:10:5",
            "byte index 1 is not a char boundary",
            &bt,
        );
        assert!(report.contains("=== PANIC 2026-12-14T16:45:00.123+08:00 ==="));
        assert!(report.contains("version: 0.1.0 (linux/x86_64) pid=4242"));
        assert!(report.contains("thread: main (ThreadId(1))"));
        assert!(report.contains("location: src/example.rs:10:5"));
        assert!(report.contains("message: byte index 1 is not a char boundary"));
        assert!(report.contains("backtrace:\n"));
    }

    #[test]
    fn append_entry_creates_private_file_and_rotates_past_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("panic.log");

        append_entry_with_limit(&path, "first-panic-entry\n", 32).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "first-panic-entry\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Still under 32 bytes (18 < 32), so second append stays in panic.log.
        append_entry_with_limit(&path, "second-panic-entry\n", 32).unwrap();
        let active = fs::read_to_string(&path).unwrap();
        assert!(active.contains("first-panic-entry"));
        assert!(active.contains("second-panic-entry"));
        assert!(!rotated_path(&path).exists());

        // Now >= 32 bytes, so third append rotates current log to panic.log.1.
        append_entry_with_limit(&path, "third-panic-entry\n", 32).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "third-panic-entry\n");
        let rotated = fs::read_to_string(rotated_path(&path)).unwrap();
        assert!(rotated.contains("first-panic-entry"));
        assert!(rotated.contains("second-panic-entry"));
    }
}

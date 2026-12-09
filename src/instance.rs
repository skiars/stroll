use std::{
    env,
    ffi::OsString,
    io::{self, BufRead as _, BufReader},
    path::{Component, Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::{locale::text, session::WorkspaceView};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchRequest {
    pub view: Option<WorkspaceView>,
    pub new_window: bool,
    pub reuse_window: bool,
    pub standalone: bool,
    pub wait: bool,
    pub ssh: Option<(String, String)>,
    pub paths: Vec<PathBuf>,
    pub repo_file: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliCommand {
    Help,
    Launch(LaunchRequest),
}

pub enum PrimaryOrForwarded {
    Primary(InstanceServer),
    Forwarded,
}

#[derive(Clone)]
pub struct WaitToken {
    _release: Arc<WaitRelease>,
}

struct WaitRelease(Option<std::sync::mpsc::Sender<()>>);

impl Drop for WaitRelease {
    fn drop(&mut self) {
        self.0.take();
    }
}

pub struct IncomingLaunch {
    pub request: LaunchRequest,
    ack: Option<std::sync::mpsc::Sender<Result<(), String>>>,
    wait: Option<WaitToken>,
}

impl IncomingLaunch {
    pub fn respond(mut self, result: Result<(), String>) -> Option<WaitToken> {
        let wait = if result.is_ok() {
            self.wait.take()
        } else {
            None
        };
        if let Some(ack) = self.ack.take() {
            let _ = ack.send(result);
        }
        wait
    }
}

pub struct InstanceServer {
    receiver: async_channel::Receiver<IncomingLaunch>,
    #[cfg(unix)]
    guard: Option<unix_ipc::ServerGuard>,
    #[cfg(windows)]
    guard: Option<windows_ipc::ServerGuard>,
}

impl InstanceServer {
    pub fn receiver(&self) -> &async_channel::Receiver<IncomingLaunch> {
        &self.receiver
    }

    pub fn shutdown(&mut self) {
        self.guard.take();
    }
}

impl Drop for InstanceServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Serialize, Deserialize)]
struct IpcAck {
    ok: bool,
    error: Option<String>,
}

pub fn parse_cli_args(args: impl IntoIterator<Item = OsString>, cwd: &Path) -> Result<CliCommand> {
    let mut args = args.into_iter().peekable();
    let mut view = None;
    let mut new_window = false;
    let mut reuse_window = false;
    let mut standalone = false;
    let mut wait = false;
    let mut ssh: Option<(String, String)> = None;
    let mut positional: Vec<OsString> = Vec::new();
    let mut after_double_dash = false;

    while let Some(arg) = args.next() {
        if !after_double_dash && let Some(flag) = arg.to_str() {
            match flag {
                "--help" | "-h" => return Ok(CliCommand::Help),
                "--docs" => {
                    view = Some(WorkspaceView::Docs);
                    continue;
                }
                "--git" => {
                    view = Some(WorkspaceView::Git);
                    continue;
                }
                "-n" | "--new-window" => {
                    new_window = true;
                    reuse_window = false;
                    continue;
                }
                "-r" | "--reuse-window" => {
                    reuse_window = true;
                    new_window = false;
                    continue;
                }
                "--standalone" => {
                    standalone = true;
                    continue;
                }
                "-w" | "--wait" => {
                    wait = true;
                    continue;
                }
                "--ssh" => {
                    ensure!(ssh.is_none(), text("cli.usage"));
                    let host = args
                        .next()
                        .ok_or_else(|| anyhow::anyhow!(text("cli.ssh_host_required")))?;
                    let host = host
                        .to_str()
                        .filter(|value| !value.is_empty())
                        .ok_or_else(|| anyhow::anyhow!(text("cli.ssh_host_required")))?
                        .to_owned();
                    let path = args
                        .next()
                        .ok_or_else(|| anyhow::anyhow!(text("cli.ssh_path_required")))?;
                    let path = path
                        .to_str()
                        .filter(|path| path.starts_with('/'))
                        .ok_or_else(|| anyhow::anyhow!(text("cli.ssh_path_required")))?
                        .to_owned();
                    ssh = Some((host, path));
                    continue;
                }
                "--" => {
                    after_double_dash = true;
                    continue;
                }
                other if other.starts_with('-') && other != "-" => {
                    bail!(text("cli.usage"));
                }
                _ => {}
            }
        }
        positional.push(arg);
    }

    if ssh.is_some() {
        ensure!(!standalone && positional.len() <= 1, text("cli.usage"));
        return Ok(CliCommand::Launch(LaunchRequest {
            view,
            new_window,
            reuse_window,
            standalone: false,
            wait,
            ssh,
            paths: Vec::new(),
            repo_file: positional.into_iter().next().map(PathBuf::from),
        }));
    }

    if positional.len() == 2 && !standalone {
        let first_str = positional[0].to_string_lossy();
        if first_str.starts_with("ssh://") {
            return Ok(CliCommand::Launch(LaunchRequest {
                view,
                new_window,
                reuse_window,
                standalone: false,
                wait,
                ssh: None,
                paths: vec![PathBuf::from(positional[0].clone())],
                repo_file: Some(PathBuf::from(positional[1].clone())),
            }));
        }
        let resolved_first = resolve_cli_path(cwd, Path::new(&positional[0]));
        if resolved_first.is_dir() {
            return Ok(CliCommand::Launch(LaunchRequest {
                view,
                new_window,
                reuse_window,
                standalone: false,
                wait,
                ssh: None,
                paths: vec![resolved_first],
                repo_file: Some(PathBuf::from(positional[1].clone())),
            }));
        }
    }

    let mut paths = Vec::with_capacity(positional.len());
    for raw in positional {
        let s = raw.to_string_lossy();
        if s.starts_with("ssh://") {
            ensure!(!standalone, text("cli.usage"));
            paths.push(PathBuf::from(raw));
        } else {
            paths.push(resolve_cli_path(cwd, Path::new(&raw)));
        }
    }

    if paths.len() > 1
        && paths
            .iter()
            .any(|path| path.to_string_lossy().starts_with("ssh://"))
    {
        bail!(text("cli.usage"));
    }

    Ok(CliCommand::Launch(LaunchRequest {
        view,
        new_window,
        reuse_window,
        standalone,
        wait,
        ssh: None,
        paths,
        repo_file: None,
    }))
}

pub(crate) fn resolve_cli_path(cwd: &Path, path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    normalize_lexical(&joined)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    None | Some(Component::RootDir | Component::Prefix(_) | Component::ParentDir)
                ) {
                    out.pop();
                } else if !path.is_absolute() {
                    out.push(component);
                }
            }
            _ => out.push(component),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

fn store_endpoint_hash(store_root: &Path) -> String {
    let canonical = store_root
        .canonicalize()
        .or_else(|_| std::path::absolute(store_root))
        .unwrap_or_else(|_| store_root.to_path_buf());
    let digest = Sha256::digest(canonical.as_os_str().as_encoded_bytes());
    hex::encode(&digest[..12])
}

pub fn connect_or_listen(store_root: &Path, request: &LaunchRequest) -> Result<PrimaryOrForwarded> {
    #[cfg(unix)]
    {
        unix_ipc::connect_or_listen(store_root, request)
    }
    #[cfg(windows)]
    {
        windows_ipc::connect_or_listen(store_root, request)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (store_root, request);
        let (_tx, rx) = async_channel::unbounded();
        Ok(PrimaryOrForwarded::Primary(InstanceServer { receiver: rx }))
    }
}

fn send_launch_on_stream<S: io::Read + io::Write>(
    stream: &mut S,
    request: &LaunchRequest,
) -> Result<()> {
    let mut line = serde_json::to_string(request)?;
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut ack_line = String::new();
    let n = reader.read_line(&mut ack_line)?;
    ensure!(n > 0, "Primary Stroll instance closed the connection");
    let ack: IpcAck = serde_json::from_str(ack_line.trim())?;
    if !ack.ok {
        bail!(ack.error.unwrap_or_else(|| "Launch request failed".into()));
    }
    if request.wait {
        let mut done_line = String::new();
        let _ = reader.read_line(&mut done_line);
    }
    Ok(())
}

fn handle_client_stream<S: io::Read + io::Write>(
    mut stream: S,
    sender: &async_channel::Sender<IncomingLaunch>,
) {
    let mut line = String::new();
    {
        let mut reader = BufReader::new(&mut stream);
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
    }
    let request: LaunchRequest = match serde_json::from_str(line.trim()) {
        Ok(request) => request,
        Err(error) => {
            let reply = IpcAck {
                ok: false,
                error: Some(format!("Invalid launch request: {error}")),
            };
            if let Ok(json) = serde_json::to_string(&reply) {
                let _ = writeln!(stream, "{json}");
                let _ = stream.flush();
            }
            return;
        }
    };
    let wait = request.wait;
    let (ack_tx, ack_rx) = std::sync::mpsc::channel();
    let (wait_tx, wait_rx) = if wait {
        let (tx, rx) = std::sync::mpsc::channel();
        (
            Some(WaitToken {
                _release: Arc::new(WaitRelease(Some(tx))),
            }),
            Some(rx),
        )
    } else {
        (None, None)
    };
    let incoming = IncomingLaunch {
        request,
        ack: Some(ack_tx),
        wait: wait_tx,
    };
    if sender.send_blocking(incoming).is_err() {
        let reply = IpcAck {
            ok: false,
            error: Some("Primary Stroll instance is shutting down".into()),
        };
        if let Ok(json) = serde_json::to_string(&reply) {
            let _ = writeln!(stream, "{json}");
            let _ = stream.flush();
        }
        return;
    }
    let ack = match ack_rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(())) => IpcAck {
            ok: true,
            error: None,
        },
        Ok(Err(error)) => IpcAck {
            ok: false,
            error: Some(error),
        },
        Err(_) => IpcAck {
            ok: false,
            error: Some("Primary Stroll instance timed out handling launch".into()),
        },
    };
    let ok = ack.ok;
    if let Ok(json) = serde_json::to_string(&ack) {
        if writeln!(stream, "{json}").is_err() || stream.flush().is_err() {
            return;
        }
    }
    if ok && let Some(wait_rx) = wait_rx {
        let _ = wait_rx.recv();
        let _ = writeln!(stream, "{{\"done\":true}}");
        let _ = stream.flush();
    }
}

#[cfg(unix)]
mod unix_ipc {
    use super::*;
    use std::{
        fs::{self, File, OpenOptions},
        os::unix::{
            fs::{OpenOptionsExt as _, PermissionsExt as _},
            io::AsRawFd as _,
            net::{UnixListener, UnixStream},
        },
        sync::atomic::{AtomicBool, Ordering},
    };

    pub(super) struct ServerGuard {
        socket_path: PathBuf,
        stopping: Arc<AtomicBool>,
        _lock_file: File,
    }

    impl Drop for ServerGuard {
        fn drop(&mut self) {
            self.stopping.store(true, Ordering::Relaxed);
            let _ = UnixStream::connect(&self.socket_path);
            let _ = fs::remove_file(&self.socket_path);
        }
    }

    fn socket_path(store_root: &Path) -> Result<PathBuf> {
        let hash = store_endpoint_hash(store_root);
        let dir = env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .map(|p| p.join("stroll"))
            .unwrap_or_else(|| {
                let uid = unsafe { libc::geteuid() };
                env::temp_dir().join(format!("stroll-{uid}"))
            });
        fs::create_dir_all(&dir)?;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        Ok(dir.join(format!("{hash}.sock")))
    }

    fn try_flock_exclusive(file: &File) -> io::Result<bool> {
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            return Ok(true);
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
            Ok(false)
        } else {
            Err(err)
        }
    }

    pub(super) fn connect_or_listen(
        store_root: &Path,
        request: &LaunchRequest,
    ) -> Result<PrimaryOrForwarded> {
        fs::create_dir_all(store_root)?;
        let sock_path = socket_path(store_root)?;
        if let Ok(mut stream) = UnixStream::connect(&sock_path) {
            send_launch_on_stream(&mut stream, request)?;
            return Ok(PrimaryOrForwarded::Forwarded);
        }

        let lock_path = store_root.join("instance.lock");
        let lock_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&lock_path)?;

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if try_flock_exclusive(&lock_file)? {
                break;
            }
            if let Ok(mut stream) = UnixStream::connect(&sock_path) {
                send_launch_on_stream(&mut stream, request)?;
                return Ok(PrimaryOrForwarded::Forwarded);
            }
            if Instant::now() >= deadline {
                bail!("Timed out waiting for primary Stroll instance");
            }
            thread::sleep(Duration::from_millis(25));
        }

        if let Ok(mut stream) = UnixStream::connect(&sock_path) {
            send_launch_on_stream(&mut stream, request)?;
            return Ok(PrimaryOrForwarded::Forwarded);
        }
        let _ = fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path)
            .with_context(|| format!("Could not bind IPC socket at {}", sock_path.display()))?;
        let _ = fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600));

        let (tx, rx) = async_channel::unbounded();
        let stopping = Arc::new(AtomicBool::new(false));
        let stop_flag = stopping.clone();
        thread::Builder::new()
            .name("stroll-ipc".into())
            .spawn(move || {
                for incoming in listener.incoming() {
                    if stop_flag.load(Ordering::Relaxed) {
                        break;
                    }
                    let Ok(stream) = incoming else {
                        break;
                    };
                    if stop_flag.load(Ordering::Relaxed) {
                        break;
                    }
                    let sender = tx.clone();
                    thread::spawn(move || handle_client_stream(stream, &sender));
                }
            })?;

        Ok(PrimaryOrForwarded::Primary(InstanceServer {
            receiver: rx,
            guard: Some(ServerGuard {
                socket_path: sock_path,
                stopping,
                _lock_file: lock_file,
            }),
        }))
    }
}

#[cfg(windows)]
mod windows_ipc {
    use super::*;
    use std::{
        ffi::c_void,
        os::windows::ffi::OsStrExt as _,
        ptr,
        sync::atomic::{AtomicBool, Ordering},
    };

    const ERROR_ALREADY_EXISTS: u32 = 183;
    const ERROR_PIPE_BUSY: u32 = 231;
    const INVALID_HANDLE_VALUE: *mut c_void = -1isize as *mut c_void;
    const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
    const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
    const PIPE_READMODE_BYTE: u32 = 0x0000_0000;
    const PIPE_WAIT: u32 = 0x0000_0000;
    const PIPE_UNLIMITED_INSTANCES: u32 = 255;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const OPEN_EXISTING: u32 = 3;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateMutexW(
            attributes: *mut c_void,
            initial_owner: i32,
            name: *const u16,
        ) -> *mut c_void;
        fn GetLastError() -> u32;
        fn CloseHandle(handle: *mut c_void) -> i32;
        fn CreateNamedPipeW(
            name: *const u16,
            open_mode: u32,
            pipe_mode: u32,
            max_instances: u32,
            out_buffer_size: u32,
            in_buffer_size: u32,
            default_timeout: u32,
            security_attributes: *mut c_void,
        ) -> *mut c_void;
        fn ConnectNamedPipe(named_pipe: *mut c_void, overlapped: *mut c_void) -> i32;
        fn WaitNamedPipeW(named_pipe_name: *const u16, timeout: u32) -> i32;
        fn CreateFileW(
            file_name: *const u16,
            desired_access: u32,
            share_mode: u32,
            security_attributes: *mut c_void,
            creation_disposition: u32,
            flags_and_attributes: u32,
            template_file: *mut c_void,
        ) -> *mut c_void;
        fn ReadFile(
            file: *mut c_void,
            buffer: *mut c_void,
            bytes_to_read: u32,
            bytes_read: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
        fn WriteFile(
            file: *mut c_void,
            buffer: *const c_void,
            bytes_to_write: u32,
            bytes_written: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
        fn FlushFileBuffers(file: *mut c_void) -> i32;
    }

    fn to_wide(value: &str) -> Vec<u16> {
        std::ffi::OsStr::new(value)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    struct WinHandle(*mut c_void);
    unsafe impl Send for WinHandle {}

    impl Drop for WinHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    impl io::Read for WinHandle {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let mut read = 0u32;
            let ok = unsafe {
                ReadFile(
                    self.0,
                    buf.as_mut_ptr().cast(),
                    buf.len().min(u32::MAX as usize) as u32,
                    &mut read,
                    ptr::null_mut(),
                )
            };
            if ok == 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(109) {
                    return Ok(0);
                }
                return Err(err);
            }
            Ok(read as usize)
        }
    }

    impl io::Write for WinHandle {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut written = 0u32;
            let ok = unsafe {
                WriteFile(
                    self.0,
                    buf.as_ptr().cast(),
                    buf.len().min(u32::MAX as usize) as u32,
                    &mut written,
                    ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(written as usize)
        }

        fn flush(&mut self) -> io::Result<()> {
            unsafe { FlushFileBuffers(self.0) };
            Ok(())
        }
    }

    pub(super) struct ServerGuard {
        pipe_name: Vec<u16>,
        stopping: Arc<AtomicBool>,
        _mutex: WinHandle,
    }

    impl Drop for ServerGuard {
        fn drop(&mut self) {
            self.stopping.store(true, Ordering::Relaxed);
            let wake = unsafe {
                CreateFileW(
                    self.pipe_name.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    ptr::null_mut(),
                    OPEN_EXISTING,
                    0,
                    ptr::null_mut(),
                )
            };
            if wake != INVALID_HANDLE_VALUE {
                unsafe { CloseHandle(wake) };
            }
        }
    }

    fn connect_pipe(pipe_name: &[u16]) -> io::Result<WinHandle> {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let handle = unsafe {
                CreateFileW(
                    pipe_name.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    ptr::null_mut(),
                    OPEN_EXISTING,
                    0,
                    ptr::null_mut(),
                )
            };
            if handle != INVALID_HANDLE_VALUE {
                return Ok(WinHandle(handle));
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && Instant::now() < deadline {
                unsafe { WaitNamedPipeW(pipe_name.as_ptr(), 100) };
                continue;
            }
            return Err(err);
        }
    }

    pub(super) fn connect_or_listen(
        store_root: &Path,
        request: &LaunchRequest,
    ) -> Result<PrimaryOrForwarded> {
        let hash = store_endpoint_hash(store_root);
        let mutex_name = to_wide(&format!(r"Local\stroll-instance-{hash}"));
        let pipe_name = to_wide(&format!(r"\\.\pipe\stroll-instance-{hash}"));

        let mutex = unsafe { CreateMutexW(ptr::null_mut(), 0, mutex_name.as_ptr()) };
        if mutex.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        let mutex = WinHandle(mutex);

        if already_exists {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                if let Ok(mut stream) = connect_pipe(&pipe_name) {
                    send_launch_on_stream(&mut stream, request)?;
                    return Ok(PrimaryOrForwarded::Forwarded);
                }
                if Instant::now() >= deadline {
                    bail!("Timed out waiting for primary Stroll instance");
                }
                thread::sleep(Duration::from_millis(25));
            }
        }

        let (tx, rx) = async_channel::unbounded();
        let stopping = Arc::new(AtomicBool::new(false));
        let stop_flag = stopping.clone();
        let listener_pipe_name = pipe_name.clone();
        thread::Builder::new()
            .name("stroll-ipc".into())
            .spawn(move || {
                while !stop_flag.load(Ordering::Relaxed) {
                    let handle = unsafe {
                        CreateNamedPipeW(
                            listener_pipe_name.as_ptr(),
                            PIPE_ACCESS_DUPLEX,
                            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                            PIPE_UNLIMITED_INSTANCES,
                            8192,
                            8192,
                            0,
                            ptr::null_mut(),
                        )
                    };
                    if handle == INVALID_HANDLE_VALUE {
                        break;
                    }
                    let connected = unsafe { ConnectNamedPipe(handle, ptr::null_mut()) };
                    let err = unsafe { GetLastError() };
                    const ERROR_PIPE_CONNECTED: u32 = 535;
                    if connected == 0 && err != ERROR_PIPE_CONNECTED {
                        unsafe { CloseHandle(handle) };
                        continue;
                    }
                    if stop_flag.load(Ordering::Relaxed) {
                        unsafe { CloseHandle(handle) };
                        break;
                    }
                    let stream = WinHandle(handle);
                    let sender = tx.clone();
                    thread::spawn(move || handle_client_stream(stream, &sender));
                }
            })?;

        Ok(PrimaryOrForwarded::Primary(InstanceServer {
            receiver: rx,
            guard: Some(ServerGuard {
                pipe_name,
                stopping,
                _mutex: mutex,
            }),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn parses_legacy_and_vscode_style_cli_arguments() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cwd = dir.path();
        let repo = cwd.join("repo");
        fs::create_dir(&repo)?;

        assert_eq!(
            parse_cli_args([OsString::from("--help")], cwd)?,
            CliCommand::Help
        );

        assert_eq!(
            parse_cli_args(
                [
                    OsString::from("--docs"),
                    OsString::from("repo"),
                    OsString::from("README.md"),
                ],
                cwd,
            )?,
            CliCommand::Launch(LaunchRequest {
                view: Some(WorkspaceView::Docs),
                paths: vec![repo.clone()],
                repo_file: Some(PathBuf::from("README.md")),
                ..Default::default()
            })
        );

        assert_eq!(
            parse_cli_args(
                [
                    OsString::from("-n"),
                    OsString::from("--standalone"),
                    OsString::from("-w"),
                    OsString::from("notes.md"),
                    OsString::from("./sub/../other.txt"),
                ],
                cwd,
            )?,
            CliCommand::Launch(LaunchRequest {
                new_window: true,
                standalone: true,
                wait: true,
                paths: vec![cwd.join("notes.md"), cwd.join("other.txt")],
                ..Default::default()
            })
        );

        assert_eq!(
            parse_cli_args(
                [
                    OsString::from("--git"),
                    OsString::from("-r"),
                    OsString::from("--ssh"),
                    OsString::from("prod"),
                    OsString::from("/srv/app"),
                    OsString::from("src/lib.rs"),
                ],
                cwd,
            )?,
            CliCommand::Launch(LaunchRequest {
                view: Some(WorkspaceView::Git),
                reuse_window: true,
                ssh: Some(("prod".into(), "/srv/app".into())),
                repo_file: Some(PathBuf::from("src/lib.rs")),
                ..Default::default()
            })
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn single_instance_ipc_forwards_requests_waits_and_recovers_stale_socket() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store_a = dir.path().join("state-a");
        let store_b = dir.path().join("state-b");

        let PrimaryOrForwarded::Primary(mut server_a) =
            connect_or_listen(&store_a, &LaunchRequest::default())?
        else {
            panic!("first launch should become primary");
        };

        let PrimaryOrForwarded::Primary(mut server_b) =
            connect_or_listen(&store_b, &LaunchRequest::default())?
        else {
            panic!("distinct state directory should be isolated");
        };

        let req = LaunchRequest {
            standalone: true,
            wait: true,
            paths: vec![dir.path().join("note.md")],
            ..Default::default()
        };

        let store_a_client = store_a.clone();
        let req_clone = req.clone();
        let client_handle = thread::spawn(move || connect_or_listen(&store_a_client, &req_clone));

        let incoming = server_a.receiver().recv_blocking()?;
        assert_eq!(incoming.request, req);
        let token = incoming.respond(Ok(())).expect("wait token");
        assert!(!client_handle.is_finished());
        drop(token);

        let result = client_handle.join().unwrap()?;
        assert!(matches!(result, PrimaryOrForwarded::Forwarded));

        server_a.shutdown();
        server_b.shutdown();

        // Stale socket recovery
        let sock = {
            let hash = store_endpoint_hash(&store_a);
            env::var_os("XDG_RUNTIME_DIR")
                .map(PathBuf::from)
                .filter(|p| p.is_dir())
                .map(|p| p.join("stroll"))
                .unwrap_or_else(|| {
                    let uid = unsafe { libc::geteuid() };
                    env::temp_dir().join(format!("stroll-{uid}"))
                })
                .join(format!("{hash}.sock"))
        };
        let _ = std::os::unix::net::UnixListener::bind(&sock);
        let PrimaryOrForwarded::Primary(mut recovered) =
            connect_or_listen(&store_a, &LaunchRequest::default())?
        else {
            panic!("should recover stale socket");
        };
        recovered.shutdown();
        Ok(())
    }
}

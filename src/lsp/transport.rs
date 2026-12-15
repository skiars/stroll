use std::{
    io::{BufRead, BufReader, BufWriter, Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Sender, SyncSender, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

use super::{Event, LocalProcess};

const MAX_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
const STDERR_TAIL_BYTES: usize = 4096;
const GRACEFUL_TERM_TIMEOUT: Duration = Duration::from_millis(500);
const TERM_POLL_INTERVAL: Duration = Duration::from_millis(5);

#[cfg(windows)]
struct JobGuard(*mut std::ffi::c_void);

#[cfg(windows)]
unsafe impl Send for JobGuard {}

#[cfg(windows)]
impl JobGuard {
    fn attach(child: &Child) -> Option<Self> {
        use std::os::windows::io::AsRawHandle as _;

        #[link(name = "stroll_conpty")]
        unsafe extern "C" {
            fn reader_job_create_and_assign(
                process: *mut std::ffi::c_void,
            ) -> *mut std::ffi::c_void;
        }

        let job = unsafe { reader_job_create_and_assign(child.as_raw_handle()) };
        (!job.is_null()).then_some(Self(job))
    }
}

#[cfg(windows)]
impl Drop for JobGuard {
    fn drop(&mut self) {
        #[link(name = "stroll_conpty")]
        unsafe extern "C" {
            fn reader_job_close(job: *mut std::ffi::c_void);
        }

        if !self.0.is_null() {
            unsafe { reader_job_close(self.0) };
            self.0 = std::ptr::null_mut();
        }
    }
}

pub(super) struct Transport {
    child: Child,
    #[cfg(unix)]
    pgid: u32,
    #[cfg(windows)]
    job: Option<JobGuard>,
    local_process: Option<LocalProcess>,
    output: Option<SyncSender<Value>>,
}

impl Transport {
    pub(super) fn start(
        command: &mut Command,
        root: Option<&Path>,
        local_process: Option<LocalProcess>,
        events: Sender<Event>,
        stderr_tail: Arc<Mutex<Vec<u8>>>,
        stderr_done: Sender<()>,
        slow_startup: Arc<AtomicBool>,
        state_changed: async_channel::Sender<()>,
    ) -> Result<Self> {
        if let Some(root) = root {
            command.current_dir(root);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            command.process_group(0);
            #[cfg(target_os = "linux")]
            {
                let parent_pid = unsafe { libc::getpid() };
                // SAFETY: pre_exec runs in the forked child before execve; only async-signal-safe syscalls are used.
                unsafe {
                    command.pre_exec(move || {
                        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                        if libc::getppid() != parent_pid {
                            libc::_exit(1);
                        }
                        let path = b"/proc/self/oom_score_adj\0";
                        let fd = libc::open(path.as_ptr().cast(), libc::O_WRONLY | libc::O_CLOEXEC);
                        if fd >= 0 {
                            let val = b"700";
                            _ = libc::write(fd, val.as_ptr().cast(), val.len());
                            libc::close(fd);
                        }
                        Ok(())
                    });
                }
            }
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        #[cfg(unix)]
        let pgid = child.id();
        #[cfg(windows)]
        let job = JobGuard::attach(&child);
        let mut input = BufReader::new(child.stdout.take().expect("piped stdout"));
        let mut output = BufWriter::new(child.stdin.take().expect("piped stdin"));
        let stderr = child.stderr.take().expect("piped stderr");
        let (outgoing, messages) = mpsc::sync_channel::<Value>(256);
        let transport = Self {
            child,
            #[cfg(unix)]
            pgid,
            #[cfg(windows)]
            job,
            local_process,
            output: Some(outgoing),
        };

        thread::Builder::new()
            .name("lsp-stderr".into())
            .spawn(move || {
                let mut stderr = BufReader::new(stderr);
                while let Ok(bytes) = stderr.fill_buf() {
                    if bytes.is_empty() {
                        break;
                    }
                    let len = bytes.len();
                    {
                        let mut tail = stderr_tail.lock().unwrap();
                        let bytes = &bytes[len.saturating_sub(STDERR_TAIL_BYTES)..];
                        let excess = (tail.len() + bytes.len()).saturating_sub(STDERR_TAIL_BYTES);
                        tail.drain(..excess);
                        tail.extend_from_slice(bytes);
                    }
                    if slow_startup.load(Ordering::Relaxed) {
                        _ = state_changed.try_send(());
                    }
                    stderr.consume(len);
                }
                _ = stderr_done.send(());
            })?;

        let reader_events = events.clone();
        thread::Builder::new()
            .name("lsp-reader".into())
            .spawn(move || {
                loop {
                    match read_message(&mut input) {
                        Ok(message) => {
                            if reader_events.send(Event::Incoming(message)).is_err() {
                                return;
                            }
                        }
                        Err(error) => {
                            _ = reader_events.send(Event::Disconnected(error));
                            break;
                        }
                    }
                }
            })?;
        thread::Builder::new()
            .name("lsp-writer".into())
            .spawn(move || {
                for message in messages {
                    if let Err(error) = write_message(&mut output, &message) {
                        _ = events.send(Event::Disconnected(error));
                        break;
                    }
                }
            })?;
        if let Some(process) = &transport.local_process {
            process.set_pid(transport.child.id());
        }
        Ok(transport)
    }

    pub(super) fn send(&self, message: Value) -> Result<()> {
        self.output
            .as_ref()
            .context("The LSP output queue is unavailable")?
            .send(message)
            .context("The LSP output queue is unavailable")
    }
    pub(super) fn try_send(&self, message: Value) -> Result<bool> {
        match self
            .output
            .as_ref()
            .context("The LSP output queue is unavailable")?
            .try_send(message)
        {
            Ok(()) => Ok(true),
            Err(TrySendError::Full(_)) => Ok(false),
            Err(error) => Err(error).context("The LSP output queue is unavailable"),
        }
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        if let Some(process) = &self.local_process {
            process.set_pid(0);
        }
        drop(self.output.take());
        terminate_child(
            &mut self.child,
            #[cfg(unix)]
            self.pgid,
        );
        #[cfg(windows)]
        drop(self.job.take());
    }
}

fn terminate_child(child: &mut Child, #[cfg(unix)] pgid: u32) {
    let already_exited = matches!(child.try_wait(), Ok(Some(_)));
    #[cfg(unix)]
    {
        if !already_exited && pgid > 1 {
            unsafe { libc::kill(-(pgid as libc::pid_t), libc::SIGTERM) };
            let deadline = Instant::now() + GRACEFUL_TERM_TIMEOUT;
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => {
                        // Reap/kill any straggling descendants in the same process group.
                        crate::process_memory::kill_process_group(pgid, Duration::from_millis(50));
                        return;
                    }
                    Ok(None) if Instant::now() < deadline => thread::sleep(TERM_POLL_INTERVAL),
                    _ => break,
                }
            }
        }
        if pgid > 1 {
            crate::process_memory::kill_process_group(pgid, Duration::from_millis(50));
        }
    }
    if !already_exited {
        _ = child.kill();
        _ = child.wait();
    }
}

fn read_message(input: &mut impl BufRead) -> Result<Value> {
    let mut length = None;
    let mut line = String::new();
    let mut header_bytes = 0;
    loop {
        line.clear();
        let bytes = input.take(8192).read_line(&mut line)?;
        header_bytes += bytes;
        if bytes == 0 && header_bytes == 0 {
            bail!("The language server exited");
        }
        ensure!(
            bytes > 0 && header_bytes < 8192,
            "Invalid LSP message header"
        );
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("Content-Length")
        {
            length = Some(value.trim().parse::<usize>()?);
        }
    }
    let length = length.context("The LSP message is missing Content-Length")?;
    ensure!(length <= MAX_MESSAGE_BYTES, "The LSP message is too large");
    let mut body = vec![0; length];
    input.read_exact(&mut body)?;
    Ok(serde_json::from_slice(&body)?)
}

fn write_message(output: &mut impl Write, message: &Value) -> Result<()> {
    let body = serde_json::to_vec(message)?;
    write!(output, "Content-Length: {}\r\n\r\n", body.len())?;
    output.write_all(&body)?;
    Ok(output.flush()?)
}

use std::{
    io::{BufRead, BufReader, BufWriter, Write},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        mpsc::{self, Sender, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};

const STDERR_TAIL_BYTES: usize = 8192;
const OUTGOING_QUEUE_CAPACITY: usize = 256;
const MAX_LINE_BYTES: usize = 64 * 1024 * 1024;

#[allow(dead_code)]
#[derive(Debug)]
pub(super) enum TransportEvent {
    Line(String),
    Disconnected(Option<String>),
}

/// Manages stdio JSONL framing and orderly process shutdown for an agent subprocess.
#[allow(dead_code)]
pub(super) struct Transport {
    child: Child,
    output: Option<SyncSender<String>>,
    stderr_tail: Arc<Mutex<Vec<u8>>>,
    stderr_done: mpsc::Receiver<()>,
}

impl Transport {
    pub(super) fn start(command: &mut Command, events: Sender<TransportEvent>) -> Result<Self> {
        let mut child = spawn_command(command).with_context(|| {
            format!(
                "Could not start agent process {}",
                command.get_program().to_string_lossy()
            )
        })?;

        let mut input = BufReader::new(child.stdout.take().expect("piped stdout"));
        let mut output = BufWriter::new(child.stdin.take().expect("piped stdin"));
        let stderr = child.stderr.take().expect("piped stderr");
        let (outgoing, messages) = mpsc::sync_channel::<String>(OUTGOING_QUEUE_CAPACITY);
        let stderr_tail = Arc::new(Mutex::new(Vec::new()));
        let (stderr_done_tx, stderr_done) = mpsc::channel();

        let tail = stderr_tail.clone();
        thread::Builder::new()
            .name("agent-stderr".into())
            .spawn(move || {
                let mut stderr = BufReader::new(stderr);
                while let Ok(bytes) = stderr.fill_buf() {
                    if bytes.is_empty() {
                        break;
                    }
                    let len = bytes.len();
                    {
                        let mut tail = tail.lock().unwrap();
                        let slice = &bytes[len.saturating_sub(STDERR_TAIL_BYTES)..];
                        let excess = (tail.len() + slice.len()).saturating_sub(STDERR_TAIL_BYTES);
                        tail.drain(..excess);
                        tail.extend_from_slice(slice);
                    }
                    stderr.consume(len);
                }
                _ = stderr_done_tx.send(());
            })?;

        let reader_events = events.clone();
        thread::Builder::new()
            .name("agent-reader".into())
            .spawn(move || {
                let mut buffer = Vec::with_capacity(4096);
                loop {
                    match read_lf_record(&mut input, &mut buffer) {
                        Ok(Some(line)) => {
                            if line.is_empty() {
                                continue;
                            }
                            if reader_events.send(TransportEvent::Line(line)).is_err() {
                                return;
                            }
                        }
                        Ok(None) => {
                            _ = reader_events.send(TransportEvent::Disconnected(None));
                            return;
                        }
                        Err(error) => {
                            _ = reader_events
                                .send(TransportEvent::Disconnected(Some(format!("{error:#}"))));
                            return;
                        }
                    }
                }
            })?;

        thread::Builder::new()
            .name("agent-writer".into())
            .spawn(move || {
                for line in messages {
                    if let Err(error) = write_lf_record(&mut output, &line) {
                        _ = events.send(TransportEvent::Disconnected(Some(format!("{error:#}"))));
                        return;
                    }
                }
            })?;

        Ok(Self {
            child,
            output: Some(outgoing),
            stderr_tail,
            stderr_done,
        })
    }

    pub(super) fn send(&self, line: String) -> Result<()> {
        let sender = self
            .output
            .as_ref()
            .context("Agent stdin has already been closed")?;
        sender
            .send(line)
            .context("Agent output queue is unavailable")
    }

    pub(super) fn close_stdin(&mut self) {
        self.output.take();
    }

    pub(super) fn stderr_tail(&self) -> String {
        _ = self.stderr_done.recv_timeout(Duration::from_millis(50));
        let tail = self.stderr_tail.lock().unwrap();
        String::from_utf8_lossy(&tail).trim().to_owned()
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        const GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(500);
        // Close stdin first so processes like Pi can flush and exit cleanly on EOF.
        self.output.take();
        let deadline = Instant::now() + GRACEFUL_SHUTDOWN_TIMEOUT;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        break;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
        _ = self.child.kill();
        _ = self.child.wait();
    }
}

/// Reads a single JSONL record strictly delimited by LF (`0x0A`), stripping an optional
/// preceding CR (`0x0D`). Unicode U+2028/U+2029 are preserved inside records.
pub(super) fn read_lf_record(
    input: &mut impl BufRead,
    buf: &mut Vec<u8>,
) -> Result<Option<String>> {
    buf.clear();
    let bytes = input.read_until(b'\n', buf)?;
    if bytes == 0 {
        return Ok(None);
    }
    ensure!(
        buf.len() <= MAX_LINE_BYTES,
        "Agent record exceeded size limit"
    );
    if buf.ends_with(b"\n") {
        buf.pop();
    }
    if buf.ends_with(b"\r") {
        buf.pop();
    }
    match String::from_utf8(std::mem::take(buf)) {
        Ok(line) => Ok(Some(line)),
        Err(error) => {
            *buf = error.into_bytes();
            bail!("Agent emitted invalid UTF-8 on stdout");
        }
    }
}

fn write_lf_record(output: &mut impl Write, line: &str) -> Result<()> {
    output.write_all(line.as_bytes())?;
    if !line.ends_with('\n') {
        output.write_all(b"\n")?;
    }
    output.flush()?;
    Ok(())
}

fn spawn_command(command: &mut Command) -> std::io::Result<Child> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for attempt in 0..8 {
        match command.spawn() {
            Ok(child) => return Ok(child),
            #[cfg(unix)]
            Err(error) if error.raw_os_error() == Some(26) && attempt < 7 => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(error),
        }
    }
    command.spawn()
}

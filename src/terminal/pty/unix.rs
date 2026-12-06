use std::{
    env,
    ffi::{CStr, OsStr, OsString},
    fs::File,
    io,
    mem::MaybeUninit,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, process::CommandExt},
    },
    path::Path,
    process::{Child, Command, Stdio},
    ptr,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use super::{ExitStatus, PtySize, ShellMode, Title};

pub(super) struct Pty {
    master: File,
    child: Option<Child>,
}

pub(crate) fn shell() -> OsString {
    if let Some(shell) = env::var_os("SHELL").filter(|value| !value.is_empty()) {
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

#[cfg(feature = "desktop")]
fn login_environment(
    shell: &OsStr,
    directory: &Path,
    stopping: &AtomicBool,
) -> Option<std::collections::HashMap<OsString, OsString>> {
    use std::io::{Read as _, Seek as _};

    let mut output = tempfile::tempfile().ok()?;
    let mut child = crate::process::login_shell(shell, directory, "-lc")
        .stdout(output.try_clone().ok()?)
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return None,
            Ok(None) if !stopping.load(Ordering::Relaxed) && Instant::now() < deadline => {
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
    let mut environment = crate::process::parse_login_environment(&bytes).ok()?;
    for name in ["PWD", "OLDPWD", "SHLVL", "_"] {
        environment.remove(OsStr::new(name));
    }
    Some(environment)
}

#[cfg(target_os = "linux")]
pub(super) fn working_directory(pid: u32) -> Option<std::path::PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

#[cfg(target_os = "macos")]
pub(super) fn working_directory(pid: u32) -> Option<std::path::PathBuf> {
    let mut info = MaybeUninit::<libc::proc_vnodepathinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
    let written = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if written != size {
        return None;
    }
    let info = unsafe { info.assume_init() };
    let path = info.pvi_cdir.vip_path.as_flattened();
    let path = path.split(|&byte| byte == 0).next()?;
    let bytes: Vec<u8> = path.iter().map(|&byte| byte as u8).collect();
    (!bytes.is_empty()).then(|| OsStr::from_bytes(&bytes).into())
}

#[cfg(target_os = "linux")]
fn process_command(pid: u32, idle_shell: Option<&str>) -> Option<String> {
    use std::io::Read as _;

    let mut bytes = Vec::new();
    File::open(format!("/proc/{pid}/cmdline"))
        .ok()?
        .take(4096)
        .read_to_end(&mut bytes)
        .ok()?;
    command_label(bytes.split(|&byte| byte == 0), idle_shell)
}

#[cfg(target_os = "macos")]
fn process_command(pid: u32, idle_shell: Option<&str>) -> Option<String> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int];
    let mut length = 0;
    // Query the buffer size before reading the executable path and argv.
    check(unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as _,
            ptr::null_mut(),
            &mut length,
            ptr::null_mut(),
            0,
        )
    })
    .ok()?;
    let mut bytes = vec![0; length];
    check(unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as _,
            bytes.as_mut_ptr().cast(),
            &mut length,
            ptr::null_mut(),
            0,
        )
    })
    .ok()?;
    let (argc, bytes) = bytes.get(..length)?.split_first_chunk::<4>()?;
    let argc = usize::try_from(i32::from_ne_bytes(*argc)).ok()?;
    let executable_end = bytes.iter().position(|&byte| byte == 0)?;
    let bytes = &bytes[executable_end + 1..];
    let args_start = bytes.iter().position(|&byte| byte != 0)?;
    command_label(
        bytes[args_start..].split(|&byte| byte == 0).take(argc),
        idle_shell,
    )
}

fn command_label<'a>(
    mut argv: impl Iterator<Item = &'a [u8]>,
    idle_shell: Option<&str>,
) -> Option<String> {
    let name = Path::new(OsStr::from_bytes(argv.next()?))
        .file_name()?
        .to_string_lossy();
    let name = name.strip_prefix('-').unwrap_or(&name);
    if Some(name) == idle_shell {
        return Some(name.to_owned());
    }
    let mut command = name.to_owned();
    for arg in argv.filter(|arg| !arg.is_empty()) {
        command.push(' ');
        command.push_str(&String::from_utf8_lossy(arg));
        if command.len() >= 256 {
            break;
        }
    }
    let command: String = command
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(256)
        .collect();
    let command = command.trim();
    (!command.is_empty()).then(|| command.to_owned())
}

impl Pty {
    pub(super) fn pid(&self) -> u32 {
        self.child.as_ref().unwrap().id()
    }

    pub(super) fn title(&self, shell: &OsStr) -> Title {
        let shell_pid = self.pid();
        let shell = Path::new(shell)
            .file_name()
            .unwrap_or(shell)
            .to_string_lossy();
        // The PTY reports the foreground group. Its leader is typically the running command.
        let group = unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) };
        let pid = u32::try_from(group)
            .ok()
            .filter(|&pid| pid > 0)
            .unwrap_or(shell_pid);
        let (pid, process) = process_command(pid, (pid == shell_pid).then_some(shell.as_ref()))
            .map(|process| (pid, process))
            .or_else(|| {
                // A pipeline can outlive its group leader.
                if pid == shell_pid {
                    return None;
                }
                process_ids()
                    .into_iter()
                    .filter(|&pid| unsafe { libc::getpgid(pid) } == group)
                    .find_map(|pid| {
                        process_command(pid as u32, None).map(|process| (pid as u32, process))
                    })
            })
            .unwrap_or_else(|| (shell_pid, shell.into_owned()));
        let directory = working_directory(pid)
            .or_else(|| working_directory(shell_pid))
            .map(|path| match path.to_str() {
                Some(_) => path,
                None => path.to_string_lossy().into_owned().into(),
            });
        Title { directory, process }
    }

    pub(super) fn open(
        shell: &OsStr,
        mode: ShellMode,
        root: &Path,
        size: PtySize,
        stopping: &AtomicBool,
    ) -> io::Result<(Self, File, File)> {
        let mut command = Command::new(shell);
        #[cfg(feature = "desktop")]
        if let ShellMode::Interactive = mode
            && !stopping.load(Ordering::Relaxed)
            && let Some(environment) = login_environment(shell, root, stopping)
        {
            command.envs(environment);
        }
        if stopping.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let (master, slave) = open_pty(size)?;
        let reader = master.try_clone()?;
        let writer = master.try_clone()?;
        // The terminal descriptors make a login shell interactive.
        let flag = match mode {
            #[cfg(feature = "desktop")]
            ShellMode::Interactive => "-i",
            ShellMode::Login { .. } => "-l",
        };
        command
            .arg(flag)
            .current_dir(root)
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave));
        // The pre-exec callback runs after stdio redirection and uses only syscalls.
        unsafe {
            command.pre_exec(|| {
                check(libc::setsid())?;
                check(libc::ioctl(0, libc::TIOCSCTTY as _, 0))?;
                Ok(())
            });
        }
        let child = command.spawn()?;
        Ok((
            Self {
                master,
                child: Some(child),
            },
            reader,
            writer,
        ))
    }

    pub(super) fn resize(&mut self, size: PtySize) -> io::Result<()> {
        check(unsafe {
            libc::ioctl(
                self.master.as_raw_fd(),
                libc::TIOCSWINSZ as _,
                &winsize(size),
            )
        })?;
        Ok(())
    }

    pub(super) fn exited(&mut self) -> io::Result<Option<ExitStatus>> {
        let pid = self.child.as_ref().unwrap().id() as libc::pid_t;
        // Preserve the session leader PID until its jobs have been reclaimed.
        let mut info = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
        let result = check(unsafe {
            libc::waitid(
                libc::P_PID,
                pid as _,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        });
        match result {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => return Ok(None),
            result => {
                result?;
            }
        }
        if unsafe { info.si_pid() } == 0 {
            return Ok(None);
        }
        let code = unsafe { info.si_status() as u32 };
        let status = if info.si_code == libc::CLD_EXITED {
            ExitStatus::Exited(code)
        } else {
            ExitStatus::Aborted(128 + code)
        };
        Ok(Some(status))
    }

    pub(super) fn close(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        let sid = child.id() as libc::pid_t;
        signal_session(sid, libc::SIGTERM);
        let deadline = Instant::now() + Duration::from_millis(150);
        while Instant::now() < deadline {
            if session_members(sid).all(|pid| pid == sid) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        // Jobs have separate process groups. The session ID includes both
        // the foreground process group and background jobs.
        signal_session(sid, libc::SIGKILL);
        _ = child.kill();
        _ = child.wait();
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(target_os = "linux")]
fn open_pty(size: PtySize) -> io::Result<(File, File)> {
    // Set close-on-exec as each descriptor is created so concurrent child processes
    // cannot inherit a PTY endpoint before a later fcntl call.
    let flags = libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC;
    let master = unsafe { File::from_raw_fd(check(libc::posix_openpt(flags))?) };
    let master_fd = master.as_raw_fd();
    check(unsafe { libc::grantpt(master_fd) })?;
    check(unsafe { libc::unlockpt(master_fd) })?;
    let slave =
        unsafe { File::from_raw_fd(check(libc::ioctl(master_fd, libc::TIOCGPTPEER, flags))?) };
    let initial = winsize(size);
    check(unsafe { libc::ioctl(slave.as_raw_fd(), libc::TIOCSWINSZ, &raw const initial) })?;
    Ok((master, slave))
}

#[cfg(target_os = "macos")]
fn open_pty(size: PtySize) -> io::Result<(File, File)> {
    let mut master = -1;
    let mut slave = -1;
    let mut initial = winsize(size);
    unsafe {
        check(libc::openpty(
            &mut master,
            &mut slave,
            ptr::null_mut(),
            ptr::null_mut(),
            std::ptr::addr_of_mut!(initial),
        ))?;
    }
    let master = unsafe { File::from_raw_fd(master) };
    let slave = unsafe { File::from_raw_fd(slave) };
    for file in [&master, &slave] {
        check(unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) })?;
    }
    Ok((master, slave))
}

fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    if result == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

fn winsize(size: PtySize) -> libc::winsize {
    libc::winsize {
        ws_col: size.cols,
        ws_row: size.rows,
        ws_xpixel: size.cols.saturating_mul(size.cell_width),
        ws_ypixel: size.rows.saturating_mul(size.cell_height),
    }
}

fn signal_session(sid: libc::pid_t, signal: libc::c_int) {
    for pid in session_members(sid) {
        // Recheck membership immediately before sending a signal.
        unsafe {
            if libc::getsid(pid) == sid {
                libc::kill(pid, signal);
            }
        }
    }
}

fn session_members(sid: libc::pid_t) -> impl Iterator<Item = libc::pid_t> {
    process_ids()
        .into_iter()
        .filter(move |&pid| pid > 1 && unsafe { libc::getsid(pid) } == sid)
}

#[cfg(target_os = "linux")]
fn process_ids() -> Vec<libc::pid_t> {
    std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .collect()
}

#[cfg(target_os = "macos")]
fn process_ids() -> Vec<libc::pid_t> {
    let count = unsafe { libc::proc_listallpids(ptr::null_mut(), 0) };
    let mut pids = vec![0; count.max(0) as usize + 64];
    let bytes = std::mem::size_of_val(pids.as_slice()) as libc::c_int;
    let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    pids.truncate(count.max(0) as usize);
    pids
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    const SIZE: PtySize = PtySize {
        cols: 80,
        rows: 24,
        cell_width: 8,
        cell_height: 16,
    };

    #[test]
    fn pty_allocation_does_not_leak_into_concurrent_children() -> io::Result<()> {
        thread::scope(|scope| {
            let (running, shutdown) = std::sync::mpsc::channel::<()>();
            let allocator = scope.spawn(move || -> io::Result<()> {
                while let Err(std::sync::mpsc::TryRecvError::Empty) = shutdown.try_recv() {
                    open_pty(SIZE)?;
                }
                Ok(())
            });
            for _ in 0..128 {
                let status = Command::new("/bin/sh")
                    .args([
                        "-c",
                        r#"
for fd in /proc/$$/fd/*; do
    case ${fd##*/} in
        0|1|2) ;;
        *) if [ -t "${fd##*/}" ]; then exit 1; fi ;;
    esac
done
"#,
                    ])
                    .status()?;
                assert!(status.success(), "A concurrent child inherited a PTY");
            }
            drop(running);
            allocator.join().expect("The PTY allocator panicked")
        })
    }

    #[test]
    fn pty_hangs_up_while_an_unrelated_child_is_still_running() -> io::Result<()> {
        let (master, slave) = open_pty(SIZE)?;
        for file in [&master, &slave] {
            let flags = check(unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFD) })?;
            assert_ne!(flags & libc::FD_CLOEXEC, 0);
        }

        let mut child = Command::new("/bin/cat").stdin(Stdio::piped()).spawn()?;
        drop(slave);

        let mut wait = libc::pollfd {
            fd: master.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = check(unsafe { libc::poll(&mut wait, 1, 1000) });
        let child_status = child.try_wait();
        drop(child.stdin.take());
        assert!(child.wait()?.success());

        assert!(child_status?.is_none(), "The unrelated child exited early");
        assert_eq!(ready?, 1, "Timed out waiting for the PTY to hang up");
        assert_ne!(wait.revents & libc::POLLHUP, 0);
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct ProcessMemory {
    pub bytes: u64,
}

impl ProcessMemory {
    #[cfg(feature = "desktop")]
    pub const SUPPORTED: bool = cfg!(any(target_os = "linux", target_os = "macos"));
}

#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MemoryPressure {
    #[default]
    Normal,
    Elevated,
    Critical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct HostMemory {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub pressure: MemoryPressure,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
struct Process {
    pid: u32,
    parent: u32,
    pgid: u32,
    rss: u64,
}

#[allow(dead_code)]
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn process_memory(pid: u32) -> Option<ProcessMemory> {
    process_memory_with_pgid(pid, None)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn process_memory_with_pgid(pid: u32, pgid: Option<u32>) -> Option<ProcessMemory> {
    use std::collections::{HashMap, HashSet};

    let mut root = None;
    let mut children: HashMap<u32, Vec<Process>> = HashMap::new();
    let mut group_members: Vec<Process> = Vec::new();
    for process in processes()? {
        if process.pid == pid {
            root = Some(process);
        } else {
            if pgid.is_some_and(|target| target != 0 && process.pgid == target) {
                group_members.push(Process {
                    pid: process.pid,
                    parent: process.parent,
                    pgid: process.pgid,
                    rss: process.rss,
                });
            }
            children.entry(process.parent).or_default().push(process);
        }
    }

    let mut pending = Vec::new();
    if let Some(root) = root {
        pending.push(root);
    } else if group_members.is_empty() {
        return None;
    }
    pending.extend(group_members);

    let mut seen = HashSet::new();
    let mut bytes = 0_u64;
    while let Some(process) = pending.pop() {
        if seen.insert(process.pid) {
            let sample = precise_process_bytes(&process);
            bytes = bytes.saturating_add(sample);
            if let Some(descendants) = children.remove(&process.pid) {
                pending.extend(descendants);
            }
        }
    }
    Some(ProcessMemory { bytes })
}

#[cfg(target_os = "linux")]
fn precise_process_bytes(process: &Process) -> u64 {
    std::fs::read_to_string(format!("/proc/{}/smaps_rollup", process.pid))
        .ok()
        .and_then(|text| parse_smaps_rollup_bytes(&text))
        .unwrap_or(process.rss)
}

#[cfg(target_os = "macos")]
fn precise_process_bytes(process: &Process) -> u64 {
    process.rss
}

#[cfg(any(target_os = "linux", test))]
fn parse_smaps_rollup_bytes(text: &str) -> Option<u64> {
    let mut pss = None;
    let mut swap_pss = 0_u64;
    let mut lazy_free = 0_u64;
    for line in text.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let kib = rest
            .split_ascii_whitespace()
            .next()
            .and_then(|value| value.parse::<u64>().ok());
        let Some(bytes) = kib.and_then(|value| value.checked_mul(1024)) else {
            continue;
        };
        match key {
            "Pss" => pss = Some(bytes),
            "SwapPss" => swap_pss = bytes,
            "LazyFree" => lazy_free = bytes,
            _ => {}
        }
    }
    let pss = pss?;
    Some(pss.saturating_add(swap_pss).saturating_sub(lazy_free))
}

#[cfg(target_os = "linux")]
fn processes() -> Option<Vec<Process>> {
    use std::fs;

    let page_size = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
    let processes = fs::read_dir("/proc").ok()?;
    Some(
        processes
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let pid = entry.file_name().to_str()?.parse().ok()?;
                let stat = fs::read(entry.path().join("stat")).ok()?;
                // The command name can contain spaces, closing parentheses, and non-UTF-8 bytes.
                let end = stat.iter().rposition(|byte| *byte == b')')?;
                let mut fields = std::str::from_utf8(&stat[end + 1..])
                    .ok()?
                    .split_ascii_whitespace();
                if matches!(fields.next()?, "Z" | "X") {
                    return None;
                }
                let parent = fields.next()?.parse().ok()?;
                let pgid = fields.next()?.parse().ok()?;
                // State, PPID, PGRP are fields 3, 4, 5. RSS is field 24 in pages.
                let pages = fields.nth(18)?.parse::<u64>().ok()?;
                let rss = pages.checked_mul(page_size)?;
                Some(Process {
                    pid,
                    parent,
                    pgid,
                    rss,
                })
            })
            .collect(),
    )
}

#[cfg(target_os = "macos")]
fn processes() -> Option<Vec<Process>> {
    if let Some(list) = processes_libproc() {
        return Some(list);
    }
    let output = crate::process::background("/bin/ps")
        .args(["-axo", "pid=,ppid=,pgid=,rss=,state="])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(
        std::str::from_utf8(&output.stdout)
            .ok()?
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_ascii_whitespace();
                let pid = fields.next()?.parse().ok()?;
                let parent = fields.next()?.parse().ok()?;
                let pgid = fields.next()?.parse().ok()?;
                let rss = fields.next()?.parse::<u64>().ok()?.checked_mul(1024)?;
                if fields.next()?.starts_with('Z') {
                    return None;
                }
                Some(Process {
                    pid,
                    parent,
                    pgid,
                    rss,
                })
            })
            .collect(),
    )
}

#[cfg(target_os = "macos")]
fn processes_libproc() -> Option<Vec<Process>> {
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if count <= 0 {
        return None;
    }
    let mut pids = vec![0 as libc::pid_t; count as usize + 64];
    let bytes = std::mem::size_of_val(pids.as_slice()) as libc::c_int;
    let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    if count <= 0 {
        return None;
    }
    pids.truncate(count as usize);

    let mut result = Vec::with_capacity(pids.len());
    for pid in pids {
        if pid <= 0 {
            continue;
        }
        let mut bsd: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let info_size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let ret = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut bsd as *mut libc::proc_bsdinfo).cast(),
                info_size,
            )
        };
        if ret != info_size || bsd.pbi_status == libc::SZOMB {
            continue;
        }
        let mut rusage: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
        let rusage_ret = unsafe {
            libc::proc_pid_rusage(
                pid,
                libc::RUSAGE_INFO_V2,
                (&mut rusage as *mut libc::rusage_info_v2).cast(),
            )
        };
        let footprint = if rusage_ret == 0 {
            rusage.ri_phys_footprint
        } else {
            continue;
        };
        result.push(Process {
            pid: pid as u32,
            parent: bsd.pbi_ppid,
            pgid: bsd.pbi_pgid,
            rss: footprint,
        });
    }
    Some(result)
}

#[allow(dead_code)]
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn process_memory(_: u32) -> Option<ProcessMemory> {
    None
}

#[allow(dead_code)]
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn process_memory_with_pgid(_: u32, _: Option<u32>) -> Option<ProcessMemory> {
    None
}

#[allow(dead_code)]
#[cfg(target_os = "linux")]
pub(crate) fn host_memory() -> Option<HostMemory> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let (mut total_bytes, mut available_bytes) = parse_proc_meminfo(&meminfo)?;
    if let Ok(cgroup) = std::fs::read_to_string("/proc/self/cgroup")
        && let Some((cg_max, cg_current)) = linux_cgroup_memory_limits(&cgroup)
    {
        total_bytes = total_bytes.min(cg_max);
        available_bytes = available_bytes.min(cg_max.saturating_sub(cg_current));
    }
    let pressure = std::fs::read_to_string("/proc/pressure/memory")
        .ok()
        .map(|text| parse_psi_memory(&text))
        .unwrap_or(MemoryPressure::Normal);
    Some(HostMemory {
        total_bytes,
        available_bytes,
        pressure,
    })
}

#[cfg(any(target_os = "linux", test))]
fn parse_proc_meminfo(text: &str) -> Option<(u64, u64)> {
    let mut total = None;
    let mut available = None;
    let mut free = None;
    for line in text.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let Some(kib) = rest
            .split_ascii_whitespace()
            .next()
            .and_then(|value| value.parse::<u64>().ok())
        else {
            continue;
        };
        let Some(bytes) = kib.checked_mul(1024) else {
            continue;
        };
        match key {
            "MemTotal" => total = Some(bytes),
            "MemAvailable" => available = Some(bytes),
            "MemFree" => free = Some(bytes),
            _ => {}
        }
    }
    Some((total?, available.or(free)?))
}

#[cfg(any(target_os = "linux", test))]
fn parse_psi_memory(text: &str) -> MemoryPressure {
    let mut some_avg10 = 0.0_f64;
    let mut full_avg10 = 0.0_f64;
    for line in text.lines() {
        let mut parts = line.split_ascii_whitespace();
        let Some(kind) = parts.next() else { continue };
        let avg10 = parts
            .find_map(|token| token.strip_prefix("avg10="))
            .and_then(|value| value.parse::<f64>().ok())
            .unwrap_or(0.0);
        match kind {
            "some" => some_avg10 = avg10,
            "full" => full_avg10 = avg10,
            _ => {}
        }
    }
    if full_avg10 >= 5.0 {
        MemoryPressure::Critical
    } else if some_avg10 >= 20.0 {
        MemoryPressure::Elevated
    } else {
        MemoryPressure::Normal
    }
}

#[cfg(target_os = "linux")]
fn linux_cgroup_memory_limits(proc_cgroup: &str) -> Option<(u64, u64)> {
    use std::path::Path;

    let rel = proc_cgroup
        .lines()
        .find_map(|line| line.strip_prefix("0::"))?
        .trim();
    let root = Path::new("/sys/fs/cgroup");
    if !root.is_dir() {
        return None;
    }
    let rel_trimmed = rel.trim_start_matches('/');
    let leaf = if rel_trimmed.is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel_trimmed)
    };
    let mut min_max: Option<u64> = None;
    let mut cur_for_min: Option<u64> = None;
    let mut dir = Some(leaf.as_path());
    while let Some(current) = dir {
        if !current.starts_with(root) {
            break;
        }
        if let Ok(max_raw) = std::fs::read_to_string(current.join("memory.max"))
            && let Ok(max_val) = max_raw.trim().parse::<u64>()
            && min_max.is_none_or(|prev| max_val < prev)
            && let Ok(cur_raw) = std::fs::read_to_string(current.join("memory.current"))
            && let Ok(cur_val) = cur_raw.trim().parse::<u64>()
        {
            min_max = Some(max_val);
            cur_for_min = Some(cur_val);
        }
        if current == root {
            break;
        }
        dir = current.parent();
    }
    min_max.zip(cur_for_min)
}

#[allow(dead_code)]
#[cfg(target_os = "macos")]
pub(crate) fn host_memory() -> Option<HostMemory> {
    let mut total_bytes: u64 = 0;
    let mut size = std::mem::size_of::<u64>();
    let mut mib = [libc::CTL_HW, libc::HW_MEMSIZE];
    let ok = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as u32,
            (&mut total_bytes as *mut u64).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if ok != 0 || total_bytes == 0 {
        return None;
    }

    let page_size = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
    let mut vm: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let mut count = libc::HOST_VM_INFO64_COUNT;
    #[expect(
        deprecated,
        reason = "libc::mach_host_self is deprecated in favor of mach2, which is not a direct dependency"
    )]
    let ret = unsafe {
        libc::host_statistics64(
            libc::mach_host_self(),
            libc::HOST_VM_INFO64,
            (&mut vm as *mut libc::vm_statistics64).cast(),
            &mut count,
        )
    };
    if ret != libc::KERN_SUCCESS {
        return None;
    }
    let pages = (vm.free_count as u64)
        .saturating_add(vm.inactive_count as u64)
        .saturating_add(vm.purgeable_count as u64);
    let available_bytes = pages.saturating_mul(page_size).min(total_bytes);
    Some(HostMemory {
        total_bytes,
        available_bytes,
        pressure: MemoryPressure::Normal,
    })
}

#[allow(dead_code)]
#[cfg(target_os = "windows")]
pub(crate) fn host_memory() -> Option<HostMemory> {
    #[repr(C)]
    struct MemoryStatusEx {
        length: u32,
        memory_load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page_file: u64,
        avail_page_file: u64,
        total_virtual: u64,
        avail_virtual: u64,
        avail_extended_virtual: u64,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
    }

    let mut status = MemoryStatusEx {
        length: std::mem::size_of::<MemoryStatusEx>() as u32,
        memory_load: 0,
        total_phys: 0,
        avail_phys: 0,
        total_page_file: 0,
        avail_page_file: 0,
        total_virtual: 0,
        avail_virtual: 0,
        avail_extended_virtual: 0,
    };
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 || status.total_phys == 0 {
        return None;
    }
    Some(HostMemory {
        total_bytes: status.total_phys,
        available_bytes: status.avail_phys,
        pressure: MemoryPressure::Normal,
    })
}

#[allow(dead_code)]
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
pub(crate) fn host_memory() -> Option<HostMemory> {
    None
}

#[allow(dead_code)]
#[cfg(unix)]
pub(crate) fn kill_process_group(pgid: u32, grace: std::time::Duration) {
    if pgid <= 1 {
        return;
    }
    let target = -(pgid as libc::pid_t);
    unsafe {
        if libc::kill(target, libc::SIGTERM) != 0 {
            return;
        }
    }
    let deadline = std::time::Instant::now() + grace;
    while std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
        let alive = unsafe { libc::kill(target, 0) == 0 };
        if !alive {
            return;
        }
    }
    unsafe {
        libc::kill(target, libc::SIGKILL);
    }
}

#[cfg(target_os = "linux")]
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct ProcessIdentity {
    pid: u32,
    start_time: u64,
    #[serde(default)]
    pgid: Option<u32>,
}

#[cfg(target_os = "linux")]
impl ProcessIdentity {
    pub(crate) fn current() -> Option<Self> {
        let pid = std::process::id();
        Some(Self {
            pid,
            start_time: start_time(pid)?,
            pgid: Some(unsafe { libc::getpgrp() } as u32),
        })
    }

    pub(crate) fn sample(&self) -> Option<ProcessMemory> {
        if start_time(self.pid)? != self.start_time {
            return None;
        }
        let memory = process_memory_with_pgid(self.pid, self.pgid)?;
        (start_time(self.pid)? == self.start_time).then_some(memory)
    }

    #[allow(dead_code)]
    pub(crate) fn kill_tree(&self) {
        if start_time(self.pid) != Some(self.start_time) {
            return;
        }
        let pgid = self.pgid.unwrap_or(self.pid);
        kill_process_group(pgid, std::time::Duration::from_millis(150));
    }
}

#[cfg(target_os = "linux")]
fn start_time(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The process name is parenthesized. starttime is the twentieth field after it.
    stat.rsplit_once(')')?
        .1
        .split_ascii_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_smaps_rollup_pss_swap_and_lazy_free() {
        let sample = "\
Rss:              204800 kB
Pss:              150000 kB
Private_Dirty:    140000 kB
LazyFree:          10000 kB
SwapPss:            5000 kB
";
        assert_eq!(
            parse_smaps_rollup_bytes(sample),
            Some((150_000 + 5_000 - 10_000) * 1024)
        );
    }

    #[test]
    fn parses_proc_meminfo_and_psi_pressure() {
        let meminfo = "\
MemTotal:       16777216 kB
MemFree:         1048576 kB
MemAvailable:    8388608 kB
";
        assert_eq!(
            parse_proc_meminfo(meminfo),
            Some((16777216 * 1024, 8388608 * 1024))
        );
        assert_eq!(
            parse_psi_memory("some avg10=1.00 avg60=0.00\nfull avg10=0.00 avg60=0.00\n"),
            MemoryPressure::Normal
        );
        assert_eq!(
            parse_psi_memory("some avg10=25.00 avg60=1.00\nfull avg10=0.50 avg60=0.00\n"),
            MemoryPressure::Elevated
        );
        assert_eq!(
            parse_psi_memory("some avg10=10.00 avg60=1.00\nfull avg10=5.50 avg60=0.00\n"),
            MemoryPressure::Critical
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn host_memory_and_current_process_sample_succeed() {
        let host = host_memory().expect("host memory");
        assert!(host.total_bytes > 0);
        assert!(host.available_bytes <= host.total_bytes);
        let mem = process_memory(std::process::id()).expect("self memory");
        assert!(mem.bytes > 0);
    }
}

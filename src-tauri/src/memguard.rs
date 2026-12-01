//! Low-memory guard (ADR-024): warn before the machine runs out of commit, and keep Gridkeeper alive
//! long enough to say so.
//!
//! When Windows reaches its commit limit (RAM + page files), allocations fail everywhere at once:
//! WebView2 processes exit with STATUS_COMMITMENT_LIMIT, and a Rust allocation failure aborts the host,
//! which takes every agent with it (one Job Object per session, ADR-009). Gridkeeper's own use is small;
//! the agents and other programs fill the machine. This module watches the free commit and tells the
//! frontend when it crosses a threshold, so the user can close something first.
//!
//! - **Reading.** One thread wakes every [`TICK`] (5 s) and makes one cheap call: `GlobalMemoryStatusEx`
//!   on Windows (`ullTotalPageFile` = current commit limit, `ullAvailPageFile` = free commit), available
//!   memory + free swap through sysinfo on Linux (`/proc/meminfo`). macOS is not covered: its swap
//!   grows on demand, so "available memory" there is not a limit and would warn falsely; the guard
//!   reports `supported: false`. A fixed 5 s timer on one thread is the exception to "no polling while
//!   idle": the condition it watches is caused by other programs, so there is no event to wait on.
//! - **Growable page files** (Windows). The current limit is not the maximum: Windows extends a page
//!   file up to its configured maximum (or, system-managed, up to 3 × RAM) when commit runs out. The
//!   `PagingFiles` registry value (re-read at most once a minute) gives the maximum; the headroom the
//!   page files can still grow by (bounded by free disk space) is added to both limit and free
//!   ([`parse_paging_files`], [`effective_reading`], pure and unit-tested). Fixed page files change nothing.
//! - **Levels.** [`next_level`] (pure, unit-tested): `low` below max(2 GiB, 5 % of the limit),
//!   `critical` below max(1 GiB, 2.5 %), with 512 MiB of hysteresis on the way back up.
//! - **Events.** `memory-status` with the full status on every level change (back to `ok` included)
//!   and on every reading while the level is not `ok`, so the banner never shows stale figures; each
//!   status carries an increasing `seq` for ordering. `memory_status` is only the initial read. The
//!   per-process list (one Toolhelp walk + one `GetProcessMemoryInfo` per process, ~10-20 ms) is only
//!   built while the level is not `ok`, i.e. at most every 5 s while memory is short.
//! - **Emergency reserve** (Windows). 64 MiB committed at startup, released on entering `critical` so
//!   the host's own allocations (building this status, the WebView's IPC) still find commit; taken back
//!   once the level is `ok` again. Linux overcommits, so untouched memory reserves nothing there.
//! - **Runaways.** While memory is short the status also names the largest process an agent started
//!   ([`find_runaway`], pure): at least [`RUNAWAY_MIN`], inside a session's tree, never the session's own
//!   root and never an agent executable. In practice a test run, a dev server or a script that keeps
//!   growing. The banner offers to stop it (`memory_stop_process`); at `critical`, with
//!   `memory_auto_stop` on, the guard stops it itself (at most once per [`AUTO_STOP_GAP`], only in Claude
//!   and Codex panes: in a shell or command pane the user started it by hand) and says so
//!   (`memory-stopped`). A launcher shim's child (`cmd.exe` -> `node.exe` running the agent) counts as the
//!   agent. Stopping one
//!   process tree loses that run; running out of commit loses every agent at once.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use tauri::{AppHandle, Emitter, Manager};

use crate::types::{
    AgentKind, AppError, AppResult, MemoryConsumer, MemoryLevel, MemoryStatus, Runaway, RunawayStopped, SessionId,
    SessionState, EVT_MEMORY_STATUS, EVT_MEMORY_STOPPED,
};

/// Interval between readings.
pub const TICK: Duration = Duration::from_secs(5);
const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
/// Hysteresis: a level is left upwards only this far above its threshold.
pub const RECOVER_MARGIN: u64 = 512 * MIB;
/// Emergency reserve (Windows): committed, never touched (commit is charged at commit time, so it
/// costs no RAM).
pub const RESERVE_BYTES: usize = 64 << 20;
/// Programs listed in the status.
const TOP_N: usize = 5;
/// Smallest process tree that counts as a runaway.
pub const RUNAWAY_MIN: u64 = GIB;
/// Automatic stops are at least this far apart: the freed commit takes a moment to show.
pub const AUTO_STOP_GAP: Duration = Duration::from_secs(20);

// ---------------------------------------------------------------------------
// Levels (pure)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Thresholds {
    /// `low` below this much free.
    pub low: u64,
    /// `critical` below this much free.
    pub critical: u64,
}

/// Thresholds for a commit limit (or RAM + swap) of `limit` bytes. The floors matter on small and
/// mid-size machines (16 GB RAM + a 24 GB page file → 2 GiB / 1 GiB); the percentages on large ones.
/// Capped at a quarter / an eighth of the limit so a tiny VM is not permanently "low".
pub fn thresholds(limit: u64) -> Thresholds {
    Thresholds { low: (2 * GIB).max(limit / 20).min(limit / 4), critical: GIB.max(limit / 40).min(limit / 8) }
}

/// The level after a reading of `free` bytes, given the previous level. Going down is immediate; going
/// up needs [`RECOVER_MARGIN`] above the threshold being left, so a reading hovering at a threshold
/// does not flap the banner and the launch hold.
pub fn next_level(prev: MemoryLevel, free: u64, limit: u64) -> MemoryLevel {
    let t = thresholds(limit);
    if free < t.critical {
        return MemoryLevel::Critical;
    }
    let raw = if free < t.low { MemoryLevel::Low } else { MemoryLevel::Ok };
    match prev {
        MemoryLevel::Ok => raw,
        MemoryLevel::Low => {
            if free >= t.low.saturating_add(RECOVER_MARGIN) {
                MemoryLevel::Ok
            } else {
                MemoryLevel::Low
            }
        }
        MemoryLevel::Critical => {
            if free >= t.low.saturating_add(RECOVER_MARGIN) {
                MemoryLevel::Ok
            } else if free >= t.critical.saturating_add(RECOVER_MARGIN) {
                MemoryLevel::Low
            } else {
                MemoryLevel::Critical
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Consumers (pure summary over one process walk)
// ---------------------------------------------------------------------------

/// One process from the walk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcMem {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    /// Private bytes (Windows) / RSS (Linux); 0 when the process could not be queried.
    pub bytes: u64,
    /// Creation time in any monotonic unit; 0 = unknown. Guards the tree walk against PID reuse.
    pub created: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    pub top: Vec<MemoryConsumer>,
    pub agents_bytes: u64,
    pub app_bytes: u64,
}

/// `root` and its live descendants. A child created before its parent means the parent pid was
/// reused, so that child is not followed (same guard as `diagnostics`).
fn descendants(procs: &HashMap<u32, &ProcMem>, children: &HashMap<u32, Vec<u32>>, root: u32, out: &mut HashSet<u32>) {
    if !procs.contains_key(&root) {
        return;
    }
    let mut queue = VecDeque::from([root]);
    while let Some(pid) = queue.pop_front() {
        if !out.insert(pid) {
            continue;
        }
        let parent_created = procs.get(&pid).map(|p| p.created).unwrap_or(0);
        for &child in children.get(&pid).map(Vec::as_slice).unwrap_or(&[]) {
            let child_created = procs.get(&child).map(|p| p.created).unwrap_or(0);
            if parent_created != 0 && child_created != 0 && child_created < parent_created {
                continue;
            }
            queue.push_back(child);
        }
    }
}

/// Top `n` programs (grouped by executable name, case-insensitively) plus Gridkeeper's share:
/// `agents` = the session roots' trees, `app` = the host's tree without them.
pub fn summarize(procs: &[ProcMem], host: u32, roots: &[u32], n: usize) -> Summary {
    let by_pid: HashMap<u32, &ProcMem> = procs.iter().map(|p| (p.pid, p)).collect();
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for p in procs {
        if p.ppid != 0 && p.ppid != p.pid {
            children.entry(p.ppid).or_default().push(p.pid);
        }
    }
    let mut agents = HashSet::new();
    for &r in roots {
        descendants(&by_pid, &children, r, &mut agents);
    }
    let mut app = HashSet::new();
    descendants(&by_pid, &children, host, &mut app);
    let bytes_of = |set: &HashSet<u32>| set.iter().filter_map(|pid| by_pid.get(pid)).map(|p| p.bytes).sum::<u64>();
    let agents_bytes = bytes_of(&agents);
    let app_bytes = bytes_of(&app.difference(&agents).copied().collect::<HashSet<u32>>());

    // name (lower case) -> consumer, plus the largest member's bytes for its pid.
    let mut groups: HashMap<String, (MemoryConsumer, u64)> = HashMap::new();
    for p in procs.iter().filter(|p| p.bytes > 0) {
        let g = groups.entry(p.name.to_lowercase()).or_insert_with(|| (MemoryConsumer { name: p.name.clone(), ..Default::default() }, 0));
        g.0.count += 1;
        g.0.bytes += p.bytes;
        if p.bytes > g.1 {
            g.1 = p.bytes;
            g.0.pid = p.pid;
        }
    }
    let mut top: Vec<MemoryConsumer> = groups.into_values().map(|(c, _)| c).collect();
    top.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
    top.truncate(n);
    Summary { top, agents_bytes, app_bytes }
}

// ---------------------------------------------------------------------------
// Runaways (pure)
// ---------------------------------------------------------------------------

/// Agents themselves (and console hosts): never stopped, even inside another pane's tree.
pub fn is_protected_exe(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let stem = n.strip_suffix(".exe").unwrap_or(&n);
    matches!(
        stem,
        "claude" | "codex" | "gemini" | "opencode" | "aider" | "hermes" | "amp" | "cursor-agent" | "goose" | "conhost" | "openconsole"
    )
}

/// Programs that only launch the real agent (Gridkeeper runs `.cmd` shims through `cmd.exe /d /c`).
fn is_launcher(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let stem = n.strip_suffix(".exe").unwrap_or(&n);
    matches!(stem, "cmd" | "sh" | "dash")
}

struct Index<'a> {
    by_pid: HashMap<u32, &'a ProcMem>,
    children: HashMap<u32, Vec<u32>>,
}

fn index(procs: &[ProcMem]) -> Index<'_> {
    let by_pid: HashMap<u32, &ProcMem> = procs.iter().map(|p| (p.pid, p)).collect();
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for p in procs {
        if p.ppid != 0 && p.ppid != p.pid {
            children.entry(p.ppid).or_default().push(p.pid);
        }
    }
    Index { by_pid, children }
}

impl Index<'_> {
    fn tree(&self, root: u32) -> HashSet<u32> {
        let mut out = HashSet::new();
        descendants(&self.by_pid, &self.children, root, &mut out);
        out
    }
    /// `pid` and its descendants, without descending into agent executables (another agent's tree
    /// is that agent's, not this process's). Same PID-reuse guard as `descendants`.
    fn subtree(&self, pid: u32) -> HashSet<u32> {
        let mut out = HashSet::new();
        if !self.by_pid.contains_key(&pid) {
            return out;
        }
        let mut queue = VecDeque::from([pid]);
        while let Some(cur) = queue.pop_front() {
            if !out.insert(cur) {
                continue;
            }
            let created = self.by_pid.get(&cur).map(|p| p.created).unwrap_or(0);
            for &child in self.children.get(&cur).map(Vec::as_slice).unwrap_or(&[]) {
                let Some(c) = self.by_pid.get(&child) else { continue };
                if is_protected_exe(&c.name) || (created != 0 && c.created != 0 && c.created < created) {
                    continue;
                }
                queue.push_back(child);
            }
        }
        out
    }
    /// The session's own process(es): the root, and when the root is a launcher shim (`cmd.exe` running
    /// an npm `.cmd`, `sh` running a script) its direct children too, since the agent itself (a `node.exe`
    /// running Claude Code's or Codex's JavaScript) is one level down.
    fn agent_pids(&self, root: u32) -> HashSet<u32> {
        let mut out = HashSet::from([root]);
        if self.by_pid.get(&root).is_some_and(|p| is_launcher(&p.name)) {
            let created = self.by_pid.get(&root).map(|p| p.created).unwrap_or(0);
            for &c in self.children.get(&root).map(Vec::as_slice).unwrap_or(&[]) {
                let cc = self.by_pid.get(&c).map(|p| p.created).unwrap_or(0);
                if created == 0 || cc == 0 || cc >= created {
                    out.insert(c);
                }
            }
        }
        out
    }
    fn bytes(&self, set: &HashSet<u32>) -> u64 {
        set.iter().filter_map(|pid| self.by_pid.get(pid)).map(|p| p.bytes).sum()
    }
}

/// The largest runaway over all `roots` (session id, root pid): a process inside a session's tree,
/// not the root and not an agent executable, whose own tree (it and its descendants, protected
/// executables left out) holds at least `min` bytes. Ties go to the lower pid.
pub fn find_runaway(procs: &[ProcMem], roots: &[(SessionId, u32)], min: u64) -> Option<Runaway> {
    let ix = index(procs);
    let mut best: Option<Runaway> = None;
    for (session, root) in roots {
        let tree = ix.tree(*root);
        let agent = ix.agent_pids(*root);
        for &pid in &tree {
            let Some(p) = ix.by_pid.get(&pid) else { continue };
            if agent.contains(&pid) || is_protected_exe(&p.name) {
                continue;
            }
            // A process's figure includes its descendants, so an outer process (npm, a shell running a
            // script) wins over the worker inside it and stopping it takes the whole run.
            let bytes = ix.bytes(&ix.subtree(pid));
            if bytes < min {
                continue;
            }
            let better = match &best {
                None => true,
                Some(b) => bytes > b.bytes || (bytes == b.bytes && pid < b.pid),
            };
            if better {
                best = Some(Runaway { session_id: session.clone(), pid, name: p.name.clone(), bytes, created: p.created });
            }
        }
    }
    best
}

/// The processes to stop for `runaway`, checked against a fresh walk: the pid must still be inside
/// `root`'s tree, not the root, not an agent, and (when both are known) created at the same time.
/// Returns its tree (protected executables left out), the runaway first.
pub fn stop_targets(procs: &[ProcMem], root: u32, pid: u32, created: u64) -> Option<Vec<u32>> {
    let ix = index(procs);
    if ix.agent_pids(root).contains(&pid) || !ix.tree(root).contains(&pid) {
        return None;
    }
    let p = ix.by_pid.get(&pid)?;
    if is_protected_exe(&p.name) || (created != 0 && p.created != 0 && created != p.created) {
        return None;
    }
    let mut rest: Vec<u32> = ix.subtree(pid).into_iter().filter(|q| *q != pid).collect();
    rest.sort_unstable();
    let mut out = vec![pid];
    out.extend(rest);
    Some(out)
}

// ---------------------------------------------------------------------------
// Platform
// ---------------------------------------------------------------------------

/// One reading: the limit and how much of it is free, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    pub limit: u64,
    pub free: u64,
}

// ---------------------------------------------------------------------------
// Page files (pure; read on Windows)
// ---------------------------------------------------------------------------

/// Size setting of one page file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageFileSize {
    /// Initial and maximum size in MiB, as typed under "Custom size".
    Custom { initial_mb: u64, max_mb: u64 },
    /// "System managed size" (`0 0`, no sizes, or the `?:` "manage all drives" entry).
    SystemManaged,
}

/// One entry of `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management\PagingFiles`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageFileSpec {
    /// Upper-case drive letter; `None` = `?:`, the system drive.
    pub drive: Option<char>,
    pub size: PageFileSize,
}

impl PageFileSpec {
    /// Windows can still extend this file when commit runs out.
    pub fn growable(&self) -> bool {
        match self.size {
            PageFileSize::Custom { initial_mb, max_mb } => max_mb > initial_mb,
            PageFileSize::SystemManaged => true,
        }
    }
}

/// Parse the `PagingFiles` REG_MULTI_SZ entries (`C:\pagefile.sys 16384 24576`, `C:\pagefile.sys 0 0`,
/// `C:\pagefile.sys`, `?:\pagefile.sys`). Blank entries are skipped; an empty list means no page file.
/// `None` when any entry is not understood, so the caller falls back to the plain reading.
pub fn parse_paging_files<S: AsRef<str>>(entries: &[S]) -> Option<Vec<PageFileSpec>> {
    let mut out = Vec::new();
    for entry in entries {
        let mut parts = entry.as_ref().split_whitespace();
        let Some(path) = parts.next() else { continue };
        let path = path.strip_prefix(r"\??\").unwrap_or(path);
        let mut chars = path.chars();
        let (letter, colon, sep) = (chars.next()?, chars.next()?, chars.next()?);
        if colon != ':' || !(sep == '\\' || sep == '/') {
            return None;
        }
        let drive = match letter {
            '?' => None,
            c if c.is_ascii_alphabetic() => Some(c.to_ascii_uppercase()),
            _ => return None,
        };
        let nums: Vec<u64> = parts.map(|p| p.parse().ok()).collect::<Option<_>>()?;
        let size = match nums.as_slice() {
            [] | [0, 0] => PageFileSize::SystemManaged,
            _ if drive.is_none() => return None, // `?:` never carries sizes
            [initial, max] => PageFileSize::Custom { initial_mb: *initial, max_mb: (*max).max(*initial) },
            _ => return None,
        };
        out.push(PageFileSpec { drive, size });
    }
    Some(out)
}

/// Maximum size of one page file in bytes. System-managed: "3 × RAM or 4 GB, whichever is larger. This
/// is then limited to the volume size ÷ 8" (Microsoft Learn, "How to determine the appropriate page file
/// size for 64-bit versions of Windows", table "System-managed page files").
pub fn page_file_max_bytes(size: PageFileSize, ram: u64, volume_total: Option<u64>) -> u64 {
    match size {
        PageFileSize::Custom { max_mb, .. } => max_mb.saturating_mul(MIB),
        PageFileSize::SystemManaged => {
            let max = ram.saturating_mul(3).max(4 * GIB);
            volume_total.map_or(max, |v| max.min(v / 8))
        }
    }
}

/// The reading with what the page files can still grow by. `limit` / `free` are `ullTotalPageFile` /
/// `ullAvailPageFile`, `ram` is `ullTotalPhys`; `files` = (maximum bytes, growable) per page file;
/// `disk_free` = free space on the volumes holding growable files (None = unknown). Without a growable
/// file the reading is returned unchanged; free never drops below the plain free commit.
pub fn effective_reading(limit: u64, free: u64, ram: u64, files: &[(u64, bool)], disk_free: Option<u64>) -> Reading {
    if !files.iter().any(|(_, growable)| *growable) {
        return Reading { limit, free };
    }
    // Page file space in the current limit (the limit is RAM + page files).
    let current = limit.saturating_sub(ram);
    let maximum: u64 = files.iter().map(|(max, _)| *max).sum();
    let mut headroom = maximum.saturating_sub(current);
    if let Some(d) = disk_free {
        headroom = headroom.min(d);
    }
    Reading { limit: limit.saturating_add(headroom), free: free.saturating_add(headroom) }
}

// TODO: the Toolhelp walk and process query below duplicate `diagnostics::plat`; share them.
#[cfg(windows)]
mod plat {
    use std::time::{Duration, Instant};

    use parking_lot::Mutex;

    use super::{ProcMem, Reading};
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, FILETIME, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_MULTI_SZ, RegGetValueW};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, TerminateProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    };

    pub const SUPPORTED: bool = true;

    /// The current commit figures, extended by what growable page files can still add.
    pub fn read() -> Option<Reading> {
        // SAFETY: `dwLength` is set as the API requires; the struct is a plain out-parameter.
        let m = unsafe {
            let mut m: MEMORYSTATUSEX = std::mem::zeroed();
            m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
            if GlobalMemoryStatusEx(&mut m) == 0 || m.ullTotalPageFile == 0 {
                return None;
            }
            m
        };
        let (limit, free, ram) = (m.ullTotalPageFile, m.ullAvailPageFile, m.ullTotalPhys);
        Some(match page_files(ram) {
            Some(pf) => super::effective_reading(limit, free, ram, &pf.files, pf.disk_free),
            None => Reading { limit, free },
        })
    }

    /// Page file maxima and the free space they may grow into (one registry read + one disk query per
    /// volume).
    #[derive(Clone)]
    struct PageFiles {
        files: Vec<(u64, bool)>,
        disk_free: Option<u64>,
    }

    /// The page file setting changes rarely (and only takes effect after a restart); free disk space
    /// matters only roughly. Both are re-read at most once a minute.
    const PAGE_FILE_TTL: Duration = Duration::from_secs(60);

    fn page_files(ram: u64) -> Option<PageFiles> {
        static CACHE: Mutex<Option<(Instant, Option<PageFiles>)>> = Mutex::new(None);
        let mut cache = CACHE.lock();
        if let Some((at, pf)) = cache.as_ref() {
            if at.elapsed() < PAGE_FILE_TTL {
                return pf.clone();
            }
        }
        let pf = read_page_files(ram);
        *cache = Some((Instant::now(), pf.clone()));
        pf
    }

    fn read_page_files(ram: u64) -> Option<PageFiles> {
        let specs = super::parse_paging_files(&paging_files_value()?)?;
        let system_drive = std::env::var("SystemDrive").ok().and_then(|d| d.chars().next()).map(|c| c.to_ascii_uppercase()).unwrap_or('C');
        let mut files = Vec::with_capacity(specs.len());
        let mut growable_drives: Vec<char> = Vec::new();
        let mut disk_free = Some(0u64);
        for s in &specs {
            let drive = s.drive.unwrap_or(system_drive);
            let disk = disk_space(drive);
            files.push((super::page_file_max_bytes(s.size, ram, disk.map(|d| d.0)), s.growable()));
            if s.growable() && !growable_drives.contains(&drive) {
                growable_drives.push(drive);
                disk_free = match (disk_free, disk) {
                    (Some(sum), Some((_, free))) => Some(sum + free),
                    _ => None,
                };
            }
        }
        Some(PageFiles { files, disk_free })
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// `PagingFiles` (REG_MULTI_SZ) as strings; None when it cannot be read.
    fn paging_files_value() -> Option<Vec<String>> {
        let key = wide(r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management");
        let name = wide("PagingFiles");
        let mut bytes: u32 = 0;
        // SAFETY: size query with a null buffer; both strings are NUL-terminated and outlive the calls.
        let rc = unsafe {
            RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), name.as_ptr(), RRF_RT_REG_MULTI_SZ, std::ptr::null_mut(), std::ptr::null_mut(), &mut bytes)
        };
        if rc != ERROR_SUCCESS || bytes == 0 || bytes > 64 * 1024 {
            return None;
        }
        let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
        let mut len = (buf.len() * 2) as u32;
        // SAFETY: `buf` holds `len` bytes; RegGetValueW writes at most that many and NUL-terminates.
        let rc = unsafe {
            RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), name.as_ptr(), RRF_RT_REG_MULTI_SZ, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut len)
        };
        if rc != ERROR_SUCCESS {
            return None;
        }
        buf.truncate((len as usize / 2).min(buf.len()));
        Some(buf.split(|&c| c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect())
    }

    /// (total, free) bytes of a volume, by drive letter.
    fn disk_space(drive: char) -> Option<(u64, u64)> {
        let root = wide(&format!("{drive}:\\"));
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        // SAFETY: NUL-terminated root path; plain out-parameters.
        let ok = unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut avail, &mut total, &mut free) } != 0;
        ok.then_some((total, free))
    }

    fn name(wide: &[u16]) -> String {
        let len = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
        String::from_utf16_lossy(&wide[..len])
    }

    /// Private bytes (commit charge) and creation time; None when the process cannot be opened
    /// (protected / elevated processes).
    fn query(pid: u32) -> Option<(u64, u64)> {
        // SAFETY: plain Win32 calls on a handle we own and close; out-params are zero-initialized
        // structs of the documented size (`PROCESS_MEMORY_COUNTERS_EX` starts with the base struct).
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return None;
            }
            let mut mem: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
            mem.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
            let mem_ok = K32GetProcessMemoryInfo(h, &mut mem as *mut _ as *mut PROCESS_MEMORY_COUNTERS, mem.cb) != 0;
            let (mut c, mut e, mut k, mut u): (FILETIME, FILETIME, FILETIME, FILETIME) = std::mem::zeroed();
            let created = if GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) != 0 {
                ((c.dwHighDateTime as u64) << 32) | c.dwLowDateTime as u64
            } else {
                0
            };
            CloseHandle(h);
            mem_ok.then_some((mem.PrivateUsage as u64, created))
        }
    }

    /// Terminate one process. False when it could not be opened (gone, or not ours to stop).
    pub fn terminate(pid: u32) -> bool {
        // SAFETY: the handle is checked for null and closed after use.
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if h.is_null() {
                return false;
            }
            let ok = TerminateProcess(h, 1) != 0;
            CloseHandle(h);
            ok
        }
    }

    pub fn processes() -> Vec<ProcMem> {
        let mut out = Vec::with_capacity(512);
        // SAFETY: standard Toolhelp enumeration; `dwSize` is initialized as the API requires and the
        // snapshot handle is closed before returning.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE || snap.is_null() {
                return out;
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut ok = Process32FirstW(snap, &mut entry);
            while ok != 0 {
                out.push(ProcMem { pid: entry.th32ProcessID, ppid: entry.th32ParentProcessID, name: name(&entry.szExeFile), bytes: 0, created: 0 });
                ok = Process32NextW(snap, &mut entry);
            }
            CloseHandle(snap);
        }
        for p in &mut out {
            if p.pid == 0 {
                continue; // System Idle Process
            }
            if let Some((bytes, created)) = query(p.pid) {
                p.bytes = bytes;
                p.created = created;
            }
        }
        out
    }

    /// The emergency reserve: committed address space, never touched. Stored as an address so the
    /// monitor state stays `Send`.
    #[derive(Default)]
    pub struct Reserve(Option<usize>);

    impl Reserve {
        pub fn held(&self) -> bool {
            self.0.is_some()
        }

        pub fn acquire(&mut self) -> bool {
            if self.0.is_none() {
                // SAFETY: a fresh private allocation; the address is only ever passed back to VirtualFree.
                let p = unsafe { VirtualAlloc(std::ptr::null(), super::RESERVE_BYTES, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) };
                if !p.is_null() {
                    self.0 = Some(p as usize);
                }
            }
            self.0.is_some()
        }

        pub fn release(&mut self) {
            if let Some(p) = self.0.take() {
                // SAFETY: `p` is the base address VirtualAlloc returned and is released exactly once.
                unsafe { VirtualFree(p as *mut core::ffi::c_void, 0, MEM_RELEASE) };
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod plat {
    use super::{ProcMem, Reading};
    use crate::procs::{self, Detail};
    use sysinfo::{MemoryRefreshKind, System};

    pub const SUPPORTED: bool = true;

    /// Available RAM + free swap against RAM + swap: what the kernel can still hand out before the
    /// OOM killer runs.
    pub fn read() -> Option<Reading> {
        let mut sys = System::new();
        sys.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram().with_swap());
        let limit = sys.total_memory().saturating_add(sys.total_swap());
        (limit > 0).then(|| Reading { limit, free: sys.available_memory().saturating_add(sys.free_swap()) })
    }

    pub fn terminate(pid: u32) -> bool {
        std::process::Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    pub fn processes() -> Vec<ProcMem> {
        procs::snapshot(Detail::Usage, false)
            .into_iter()
            .filter(|r| !r.zombie)
            .map(|r| ProcMem { pid: r.pid, ppid: r.ppid, name: r.name, bytes: r.rss, created: r.start_time })
            .collect()
    }

    /// Linux overcommits: untouched memory reserves nothing, so there is no reserve.
    #[derive(Default)]
    pub struct Reserve;

    impl Reserve {
        pub fn held(&self) -> bool {
            false
        }
        pub fn acquire(&mut self) -> bool {
            false
        }
        pub fn release(&mut self) {}
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod plat {
    use super::{ProcMem, Reading};

    /// macOS: swap grows on demand, there is no fixed limit to warn about (see the module docs).
    pub const SUPPORTED: bool = false;

    pub fn read() -> Option<Reading> {
        None
    }

    pub fn processes() -> Vec<ProcMem> {
        Vec::new()
    }

    pub fn terminate(_pid: u32) -> bool {
        false
    }

    #[derive(Default)]
    pub struct Reserve;

    impl Reserve {
        pub fn held(&self) -> bool {
            false
        }
        pub fn acquire(&mut self) -> bool {
            false
        }
        pub fn release(&mut self) {}
    }
}

// ---------------------------------------------------------------------------
// Monitor
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Monitor {
    /// None until the first reading.
    level: Option<MemoryLevel>,
    reserve: plat::Reserve,
    /// When the guard last stopped a runaway by itself.
    last_auto_stop: Option<std::time::Instant>,
}

static MONITOR: Mutex<Option<Monitor>> = Mutex::new(None);

/// One reading through the level machine. Returns the reading, the new level and whether it changed.
/// The reserve is released before anything else happens on entering `critical`.
fn step() -> Option<(Reading, MemoryLevel, bool)> {
    let reading = plat::read()?;
    let mut guard = MONITOR.lock();
    let m = guard.get_or_insert_with(Monitor::default);
    let first = m.level.is_none();
    let prev = m.level.unwrap_or_default();
    let level = next_level(prev, reading.free, reading.limit);
    m.level = Some(level);
    match level {
        MemoryLevel::Critical => m.reserve.release(),
        // Taken at startup unless already critical, then only once memory has fully recovered (the
        // hysteresis keeps this from alternating with the release).
        MemoryLevel::Low if first => {
            m.reserve.acquire();
        }
        MemoryLevel::Ok => {
            m.reserve.acquire();
        }
        MemoryLevel::Low => {}
    }
    Some((reading, level, first || level != prev))
}

fn reserve_held() -> bool {
    MONITOR.lock().as_ref().is_some_and(|m| m.reserve.held())
}

/// Ordering of statuses (events and `memory_status` alike); the frontend keeps the highest.
static SEQ: AtomicU64 = AtomicU64::new(0);

/// The full status for `level`; the process walk only runs when the level is not `ok`.
fn build_status(app: &AppHandle, reading: Reading, level: MemoryLevel) -> MemoryStatus {
    let t = thresholds(reading.limit);
    let mut status = MemoryStatus {
        seq: SEQ.fetch_add(1, Ordering::Relaxed) + 1,
        supported: true,
        level,
        limit_bytes: reading.limit,
        free_bytes: reading.free,
        low_bytes: t.low,
        critical_bytes: t.critical,
        reserve_held: reserve_held(),
        ..Default::default()
    };
    if level != MemoryLevel::Ok {
        let roots = session_roots(app);
        let pids: Vec<u32> = roots.iter().map(|(_, pid)| *pid).collect();
        let procs = plat::processes();
        let s = summarize(&procs, std::process::id(), &pids, TOP_N);
        status.top = s.top;
        status.agents_bytes = Some(s.agents_bytes);
        status.app_bytes = Some(s.app_bytes);
        status.runaway = find_runaway(&procs, &roots, RUNAWAY_MIN);
    }
    status
}

/// (free, limit) of commit right now, with growable page files counted (the gate helper's reading).
pub fn commit_reading() -> Option<(u64, u64)> {
    plat::read().map(|r| (r.free, r.limit))
}

/// Live sessions' root processes.
fn session_roots(app: &AppHandle) -> Vec<(SessionId, u32)> {
    app.try_state::<crate::state::AppCtx>().map(|ctx| ctx.sessions.root_pids()).unwrap_or_default()
}

/// Stop `pid` (and its tree) if it is still a runaway of `session`: checked against a fresh walk.
fn stop_runaway(app: &AppHandle, session: &str, pid: u32, created: u64) -> AppResult<Runaway> {
    let root = session_roots(app)
        .into_iter()
        .find(|(id, _)| id == session)
        .map(|(_, p)| p)
        .ok_or_else(|| AppError::Invalid("That session is no longer running".into()))?;
    let procs = plat::processes();
    let targets = stop_targets(&procs, root, pid, created)
        .ok_or_else(|| AppError::Invalid("That process has already exited or is not part of the session".into()))?;
    let ix = index(&procs);
    let set: HashSet<u32> = targets.iter().copied().collect();
    let info = Runaway {
        session_id: session.to_string(),
        pid,
        name: ix.by_pid.get(&pid).map(|p| p.name.clone()).unwrap_or_default(),
        bytes: ix.bytes(&set),
        created,
    };
    let stopped = targets.iter().filter(|p| plat::terminate(**p)).count();
    if stopped == 0 {
        return Err(AppError::Invalid(format!("Could not stop {} (pid {pid})", info.name)));
    }
    Ok(info)
}

/// The session's agent kind, when it is running.
fn session_agent(app: &AppHandle, session: &str) -> Option<AgentKind> {
    let ctx = app.try_state::<crate::state::AppCtx>()?;
    ctx.sessions
        .list()
        .into_iter()
        .find(|s| s.id == session && matches!(s.state, SessionState::Starting | SessionState::Running))
        .map(|s| s.agent)
}

/// At `critical`, with `memory_auto_stop` on: stop the runaway named in `status` when it runs in a Claude
/// or Codex pane and the last automatic stop was at least [`AUTO_STOP_GAP`] ago.
fn auto_stop(app: &AppHandle, status: &MemoryStatus) {
    if status.level != MemoryLevel::Critical {
        return;
    }
    let Some(r) = status.runaway.as_ref() else { return };
    let enabled = app.try_state::<crate::state::AppCtx>().is_some_and(|ctx| ctx.store.settings().memory_auto_stop);
    // Agent panes only: in a shell or a custom-command pane the user started the process by hand.
    if !enabled || !session_agent(app, &r.session_id).is_some_and(|k| matches!(k, AgentKind::Claude | AgentKind::Codex)) {
        return;
    }
    {
        let mut guard = MONITOR.lock();
        let m = guard.get_or_insert_with(Monitor::default);
        if m.last_auto_stop.is_some_and(|t| t.elapsed() < AUTO_STOP_GAP) {
            return;
        }
        m.last_auto_stop = Some(std::time::Instant::now());
    }
    match stop_runaway(app, &r.session_id, r.pid, r.created) {
        Ok(stopped) => {
            tracing::warn!(
                session = %stopped.session_id,
                pid = stopped.pid,
                name = %stopped.name,
                mib = stopped.bytes / MIB,
                "memory critical: stopped the largest process an agent started"
            );
            let _ = app.emit(EVT_MEMORY_STOPPED, &RunawayStopped { runaway: stopped, auto: true });
        }
        Err(e) => tracing::warn!(error = %e, pid = r.pid, "memory critical: could not stop the runaway"),
    }
}

/// Stop a runaway named in a status (the banner's "Stop it").
#[tauri::command]
pub async fn memory_stop_process(app: AppHandle, session_id: String, pid: u32, created: u64) -> AppResult<Runaway> {
    let handle = app.clone();
    let stopped = tauri::async_runtime::spawn_blocking(move || stop_runaway(&handle, &session_id, pid, created))
        .await
        .map_err(|e| AppError::Other(format!("stop task failed: {e}")))??;
    tracing::info!(pid = stopped.pid, name = %stopped.name, mib = stopped.bytes / MIB, "stopped a runaway on request");
    let _ = app.emit(EVT_MEMORY_STOPPED, &RunawayStopped { runaway: stopped.clone(), auto: false });
    Ok(stopped)
}

/// Whether a reading is sent to the frontend: on every level change (back to `ok` included) and on
/// every reading while the level is not `ok`, so the banner's figures are at most one tick old.
pub fn should_emit(level: MemoryLevel, changed: bool) -> bool {
    changed || level != MemoryLevel::Ok
}

fn tick(app: &AppHandle) {
    let Some((reading, level, changed)) = step() else { return };
    if !should_emit(level, changed) {
        return;
    }
    let status = build_status(app, reading, level);
    if changed {
        let top: Vec<String> = status.top.iter().map(|c| format!("{} x{} {} MiB", c.name, c.count, c.bytes / MIB)).collect();
        tracing::info!(
            ?level,
            free_mib = reading.free / MIB,
            limit_mib = reading.limit / MIB,
            agents_mib = status.agents_bytes.map(|b| b / MIB),
            reserve_held = status.reserve_held,
            top = %top.join(", "),
            "memory level"
        );
    }
    if let Err(e) = app.emit(EVT_MEMORY_STATUS, &status) {
        tracing::warn!(error = %e, "could not emit memory-status");
    }
    auto_stop(app, &status);
}

/// Start the monitor thread (once, from `setup`). No-op where the guard is unsupported.
pub fn start(app: AppHandle) {
    if !plat::SUPPORTED {
        return;
    }
    let spawned = std::thread::Builder::new().name("memguard".into()).spawn(move || {
        loop {
            // A panic in one reading must not end the guard (or, with unwind, anything else).
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tick(&app))).is_err() {
                tracing::warn!("memory guard reading panicked");
            }
            std::thread::sleep(TICK);
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "memory guard thread did not start");
    }
}

/// Current status: a fresh reading with the monitor's level (hysteresis included). For the frontend's
/// initial read only; afterwards `memory-status` events carry every update.
#[tauri::command]
pub async fn memory_status(app: AppHandle) -> AppResult<MemoryStatus> {
    tauri::async_runtime::spawn_blocking(move || {
        let Some(reading) = plat::read() else { return MemoryStatus::default() };
        let level = MONITOR.lock().as_ref().and_then(|m| m.level);
        let level = match level {
            Some(l) => l,
            // Asked before the thread's first reading: take that reading here.
            None => step().map(|(_, l, _)| l).unwrap_or_default(),
        };
        build_status(&app, reading, level)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use MemoryLevel::{Critical, Low, Ok};

    const LIMIT: u64 = 40 * GIB; // the 16 GB RAM + 24 GB page file machine

    #[test]
    fn thresholds_floors_percentages_and_caps() {
        assert_eq!(thresholds(LIMIT), Thresholds { low: 2 * GIB, critical: GIB });
        // Large machine: the percentages win.
        assert_eq!(thresholds(200 * GIB), Thresholds { low: 10 * GIB, critical: 5 * GIB });
        // Tiny VM: capped at a quarter / an eighth of the limit.
        assert_eq!(thresholds(4 * GIB), Thresholds { low: GIB, critical: GIB / 2 });
    }

    #[test]
    fn levels_go_down_immediately() {
        assert_eq!(next_level(Ok, 3 * GIB, LIMIT), Ok);
        assert_eq!(next_level(Ok, 2 * GIB - 1, LIMIT), Low);
        assert_eq!(next_level(Ok, GIB - 1, LIMIT), Critical);
        assert_eq!(next_level(Low, GIB - 1, LIMIT), Critical);
        assert_eq!(next_level(Ok, 0, LIMIT), Critical);
    }

    #[test]
    fn levels_come_back_with_hysteresis() {
        // Low stays low just above the threshold, recovers past threshold + margin.
        assert_eq!(next_level(Low, 2 * GIB, LIMIT), Low);
        assert_eq!(next_level(Low, 2 * GIB + RECOVER_MARGIN - 1, LIMIT), Low);
        assert_eq!(next_level(Low, 2 * GIB + RECOVER_MARGIN, LIMIT), Ok);
        // Critical: back to low past critical + margin, to ok past low + margin.
        assert_eq!(next_level(Critical, GIB, LIMIT), Critical);
        assert_eq!(next_level(Critical, GIB + RECOVER_MARGIN - 1, LIMIT), Critical);
        assert_eq!(next_level(Critical, GIB + RECOVER_MARGIN, LIMIT), Low);
        assert_eq!(next_level(Critical, 2 * GIB + RECOVER_MARGIN, LIMIT), Ok);
    }

    #[test]
    fn hovering_at_a_threshold_does_not_flap() {
        let mut level = Ok;
        let mut changes = 0;
        for i in 0..100u64 {
            // ±64 MiB around the low threshold.
            let free = if i % 2 == 0 { 2 * GIB - 64 * MIB } else { 2 * GIB + 64 * MIB };
            let next = next_level(level, free, LIMIT);
            if next != level {
                changes += 1;
            }
            level = next;
        }
        assert_eq!(level, Low);
        assert_eq!(changes, 1);
    }

    fn p(pid: u32, ppid: u32, name: &str, mib: u64, created: u64) -> ProcMem {
        ProcMem { pid, ppid, name: name.into(), bytes: mib * MIB, created }
    }

    #[test]
    fn summary_groups_by_name_and_attributes_trees() {
        let procs = vec![
            p(4, 0, "System", 0, 1),
            p(100, 4, "gridkeeper.exe", 80, 10),
            p(101, 100, "msedgewebview2.exe", 300, 11),
            p(102, 100, "conhost.exe", 10, 12),
            p(200, 100, "pwsh.exe", 60, 20), // session 1 root
            p(201, 200, "claude.exe", 700, 21),
            p(300, 100, "pwsh.exe", 60, 30), // session 2 root
            p(301, 300, "CLAUDE.EXE", 600, 31),
            p(302, 300, "node.exe", 100, 32),
            p(400, 4, "chrome.exe", 500, 40),
            p(401, 400, "chrome.exe", 400, 41),
            // Pid reuse: claims session 1's root as parent but was created before it.
            p(500, 200, "old.exe", 900, 5),
        ];
        let s = summarize(&procs, 100, &[200, 300], 3);
        let names: Vec<(&str, u32, u32, u64)> = s.top.iter().map(|c| (c.name.as_str(), c.pid, c.count, c.bytes / MIB)).collect();
        // Equal totals sort by name.
        assert_eq!(names, vec![("claude.exe", 201, 2, 1300), ("chrome.exe", 400, 2, 900), ("old.exe", 500, 1, 900)]);
        assert_eq!(s.agents_bytes / MIB, 60 + 700 + 60 + 600 + 100);
        assert_eq!(s.app_bytes / MIB, 80 + 300 + 10);
    }

    #[test]
    fn runaway_is_the_largest_process_tree_an_agent_started() {
        let procs = vec![
            p(100, 4, "gridkeeper.exe", 80, 10),
            p(200, 100, "claude.exe", 900, 20), // session a root: never a runaway itself
            p(201, 200, "node.exe", 300, 21),   // an MCP server: under the floor
            p(202, 200, "bash.exe", 5, 22),     // a Bash tool call running a test suite
            p(203, 202, "python.exe", 1500, 23),
            p(204, 203, "python.exe", 700, 24),
            p(300, 100, "pwsh.exe", 60, 30), // session b root
            p(301, 300, "claude.exe", 2500, 31), // an agent inside a shell pane: protected
            p(302, 301, "node.exe", 1200, 32),
            // Pid reuse: claims session a's root as parent but was created before it.
            p(500, 200, "old.exe", 9000, 5),
        ];
        let roots = vec![("a".to_string(), 200), ("b".to_string(), 300)];
        let r = find_runaway(&procs, &roots, GIB).unwrap();
        // bash.exe's tree (5 + 1500 + 700) beats the python inside it and the node under the shell pane's claude.
        assert_eq!((r.session_id.as_str(), r.pid, r.name.as_str(), r.bytes / MIB), ("a", 202, "bash.exe", 2205));
        assert_eq!(r.created, 22);
        // Nothing big enough: none.
        assert_eq!(find_runaway(&procs, &roots, 10 * GIB), None);
        // The node under b's claude is found when it is the only one (claude itself is skipped).
        let only_b = vec![("b".to_string(), 300)];
        assert_eq!(find_runaway(&procs, &only_b, GIB).map(|r| r.pid), Some(302));
    }

    #[test]
    fn an_agent_behind_a_launcher_shim_is_never_the_runaway() {
        // Claude Code from npm: cmd.exe /c claude.cmd -> node.exe (the agent) -> bash -> python.
        let procs = vec![
            p(100, 4, "cmd.exe", 5, 10),
            p(101, 100, "node.exe", 900, 11),
            p(102, 101, "bash.exe", 5, 12),
            p(103, 102, "python.exe", 1500, 13),
        ];
        let roots = vec![("a".to_string(), 100)];
        assert_eq!(find_runaway(&procs, &roots, GIB).map(|r| r.pid), Some(102));
        assert_eq!(stop_targets(&procs, 100, 101, 11), None, "the agent behind the shim");
        assert_eq!(stop_targets(&procs, 100, 102, 12), Some(vec![102, 103]));
    }

    #[test]
    fn stop_targets_check_the_fresh_walk() {
        let procs = vec![
            p(200, 100, "claude.exe", 900, 20),
            p(202, 200, "bash.exe", 5, 22),
            p(203, 202, "python.exe", 1500, 23),
            p(205, 202, "codex.exe", 400, 25), // an agent started from the script: left alone
            p(206, 205, "node.exe", 300, 26),
            p(300, 100, "pwsh.exe", 60, 30),
        ];
        assert_eq!(stop_targets(&procs, 200, 202, 22), Some(vec![202, 203]));
        assert_eq!(stop_targets(&procs, 200, 202, 99), None, "pid reused since the status");
        assert_eq!(stop_targets(&procs, 200, 200, 20), None, "never the root");
        assert_eq!(stop_targets(&procs, 300, 202, 22), None, "not in that session");
        assert_eq!(stop_targets(&procs, 200, 205, 25), None, "never an agent");
        assert_eq!(stop_targets(&procs, 200, 999, 0), None, "gone");
        assert!(is_protected_exe("Claude.EXE") && is_protected_exe("codex") && !is_protected_exe("node.exe"));
    }

    #[test]
    fn summary_handles_missing_roots_and_cycles() {
        let procs = vec![p(10, 11, "a", 1, 0), p(11, 10, "b", 2, 0)];
        let s = summarize(&procs, 999, &[10, 12345], 5);
        assert_eq!(s.agents_bytes / MIB, 3);
        assert_eq!(s.app_bytes, 0);
        assert_eq!(s.top.len(), 2);
    }

    #[test]
    fn emits_on_changes_and_every_reading_while_short() {
        assert!(!should_emit(Ok, false));
        assert!(should_emit(Ok, true)); // back to ok
        assert!(should_emit(Low, false));
        assert!(should_emit(Critical, false));
    }

    fn spec(drive: Option<char>, size: PageFileSize) -> PageFileSpec {
        PageFileSpec { drive, size }
    }

    #[test]
    fn paging_files_parser() {
        use PageFileSize::{Custom, SystemManaged};
        // Custom size, as on the 16 GB machine (and its lower-case drive letter).
        assert_eq!(
            parse_paging_files(&[r"c:\pagefile.sys 16384 24576"]),
            Some(vec![spec(Some('C'), Custom { initial_mb: 16384, max_mb: 24576 })])
        );
        // Fixed (initial = max) is not growable.
        let fixed = parse_paging_files(&[r"C:\pagefile.sys 24576 24576"]).unwrap();
        assert!(!fixed[0].growable());
        // System managed: "0 0", no sizes, and the "all drives" `?:` entry.
        assert_eq!(parse_paging_files(&[r"D:\pagefile.sys 0 0"]), Some(vec![spec(Some('D'), SystemManaged)]));
        assert_eq!(parse_paging_files(&[r"E:\pagefile.sys"]), Some(vec![spec(Some('E'), SystemManaged)]));
        assert_eq!(parse_paging_files(&[r"?:\pagefile.sys"]), Some(vec![spec(None, SystemManaged)]));
        assert!(parse_paging_files(&[r"?:\pagefile.sys"]).unwrap()[0].growable());
        // Several files, blank entries skipped, NT prefix accepted; max below initial means initial.
        assert_eq!(
            parse_paging_files(&[r"C:\pagefile.sys 4096 8192", "", r"\??\D:\pagefile.sys 0 0", r"F:\pagefile.sys 2048 1024"]),
            Some(vec![
                spec(Some('C'), Custom { initial_mb: 4096, max_mb: 8192 }),
                spec(Some('D'), SystemManaged),
                spec(Some('F'), Custom { initial_mb: 2048, max_mb: 2048 }),
            ])
        );
        // No page file at all.
        assert_eq!(parse_paging_files::<&str>(&[]), Some(vec![]));
        // Garbage: anything not understood falls back to the plain reading.
        for bad in [r"pagefile.sys 0 0", r"C:pagefile.sys", r"C:\pagefile.sys big 10", r"C:\pagefile.sys 1024", r"C:\pagefile.sys 1 2 3", r"1:\pagefile.sys", r"?:\pagefile.sys 1024 2048", "\u{1F4A5}"] {
            assert_eq!(parse_paging_files(&[bad]), None, "{bad}");
        }
        assert_eq!(parse_paging_files(&[r"C:\pagefile.sys 0 0", "garbage"]), None);
    }

    #[test]
    fn page_file_maximum() {
        let ram = 16 * GIB;
        assert_eq!(page_file_max_bytes(PageFileSize::Custom { initial_mb: 16384, max_mb: 24576 }, ram, None), 24 * GIB);
        // System managed: 3 × RAM, at least 4 GB, at most volume / 8.
        assert_eq!(page_file_max_bytes(PageFileSize::SystemManaged, ram, None), 48 * GIB);
        assert_eq!(page_file_max_bytes(PageFileSize::SystemManaged, ram, Some(1024 * GIB)), 48 * GIB);
        assert_eq!(page_file_max_bytes(PageFileSize::SystemManaged, ram, Some(256 * GIB)), 32 * GIB);
        assert_eq!(page_file_max_bytes(PageFileSize::SystemManaged, GIB, None), 4 * GIB);
    }

    #[test]
    fn effective_reading_adds_growth_headroom() {
        let ram = 16 * GIB;
        // Fixed page file: unchanged.
        assert_eq!(effective_reading(40 * GIB, GIB, ram, &[(24 * GIB, false)], Some(100 * GIB)), Reading { limit: 40 * GIB, free: GIB });
        // No page file: unchanged.
        assert_eq!(effective_reading(ram, GIB, ram, &[], None), Reading { limit: ram, free: GIB });
        // 16384 → 24576 MB, currently at 16 GB: 8 GB more to come.
        assert_eq!(effective_reading(32 * GIB, GIB, ram, &[(24 * GIB, true)], Some(100 * GIB)), Reading { limit: 40 * GIB, free: 9 * GIB });
        // Already grown to its maximum: as before.
        assert_eq!(effective_reading(40 * GIB, GIB, ram, &[(24 * GIB, true)], Some(100 * GIB)), Reading { limit: 40 * GIB, free: GIB });
        // The disk is nearly full: growth is bounded by its free space.
        assert_eq!(effective_reading(32 * GIB, GIB, ram, &[(24 * GIB, true)], Some(2 * GIB)), Reading { limit: 34 * GIB, free: 3 * GIB });
        // System managed (48 GB maximum) next to a fixed one, currently 8 + 4 GB.
        assert_eq!(
            effective_reading(28 * GIB, GIB / 2, ram, &[(48 * GIB, true), (4 * GIB, false)], None),
            Reading { limit: 68 * GIB, free: 40 * GIB + GIB / 2 }
        );
        // Free never drops below the plain reading, even with odd figures (limit below RAM).
        let r = effective_reading(10 * GIB, GIB, ram, &[(4 * GIB, true)], None);
        assert!(r.free >= GIB && r.limit >= 10 * GIB, "{r:?}");
    }

    #[cfg(windows)]
    #[test]
    fn windows_reading_and_reserve() {
        let r = plat::read().expect("GlobalMemoryStatusEx");
        assert!(r.limit > 0 && r.free <= r.limit, "{r:?}");
        eprintln!("effective commit: {} MiB free of {} MiB", r.free / MIB, r.limit / MIB);
        let mut reserve = plat::Reserve::default();
        if reserve.acquire() {
            assert!(reserve.held());
            reserve.release();
        }
        assert!(!reserve.held());
        let me = std::process::id();
        let procs = plat::processes();
        let mine = procs.iter().find(|p| p.pid == me).expect("own pid listed");
        assert!(mine.bytes > 0 && mine.created > 0, "{mine:?}");
    }
}

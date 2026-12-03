//! UI hang watchdog (Windows): recover the main window when its UI thread waits on a stalled
//! WebView2 process.
//!
//! The page lives in child windows owned by WebView2's own processes. Some window operations
//! (resize, focus, activation) send messages across that process boundary synchronously, so when a
//! WebView2 process stops pumping messages (in practice: thrashing while the machine is out of
//! commit) the UI thread waits on it and Windows reports Gridkeeper as Not Responding (WER
//! `AppHangXProcB1`, "waiting on msedgewebview2.exe"). `webview_guard`'s ProcessFailed handler runs
//! on that same blocked thread, so it never gets the chance to recover.
//!
//! - **Sampling.** One thread reads the UI thread's wait chain every [`TICK`] (Wait Chain
//!   Traversal, the API WER uses for hang reports; in-process only, about a millisecond).
//! - **Decision** ([`Tracker`], pure, unit-tested). When the UI thread is blocked on a thread of
//!   another process for [`STALL_SAMPLES`] consecutive samples (~16 s) and that process belongs to
//!   this app's WebView2 tree, recover. A long wait on any other process is logged once.
//! - **Recovery.** Terminate this app's WebView2 processes (the browser process, a direct child of
//!   this one, and its WebView2 descendants). The blocked call returns, WebView2 reports
//!   BROWSER_PROCESS_EXITED and `webview_guard` rebuilds the window. Sessions live in this process
//!   and keep running; the page re-attaches to them. Native browser panes go with the window, as on
//!   any rebuild. The agent browser (msedge / chrome) is a different executable and is not touched.
//! - **Quiet periods.** Nothing happens while `webview_guard` rebuilds, for [`COOLDOWN`] after a
//!   recovery, or across a gap of more than [`GAP`] between samples (sleep / resume).
//!
//! macOS / Linux: `start` does nothing.

use std::time::{Duration, Instant};

/// Sampling interval.
pub const TICK: Duration = Duration::from_secs(2);
/// Consecutive samples blocked on the same process before acting (~16 s; Windows already shows
/// "Not Responding" after 5 s, but a busy WebView2 can legitimately take a few seconds).
pub const STALL_SAMPLES: u32 = 8;
/// No new recovery this long after one: the rebuild itself needs a few seconds.
pub const COOLDOWN: Duration = Duration::from_secs(60);
/// A gap this long between two samples means the machine slept: start counting again.
pub const GAP: Duration = Duration::from_secs(10);

/// One reading of the UI thread's wait chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// Running, idle, or waiting on something inside this process.
    Free,
    /// Blocked on a thread of another process.
    OnProcess(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    None,
    /// Terminate this app's WebView2 tree; `pid` is the process the UI thread waits on.
    Recover { pid: u32 },
    /// Blocked on a process that is not part of the WebView2 tree: log once, do nothing.
    Report { pid: u32 },
}

#[derive(Default)]
pub struct Tracker {
    target: Option<u32>,
    streak: u32,
    reported: bool,
    last: Option<Instant>,
    quiet_until: Option<Instant>,
}

impl Tracker {
    /// Feed one sample. `rebuilding`: `webview_guard` is rebuilding the window right now.
    /// `is_webview`: whether a pid belongs to this app's WebView2 tree (only asked once the streak
    /// is long enough, because it costs a process walk).
    pub fn feed(&mut self, now: Instant, wait: Wait, rebuilding: bool, is_webview: impl FnOnce(u32) -> bool) -> Action {
        let slept = self.last.is_some_and(|t| now.saturating_duration_since(t) > GAP);
        self.last = Some(now);
        let quiet = rebuilding || self.quiet_until.is_some_and(|t| now < t);
        let Wait::OnProcess(pid) = wait else {
            self.target = None;
            self.streak = 0;
            self.reported = false;
            return Action::None;
        };
        if slept || quiet || self.target != Some(pid) {
            self.target = Some(pid);
            self.streak = 0;
            self.reported = false;
        }
        if quiet {
            return Action::None;
        }
        self.streak += 1;
        if self.streak < STALL_SAMPLES {
            return Action::None;
        }
        if is_webview(pid) {
            self.streak = 0;
            self.quiet_until = Some(now + COOLDOWN);
            Action::Recover { pid }
        } else if !self.reported {
            self.reported = true;
            Action::Report { pid }
        } else {
            Action::None
        }
    }
}

/// One row of the process table.
#[derive(Clone, Debug)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub is_webview: bool,
    /// Creation time (FILETIME units); 0 if unknown.
    pub created: u64,
}

/// This app's WebView2 processes: WebView2 children of `host`, then their WebView2 descendants,
/// parents before children. A process created before its parent is skipped (the parent pid was
/// reused, so it is not really a descendant).
pub fn webview_tree(procs: &[Proc], host: u32, host_created: u64) -> Vec<u32> {
    let mut out: Vec<(u32, u64)> = Vec::new();
    let mut frontier = vec![(host, host_created)];
    while let Some((parent, parent_created)) = frontier.pop() {
        for p in procs.iter().filter(|p| p.ppid == parent && p.is_webview && p.pid != host) {
            if p.created != 0 && parent_created != 0 && p.created < parent_created {
                continue;
            }
            if out.iter().any(|(pid, _)| *pid == p.pid) {
                continue;
            }
            out.push((p.pid, p.created));
            frontier.push((p.pid, p.created));
        }
    }
    out.into_iter().map(|(pid, _)| pid).collect()
}

/// Start the watchdog for the calling thread, which must be the UI (event loop) thread.
#[cfg(windows)]
pub fn start(app: tauri::AppHandle) {
    let ui_thread = plat::current_thread_id();
    let res = std::thread::Builder::new().name("hang-watch".into()).spawn(move || run(app, ui_thread));
    if let Err(e) = res {
        tracing::warn!(error = %e, "could not start the UI hang watchdog");
    }
}

#[cfg(not(windows))]
pub fn start(_app: tauri::AppHandle) {}

#[cfg(windows)]
fn run(_app: tauri::AppHandle, ui_thread: u32) {
    let Some(session) = plat::WaitChain::open() else {
        tracing::warn!("UI hang watchdog: wait chain traversal unavailable");
        return;
    };
    let host = std::process::id();
    let host_created = plat::created(host);
    let mut tracker = Tracker::default();
    loop {
        std::thread::sleep(TICK);
        let Some(wait) = session.sample(ui_thread, host) else { continue };
        let mut tree = Vec::new();
        let action = tracker.feed(Instant::now(), wait, crate::webview_guard::rebuilding(), |pid| {
            tree = webview_tree(&plat::processes(), host, host_created);
            tree.contains(&pid)
        });
        match action {
            Action::None => {}
            Action::Recover { pid } => {
                let killed = tree.iter().filter(|&&p| plat::terminate(p)).count();
                tracing::error!(
                    waiting_on = pid,
                    stalled_s = (TICK * STALL_SAMPLES).as_secs(),
                    terminated = killed,
                    of = tree.len(),
                    "UI thread stuck waiting on a WebView2 process; terminated the WebView2 processes so the window is rebuilt"
                );
            }
            Action::Report { pid } => {
                tracing::warn!(
                    waiting_on = pid,
                    name = %plat::exe_name(pid).unwrap_or_default(),
                    stalled_s = (TICK * STALL_SAMPLES).as_secs(),
                    "UI thread blocked on another process (not WebView2); not acting"
                );
            }
        }
    }
}

#[cfg(windows)]
mod plat {
    use super::{Proc, Wait};
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        CloseThreadWaitChainSession, GetThreadWaitChain, OpenThreadWaitChainSession, WAITCHAIN_NODE_INFO,
        WCT_MAX_NODE_COUNT, WctStatusBlocked, WctThreadType,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentThreadId, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
        QueryFullProcessImageNameW, TerminateProcess,
    };

    pub fn current_thread_id() -> u32 {
        // SAFETY: no arguments, no failure mode.
        unsafe { GetCurrentThreadId() }
    }

    /// A synchronous wait chain session, closed on drop.
    pub struct WaitChain(*mut core::ffi::c_void);

    // SAFETY: the session handle is only used from the watchdog thread that owns it.
    unsafe impl Send for WaitChain {}

    impl WaitChain {
        pub fn open() -> Option<Self> {
            // SAFETY: flags 0 = synchronous session, no callback.
            let h = unsafe { OpenThreadWaitChainSession(0, None) };
            (!h.is_null()).then_some(Self(h))
        }

        /// What `thread` waits on. Without WCT_OUT_OF_PROC_FLAG the chain stops at the first thread
        /// of another process, which is all that is needed (its pid).
        pub fn sample(&self, thread: u32, host: u32) -> Option<Wait> {
            let mut nodes = [WAITCHAIN_NODE_INFO::default(); WCT_MAX_NODE_COUNT as usize];
            let mut count = WCT_MAX_NODE_COUNT;
            let mut cycle = 0;
            // SAFETY: `nodes` holds `count` entries; out-params are valid for the call.
            let ok = unsafe { GetThreadWaitChain(self.0, 0, 0, thread, &mut count, nodes.as_mut_ptr(), &mut cycle) };
            if ok == 0 {
                return None;
            }
            let nodes = &nodes[..(count as usize).min(nodes.len())];
            let first = nodes.first()?;
            if first.ObjectStatus != WctStatusBlocked {
                return Some(Wait::Free);
            }
            let other = nodes.iter().skip(1).filter(|n| n.ObjectType == WctThreadType).find_map(|n| {
                // SAFETY: thread nodes carry the ThreadObject variant.
                let pid = unsafe { n.Anonymous.ThreadObject.ProcessId };
                (pid != 0 && pid != host).then_some(pid)
            });
            Some(other.map_or(Wait::Free, Wait::OnProcess))
        }
    }

    impl Drop for WaitChain {
        fn drop(&mut self) {
            // SAFETY: the handle came from OpenThreadWaitChainSession and is closed once.
            unsafe { CloseThreadWaitChainSession(self.0) };
        }
    }

    fn eq_ascii_ci(wide: &[u16], ascii: &str) -> bool {
        let len = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
        len == ascii.len()
            && wide[..len].iter().zip(ascii.bytes()).all(|(&w, a)| w < 128 && (w as u8).eq_ignore_ascii_case(&a))
    }

    pub fn processes() -> Vec<Proc> {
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
                let is_webview = eq_ascii_ci(&entry.szExeFile, "msedgewebview2.exe");
                out.push(Proc {
                    pid: entry.th32ProcessID,
                    ppid: entry.th32ParentProcessID,
                    is_webview,
                    created: if is_webview { created(entry.th32ProcessID) } else { 0 },
                });
                ok = Process32NextW(snap, &mut entry);
            }
            CloseHandle(snap);
        }
        out
    }

    /// Creation time of `pid` (FILETIME units), 0 if it cannot be read.
    pub fn created(pid: u32) -> u64 {
        // SAFETY: plain Win32 calls on a handle we own and close; out-params are zeroed FILETIMEs.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return 0;
            }
            let (mut c, mut e, mut k, mut u): (FILETIME, FILETIME, FILETIME, FILETIME) = std::mem::zeroed();
            let ok = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) != 0;
            CloseHandle(h);
            if ok { ((c.dwHighDateTime as u64) << 32) | c.dwLowDateTime as u64 } else { 0 }
        }
    }

    pub fn terminate(pid: u32) -> bool {
        // SAFETY: plain Win32 calls on a handle we own and close.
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

    pub fn exe_name(pid: u32) -> Option<String> {
        // SAFETY: plain Win32 calls on a handle we own and close; the buffer length is passed in.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return None;
            }
            let mut buf = [0u16; 512];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0;
            CloseHandle(h);
            ok.then(|| {
                let path = String::from_utf16_lossy(&buf[..len as usize]);
                path.rsplit('\\').next().unwrap_or(&path).to_string()
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed_n(t: &mut Tracker, start: Instant, n: u32, wait: Wait, webview: bool) -> Vec<Action> {
        (0..n).map(|i| t.feed(start + TICK * i, wait, false, |_| webview)).collect()
    }

    #[test]
    fn recovers_after_a_full_stall_on_webview() {
        let mut t = Tracker::default();
        let acts = feed_n(&mut t, Instant::now(), STALL_SAMPLES, Wait::OnProcess(42), true);
        assert!(acts[..acts.len() - 1].iter().all(|a| *a == Action::None));
        assert_eq!(*acts.last().unwrap(), Action::Recover { pid: 42 });
    }

    #[test]
    fn short_waits_never_act() {
        let mut t = Tracker::default();
        let s = Instant::now();
        for i in 0..40 {
            let wait = if i % 5 == 4 { Wait::Free } else { Wait::OnProcess(42) };
            assert_eq!(t.feed(s + TICK * i, wait, false, |_| true), Action::None);
        }
    }

    #[test]
    fn a_change_of_target_restarts_the_count() {
        let mut t = Tracker::default();
        let s = Instant::now();
        for i in 0..STALL_SAMPLES - 1 {
            t.feed(s + TICK * i, Wait::OnProcess(1), false, |_| true);
        }
        assert_eq!(t.feed(s + TICK * STALL_SAMPLES, Wait::OnProcess(2), false, |_| true), Action::None);
    }

    #[test]
    fn other_processes_are_reported_once() {
        let mut t = Tracker::default();
        let acts = feed_n(&mut t, Instant::now(), STALL_SAMPLES * 3, Wait::OnProcess(7), false);
        assert_eq!(acts.iter().filter(|a| **a == Action::Report { pid: 7 }).count(), 1);
        assert!(!acts.iter().any(|a| matches!(a, Action::Recover { .. })));
    }

    #[test]
    fn cooldown_after_a_recovery() {
        let mut t = Tracker::default();
        let s = Instant::now();
        let acts = feed_n(&mut t, s, STALL_SAMPLES, Wait::OnProcess(9), true);
        assert_eq!(*acts.last().unwrap(), Action::Recover { pid: 9 });
        let after = s + TICK * STALL_SAMPLES;
        let n = (COOLDOWN.as_secs() / TICK.as_secs()) as u32 - 1;
        let quiet: Vec<_> = (0..n).map(|i| t.feed(after + TICK * i, Wait::OnProcess(9), false, |_| true)).collect();
        assert!(quiet.iter().all(|a| *a == Action::None));
        let later = after + COOLDOWN + TICK;
        let acts = (0..STALL_SAMPLES).map(|i| t.feed(later + TICK * i, Wait::OnProcess(9), false, |_| true)).collect::<Vec<_>>();
        assert_eq!(*acts.last().unwrap(), Action::Recover { pid: 9 });
    }

    #[test]
    fn nothing_while_rebuilding() {
        let mut t = Tracker::default();
        let s = Instant::now();
        for i in 0..STALL_SAMPLES * 2 {
            assert_eq!(t.feed(s + TICK * i, Wait::OnProcess(3), true, |_| true), Action::None);
        }
    }

    #[test]
    fn a_sleep_gap_restarts_the_count() {
        let mut t = Tracker::default();
        let s = Instant::now();
        for i in 0..STALL_SAMPLES - 1 {
            t.feed(s + TICK * i, Wait::OnProcess(5), false, |_| true);
        }
        let woke = s + TICK * STALL_SAMPLES + GAP * 3;
        assert_eq!(t.feed(woke, Wait::OnProcess(5), false, |_| true), Action::None);
    }

    #[test]
    fn webview_tree_follows_webview_descendants_only() {
        let p = |pid, ppid, is_webview, created| Proc { pid, ppid, is_webview, created };
        let procs = vec![
            p(10, 1, false, 100),  // host
            p(20, 10, true, 200),  // browser
            p(21, 20, true, 210),  // renderer
            p(22, 20, true, 220),  // gpu
            p(30, 10, false, 300), // a session shell
            p(31, 30, true, 310),  // a WebView2 an agent started: not ours to kill
            p(40, 99, true, 400),  // another app's WebView2
            p(50, 10, true, 50),   // created before the host: reused parent pid
        ];
        let mut tree = webview_tree(&procs, 10, 100);
        tree.sort();
        assert_eq!(tree, vec![20, 21, 22]);
    }
}

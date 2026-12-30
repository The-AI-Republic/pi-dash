//! Read-only process inspection for ownership-proven group signalling
//! (PDASHOSS01-417, part 1; adapted from PR #2952's `procinfo`).
//!
//! [`crate::util::containment`]'s process-group backend uses this to prove
//! that a recorded process group is still the one the run created before
//! it signals it. A process is identified by its pid together with its
//! **exact** kernel start time ([`ProcInfo::start`]). On Linux the start
//! time is in clock ticks, so a pid reused within one tick reads the same:
//! it is a fingerprint, not proof, and signalling relies on the run's
//! anchor process keeping the group id reserved.
//!
//! * Linux: `/proc/<pid>/stat` (state, pgid, `starttime` in clock ticks
//!   since boot, compared raw — never converted, so never rounded).
//! * macOS: `sysctl(KERN_PROC_PID)` / `sysctl(KERN_PROC_PGRP)`. Both
//!   return `kinfo_proc`, so one source gives every start time
//!   (`p_starttime`, microseconds) and a comparison is always exact. The
//!   group listing includes zombies. Known limit: macOS has no fork
//!   counter, so [`group_members_settled`] cannot rule out a member that
//!   forked and exited while the kernel built the list.
//! * Linux empty-group verdicts use [`group_members_settled`], which keeps
//!   reading newly listed pids until no process was created while it ran.
//!   Known limit: it relies on cyclic pid allocation, which a privileged
//!   checkpoint/restore (`clone3` `set_tid`) can bypass.
//! * Elsewhere: nothing is readable, so every proof fails and callers do
//!   not signal.

/// What we know about one process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcInfo {
    pub pid: i32,
    pub pgid: i32,
    /// Kernel start time in platform units (Linux: clock ticks since boot;
    /// macOS: microseconds since the epoch). Opaque: only ever compared for
    /// exact equality with another value read on the same host.
    pub start: u64,
    /// Exited but not reaped yet (Linux `Z`/`X`, macOS `SZOMB`). Still holds
    /// its pid and group membership, but can never run again. A process
    /// that is still exiting is not a zombie: one of its threads may run.
    /// On Linux a process whose leader thread exited (`Z`) is a zombie only
    /// once none of its threads can run.
    pub zombie: bool,
    /// Short command name, for logs only.
    pub name: String,
}

/// Inspect one process. `None` when it does not exist or cannot be read.
pub fn info(pid: i32) -> Option<ProcInfo> {
    if pid <= 0 {
        return None;
    }
    imp::info(pid)
}

/// Every process currently in group `pgid`, zombies included.
///
/// `Ok(empty)` means the kernel confirmed the group has no member; `Err`
/// means the group could not be inspected, which callers must treat as
/// "unknown" — neither empty nor proven.
pub fn group_members(pgid: i32) -> std::io::Result<Vec<ProcInfo>> {
    if pgid <= 0 {
        return Ok(Vec::new());
    }
    imp::group_members(pgid)
}

/// Parse `(state, pgid, starttime, comm)` out of a Linux `/proc/<pid>/stat`
/// record. The command name sits in parentheses and may itself contain
/// spaces, parentheses or bytes that are not UTF-8, so fields are counted
/// from the last `)` and only the name is decoded (lossily, for logs).
pub fn parse_linux_stat(stat: &[u8]) -> Option<(char, i32, u64, String)> {
    let open = stat.iter().position(|b| *b == b'(')?;
    let close = stat.iter().rposition(|b| *b == b')')?;
    let comm = String::from_utf8_lossy(stat.get(open + 1..close)?).into_owned();
    // Everything after the name is ASCII; a stray byte fails the parse.
    let rest = std::str::from_utf8(&stat[close + 1..]).ok()?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // After the comm: state(3) ppid(4) pgrp(5) ... starttime(22); index 0
    // is field 3.
    let state = fields.first()?.chars().next()?;
    let pgid = fields.get(2)?.parse().ok()?;
    let start = fields.get(19)?.parse().ok()?;
    Some((state, pgid, start, comm))
}

/// [`group_members`], but an `Ok` result was not raced by process
/// creation (PDASHOSS01-420). A plain Linux scan lists `/proc` before it
/// reads any entry, so a member that forks and exits in between hides its
/// child; use this before concluding a group is empty. On Linux newly
/// listed pids are read until the kernel's fork counter (`processes` in
/// `/proc/stat`) did not move while a round ran ([`settled_group`]); it
/// fails with `Interrupted` when the counter keeps moving. macOS returns
/// [`group_members`] as is (no fork counter; a known limit).
pub fn group_members_settled(pgid: i32) -> std::io::Result<Vec<ProcInfo>> {
    #[cfg(test)]
    SETTLED_SCANS.with(|n| n.set(n.get() + 1));
    if pgid <= 0 {
        return Ok(Vec::new());
    }
    imp::group_members_settled(pgid)
}

#[cfg(test)]
thread_local! {
    static SETTLED_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many times [`group_members_settled`] ran on this thread (tests
/// only): lets a test prove a real caller took its verdict from it.
#[cfg(test)]
pub fn settled_scans() -> usize {
    SETTLED_SCANS.with(std::cell::Cell::get)
}

#[cfg(all(test, target_os = "linux"))]
thread_local! {
    static AFTER_LISTING: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Run `hook` once, inside the next Linux [`group_members`] call on this
/// thread, after it lists `/proc` and before it reads any entry (tests
/// only, PDASHOSS01-471): lets a test race the real scan with real process
/// creation at the exact window a racing fork would hit.
///
/// The hook stays armed only while the returned guard lives: dropping it
/// (also on a panic) discards a hook no scan consumed, so it cannot fire
/// in a later test on the same thread (PDASHOSS01-472).
#[cfg(all(test, target_os = "linux"))]
pub fn after_next_listing(hook: impl FnOnce() + 'static) -> ListingHook {
    AFTER_LISTING.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
    ListingHook(())
}

/// Keeps the hook from [`after_next_listing`] armed; disarms it on drop.
#[cfg(all(test, target_os = "linux"))]
#[must_use = "the listing hook is disarmed as soon as this guard drops"]
pub struct ListingHook(());

#[cfg(all(test, target_os = "linux"))]
impl Drop for ListingHook {
    fn drop(&mut self) {
        // Take the hook out before dropping it, so the slot is not borrowed
        // while whatever it captured is dropped.
        let unused = AFTER_LISTING
            .try_with(|h| h.borrow_mut().take())
            .ok()
            .flatten();
        drop(unused);
    }
}

#[cfg(all(test, target_os = "linux"))]
fn run_after_listing() {
    if let Some(hook) = AFTER_LISTING.with(|h| h.borrow_mut().take()) {
        hook();
    }
}

/// How many rounds [`settled_group`] runs while processes keep being
/// created.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const SETTLE_ROUNDS: usize = 32;

/// The members of `pgid`, from a scan no process creation raced. `list`
/// lists the pids in `/proc`, `read` reads one (`Ok(None)`: gone), `forks`
/// reads the kernel's fork counter.
///
/// Each round reads the fork counter around its reads; when it did not
/// move, no process was created while they ran, so every process alive at
/// the end was listed and read. When it moved, the next round lists
/// `/proc` again and reads only the pids it has not read yet, plus those
/// that read as gone (their pid may now belong to a new process): a pid
/// read alive cannot be handed to a new process within the scan, since
/// Linux allocates pids cyclically. Fails with `Interrupted` when the
/// counter moved in every round.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn settled_group(
    pgid: i32,
    mut forks: impl FnMut() -> std::io::Result<u64>,
    mut list: impl FnMut() -> std::io::Result<Vec<i32>>,
    read: impl Fn(i32) -> std::io::Result<Option<ProcInfo>>,
) -> std::io::Result<Vec<ProcInfo>> {
    use std::collections::HashSet;
    let mut before = forks()?;
    let mut to_read = list()?;
    let mut listed: HashSet<i32> = to_read.iter().copied().collect();
    let mut members: Vec<ProcInfo> = Vec::new();
    for _ in 0..SETTLE_ROUNDS {
        let mut gone = HashSet::new();
        for pid in to_read {
            match read(pid)? {
                Some(p) => {
                    members.retain(|m| m.pid != p.pid);
                    if p.pgid == pgid {
                        members.push(p);
                    }
                }
                None => {
                    members.retain(|m| m.pid != pid);
                    gone.insert(pid);
                }
            }
        }
        let after = forks()?;
        if after == before {
            return Ok(members);
        }
        before = after;
        to_read = list()?
            .into_iter()
            .filter(|pid| listed.insert(*pid) || gone.contains(pid))
            .collect();
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::Interrupted,
        "processes kept being created during the group scan",
    ))
}

/// The `processes` line of `/proc/stat`: forks since boot, never reset.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_total_forks(stat: &str) -> Option<u64> {
    stat.lines()
        .find_map(|l| l.strip_prefix("processes "))
        .and_then(|n| n.trim().parse().ok())
}

/// How many times a list fetch is retried when the list outgrew the buffer
/// between sizing it and reading it.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const FETCH_ATTEMPTS: usize = 5;

/// Size a kernel list with `needed` (entry count), then read it with
/// `fetch` (buffer capacity in entries). A list that grew past the buffer
/// in between (`ENOMEM`) is re-sized and read again with more headroom;
/// any other failure is returned as an error, never as an empty list.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn fetch_retrying<T>(
    mut needed: impl FnMut() -> std::io::Result<usize>,
    mut fetch: impl FnMut(usize) -> std::io::Result<Vec<T>>,
) -> std::io::Result<Vec<T>> {
    let mut headroom = 8;
    let mut last = None;
    for _ in 0..FETCH_ATTEMPTS {
        match fetch(needed()? + headroom) {
            Ok(list) => return Ok(list),
            Err(e) if e.kind() == std::io::ErrorKind::OutOfMemory => {
                headroom *= 4;
                last = Some(e);
            }
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::from(std::io::ErrorKind::OutOfMemory)))
}

/// `SZOMB` from macOS `<sys/proc.h>`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const MACOS_SZOMB: u32 = 5;
/// `P_WEXIT` from macOS `<sys/proc.h>`: the process is working on exiting.
#[cfg(test)]
const MACOS_P_WEXIT: i32 = 0x0000_2000;

/// Whether a macOS `kinfo_proc` entry can never run again: `SZOMB` only.
/// `P_WEXIT` does not count: XNU sets it before it terminates the task's
/// threads, so another thread of an exiting process may still run.
/// `p_flag` is ignored on purpose.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn macos_exited_or_exiting(p_stat: u32, _p_flag: i32) -> bool {
    p_stat == MACOS_SZOMB
}

#[cfg(target_os = "linux")]
mod imp {
    use super::{ProcInfo, parse_linux_stat, parse_total_forks, settled_group};

    pub fn info(pid: i32) -> Option<ProcInfo> {
        let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
        let (state, pgid, start, name) = parse_linux_stat(&stat)?;
        Some(ProcInfo {
            pid,
            pgid,
            start,
            zombie: exited(state) && !has_live_thread(pid),
            name,
        })
    }

    fn exited(state: char) -> bool {
        matches!(state, 'Z' | 'X')
    }

    /// Whether any thread of `pid` can still run (PDASHOSS01-420). The stat
    /// of a process whose leader thread exited reads `Z` while its other
    /// threads keep running, and the top-level `/proc` listing does not
    /// show those threads, so a `Z` leader is only dead once every thread
    /// is. A task list or thread that cannot be read counts as live:
    /// wrongly calling a process dead could report its group empty.
    fn has_live_thread(pid: i32) -> bool {
        let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
            return true;
        };
        tasks.flatten().any(|t| {
            std::fs::read(t.path().join("stat"))
                .ok()
                .and_then(|s| parse_linux_stat(&s))
                .is_none_or(|(state, ..)| !exited(state))
        })
    }

    /// Fails only when `/proc` itself cannot be listed. An entry that
    /// cannot be read is skipped: it exited during the scan, or it is not
    /// ours to inspect.
    pub fn group_members(pgid: i32) -> std::io::Result<Vec<ProcInfo>> {
        let pids = list_pids()?;
        #[cfg(test)]
        super::run_after_listing();
        Ok(pids
            .into_iter()
            .filter_map(info)
            .filter(|p| p.pgid == pgid)
            .collect())
    }

    /// [`group_members`]'s reads, repeated until no fork raced them. An
    /// entry that cannot be read counts as gone, as in [`group_members`].
    pub fn group_members_settled(pgid: i32) -> std::io::Result<Vec<ProcInfo>> {
        settled_group(pgid, total_forks, list_pids, |pid| Ok(info(pid)))
    }

    pub(super) fn total_forks() -> std::io::Result<u64> {
        parse_total_forks(&std::fs::read_to_string("/proc/stat")?).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "no processes line in /proc/stat",
            )
        })
    }

    pub(super) fn list_pids() -> std::io::Result<Vec<i32>> {
        Ok(std::fs::read_dir("/proc")?
            .filter_map(|e| e.ok()?.file_name().to_str()?.parse::<i32>().ok())
            .collect())
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod imp {
    use super::ProcInfo;

    /// `struct extern_proc` from `<sys/proc.h>` (64-bit layout). `libc` does
    /// not export `kinfo_proc` for Apple targets; only `p_starttime`,
    /// `p_flag`, `p_stat`, `p_pid` and `p_comm` are read, the rest is layout.
    #[repr(C)]
    struct ExternProc {
        p_starttime: libc::timeval,
        p_vmspace: *mut libc::c_void,
        p_sigacts: *mut libc::c_void,
        p_flag: libc::c_int,
        p_stat: libc::c_char,
        p_pid: libc::pid_t,
        p_oppid: libc::pid_t,
        p_dupfd: libc::c_int,
        user_stack: *mut libc::c_char,
        exit_thread: *mut libc::c_void,
        p_debugger: libc::c_int,
        sigwait: libc::c_int,
        p_estcpu: libc::c_uint,
        p_cpticks: libc::c_int,
        p_pctcpu: u32,
        p_wchan: *mut libc::c_void,
        p_wmesg: *mut libc::c_char,
        p_swtime: libc::c_uint,
        p_slptime: libc::c_uint,
        p_realtimer: [libc::timeval; 2],
        p_rtime: libc::timeval,
        p_uticks: u64,
        p_sticks: u64,
        p_iticks: u64,
        p_traceflag: libc::c_int,
        p_tracep: *mut libc::c_void,
        p_siglist: libc::c_int,
        p_textvp: *mut libc::c_void,
        p_holdcnt: libc::c_int,
        p_sigmask: u32,
        p_sigignore: u32,
        p_sigcatch: u32,
        p_priority: u8,
        p_usrpri: u8,
        p_nice: libc::c_char,
        p_comm: [libc::c_char; 17],
        p_pgrp: *mut libc::c_void,
        p_addr: *mut libc::c_void,
        p_xstat: u16,
        p_acflag: u16,
        p_ru: *mut libc::c_void,
    }

    /// `struct eproc` from `<sys/sysctl.h>` (64-bit layout); only `e_pgid`
    /// is read. `e_pcred`, `e_ucred` and `e_vm` are opaque blobs of their
    /// C sizes (8-byte aligned through the leading pointers).
    #[repr(C)]
    struct Eproc {
        e_paddr: *mut libc::c_void,
        e_sess: *mut libc::c_void,
        e_pcred: [u64; 13],
        e_ucred: [u32; 19],
        e_vm: [u64; 8],
        e_ppid: libc::pid_t,
        e_pgid: libc::pid_t,
        e_jobc: libc::c_short,
        e_tdev: i32,
        e_tpgid: libc::pid_t,
        e_tsess: *mut libc::c_void,
        e_wmesg: [libc::c_char; 8],
        e_xsize: i32,
        e_xrssize: libc::c_short,
        e_xccount: libc::c_short,
        e_xswrss: libc::c_short,
        e_flag: i32,
        e_login: [libc::c_char; 12],
        e_spare: [i32; 4],
    }

    #[repr(C)]
    struct KinfoProc {
        kp_proc: ExternProc,
        kp_eproc: Eproc,
    }

    // `sizeof(struct kinfo_proc)` is 648 on 64-bit macOS (x86_64 and arm64);
    // offsets from <sys/sysctl.h> and <sys/proc.h>.
    const _: () = assert!(std::mem::size_of::<KinfoProc>() == 648);
    const _: () = assert!(std::mem::offset_of!(KinfoProc, kp_eproc) == 296);
    const _: () = assert!(std::mem::offset_of!(ExternProc, p_flag) == 32);
    const _: () = assert!(std::mem::offset_of!(ExternProc, p_stat) == 36);
    const _: () = assert!(std::mem::offset_of!(ExternProc, p_pid) == 40);
    const _: () = assert!(std::mem::offset_of!(Eproc, e_ucred) == 120);
    const _: () = assert!(std::mem::offset_of!(Eproc, e_pgid) == 268);
    const _: () = assert!(super::MACOS_SZOMB == libc::SZOMB);

    fn convert(k: &KinfoProc) -> ProcInfo {
        let tv = k.kp_proc.p_starttime;
        let comm = &k.kp_proc.p_comm;
        let len = comm.iter().position(|c| *c == 0).unwrap_or(comm.len());
        let name: Vec<u8> = comm[..len].iter().map(|c| *c as u8).collect();
        ProcInfo {
            pid: k.kp_proc.p_pid,
            pgid: k.kp_eproc.e_pgid,
            start: (tv.tv_sec as u64) * 1_000_000 + tv.tv_usec as u64,
            zombie: super::macos_exited_or_exiting(k.kp_proc.p_stat as u32, k.kp_proc.p_flag),
            name: String::from_utf8_lossy(&name).into_owned(),
        }
    }

    /// `sysctl({CTL_KERN, KERN_PROC, which, arg})` as a list of entries.
    fn query(which: libc::c_int, arg: libc::c_int) -> std::io::Result<Vec<ProcInfo>> {
        let mib = [libc::CTL_KERN, libc::KERN_PROC, which, arg];
        let entry = std::mem::size_of::<KinfoProc>();
        let needed = || {
            let mut mib = mib;
            let mut size: libc::size_t = 0;
            // SAFETY: a null buffer asks for the required size only.
            let rc = unsafe {
                libc::sysctl(
                    mib.as_mut_ptr(),
                    4,
                    std::ptr::null_mut(),
                    &mut size,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if rc != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(size / entry)
        };
        let fetch = |cap: usize| {
            let mut mib = mib;
            let mut buf: Vec<KinfoProc> = Vec::with_capacity(cap);
            let mut size = cap * entry;
            // SAFETY: the buffer holds `cap` entries and we pass its byte
            // size; the kernel writes at most `size` bytes and reports how
            // many.
            let rc = unsafe {
                libc::sysctl(
                    mib.as_mut_ptr(),
                    4,
                    buf.as_mut_ptr().cast(),
                    &mut size,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if rc != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // SAFETY: the kernel initialised `size / entry` whole entries.
            unsafe { buf.set_len((size / entry).min(cap)) };
            Ok(buf.iter().map(convert).collect())
        };
        super::fetch_retrying(needed, fetch)
    }

    pub fn info(pid: i32) -> Option<ProcInfo> {
        query(libc::KERN_PROC_PID, pid)
            .ok()?
            .into_iter()
            .find(|p| p.pid == pid)
    }

    pub fn group_members(pgid: i32) -> std::io::Result<Vec<ProcInfo>> {
        Ok(query(libc::KERN_PROC_PGRP, pgid)?
            .into_iter()
            .filter(|p| p.pgid == pgid)
            .collect())
    }

    /// One `sysctl` call fills the whole list; macOS exposes no fork
    /// counter to settle it against (a known limit, see the module doc).
    pub fn group_members_settled(pgid: i32) -> std::io::Result<Vec<ProcInfo>> {
        group_members(pgid)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod imp {
    use super::ProcInfo;

    pub fn info(_pid: i32) -> Option<ProcInfo> {
        None
    }

    pub fn group_members(_pgid: i32) -> std::io::Result<Vec<ProcInfo>> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "process inspection is not available on this platform",
        ))
    }

    pub fn group_members_settled(pgid: i32) -> std::io::Result<Vec<ProcInfo>> {
        group_members(pgid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PDASHOSS01-472 (review of #3662): a listing hook armed by a test
    /// whose scan never runs must not outlive the test. The thread-local
    /// slot would otherwise keep the hook (and anything it captured) and
    /// fire it inside a later scan on the same thread.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_listing_hook_is_disarmed_when_its_guard_drops() {
        use std::cell::Cell;
        use std::rc::Rc;

        let fired = Rc::new(Cell::new(false));
        {
            let flag = Rc::clone(&fired);
            let _armed = after_next_listing(move || flag.set(true));
            // No scan runs while the hook is armed.
        }
        assert_eq!(Rc::strong_count(&fired), 1, "the dropped hook is freed");
        group_members(std::process::id() as i32).expect("scan /proc");
        assert!(!fired.get(), "a disarmed hook must not fire later");

        // While the guard lives, the hook still runs inside the next scan.
        let flag = Rc::clone(&fired);
        let _armed = after_next_listing(move || flag.set(true));
        group_members(std::process::id() as i32).expect("scan /proc");
        assert!(fired.get(), "an armed hook runs inside the next scan");
    }

    #[test]
    fn linux_stat_parses_fields_after_a_tricky_comm() {
        let line = b"1234 (a b) (c)) S 1 999 999 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 5555 0 0";
        assert_eq!(
            parse_linux_stat(line),
            Some(('S', 999, 5555, "a b) (c)".to_string()))
        );
        assert_eq!(parse_linux_stat(b"garbage"), None);
    }

    #[test]
    fn linux_stat_with_a_non_utf8_name_keeps_its_identity_fields() {
        // Review item (#3497): a command name that is not UTF-8 must not
        // discard the pid, pgid and start time around it.
        let mut line =
            b"1234 (bad\xff\xfename) S 1 999 999 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 5555 0 0"
                .to_vec();
        line.push(b'\n');
        let (state, pgid, start, name) = parse_linux_stat(&line).expect("identity parsed");
        assert_eq!((state, pgid, start), ('S', 999, 5555));
        assert!(name.starts_with("bad") && name.ends_with("name"), "{name}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_with_a_non_utf8_name_is_still_inspected() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join(std::ffi::OsStr::from_bytes(b"sl\xffep"));
        let sleep = ["/bin/sleep", "/usr/bin/sleep"]
            .into_iter()
            .find(|p| std::path::Path::new(p).exists())
            .expect("sleep binary");
        std::os::unix::fs::symlink(sleep, &link).unwrap();
        let mut child = std::process::Command::new(&link)
            .arg("300")
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        let seen = info(pid);
        let listed = seen
            .as_ref()
            .and_then(|p| group_members(p.pgid).ok())
            .is_some_and(|m| m.iter().any(|p| p.pid == pid));
        let _ = child.kill();
        let _ = child.wait();
        let seen = seen.expect("a non-UTF-8 name must not hide the process");
        assert!(listed, "group listing lost the process");
        assert!(seen.start > 0);
    }

    /// PDASHOSS01-420 (review of #3497): a Linux thread-group leader that
    /// has exited shows `Z` in `/proc/<pid>/stat` while its other threads
    /// still run. Such a process is alive and must not be reported as a
    /// zombie, or its group could be judged empty and never signalled.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_exited_leader_with_running_threads_is_not_a_zombie() {
        use std::io::BufRead;
        use std::os::unix::process::CommandExt;
        let script = "import threading, time, ctypes\n\
                      threading.Thread(target=lambda: time.sleep(300)).start()\n\
                      print('ready', flush=True)\n\
                      ctypes.CDLL(None).pthread_exit(None)\n";
        let Ok(mut child) = std::process::Command::new("python3")
            .args(["-c", script])
            .stdout(std::process::Stdio::piped())
            .process_group(0)
            .spawn()
        else {
            eprintln!("python3 not available; skipping");
            return;
        };
        let pid = child.id() as i32;
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        // Wait until the leader thread itself has exited.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::fs::read(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|s| parse_linux_stat(&s))
            .is_none_or(|(state, ..)| state != 'Z')
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let seen = info(pid);
        let listed = group_members(pid).unwrap();
        let _ = child.kill();
        let _ = child.wait();
        let seen = seen.expect("process readable");
        assert!(!seen.zombie, "a process with a running thread is alive");
        assert!(
            listed.iter().any(|p| p.pid == pid && !p.zombie),
            "{listed:?}"
        );
    }

    #[test]
    fn a_child_hidden_by_a_racing_fork_is_found_by_the_settled_scan() {
        // PDASHOSS01-420 (review of #3497): /proc is listed before any
        // entry is read. Member 5 forked 9 and exited in between, so the
        // first round reads 5 as gone and never sees 9. The fork counter
        // moved, so the next round lists /proc again and reads only the
        // new pid.
        let counter = std::cell::Cell::new(100u64);
        let lists = std::cell::Cell::new(0);
        let reads = std::cell::RefCell::new(Vec::new());
        let got = settled_group(
            1,
            || Ok(counter.get()),
            || {
                lists.set(lists.get() + 1);
                Ok(if lists.get() == 1 {
                    vec![1, 5, 7]
                } else {
                    vec![1, 7, 9]
                })
            },
            |pid| {
                reads.borrow_mut().push(pid);
                Ok(match pid {
                    1 => Some(info_in(1, 1)),
                    5 => {
                        counter.set(101); // 5 forked 9, then exited
                        None
                    }
                    7 => Some(info_in(7, 3)),
                    9 => Some(info_in(9, 1)),
                    _ => None,
                })
            },
        )
        .unwrap();
        assert_eq!(got.iter().map(|p| p.pid).collect::<Vec<_>>(), vec![1, 9]);
        assert_eq!(
            *reads.borrow(),
            vec![1, 5, 7, 9],
            "only new pids are re-read"
        );
        // A pid read as gone is read again when it is listed again (reused).
        let counter = std::cell::Cell::new(0u64);
        let got = settled_group(
            1,
            || Ok(counter.get()),
            || Ok(vec![5]),
            |pid| {
                counter.set(counter.get() + 1);
                Ok((counter.get() > 1).then(|| info_in(pid, 1)))
            },
        )
        .unwrap();
        assert_eq!(got, vec![info_in(5, 1)]);
        // A counter that moves in every round never yields a result.
        let counter = std::cell::Cell::new(0u64);
        let err = settled_group(
            1,
            || {
                counter.set(counter.get() + 1);
                Ok(counter.get())
            },
            || Ok(vec![1]),
            |pid| Ok(Some(info_in(pid, 1))),
        )
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
    }

    fn info_in(pid: i32, pgid: i32) -> ProcInfo {
        ProcInfo {
            pid,
            pgid,
            start: 1,
            zombie: false,
            name: format!("p{pid}"),
        }
    }

    #[test]
    fn the_fork_counter_is_read_from_proc_stat() {
        let stat = "cpu  1 2 3\nctxt 99\nbtime 1700000000\nprocesses 123456\nprocs_running 2\n";
        assert_eq!(parse_total_forks(stat), Some(123_456));
        assert_eq!(parse_total_forks("cpu 1\n"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_settled_scan_lists_a_live_group() {
        let me = info(std::process::id() as i32).unwrap();
        let got = group_members_settled(me.pgid).unwrap();
        assert!(got.iter().any(|p| p.pid == me.pid), "{got:?}");
    }

    /// PDASHOSS01-468 (review of #3654): the real kernel race the settled
    /// scan exists for. The group's only member is listed, then forks a
    /// child into the group and exits before it is read. A single pass
    /// would call the group empty; the real fork counter moved, so the
    /// settled scan lists `/proc` again and finds the child.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_settled_scan_finds_a_child_forked_after_the_listing() {
        use std::os::unix::process::CommandExt;
        let sleep = || {
            let mut c = std::process::Command::new("sleep");
            c.arg("300");
            c
        };
        let leader = sleep().process_group(0).spawn().unwrap();
        let pgid = leader.id() as i32;
        let leader = std::cell::RefCell::new(Some(leader));
        let child = std::cell::RefCell::new(None::<std::process::Child>);
        let lists = std::cell::Cell::new(0);
        let got = settled_group(
            pgid,
            imp::total_forks,
            || {
                let listed = imp::list_pids();
                lists.set(lists.get() + 1);
                if lists.get() == 1 {
                    // After the listing: the member forks, then exits.
                    *child.borrow_mut() = Some(sleep().process_group(pgid).spawn().unwrap());
                    if let Some(mut l) = leader.borrow_mut().take() {
                        let _ = l.kill();
                        let _ = l.wait();
                    }
                }
                listed
            },
            |pid| Ok(imp::info(pid)),
        );
        if let Some(mut l) = leader.into_inner() {
            let _ = l.kill();
            let _ = l.wait();
        }
        let mut child = child.into_inner().expect("child spawned");
        let cpid = child.id() as i32;
        let _ = child.kill();
        let _ = child.wait();
        let got = got.expect("settled");
        assert_eq!(got.iter().map(|p| p.pid).collect::<Vec<_>>(), vec![cpid]);
        assert!(lists.get() >= 2, "the listing must be repeated");
    }

    /// A group whose members all exited reads empty from the settled scan.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_settled_scan_reads_a_finished_group_as_empty() {
        use std::os::unix::process::CommandExt;
        let mut c = std::process::Command::new("sleep")
            .arg("300")
            .process_group(0)
            .spawn()
            .unwrap();
        let pgid = c.id() as i32;
        let _ = c.kill();
        let _ = c.wait();
        assert_eq!(group_members_settled(pgid).unwrap(), Vec::new());
    }

    /// The hand-written `kinfo_proc` layout must put `p_starttime` where
    /// the kernel does: a just-spawned child's start time (µs since the
    /// epoch) must fall between the wall-clock times around its spawn.
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_start_time_matches_the_wall_clock_at_spawn() {
        let micros = || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_micros() as u64
        };
        let before = micros();
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let after = micros();
        let seen = info(child.id() as i32);
        let _ = child.kill();
        let _ = child.wait();
        let start = seen.expect("child readable").start;
        // One second of slack for clock granularity.
        assert!(
            start + 1_000_000 >= before && start <= after + 1_000_000,
            "start {start} outside [{before}, {after}]"
        );
    }

    fn enomem() -> std::io::Error {
        std::io::Error::from(std::io::ErrorKind::OutOfMemory)
    }

    #[test]
    fn a_list_that_outgrew_its_buffer_is_fetched_again() {
        // Review item (#3497): a group that grows between sizing and
        // reading must be re-read, not reported as empty.
        let mut fetches = 0;
        let got = fetch_retrying(
            || Ok(2),
            |_cap| {
                fetches += 1;
                if fetches == 1 {
                    Err(enomem())
                } else {
                    Ok(vec![1, 2, 3])
                }
            },
        );
        assert_eq!(got.unwrap(), vec![1, 2, 3]);
        assert_eq!(fetches, 2);
    }

    #[test]
    fn a_failed_inspection_is_an_error_not_an_empty_group() {
        let got: std::io::Result<Vec<u8>> = fetch_retrying(
            || Ok(1),
            |_| Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
        );
        assert!(got.is_err());
        let got: std::io::Result<Vec<u8>> = fetch_retrying(|| Ok(1), |_| Err(enomem()));
        assert!(got.is_err(), "endless growth must end in an error");
        let got: std::io::Result<Vec<u8>> = fetch_retrying(
            || Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
            |_| Ok(vec![1]),
        );
        assert!(got.is_err());
    }

    #[test]
    fn only_a_macos_szomb_entry_is_a_zombie() {
        // XNU exports P_WEXIT (from P_LEXIT) before it terminates the
        // task's threads, so an exiting multithreaded process may still
        // run. Only SZOMB means it never runs again.
        const SRUN: u32 = 2;
        assert!(!macos_exited_or_exiting(SRUN, MACOS_P_WEXIT));
        assert!(macos_exited_or_exiting(MACOS_SZOMB, 0));
        assert!(macos_exited_or_exiting(MACOS_SZOMB, MACOS_P_WEXIT));
        assert!(!macos_exited_or_exiting(SRUN, 0));
        assert!(!macos_exited_or_exiting(SRUN, 0x0000_0004));
    }

    #[test]
    fn non_positive_ids_are_never_inspected() {
        // kill(0)/kill(-1) semantics must never leak in through a bad id.
        assert_eq!(info(0), None);
        assert!(group_members(0).unwrap().is_empty());
        assert!(group_members(-1).unwrap().is_empty());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn reads_own_process_with_a_stable_exact_start_time() {
        let me = std::process::id() as i32;
        let a = info(me).expect("own process is readable");
        let b = info(me).expect("own process is readable");
        assert!(!a.zombie);
        assert!(a.start > 0);
        assert_eq!(a.start, b.start, "start time must be exact and stable");
        let members = group_members(a.pgid).unwrap();
        let listed = members.iter().find(|p| p.pid == me).expect("listed");
        // Both reads come from one source, so the comparison is exact.
        assert_eq!(listed.start, a.start);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn an_unreaped_zombie_is_listed_as_a_group_member() {
        use std::os::unix::process::CommandExt;
        let mut child = std::process::Command::new("sleep")
            .arg("300")
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(pid),
            nix::sys::signal::Signal::SIGKILL,
        )
        .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let members = loop {
            let m = group_members(pid).unwrap();
            if m.iter().any(|p| p.zombie) || std::time::Instant::now() > deadline {
                break m;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let _ = child.wait();
        assert_eq!(members.len(), 1, "{members:?}");
        assert!(members[0].zombie, "{members:?}");
    }
}

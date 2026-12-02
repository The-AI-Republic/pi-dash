//! Ownership-proven process-group signalling (PDASHOSS01-417, part 1).
//!
//! The process-group backend of [`crate::util::containment`] gives a run's
//! agent its own process group and, at run end, signals that group. A
//! process-group id is only a number: once every member of the run's group
//! has exited, the kernel may hand the same number to an unrelated
//! process's new group. Signalling a saved pgid without proof can then hit
//! a stranger. The rule here is the one the issue sets: **when ownership of
//! a group cannot be proven, never signal it** — leaving a process running
//! is preferred over killing the wrong one.
//!
//! Proof. A process is identified by its pid *and* its exact kernel start
//! time ([`ProcId`]); a reused pid always has a different start time. The
//! owner remembers the group leader as it was right after spawn, plus every
//! member seen in a proven snapshot. A fresh snapshot of the group is
//! proven when it contains at least one remembered process: a group cannot
//! be recycled while any of its members is alive (or an unreaped zombie),
//! so that member being present means the group never stopped being ours,
//! and every other member in the snapshot belongs to the run too. Proven
//! snapshots extend the remembered set, which is how proof survives the
//! leader's exit; [`GroupOwner::observe`] is called periodically while the
//! run is live for exactly that reason.
//!
//! Anchor (reviews of #3497). Before the run's agent is spawned, the daemon
//! spawns a tiny placeholder process of its own as the leader of a new
//! group ([`Anchor`], [`GroupOwner::new_anchored`]) and does not reap it
//! until the claim is dropped, after cleanup. Every agent of the run is
//! spawned *into* that group, so the claim never depends on reading an
//! agent's pid after spawn, which the bridge may already have reaped. An
//! unreaped child keeps its group id reserved, so from before the first
//! spawn to the end of cleanup the id cannot be handed to anyone else, and
//! every live member of the group is the run's. The anchor ignores SIGTERM
//! (it must outlast the grace period) and dies with the group's SIGKILL;
//! it is never counted or reported as a run process. A group with no
//! anchor is never signalled: nothing pins its id between the last proof
//! and `killpg`.
//!
//! After a crash (part 3, [`crate::util::group_recovery`]). On macOS the
//! anchor outlives a daemon that dies without cleaning up: once its stdin
//! closes it waits on `sleep` in a loop and never ends by itself, so it keeps
//! holding the group id until a later daemon proves the group from the
//! anchor's recorded identity and stops it ([`GroupOwner::adopt`]). An
//! anchor whose daemon is never started again lingers until reboot; that
//! is the price of never signalling an unpinned group.
//!
//! Scans are not atomic (Linux reads one `/proc/<pid>/stat` at a time), so
//! a proven scan is accepted only if a process that anchored it is re-read
//! *after* the scan with the same identity and group: that process was in
//! the group for the whole scan, so the group could not have been recycled
//! in between. An inspection failure is [`Proof::Unknown`], never "empty".
//!
//! Serialisation (review item 1 on #2952). Proof is never cached: every
//! signal takes a fresh kernel snapshot and sends `killpg` straight after
//! it, under the owner's lock, so no reaper-updated flag can claim the
//! leader is alive after it was reaped. The anchor closes the window
//! between that snapshot and `killpg`: the group id cannot be recycled
//! while the daemon's unreaped anchor holds it.
//!
//! Start times are compared exactly on every platform (review item 4):
//! there is no tolerance for a replacement started "close enough".

use std::collections::HashSet;

use crate::util::procinfo::{self, ProcInfo};

/// A process identity that survives pid reuse: pid plus exact start time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProcId {
    pub pid: i32,
    pub start: u64,
}

impl From<&ProcInfo> for ProcId {
    fn from(p: &ProcInfo) -> Self {
        Self {
            pid: p.pid,
            start: p.start,
        }
    }
}

/// What a snapshot of the group says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Proof {
    /// No live member: nothing to stop (zombies cannot run again).
    Empty,
    /// The group is still the run's; its live members.
    Ours(Vec<ProcInfo>),
    /// Live members, none of them remembered: the group cannot be proven
    /// to be the run's and must not be signalled.
    Unproven(Vec<ProcInfo>),
    /// The group could not be inspected at all: neither empty nor proven.
    /// Nothing is signalled and nothing is learned.
    Unknown,
}

/// Signals [`GroupOwner::signal`] sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupSignal {
    Term,
    Kill,
}

/// The run's claim on one process group.
#[derive(Debug)]
pub struct GroupOwner {
    pgid: i32,
    known: HashSet<ProcId>,
    anchor: Option<Anchor>,
}

/// A placeholder child of the daemon inside the run's group, kept unreaped
/// so the group id stays reserved until the claim is dropped (see the
/// module doc). Dropping it SIGKILLs and reaps it: it is the daemon's own
/// unreaped child, so its pid cannot belong to anyone else.
#[derive(Debug)]
struct Anchor {
    id: ProcId,
    child: Option<std::process::Child>,
    /// Crash-recovery record of this group (part 3): removed with the
    /// anchor once a cleanup confirmed the group empty, so it survives a
    /// daemon that never got there.
    record: Option<std::path::PathBuf>,
    /// The crash-recovery record a recovering daemon adopted this group
    /// from. Unlike `record` it is never removed with the anchor; it only
    /// receives the members before a group SIGKILL.
    members_record: Option<std::path::PathBuf>,
    /// A cleanup's fresh, settled snapshot found the group empty.
    confirmed_empty: bool,
}

/// The anchor's shell script. With `linger` (macOS, where crashed groups
/// are recovered) the anchor survives the daemon: when its stdin closes the
/// shell itself stays, ignoring every signal that would otherwise end it,
/// and waits on `sleep` in a loop, so only SIGKILL ends it and the group id
/// stays reserved for the next daemon's recovery. An orphaned anchor is
/// reaped at once by its new parent, so any other way out would free its
/// pid between recovery's proof and its signal. The shell is not replaced
/// by `exec sleep`: some `sleep` builds reset signal handlers at start, and
/// a `sleep` that dies only ends one round of the loop.
pub(crate) fn anchor_script(linger: bool) -> &'static str {
    if linger {
        "trap '' HUP INT QUIT TRAP ABRT BUS FPE ILL SEGV SYS PIPE ALRM TERM XCPU XFSZ VTALRM PROF USR1 USR2; \
         read _; while :; do sleep 2147483647; done"
    } else {
        "trap '' TERM INT HUP; read _"
    }
}

impl Anchor {
    /// Spawn the placeholder as the leader of a new process group. It
    /// ignores SIGTERM, SIGINT and SIGHUP (lingering, every other signal but
    /// SIGKILL that would end it). Where crashed groups are not
    /// recovered it exits when the daemon closes its stdin (including when
    /// the daemon dies); on macOS it lingers instead ([`anchor_script`]).
    #[cfg(unix)]
    fn spawn_leader() -> Option<Self> {
        use std::os::unix::process::CommandExt;
        use std::process::Stdio;
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", anchor_script(crate::util::group_recovery::RECOVERS)])
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let joined = i32::try_from(child.id())
            .ok()
            .and_then(procinfo::info)
            .filter(|p| p.pgid == p.pid && !p.zombie);
        match joined {
            Some(p) => Some(Self {
                id: ProcId::from(&p),
                child: Some(child),
                record: None,
                members_record: None,
                confirmed_empty: false,
            }),
            None => {
                let _ = child.kill();
                let _ = child.wait();
                None
            }
        }
    }

    #[cfg(not(unix))]
    fn spawn_leader() -> Option<Self> {
        None
    }
}

impl Drop for Anchor {
    fn drop(&mut self) {
        // A recorded group no cleanup confirmed empty (shutdown during an
        // unresolved or cancelled cleanup) keeps its record and its anchor:
        // the anchor is left unreaped (lingering, it outlives the daemon),
        // so the group id stays reserved and the next daemon's recovery
        // can still judge the group. Killing it here would delete the only
        // way to find what the run left running.
        if self.record.is_some() && !self.confirmed_empty {
            // Dropping the handle neither kills nor reaps the child.
            drop(self.child.take());
            tracing::warn!(
                pgid = self.id.pid,
                "run group not confirmed empty; its anchor and crash record are kept for recovery"
            );
            return;
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        // Only once the anchor is gone: a record left by a crash must
        // still find it lingering.
        if let Some(record) = self.record.take() {
            let _ = std::fs::remove_file(record);
        }
    }
}

impl GroupOwner {
    /// Claim the group led by `leader`, right after spawning it into a
    /// group of its own (`process_group(0)`, so pgid == pid). `None` when
    /// the leader is already unreadable or is not a group leader: then
    /// nothing can ever be proven and the group is never signalled.
    pub fn claim(leader: &ProcInfo) -> Option<Self> {
        if leader.pid <= 0 || leader.pgid != leader.pid {
            return None;
        }
        Some(Self {
            pgid: leader.pgid,
            known: HashSet::from([ProcId::from(leader)]),
            anchor: None,
        })
    }

    /// Create the run's group, led by a fresh [`Anchor`], before any agent
    /// is spawned; agents then join it with `process_group(pgid)`. `None`
    /// when the anchor cannot be spawned or read: the run then has no
    /// pinned group, and none of its processes is ever signalled.
    pub fn new_anchored() -> Option<Self> {
        let anchor = Anchor::spawn_leader()?;
        Some(Self {
            pgid: anchor.id.pid,
            known: HashSet::new(),
            anchor: Some(anchor),
        })
    }

    /// Claim a group a dead daemon left behind, from its crash-recovery
    /// record: `anchor` is the identity the record holds, already matched
    /// against the live process by the caller. The anchor is not this
    /// daemon's child, so nothing reaps it here; it pins the group because
    /// a lingering anchor ends only by SIGKILL.
    pub fn adopt(pgid: i32, anchor: ProcId) -> Self {
        Self {
            pgid,
            known: HashSet::new(),
            anchor: Some(Anchor {
                id: anchor,
                child: None,
                record: None,
                members_record: None,
                confirmed_empty: false,
            }),
        }
    }

    /// Identity of the anchor, for the crash-recovery record.
    pub fn anchor_identity(&self) -> Option<ProcId> {
        self.anchor_id()
    }

    /// Remove `record` once the anchor is reaped (spawned anchors only).
    pub fn set_record(&mut self, record: std::path::PathBuf) {
        if let Some(anchor) = self.anchor.as_mut() {
            anchor.record = Some(record);
        }
    }

    /// Path of the group's crash-recovery record, while it has one.
    pub fn record_path(&self) -> Option<&std::path::Path> {
        self.anchor.as_ref().and_then(|a| a.record.as_deref())
    }

    /// Have the members written into `record` (the crash-recovery record
    /// an adopted group came from) before a group SIGKILL, as a spawned
    /// group's own record is. The record is not removed with the anchor.
    pub fn set_members_record(&mut self, record: std::path::PathBuf) {
        if let Some(anchor) = self.anchor.as_mut() {
            anchor.members_record = Some(record);
        }
    }

    /// The crash-recovery record the members are written into before a
    /// group SIGKILL: the group's own, or the one it was adopted from.
    pub fn members_record_path(&self) -> Option<&std::path::Path> {
        self.anchor
            .as_ref()
            .and_then(|a| a.record.as_deref().or(a.members_record.as_deref()))
    }

    /// A cleanup found the group empty from a fresh, settled snapshot:
    /// dropping the owner may now reap the anchor and retire its record.
    pub fn confirm_empty(&mut self) {
        if let Some(anchor) = self.anchor.as_mut() {
            anchor.confirmed_empty = true;
        }
    }

    /// Whether an [`Anchor`] keeps the group id reserved.
    pub fn is_anchored(&self) -> bool {
        self.anchor.is_some()
    }

    /// Pid of the anchor, if any (tests only).
    #[cfg(test)]
    pub fn anchor_pid(&self) -> Option<i32> {
        self.anchor.as_ref().map(|a| a.id.pid)
    }

    /// Treat `id` as the group's anchor without spawning one (tests only).
    #[cfg(test)]
    fn with_anchor_id(mut self, id: ProcId) -> Self {
        self.anchor = Some(Anchor {
            id,
            child: None,
            record: None,
            members_record: None,
            confirmed_empty: false,
        });
        self
    }

    fn anchor_id(&self) -> Option<ProcId> {
        self.anchor.as_ref().map(|a| a.id)
    }

    /// Whether `id` was known to be the run's before the current snapshot.
    fn remembers(&self, id: &ProcId) -> bool {
        self.known.contains(id) || self.anchor_id() == Some(*id)
    }

    pub fn pgid(&self) -> i32 {
        self.pgid
    }

    /// Every member a proven snapshot has shown, as `(pid, start)`, sorted.
    pub fn known_ids(&self) -> Vec<(i32, u64)> {
        let mut ids: Vec<(i32, u64)> = self.known.iter().map(|k| (k.pid, k.start)).collect();
        ids.sort_unstable();
        ids
    }

    /// Whether some remembered process has this pid (tests only).
    #[cfg(test)]
    pub fn knows_pid(&self, pid: i32) -> bool {
        self.known.iter().any(|k| k.pid == pid)
    }

    /// Judge a snapshot without touching the remembered set.
    pub fn judge(&self, snapshot: Vec<ProcInfo>) -> Proof {
        let members: Vec<ProcInfo> = snapshot
            .into_iter()
            .filter(|p| p.pgid == self.pgid)
            .collect();
        let anchored = members.iter().any(|p| self.remembers(&ProcId::from(p)));
        let anchor = self.anchor_id();
        let live: Vec<ProcInfo> = members
            .iter()
            .filter(|p| !p.zombie && Some(ProcId::from(*p)) != anchor)
            .cloned()
            .collect();
        if live.is_empty() {
            Proof::Empty
        } else if anchored {
            Proof::Ours(live)
        } else {
            Proof::Unproven(live)
        }
    }

    /// Judge a snapshot and, when it is proven, remember its members so
    /// proof survives the exit of the processes remembered so far.
    pub fn accept(&mut self, snapshot: Vec<ProcInfo>) -> Proof {
        let proof = self.judge(snapshot);
        if let Proof::Ours(live) = &proof {
            self.known.extend(live.iter().map(ProcId::from));
        }
        proof
    }

    /// Take a fresh kernel snapshot and [`accept`](Self::accept) it. An
    /// empty verdict is confirmed by a scan no process creation raced.
    pub fn observe(&mut self) -> Proof {
        self.observe_settling_with(
            procinfo::group_members,
            procinfo::group_members_settled,
            procinfo::info,
        )
    }

    /// [`observe_with`](Self::observe_with) `scan`, and when that finds the
    /// group empty, again with `settled` (review of #3499 at 78368f6): a
    /// scan lists the processes before it reads them, so a member that
    /// forked and exited in between hides its child, and the group would
    /// look empty while the child runs. Only a settled scan can say empty.
    pub fn observe_settling_with(
        &mut self,
        scan: impl FnOnce(i32) -> std::io::Result<Vec<ProcInfo>>,
        settled: impl FnOnce(i32) -> std::io::Result<Vec<ProcInfo>>,
        reread: impl Fn(i32) -> Option<ProcInfo>,
    ) -> Proof {
        match self.observe_with(scan, &reread) {
            Proof::Empty => self.observe_with(settled, reread),
            other => other,
        }
    }

    /// [`observe`](Self::observe) with the kernel reads injected: `scan`
    /// lists the group, `reread` inspects one process after the scan.
    pub fn observe_with(
        &mut self,
        scan: impl FnOnce(i32) -> std::io::Result<Vec<ProcInfo>>,
        reread: impl Fn(i32) -> Option<ProcInfo>,
    ) -> Proof {
        let Ok(snapshot) = scan(self.pgid) else {
            return Proof::Unknown;
        };
        let anchors: Vec<ProcId> = snapshot
            .iter()
            .filter(|p| p.pgid == self.pgid)
            .map(ProcId::from)
            .filter(|id| self.remembers(id))
            .collect();
        match self.judge(snapshot) {
            Proof::Ours(live) => {
                let pgid = self.pgid;
                let confirmed = anchors.iter().any(|a| {
                    reread(a.pid).is_some_and(|r| r.pgid == pgid && ProcId::from(&r) == *a)
                });
                if !confirmed {
                    return Proof::Unproven(live);
                }
                self.known.extend(live.iter().map(ProcId::from));
                Proof::Ours(live)
            }
            other => other,
        }
    }

    /// Signal the group only if a fresh snapshot proves it is still ours
    /// and an anchor pins its id through delivery. Returns the proof the
    /// decision was made on; a proven but unpinned group is reported as
    /// [`Proof::Unproven`] and left alone.
    pub fn signal(&mut self, sig: GroupSignal) -> Proof {
        self.signal_with(
            sig,
            Self::observe,
            procinfo::info,
            send_killpg,
            record_before_kill,
        )
    }

    /// Whether an anchor keeps the group id reserved through delivery. A
    /// spawned anchor is this daemon's unreaped child, so it always does.
    /// An adopted one (crash recovery) is not: it pins the group only while
    /// it is still the recorded, live process in the group, so it is re-read
    /// right before the signal. What is left is the gap between that read
    /// and `killpg`; the anchor ends only by SIGKILL, and its pid would then
    /// have to be reaped and handed to a new group leader within that gap.
    fn pinned(&self, reread: impl Fn(i32) -> Option<ProcInfo>) -> bool {
        match &self.anchor {
            None => false,
            Some(a) if a.child.is_some() => true,
            Some(a) => reread(a.id.pid)
                .is_some_and(|r| ProcId::from(&r) == a.id && r.pgid == self.pgid && !r.zombie),
        }
    }

    /// [`signal`](Self::signal) with the snapshot, the anchor re-read and
    /// the delivery injected.
    ///
    /// `before_kill` runs right before a SIGKILL is delivered, with the
    /// proven members: that signal also ends the anchor, so a daemon that
    /// dies right after it leaves a record that proves the group only
    /// through those members.
    pub(crate) fn signal_with(
        &mut self,
        sig: GroupSignal,
        observe: impl FnOnce(&mut Self) -> Proof,
        reread: impl Fn(i32) -> Option<ProcInfo>,
        send: impl FnOnce(i32, GroupSignal),
        before_kill: impl FnOnce(&Self, &[ProcInfo]),
    ) -> Proof {
        match observe(self) {
            Proof::Ours(live) if !self.pinned(reread) => Proof::Unproven(live),
            Proof::Ours(live) => {
                if sig == GroupSignal::Kill {
                    before_kill(self, &live);
                }
                send(self.pgid, sig);
                Proof::Ours(live)
            }
            other => other,
        }
    }
}

/// Write the proven members into the group's crash-recovery record before
/// its SIGKILL (see [`GroupOwner::signal_with`]).
#[cfg(unix)]
pub(crate) fn record_before_kill(owner: &GroupOwner, live: &[ProcInfo]) {
    crate::util::group_recovery::record_members(owner, live);
}

#[cfg(not(unix))]
pub(crate) fn record_before_kill(_owner: &GroupOwner, _live: &[ProcInfo]) {}

#[cfg(unix)]
fn send_killpg(pgid: i32, sig: GroupSignal) {
    if pgid <= 1 {
        return;
    }
    let sig = match sig {
        GroupSignal::Term => nix::sys::signal::Signal::SIGTERM,
        GroupSignal::Kill => nix::sys::signal::Signal::SIGKILL,
    };
    let _ = nix::sys::signal::killpg(nix::unistd::Pid::from_raw(pgid), sig);
}

#[cfg(not(unix))]
fn send_killpg(_pgid: i32, _sig: GroupSignal) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: i32, pgid: i32, start: u64) -> ProcInfo {
        ProcInfo {
            pid,
            pgid,
            start,
            zombie: false,
            name: format!("p{pid}"),
        }
    }

    fn zombie(pid: i32, pgid: i32, start: u64) -> ProcInfo {
        ProcInfo {
            zombie: true,
            ..p(pid, pgid, start)
        }
    }

    #[test]
    fn only_a_group_leader_can_be_claimed() {
        assert!(GroupOwner::claim(&p(10, 10, 1)).is_some());
        assert!(GroupOwner::claim(&p(10, 7, 1)).is_none());
        assert!(GroupOwner::claim(&p(0, 0, 1)).is_none());
    }

    #[test]
    fn a_live_leader_with_its_exact_start_proves_the_group() {
        let owner = GroupOwner::claim(&p(10, 10, 500)).unwrap();
        let proof = owner.judge(vec![p(10, 10, 500), p(11, 10, 600)]);
        assert_eq!(proof, Proof::Ours(vec![p(10, 10, 500), p(11, 10, 600)]));
    }

    #[test]
    fn a_reused_pgid_is_never_proven() {
        // Review item 1: the leader was reaped, the group emptied and the
        // kernel handed the id to an unrelated group. Its leader has the
        // same pid but another start time.
        let owner = GroupOwner::claim(&p(10, 10, 500)).unwrap();
        let proof = owner.judge(vec![p(10, 10, 9_000), p(12, 10, 9_100)]);
        assert!(matches!(proof, Proof::Unproven(_)), "{proof:?}");
    }

    #[test]
    fn start_times_must_match_exactly() {
        // Review item 4: no "within two seconds" allowance. A replacement
        // started one unit (1 µs on macOS, one tick on Linux) later is a
        // different process.
        let owner = GroupOwner::claim(&p(10, 10, 1_000_000)).unwrap();
        for start in [999_999, 1_000_001, 1_000_000 + 2_000_000] {
            let proof = owner.judge(vec![p(10, 10, start)]);
            assert!(matches!(proof, Proof::Unproven(_)), "start {start}");
        }
    }

    #[test]
    fn proof_survives_the_leader_through_remembered_members() {
        let mut owner = GroupOwner::claim(&p(10, 10, 500)).unwrap();
        // While the leader lives, its child is learned.
        assert!(matches!(
            owner.accept(vec![p(10, 10, 500), p(11, 10, 600)]),
            Proof::Ours(_)
        ));
        // Leader gone; the remembered child still anchors the group, and a
        // grandchild seen next to it is learned too.
        assert!(matches!(
            owner.accept(vec![p(11, 10, 600), p(13, 10, 700)]),
            Proof::Ours(_)
        ));
        assert!(matches!(owner.accept(vec![p(13, 10, 700)]), Proof::Ours(_)));
    }

    #[test]
    fn an_unproven_snapshot_teaches_nothing() {
        let mut owner = GroupOwner::claim(&p(10, 10, 500)).unwrap();
        assert!(matches!(
            owner.accept(vec![p(12, 10, 9_100)]),
            Proof::Unproven(_)
        ));
        // 12 was not learned, so it cannot anchor a later snapshot.
        assert!(matches!(
            owner.accept(vec![p(12, 10, 9_100)]),
            Proof::Unproven(_)
        ));
    }

    #[test]
    fn zombies_anchor_but_need_no_signal() {
        let owner = GroupOwner::claim(&p(10, 10, 500)).unwrap();
        // An unreaped leader keeps the id reserved: its live child is ours.
        assert_eq!(
            owner.judge(vec![zombie(10, 10, 500), p(11, 10, 600)]),
            Proof::Ours(vec![p(11, 10, 600)])
        );
        assert_eq!(owner.judge(vec![zombie(10, 10, 500)]), Proof::Empty);
        assert_eq!(owner.judge(Vec::new()), Proof::Empty);
    }

    #[test]
    fn a_group_recycled_during_the_scan_is_not_proven() {
        // Review item (#3497): the Linux scan reads one /proc entry at a
        // time. The remembered leader was read early; then the group
        // emptied and its id went to a stranger whose member was read
        // later. Re-reading the anchor after the scan exposes it.
        let mut owner = GroupOwner::claim(&p(10, 10, 500)).unwrap();
        let proof = owner.observe_with(|_| Ok(vec![p(10, 10, 500), p(12, 10, 9_100)]), |_pid| None);
        assert!(matches!(proof, Proof::Unproven(_)), "{proof:?}");
        assert!(!owner.knows_pid(12), "a stranger was learned");
        // A re-read that still finds the anchor proves the scan.
        let proof = owner.observe_with(
            |_| Ok(vec![p(10, 10, 500), p(11, 10, 600)]),
            |pid| (pid == 10).then(|| p(10, 10, 500)),
        );
        assert!(matches!(proof, Proof::Ours(_)), "{proof:?}");
        assert!(owner.knows_pid(11));
    }

    #[test]
    fn a_re_read_with_another_start_or_group_does_not_revalidate() {
        let mut owner = GroupOwner::claim(&p(10, 10, 500)).unwrap();
        let proof = owner.observe_with(|_| Ok(vec![p(10, 10, 500)]), |_| Some(p(10, 10, 501)));
        assert!(matches!(proof, Proof::Unproven(_)), "{proof:?}");
        let proof = owner.observe_with(|_| Ok(vec![p(10, 10, 500)]), |_| Some(p(10, 77, 500)));
        assert!(matches!(proof, Proof::Unproven(_)), "{proof:?}");
    }

    #[test]
    fn an_anchor_proves_the_group_after_the_leader_is_gone() {
        // Review item (#3497): the leader was reaped before its child was
        // ever observed; the anchor still holds the group id.
        let anchor = ProcId {
            pid: 20,
            start: 700,
        };
        let mut owner = GroupOwner::claim(&p(10, 10, 500))
            .unwrap()
            .with_anchor_id(anchor);
        let proof = owner.observe_with(
            |_| Ok(vec![p(20, 10, 700), p(11, 10, 600)]),
            |pid| (pid == 20).then(|| p(20, 10, 700)),
        );
        // The anchor proves the group but is never one of its processes.
        assert_eq!(proof, Proof::Ours(vec![p(11, 10, 600)]));
        assert_eq!(owner.judge(vec![p(20, 10, 700)]), Proof::Empty);
        assert_eq!(
            owner.judge(vec![zombie(20, 10, 700), p(11, 10, 600)]),
            Proof::Ours(vec![p(11, 10, 600)])
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_new_group_is_led_by_a_real_anchor_that_is_reaped_on_drop() {
        let owner = GroupOwner::new_anchored().expect("anchored group");
        let anchor = owner.anchor_pid().expect("anchored");
        let a = procinfo::info(anchor).expect("anchor alive");
        assert_eq!((a.pid, a.pgid), (owner.pgid(), owner.pgid()));
        drop(owner);
        assert!(
            procinfo::info(anchor).is_none(),
            "anchor must be killed and reaped with the claim"
        );
    }

    #[test]
    fn a_failed_scan_is_unknown_and_teaches_nothing() {
        // Review item (#3497): an inspection failure is not an empty group.
        let mut owner = GroupOwner::claim(&p(10, 10, 500)).unwrap();
        let proof = owner.observe_with(
            |_| Err(std::io::Error::from(std::io::ErrorKind::OutOfMemory)),
            |_| Some(p(10, 10, 500)),
        );
        assert_eq!(proof, Proof::Unknown);
    }

    #[test]
    fn an_empty_scan_is_confirmed_by_a_settled_scan() {
        // Review item 3 on #3499 at 78368f6: the Linux scan lists /proc
        // before it reads any entry. The last live member forked a child
        // and exited in between, so the first scan saw only the anchor.
        // "Empty" is only accepted from a scan no process creation raced.
        let anchor = ProcId {
            pid: 20,
            start: 700,
        };
        let mut owner = GroupOwner::claim(&p(10, 10, 500))
            .unwrap()
            .with_anchor_id(anchor);
        let proof = owner.observe_settling_with(
            |_| Ok(vec![p(20, 10, 700)]),
            |_| Ok(vec![p(20, 10, 700), p(13, 10, 800)]),
            |pid| (pid == 20).then(|| p(20, 10, 700)),
        );
        assert_eq!(proof, Proof::Ours(vec![p(13, 10, 800)]));
        // A settled scan that cannot complete leaves the group unknown.
        let proof = owner.observe_settling_with(
            |_| Ok(vec![p(20, 10, 700)]),
            |_| Err(std::io::Error::from(std::io::ErrorKind::Interrupted)),
            |pid| (pid == 20).then(|| p(20, 10, 700)),
        );
        assert_eq!(proof, Proof::Unknown);
        // A settled scan that agrees confirms the group empty.
        let proof = owner.observe_settling_with(
            |_| Ok(vec![p(20, 10, 700)]),
            |_| Ok(vec![p(20, 10, 700)]),
            |pid| (pid == 20).then(|| p(20, 10, 700)),
        );
        assert_eq!(proof, Proof::Empty);
    }

    /// Review of #3501 at 591a610 (MUST 1) and #3502 at 7ba3185 (MUST 2):
    /// an adopted anchor is not this daemon's unreaped child, so it pins the
    /// group only while it is still alive. A proof that rests on a
    /// remembered member alone must not lead to a group-wide signal once
    /// the adopted anchor is gone: that member could exit before delivery.
    #[test]
    fn an_adopted_group_is_signalled_only_while_its_anchor_lives() {
        let anchor = ProcId {
            pid: 20,
            start: 700,
        };
        let proven = |_: &mut GroupOwner| Proof::Ours(vec![p(11, 10, 600)]);
        let mut owner = GroupOwner::adopt(10, anchor);
        let mut sent = Vec::new();
        let proof = owner.signal_with(
            GroupSignal::Term,
            proven,
            |_| None,
            |pgid, sig| sent.push((pgid, sig)),
            |_, _| {},
        );
        assert!(matches!(proof, Proof::Unproven(_)), "{proof:?}");
        assert!(
            sent.is_empty(),
            "signalled a group its gone anchor no longer pins"
        );
        // A replaced, moved or exited anchor pins nothing either.
        for read in [p(20, 10, 701), p(20, 12, 700), zombie(20, 10, 700)] {
            let proof = owner.signal_with(
                GroupSignal::Kill,
                proven,
                |_| Some(read.clone()),
                |pgid, sig| sent.push((pgid, sig)),
                |_, _| {},
            );
            assert!(matches!(proof, Proof::Unproven(_)), "{read:?}");
        }
        assert!(sent.is_empty());
        // The exact live anchor still pins the group.
        let proof = owner.signal_with(
            GroupSignal::Term,
            proven,
            |pid| (pid == 20).then(|| p(20, 10, 700)),
            |pgid, sig| sent.push((pgid, sig)),
            |_, _| {},
        );
        assert!(matches!(proof, Proof::Ours(_)));
        assert_eq!(sent, vec![(10, GroupSignal::Term)]);
    }

    #[test]
    fn members_of_other_groups_are_ignored() {
        let owner = GroupOwner::claim(&p(10, 10, 500)).unwrap();
        assert_eq!(owner.judge(vec![p(10, 99, 500)]), Proof::Empty);
    }
}

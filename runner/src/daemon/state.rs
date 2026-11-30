use chrono::{DateTime, Utc};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::{Mutex, watch};
use uuid::Uuid;

use crate::approval::ApprovalRouter;
use crate::cloud::protocol::{ClientMsg, RunnerStatus};
use crate::config::schema::{AgentWatchdogConfig, Config};
use crate::daemon::observability::TokenUsage;
use crate::ipc::protocol::{CurrentRunSummary, RunnerStatusSnapshot};

static AUTO_SWAP_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

#[must_use = "dropping AutoSwapGuard releases the process-wide swap claim"]
pub struct AutoSwapGuard;

impl Drop for AutoSwapGuard {
    fn drop(&mut self) {
        AUTO_SWAP_IN_PROGRESS.store(false, Ordering::Release);
    }
}

// `ObservabilitySnapshot` and `ExecCommandSnapshot` moved to the shared
// `pidash-ipc` crate (PDASHOSS01-158) because `ObservabilitySnapshot` is a
// wire type the IPC `Response` reaches into. They are re-exported here so
// every `daemon::state::{ObservabilitySnapshot, ExecCommandSnapshot}` call
// site is unchanged.
pub use pidash_ipc::dto::{ExecCommandSnapshot, ObservabilitySnapshot};

/// Why the daemon is shutting down (NEWPIDASH-253): the trigger the
/// shutdown drain sends with every `DaemonRestart` failure so the issue
/// comment states the real reason. `Unknown` covers legacy callers that
/// only have `shutdown()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DaemonShutdownTrigger {
    SigTerm,
    SigInt,
    ControlSocket,
    Invariant,
    #[default]
    Unknown,
}

impl DaemonShutdownTrigger {
    /// The token rendered inside the drain detail's parentheses.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SigTerm => "SIGTERM",
            Self::SigInt => "SIGINT",
            Self::ControlSocket => "control socket disconnect",
            Self::Invariant => "local invariant failure",
            Self::Unknown => "unknown",
        }
    }

    /// Map a signal trigger to this daemon trigger.
    pub fn from_signal(signal: crate::util::signal::SignalTrigger) -> Self {
        match signal {
            crate::util::signal::SignalTrigger::Term => Self::SigTerm,
            crate::util::signal::SignalTrigger::Int => Self::SigInt,
        }
    }
}

/// One cloud chat runtime counted as tearing down (see
/// [`StateHandle::begin_chat_teardown`]).
pub struct ChatTeardown(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for ChatTeardown {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}
#[derive(Clone)]
pub struct StateHandle {
    inner: Arc<Inner>,
    tx_tick: watch::Sender<u64>,
    pub rx_tick: watch::Receiver<u64>,
    pub tx_status: watch::Sender<RunnerStatus>,
    pub rx_status: watch::Receiver<RunnerStatus>,
    pub tx_in_flight: watch::Sender<Option<Uuid>>,
    pub rx_in_flight: watch::Receiver<Option<Uuid>>,
    pub tx_heartbeat_secs: watch::Sender<u64>,
    pub rx_heartbeat_secs: watch::Receiver<u64>,
    reconnect: Arc<tokio::sync::Notify>,
    shutdown: Arc<tokio::sync::Notify>,
    shutdown_reason: Arc<std::sync::Mutex<Option<DaemonShutdownTrigger>>>,
    /// Terminal reports of the runner's run held until run-end cleanup ends
    /// (PDASHOSS01-417). Shared so the shutdown drain sends the run's real
    /// result rather than a restart failure.
    terminal_hold: Arc<std::sync::Mutex<TerminalHold>>,
    /// Set while a finished run's cleanup is unresolved: its processes may
    /// still use the working copy, so local chat must not claim it.
    cleanup_reserved: Arc<AtomicBool>,
    /// Cloud chat runtimes being torn down whose first cleanup pass has not
    /// ended: their agents may still use the working copy, so local chat
    /// must not claim it (see [`StateHandle::begin_chat_teardown`]).
    chat_teardowns: Arc<std::sync::atomic::AtomicUsize>,
    /// A released terminal report could not be sent: the run's terminal
    /// outbox record must outlive its slot release.
    terminal_undelivered: Arc<AtomicBool>,
    /// A finished run whose terminal report could not be sent: it stays
    /// reported in flight (so the cloud's heartbeat reaper never fails it)
    /// until the outbox retry delivers the report. Kept with the
    /// [`Self::published`] count at the time, which tells that attempt
    /// apart from a new attempt of the same run published later.
    report_pending: Arc<std::sync::Mutex<Option<(Uuid, u64)>>>,
    /// How many times the in-flight run has been published.
    published: Arc<std::sync::atomic::AtomicU64>,
    /// The pending run whose machine-queue slot the runner loop has not
    /// released yet.
    report_slot_held: Arc<std::sync::Mutex<Option<Uuid>>>,
    /// Serializes publishing the in-flight run, so a conditional clear
    /// ([`Self::clear_report_pending`]) checks and clears in one step.
    publish: Arc<Mutex<()>>,
}

/// See [`StateHandle::hold_terminal`].
#[derive(Debug, Default)]
enum TerminalHold {
    #[default]
    Off,
    Holding {
        msgs: Vec<ClientMsg>,
        clear_current_run: bool,
    },
    /// The worker is sending the held reports. They stay here until the
    /// in-flight run is cleared, so a shutdown drain that lands mid-send
    /// still finds the run's real result (and takes over the send).
    Releasing {
        msgs: Vec<ClientMsg>,
        clear_current_run: bool,
    },
    /// The shutdown drain reported the run; later reports are dropped so
    /// the cloud gets one terminal report per run.
    Drained,
}

#[derive(Debug, Clone, Default)]
struct RetryStatus {
    next_retry_at: Option<DateTime<Utc>>,
    reason: Option<String>,
    cloud_deleted_confirmations: u32,
}

struct Inner {
    cfg: Mutex<Config>,
    /// Cached from the first runner at construction time so
    /// ``runner_snapshot()`` doesn't lock ``cfg`` on every poll. Empty
    /// string when the connection has no runners yet.
    name: String,
    project_slug: Option<String>,
    pod_id: Option<Uuid>,
    /// Cached at construction; the daemon doesn't reload `agent_observability_v1`
    /// at runtime in v1, so reading from `Inner` saves a `Mutex<Config>` lock
    /// on every poll.
    agent_observability_v1: bool,
    /// Cached at construction, like `agent_observability_v1`.
    agent_watchdog: AgentWatchdogConfig,
    cloud_url: Mutex<String>,
    started_at: DateTime<Utc>,
    connected: Mutex<bool>,
    last_heartbeat: Mutex<Option<DateTime<Utc>>>,
    /// When this runner last opened a cloud session. `None` until the very
    /// first successful bootstrap — a runner that has never connected shows
    /// `None`, which is exactly the signal `pidash status` needs to flag it.
    last_session_open: Mutex<Option<DateTime<Utc>>>,
    /// Consecutive bootstrap (session-open) failures since the last success.
    /// Incremented on every retry in `HttpLoop::bootstrap_with_retry`, reset
    /// to 0 on a successful open. A non-zero value on a disconnected runner
    /// is the difference between "briefly reconnecting" and "wedged".
    consecutive_bootstrap_failures: Mutex<u32>,
    /// While disconnected: when the next session-open attempt is due, why
    /// the last one failed, and how many consecutive `runner_gone` answers
    /// have been counted toward the local purge (PDASHOSS01-306). All
    /// cleared on a successful open.
    retry: Mutex<RetryStatus>,
    current_run: Mutex<Option<CurrentRunSummary>>,
    /// Reported `RunnerStatus` is **derived** from two independent lanes so the
    /// assign (issue) lane and the chat lane can be active concurrently without
    /// clobbering each other's status. See design
    /// `make_chat_issue_parallel_working` §3.3 (B1). `run_status` is the
    /// assign/connection lane's status (`Idle` / `Busy` / `AwaitingReauth`), set
    /// by `set_current_run` and `set_run_status`; `chat_active` is whether the
    /// chat lane is mid-turn, set by `set_chat_active`. `recompute_status()`
    /// publishes the combined value: an `AwaitingReauth` / `Reconnecting`
    /// override wins; otherwise `Busy` if the run lane is `Busy` or the chat
    /// lane is active; otherwise `Idle`.
    run_status: Mutex<RunnerStatus>,
    chat_active: Mutex<bool>,
    /// The shared approval router, injected after construction. The
    /// approvals-pending count reported on the wire is read **live** from this
    /// single source rather than a separately-stamped scalar, so the assign and
    /// chat lanes (which share one router) can't clobber each other's count.
    /// See design `make_chat_issue_parallel_working` §3.3 (B3). `None` for the
    /// daemon-aggregate state, which has no per-runner router.
    approval_router: std::sync::Mutex<Option<ApprovalRouter>>,
    runner_id: Mutex<Option<Uuid>>,
    /// Latest version advisory the cloud has pushed via the welcome
    /// frame. `(latest_announced, min_required)`. Populated on every
    /// welcome receipt; cleared on `set_connected(false)` is *not*
    /// done deliberately — operators looking at a recently-
    /// disconnected daemon still want to see the last advisory.
    update_advisory: Mutex<(Option<String>, Option<String>)>,
    /// Version of `~/.local/bin/pidash` after the most recent successful
    /// auto-swap. `None` until a swap has actually happened; once `Some`,
    /// the IPC advisory shows "restart to apply" instead of "update
    /// available" because the new bytes are already on disk.
    on_disk_version: Mutex<Option<String>>,
    /// Per-active-run observability snapshot. One `Mutex` over the whole
    /// struct (rather than seven `Mutex<Option<T>>` fields) so that:
    ///   1. `reset_run_snapshot()` is a single assignment — adding a
    ///      future field cannot silently leak across run boundaries.
    ///   2. `note_agent_event` stamps `last_event_at` / `last_event_kind`
    ///      / `last_event_summary` atomically — no concurrent reader can
    ///      see a partial update.
    ///   3. `observability_snapshot()` is one lock + one clone instead
    ///      of seven independent locks.
    ///
    /// Collectively wiped on rid change in `set_current_run` so a freshly
    /// assigned run never inherits stale metrics.
    run_snapshot: Mutex<ObservabilitySnapshot>,
    /// Activity-watchdog health of the in-flight run, reported on every poll
    /// regardless of `agent_observability_v1` (it is lifecycle, not optional
    /// telemetry). Wiped with `run_snapshot` on run-id change.
    agent_health: Mutex<AgentHealthReport>,
}

/// Activity-watchdog health of the in-flight run, as the supervisor last
/// stamped it. See `AgentWatchdogConfig` for the thresholds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentHealthReport {
    /// When the agent last emitted an event. `None` until the run's
    /// watchdog arms.
    pub last_activity_at: Option<DateTime<Utc>>,
    /// True once the run has gone `unhealthy_after_hours` without an agent
    /// event; cleared by the next event.
    pub unhealthy: bool,
}

impl AgentHealthReport {
    /// Wire value for the poll status: `"unhealthy"` or `"healthy"`.
    pub fn wire_label(&self) -> &'static str {
        if self.unhealthy {
            "unhealthy"
        } else {
            "healthy"
        }
    }
}

impl StateHandle {
    pub fn new(cfg: Config) -> Self {
        let (tx_tick, rx_tick) = watch::channel(0u64);
        let (tx_status, rx_status) = watch::channel(RunnerStatus::Idle);
        let (tx_in_flight, rx_in_flight) = watch::channel(None);
        let (tx_heartbeat_secs, rx_heartbeat_secs) = watch::channel(25u64);
        let (name, project_slug, pod_id) = match cfg.primary_runner() {
            Some(r) => (r.name.clone(), r.project_slug.clone(), r.pod_id),
            None => (String::new(), None, None),
        };
        let cloud_url = cfg.daemon.cloud_url.clone();
        let agent_observability_v1 = cfg.daemon.agent_observability_v1;
        let agent_watchdog = cfg.daemon.agent_watchdog;
        Self {
            inner: Arc::new(Inner {
                cfg: Mutex::new(cfg),
                name,
                project_slug,
                pod_id,
                agent_observability_v1,
                agent_watchdog,
                cloud_url: Mutex::new(cloud_url),
                started_at: Utc::now(),
                connected: Mutex::new(false),
                last_heartbeat: Mutex::new(None),
                last_session_open: Mutex::new(None),
                consecutive_bootstrap_failures: Mutex::new(0),
                retry: Mutex::new(RetryStatus::default()),
                current_run: Mutex::new(None),
                run_status: Mutex::new(RunnerStatus::Idle),
                chat_active: Mutex::new(false),
                approval_router: std::sync::Mutex::new(None),
                runner_id: Mutex::new(None),
                update_advisory: Mutex::new((None, None)),
                on_disk_version: Mutex::new(None),
                run_snapshot: Mutex::new(ObservabilitySnapshot::default()),
                agent_health: Mutex::new(AgentHealthReport::default()),
            }),
            tx_tick,
            rx_tick,
            tx_status,
            rx_status,
            tx_in_flight,
            rx_in_flight,
            tx_heartbeat_secs,
            rx_heartbeat_secs,
            reconnect: Arc::new(tokio::sync::Notify::new()),
            shutdown: Arc::new(tokio::sync::Notify::new()),
            shutdown_reason: Arc::new(std::sync::Mutex::new(None)),
            terminal_hold: Arc::new(std::sync::Mutex::new(TerminalHold::Off)),
            cleanup_reserved: Arc::new(AtomicBool::new(false)),
            chat_teardowns: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            terminal_undelivered: Arc::new(AtomicBool::new(false)),
            report_pending: Arc::new(std::sync::Mutex::new(None)),
            published: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            report_slot_held: Arc::new(std::sync::Mutex::new(None)),
            publish: Arc::new(Mutex::new(())),
        }
    }

    fn lock_terminal_hold(&self) -> std::sync::MutexGuard<'_, TerminalHold> {
        self.terminal_hold.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Start holding the run's terminal reports (and the clearing of the
    /// in-flight run) until [`Self::begin_release`]. Once the shutdown
    /// drain has reported the run, nothing more is held or sent.
    pub fn hold_terminal(&self) {
        self.terminal_undelivered.store(false, Ordering::SeqCst);
        let mut hold = self.lock_terminal_hold();
        if !matches!(*hold, TerminalHold::Drained) {
            *hold = TerminalHold::Holding {
                msgs: Vec::new(),
                clear_current_run: false,
            };
        }
    }

    /// Route a terminal report: `Some` to send it now, `None` when it was
    /// held, or dropped because the shutdown drain already reported the run.
    pub fn hold_terminal_msg(&self, msg: ClientMsg) -> Option<ClientMsg> {
        match &mut *self.lock_terminal_hold() {
            TerminalHold::Off | TerminalHold::Releasing { .. } => Some(msg),
            TerminalHold::Holding { msgs, .. } => {
                msgs.push(msg);
                None
            }
            TerminalHold::Drained => {
                tracing::info!(
                    "run already reported by the shutdown drain; terminal report dropped"
                );
                None
            }
        }
    }

    /// Whether terminal reports are being held right now (not yet released,
    /// and not taken by the shutdown drain) and exactly one is held: the
    /// first, which is the result delivery sends first and so the one the
    /// terminal outbox keeps (first write wins).
    pub fn holding_first_terminal(&self) -> bool {
        matches!(&*self.lock_terminal_hold(), TerminalHold::Holding { msgs, .. } if msgs.len() == 1)
    }

    /// Defer clearing the in-flight run while reports are held, so the
    /// shutdown drain still sees the run. `false`: clear it now.
    pub fn defer_clear_current_run(&self) -> bool {
        match &mut *self.lock_terminal_hold() {
            TerminalHold::Holding {
                clear_current_run, ..
            } => {
                *clear_current_run = true;
                true
            }
            TerminalHold::Off | TerminalHold::Releasing { .. } | TerminalHold::Drained => false,
        }
    }

    /// Stop holding and start sending: the held reports to send, in order.
    /// They stay visible to the shutdown drain until
    /// [`Self::finish_release`]; check [`Self::releasing`] before each
    /// send, since once the drain took them it owns the send.
    pub fn begin_release(&self) -> Vec<ClientMsg> {
        let mut hold = self.lock_terminal_hold();
        match std::mem::take(&mut *hold) {
            TerminalHold::Holding {
                msgs,
                clear_current_run,
            } => {
                let out = msgs.clone();
                *hold = TerminalHold::Releasing {
                    msgs,
                    clear_current_run,
                };
                out
            }
            TerminalHold::Off => Vec::new(),
            other => {
                *hold = other;
                Vec::new()
            }
        }
    }

    /// Whether the worker still owns sending the released reports (the
    /// shutdown drain has not taken them).
    pub fn releasing(&self) -> bool {
        matches!(*self.lock_terminal_hold(), TerminalHold::Releasing { .. })
    }

    /// Whether the in-flight run must be cleared once the released reports
    /// are sent: its clearing was deferred, or the drain reported it.
    pub fn release_clears_current_run(&self) -> bool {
        match &*self.lock_terminal_hold() {
            TerminalHold::Releasing {
                clear_current_run, ..
            } => *clear_current_run,
            TerminalHold::Drained => true,
            TerminalHold::Off | TerminalHold::Holding { .. } => false,
        }
    }

    /// End the release: call after the in-flight run was cleared (when
    /// [`Self::release_clears_current_run`] asked for it), so the drain
    /// never sees an in-flight run with its result already gone.
    pub fn finish_release(&self) {
        let mut hold = self.lock_terminal_hold();
        if matches!(*hold, TerminalHold::Releasing { .. }) {
            *hold = TerminalHold::Off;
        }
    }

    /// Whether the shutdown drain has taken this runner's terminal reports
    /// (and with them the run's terminal outbox record).
    pub fn terminal_drained(&self) -> bool {
        matches!(*self.lock_terminal_hold(), TerminalHold::Drained)
    }

    /// For the shutdown drain: take the reports held so far (empty while the
    /// run is still executing), including ones the worker is sending right
    /// now, and drop any later ones. From here the drain owns the send.
    pub fn take_terminal_for_drain(&self) -> Vec<ClientMsg> {
        self.take_terminal_for_drain_then(|msgs| msgs)
    }

    /// [`Self::take_terminal_for_drain`], running `then` on the taken
    /// reports while the hold is still locked. The worker cannot see the
    /// hold as drained (and release the run's queue slot on that basis)
    /// until `then` returns, so the drain can durably record the result
    /// before the slot it belongs to can go.
    pub fn take_terminal_for_drain_then<R>(&self, then: impl FnOnce(Vec<ClientMsg>) -> R) -> R {
        let mut hold = self.lock_terminal_hold();
        let msgs = match std::mem::replace(&mut *hold, TerminalHold::Drained) {
            TerminalHold::Holding { msgs, .. } | TerminalHold::Releasing { msgs, .. } => msgs,
            TerminalHold::Off | TerminalHold::Drained => Vec::new(),
        };
        then(msgs)
    }

    /// Record that the worker failed to send a released terminal report.
    pub fn note_terminal_undelivered(&self) {
        self.terminal_undelivered.store(true, Ordering::SeqCst);
    }

    /// Whether the last released terminal report went unsent (and reset the
    /// mark): its outbox record must then be kept for the retry.
    pub fn take_terminal_undelivered(&self) -> bool {
        self.terminal_undelivered.swap(false, Ordering::SeqCst)
    }

    /// Keep `run_id` reported in flight until its report is delivered
    /// (see [`Self::clear_report_pending`]).
    /// [`Self::set_report_pending`] for a run whose machine-queue slot is
    /// still held; [`Self::note_slot_released`] records its release.
    pub fn set_report_pending_slot_held(&self, run_id: Uuid) {
        *self
            .report_slot_held
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(run_id);
        self.set_report_pending(run_id);
    }

    /// The runner loop released `run_id`'s machine-queue slot.
    pub fn note_slot_released(&self, run_id: Uuid) {
        let mut held = self
            .report_slot_held
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if *held == Some(run_id) {
            *held = None;
        }
    }

    /// A pending run whose machine-queue slot is still held, if any.
    pub fn report_slot_held(&self) -> Option<Uuid> {
        *self
            .report_slot_held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_report_pending(&self, run_id: Uuid) {
        let published = self.published.load(Ordering::SeqCst);
        *self
            .report_pending
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((run_id, published));
    }

    /// The finished run kept in flight until its report is delivered.
    pub fn report_pending(&self) -> Option<Uuid> {
        self.report_pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map(|(run_id, _)| run_id)
    }

    /// `run_id`'s report reached the cloud (or was rejected for good): stop
    /// reporting it in flight, unless a later run, or a later attempt of
    /// the same run, has been published since.
    pub async fn clear_report_pending(&self, run_id: Uuid) {
        let cleared = {
            let mut pending = self
                .report_pending
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match *pending {
                Some((id, published)) if id == run_id => {
                    *pending = None;
                    Some(published)
                }
                _ => None,
            }
        };
        if let Some(published) = cleared {
            // Checked and cleared under the publish lock: a newer run or
            // attempt published meanwhile keeps its in-flight marker.
            let _publish = self.publish.lock().await;
            if *self.rx_in_flight.borrow() == Some(run_id)
                && self.published.load(Ordering::SeqCst) == published
            {
                self.publish_current_run(None).await;
            }
        }
    }

    /// Mark whether a finished run's cleanup is unresolved.
    /// While set, the runner reports `Busy` (with no in-flight run): it
    /// refuses every assignment, so it must not advertise itself as idle.
    pub async fn set_cleanup_reserved(&self, reserved: bool) {
        self.mark_cleanup_reserved(reserved);
        self.publish_status().await;
    }

    /// Set the cleanup reservation without publishing the status (for a
    /// caller that must change it under its own lock); follow it with
    /// [`Self::publish_status`].
    pub fn mark_cleanup_reserved(&self, reserved: bool) {
        self.cleanup_reserved.store(reserved, Ordering::SeqCst);
    }

    /// Recompute and publish the reported status.
    pub async fn publish_status(&self) {
        self.recompute_status().await;
        self.tick();
    }

    /// Whether a finished run's cleanup is unresolved, so its processes
    /// may still use the working copy.
    pub fn cleanup_reserved(&self) -> bool {
        self.cleanup_reserved.load(Ordering::SeqCst)
    }

    /// Count a cloud chat runtime as tearing down until the guard drops.
    /// Taken before its bridge shuts down, so local chat never sees the
    /// working copy free while the runtime's agents are still stopping.
    pub fn begin_chat_teardown(&self) -> ChatTeardown {
        self.chat_teardowns.fetch_add(1, Ordering::SeqCst);
        ChatTeardown(self.chat_teardowns.clone())
    }

    /// Whether a cloud chat runtime is still being torn down.
    pub fn chat_teardown_pending(&self) -> bool {
        self.chat_teardowns.load(Ordering::SeqCst) > 0
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.rx_tick.clone()
    }

    /// Whether the runner should serialise the per-active-run observability
    /// snapshot on its `PollStatus`. Cached at construction.
    pub fn agent_observability_v1(&self) -> bool {
        self.inner.agent_observability_v1
    }

    /// Passive-kill watchdog thresholds. Cached at construction.
    pub fn agent_watchdog(&self) -> AgentWatchdogConfig {
        self.inner.agent_watchdog
    }

    /// Stamp the in-flight run's activity-watchdog health.
    pub async fn set_agent_health(&self, report: AgentHealthReport) {
        *self.inner.agent_health.lock().await = report;
        self.tick();
    }

    pub async fn agent_health(&self) -> AgentHealthReport {
        self.inner.agent_health.lock().await.clone()
    }

    /// Cut this runner's current reconnect wait short and retry with a
    /// fresh backoff. `notify_one` stores a permit when nothing is waiting,
    /// so a kick that lands mid-request still applies to the next wait.
    pub fn force_reconnect(&self) {
        self.reconnect.notify_one();
    }

    pub fn reconnect_notified(&self) -> Arc<tokio::sync::Notify> {
        self.reconnect.clone()
    }

    pub fn shutdown(&self) {
        self.shutdown_with_reason(DaemonShutdownTrigger::Unknown);
    }

    /// Shutdown with the recorded trigger (NEWPIDASH-253). The first
    /// reason wins: later calls still notify (e.g. a test teardown), but
    /// the drain reports the first cause.
    pub fn shutdown_with_reason(&self, trigger: DaemonShutdownTrigger) {
        {
            let mut guard = self
                .shutdown_reason
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if guard.is_none() {
                *guard = Some(trigger);
            }
        }
        self.shutdown.notify_waiters();
    }

    /// The recorded shutdown trigger, `None` before any shutdown call.
    pub fn shutdown_reason(&self) -> Option<DaemonShutdownTrigger> {
        *self
            .shutdown_reason
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub fn shutdown_notified(&self) -> Arc<tokio::sync::Notify> {
        self.shutdown.clone()
    }

    fn tick(&self) {
        let prev = *self.tx_tick.borrow();
        let _ = self.tx_tick.send(prev.wrapping_add(1));
    }

    pub async fn set_connected(&self, v: bool) {
        *self.inner.connected.lock().await = v;
        self.tick();
    }

    pub async fn set_heartbeat(&self, ts: DateTime<Utc>) {
        *self.inner.last_heartbeat.lock().await = Some(ts);
        self.tick();
    }

    /// Mark a successful cloud session-open: stamp the time and clear the
    /// consecutive-failure counter. Connection-level `connected` is still
    /// driven by welcome receipt (`set_connected`); this records the more
    /// precise "the HTTP session opened" signal one step earlier.
    pub async fn note_session_open(&self) {
        *self.inner.last_session_open.lock().await = Some(Utc::now());
        *self.inner.consecutive_bootstrap_failures.lock().await = 0;
        *self.inner.retry.lock().await = RetryStatus::default();
        self.tick();
    }

    /// Record when the next session-open attempt is due and why the last
    /// one failed, for `pidash status`.
    pub async fn note_retry_scheduled(
        &self,
        next_retry_at: DateTime<Utc>,
        reason: String,
        cloud_deleted_confirmations: u32,
    ) {
        *self.inner.retry.lock().await = RetryStatus {
            next_retry_at: Some(next_retry_at),
            reason: Some(reason),
            cloud_deleted_confirmations,
        };
        self.tick();
    }

    /// A long-poll on an established session failed transiently (cloud
    /// outage, proxy error page, timeout). The session may still be valid,
    /// but until a poll gets through the runner is not reachable, so show
    /// it DISCONNECTED with when the next poll is due.
    pub async fn note_poll_failure(&self, next_retry_at: DateTime<Utc>, reason: String) {
        *self.inner.connected.lock().await = false;
        *self.inner.retry.lock().await = RetryStatus {
            next_retry_at: Some(next_retry_at),
            reason: Some(reason),
            cloud_deleted_confirmations: 0,
        };
        self.tick();
    }

    /// A long-poll got through again after [`Self::note_poll_failure`].
    pub async fn note_poll_recovered(&self) {
        *self.inner.connected.lock().await = true;
        *self.inner.retry.lock().await = RetryStatus::default();
        self.tick();
    }

    /// Record one failed bootstrap attempt and return the new running count
    /// of consecutive failures (for the caller's log line).
    pub async fn note_bootstrap_failure(&self) -> u32 {
        let mut guard = self.inner.consecutive_bootstrap_failures.lock().await;
        *guard = guard.saturating_add(1);
        let count = *guard;
        drop(guard);
        self.tick();
        count
    }

    /// Publish a new attempt of `s.run_id`. An earlier attempt of the same
    /// run may still be marked as only reporting its result; that marker
    /// belongs to the old attempt, so it is dropped in the same step.
    pub async fn begin_attempt(&self, s: CurrentRunSummary) {
        let _publish = self.publish.lock().await;
        {
            let mut pending = self
                .report_pending
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if pending.is_some_and(|(id, _)| id == s.run_id) {
                *pending = None;
            }
        }
        self.publish_current_run(Some(s)).await;
    }

    pub async fn set_current_run(&self, s: Option<CurrentRunSummary>) {
        let _publish = self.publish.lock().await;
        self.publish_current_run(s).await;
    }

    async fn publish_current_run(&self, s: Option<CurrentRunSummary>) {
        self.published.fetch_add(1, Ordering::SeqCst);
        let next = s.as_ref().map(|r| r.run_id);
        let prev = *self.tx_in_flight.borrow();
        // Clear the per-run observability snapshot only on a run-id
        // *change*. Re-stamping the same run id during startup
        // (supervisor early-stamp + worker re-stamp at supervisor.rs:803)
        // must not erase live values.
        // `set_current_run(None)` on a finished run does NOT reset; the
        // last-known values remain on the next poll until a new run starts.
        let must_reset = match (prev, next) {
            (Some(p), Some(n)) => p != n,
            (None, Some(_)) => true,
            _ => false,
        };
        if must_reset {
            self.reset_run_snapshot().await;
        }
        *self.inner.current_run.lock().await = s;
        let _ = self.tx_in_flight.send(next);
        // Set the assign-lane status and publish the DERIVED reported status
        // (which also folds in the chat lane). See B1 in the design.
        *self.inner.run_status.lock().await = if next.is_some() {
            RunnerStatus::Busy
        } else {
            RunnerStatus::Idle
        };
        self.recompute_status().await;
        self.tick();
    }

    /// Recompute and publish the derived reported status from the two lanes.
    /// `AwaitingReauth` / `Reconnecting` (run-lane overrides) win; otherwise
    /// `Busy` if the run lane is `Busy`, the chat lane is active, or a
    /// finished run's cleanup is unresolved; else `Idle`.
    async fn recompute_status(&self) {
        let run_status = *self.inner.run_status.lock().await;
        let chat_active = *self.inner.chat_active.lock().await;
        let reported = match run_status {
            RunnerStatus::AwaitingReauth | RunnerStatus::Reconnecting => run_status,
            RunnerStatus::Busy => RunnerStatus::Busy,
            RunnerStatus::Idle => {
                if chat_active || self.cleanup_reserved() {
                    RunnerStatus::Busy
                } else {
                    RunnerStatus::Idle
                }
            }
        };
        let _ = self.tx_status.send(reported);
    }

    /// Set the assign/connection-lane status (`Idle` / `Busy` / `AwaitingReauth`)
    /// and republish the derived status. The chat lane uses `set_chat_active`
    /// instead, so a chat turn never clobbers an in-flight run's `Busy`.
    pub async fn set_run_status(&self, s: RunnerStatus) {
        *self.inner.run_status.lock().await = s;
        self.recompute_status().await;
        self.tick();
    }

    /// Mark the chat lane active/idle and republish the derived status. Never
    /// clobbers an in-flight run's `Busy` or an `AwaitingReauth` override — a
    /// chat turn ending while an issue still runs keeps the runner `Busy`.
    pub async fn set_chat_active(&self, active: bool) {
        *self.inner.chat_active.lock().await = active;
        self.recompute_status().await;
        self.tick();
    }

    /// Wipe the per-run observability snapshot. Called by
    /// `set_current_run` when the in-flight run id changes, and is safe
    /// to call directly from tests.
    pub async fn reset_run_snapshot(&self) {
        *self.inner.run_snapshot.lock().await = ObservabilitySnapshot::default();
        *self.inner.agent_health.lock().await = AgentHealthReport::default();
        self.tick();
    }

    /// Bump `last_event_at` and stamp `kind` / `summary` atomically.
    /// Called from `pump_events` on every `BridgeEvent` regardless of variant.
    pub async fn note_agent_event(&self, ts: DateTime<Utc>, kind: &str, summary: Option<&str>) {
        let mut snap = self.inner.run_snapshot.lock().await;
        snap.last_event_at = Some(ts);
        snap.last_event_kind = Some(kind.to_string());
        if let Some(s) = summary {
            snap.last_event_summary = Some(s.to_string());
        }
        drop(snap);
        self.tick();
    }

    pub async fn set_agent_pid(&self, pid: Option<u32>) {
        self.inner.run_snapshot.lock().await.agent_pid = pid;
        self.tick();
    }

    pub async fn set_agent_alive(&self, alive: bool) {
        self.inner.run_snapshot.lock().await.agent_subprocess_alive = Some(alive);
        self.tick();
    }

    pub async fn set_tokens(&self, usage: TokenUsage) {
        self.inner.run_snapshot.lock().await.tokens = Some(usage);
        self.tick();
    }

    pub async fn set_model(&self, model: Option<String>) {
        self.inner.run_snapshot.lock().await.model = model.filter(|s| !s.is_empty());
        self.tick();
    }

    pub async fn incr_turn(&self) {
        let mut snap = self.inner.run_snapshot.lock().await;
        snap.turn_count = Some(snap.turn_count.unwrap_or(0).saturating_add(1));
        drop(snap);
        self.tick();
    }

    /// Stash the most recent shell command the agent kicked off, for use
    /// by the `RunFailed` enrichment helper. Called from
    /// `supervisor.handle_bridge_event` on `item/started` Raw frames whose
    /// item is a `commandExecution`.
    pub async fn note_exec_command(&self, snapshot: ExecCommandSnapshot) {
        self.inner.run_snapshot.lock().await.last_exec_command = Some(snapshot);
        self.tick();
    }

    /// Mark the last observed command tool completed when the protocol gives
    /// us a matching completion/result event. Matching requires both the
    /// stored command and the completion hint to carry the same explicit
    /// tool id — a stored command without an id is never marked completed
    /// by a completion event, even one that also lacks an id. This avoids
    /// the regression where a malformed `tool_result` (missing
    /// `tool_use_id`) could mark an unrelated stored command as done.
    pub async fn note_exec_command_completed(
        &self,
        tool_call_id: &str,
        success: Option<bool>,
        completed_at: DateTime<Utc>,
    ) {
        let mut snap = self.inner.run_snapshot.lock().await;
        let Some(cmd) = snap.last_exec_command.as_mut() else {
            return;
        };
        if cmd.tool_call_id.as_deref() == Some(tool_call_id) {
            cmd.completed_at = Some(completed_at);
            cmd.completed_success = success;
        }
        drop(snap);
        self.tick();
    }

    /// Snapshot the volatile observability fields for one poll. One lock
    /// + one clone — adding a new field to `ObservabilitySnapshot`
    ///   automatically participates without touching this method.
    pub async fn observability_snapshot(&self) -> ObservabilitySnapshot {
        self.inner.run_snapshot.lock().await.clone()
    }

    pub async fn incr_current_run_events(&self) {
        let mut guard = self.inner.current_run.lock().await;
        if let Some(run) = guard.as_mut() {
            run.events = run.events.saturating_add(1);
        }
        drop(guard);
        self.tick();
    }

    /// Inject the shared approval router so the pending count can be read live.
    /// Called once per `RunnerInstance` after both the state and the router
    /// exist. Idempotent.
    pub fn set_approval_router(&self, router: ApprovalRouter) {
        *self
            .inner
            .approval_router
            .lock()
            .expect("approval_router mutex poisoned") = Some(router);
    }

    /// Notify reactive consumers (IPC/TUI) that the approval set changed. The
    /// count itself is read live from the router, so this only ticks — both
    /// lanes call it instead of stamping a (potentially stale) scalar.
    pub fn note_approvals_changed(&self) {
        self.tick();
    }

    /// Live approvals-pending count from the single shared router (0 when no
    /// router is injected, e.g. the daemon-aggregate state).
    pub async fn approvals_pending_value(&self) -> usize {
        let router = self
            .inner
            .approval_router
            .lock()
            .expect("approval_router mutex poisoned")
            .clone();
        match router {
            Some(r) => r.list_pending().await.len(),
            None => 0,
        }
    }

    pub async fn set_config(&self, cfg: Config) {
        *self.inner.cfg.lock().await = cfg;
        self.tick();
    }

    pub async fn set_runner_id(&self, id: Uuid) {
        *self.inner.runner_id.lock().await = Some(id);
        self.tick();
    }

    /// Per-runner snapshot. The IPC server aggregates these across
    /// every configured `RunnerInstance` into the wire-level
    /// `StatusSnapshot { daemon, runners }`. `observability` is included
    /// only when the daemon was started with `agent_observability_v1`,
    /// so a TUI built against an older daemon (or against a daemon with
    /// observability disabled) sees `None` and renders blanks.
    pub async fn runner_snapshot(&self) -> RunnerStatusSnapshot {
        let status = { *self.rx_status.borrow() };
        let runner_id = *self.inner.runner_id.lock().await;
        let connected = *self.inner.connected.lock().await;
        let last_heartbeat = *self.inner.last_heartbeat.lock().await;
        let last_session_open = *self.inner.last_session_open.lock().await;
        let consecutive_bootstrap_failures =
            *self.inner.consecutive_bootstrap_failures.lock().await;
        let retry = self.inner.retry.lock().await.clone();
        let current_run = self.inner.current_run.lock().await.clone();
        let approvals_pending = self.approvals_pending_value().await;
        let observability = if self.inner.agent_observability_v1 {
            Some(self.inner.run_snapshot.lock().await.clone())
        } else {
            None
        };
        RunnerStatusSnapshot {
            runner_id: runner_id.unwrap_or_else(Uuid::nil),
            name: self.inner.name.clone(),
            project_slug: self.inner.project_slug.clone(),
            pod_id: self.inner.pod_id,
            status,
            connected,
            current_run,
            approvals_pending,
            last_heartbeat,
            last_session_open,
            consecutive_bootstrap_failures,
            next_retry_at: if connected { None } else { retry.next_retry_at },
            disconnect_reason: if connected { None } else { retry.reason },
            cloud_deleted_confirmations: retry.cloud_deleted_confirmations,
            workspace_signed_out: false,
            observability,
        }
    }

    /// Connection-level facts shared across every runner the daemon
    /// hosts.
    pub async fn daemon_info(&self) -> crate::ipc::protocol::DaemonInfo {
        let uptime = (Utc::now() - self.inner.started_at).num_seconds().max(0) as u64;
        let cloud_url = self.inner.cloud_url.lock().await.clone();
        let connected = *self.inner.connected.lock().await;
        let (latest_announced, min_required) = self.inner.update_advisory.lock().await.clone();
        let on_disk_version = self.inner.on_disk_version.lock().await.clone();
        let auto_update_enabled = self.inner.cfg.lock().await.daemon.auto_update;
        // Only synthesise `update` when the cloud has actually announced
        // something. A "no advisory" daemon should not surface an empty
        // banner — keep `update: None` in that case.
        let update =
            if latest_announced.is_some() || min_required.is_some() || on_disk_version.is_some() {
                Some(crate::ipc::protocol::UpdateAdvisory {
                    running_version: crate::RUNNER_VERSION.to_string(),
                    on_disk_version,
                    latest_announced,
                    min_required,
                    auto_update_enabled,
                })
            } else {
                None
            };
        crate::ipc::protocol::DaemonInfo {
            cloud_url,
            connected,
            uptime_secs: uptime,
            update,
            run_queue: None,
        }
    }

    /// Record the version advisory carried on a welcome frame. Either
    /// or both fields may be `None`; production callers pass `None` when
    /// the cloud has no `LATEST_RUNNER_VERSION` / `MIN_RUNNER_VERSION`
    /// announcement, which clears any prior advisory.
    pub async fn set_update_advisory(&self, latest: Option<String>, min: Option<String>) {
        let mut guard = self.inner.update_advisory.lock().await;
        *guard = (latest, min);
    }

    /// Read auto-update toggle directly from the live config snapshot.
    /// Cheap — single mutex acquisition.
    pub async fn auto_update_enabled(&self) -> bool {
        self.inner.cfg.lock().await.daemon.auto_update
    }

    /// Attempt to claim the process-wide auto-swap guard. Returns a guard if
    /// we won the race, or ``None`` if any runner loop in this daemon already
    /// has a swap in flight. Dropping the guard releases the claim, so tests
    /// and production tasks cannot leak cross-runner state by returning early.
    pub fn try_claim_swap(&self) -> Option<AutoSwapGuard> {
        if AUTO_SWAP_IN_PROGRESS
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            Some(AutoSwapGuard)
        } else {
            None
        }
    }

    /// Record the on-disk version after a successful swap.
    pub async fn set_on_disk_version(&self, version: String) {
        *self.inner.on_disk_version.lock().await = Some(version);
    }

    /// Current on-disk version, if a swap has landed. `None` until the
    /// auto-update path or `pidash update` has successfully swapped at
    /// least once during this daemon's lifetime.
    pub async fn on_disk_version(&self) -> Option<String> {
        self.inner.on_disk_version.lock().await.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_state() -> StateHandle {
        StateHandle::new(Config {
            engine: Default::default(),
            auth: Default::default(),
            auth_event: None,
            version: 2,
            daemon: Default::default(),
            runners: vec![],
            cli: None,
        })
    }

    fn summary(run_id: Uuid, status: &str) -> CurrentRunSummary {
        CurrentRunSummary {
            run_id,
            thread_id: None,
            status: status.to_string(),
            started_at: Utc::now(),
            events: 0,
        }
    }

    /// Review of #3501 at 5542f04 (MUST 4): a runner held by unresolved
    /// run-end cleanup refuses every assignment, so it must not report
    /// `Idle` once the finished run is cleared; it reports `Busy` (with no
    /// in-flight run) until the reservation clears.
    #[tokio::test]
    async fn a_cleanup_reserved_runner_reports_busy_without_a_run() {
        let state = empty_state();
        let run_id = Uuid::new_v4();
        state
            .set_current_run(Some(summary(run_id, "running")))
            .await;
        state.set_cleanup_reserved(true).await;
        state.set_current_run(None).await;
        assert!(state.rx_in_flight.borrow().is_none());
        assert!(
            matches!(*state.rx_status.borrow(), RunnerStatus::Busy),
            "a cleanup-reserved runner reported Idle"
        );
        state.set_cleanup_reserved(false).await;
        assert!(matches!(*state.rx_status.borrow(), RunnerStatus::Idle));
    }

    #[tokio::test]
    async fn fresh_runner_snapshot_reports_disconnected_with_no_session() {
        let state = empty_state();
        let snap = state.runner_snapshot().await;
        assert!(
            !snap.connected,
            "a runner that never connected is not connected"
        );
        assert!(snap.last_session_open.is_none(), "no session opened yet");
        assert_eq!(snap.consecutive_bootstrap_failures, 0);
    }

    #[tokio::test]
    async fn bootstrap_failures_accumulate_then_session_open_resets() {
        let state = empty_state();
        assert_eq!(state.note_bootstrap_failure().await, 1);
        assert_eq!(state.note_bootstrap_failure().await, 2);
        assert_eq!(state.note_bootstrap_failure().await, 3);

        let snap = state.runner_snapshot().await;
        assert_eq!(snap.consecutive_bootstrap_failures, 3);
        assert!(snap.last_session_open.is_none());

        // A successful open clears the counter and stamps the time.
        state.note_session_open().await;
        let snap = state.runner_snapshot().await;
        assert_eq!(snap.consecutive_bootstrap_failures, 0);
        assert!(snap.last_session_open.is_some());

        // Failures after a successful open count from zero again.
        assert_eq!(state.note_bootstrap_failure().await, 1);
    }

    #[tokio::test]
    async fn retry_status_shows_while_disconnected_and_clears_on_open() {
        let state = empty_state();
        let at = Utc::now() + chrono::Duration::hours(2);
        state
            .note_retry_scheduled(at, "server unreachable".into(), 0)
            .await;
        let snap = state.runner_snapshot().await;
        assert_eq!(snap.next_retry_at, Some(at));
        assert_eq!(
            snap.disconnect_reason.as_deref(),
            Some("server unreachable")
        );

        state
            .note_retry_scheduled(at, "deleted in cloud; confirming 4/10".into(), 4)
            .await;
        assert_eq!(state.runner_snapshot().await.cloud_deleted_confirmations, 4);

        state.note_session_open().await;
        let snap = state.runner_snapshot().await;
        assert_eq!(snap.next_retry_at, None);
        assert_eq!(snap.disconnect_reason, None);
        assert_eq!(snap.cloud_deleted_confirmations, 0);
    }

    #[tokio::test]
    async fn update_advisory_round_trips_to_daemon_info() {
        let state = empty_state();
        // Default: no advisory seen yet -> daemon_info reports none.
        assert!(state.daemon_info().await.update.is_none());

        // Welcome with latest + min populates the advisory.
        state
            .set_update_advisory(Some("0.1.3".into()), Some("0.1.2".into()))
            .await;
        let info = state.daemon_info().await;
        let adv = info.update.expect("advisory should be populated");
        assert_eq!(adv.latest_announced.as_deref(), Some("0.1.3"));
        assert_eq!(adv.min_required.as_deref(), Some("0.1.2"));
        assert_eq!(adv.running_version, crate::RUNNER_VERSION);
        assert!(adv.on_disk_version.is_none(), "no swap has happened yet");
        // Default config has auto_update = true (see DaemonConfig::default).
        assert!(adv.auto_update_enabled);

        // Cloud that explicitly clears its advisory drops back to None.
        state.set_update_advisory(None, None).await;
        assert!(state.daemon_info().await.update.is_none());
    }

    #[test]
    fn auto_swap_guard_releases_on_drop() {
        let state = empty_state();
        let guard = state.try_claim_swap().expect("first claim should win");
        assert!(state.try_claim_swap().is_none());
        drop(guard);
        assert!(state.try_claim_swap().is_some());
    }

    /// The outbox retry clears a delivered run's pending report while the
    /// cloud may already be assigning the next run. If the new run is
    /// published between the retry's check and its clear, the clear must
    /// not erase the new run's in-flight marker.
    #[tokio::test(flavor = "current_thread")]
    async fn clearing_a_pending_report_never_erases_a_newer_run() {
        let state = empty_state();
        let old = Uuid::new_v4();
        let new = Uuid::new_v4();
        state.set_current_run(Some(summary(old, "running"))).await;
        state.set_report_pending(old);

        // Hold the run slot so both writers queue up on it: the new run's
        // publish first, then the retry's clear.
        let slot = state.inner.current_run.lock().await;
        let publish = tokio::spawn({
            let state = state.clone();
            async move { state.set_current_run(Some(summary(new, "preparing"))).await }
        });
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        let clear = tokio::spawn({
            let state = state.clone();
            async move { state.clear_report_pending(old).await }
        });
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        drop(slot);
        publish.await.unwrap();
        clear.await.unwrap();

        assert_eq!(
            *state.rx_in_flight.borrow(),
            Some(new),
            "the old run's clear erased the new run's in-flight marker"
        );
    }

    /// The cloud can reassign the same run while the outbox retry is
    /// acknowledging its old attempt: the new attempt, published after the
    /// report went pending, keeps its in-flight marker.
    #[tokio::test]
    async fn clearing_a_pending_report_never_erases_a_new_attempt_of_the_run() {
        let state = empty_state();
        let run = Uuid::new_v4();
        state.set_current_run(Some(summary(run, "running"))).await;
        state.set_report_pending(run);

        state.set_current_run(Some(summary(run, "preparing"))).await;
        state.clear_report_pending(run).await;

        assert_eq!(
            *state.rx_in_flight.borrow(),
            Some(run),
            "the old attempt's clear erased the new attempt's in-flight marker"
        );
        assert_eq!(state.report_pending(), None);
    }

    #[tokio::test]
    async fn set_current_run_propagates_to_rx_in_flight() {
        let state = empty_state();
        assert_eq!(*state.rx_in_flight.borrow(), None);

        let rid = Uuid::new_v4();
        state.set_current_run(Some(summary(rid, "preparing"))).await;
        assert_eq!(*state.rx_in_flight.borrow(), Some(rid));

        state.set_current_run(None).await;
        assert_eq!(*state.rx_in_flight.borrow(), None);
    }

    #[tokio::test]
    async fn re_stamping_same_run_id_preserves_observability_snapshot() {
        // Supervisor stamps Some(rid) twice (early + worker re-stamp at
        // supervisor.rs:803). Live observability fields populated between
        // those two calls must survive the re-stamp.
        let state = empty_state();
        let rid = Uuid::new_v4();

        state.set_current_run(Some(summary(rid, "preparing"))).await;
        state.set_agent_pid(Some(4242)).await;
        state.set_agent_alive(true).await;
        state
            .note_agent_event(Utc::now(), "raw", Some("test"))
            .await;

        // Same rid → must NOT call reset_run_snapshot.
        state.set_current_run(Some(summary(rid, "starting"))).await;
        let snap = state.observability_snapshot().await;
        assert_eq!(snap.agent_pid, Some(4242));
        assert_eq!(snap.agent_subprocess_alive, Some(true));
        assert!(snap.last_event_at.is_some());
        assert_eq!(snap.last_event_kind.as_deref(), Some("raw"));
    }

    #[tokio::test]
    async fn run_id_change_resets_agent_health() {
        let state = empty_state();
        state
            .set_current_run(Some(summary(Uuid::new_v4(), "running")))
            .await;
        state
            .set_agent_health(AgentHealthReport {
                last_activity_at: Some(Utc::now()),
                unhealthy: true,
            })
            .await;
        assert_eq!(state.agent_health().await.wire_label(), "unhealthy");

        // A new run must never inherit the previous run's unhealthy mark.
        state
            .set_current_run(Some(summary(Uuid::new_v4(), "running")))
            .await;
        assert_eq!(state.agent_health().await, AgentHealthReport::default());
        assert_eq!(state.agent_health().await.wire_label(), "healthy");
    }

    #[tokio::test]
    async fn agent_watchdog_is_cached_from_the_daemon_config() {
        let mut daemon: crate::config::schema::DaemonConfig = Default::default();
        daemon.agent_watchdog.kill_after_hours = 72;
        let state = StateHandle::new(Config {
            engine: Default::default(),
            auth: Default::default(),
            auth_event: None,
            version: 2,
            daemon,
            runners: vec![],
            cli: None,
        });
        assert_eq!(state.agent_watchdog().kill_after_hours, 72);
        assert_eq!(state.agent_watchdog().unhealthy_after_hours, 24);
    }

    #[tokio::test]
    async fn run_id_change_resets_observability_snapshot() {
        let state = empty_state();
        let rid_a = Uuid::new_v4();
        let rid_b = Uuid::new_v4();

        state.set_current_run(Some(summary(rid_a, "running"))).await;
        state.set_agent_pid(Some(1111)).await;
        state.set_agent_alive(true).await;
        state
            .set_tokens(TokenUsage {
                input: 1,
                output: 2,
                total: 3,
                ..Default::default()
            })
            .await;
        state.incr_turn().await;
        state.note_agent_event(Utc::now(), "raw", Some("a")).await;

        state.set_current_run(Some(summary(rid_b, "running"))).await;
        let snap = state.observability_snapshot().await;
        // Whole-struct equality with Default. Any *future* field added to
        // ObservabilitySnapshot is automatically covered — a new field
        // can't silently leak across run boundaries without flipping this
        // test red.
        assert_eq!(
            snap,
            ObservabilitySnapshot::default(),
            "snapshot leaked across run boundary"
        );
    }

    #[tokio::test]
    async fn note_exec_command_lands_on_snapshot_and_clears_on_rid_change() {
        let state = empty_state();
        let rid_a = Uuid::new_v4();
        state.set_current_run(Some(summary(rid_a, "running"))).await;
        state
            .note_exec_command(ExecCommandSnapshot {
                command: "git fetch origin".into(),
                cwd: Some("/tmp/x".into()),
                tool_call_id: Some("tool-1".into()),
                started_at: Utc::now(),
                completed_at: None,
                completed_success: None,
            })
            .await;
        let snap = state.observability_snapshot().await;
        let cmd = snap.last_exec_command.expect("snapshot lost the command");
        assert_eq!(cmd.command, "git fetch origin");
        assert_eq!(cmd.cwd.as_deref(), Some("/tmp/x"));
        assert_eq!(cmd.tool_call_id.as_deref(), Some("tool-1"));

        // Rid change wipes per-run scalars including the exec command, so
        // a stalled-on-foo failure detail can't bleed into a fresh run.
        let rid_b = Uuid::new_v4();
        state.set_current_run(Some(summary(rid_b, "running"))).await;
        let snap = state.observability_snapshot().await;
        assert!(snap.last_exec_command.is_none());
    }

    #[tokio::test]
    async fn note_exec_command_completed_marks_matching_command_only() {
        let state = empty_state();
        state
            .set_current_run(Some(summary(Uuid::new_v4(), "running")))
            .await;
        state
            .note_exec_command(ExecCommandSnapshot {
                command: "npm test".into(),
                cwd: None,
                tool_call_id: Some("tool-1".into()),
                started_at: Utc::now(),
                completed_at: None,
                completed_success: None,
            })
            .await;

        state
            .note_exec_command_completed("other-tool", Some(true), Utc::now())
            .await;
        let snap = state.observability_snapshot().await;
        let cmd = snap.last_exec_command.unwrap();
        assert!(cmd.completed_at.is_none());
        assert!(cmd.completed_success.is_none());

        let done_at = Utc::now();
        state
            .note_exec_command_completed("tool-1", Some(true), done_at)
            .await;
        let snap = state.observability_snapshot().await;
        let cmd = snap.last_exec_command.unwrap();
        assert_eq!(cmd.completed_at, Some(done_at));
        assert_eq!(cmd.completed_success, Some(true));
    }

    #[tokio::test]
    async fn note_exec_command_completed_does_not_match_when_stored_id_is_absent() {
        // Regression guard: a stored command whose `tool_call_id` is
        // `None` (e.g. codex `item/started` arrived without an `id`
        // field) must never be marked completed by a completion event,
        // even one that also lacks a tool id. The previous behaviour
        // returned `true` on `(None, None)`, which let a malformed
        // `tool_result` spuriously close out an unrelated command.
        let state = empty_state();
        state
            .set_current_run(Some(summary(Uuid::new_v4(), "running")))
            .await;
        state
            .note_exec_command(ExecCommandSnapshot {
                command: "cat .pidash-workpad.md".into(),
                cwd: None,
                tool_call_id: None,
                started_at: Utc::now(),
                completed_at: None,
                completed_success: None,
            })
            .await;

        state
            .note_exec_command_completed("tu_anything", Some(true), Utc::now())
            .await;
        let snap = state.observability_snapshot().await;
        let cmd = snap.last_exec_command.unwrap();
        assert!(
            cmd.completed_at.is_none(),
            "stored command without an id must not be marked completed by any incoming id"
        );
    }

    #[tokio::test]
    async fn note_exec_command_completed_captures_unsuccessful_outcome() {
        let state = empty_state();
        state
            .set_current_run(Some(summary(Uuid::new_v4(), "running")))
            .await;
        state
            .note_exec_command(ExecCommandSnapshot {
                command: "npm test".into(),
                cwd: None,
                tool_call_id: Some("tool-x".into()),
                started_at: Utc::now(),
                completed_at: None,
                completed_success: None,
            })
            .await;
        state
            .note_exec_command_completed("tool-x", Some(false), Utc::now())
            .await;
        let snap = state.observability_snapshot().await;
        let cmd = snap.last_exec_command.unwrap();
        assert!(cmd.completed_at.is_some());
        assert_eq!(cmd.completed_success, Some(false));
    }

    #[tokio::test]
    async fn set_current_run_none_preserves_terminal_snapshot() {
        // After a run completes, we keep the last-known scalars on the
        // wire so the cloud can render the terminal state until a new run
        // arrives. Reset happens only on the next idle→busy transition.
        let state = empty_state();
        let rid = Uuid::new_v4();

        state.set_current_run(Some(summary(rid, "running"))).await;
        state.set_agent_pid(Some(7777)).await;

        state.set_current_run(None).await;
        let snap = state.observability_snapshot().await;
        assert_eq!(snap.agent_pid, Some(7777));
    }

    #[tokio::test]
    async fn note_agent_event_atomically_stamps_three_fields() {
        let state = empty_state();
        let now = Utc::now();
        state
            .note_agent_event(now, "tool/exec", Some("running"))
            .await;
        let snap = state.observability_snapshot().await;
        assert_eq!(snap.last_event_at, Some(now));
        assert_eq!(snap.last_event_kind.as_deref(), Some("tool/exec"));
        assert_eq!(snap.last_event_summary.as_deref(), Some("running"));
    }

    #[tokio::test]
    async fn incr_turn_increments_from_none() {
        let state = empty_state();
        state.incr_turn().await;
        assert_eq!(state.observability_snapshot().await.turn_count, Some(1));
        state.incr_turn().await;
        assert_eq!(state.observability_snapshot().await.turn_count, Some(2));
    }

    #[tokio::test]
    async fn re_stamping_same_run_id_does_not_flicker_through_none() {
        // Supervisor stamps `Some(rid)` early on Assign; the worker
        // re-stamps with a richer summary ~30s later. The watch must not
        // toggle through None in between, otherwise a session-open in
        // that window would Hello with `in_flight_run=null` and the
        // cloud reaper would kill the run.
        let state = empty_state();
        let rid = Uuid::new_v4();

        state.set_current_run(Some(summary(rid, "preparing"))).await;
        let mut rx = state.rx_in_flight.clone();
        assert_eq!(*rx.borrow(), Some(rid));

        state.set_current_run(Some(summary(rid, "starting"))).await;
        // After the second stamp, the value is still `Some(rid)`. The
        // watch tx doesn't suppress same-value sends — we only assert
        // the visible state never went through None, by checking the
        // borrow is still Some(rid).
        assert_eq!(*rx.borrow(), Some(rid));

        // And rx_status stays Busy across the re-stamp.
        assert!(matches!(*state.rx_status.borrow(), RunnerStatus::Busy));

        // Drain any backlog and confirm no None ever showed up.
        while rx.has_changed().unwrap_or(false) {
            let v = *rx.borrow_and_update();
            assert_eq!(v, Some(rid), "rx_in_flight transitioned to None mid-stream");
        }
    }

    // ---- B1: derived RunnerStatus across the two lanes ----

    #[tokio::test]
    async fn chat_active_alone_reports_busy() {
        let state = empty_state();
        assert!(matches!(*state.rx_status.borrow(), RunnerStatus::Idle));
        state.set_chat_active(true).await;
        assert!(
            matches!(*state.rx_status.borrow(), RunnerStatus::Busy),
            "chat alone makes the runner Busy"
        );
        state.set_chat_active(false).await;
        assert!(matches!(*state.rx_status.borrow(), RunnerStatus::Idle));
    }

    #[tokio::test]
    async fn chat_turn_ending_keeps_busy_while_issue_runs() {
        // The core B1 race: a finishing chat turn must NOT report Idle while an
        // issue is still in flight.
        let state = empty_state();
        let rid = Uuid::new_v4();
        state.set_current_run(Some(summary(rid, "running"))).await;
        state.set_chat_active(true).await;
        assert!(matches!(*state.rx_status.borrow(), RunnerStatus::Busy));

        // Chat turn ends; the issue is still running.
        state.set_chat_active(false).await;
        assert!(
            matches!(*state.rx_status.borrow(), RunnerStatus::Busy),
            "must stay Busy — the issue run is still in flight"
        );
        assert_eq!(*state.rx_in_flight.borrow(), Some(rid));

        // Issue ends → now Idle.
        state.set_current_run(None).await;
        assert!(matches!(*state.rx_status.borrow(), RunnerStatus::Idle));
    }

    #[tokio::test]
    async fn run_finishing_keeps_busy_while_chat_active() {
        // The inverse race: set_current_run(None) must NOT clobber Busy down to
        // Idle while a chat turn is still active.
        let state = empty_state();
        state.set_chat_active(true).await;
        let rid = Uuid::new_v4();
        state.set_current_run(Some(summary(rid, "running"))).await;
        assert!(matches!(*state.rx_status.borrow(), RunnerStatus::Busy));

        state.set_current_run(None).await;
        assert!(
            matches!(*state.rx_status.borrow(), RunnerStatus::Busy),
            "must stay Busy — a chat turn is still active"
        );

        state.set_chat_active(false).await;
        assert!(matches!(*state.rx_status.borrow(), RunnerStatus::Idle));
    }

    #[tokio::test]
    async fn reauth_overrides_chat_active() {
        let state = empty_state();
        state.set_chat_active(true).await;
        state.set_run_status(RunnerStatus::AwaitingReauth).await;
        assert!(
            matches!(*state.rx_status.borrow(), RunnerStatus::AwaitingReauth),
            "AwaitingReauth (run lane) overrides a chat-derived Busy"
        );
        // Clearing the run lane (run ends) falls back to chat-derived Busy.
        state.set_current_run(None).await;
        assert!(matches!(*state.rx_status.borrow(), RunnerStatus::Busy));
    }

    // ---- B3: approvals_pending read live from the shared router ----

    #[tokio::test]
    async fn approvals_pending_reads_live_from_router() {
        use crate::approval::router::{ApprovalRecord, ApprovalStatus};
        use crate::cloud::protocol::ApprovalKind;

        let state = empty_state();
        // No router injected → 0 (e.g. the daemon-aggregate state).
        assert_eq!(state.approvals_pending_value().await, 0);

        let router = ApprovalRouter::new();
        state.set_approval_router(router.clone());
        assert_eq!(state.approvals_pending_value().await, 0);

        // Opening an approval in the shared router is reflected live — no lane
        // stamps the count.
        router
            .open(ApprovalRecord {
                approval_id: "a1".into(),
                runner_id: Uuid::nil(),
                run_id: Uuid::new_v4(),
                kind: ApprovalKind::CommandExecution,
                payload: serde_json::Value::Null,
                reason: None,
                requested_at: Utc::now(),
                expires_at: None,
                status: ApprovalStatus::Pending,
            })
            .await;
        assert_eq!(state.approvals_pending_value().await, 1);
    }
}

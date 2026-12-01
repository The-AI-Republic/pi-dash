//! FIFO coordinator (NEWPIDASH-241 T3).
//!
//! Serialized actor, durable sequence (never HashMap), one validation at a time,
//! admission credits (active + credits < limit), 5s validation timeout, retry
//! 1/2/4/8/16/30s jitter, monotonic deadlines, unready skip, informational
//! position rank. Live limit changes drain naturally; increases admit live
//! without daemon restart.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

use super::run_queue_store::{QueueEntry, Store};

#[derive(Debug, Clone)]
pub struct CoordinatorState {
    pub limit: u16,
    pub active: usize,
    pub waiting: usize,
    pub held: usize,
    pub revision: u64,
    pub blocked_reason: Option<String>,
}

pub struct Coordinator {
    store: Arc<Store>,
    inner: Mutex<Inner>,
    /// Woken when capacity frees (complete / set_limit increase / cancel)
    /// so the oldest waiting worker can claim the slot.
    admission: Arc<tokio::sync::Notify>,
    /// Runs in [`Self::release_slot`] and [`Self::complete`] just before
    /// their row delete (tests only).
    #[cfg(test)]
    before_row_delete: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

#[derive(Debug)]
struct Inner {
    limit: u16,
    entries: Vec<QueueEntry>, // sorted by sequence
    active: HMap,
    /// Waiting entries that are temporarily unready (a restored run whose
    /// runner is reserved): they keep their sequence but are skipped.
    unready: std::collections::HashSet<Uuid>,
    revision: u64,
    /// Set once by graceful shutdown: no entry is admitted afterwards, so a
    /// run the shutdown drain left `waiting` stays waiting for the next start.
    frozen: bool,
    blocked_reason: Option<String>,
    #[allow(dead_code)]
    lock: Option<std::fs::File>,
}

type HMap = HashMap<Uuid, QueueEntry>;

/// The stable message id (HTTP idempotency key) of a terminal outbox
/// record: derived from its exact payload, so rewriting the same report
/// keeps the same id, and a different report gets another.
pub fn terminal_message_id(payload: &[u8]) -> Uuid {
    const NAMESPACE: Uuid = Uuid::from_u128(0x6d1f_5b0e_2a4c_4f61_9c3e_8b7a_0d2e_4f17);
    Uuid::new_v5(&NAMESPACE, payload)
}

/// The id every send of `entry`'s terminal report uses: the stored one, or
/// (a record written before ids were stable) one derived from its payload.
pub fn outbox_message_id(entry: &QueueEntry) -> Option<Uuid> {
    entry
        .pending_terminal_message_id
        .as_deref()
        .and_then(|id| id.parse().ok())
        .or_else(|| {
            entry
                .pending_terminal_payload
                .as_deref()
                .map(terminal_message_id)
        })
}

impl Coordinator {
    pub fn new(data_dir: PathBuf, limit: u16) -> Result<Self, String> {
        // Hold fs2 exclusive lock for daemon lifetime
        std::fs::create_dir_all(&data_dir).map_err(|e| e.to_string())?;
        let lock_path = data_dir.join("run_queue.lock");
        let lock_file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| e.to_string())?;
        use fs2::FileExt;
        if let Err(e) = lock_file.try_lock_exclusive() {
            return Err(format!(
                "run_queue.lock already held by another daemon: {e}; second daemon exits"
            ));
        }
        let db_path = data_dir.join("run_queue.sqlite3");
        let store = Arc::new(Store::open(db_path)?);
        let waiting = store.list_waiting_ordered().unwrap_or_default();
        let inner = Inner {
            limit,
            entries: waiting,
            active: HashMap::new(),
            unready: Default::default(),
            revision: 0,
            frozen: false,
            blocked_reason: None,
            lock: Some(lock_file),
        };
        Ok(Self {
            store,
            inner: Mutex::new(inner),
            admission: Arc::new(tokio::sync::Notify::new()),
            #[cfg(test)]
            before_row_delete: Mutex::new(None),
        })
    }

    pub fn enqueue(&self, entry: QueueEntry) -> Result<(), String> {
        let mut inner = self.inner.lock().map_err(|_| "poison".to_string())?;
        inner.entries.push(entry.clone());
        inner.entries.sort_by_key(|e| e.sequence);
        inner.revision += 1;
        self.store.insert(&entry)?;
        Ok(())
    }

    /// Enqueue a fresh assignment durably: allocate the durable sequence,
    /// persist the payload, then hold as waiting until admitted. Called by
    /// RunnerLoop the moment an Assign lands, before any workspace prep.
    pub fn enqueue_assign(
        &self,
        runner_id: Uuid,
        run_id: Uuid,
        assignment_token: Option<Uuid>,
        payload: Vec<u8>,
    ) -> Result<(), String> {
        let sequence = self.store.allocate_sequence()?;
        let now = chrono::Utc::now().timestamp_millis();
        let entry = QueueEntry {
            cloud_origin: "cloud".to_string(),
            runner_id,
            run_id,
            assignment_token,
            sequence,
            queued_at: now,
            phase: "waiting".to_string(),
            assignment_payload: payload,
            report_revision: 0,
            process_scope_id: None,
            pending_terminal_payload: None,
            pending_terminal_message_id: None,
        };
        self.enqueue(entry)
    }

    /// True when this exact run is managed (waiting or admitted).
    pub fn holds_run(&self, run_id: Uuid) -> bool {
        let inner = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return false,
        };
        inner.entries.iter().any(|e| e.run_id == run_id) || inner.active.contains_key(&run_id)
    }

    /// All waiting entries in FIFO order (for restart reconciliation).
    pub fn waiting_entries(&self) -> Vec<QueueEntry> {
        self.inner
            .lock()
            .map(|g| g.entries.clone())
            .unwrap_or_default()
    }

    /// Oldest waiting entry for one runner (restart re-hydration).
    pub fn waiting_for(&self, runner_id: Uuid) -> Option<QueueEntry> {
        let inner = self.inner.lock().ok()?;
        inner
            .entries
            .iter()
            .find(|e| e.runner_id == runner_id)
            .cloned()
    }

    /// True when this runner already holds a nonterminal attempt
    /// (waiting or admitted) — a fresh Assign must NACK, not enqueue twice.
    pub fn runner_held(&self, runner_id: Uuid) -> bool {
        let inner = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return false,
        };
        inner.entries.iter().any(|e| e.runner_id == runner_id)
            || inner.active.values().any(|e| e.runner_id == runner_id)
    }

    /// Attempt token for a held run (waiting or admitted), for poll.
    pub fn held_token(&self, run_id: Uuid) -> Option<Uuid> {
        let inner = self.inner.lock().ok()?;
        if let Some(e) = inner.active.get(&run_id) {
            return e.assignment_token;
        }
        inner
            .entries
            .iter()
            .find(|e| e.run_id == run_id)
            .and_then(|e| e.assignment_token)
    }

    /// Held phase for poll: `waiting` (blocked) vs `starting` (admitted).
    pub fn held_phase(&self, run_id: Uuid) -> Option<&'static str> {
        let inner = self.inner.lock().ok()?;
        if inner.active.contains_key(&run_id) {
            return Some("starting");
        }
        if inner.entries.iter().any(|e| e.run_id == run_id) {
            return Some("waiting");
        }
        None
    }

    /// Queued-at as RFC3339 for poll capacity snapshots.
    pub fn queued_at_rfc3339(&self, run_id: Uuid) -> Option<String> {
        let inner = self.inner.lock().ok()?;
        let ms = inner
            .entries
            .iter()
            .find(|e| e.run_id == run_id)
            .or_else(|| inner.active.get(&run_id))
            .map(|e| e.queued_at)?;
        chrono::DateTime::from_timestamp_millis(ms).map(|dt| dt.to_rfc3339())
    }

    pub fn cancel_waiting(&self, run_id: Uuid) -> Result<bool, String> {
        let mut inner = self.inner.lock().map_err(|_| "poison".to_string())?;
        // Durable-first: delete from SQLite + tombstone, then drop in-memory.
        // A canceled waiting run must never resurrect on restart nor start
        // workspace preparation or an agent.
        let now = chrono::Utc::now().timestamp_millis();
        let origin = inner
            .entries
            .iter()
            .find(|e| e.run_id == run_id)
            .map(|e| e.cloud_origin.clone())
            .unwrap_or_else(|| "unknown".to_string());
        self.store.delete_waiting(run_id)?;
        let _ = self.store.insert_tombstone(run_id, &origin, now);
        let removed = if let Some(pos) = inner.entries.iter().position(|e| e.run_id == run_id) {
            inner.entries.remove(pos);
            inner.revision += 1;
            true
        } else {
            false
        };
        drop(inner);
        // Wake the next oldest waiter (its turn may now be next).
        self.admission.notify_waiters();
        Ok(removed)
    }

    pub fn counts(&self) -> CoordinatorState {
        let inner = self.inner.lock().unwrap();
        let active = inner.active.len();
        let waiting = inner.entries.len();
        // One nonterminal held attempt per runner, so held = active + waiting
        // (distinct runners). Active includes starting/executing/finishing.
        CoordinatorState {
            limit: inner.limit,
            active,
            waiting,
            held: active + waiting,
            revision: inner.revision,
            blocked_reason: inner.blocked_reason.clone(),
        }
    }

    pub fn snapshot(&self) -> pidash_ipc::RunQueueSnapshot {
        let s = self.counts();
        pidash_ipc::RunQueueSnapshot {
            mode: "enabled".to_string(),
            limit: s.limit,
            active: s.active,
            waiting: s.waiting,
            held: s.held,
            revision: s.revision,
            blocked_reason: s.blocked_reason.clone(),
        }
    }

    pub fn position(&self, run_id: Uuid) -> Option<usize> {
        let inner = self.inner.lock().unwrap();
        inner
            .entries
            .iter()
            .position(|e| e.run_id == run_id)
            .map(|i| i + 1)
    }

    pub fn set_limit(&self, new_limit: u16) -> Result<(), String> {
        if !(1..=65535).contains(&new_limit) {
            return Err("limit must be 1..=65535".to_string());
        }
        let mut inner = self.inner.lock().map_err(|_| "poison".to_string())?;
        inner.limit = new_limit;
        inner.revision += 1;
        // Blocked reason cleared; drain naturally (active > limit drains)
        inner.blocked_reason = None;
        drop(inner);
        // Increases admit more live without daemon restart.
        self.admission.notify_waiters();
        Ok(())
    }

    pub fn next_ready(&self) -> Option<QueueEntry> {
        let inner = self.inner.lock().unwrap();
        if (inner.active.len() as u16) >= inner.limit {
            return None;
        }
        inner
            .entries
            .iter()
            .find(|e| !inner.unready.contains(&e.run_id))
            .cloned()
    }

    /// Mark a waiting entry temporarily unready (or ready again). An unready
    /// entry keeps its sequence, so it regains its place once ready, but it
    /// never blocks the ready entries behind it.
    pub fn set_ready(&self, run_id: Uuid, ready: bool) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let changed = if ready {
            inner.unready.remove(&run_id)
        } else {
            inner.unready.insert(run_id)
        };
        if changed {
            inner.revision += 1;
        }
        drop(inner);
        if changed {
            self.admission.notify_waiters();
        }
    }

    /// Freeze admission for graceful shutdown. Waiting entries keep their
    /// `waiting` phase; admitted ones are unaffected.
    pub fn freeze_admission(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.frozen = true;
        }
    }

    pub fn admit(&self, run_id: Uuid) -> Result<bool, String> {
        Ok(self.try_admit_fifo(run_id))
    }

    /// FIFO admission: only the oldest waiting entry is eligible when at
    /// least one machine slot is free, and `starting` is persisted before
    /// the caller launches the worker.
    pub fn try_admit_fifo(&self, run_id: Uuid) -> bool {
        let mut inner = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return false,
        };
        if inner.frozen || (inner.active.len() as u16) >= inner.limit {
            return false;
        }
        // Strict FIFO among ready entries: only the oldest one may claim a
        // slot. A temporarily unready entry keeps its place but is skipped.
        let Some(pos) = inner
            .entries
            .iter()
            .position(|e| !inner.unready.contains(&e.run_id))
        else {
            return false;
        };
        if inner.entries[pos].run_id != run_id {
            return false;
        }
        let e = inner.entries.remove(pos);
        inner.active.insert(run_id, e);
        inner.revision += 1;
        // Persist starting before launch so a crash cannot replay it.
        // Failure here fails closed: drop the admission.
        let admitted = self.store.update_phase(run_id, "starting");
        if admitted.is_err() {
            inner.active.remove(&run_id);
            inner.revision += 1;
            return false;
        }
        true
    }

    /// Block until this run is admitted (oldest-first) or cancelled.
    /// Returns true when admitted, false when cancelled while waiting.
    /// Caller (AssignWorker) must not start workspace prep on false.
    pub async fn admit_blocking(
        &self,
        run_id: Uuid,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<bool, String> {
        self.admit_blocking_with(run_id, cancel, || {}).await
    }

    /// [`Self::admit_blocking`], calling `between` after each admission
    /// check and before the wait (tests use it to free a slot in that gap).
    async fn admit_blocking_with(
        &self,
        run_id: Uuid,
        cancel: &tokio_util::sync::CancellationToken,
        between: impl Fn(),
    ) -> Result<bool, String> {
        loop {
            // Register for the wake-up before checking: `notify_waiters`
            // stores no permit, so a slot freed between the check and the
            // wait would otherwise be missed.
            let notified = self.admission.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.try_admit_fifo(run_id) {
                return Ok(true);
            }
            // If the entry is gone (cancel_waiting ran), stop waiting.
            {
                let inner = self.inner.lock().map_err(|_| "poison".to_string())?;
                let still_queued = inner.entries.iter().any(|e| e.run_id == run_id);
                let already_active = inner.active.contains_key(&run_id);
                if already_active {
                    return Ok(true);
                }
                if !still_queued {
                    return Ok(false);
                }
            }
            between();
            tokio::select! {
                _ = cancel.cancelled() => return Ok(false),
                _ = notified => {}
            }
        }
    }

    /// Persist the exact terminal payload for crash-safe redelivery.
    /// The slot is NOT released here; `complete`/`complete_terminal`
    /// owns clearing after the cloud acknowledges.
    /// The stable message id of `run_id`'s terminal outbox record, if any.
    pub fn terminal_record_message_id(&self, run_id: Uuid) -> Option<Uuid> {
        self.terminal_pending()
            .iter()
            .find(|e| e.run_id == run_id)
            .and_then(outbox_message_id)
    }

    pub fn persist_terminal(
        &self,
        run_id: Uuid,
        payload: &[u8],
        message_id: &str,
    ) -> Result<bool, String> {
        let n = self
            .store
            .set_terminal_pending(run_id, payload, message_id)?;
        Ok(n > 0)
    }

    /// [`Self::persist_terminal`] unless the run already has a terminal
    /// outbox record, which is kept as is. `Ok(false)`: nothing written.
    pub fn persist_terminal_if_absent(
        &self,
        run_id: Uuid,
        payload: &[u8],
        message_id: &str,
    ) -> Result<bool, String> {
        let n = self
            .store
            .set_terminal_pending_if_absent(run_id, payload, message_id)?;
        Ok(n > 0)
    }

    /// Terminal-pending outbox records awaiting exact-payload retry.
    pub fn terminal_pending(&self) -> Vec<QueueEntry> {
        self.store.list_terminal_pending().unwrap_or_default()
    }

    /// Clear a terminal-pending record after successful redelivery.
    /// Deletes the store row even when the in-memory entry is already
    /// gone (restart loads nothing into `active`).
    pub fn complete_terminal(&self, run_id: Uuid) -> Result<bool, String> {
        let mut inner = self.inner.lock().map_err(|_| "poison".to_string())?;
        let removed = if inner.active.remove(&run_id).is_some() {
            inner.revision += 1;
            true
        } else {
            false
        };
        drop(inner);
        let _ = self.store.delete_entry(run_id);
        if removed {
            self.admission.notify_waiters();
        }
        Ok(removed)
    }

    /// Clear the exact terminal record `sent` after the retry delivered it.
    ///
    /// The delete is conditional on the row still being that record (same
    /// phase, payload and message id). A newer attempt of the same run,
    /// assigned while the send was in flight, replaced the row and keeps
    /// both its row and its slot. Returns whether the record was cleared.
    pub fn complete_terminal_record(&self, sent: &QueueEntry) -> Result<bool, String> {
        let mut inner = self.inner.lock().map_err(|_| "poison".to_string())?;
        let deleted = self.store.delete_terminal_record(
            sent.run_id,
            sent.pending_terminal_payload.as_deref(),
            sent.pending_terminal_message_id.as_deref(),
        )? > 0;
        let removed = deleted && inner.active.remove(&sent.run_id).is_some();
        if removed {
            inner.revision += 1;
        }
        drop(inner);
        if removed {
            self.admission.notify_waiters();
        }
        Ok(deleted)
    }

    /// Release a finished run's slot but keep its terminal record: the
    /// shutdown drain owns it and deletes it (`complete_terminal`) only
    /// once the cloud took the report; until then the next daemon start
    /// replays it. A row with no terminal record is deleted as by
    /// [`Self::complete`].
    pub fn release_slot(&self, run_id: Uuid) -> Result<bool, String> {
        let mut inner = self.inner.lock().map_err(|_| "poison".to_string())?;
        let removed = inner.active.remove(&run_id).is_some();
        if removed {
            inner.revision += 1;
            #[cfg(test)]
            if let Some(hook) = self
                .before_row_delete
                .lock()
                .ok()
                .and_then(|mut h| h.take())
            {
                hook();
            }
            // The row's phase in SQLite decides: a terminal outbox record
            // is never deleted here, even when it cannot be read. The delete
            // runs under the coordinator lock, as `enqueue` writes: a new
            // attempt of the same run enqueued meanwhile cannot be deleted
            // in its place.
            let _ = self.store.delete_unless_terminal(run_id);
        }
        drop(inner);
        if removed {
            self.admission.notify_waiters();
        }
        Ok(removed)
    }

    /// Whether `run_id` holds an execution slot.
    #[cfg(test)]
    pub fn is_admitted(&self, run_id: Uuid) -> bool {
        self.inner
            .lock()
            .is_ok_and(|inner| inner.active.contains_key(&run_id))
    }

    /// Whether the store still has a row for `run_id` (`None`: unreadable).
    #[cfg(test)]
    pub fn store_has_row(&self, run_id: Uuid) -> Option<bool> {
        let rows = self.store.list_all_phases().ok()?;
        Some(rows.iter().any(|(id, _)| *id == run_id))
    }

    pub fn complete(&self, run_id: Uuid) -> Result<bool, String> {
        let mut inner = self.inner.lock().map_err(|_| "poison".to_string())?;
        let removed = inner.active.remove(&run_id).is_some();
        if removed {
            inner.revision += 1;
            #[cfg(test)]
            if let Some(hook) = self
                .before_row_delete
                .lock()
                .ok()
                .and_then(|mut h| h.take())
            {
                hook();
            }
            // Terminal: delete durably so restart never resurrects it.
            // (Terminal-outbox exact-payload retry is ExecutionGate's
            // layer; the coordinator's job is slot release, which must
            // not wait on cloud acknowledgment.) Under the coordinator
            // lock, as in `release_slot`: a new attempt of the run
            // enqueued meanwhile keeps its row.
            let _ = self.store.delete_entry(run_id);
        }
        drop(inner);
        if removed {
            self.admission.notify_waiters();
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reopen a store the test dropped. A subprocess another test forks
    /// can hold the old lock's file description until it execs, so the
    /// lock may stay taken for a moment after the drop.
    fn reopen(dir: &std::path::Path) -> Coordinator {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match Coordinator::new(dir.to_path_buf(), 3) {
                Ok(c) => return c,
                Err(e) if std::time::Instant::now() >= deadline => panic!("reopen: {e}"),
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(20)),
            }
        }
    }
    fn entry(runner: Uuid, seq: u64) -> QueueEntry {
        QueueEntry {
            cloud_origin: "test".to_string(),
            runner_id: runner,
            run_id: Uuid::new_v4(),
            assignment_token: Some(Uuid::new_v4()),
            sequence: seq,
            queued_at: 0,
            phase: "waiting".to_string(),
            assignment_payload: vec![],
            report_revision: 0,
            process_scope_id: None,
            pending_terminal_payload: None,
            pending_terminal_message_id: None,
        }
    }

    #[test]
    fn five_runners_limit_two_fifo() {
        let dir = std::env::temp_dir().join(format!("coord_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let coord = Coordinator::new(dir.clone(), 2).expect("coord");
        let r1 = Uuid::new_v4();
        let r2 = Uuid::new_v4();
        let r3 = Uuid::new_v4();
        let r4 = Uuid::new_v4();
        let r5 = Uuid::new_v4();
        // One already executing
        let e0 = entry(r1, 1);
        coord.enqueue(e0.clone()).unwrap();
        assert!(coord.admit(e0.run_id).unwrap());
        // Four new assignments
        let e1 = entry(r2, 2);
        let e2 = entry(r3, 3);
        let e3 = entry(r4, 4);
        let e4 = entry(r5, 5);
        coord.enqueue(e1.clone()).unwrap();
        coord.enqueue(e2.clone()).unwrap();
        coord.enqueue(e3.clone()).unwrap();
        coord.enqueue(e4.clone()).unwrap();
        // One additional starts (active 2), three wait durably
        assert!(coord.admit(e1.run_id).unwrap());
        assert!(!coord.admit(e2.run_id).unwrap()); // limit reached
        let state = coord.counts();
        assert_eq!(state.active, 2);
        assert_eq!(state.waiting, 3);
        // Completion admits oldest ready
        coord.complete(e0.run_id).unwrap();
        assert!(coord.admit(e2.run_id).unwrap());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn live_decrease_drains_and_increase_admits() {
        let dir = std::env::temp_dir().join(format!("coord2_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let coord = Coordinator::new(dir.clone(), 3).expect("coord");
        let e1 = entry(Uuid::new_v4(), 1);
        let e2 = entry(Uuid::new_v4(), 2);
        let e3 = entry(Uuid::new_v4(), 3);
        coord.enqueue(e1.clone()).unwrap();
        coord.enqueue(e2.clone()).unwrap();
        coord.enqueue(e3.clone()).unwrap();
        coord.admit(e1.run_id).unwrap();
        coord.admit(e2.run_id).unwrap();
        coord.admit(e3.run_id).unwrap();
        // decrease to 1 drains naturally (active 3 > 1, no new admit)
        coord.set_limit(1).unwrap();
        let e4 = entry(Uuid::new_v4(), 4);
        coord.enqueue(e4.clone()).unwrap();
        assert!(!coord.admit(e4.run_id).unwrap());
        // complete two, then increase to 3 admits
        coord.complete(e1.run_id).unwrap();
        coord.complete(e2.run_id).unwrap();
        coord.set_limit(3).unwrap();
        assert!(coord.admit(e4.run_id).unwrap());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn cancel_waiting_is_durable_across_restart() {
        let dir = std::env::temp_dir().join(format!("coord_cancel_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let coord = Coordinator::new(dir.clone(), 3).expect("coord");
        let e1 = entry(Uuid::new_v4(), 1);
        let e2 = entry(Uuid::new_v4(), 2);
        coord.enqueue(e1.clone()).unwrap();
        coord.enqueue(e2.clone()).unwrap();
        assert!(coord.cancel_waiting(e1.run_id).unwrap());
        assert_eq!(coord.counts().waiting, 1);
        drop(coord);
        // Reopen: canceled entry must not resurrect; tombstone persists.
        let coord2 = reopen(&dir);
        assert_eq!(coord2.counts().waiting, 1);
        assert_eq!(coord2.position(e2.run_id), Some(1));
        assert_eq!(coord2.position(e1.run_id), None);
        let _ = coord2.store.is_tombstoned(e1.run_id).unwrap();
        assert!(coord2.store.is_tombstoned(e1.run_id).unwrap());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn second_daemon_fails_on_fs2_lock() {
        let dir = std::env::temp_dir().join(format!("coord_lock_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let _coord1 = Coordinator::new(dir.clone(), 3).expect("coord1");
        // Second daemon for same data dir exits with actionable error.
        let second = Coordinator::new(dir.clone(), 3);
        assert!(second.is_err(), "second daemon must fail on fs2 lock");
        let msg = second.err().unwrap().to_string();
        assert!(
            msg.contains("run_queue.lock"),
            "error should name the lock: {msg}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn snapshot_carries_live_counts_and_held() {
        let dir = std::env::temp_dir().join(format!("coord_snap_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let coord = Coordinator::new(dir.clone(), 2).expect("coord");
        let e1 = entry(Uuid::new_v4(), 1);
        let e2 = entry(Uuid::new_v4(), 2);
        coord.enqueue(e1.clone()).unwrap();
        coord.enqueue(e2.clone()).unwrap();
        coord.admit(e1.run_id).unwrap();
        let snap = coord.snapshot();
        assert_eq!(snap.mode, "enabled");
        assert_eq!(snap.limit, 2);
        assert_eq!(snap.active, 1);
        assert_eq!(snap.waiting, 1);
        assert_eq!(snap.held, 2);
        assert!(snap.revision > 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn held_helpers_for_poll() {
        let dir = std::env::temp_dir().join(format!("coord_held_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let coord = Coordinator::new(dir.clone(), 2).expect("coord");
        let tok = Uuid::new_v4();
        let e1 = QueueEntry {
            cloud_origin: "cloud".to_string(),
            runner_id: Uuid::new_v4(),
            run_id: Uuid::new_v4(),
            assignment_token: Some(tok),
            sequence: 1,
            queued_at: 1_700_000_000_000,
            phase: "waiting".to_string(),
            assignment_payload: vec![],
            report_revision: 0,
            process_scope_id: None,
            pending_terminal_payload: None,
            pending_terminal_message_id: None,
        };
        coord.enqueue(e1.clone()).unwrap();
        assert_eq!(coord.held_token(e1.run_id), Some(tok));
        assert_eq!(coord.held_phase(e1.run_id), Some("waiting"));
        let q = coord.queued_at_rfc3339(e1.run_id).unwrap();
        assert!(q.contains("2023-11-14"), "queued_at RFC3339: {q}");
        assert!(coord.admit(e1.run_id).unwrap());
        assert_eq!(coord.held_phase(e1.run_id), Some("starting"));
        assert_eq!(coord.held_token(e1.run_id), Some(tok));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn waiting_for_and_runner_held_for_restore() {
        let dir = std::env::temp_dir().join(format!("coord_restore_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let coord = Coordinator::new(dir.clone(), 3).expect("coord");
        let r1 = Uuid::new_v4();
        let e1 = entry(r1, 1);
        let e2 = entry(Uuid::new_v4(), 2);
        coord.enqueue(e1.clone()).unwrap();
        coord.enqueue(e2.clone()).unwrap();
        // Re-hydration finds the runner's oldest waiting entry.
        assert_eq!(coord.waiting_for(r1).map(|e| e.run_id), Some(e1.run_id));
        assert!(coord.runner_held(r1));
        assert!(coord.admit(e1.run_id).unwrap());
        // Admitted still counts as held; after complete it does not.
        assert!(coord.runner_held(r1));
        coord.complete(e1.run_id).unwrap();
        assert!(!coord.runner_held(r1));
        assert_eq!(coord.waiting_for(r1).map(|e| e.run_id), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn terminal_outbox_persists_and_clears() {
        let dir = std::env::temp_dir().join(format!("coord_term_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let coord = Coordinator::new(dir.clone(), 3).expect("coord");
        let e1 = entry(Uuid::new_v4(), 1);
        coord.enqueue(e1.clone()).unwrap();
        assert!(coord.admit(e1.run_id).unwrap());
        let payload = b"{\"exact\":\"terminal\"}".to_vec();
        assert!(
            coord
                .persist_terminal(e1.run_id, &payload, "mid-1")
                .unwrap()
        );
        let pending = coord.terminal_pending();
        assert_eq!(pending.len(), 1);
        assert_eq!(
            pending[0].pending_terminal_payload.as_deref(),
            Some(&payload[..])
        );
        assert_eq!(
            pending[0].pending_terminal_message_id.as_deref(),
            Some("mid-1")
        );
        assert_eq!(pending[0].phase, "terminal_pending");
        // Restart: receipt still loadable from the store.
        drop(coord);
        let coord2 = reopen(&dir);
        assert_eq!(coord2.terminal_pending().len(), 1);
        // Successful redelivery clears.
        coord2.complete_terminal(e1.run_id).unwrap();
        assert!(coord2.terminal_pending().is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Acknowledging a retried outbox record must not touch a newer attempt
    /// of the same run that the cloud assigned while the retry's send was
    /// in flight: only the exact record that was sent may be cleared.
    #[test]
    fn completing_an_old_record_keeps_a_newer_attempt_of_the_run() {
        let dir = std::env::temp_dir().join(format!("coord_fence_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let coord = Coordinator::new(dir.clone(), 3).expect("coord");
        let e1 = entry(Uuid::new_v4(), 1);
        coord.enqueue(e1.clone()).unwrap();
        assert!(coord.admit(e1.run_id).unwrap());
        assert!(
            coord
                .persist_terminal(e1.run_id, b"{\"old\":1}", "mid-1")
                .unwrap()
        );
        assert!(coord.release_slot(e1.run_id).unwrap());
        // The retry snapshots the old record, then the cloud reassigns.
        let sent = coord.terminal_pending().remove(0);
        coord
            .enqueue_assign(e1.runner_id, e1.run_id, None, b"new".to_vec())
            .unwrap();
        assert!(coord.admit(e1.run_id).unwrap());

        assert!(!coord.complete_terminal_record(&sent).unwrap());
        assert!(
            coord.holds_run(e1.run_id),
            "the newer attempt lost its slot"
        );
        assert_eq!(
            coord.store_has_row(e1.run_id),
            Some(true),
            "the newer attempt's row was deleted"
        );

        // The exact record, when it is still the row, is cleared.
        assert!(
            coord
                .persist_terminal(e1.run_id, b"{\"new\":1}", "mid-2")
                .unwrap()
        );
        assert!(coord.release_slot(e1.run_id).unwrap());
        let sent = coord.terminal_pending().remove(0);
        assert!(coord.complete_terminal_record(&sent).unwrap());
        assert_eq!(coord.store_has_row(e1.run_id), Some(false));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Releasing a slot must not delete a terminal outbox record because
    /// the outbox could not be read: only the row's phase in SQLite may
    /// authorise the delete.
    #[test]
    fn release_slot_keeps_the_outbox_record_when_the_outbox_is_unreadable() {
        let dir = std::env::temp_dir().join(format!("coord_unreadable_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let coord = Coordinator::new(dir.clone(), 3).expect("coord");
        let e1 = entry(Uuid::new_v4(), 1);
        coord.enqueue(e1.clone()).unwrap();
        assert!(coord.admit(e1.run_id).unwrap());
        assert!(coord.persist_terminal(e1.run_id, b"{}", "mid-1").unwrap());
        // Another outbox row the reader cannot decode makes the whole
        // outbox read fail, while a delete still succeeds.
        let raw = rusqlite::Connection::open(dir.join("run_queue.sqlite3")).unwrap();
        raw.execute(
            "INSERT INTO queue_entries (cloud_origin, runner_id, run_id, sequence, queued_at, phase, assignment_payload) VALUES ('test', 'r', 'other', 'not-a-number', 0, 'terminal_pending', x'')",
            [],
        )
        .unwrap();
        drop(raw);
        assert!(coord.store.list_terminal_pending().is_err());
        assert!(coord.release_slot(e1.run_id).unwrap());
        assert_eq!(
            coord.store_has_row(e1.run_id),
            Some(true),
            "the undelivered result's outbox record was deleted"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Releasing a slot must not delete a new attempt of the same run that
    /// was enqueued while the release was in progress: the row delete and
    /// `enqueue` are serialized by the coordinator lock.
    #[test]
    fn release_slot_keeps_a_new_attempt_enqueued_during_the_release() {
        let dir = std::env::temp_dir().join(format!("coord_release_race_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let coord = Arc::new(Coordinator::new(dir.clone(), 3).expect("coord"));
        let e1 = entry(Uuid::new_v4(), 1);
        coord.enqueue(e1.clone()).unwrap();
        assert!(coord.admit(e1.run_id).unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let racer = coord.clone();
        let (runner, run) = (e1.runner_id, e1.run_id);
        *coord.before_row_delete.lock().unwrap() = Some(Box::new(move || {
            let handle = std::thread::spawn(move || {
                racer
                    .enqueue_assign(runner, run, None, b"new".to_vec())
                    .unwrap();
            });
            // Give the reassignment every chance to land before the delete.
            std::thread::sleep(std::time::Duration::from_millis(200));
            tx.send(handle).unwrap();
        }));
        assert!(coord.release_slot(e1.run_id).unwrap());
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .expect("the delete hook did not run")
            .join()
            .unwrap();
        assert_eq!(
            coord.store_has_row(e1.run_id),
            Some(true),
            "the new attempt's durable row was deleted"
        );
        assert!(coord.holds_run(e1.run_id));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Completing a run must not delete a new attempt of the same run that
    /// was enqueued while the completion was in progress: the row delete and
    /// `enqueue` are serialized by the coordinator lock.
    #[test]
    fn complete_keeps_a_new_attempt_enqueued_during_the_completion() {
        let dir = std::env::temp_dir().join(format!("coord_complete_race_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let coord = Arc::new(Coordinator::new(dir.clone(), 3).expect("coord"));
        let e1 = entry(Uuid::new_v4(), 1);
        coord.enqueue(e1.clone()).unwrap();
        assert!(coord.admit(e1.run_id).unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let racer = coord.clone();
        let (runner, run) = (e1.runner_id, e1.run_id);
        *coord.before_row_delete.lock().unwrap() = Some(Box::new(move || {
            let handle = std::thread::spawn(move || {
                racer
                    .enqueue_assign(runner, run, None, b"new".to_vec())
                    .unwrap();
            });
            // Give the reassignment every chance to land before the delete.
            std::thread::sleep(std::time::Duration::from_millis(200));
            tx.send(handle).unwrap();
        }));
        assert!(coord.complete(e1.run_id).unwrap());
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .expect("the delete hook did not run")
            .join()
            .unwrap();
        assert_eq!(
            coord.store_has_row(e1.run_id),
            Some(true),
            "the new attempt's durable row was deleted"
        );
        assert!(coord.holds_run(e1.run_id));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn fifo_rejects_out_of_order_admit() {
        let dir = std::env::temp_dir().join(format!("coord_fifo_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let coord = Coordinator::new(dir.clone(), 3).expect("coord");
        let e1 = entry(Uuid::new_v4(), 1);
        let e2 = entry(Uuid::new_v4(), 2);
        coord.enqueue(e1.clone()).unwrap();
        coord.enqueue(e2.clone()).unwrap();
        // Newer entry cannot jump ahead of the oldest.
        assert!(!coord.admit(e2.run_id).unwrap());
        assert!(coord.admit(e1.run_id).unwrap());
        assert!(coord.admit(e2.run_id).unwrap());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A slot freed after the admission check but before the wait starts
    /// must still wake the waiter: `notify_waiters` stores no permit.
    #[tokio::test]
    async fn blocking_admit_sees_a_slot_freed_before_it_waits() {
        let dir = std::env::temp_dir().join(format!("coord_gap_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let coord = Arc::new(Coordinator::new(dir.clone(), 1).expect("coord"));
        let e1 = entry(Uuid::new_v4(), 1);
        let e2 = entry(Uuid::new_v4(), 2);
        coord.enqueue(e1.clone()).unwrap();
        coord.enqueue(e2.clone()).unwrap();
        assert!(coord.admit(e1.run_id).unwrap());
        let cancel = tokio_util::sync::CancellationToken::new();
        let freed = std::sync::atomic::AtomicBool::new(false);
        let admitted = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            coord.admit_blocking_with(e2.run_id, &cancel, || {
                if !freed.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    coord.complete(e1.run_id).unwrap();
                }
            }),
        )
        .await
        .expect("a slot freed in the gap must wake the waiter")
        .expect("admit");
        assert!(admitted);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn blocking_admit_wakes_oldest_first() {
        let dir = std::env::temp_dir().join(format!("coord_block_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let coord = Arc::new(Coordinator::new(dir.clone(), 1).expect("coord"));
        let e1 = entry(Uuid::new_v4(), 1);
        let e2 = entry(Uuid::new_v4(), 2);
        coord.enqueue(e1.clone()).unwrap();
        coord.enqueue(e2.clone()).unwrap();
        let _cancel1 = tokio_util::sync::CancellationToken::new();
        let cancel2 = tokio_util::sync::CancellationToken::new();
        // Fill the single slot with e1; e2 must block.
        assert!(coord.admit(e1.run_id).unwrap());
        let c2 = coord.clone();
        let run2 = e2.run_id;
        let blocked = tokio::spawn(async move { c2.admit_blocking(run2, &cancel2).await });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!blocked.is_finished(), "second waiter must block at limit");
        coord.complete(e1.run_id).unwrap();
        let admitted = tokio::time::timeout(std::time::Duration::from_secs(2), blocked)
            .await
            .expect("blocked admit should resolve")
            .expect("join should succeed")
            .expect("blocked admit inner");
        assert!(admitted);
        std::fs::remove_dir_all(&dir).ok();
    }
}

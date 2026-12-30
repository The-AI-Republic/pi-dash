//! Dedupe + chat sweeps + stall/terminal reconcile (D-15 L6b).
//!
//! Ports `runner/tasks.py:205-353` (PIDASHCONV-540, fixture FX-RUN-07):
//!
//! * `runner.sweep_run_message_dedupe` (`:205-213`) and
//!   `runner.sweep_chat_message_dedupe` (`:216-224`): delete idempotency
//!   rows older than the TTL.
//! * `runner.sweep_agent_chat_state` (`:227-244`): `sweep_active_turns()`
//!   + `sweep_empty_sessions()` from L5.
//! * `runner.reconcile_stalled_runs` (`:412-503`): the 3-conjunct stall
//!   watchdog (scoped to non-watchdog runners via `agent_health IS NULL`),
//!   reaping via L4 `finalize_run_terminal`.
//! * `runner.apply_agent_run_terminal_effects` (`:333-337`) +
//!   `runner.reconcile_agent_run_terminal_effects` (`:340-353`, one unit):
//!   the single apply plus the batch-of-100 `.delay` fan-out.
//!
//! # Layering: executors over L4/L5 planners
//!
//! Every statement comes from a planner: L5 `chat` (sweep selects, the
//! fail-turn plan, event inserts), L4 `lifecycle`/`finalization`
//! (terminal-update values, finalize lock/update, the terminal-effects
//! plan, comment + scheduler-hook SQL). This module adds the candidate
//! selects Django builds at the task call sites (the stall candidate
//! query, the reconcile batch query, the two dedupe deletes), the row
//! mapping, the transaction/savepoint structure, and the post-commit
//! effect firing. Settings resolve from the environment under the same
//! names as `settings/common.py`, with the Django defaults.
//!
//! # Seams
//!
//! Calls owned by other planes go through [`RunnerRunsSeams`]
//! (`FireTickSeam`/`ExecuteSeams` precedent): D-14 matcher drains, the
//! D-11 `dispatch_waiting` call, D-12 orchestration + handoff +
//! agent-system-user, and the chat-event Redis publish (the jobs crate
//! has no Redis dependency; `opendash_db::redis::RedisHandle` has no
//! publish method, so a direct publish would be a foundation change).
//! Celery `.delay` fan-out needs no seam: it enqueues into
//! `rust_job_queue`, which routes local when a handler is registered
//! and forwards to the Python plane over AMQP otherwise.
//!
//! # Ported quirks (translate, don't redesign)
//!
//! * Both dedupe sweeps read `RUN_MESSAGE_DEDUPE_TTL_SECS` — the chat
//!   sweep shares the run key (`tasks.py:208,219`).
//! * The stall loop's `if run.runner is None: continue` guard is kept
//!   although the `INNER JOIN`s make it dead.
//! * `finalize_run_terminal`'s docstring promises a post-commit drain
//!   re-fire, but the code ends with log-and-return
//!   (`run_lifecycle.py:458-463`): no drain is ported.
//! * A pending-entry `.delay` that fails after the hooks commit is lost:
//!   the hooks marker is already set, so the retry skips the hooks phase
//!   and never re-registers the fire. Kept as-is.
//! * A malformed `apply_agent_run_terminal_effects` arg parks the job
//!   (`Verdict::Fail`) instead of spending the retry budget — the
//!   `fire_tick` precedent. Same terminal state as Celery's
//!   retry-then-dead-letter, without the futile retries.
//! * Garbage in a settings env var falls back to the Django default
//!   (the F-09 `env_secs` precedent) instead of failing the task like
//!   Python's `int(getattr(...))` would. Zero/negative values pass
//!   through unclamped, exactly like `int()`.
//! * The dedupe deletes take Django's collector fast path (leaf tables,
//!   no signals): a single `DELETE`, no candidate fetch. The executor
//!   runs that statement directly, in autocommit rather than the
//!   collector's one-statement transaction — same rows, same count.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use sea_orm::sea_query::{Alias, Expr, Query, SimpleExpr};
use sea_orm::{
    ColumnTrait, Condition, EntityTrait, JoinType, QueryFilter, QueryOrder, QuerySelect,
    RelationTrait,
};
use serde_json::{json, Value};
use sqlx::{Acquire, PgPool};
use uuid::Uuid;

use opendash_db::entity as orm;
use opendash_db::orm_tx::TxConn;
use opendash_db::pool::sea_orm_connection;
use opendash_db::runner_runs::{AgentChatMessage, AgentChatSession};
use opendash_services::domain::comments as comment_domain;
use opendash_services::domain::scope::ScopedIssue;
use opendash_services::integrations::serializers::isoformat;
use opendash_services::runner_runs::chat::{self, ChatEffect, NewEventInputs};
use opendash_services::runner_runs::failure_effects;
use opendash_services::runner_runs::finalization::{self, TerminalEffectsInputs};
use opendash_services::runner_runs::lifecycle::{self, LifecycleError};
use opendash_services::runner_runs::scheduler_hook::{self, SchedulerHookPlan};
use opendash_services::runner_runs::LifecycleEffect;
use opendash_types::agent_runs::AgentExecutorKind;
use opendash_types::runner_runs::{
    classify_run_error, run_message_dedupe_ttl_secs, AgentChatMessageRole, AgentChatMessageStatus,
    AgentChatSessionStatus, AgentRunStatus, DevMachineInfo, RunErrorKind, RunnerInfo,
    TERMINAL_RUN_STATUSES,
};

use crate::queue::{enqueue, JobRow, NewJob};
use crate::tasks_ticker::scan::FIRE_TICK_TASK;
use crate::worker::{HandlerError, Registry, Verdict};

// ---------------------------------------------------------------------------
// Task names
// ---------------------------------------------------------------------------

/// `runner.sweep_run_message_dedupe` (`tasks.py:205`).
pub const SWEEP_RUN_MESSAGE_DEDUPE_TASK: &str = "runner.sweep_run_message_dedupe";
/// `runner.sweep_chat_message_dedupe` (`tasks.py:216`).
pub const SWEEP_CHAT_MESSAGE_DEDUPE_TASK: &str = "runner.sweep_chat_message_dedupe";
/// `runner.sweep_agent_chat_state` (`tasks.py:227`).
pub const SWEEP_AGENT_CHAT_STATE_TASK: &str = "runner.sweep_agent_chat_state";
/// `runner.reconcile_stalled_runs` (`tasks.py:411`).
pub const RECONCILE_STALLED_RUNS_TASK: &str = "runner.reconcile_stalled_runs";
/// `runner.reconcile_agent_run_terminal_effects` (`tasks.py:340`).
pub const RECONCILE_TERMINAL_EFFECTS_TASK: &str = "runner.reconcile_agent_run_terminal_effects";

/// Re-export the L4 wire name for the single apply
/// (`runner.apply_agent_run_terminal_effects`, `tasks.py:333`).
pub use finalization::TERMINAL_EFFECTS_TASK;

/// Enqueue one `apply_agent_run_terminal_effects` task for a run
/// (`apply_agent_run_terminal_effects.delay(str(run_id))`):
/// `args=[str(run_id)]`, `kwargs={}`. Moved from the api ports
/// (`runner_runs::LivePorts::emit_terminal_effects`, OVL-06
/// PIDASHCONV-1544) so the overlay shares the emit instead of
/// copying it; the ports method is now a thin caller. Re-exported
/// through `pidash-sdk::ops`.
pub async fn emit_terminal_effects(pool: &PgPool, run_id: Uuid) -> Result<(), sqlx::Error> {
    let job = NewJob::new(
        TERMINAL_EFFECTS_TASK,
        Value::Array(vec![Value::String(run_id.to_string())]),
        Value::Object(Default::default()),
    );
    enqueue(pool, &job).await.map(|_| ())
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

/// `RUNNER_AGENT_STALL_THRESHOLD_SECS` default (`tasks.py:438`).
pub const STALL_THRESHOLD_SECS_DEFAULT: i64 = 360;
/// `RUNNER_AGENT_OBSERVABILITY_STALE_SECS` default (`tasks.py:439`).
pub const OBSERVABILITY_STALE_SECS_DEFAULT: i64 = 90;
/// NEWPIDASH-262: an `ASSIGNED` run with `started_at IS NULL` older
/// than this many seconds is considered lost (runner never polled).
/// 180s = 3 minutes, >2× heartbeat grace (90s). Mirrors
/// `opendash_services::runner_sessions::session_service::ASSIGNED_NEVER_STARTED_SECS`.
pub const ASSIGNED_NEVER_STARTED_SECS: i64 = 180;

/// Resolve a seconds setting: the env var under Django's setting name,
/// or `default` when unset or unparsable (the F-09 `env_secs`
/// precedent). No clamping — `0`/negative pass through like `int()`.
pub fn setting_secs(name: &str, default: i64) -> i64 {
    parse_setting_secs(std::env::var(name).ok().as_deref(), default)
}

/// The pure half of [`setting_secs`], unit-tested without env access.
pub fn parse_setting_secs(raw: Option<&str>, default: i64) -> i64 {
    raw.and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(default)
}

/// `RUN_MESSAGE_DEDUPE_TTL_SECS` (`tasks.py:208,219`): shared by both
/// dedupe sweeps, via the L1 resolver.
pub fn dedupe_ttl_secs() -> i64 {
    parse_dedupe_ttl(std::env::var("RUN_MESSAGE_DEDUPE_TTL_SECS").ok().as_deref())
}

/// The pure half of [`dedupe_ttl_secs`], unit-tested without env access.
pub fn parse_dedupe_ttl(raw: Option<&str>) -> i64 {
    run_message_dedupe_ttl_secs(raw.and_then(|value| value.parse::<i64>().ok()))
}

/// `RUNNER_AGENT_STALL_THRESHOLD_SECS` (`tasks.py:438`).
pub fn stall_threshold_secs() -> i64 {
    setting_secs(
        "RUNNER_AGENT_STALL_THRESHOLD_SECS",
        STALL_THRESHOLD_SECS_DEFAULT,
    )
}

/// `RUNNER_AGENT_OBSERVABILITY_STALE_SECS` (`tasks.py:439`).
pub fn observability_stale_secs() -> i64 {
    setting_secs(
        "RUNNER_AGENT_OBSERVABILITY_STALE_SECS",
        OBSERVABILITY_STALE_SECS_DEFAULT,
    )
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Every failure a sweeps executor reports. Handlers render it as the
/// job's `last_error` (a retry) or park text.
#[derive(Debug)]
pub enum SweepError {
    /// A database failure (`sqlx::Error`, incl. a missing
    /// capacity-re-read row — Django's `DoesNotExist`).
    Db(sqlx::Error),
    /// A row the planner cannot consume (unknown enum text).
    BadRow(&'static str),
    /// The terminal-update planner rejected the inputs (unreachable
    /// for the stall path: `FAILED` with a string detail).
    Lifecycle(LifecycleError),
    /// A seam call failed where the source propagates (capacity
    /// dispatch/drains, the pending-entry enqueue).
    Seam(String),
}

impl std::fmt::Display for SweepError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SweepError::Db(error) => write!(f, "database error: {error}"),
            SweepError::BadRow(what) => write!(f, "unparseable row value: {what}"),
            SweepError::Lifecycle(error) => write!(f, "terminal plan failed: {error}"),
            SweepError::Seam(error) => write!(f, "seam call failed: {error}"),
        }
    }
}

impl std::error::Error for SweepError {}

impl From<sqlx::Error> for SweepError {
    fn from(error: sqlx::Error) -> Self {
        SweepError::Db(error)
    }
}

impl From<sea_orm::DbErr> for SweepError {
    fn from(error: sea_orm::DbErr) -> Self {
        SweepError::Db(opendash_db::orm_tx::into_sqlx(error))
    }
}

impl From<LifecycleError> for SweepError {
    fn from(error: LifecycleError) -> Self {
        SweepError::Lifecycle(error)
    }
}

// ---------------------------------------------------------------------------
// Seams
// ---------------------------------------------------------------------------

/// A seam failure. Plain text, like [`HandlerError`].
pub type SeamError = String;

/// Cross-plane calls the sweeps need, one method per Python call
/// (`FireTickSeam` precedent: `Pin<Box<dyn Future>>` so the trait stays
/// object-safe). Isolation matches the source: drains after a chat
/// release share one guard, orchestration hooks are each isolated, the
/// capacity dispatch/drains and the pending-entry enqueue propagate.
pub trait RunnerRunsSeams: Send + Sync {
    /// `matcher.drain_for_runner_by_id` (D-14).
    fn drain_runner(
        &self,
        runner_id: Uuid,
    ) -> Pin<Box<dyn Future<Output = Result<(), SeamError>> + Send + '_>>;
    /// `matcher.drain_pod_by_id` (D-14).
    fn drain_pod(
        &self,
        pod_id: Uuid,
    ) -> Pin<Box<dyn Future<Output = Result<(), SeamError>> + Send + '_>>;
    /// `orchestration.service.complete_project_move_handoff` (D-12):
    /// after the hooks transaction, isolated.
    fn complete_project_move_handoff(
        &self,
        run_id: Uuid,
    ) -> Pin<Box<dyn Future<Output = Result<(), SeamError>> + Send + '_>>;
    /// `orchestration.scheduling.maybe_disarm_on_terminal_signal`
    /// (D-12), isolated. `Ok(true)` asks the caller to clear the run's
    /// `thread_id` (the fresh-session lever) on its hooks transaction,
    /// which holds the run row lock — the seam's own connection must not
    /// write that row.
    fn disarm_on_terminal_signal(
        &self,
        run_id: Uuid,
    ) -> Pin<Box<dyn Future<Output = Result<bool, SeamError>> + Send + '_>>;
    /// `orchestration.scheduling.maybe_apply_deferred_pause` (D-12),
    /// isolated.
    fn apply_deferred_pause(
        &self,
        run_id: Uuid,
    ) -> Pin<Box<dyn Future<Output = Result<(), SeamError>> + Send + '_>>;
    /// `orchestration.workpad.get_agent_system_user` (D-12): the
    /// failure-comment actor. A failure rolls back the comment
    /// savepoint, like any other comment SQL failure.
    fn agent_system_user(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<Uuid, SeamError>> + Send + '_>>;
    /// Redis `PUBLISH <channel> <event JSON>` for one chat event. A
    /// missing client is a silent no-op; a publish failure is
    /// swallowed and logged by the caller, never raised
    /// (`chat.py:140-147`).
    fn publish_chat_event(
        &self,
        channel: String,
        payload: String,
    ) -> Pin<Box<dyn Future<Output = Result<(), SeamError>> + Send + '_>>;
    /// The issue post-save hook (`Issue.save()`'s completion comment and
    /// orchestration receivers) for an issue write in the hooks
    /// transaction to fire after commit (the sample's move to Done).
    /// `None` skips the fire (fakes that never reach a sample run).
    fn issue_transition_hook(
        &self,
    ) -> Option<std::sync::Arc<dyn opendash_services::domain::transition::IssueTransitionHook>>;
}

// ---------------------------------------------------------------------------
// Statements owned by this layer (SeaORM builders)
// ---------------------------------------------------------------------------

/// The TTL cutoff both dedupe sweeps delete before
/// (`timezone.now() - timedelta(seconds=ttl)`, `:209,220`).
pub fn dedupe_cutoff(now: DateTime<Utc>, ttl_secs: i64) -> DateTime<Utc> {
    now - chrono::Duration::seconds(ttl_secs)
}

/// The run-dedupe `DELETE` (`tasks.py:210`): Django's collector
/// fast-deletes this leaf table (nothing references it — the FKs point
/// from the dedupe rows at runs — and no delete signals are
/// registered), so the source emits exactly one `DELETE`.
pub fn run_dedupe_delete_statement(
    cutoff: DateTime<Utc>,
) -> sea_orm::DeleteMany<orm::run_message_dedupe::Entity> {
    use orm::run_message_dedupe::{Column, Entity};
    Entity::delete_many().filter(Column::CreatedAt.lt(cutoff))
}

/// The chat-dedupe `DELETE` (`tasks.py:221`), same fast-delete shape as
/// [`run_dedupe_delete_statement`].
pub fn chat_dedupe_delete_statement(
    cutoff: DateTime<Utc>,
) -> sea_orm::DeleteMany<orm::chat_message_dedupe::Entity> {
    use orm::chat_message_dedupe::{Column, Entity};
    Entity::delete_many().filter(Column::CreatedAt.lt(cutoff))
}

/// The stall cutoffs (`tasks.py:440-442`): the agent-silence cutoff
/// first, the snapshot-freshness cutoff second.
pub fn stall_cutoffs(
    now: DateTime<Utc>,
    threshold_secs: i64,
    freshness_secs: i64,
) -> (DateTime<Utc>, DateTime<Utc>) {
    (
        now - chrono::Duration::seconds(threshold_secs),
        now - chrono::Duration::seconds(freshness_secs),
    )
}

/// One stall candidate (`tasks.py:462-472`): the run id plus the
/// runner enrichment columns off the `select_related("runner")` join.
/// `runner_id` is `Option` only for the source's dead
/// `if run.runner is None` guard — the `INNER JOIN` never yields NULL.
#[derive(Debug, Clone, PartialEq, Eq, sea_orm::FromQueryResult)]
pub struct StallCandidate {
    pub run_id: Uuid,
    pub runner_id: Option<Uuid>,
    pub runner_name: String,
    pub runner_host_label: String,
    pub runner_capabilities: Value,
    pub runner_dev_machine_id: Option<Uuid>,
}

/// The stall candidate select (`tasks.py:462-472`) over the two `INNER
/// JOIN`s. The `WHERE` order is Django's: the `status__in` filter, then
/// the three live-state conjuncts in Q-sorted (alphabetical) order —
/// `last_event_at`, `observed_run_id`, `updated_at` — then the
/// `approvals_pending` OR, then the `agent_health IS NULL` backstop
/// scope (watchdog runners own their own 24h/48h sweep, `:470`).
/// `NULL` `last_event_at` rows never match (`__lt` excludes `NULL`);
/// `NULL` `approvals_pending` rows do (the `IS NULL` arm); only
/// `NULL` `agent_health` rows match at all. Fixture: FX-RUN-07
/// `candidate_sql`.
pub fn stalled_candidate_select(
    cutoff: DateTime<Utc>,
    snapshot_cutoff: DateTime<Utc>,
) -> sea_orm::Selector<sea_orm::SelectModel<StallCandidate>> {
    use orm::agent_run::{Column, Entity, Relation};
    use orm::runner_live_state as live;
    Entity::find()
        .select_only()
        .column_as(Column::Id, "run_id")
        .column_as(orm::runner::Column::Id, "runner_id")
        .column_as(orm::runner::Column::Name, "runner_name")
        .column_as(orm::runner::Column::HostLabel, "runner_host_label")
        .column_as(orm::runner::Column::Capabilities, "runner_capabilities")
        .column_as(orm::runner::Column::DevMachineId, "runner_dev_machine_id")
        .join(JoinType::InnerJoin, Relation::Runner.def())
        .join(
            JoinType::InnerJoin,
            orm::runner::Relation::RunnerLiveState.def(),
        )
        .filter(Column::Status.is_in([
            AgentRunStatus::Assigned.value(),
            AgentRunStatus::Running.value(),
        ]))
        .filter(live::Column::LastEventAt.lt(cutoff))
        .filter(Expr::col((live::Entity, live::Column::ObservedRunId)).equals((Entity, Column::Id)))
        .filter(live::Column::UpdatedAt.gte(snapshot_cutoff))
        .filter(
            Condition::any()
                .add(live::Column::ApprovalsPending.eq(0))
                .add(live::Column::ApprovalsPending.is_null()),
        )
        .filter(live::Column::AgentHealth.is_null())
        .order_by_desc(Column::CreatedAt)
        .into_model::<StallCandidate>()
}

/// A candidate for the NEWPIDASH-262 assigned-never-started sweep:
/// an `ASSIGNED` run that never started, assigned to a runner that
/// never polled (so `started_at` is still NULL).
#[derive(Debug, Clone, PartialEq, Eq, sea_orm::FromQueryResult)]
pub struct AssignedNeverStartedCandidate {
    pub run_id: Uuid,
    pub runner_id: Option<Uuid>,
    pub pod_id: Option<Uuid>,
    pub assigned_at: Option<DateTime<Utc>>,
    pub capacity_wait: Option<serde_json::Value>,
    pub assignment_token: Option<Uuid>,
}

/// The assigned-never-started cutoff: `now - ASSIGNED_NEVER_STARTED_SECS`.
/// Wall-clock only (part b of NEWPIDASH-262): a runner that never
/// polled also never starts, and a runner that polls but reports idle
/// for the whole window is equally lost. The 180s bound comfortably
/// exceeds the 25s long-poll + processing, so healthy runners are
/// never reaped.
pub fn is_fresh_capacity_wait(
    cw: &serde_json::Value,
    token: Option<Uuid>,
    now: DateTime<Utc>,
) -> bool {
    opendash_services::runner_runs::capacity::is_fresh_capacity_wait(cw, token, now)
}

pub fn assigned_never_started_cutoff(now: DateTime<Utc>) -> DateTime<Utc> {
    now - chrono::Duration::seconds(ASSIGNED_NEVER_STARTED_SECS)
}

/// Candidate select for `ASSIGNED` / never-started runs: `status='assigned'`
/// AND `started_at IS NULL` AND `assigned_at < cutoff`. Ordered oldest-first
/// so the longest-waiting runs reap first. `assigned_at IS NOT NULL` is
/// implied by the `<` (NULL never matches), but an assigned run without
/// `assigned_at` is anomalous; it is excluded and left for the stall sweep.
pub fn assigned_never_started_select(
    cutoff: DateTime<Utc>,
) -> sea_orm::Selector<sea_orm::SelectModel<AssignedNeverStartedCandidate>> {
    use orm::agent_run::{Column, Entity};
    Entity::find()
        .select_only()
        .column_as(Column::Id, "run_id")
        .column_as(Column::RunnerId, "runner_id")
        .column_as(Column::PodId, "pod_id")
        .column_as(Column::AssignedAt, "assigned_at")
        .column_as(Column::CapacityWait, "capacity_wait")
        .column_as(Column::AssignmentToken, "assignment_token")
        .filter(Column::Status.eq(AgentRunStatus::Assigned.value()))
        .filter(Column::StartedAt.is_null())
        .filter(Column::AssignedAt.lt(cutoff))
        .filter(Column::RunnerId.is_not_null())
        .order_by_asc(Column::AssignedAt)
        .into_model::<AssignedNeverStartedCandidate>()
}

/// A candidate for the NEWPIDASH-251 pre-start unconfirmed sweep:
/// a `WAITING_FOR_WORKTREE` run assigned for longer than
/// `ASSIGNED_NEVER_STARTED_SECS`, or a `RUNNING` run with no runner
/// report (no `runner_live_state.observed_run_id`) for longer than
/// the stall threshold. Both shapes hold the active-run guard while
/// nothing will ever terminalize them (a lost pre-start failure
/// report, or a runner that never confirmed). `QUEUED` is excluded
/// by design (it is not yet assigned), as are the human-wait
/// statuses (`cancel_requested`, `awaiting_*`).
#[derive(Debug, Clone, PartialEq, Eq, sea_orm::FromQueryResult)]
pub struct PreStartUnconfirmedCandidate {
    pub run_id: Uuid,
    pub runner_id: Option<Uuid>,
    pub pod_id: Option<Uuid>,
    pub status: String,
    pub assigned_at: Option<DateTime<Utc>>,
    pub started_at: Option<DateTime<Utc>>,
    pub capacity_wait: Option<serde_json::Value>,
    pub assignment_token: Option<Uuid>,
}

/// The worktree-wait cutoff: `now - ASSIGNED_NEVER_STARTED_SECS`.
/// Mirrors the assigned-never-started bound — a healthy worktree
/// checkout completes well within 180s.
pub fn pre_start_worktree_cutoff(now: DateTime<Utc>) -> DateTime<Utc> {
    now - chrono::Duration::seconds(ASSIGNED_NEVER_STARTED_SECS)
}

/// The running-never-observed cutoff: `now - threshold_secs`.
/// Mirrors the stall threshold (env `RUNNER_AGENT_STALL_THRESHOLD_SECS`,
/// default 360s) so a runner that never reported is held to the
/// same silence bound as one that went quiet.
pub fn pre_start_running_cutoff(now: DateTime<Utc>, threshold_secs: i64) -> DateTime<Utc> {
    now - chrono::Duration::seconds(threshold_secs)
}

/// `NOT EXISTS` a runner observation of this run: no
/// `runner_live_state.observed_run_id = agent_run.id` row.
fn not_observed_exists() -> SimpleExpr {
    let sub = Query::select()
        .expr_as(
            SimpleExpr::Value(sea_orm::sea_query::Value::Int(Some(1))),
            Alias::new("a"),
        )
        .from(Alias::new("runner_live_state"))
        .and_where(
            Expr::col((Alias::new("runner_live_state"), "observed_run_id"))
                .equals((Alias::new("agent_run"), "id")),
        )
        .limit(1u64)
        .to_owned();
    Expr::exists(sub)
}

/// Candidate select for pre-start unconfirmed runs: runner-bound,
/// never observed, and past the per-status bound. Ordered
/// oldest-first by creation. `assigned_at`/`started_at` NULLs never
/// match (`<` excludes NULL); anomalous rows stay for the other
/// sweep arms (or manual triage), exactly like the assigned arm.
pub fn pre_start_unconfirmed_select(
    worktree_cutoff: DateTime<Utc>,
    running_cutoff: DateTime<Utc>,
) -> sea_orm::Selector<sea_orm::SelectModel<PreStartUnconfirmedCandidate>> {
    use orm::agent_run::{Column, Entity};
    Entity::find()
        .select_only()
        .column_as(Column::Id, "run_id")
        .column_as(Column::RunnerId, "runner_id")
        .column_as(Column::PodId, "pod_id")
        .column_as(Column::Status, "status")
        .column_as(Column::AssignedAt, "assigned_at")
        .column_as(Column::StartedAt, "started_at")
        .column_as(Column::CapacityWait, "capacity_wait")
        .column_as(Column::AssignmentToken, "assignment_token")
        .filter(Column::RunnerId.is_not_null())
        .filter(Condition::all().add(not_observed_exists()).not())
        .filter(
            Condition::any()
                .add(
                    Condition::all()
                        .add(Column::Status.eq(AgentRunStatus::WaitingForWorktree.value()))
                        .add(Column::AssignedAt.lt(worktree_cutoff)),
                )
                .add(
                    Condition::all()
                        .add(Column::Status.eq(AgentRunStatus::Running.value()))
                        .add(Column::StartedAt.lt(running_cutoff)),
                ),
        )
        .order_by_asc(Column::CreatedAt)
        .into_model::<PreStartUnconfirmedCandidate>()
}

/// The terminal-effects batch select (`tasks.py:345-350`): terminal
/// runs missing at least one marker, oldest `ended_at` first, capped
/// at 100. Fixture: FX-RUN-07 `reconcile_terminal_effects.sql`.
pub fn reconcile_terminal_candidate_select() -> sea_orm::Selector<sea_orm::SelectGetableTuple<Uuid>>
{
    use orm::agent_run::{Column, Entity};
    Entity::find()
        .select_only()
        .column(Column::Id)
        .filter(Column::Status.is_in(TERMINAL_RUN_STATUSES.iter().map(AgentRunStatus::value)))
        .filter(
            Condition::any()
                .add(Column::TerminalHooksAppliedAt.is_null())
                .add(Column::TerminalCapacityReleasedAt.is_null()),
        )
        .order_by_asc(Column::EndedAt)
        .limit(100)
        .into_tuple::<Uuid>()
}

// ---------------------------------------------------------------------------
// Row mapping (entity models into the L2 planner rows)
// ---------------------------------------------------------------------------

/// The locked finalize row's decision columns (`agent_run` only).
struct FinalizeLocked {
    done_payload: Option<Value>,
}

fn map_finalize_locked(row: &orm::agent_run::Model) -> Result<FinalizeLocked, SweepError> {
    Ok(FinalizeLocked {
        done_payload: row.done_payload.clone(),
    })
}

/// A full chat session row as the L2 planner struct.
fn map_chat_session(row: orm::agent_chat_session::Model) -> Result<AgentChatSession, SweepError> {
    Ok(AgentChatSession {
        id: row.id,
        workspace_id: row.workspace_id,
        runner_id: row.runner_id,
        created_by_id: row.created_by_id,
        pod_id: row.pod_id,
        status: AgentChatSessionStatus::from_value(&row.status)
            .ok_or(SweepError::BadRow("chat session status"))?,
        agent_kind: row.agent_kind,
        local_thread_id: row.local_thread_id,
        local_session_id: row.local_session_id,
        cwd: row.cwd,
        model: row.model,
        active_turn_id: row.active_turn_id,
        active_message_id: row.active_message_id,
        close_requested: row.close_requested,
        last_message_at: row.last_message_at.map(|at| at.with_timezone(&Utc)),
        closed_at: row.closed_at.map(|at| at.with_timezone(&Utc)),
        error: row.error,
        created_at: row.created_at.with_timezone(&Utc),
        updated_at: row.updated_at.with_timezone(&Utc),
    })
}

/// A full chat message row as the L2 planner struct.
fn map_chat_message(row: orm::agent_chat_message::Model) -> Result<AgentChatMessage, SweepError> {
    Ok(AgentChatMessage {
        id: row.id,
        session_id: row.session_id,
        role: AgentChatMessageRole::from_value(&row.role)
            .ok_or(SweepError::BadRow("chat message role"))?,
        content: row.content,
        content_parts: row.content_parts,
        status: AgentChatMessageStatus::from_value(&row.status)
            .ok_or(SweepError::BadRow("chat message status"))?,
        local_item_id: row.local_item_id,
        local_turn_id: row.local_turn_id,
        seq: row.seq,
        created_at: row.created_at.with_timezone(&Utc),
        completed_at: row.completed_at.map(|at| at.with_timezone(&Utc)),
    })
}

/// The locked effects row's hook facts, off the L4 kernel row.
struct EffectsLocked {
    status: AgentRunStatus,
    run_config: Value,
    error: String,
    refusal_category: String,
    scheduler_binding_id: Option<Uuid>,
    hooks_applied: bool,
    binding: Option<scheduler_hook::BindingFacts>,
}

fn map_effects_locked(row: &finalization::EffectsLockRow) -> Result<EffectsLocked, SweepError> {
    Ok(EffectsLocked {
        status: AgentRunStatus::from_value(&row.status).ok_or(SweepError::BadRow("status"))?,
        run_config: row.run_config.clone(),
        error: row.error().to_owned(),
        refusal_category: row.refusal_category().to_owned(),
        scheduler_binding_id: row.scheduler_binding_id,
        hooks_applied: row.terminal_hooks_applied_at.is_some(),
        binding: row.binding_facts(),
    })
}

/// The capacity facts (`select_run_for_capacity_sql`: only `agent_run`
/// columns are consumed), off either the locked effects row or the
/// post-commit re-read.
struct CapacityFacts {
    executor_kind: AgentExecutorKind,
    runner_id: Option<Uuid>,
    pod_id: Option<Uuid>,
    workspace_id: Uuid,
    capacity_released: bool,
}

impl CapacityFacts {
    fn new(
        executor_kind: &str,
        runner_id: Option<Uuid>,
        pod_id: Uuid,
        workspace_id: Uuid,
        released_at: Option<DateTime<Utc>>,
    ) -> Result<Self, SweepError> {
        Ok(CapacityFacts {
            executor_kind: AgentExecutorKind::from_value(executor_kind)
                .ok_or(SweepError::BadRow("executor_kind"))?,
            runner_id,
            pod_id: Some(pod_id),
            workspace_id,
            capacity_released: released_at.is_some(),
        })
    }
}

fn map_capacity_facts_locked(
    row: &finalization::EffectsLockRow,
) -> Result<CapacityFacts, SweepError> {
    CapacityFacts::new(
        &row.executor_kind,
        row.runner_id,
        row.pod_id,
        row.workspace_id,
        row.terminal_capacity_released_at,
    )
}

fn map_capacity_facts(row: &finalization::CapacityRow) -> Result<CapacityFacts, SweepError> {
    CapacityFacts::new(
        &row.executor_kind,
        row.runner_id,
        row.pod_id,
        row.workspace_id,
        row.terminal_capacity_released_at,
    )
}

// ---------------------------------------------------------------------------
// Dedupe sweeps (`tasks.py:205-224`)
// ---------------------------------------------------------------------------

/// `runner.sweep_run_message_dedupe` (`tasks.py:205-213`): delete rows
/// older than the TTL cutoff. Returns the deleted count.
pub async fn sweep_run_message_dedupe(
    pool: &PgPool,
    now: &DateTime<Utc>,
    ttl_secs: i64,
) -> Result<u64, SweepError> {
    let deleted = run_dedupe_delete_statement(dedupe_cutoff(*now, ttl_secs))
        .exec(&sea_orm_connection(pool))
        .await?
        .rows_affected;
    if deleted > 0 {
        tracing::info!("sweep_run_message_dedupe deleted {deleted} row(s)");
    }
    Ok(deleted)
}

/// `runner.sweep_chat_message_dedupe` (`tasks.py:216-224`): same TTL
/// key as the run sweep, ported as-is.
pub async fn sweep_chat_message_dedupe(
    pool: &PgPool,
    now: &DateTime<Utc>,
    ttl_secs: i64,
) -> Result<u64, SweepError> {
    let deleted = chat_dedupe_delete_statement(dedupe_cutoff(*now, ttl_secs))
        .exec(&sea_orm_connection(pool))
        .await?
        .rows_affected;
    if deleted > 0 {
        tracing::info!("sweep_chat_message_dedupe deleted {deleted} row(s)");
    }
    Ok(deleted)
}

// ---------------------------------------------------------------------------
// Chat-state sweep (`tasks.py:227-244`)
// ---------------------------------------------------------------------------

/// `runner.sweep_agent_chat_state`: stale active turns plus empty
/// sessions (`chat.py` via L5).
pub async fn sweep_agent_chat_state(
    pool: &PgPool,
    seams: &dyn RunnerRunsSeams,
    now: &DateTime<Utc>,
) -> Result<u64, SweepError> {
    Ok(sweep_active_turns(pool, seams, now).await? + sweep_empty_sessions(pool, now).await?)
}

/// `sweep_active_turns` (`chat.py:403-448`): fail every stale OPEN
/// session's active turn. One transaction per row; a lock miss skips
/// the row uncounted. Post-commit, in registration order: one event
/// publish per inserted event, then the drain effect.
async fn sweep_active_turns(
    pool: &PgPool,
    seams: &dyn RunnerRunsSeams,
    now: &DateTime<Utc>,
) -> Result<u64, SweepError> {
    let cutoff = chat::sweep_active_cutoff(*now);
    let ids: Vec<Uuid> = chat::sweep_active_ids_select(cutoff)
        .all(&sea_orm_connection(pool))
        .await?;
    let mut count = 0u64;
    for session_id in ids {
        if sweep_active_row(pool, seams, &session_id).await? {
            count += 1;
        }
    }
    Ok(count)
}

/// What one locked sweep row planned and wrote, for the post-commit
/// half of [`sweep_active_row`].
struct SweptRow {
    session: AgentChatSession,
    event_ids: Vec<i64>,
    queue_drain: bool,
}

/// One `sweep_active_turns` row (`chat.py:411-447`). Returns whether
/// the row was swept (a lock miss returns `false`).
async fn sweep_active_row(
    pool: &PgPool,
    seams: &dyn RunnerRunsSeams,
    session_id: &Uuid,
) -> Result<bool, SweepError> {
    let mut tx = pool.begin().await?;
    let swept = {
        let conn = TxConn::new(&mut tx);
        sweep_active_row_locked(&conn, session_id).await?
    };
    tx.commit().await?;
    let Some(swept) = swept else {
        return Ok(false);
    };
    for event_id in swept.event_ids {
        publish_chat_event_by_id(pool, seams, event_id).await?;
    }
    if swept.queue_drain {
        run_sweep_drain(seams, &swept.session).await;
    }
    Ok(true)
}

/// The locked half of one sweep row: lock, plan, write the message and
/// session updates, append the events. `None` on a lock miss.
async fn sweep_active_row_locked(
    conn: &impl sea_orm::ConnectionTrait,
    session_id: &Uuid,
) -> Result<Option<SweptRow>, SweepError> {
    let Some(locked) = chat::session_lock_open_select(*session_id)
        .one(conn)
        .await?
    else {
        return Ok(None);
    };
    let session = map_chat_session(locked)?;
    // The explicit finalize target (`chat.py:343`): the session's
    // active message (the sweep passes no override).
    let target = chat::finalize_target_message_id(None, session.active_message_id);
    let explicit = match target {
        Some(message_id) => chat::finalize_explicit_lookup_select(session.id, message_id)
            .one(conn)
            .await?
            .map(map_chat_message)
            .transpose()?,
        None => None,
    };
    // The streaming assistant (`chat.py:322-332`): the turn-scoped
    // probe only runs when the session has an active turn; the
    // fallback runs exactly when the scoped probe missed or never ran
    // ([`chat::select_active_assistant`] laziness).
    let scoped = if session.active_turn_id.is_empty() {
        None
    } else {
        chat::assistant_turn_scoped_select(session.id, &session.active_turn_id)
            .one(conn)
            .await?
            .map(map_chat_message)
            .transpose()?
    };
    let fallback = if scoped.is_none() {
        chat::assistant_fallback_select(session.id)
            .one(conn)
            .await?
            .map(map_chat_message)
            .transpose()?
    } else {
        None
    };
    let assistant = chat::select_active_assistant(&session.active_turn_id, scoped.as_ref(), || {
        fallback.as_ref()
    });
    let mut clock = Utc::now;
    let plan = chat::plan_sweep_active_row(&session, explicit.as_ref(), assistant, &mut clock);
    for update in &plan.finalize.updates {
        chat::message_status_update_statement(update)
            .exec(conn)
            .await?;
    }
    chat::fail_session_update_statement(session.id, &plan, Utc::now())
        .exec(conn)
        .await?;
    let mut event_ids = Vec::with_capacity(plan.events.len());
    for event in &plan.events {
        if append_event_is_duplicate(conn, &session.id, event).await? {
            continue;
        }
        event_ids.push(insert_chat_event(conn, &session.id, event).await?);
    }
    Ok(Some(SweptRow {
        session,
        event_ids,
        queue_drain: plan.queue_drain,
    }))
}

/// The `append_event_locked` dedupe probe (`chat.py:158-161`).
/// Sweep rows always carry an empty `source_key`, so this never
/// probes — the planner guard is kept so the call shape stays the
/// `append_event_locked` shape.
async fn append_event_is_duplicate(
    conn: &impl sea_orm::ConnectionTrait,
    session_id: &Uuid,
    event: &NewEventInputs,
) -> Result<bool, SweepError> {
    if !chat::append_checks_dedupe(&event.source_key) {
        return Ok(false);
    }
    Ok(
        chat::append_dedupe_check_select(*session_id, &event.source_key)
            .one(conn)
            .await?
            .is_some(),
    )
}

/// The `append_event_locked` insert (`chat.py:162-169`): `MAX(seq)+1`
/// under the session row lock, `created_at` from `auto_now_add`.
/// Returns the new event id for the post-commit publish.
async fn insert_chat_event(
    conn: &impl sea_orm::ConnectionTrait,
    session_id: &Uuid,
    event: &NewEventInputs,
) -> Result<i64, SweepError> {
    let max: Option<i32> = chat::next_event_seq_select(*session_id)
        .one(conn)
        .await?
        .flatten();
    let seq = chat::next_seq_after_max(max);
    let inserted = chat::insert_event_statement(*session_id, seq, event, Utc::now())
        .exec(conn)
        .await?;
    Ok(inserted.last_insert_id)
}

/// `_publish_event_by_id` (`chat.py:174-177`): re-read the event row
/// (a miss publishes nothing) and publish the serialized frame. A
/// lookup database failure propagates — only the Redis half is
/// swallowed (`chat.py:144-147`).
async fn publish_chat_event_by_id(
    pool: &PgPool,
    seams: &dyn RunnerRunsSeams,
    event_id: i64,
) -> Result<(), SweepError> {
    let Some(event) = chat::publish_event_lookup_select(event_id)
        .one(&sea_orm_connection(pool))
        .await?
    else {
        return Ok(());
    };
    let payload_json = chat::dumps_value(&event.payload);
    let session_id = event.session_id.to_string();
    let message_id = event.message_id.map(|id| id.to_string());
    let created_at = isoformat(&event.created_at.with_timezone(&Utc));
    let parts = chat::EventParts {
        id: event.id,
        session_id: &session_id,
        message_id: message_id.as_deref(),
        seq: event.seq,
        kind: &event.kind,
        payload_json: &payload_json,
        created_at: &created_at,
    };
    let (channel, body) =
        chat::publish_frame(event.session_id, &chat::serialize_event_json(&parts));
    if let Err(error) = seams.publish_chat_event(channel, body).await {
        tracing::error!(
            %error,
            "publish chat event failed for session {}",
            event.session_id
        );
    }
    Ok(())
}

/// The sweep row's drain effect (`chat.py:445-446`): both matcher
/// drains inside ONE swallow-and-log guard, so a runner-drain failure
/// skips the pod drain (`chat.py:98-107`).
async fn run_sweep_drain(seams: &dyn RunnerRunsSeams, session: &AgentChatSession) {
    let mut effect = None;
    chat::drain_tasks_after_chat_release(
        Some(session.runner_id),
        Some(session.pod_id),
        &mut |drain| effect = Some(drain),
    );
    if let Some(ChatEffect::DrainTasks { runner_id, pod_id }) = effect {
        let drained = async {
            seams.drain_runner(runner_id).await?;
            if let Some(pod_id) = pod_id {
                seams.drain_pod(pod_id).await?;
            }
            Ok::<(), SeamError>(())
        }
        .await;
        if let Err(error) = drained {
            tracing::error!(
                %error,
                "failed to drain task queue after chat release for runner {runner_id}"
            );
        }
    }
}

/// `sweep_empty_sessions` (`chat.py:483-497`): close OPEN sessions
/// older than 24h with zero messages, in one `UPDATE`. No ids, no
/// write (`chat.py:492-493`).
async fn sweep_empty_sessions(pool: &PgPool, now: &DateTime<Utc>) -> Result<u64, SweepError> {
    let db = sea_orm_connection(pool);
    let cutoff = chat::sweep_empty_cutoff(*now);
    let ids: Vec<Uuid> = chat::sweep_empty_ids_select(cutoff).all(&db).await?;
    if ids.is_empty() {
        return Ok(0);
    }
    let done = chat::sweep_empty_close_statement(&ids, Utc::now())
        .exec(&db)
        .await?;
    Ok(done.rows_affected)
}

// ---------------------------------------------------------------------------
// Stall watchdog (`tasks.py:412-503`)
// ---------------------------------------------------------------------------

/// The stall detail (`tasks.py:316`).
pub fn stall_error_detail(threshold_secs: i64) -> String {
    format!("agent stalled: no events for >{threshold_secs}s")
}

/// The assigned-never-started detail (NEWPIDASH-262 part b).
pub fn assigned_never_started_detail(threshold_secs: i64) -> String {
    format!("assigned run never started: runner never polled within >{threshold_secs}s")
}

/// The pre-start unconfirmed detail (NEWPIDASH-251): the run held
/// its status with no runner report until the bound released it.
/// The status and bound ride in the text so the issue activity
/// comment says why, per the issue's acceptance.
pub fn pre_start_unconfirmed_detail(status: &str, threshold_secs: i64) -> String {
    let minutes = ((threshold_secs + 59) / 60).max(1);
    format!(
        "runner never confirmed this run (status={status}, no runner report >{threshold_secs}s); released after {minutes} minutes"
    )
}

/// `runner.reconcile_stalled_runs`: reap silent `ASSIGNED`/`RUNNING`
/// runs as `FAILED` via L4 (observed-run stall watchdog) plus, since
/// NEWPIDASH-262, `ASSIGNED` / never-started runs older than
/// `ASSIGNED_NEVER_STARTED_SECS` (runner never polled). Per-row guard:
/// a failed reap logs and the sweep continues (`tasks.py:311-323`);
/// a late (already-closed) row still counts as reaped
/// (`:318` runs unconditionally).
pub async fn reconcile_stalled_runs(
    pool: &PgPool,
    seams: &dyn RunnerRunsSeams,
    now: &DateTime<Utc>,
    threshold_secs: i64,
    freshness_secs: i64,
) -> Result<u64, SweepError> {
    let (cutoff, snapshot_cutoff) = stall_cutoffs(*now, threshold_secs, freshness_secs);
    let rows = stalled_candidate_select(cutoff, snapshot_cutoff)
        .all(&sea_orm_connection(pool))
        .await?;
    let mut reaped = 0u64;
    for candidate in &rows {
        let run_id = candidate.run_id;
        match reap_stalled_row(pool, seams, candidate, threshold_secs).await {
            Ok(true) => reaped += 1,
            Ok(false) => {}
            Err(error) => tracing::error!(
                %error,
                "reconcile_stalled_runs: failed to reap run {run_id}"
            ),
        }
    }
    // NEWPIDASH-262 part b: ASSIGNED, started_at NULL, older than
    // ASSIGNED_NEVER_STARTED_SECS — the runner never polled, so the
    // run was never observed and the stall watchdog above misses it.
    let assigned_cutoff = assigned_never_started_cutoff(*now);
    let assigned_rows = assigned_never_started_select(assigned_cutoff)
        .all(&sea_orm_connection(pool))
        .await?;
    for candidate in &assigned_rows {
        let run_id = candidate.run_id;
        // Skip runs the stall watchdog already reaped in this pass
        // (same run_id can appear in both selects when the runner did
        // observe it but never started).
        if rows.iter().any(|r| r.run_id == run_id) {
            continue;
        }
        match reap_assigned_never_started_row(pool, seams, candidate).await {
            Ok(true) => reaped += 1,
            Ok(false) => {}
            Err(error) => tracing::error!(
                %error,
                "reconcile_stalled_runs: failed to reap assigned never-started run {run_id}"
            ),
        }
    }
    // NEWPIDASH-251: pre-start unconfirmed runs the stall watchdog
    // misses by construction (never observed): WAITING_FOR_WORKTREE
    // past 180s and RUNNING with no report past the stall threshold.
    let worktree_cutoff = pre_start_worktree_cutoff(*now);
    let running_cutoff = pre_start_running_cutoff(*now, threshold_secs);
    let unconfirmed_rows = pre_start_unconfirmed_select(worktree_cutoff, running_cutoff)
        .all(&sea_orm_connection(pool))
        .await?;
    for candidate in &unconfirmed_rows {
        let run_id = candidate.run_id;
        // Skip runs an earlier arm already reaped in this pass.
        if rows.iter().any(|r| r.run_id == run_id)
            || assigned_rows.iter().any(|r| r.run_id == run_id)
        {
            continue;
        }
        match reap_pre_start_unconfirmed_row(pool, seams, candidate, threshold_secs).await {
            Ok(true) => reaped += 1,
            Ok(false) => {}
            Err(error) => tracing::error!(
                %error,
                "reconcile_stalled_runs: failed to reap pre-start unconfirmed run {run_id}"
            ),
        }
    }
    if reaped > 0 {
        tracing::info!(
            "reconcile_stalled_runs reaped {reaped} stalled run(s) (threshold={threshold_secs}s, assigned-never-started>180s, pre-start-unconfirmed>180s/360s)"
        );
    }
    Ok(reaped)
}

/// One assigned-never-started row: fail it (`FAILED`) so the
/// scheduler stops counting it as in flight and the run reaches a
/// terminal state without manual action. Mirrors `reap_stalled_row`
/// but with the assigned-never-started detail and no live-state
/// requirement (the runner never observed the run).
async fn reap_assigned_never_started_row(
    pool: &PgPool,
    seams: &dyn RunnerRunsSeams,
    candidate: &AssignedNeverStartedCandidate,
) -> Result<bool, SweepError> {
    let Some(runner_id) = candidate.runner_id else {
        return Ok(false);
    };
    // NEWPIDASH-241 T2: fresh authenticated same-attempt capacity waits
    // remain protected beyond 180s; stale/wrong-token reports retain bounded recovery.
    if let Some(cw) = candidate.capacity_wait.as_ref() {
        if opendash_services::runner_runs::capacity::is_fresh_capacity_wait(
            cw,
            candidate.assignment_token,
            Utc::now(),
        ) {
            return Ok(false);
        }
    }
    // Recheck under row locks before finalizing (not just in the candidate query).
    // Fetch the locked row's current assignment_token/capacity_wait; if it became fresh, skip.
    if let Some(fresh) = {
        use orm::agent_run::{Column, Entity};
        let row = Entity::find()
            .select_only()
            .columns([Column::AssignmentToken, Column::CapacityWait])
            .filter(Column::Id.eq(candidate.run_id))
            .lock_exclusive()
            .one(&sea_orm_connection(pool))
            .await
            .map_err(|_| SweepError::BadRow("recheck"))?;
        if let Some(model) = row {
            model
                .capacity_wait
                .as_ref()
                .map(|cw| is_fresh_capacity_wait(cw, model.assignment_token, Utc::now()))
        } else {
            None
        }
    } {
        if fresh {
            return Ok(false);
        }
    }
    let detail = assigned_never_started_detail(ASSIGNED_NEVER_STARTED_SECS);
    // Live state: the runner never observed this run, so this is
    // almost always None; asking is harmless.
    let live =
        lifecycle::live_state_usage_facts(&sea_orm_connection(pool), runner_id, candidate.run_id)
            .await?;
    let error_detail = Value::String(detail);
    let null = Value::Null;
    let inputs = lifecycle::TerminalUpdateInputs {
        status: AgentRunStatus::Failed,
        done_payload: &null,
        error_detail: &error_detail,
        runner_failure_reason: &null,
        refusal_category: &null,
        tokens: &null,
        model: &null,
        live: live.as_ref(),
        runner: None,
    };
    let mut values = lifecycle::plan_terminal_finalize(&inputs)?;
    run_finalize_transaction(pool, &candidate.run_id, &runner_id, &mut values).await?;
    for effect in finalization::plan_publish_effects(candidate.run_id) {
        match effect {
            LifecycleEffect::PublishTerminalEffects { run_id } => {
                if let Err(error) = enqueue(pool, &terminal_effects_job(&run_id)).await {
                    tracing::error!(%error, "failed to publish terminal effects for run {run_id}");
                }
            }
            LifecycleEffect::ApplyTerminalEffectsInline { run_id } => {
                if let Err(error) = apply_agent_run_terminal_effects(pool, seams, &run_id).await {
                    tracing::error!(%error, "failed to apply terminal effects for run {run_id}");
                }
            }
            _ => {}
        }
    }
    Ok(true)
}

/// Reap a single assigned-never-started run by id (used by tests).
/// Returns whether the row was finalized.
pub async fn reap_assigned_never_started_by_id(
    pool: &PgPool,
    seams: &dyn RunnerRunsSeams,
    run_id: Uuid,
) -> Result<bool, SweepError> {
    let row = orm::agent_run::Entity::find_by_id(run_id)
        .one(&sea_orm_connection(pool))
        .await?;
    let Some(run) = row else {
        return Ok(false);
    };
    if run.status != AgentRunStatus::Assigned.value() || run.started_at.is_some() {
        return Ok(false);
    }
    let Some(runner_id) = run.runner_id else {
        return Ok(false);
    };
    let candidate = AssignedNeverStartedCandidate {
        run_id,
        runner_id: Some(runner_id),
        pod_id: Some(run.pod_id),
        assigned_at: run.assigned_at.map(|at| at.with_timezone(&Utc)),
        capacity_wait: run.capacity_wait.clone(),
        assignment_token: run.assignment_token,
    };
    reap_assigned_never_started_row(pool, seams, &candidate).await
}

/// One pre-start unconfirmed row (NEWPIDASH-251): fail it (`FAILED`)
/// so the active-run guard releases without manual action. Same
/// shape as the assigned-never-started reap (no live-state
/// requirement — the runner never observed the run) but the detail
/// carries the status and the bound that released it. Fresh
/// capacity waits are protected exactly like the assigned arm
/// (NEWPIDASH-241 T2).
async fn reap_pre_start_unconfirmed_row(
    pool: &PgPool,
    seams: &dyn RunnerRunsSeams,
    candidate: &PreStartUnconfirmedCandidate,
    threshold_secs: i64,
) -> Result<bool, SweepError> {
    let Some(runner_id) = candidate.runner_id else {
        return Ok(false);
    };
    let bound_secs = if candidate.status == AgentRunStatus::Running.value() {
        threshold_secs
    } else {
        ASSIGNED_NEVER_STARTED_SECS
    };
    // Same fresh-capacity protection as the assigned arm.
    if let Some(cw) = candidate.capacity_wait.as_ref() {
        if opendash_services::runner_runs::capacity::is_fresh_capacity_wait(
            cw,
            candidate.assignment_token,
            Utc::now(),
        ) {
            return Ok(false);
        }
    }
    let detail = pre_start_unconfirmed_detail(&candidate.status, bound_secs);
    let live =
        lifecycle::live_state_usage_facts(&sea_orm_connection(pool), runner_id, candidate.run_id)
            .await?;
    let error_detail = Value::String(detail);
    let null = Value::Null;
    let inputs = lifecycle::TerminalUpdateInputs {
        status: AgentRunStatus::Failed,
        done_payload: &null,
        error_detail: &error_detail,
        runner_failure_reason: &null,
        refusal_category: &null,
        tokens: &null,
        model: &null,
        live: live.as_ref(),
        runner: None,
    };
    let mut values = lifecycle::plan_terminal_finalize(&inputs)?;
    run_finalize_transaction(pool, &candidate.run_id, &runner_id, &mut values).await?;
    for effect in finalization::plan_publish_effects(candidate.run_id) {
        match effect {
            LifecycleEffect::PublishTerminalEffects { run_id } => {
                if let Err(error) = enqueue(pool, &terminal_effects_job(&run_id)).await {
                    tracing::error!(%error, "failed to publish terminal effects for run {run_id}");
                }
            }
            LifecycleEffect::ApplyTerminalEffectsInline { run_id } => {
                if let Err(error) = apply_agent_run_terminal_effects(pool, seams, &run_id).await {
                    tracing::error!(%error, "failed to apply terminal effects for run {run_id}");
                }
            }
            _ => {}
        }
    }
    Ok(true)
}

/// Reap a single pre-start unconfirmed run by id (used by tests).
/// Returns whether the row was finalized.
pub async fn reap_pre_start_unconfirmed_by_id(
    pool: &PgPool,
    seams: &dyn RunnerRunsSeams,
    run_id: Uuid,
    threshold_secs: i64,
) -> Result<bool, SweepError> {
    let row = orm::agent_run::Entity::find_by_id(run_id)
        .one(&sea_orm_connection(pool))
        .await?;
    let Some(run) = row else {
        return Ok(false);
    };
    let in_scope = run.status == AgentRunStatus::WaitingForWorktree.value()
        || run.status == AgentRunStatus::Running.value();
    if !in_scope {
        return Ok(false);
    }
    let Some(runner_id) = run.runner_id else {
        return Ok(false);
    };
    let candidate = PreStartUnconfirmedCandidate {
        run_id,
        runner_id: Some(runner_id),
        pod_id: Some(run.pod_id),
        status: run.status.clone(),
        assigned_at: run.assigned_at.map(|at| at.with_timezone(&Utc)),
        started_at: run.started_at.map(|at| at.with_timezone(&Utc)),
        capacity_wait: run.capacity_wait.clone(),
        assignment_token: run.assignment_token,
    };
    reap_pre_start_unconfirmed_row(pool, seams, &candidate, threshold_secs).await
}

/// One stall row: `finalize_run_terminal(runner, id, FAILED,
/// error_detail=...)` (`run_lifecycle.py:402-463`). Returns whether
/// the row counts as reaped — `false` only for the (dead, `INNER
/// JOIN`-excluded) runnerless guard.
async fn reap_stalled_row(
    pool: &PgPool,
    seams: &dyn RunnerRunsSeams,
    candidate: &StallCandidate,
    threshold_secs: i64,
) -> Result<bool, SweepError> {
    let Some(runner_id) = candidate.runner_id else {
        return Ok(false);
    };
    let detail = stall_error_detail(threshold_secs);
    // `_matching_live_state` (`run_lifecycle.py:73-77`).
    let live =
        lifecycle::live_state_usage_facts(&sea_orm_connection(pool), runner_id, candidate.run_id)
            .await?;
    // `RunnerInfo` mirrors `enrich_run_error`'s evaluation order
    // (`diagnostics.py:149-160`): runner attributes are touched only
    // for auth-kind details, the dev-machine FK only inside
    // `_runner_location`. The stall detail never classifies as auth,
    // so the machine fetch below never fires on this path — it exists
    // so the evaluation order stays the source's.
    let needs_runner = matches!(
        classify_run_error(Some(&detail)),
        Some(diagnostic) if diagnostic.kind == RunErrorKind::AgentAuthentication
    );
    let machine_labels = if needs_runner {
        match candidate.runner_dev_machine_id {
            Some(machine_id) => Some(fetch_dev_machine_labels(pool, &machine_id).await?),
            None => None,
        }
    } else {
        None
    };
    let machine_info = machine_labels
        .as_ref()
        .map(|(label, host_label)| DevMachineInfo {
            label: Some(label.as_str()),
            host_label: Some(host_label.as_str()),
        });
    let runner_info = if needs_runner {
        Some(RunnerInfo {
            name: Some(candidate.runner_name.as_str()),
            host_label: Some(candidate.runner_host_label.as_str()),
            capabilities: Some(&candidate.runner_capabilities),
            dev_machine: machine_info,
        })
    } else {
        None
    };
    let error_detail = Value::String(detail);
    let null = Value::Null;
    let inputs = lifecycle::TerminalUpdateInputs {
        status: AgentRunStatus::Failed,
        done_payload: &null,
        error_detail: &error_detail,
        // The stall reaper carries no runner reason (`tasks.py`'s
        // `finalize_run_terminal` call passes none).
        runner_failure_reason: &null,
        refusal_category: &null,
        tokens: &null,
        model: &null,
        live: live.as_ref(),
        runner: runner_info.as_ref(),
    };
    let mut values = lifecycle::plan_terminal_finalize(&inputs)?;
    run_finalize_transaction(pool, &candidate.run_id, &runner_id, &mut values).await?;
    // `_publish_effects` (`agent_run_finalization.py:89-103`): the
    // Celery emit first, then the inline apply — each isolated, in
    // order.
    for effect in finalization::plan_publish_effects(candidate.run_id) {
        match effect {
            LifecycleEffect::PublishTerminalEffects { run_id } => {
                if let Err(error) = enqueue(pool, &terminal_effects_job(&run_id)).await {
                    tracing::error!(%error, "failed to publish terminal effects for run {run_id}");
                }
            }
            LifecycleEffect::ApplyTerminalEffectsInline { run_id } => {
                if let Err(error) = apply_agent_run_terminal_effects(pool, seams, &run_id).await {
                    tracing::error!(%error, "failed to apply terminal effects for run {run_id}");
                }
            }
            // Unreachable: `plan_publish_effects` emits exactly these two.
            _ => {}
        }
    }
    Ok(true)
}

/// The dev-machine labels `_runner_location` reads
/// (`diagnostics.py:133-136`), off the lazy FK fetch of the full row. A
/// set-but-missing id raises, like Django's `DoesNotExist` → the
/// per-row guard.
async fn fetch_dev_machine_labels(
    pool: &PgPool,
    machine_id: &Uuid,
) -> Result<(String, String), SweepError> {
    let machine = orm::dev_machine::Entity::find_by_id(*machine_id)
        .one(&sea_orm_connection(pool))
        .await?
        .ok_or(SweepError::Db(sqlx::Error::RowNotFound))?;
    Ok((machine.label, machine.host_label))
}

/// `finalize_agent_run` (`agent_run_finalization.py:47-87`): lock the
/// non-terminal row, merge the done payload when carried, write the
/// values, insert the cloud-only terminal event. A lock miss commits
/// the empty transaction and logs the late-transition line
/// (`run_lifecycle.py:458-462`).
async fn run_finalize_transaction(
    pool: &PgPool,
    run_id: &Uuid,
    runner_id: &Uuid,
    values: &mut finalization::FinalizeValues,
) -> Result<(), SweepError> {
    let mut tx = pool.begin().await?;
    {
        let conn = TxConn::new(&mut tx);
        let locked =
            finalization::lock_run_for_finalize(&conn, *run_id, Some(*runner_id), None).await?;
        let Some(locked) = locked else {
            tx.commit().await?;
            tracing::info!(
                "run_lifecycle: ignoring late terminal transition for closed run {run_id}"
            );
            return Ok(());
        };
        let facts = map_finalize_locked(&locked)?;
        finalization::apply_done_payload_merge(
            values,
            facts.done_payload.as_ref().unwrap_or(&Value::Null),
        );
        let now = Utc::now();
        finalization::finalize_update(&conn, values, *run_id, now).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// `.delay(str(run_id))` for the terminal-effects task, as a queue row
/// (`agent_run_finalization.py:93-96`).
pub fn terminal_effects_job(run_id: &Uuid) -> NewJob {
    NewJob::new(
        TERMINAL_EFFECTS_TASK,
        json!([run_id.to_string()]),
        json!({}),
    )
}

// ---------------------------------------------------------------------------
// Terminal effects (`tasks.py:333-353` + `agent_run_finalization.py:105-199`)
// ---------------------------------------------------------------------------

/// `runner.apply_agent_run_terminal_effects` (`tasks.py:333-337`):
/// hooks once, then capacity at-least-once. Returns `false` when the
/// locked fetch finds no terminal row. Lock order is issue → run
/// (`:115-131`); the handoff completes after the hooks commit
/// (`:169-181`); capacity reads the row fresh (`:183`) and its
/// dispatch/drains propagate — a failure leaves the marker unset for
/// the reconciler.
pub async fn apply_agent_run_terminal_effects(
    pool: &PgPool,
    seams: &dyn RunnerRunsSeams,
    run_id: &Uuid,
) -> Result<bool, SweepError> {
    let mut tx = pool.begin().await?;
    let hooks = hooks_transaction(&mut tx, seams, run_id).await?;
    tx.commit().await?;
    let Some(hooks) = hooks else {
        return Ok(false);
    };
    // Post-commit, in source order: the pending-entry fire (a `.delay`
    // failure propagates — the hooks marker is already set, so the
    // retry never re-registers it), then the isolated handoff.
    if let Some(ticker_id) = hooks.pending_fire {
        enqueue(
            pool,
            &NewJob::new(FIRE_TICK_TASK, json!([ticker_id.to_string()]), json!({})),
        )
        .await?;
    }
    if let Some(state_move) = hooks.sample_state_move {
        // The sample's move to Done fires its `issue.save()` signals
        // once the hooks transaction has committed.
        match seams.issue_transition_hook() {
            Some(hook) => {
                opendash_services::runner_runs::sample::fire_state_move(hook.as_ref(), state_move)
                    .await
            }
            None => tracing::warn!("sample: no transition hook; run {run_id} moved without it"),
        }
    }
    if hooks.handoff_after_txn {
        if let Err(error) = seams.complete_project_move_handoff(*run_id).await {
            tracing::error!(%error, "failed to complete project-move handoff for run {run_id}");
        }
    }
    // The capacity re-read (`.get()` — a missing row raises).
    let db = sea_orm_connection(pool);
    let cap_row = finalization::select_run_for_capacity(&db, *run_id)
        .await?
        .ok_or(SweepError::Db(sqlx::Error::RowNotFound))?;
    let cap = map_capacity_facts(&cap_row)?;
    let facts = &hooks.facts;
    let capacity_outcome = finalization::plan_terminal_effects(&TerminalEffectsInputs {
        run_id: *run_id,
        status: facts.status,
        run_config: &facts.run_config,
        error: &facts.error,
        refusal_category: &facts.refusal_category,
        scheduler_binding: facts.binding.clone(),
        hooks_applied: facts.hooks_applied,
        capacity_released: cap.capacity_released,
        executor_kind: cap.executor_kind,
        runner_id: cap.runner_id,
        pod_id: cap.pod_id,
        workspace_id: cap.workspace_id,
        work_item_present: hooks.work_item_id.is_some(),
    });
    // `NotTerminal` is unreachable here: the status is the locked
    // row's, unchanged since the first plan. Skipping capacity is the
    // safe direction (the marker stays unset for the reconciler).
    let capacity = match capacity_outcome {
        finalization::TerminalEffectsOutcome::Applied(plan) => plan.capacity,
        finalization::TerminalEffectsOutcome::NotTerminal => None,
    };
    if let Some(plan) = capacity {
        run_capacity_plan(pool, seams, &plan).await?;
        finalization::update_capacity_marker(&db, *run_id, Utc::now()).await?;
    }
    Ok(true)
}

/// What the hooks transaction established, for the post-commit half.
struct HooksOutcome {
    facts: EffectsLocked,
    work_item_id: Option<Uuid>,
    pending_fire: Option<Uuid>,
    handoff_after_txn: bool,
    /// The sample's committed move to Done, fired after commit.
    sample_state_move: Option<opendash_services::runner_runs::sample::SampleStateMove>,
}

/// The hooks transaction body (`:115-168`): issue lock, run lock, the
/// hooks branch behind the marker. `None` when the run is not terminal
/// (the caller commits the empty transaction).
async fn hooks_transaction(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    seams: &dyn RunnerRunsSeams,
    run_id: &Uuid,
) -> Result<Option<HooksOutcome>, SweepError> {
    let (work_item_id, locked) = {
        let conn = TxConn::new(&mut *tx);
        let work_item_id: Option<Uuid> = finalization::select_run_work_item_id(&conn, *run_id)
            .await?
            .flatten();
        if let Some(work_item_id) = work_item_id {
            finalization::lock_issue(&conn, work_item_id).await?;
        }
        (
            work_item_id,
            finalization::lock_run_for_effects(&conn, *run_id).await?,
        )
    };
    let Some(locked) = locked else {
        return Ok(None);
    };
    let facts = map_effects_locked(&locked)?;
    // The composed plan, first with the locked-row facts. Only the
    // hooks branch is consumed: capacity is re-planned after commit
    // from the fresh re-read, with the same hooks inputs.
    let locked_cap = map_capacity_facts_locked(&locked)?;
    let hooks_outcome = finalization::plan_terminal_effects(&TerminalEffectsInputs {
        run_id: *run_id,
        status: facts.status,
        run_config: &facts.run_config,
        error: &facts.error,
        refusal_category: &facts.refusal_category,
        scheduler_binding: facts.binding.clone(),
        hooks_applied: facts.hooks_applied,
        capacity_released: locked_cap.capacity_released,
        executor_kind: locked_cap.executor_kind,
        runner_id: locked_cap.runner_id,
        pod_id: locked_cap.pod_id,
        workspace_id: locked_cap.workspace_id,
        work_item_present: work_item_id.is_some(),
    });
    let hooks_plan = match hooks_outcome {
        finalization::TerminalEffectsOutcome::Applied(plan) => plan,
        finalization::TerminalEffectsOutcome::NotTerminal => return Ok(None),
    };
    let mut pending_fire = None;
    let mut sample_state_move = None;
    if let Some(hooks) = &hooks_plan.hooks {
        run_hooks_phase(
            tx,
            seams,
            run_id,
            &work_item_id,
            facts.scheduler_binding_id.is_some(),
            hooks,
            &mut pending_fire,
        )
        .await?;
        if opendash_services::runner_runs::sample::is_sample_run(&facts.run_config) {
            sample_state_move = run_sample_hook_in_savepoint(tx, seams, run_id).await?;
        }
        finalization::update_hooks_marker(&TxConn::new(&mut *tx), *run_id, Utc::now()).await?;
    }
    Ok(Some(HooksOutcome {
        facts,
        work_item_id,
        pending_fire,
        handoff_after_txn: hooks_plan.handoff_after_txn,
        sample_state_move,
    }))
}

/// The hooks branch (`:134-167`): savepointed failure comment and
/// scheduler hook, inline orchestration (each isolated), and the
/// pending-entry ticker lookup (stashed for the post-commit fire).
async fn run_hooks_phase(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    seams: &dyn RunnerRunsSeams,
    run_id: &Uuid,
    work_item_id: &Option<Uuid>,
    has_binding: bool,
    hooks: &finalization::HooksPlan,
    pending_fire: &mut Option<Uuid>,
) -> Result<(), SweepError> {
    if hooks.failure_comment.is_some() {
        run_failure_comment_in_savepoint(tx, seams, run_id, hooks).await?;
    }
    if hooks.orchestration {
        match seams.disarm_on_terminal_signal(*run_id).await {
            Ok(true) => {
                let conn = TxConn::new(&mut *tx);
                if let Err(error) = crate::orchestration::clear_run_thread_id(&conn, *run_id).await
                {
                    tracing::error!(%error, "orchestration.error: fresh-session thread clear failed for run {run_id}");
                }
            }
            Ok(false) => {}
            Err(error) => {
                tracing::error!(%error, "orchestration.error: run-ended reconcile failed for run {run_id}");
            }
        }
        if let Err(error) = seams.apply_deferred_pause(*run_id).await {
            tracing::error!(%error, "orchestration.error: deferred-pause failed for run {run_id}");
        }
        match fire_pending_entry_lookup(tx, work_item_id).await {
            Ok(found) => *pending_fire = found,
            Err(error) => tracing::error!(
                %error,
                "orchestration.error: pending-entry fire failed for run {run_id}"
            ),
        }
    }
    // The savepoint opens iff the run names a binding
    // (`run.scheduler_binding_id`, `:157`) — even when the binding row
    // itself is gone, in which case the hook inside no-ops.
    if has_binding {
        run_scheduler_hook_in_savepoint(tx, run_id, hooks).await?;
    }
    Ok(())
}

/// The first-run sample hook (`apply_sample_result`, PDASHOSS01-395)
/// behind its own savepoint: a failure rolls back to the savepoint and
/// logs, like the source's `try/except` around the call.
async fn run_sample_hook_in_savepoint(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    seams: &dyn RunnerRunsSeams,
    run_id: &Uuid,
) -> Result<Option<opendash_services::runner_runs::sample::SampleStateMove>, SweepError> {
    let mut savepoint = tx.begin().await?;
    let applied = match seams.agent_system_user().await {
        Ok(agent_user_id) => opendash_services::runner_runs::sample::apply_sample_result(
            &mut savepoint,
            *run_id,
            opendash_services::runner_runs::sample::SampleActors {
                agent_user_id,
                created_by: None,
            },
        )
        .await
        .map_err(|error| error.to_string()),
        Err(error) => Err(error.to_string()),
    };
    match applied {
        Ok(state_move) => {
            savepoint.commit().await?;
            Ok(state_move)
        }
        Err(error) => {
            tracing::error!(%error, "sample: failed to apply the result of run {run_id}");
            savepoint.rollback().await?;
            Ok(None)
        }
    }
}

/// The failure comment (`:136-147` + `_post_failure_comment:341-399`)
/// behind a savepoint (an sqlx nested transaction): success releases,
/// failure rolls back to the savepoint (Django's `needs_rollback` path
/// — a caught-inside error never poisons the enclosing transaction)
/// and logs.
async fn run_failure_comment_in_savepoint(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    seams: &dyn RunnerRunsSeams,
    run_id: &Uuid,
    hooks: &finalization::HooksPlan,
) -> Result<(), SweepError> {
    let mut savepoint = tx.begin().await?;
    match post_failure_comment(&mut savepoint, seams, run_id, hooks).await {
        Ok(()) => {
            savepoint.commit().await?;
            Ok(())
        }
        Err(error) => {
            tracing::error!(%error, "run_lifecycle: failed to post failure comment for run {run_id}");
            savepoint.rollback().await?;
            Ok(())
        }
    }
}

/// Post the failure comment: re-read the run (a missing row or work
/// item means silence), the per-reason gate (a free-retry failure below
/// the backstop means silence, PDASHOSS01-183), the speaker dedupe check
/// (a hit means silence), then the comment + description inserts plus
/// the link-back, and — when the clock stopped — the clock-stopped
/// notifications behind their own savepoint.
async fn post_failure_comment(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    seams: &dyn RunnerRunsSeams,
    run_id: &Uuid,
    hooks: &finalization::HooksPlan,
) -> Result<(), SweepError> {
    let Some(plan) = hooks.failure_comment.as_ref() else {
        return Ok(());
    };
    let conn = TxConn::new(&mut *tx);
    let Some(reread) = lifecycle::failure_reread(&conn, *run_id).await? else {
        return Ok(());
    };
    if reread.work_item_id.is_none() {
        return Ok(());
    }
    let failure_reason = reread.failure_reason.clone();
    let runner_identity = reread.runner_identity();
    let ids = map_failure_comment_ids(&reread)?;
    // Route on the stored canonical reason (PDASHOSS01-183), predicting the
    // `RUN_ENDED` failure policy that follows on this transaction.
    let effect = failure_effects::failure_clock_effect(&conn, &reread, &plan.detail).await?;
    let clock_stopped = match lifecycle::failure_comment_gate(plan, &failure_reason, effect) {
        lifecycle::FailureCommentGate::Suppress => return Ok(()),
        lifecycle::FailureCommentGate::Post { clock_stopped } => clock_stopped,
    };
    let duplicate = lifecycle::comment_dedupe_exists(
        &conn,
        ids.issue_id,
        *run_id,
        lifecycle::CommentSpeaker::System,
    )
    .await?;
    if duplicate {
        return Ok(());
    }
    let rendered = plan.render_with_quota_resume(
        &failure_reason,
        clock_stopped,
        effect.quota_resume.as_ref(),
        runner_identity.as_ref(),
    );
    let comment = &rendered.comment;
    let actor_id = seams.agent_system_user().await.map_err(SweepError::Seam)?;
    // Domain executor twins, in Django order. Ambient user nulls:
    // workers carry no `crum` user. Four `now()` reads keep their
    // positions (comment pair, description pair); the description
    // stripped value binds verbatim (empty stays `""`, never NULL).
    let empty_json = json!({});
    let empty_list: Vec<String> = Vec::new();
    // The sweep names the issue and project explicitly; the handle proves
    // they belong together (NEWPIDASH-459) before the write.
    let scope = ScopedIssue::resolve(&conn, ids.issue_id, ids.project_id)
        .await
        .map_err(|error| error.into_db_err())?;
    let rows = comment_domain::CommentRows {
        id: Uuid::new_v4(),
        description_id: Uuid::new_v4(),
        created_at: Utc::now(),
        updated_at: Utc::now(),
        desc_created_at: Utc::now(),
        desc_updated_at: Utc::now(),
        issue: scope,
        actor_id: Some(actor_id),
        created_by: None,
        updated_by: None,
        deleted_at: None,
        html: &comment.comment_html,
        json: &empty_json,
        stripped: &comment.comment_stripped,
        desc_stripped: Some(&comment.description_stripped),
        access: "INTERNAL",
        speaker_type: comment.speaker.value(),
        speaker_label: &comment.speaker_label,
        speaker_agent_run_id: comment.speaker_agent_run_id,
        external_id: None,
        external_source: None,
        parent_id: None,
        attachments: &empty_list,
        labels: &empty_list,
        edited_at: None,
    };
    comment_domain::insert_comment_row(&conn, &rows).await?;
    comment_domain::insert_description_row(&conn, &rows).await?;
    comment_domain::link_comment_description(&conn, rows.id, rows.description_id).await?;
    if rendered.clock_stopped {
        // Isolated like the source's `try/except`: a notification failure
        // is logged and never drops the comment.
        let mut savepoint = tx.begin().await?;
        let notified = failure_effects::notify_clock_stopped(
            &TxConn::new(&mut savepoint),
            *run_id,
            ids.issue_id,
            &failure_reason,
            &rendered.label,
            &rendered.action,
        )
        .await;
        match notified {
            Ok(_) => {
                savepoint.commit().await?;
            }
            Err(error) => {
                tracing::error!(%error, "run_lifecycle: clock-stop notification failed for run {run_id}");
                savepoint.rollback().await?;
            }
        }
    }
    Ok(())
}

/// The ids the comment insert needs off the failure re-read row: the
/// joined issue's id and project (`select_related("work_item",
/// "work_item__project")`). The workspace comes from the scope handle;
/// the re-read still requires all three present.
struct FailureCommentIds {
    issue_id: Uuid,
    project_id: Uuid,
}

fn map_failure_comment_ids(
    row: &lifecycle::FailureRereadRow,
) -> Result<FailureCommentIds, SweepError> {
    let (Some(issue_id), Some(project_id), Some(_)) =
        (row.issue_id, row.issue_project_id, row.issue_workspace_id)
    else {
        return Err(SweepError::BadRow("comment issue row"));
    };
    Ok(FailureCommentIds {
        issue_id,
        project_id,
    })
}

/// The scheduler hook (`:157-165`) behind a savepoint, same
/// release/rollback-to mechanics as the comment hook.
async fn run_scheduler_hook_in_savepoint(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    run_id: &Uuid,
    hooks: &finalization::HooksPlan,
) -> Result<(), SweepError> {
    let mut savepoint = tx.begin().await?;
    match run_scheduler_hook_update(&mut savepoint, hooks).await {
        Ok(()) => {
            savepoint.commit().await?;
            Ok(())
        }
        Err(error) => {
            tracing::error!(%error, "scheduler.terminate_hook: failed for run {run_id}");
            savepoint.rollback().await?;
            Ok(())
        }
    }
}

/// The scheduler binding write. A zero-row update raises in Django
/// (`update_fields` save on a missing row) — the executor maps it to
/// the savepoint rollback the same way.
async fn run_scheduler_hook_update(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    hooks: &finalization::HooksPlan,
) -> Result<(), SweepError> {
    let Some(plan) = hooks.scheduler.as_ref() else {
        return Ok(());
    };
    match plan {
        SchedulerHookPlan::Noop => Ok(()),
        SchedulerHookPlan::ClearError { binding_id } => {
            update_scheduler_binding(tx, binding_id, "").await
        }
        SchedulerHookPlan::SetError {
            binding_id,
            message,
        } => update_scheduler_binding(tx, binding_id, message).await,
    }
}

async fn update_scheduler_binding(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    binding_id: &Uuid,
    message: &str,
) -> Result<(), SweepError> {
    let done = scheduler_hook::update_scheduler_binding(
        &TxConn::new(&mut *tx),
        *binding_id,
        message,
        Utc::now(),
    )
    .await?;
    if done == 0 {
        return Err(SweepError::BadRow("scheduler binding row"));
    }
    Ok(())
}

/// `_fire_pending_entry` (`run_lifecycle.py:141-154`): the pending
/// ticker for the run's work item, if any. The `.delay` itself fires
/// post-commit (see [`apply_agent_run_terminal_effects`]).
async fn fire_pending_entry_lookup(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    work_item_id: &Option<Uuid>,
) -> Result<Option<Uuid>, SweepError> {
    let Some(work_item_id) = work_item_id else {
        return Ok(None);
    };
    Ok(lifecycle::ticker_pending_entry(&TxConn::new(&mut *tx), *work_item_id).await?)
}

/// The capacity branch (`:184-198`): cloud runs dispatch waiting
/// work; local runs release a stale-busy runner, then drain runner
/// and/or pod. Unisolated — a failure
/// propagates and the marker write below never runs.
async fn run_capacity_plan(
    pool: &PgPool,
    seams: &dyn RunnerRunsSeams,
    plan: &finalization::CapacityPlan,
) -> Result<(), SweepError> {
    match plan {
        finalization::CapacityPlan::Local { runner_id, pod_id } => {
            if let Some(runner_id) = runner_id {
                // `release_runner_if_idle` (PDASHOSS01-231): free a
                // stale `busy` runner before the drains, or they can
                // never assign it.
                opendash_services::runner_sessions::live_drains::release_runner_if_idle(
                    &opendash_db::pool::sea_orm_connection(pool),
                    *runner_id,
                )
                .await?;
                seams
                    .drain_runner(*runner_id)
                    .await
                    .map_err(SweepError::Seam)?;
            }
            if let Some(pod_id) = pod_id {
                seams.drain_pod(*pod_id).await.map_err(SweepError::Seam)?;
            }
            Ok(())
        }
    }
}

/// `runner.reconcile_agent_run_terminal_effects` (`tasks.py:340-353`):
/// `.delay` the single apply for every terminal run missing a
/// marker, oldest `ended_at` first, capped at 100. Returns the batch
/// size.
pub async fn reconcile_agent_run_terminal_effects(pool: &PgPool) -> Result<u64, SweepError> {
    let ids: Vec<Uuid> = reconcile_terminal_candidate_select()
        .all(&sea_orm_connection(pool))
        .await?;
    for run_id in &ids {
        enqueue(pool, &terminal_effects_job(run_id)).await?;
    }
    Ok(ids.len() as u64)
}

// ---------------------------------------------------------------------------
// Registry handlers
// ---------------------------------------------------------------------------

/// `apply_agent_run_terminal_effects(run_id)`: the first positional
/// arg as a run id. A malformed arg parks the job (`Verdict::Fail`)
/// — the `fire_tick` precedent for poison args.
pub fn parse_apply_arg(job: &JobRow) -> Result<Uuid, String> {
    job.args
        .as_array()
        .and_then(|args| args.first())
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{TERMINAL_EFFECTS_TASK}: expected args[0] to be a run id string"))
        .and_then(|raw| {
            Uuid::parse_str(raw)
                .map_err(|_| format!("{TERMINAL_EFFECTS_TASK}: invalid run id {raw:?}"))
        })
}

/// Register the six L6b handlers. Beat still fires these names on the
/// Django plane; the handlers run when the names route here.
pub fn register_runner_runs_tasks(
    registry: &mut Registry,
    pool: PgPool,
    seams: Arc<dyn RunnerRunsSeams>,
) {
    for task in [
        SWEEP_RUN_MESSAGE_DEDUPE_TASK,
        SWEEP_CHAT_MESSAGE_DEDUPE_TASK,
    ] {
        let pool = pool.clone();
        registry.register(
            task,
            Arc::new(move |_job: JobRow| {
                let pool = pool.clone();
                let fut: Pin<Box<dyn Future<Output = Result<Verdict, HandlerError>> + Send>> =
                    Box::pin(async move {
                        let now = Utc::now();
                        let ttl = dedupe_ttl_secs();
                        if task == SWEEP_RUN_MESSAGE_DEDUPE_TASK {
                            sweep_run_message_dedupe(&pool, &now, ttl)
                                .await
                                .map_err(|error| error.to_string())?;
                        } else {
                            sweep_chat_message_dedupe(&pool, &now, ttl)
                                .await
                                .map_err(|error| error.to_string())?;
                        }
                        Ok(Verdict::Ack)
                    });
                fut
            }),
        );
    }
    {
        let pool = pool.clone();
        let seams = seams.clone();
        registry.register(
            SWEEP_AGENT_CHAT_STATE_TASK,
            Arc::new(move |_job: JobRow| {
                let pool = pool.clone();
                let seams = seams.clone();
                let fut: Pin<Box<dyn Future<Output = Result<Verdict, HandlerError>> + Send>> =
                    Box::pin(async move {
                        sweep_agent_chat_state(&pool, seams.as_ref(), &Utc::now())
                            .await
                            .map_err(|error| error.to_string())?;
                        Ok(Verdict::Ack)
                    });
                fut
            }),
        );
    }
    {
        let pool = pool.clone();
        let seams = seams.clone();
        registry.register(
            RECONCILE_STALLED_RUNS_TASK,
            Arc::new(move |_job: JobRow| {
                let pool = pool.clone();
                let seams = seams.clone();
                let fut: Pin<Box<dyn Future<Output = Result<Verdict, HandlerError>> + Send>> =
                    Box::pin(async move {
                        reconcile_stalled_runs(
                            &pool,
                            seams.as_ref(),
                            &Utc::now(),
                            stall_threshold_secs(),
                            observability_stale_secs(),
                        )
                        .await
                        .map_err(|error| error.to_string())?;
                        Ok(Verdict::Ack)
                    });
                fut
            }),
        );
    }
    {
        let pool = pool.clone();
        let seams = seams.clone();
        registry.register(
            TERMINAL_EFFECTS_TASK,
            Arc::new(move |job: JobRow| {
                let pool = pool.clone();
                let seams = seams.clone();
                let fut: Pin<Box<dyn Future<Output = Result<Verdict, HandlerError>> + Send>> =
                    Box::pin(async move {
                        let run_id = match parse_apply_arg(&job) {
                            Ok(run_id) => run_id,
                            Err(error) => return Ok(Verdict::Fail { error }),
                        };
                        apply_agent_run_terminal_effects(&pool, seams.as_ref(), &run_id)
                            .await
                            .map_err(|error| error.to_string())?;
                        Ok(Verdict::Ack)
                    });
                fut
            }),
        );
    }
    {
        let pool = pool.clone();
        registry.register(
            RECONCILE_TERMINAL_EFFECTS_TASK,
            Arc::new(move |_job: JobRow| {
                let pool = pool.clone();
                let fut: Pin<Box<dyn Future<Output = Result<Verdict, HandlerError>> + Send>> =
                    Box::pin(async move {
                        reconcile_agent_run_terminal_effects(&pool)
                            .await
                            .map_err(|error| error.to_string())?;
                        Ok(Verdict::Ack)
                    });
                fut
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use opendash_types::runner_runs::{enrich_run_error, RUN_MESSAGE_DEDUPE_TTL_SECS_DEFAULT};
    use serde_json::json;

    static FIXTURE: &str =
        include_str!("../../../../fixtures/runner_runs/fx-run-07-tasks.golden.json");

    fn fixture() -> Value {
        serde_json::from_str(FIXTURE).expect("fixture parses")
    }

    fn utc(year: i32, month: u32, day: u32, hour: u32, min: u32, sec: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(year, month, day, hour, min, sec)
            .single()
            .expect("valid timestamp")
    }

    // ------------------------------------------------------------------
    // Task names + settings
    // ------------------------------------------------------------------

    #[test]
    fn task_names_match_celery_names() {
        assert_eq!(
            SWEEP_RUN_MESSAGE_DEDUPE_TASK,
            "runner.sweep_run_message_dedupe"
        );
        assert_eq!(
            SWEEP_CHAT_MESSAGE_DEDUPE_TASK,
            "runner.sweep_chat_message_dedupe"
        );
        assert_eq!(SWEEP_AGENT_CHAT_STATE_TASK, "runner.sweep_agent_chat_state");
        assert_eq!(RECONCILE_STALLED_RUNS_TASK, "runner.reconcile_stalled_runs");
        assert_eq!(
            TERMINAL_EFFECTS_TASK,
            "runner.apply_agent_run_terminal_effects"
        );
        assert_eq!(
            RECONCILE_TERMINAL_EFFECTS_TASK,
            "runner.reconcile_agent_run_terminal_effects"
        );
    }

    #[test]
    fn setting_defaults_match_fixture() {
        let fx = fixture();
        let settings = fx.get("settings").expect("settings section");
        assert_eq!(
            settings
                .get("RUN_MESSAGE_DEDUPE_TTL_SECS")
                .and_then(Value::as_i64),
            Some(RUN_MESSAGE_DEDUPE_TTL_SECS_DEFAULT)
        );
        assert_eq!(
            settings
                .get("RUNNER_AGENT_STALL_THRESHOLD_SECS")
                .and_then(Value::as_i64),
            Some(STALL_THRESHOLD_SECS_DEFAULT)
        );
        assert_eq!(
            settings
                .get("RUNNER_AGENT_OBSERVABILITY_STALE_SECS")
                .and_then(Value::as_i64),
            Some(OBSERVABILITY_STALE_SECS_DEFAULT)
        );
        assert_eq!(RUN_MESSAGE_DEDUPE_TTL_SECS_DEFAULT, 604800);
        assert_eq!(STALL_THRESHOLD_SECS_DEFAULT, 360);
        assert_eq!(OBSERVABILITY_STALE_SECS_DEFAULT, 90);
    }

    #[test]
    fn setting_parse_defaults_and_passes_through() {
        assert_eq!(parse_setting_secs(None, 360), 360);
        assert_eq!(parse_setting_secs(Some("45"), 360), 45);
        // Garbage falls back (F-09 `env_secs` precedent); 0/negative
        // pass through like `int()`.
        assert_eq!(parse_setting_secs(Some("bogus"), 360), 360);
        assert_eq!(parse_setting_secs(Some(""), 360), 360);
        assert_eq!(parse_setting_secs(Some("0"), 360), 0);
        assert_eq!(parse_setting_secs(Some("-5"), 360), -5);
        assert_eq!(parse_dedupe_ttl(None), 604800);
        assert_eq!(parse_dedupe_ttl(Some("60")), 60);
        assert_eq!(parse_dedupe_ttl(Some("bogus")), 604800);
    }

    #[test]
    fn cutoffs_match_task_arithmetic() {
        let now = utc(2026, 10, 2, 22, 54, 9);
        assert_eq!(
            dedupe_cutoff(now, 604800),
            now - chrono::Duration::seconds(604800)
        );
        let (cutoff, snapshot) = stall_cutoffs(now, 360, 90);
        assert_eq!(cutoff, now - chrono::Duration::seconds(360));
        assert_eq!(snapshot, now - chrono::Duration::seconds(90));
        assert_eq!(
            stall_error_detail(360),
            "agent stalled: no events for >360s"
        );
        // NEWPIDASH-262: assigned-never-started cutoff and detail.
        assert_eq!(
            assigned_never_started_cutoff(now),
            now - chrono::Duration::seconds(ASSIGNED_NEVER_STARTED_SECS)
        );
        assert_eq!(ASSIGNED_NEVER_STARTED_SECS, 180);
        assert_eq!(
            assigned_never_started_detail(180),
            "assigned run never started: runner never polled within >180s"
        );
        // NEWPIDASH-251: pre-start unconfirmed cutoffs and detail.
        assert_eq!(
            pre_start_worktree_cutoff(now),
            now - chrono::Duration::seconds(ASSIGNED_NEVER_STARTED_SECS)
        );
        assert_eq!(
            pre_start_running_cutoff(now, 360),
            now - chrono::Duration::seconds(360)
        );
        assert_eq!(
            pre_start_unconfirmed_detail("waiting_for_worktree", 180),
            "runner never confirmed this run (status=waiting_for_worktree, no runner report >180s); released after 3 minutes"
        );
        assert_eq!(
            pre_start_unconfirmed_detail("running", 360),
            "runner never confirmed this run (status=running, no runner report >360s); released after 6 minutes"
        );
    }

    #[test]
    fn assigned_never_started_select_shape() {
        // NEWPIDASH-262: status assigned, started_at NULL, assigned_at < cutoff.
        let cutoff = utc(2026, 11, 14, 12, 0, 0);
        let sql = pg_selector(assigned_never_started_select(cutoff));
        for part in [
            "\"agent_run\".\"status\" = 'assigned'",
            "\"agent_run\".\"started_at\" IS NULL",
            "\"agent_run\".\"assigned_at\" < '2026-11-14 12:00:00.000000 +00:00'",
            "\"agent_run\".\"runner_id\" IS NOT NULL",
        ] {
            assert!(sql.contains(part), "{part} missing: {sql}");
        }
        assert!(
            sql.contains(" ORDER BY \"agent_run\".\"assigned_at\" ASC"),
            "{sql}"
        );
    }

    #[test]
    fn assigned_never_started_reaps_timestamp_less_capacity_wait() {
        // NEWPIDASH-399: both reap arms (assigned-never-started and
        // pre-start-unconfirmed) gate on this wrapper. A waiting report
        // with a matching token but no `reported_at` is not fresh, so a
        // past-cutoff run carrying one is reclaimed like a run with a
        // stale report; only a fresh timestamped report protects it.
        let now = utc(2026, 11, 14, 12, 0, 0);
        let tok = Uuid::parse_str("123e4567-e89b-12d3-a456-426614174000").unwrap();
        let tok_str = tok.to_string();
        let no_time = json!({
            "phase": "waiting_for_capacity",
            "assignment_token": tok_str,
        });
        assert!(!is_fresh_capacity_wait(&no_time, Some(tok), now));
        let stale = json!({
            "phase": "waiting_for_capacity",
            "assignment_token": tok_str,
            "reported_at": "2026-11-14T11:50:00+00:00",
        });
        assert!(!is_fresh_capacity_wait(&stale, Some(tok), now));
        let fresh = json!({
            "phase": "waiting_for_capacity",
            "assignment_token": tok_str,
            "reported_at": "2026-11-14T11:59:30+00:00",
        });
        assert!(is_fresh_capacity_wait(&fresh, Some(tok), now));
    }

    #[test]
    fn pre_start_unconfirmed_select_shape() {
        // NEWPIDASH-251: never-observed, runner-bound, per-status bound.
        let worktree = utc(2026, 11, 14, 12, 0, 0);
        let running = utc(2026, 11, 14, 11, 54, 0);
        let sql = pg_selector(pre_start_unconfirmed_select(worktree, running));
        for part in [
            "\"agent_run\".\"runner_id\" IS NOT NULL",
            "NOT EXISTS",
            "\"runner_live_state\".\"observed_run_id\" = \"agent_run\".\"id\"",
            "\"agent_run\".\"status\" = 'waiting_for_worktree'",
            "\"agent_run\".\"assigned_at\" < '2026-11-14 12:00:00.000000 +00:00'",
            "\"agent_run\".\"status\" = 'running'",
            "\"agent_run\".\"started_at\" < '2026-11-14 11:54:00.000000 +00:00'",
        ] {
            assert!(sql.contains(part), "{part} missing: {sql}");
        }
        // Queued must never be reaped by this arm.
        assert!(!sql.contains("'queued'"), "{sql}");
        assert!(
            sql.contains(" ORDER BY \"agent_run\".\"created_at\" ASC"),
            "{sql}"
        );
    }

    #[test]
    fn stall_detail_never_enriches() {
        // The fixed stall text carries no auth signal, so the
        // `RunnerInfo` gate in the reap stays closed and enrichment is
        // the identity — verified here so the gate is pinned, not
        // assumed.
        for threshold in [0, 30, 360, 86400] {
            let detail = stall_error_detail(threshold);
            assert!(
                !matches!(
                    classify_run_error(Some(&detail)),
                    Some(diagnostic)
                        if diagnostic.kind == RunErrorKind::AgentAuthentication
                ),
                "stall detail must not classify as auth: {detail}"
            );
            assert_eq!(enrich_run_error(Some(&detail), None, None), detail);
        }
    }

    // ------------------------------------------------------------------
    // Statement shapes
    // ------------------------------------------------------------------

    fn pg_selector<S: sea_orm::SelectorTrait>(selector: sea_orm::Selector<S>) -> String {
        selector
            .into_statement(sea_orm::DbBackend::Postgres)
            .to_string()
    }

    #[test]
    fn dedupe_deletes_match_fast_delete_shape() {
        let cutoff = utc(2026, 1, 2, 3, 4, 5);
        assert_eq!(
            sea_orm::QueryTrait::build(
                &run_dedupe_delete_statement(cutoff),
                sea_orm::DbBackend::Postgres
            )
            .to_string(),
            "DELETE FROM \"run_message_dedupe\" WHERE \"run_message_dedupe\".\"created_at\" < \
             '2026-01-02 03:04:05.000000 +00:00'"
        );
        assert_eq!(
            sea_orm::QueryTrait::build(
                &chat_dedupe_delete_statement(cutoff),
                sea_orm::DbBackend::Postgres
            )
            .to_string(),
            "DELETE FROM \"chat_message_dedupe\" WHERE \"chat_message_dedupe\".\"created_at\" < \
             '2026-01-02 03:04:05.000000 +00:00'"
        );
        // The shared TTL key both sweeps read.
        assert_eq!(
            fixture()["dedupe_rule"],
            json!(
                "created_at < now-604800s deleted; both sweeps share RUN_MESSAGE_DEDUPE_TTL_SECS"
            )
        );
    }

    #[test]
    fn stall_candidate_statement_shape() {
        let sql = pg_selector(stalled_candidate_select(
            utc(2026, 10, 2, 22, 48, 9),
            utc(2026, 10, 2, 22, 52, 39),
        ));
        // Projection: the run id plus the runner enrichment columns, each
        // under its own alias.
        assert!(
            sql.starts_with(
                "SELECT \"agent_run\".\"id\" AS \"run_id\", \"runner\".\"id\" AS \"runner_id\", \
             \"runner\".\"name\" AS \"runner_name\", \"runner\".\"host_label\" AS \
             \"runner_host_label\", \"runner\".\"capabilities\" AS \"runner_capabilities\", \
             \"runner\".\"dev_machine_id\" AS \"runner_dev_machine_id\" FROM \"agent_run\" \
             INNER JOIN \"runner\" ON \"agent_run\".\"runner_id\" = \"runner\".\"id\" \
             INNER JOIN \"runner_live_state\" ON \"runner\".\"id\" = \
             \"runner_live_state\".\"runner_id\" WHERE "
            ),
            "{sql}"
        );
        // The Q-sorted conjunct order: statuses, silence, observed,
        // freshness, the approvals OR, the watchdog scope.
        let parts = [
            "\"agent_run\".\"status\" IN ('assigned', 'running')",
            "\"runner_live_state\".\"last_event_at\" < '2026-10-02 22:48:09.000000 +00:00'",
            "\"runner_live_state\".\"observed_run_id\" = \"agent_run\".\"id\"",
            "\"runner_live_state\".\"updated_at\" >= '2026-10-02 22:52:39.000000 +00:00'",
            "(\"runner_live_state\".\"approvals_pending\" = 0 OR \
             \"runner_live_state\".\"approvals_pending\" IS NULL)",
            "\"runner_live_state\".\"agent_health\" IS NULL",
        ];
        let mut last = 0;
        for part in parts {
            let at = sql
                .find(part)
                .unwrap_or_else(|| panic!("{part} missing: {sql}"));
            assert!(at > last, "{part} out of order: {sql}");
            last = at;
        }
        assert!(
            sql.ends_with("ORDER BY \"agent_run\".\"created_at\" DESC"),
            "{sql}"
        );
        // The fixture's recorded statement joins the same two tables
        // and carries the same conjuncts.
        let recorded = fixture()["reconcile_stalled_runs"]["candidate_sql"][0]
            .as_str()
            .expect("candidate_sql[0]")
            .to_owned();
        assert!(recorded.contains(
            "INNER JOIN \"runner\" ON (\"agent_run\".\"runner_id\" = \"runner\".\"id\") \
             INNER JOIN \"runner_live_state\" ON (\"runner\".\"id\" = \
             \"runner_live_state\".\"runner_id\")"
        ));
        assert!(recorded.contains("\"runner_live_state\".\"agent_health\" IS NULL"));
    }

    #[test]
    fn stall_candidate_fixture_parity_includes_pod_dispatch() {
        let recorded = fixture()["reconcile_stalled_runs"]["candidate_sql"][0]
            .as_str()
            .expect("candidate_sql[0]")
            .to_owned();
        let select_list = recorded
            .strip_prefix("SELECT ")
            .and_then(|rest| rest.split_once(" FROM "))
            .map(|(list, _)| list)
            .expect("SELECT list");
        let entries: Vec<&str> = select_list.split(", ").collect();
        let mut agent_entries: Vec<&str> = entries
            .iter()
            .filter(|e| e.starts_with("\"agent_run\""))
            .copied()
            .collect();
        // NEWPIDASH-241 T1: three native-owned columns appended beyond the Django baseline.
        agent_entries.extend([
            "\"agent_run\".\"assignment_token\"",
            "\"agent_run\".\"assignment_protocol\"",
            "\"agent_run\".\"capacity_wait\"",
        ]);
        let runner_entries: Vec<&str> = entries
            .iter()
            .filter(|e| e.starts_with("\"runner\""))
            .copied()
            .collect();
        // NEWPIDASH-241 T1: 42 Django-baseline columns + 3 native-owned columns.
        assert_eq!(agent_entries.len(), 45, "agent_run columns");
        assert_eq!(
            runner_entries.len(),
            32,
            "runner columns — pod_dispatch must be present"
        );
        let provisioning = runner_entries
            .iter()
            .position(|e| *e == "\"runner\".\"provisioning\"")
            .expect("provisioning");
        let pod_dispatch = runner_entries
            .iter()
            .position(|e| *e == "\"runner\".\"pod_dispatch\"")
            .expect("pod_dispatch must be in fixture");
        let visibility = runner_entries
            .iter()
            .position(|e| *e == "\"runner\".\"visibility\"")
            .expect("visibility");
        assert!(
            provisioning < pod_dispatch && pod_dispatch < visibility,
            "pod_dispatch between provisioning and visibility (Django field order #2903)"
        );
        let expected_runner: Vec<String> = opendash_db::runner_enroll::columns::runner::COLUMNS
            .iter()
            .map(|c| format!("\"runner\".\"{c}\""))
            .collect();
        assert_eq!(
            runner_entries, expected_runner,
            "runner column order must match Django field order"
        );
        let expected_agent: Vec<String> = opendash_db::runner_runs::agent_run::COLUMNS
            .iter()
            .map(|c| format!("\"agent_run\".\"{c}\""))
            .collect();
        assert_eq!(
            agent_entries, expected_agent,
            "agent_run column order must match Django field order"
        );
    }

    #[test]
    fn reconcile_candidate_statement_shape() {
        let sql = pg_selector(reconcile_terminal_candidate_select());
        assert!(sql.starts_with(
            "SELECT \"agent_run\".\"id\" FROM \"agent_run\" WHERE \"agent_run\".\"status\" IN ("
        ), "{sql}");
        for status in TERMINAL_RUN_STATUSES {
            assert!(sql.contains(&format!("'{}'", status.value())), "{sql}");
        }
        assert!(
            sql.ends_with(
                ") AND (\"agent_run\".\"terminal_hooks_applied_at\" IS NULL OR \
             \"agent_run\".\"terminal_capacity_released_at\" IS NULL) \
             ORDER BY \"agent_run\".\"ended_at\" ASC LIMIT 100"
            ),
            "{sql}"
        );
        // Django iterates a `set` for the `IN` list, so the recorded
        // order varies per process; the surrounding statement is the
        // same once the list is masked.
        let recorded = fixture()["reconcile_terminal_effects"]["sql"][0]
            .as_str()
            .expect("reconcile sql")
            .to_owned();
        assert!(recorded.ends_with(
            "AND (\"agent_run\".\"terminal_hooks_applied_at\" IS NULL OR \
             \"agent_run\".\"terminal_capacity_released_at\" IS NULL)) \
             ORDER BY \"agent_run\".\"ended_at\" ASC LIMIT 100"
        ));
    }

    #[test]
    fn failure_comment_ids_need_the_whole_issue_row() {
        let full = lifecycle::FailureRereadRow {
            work_item_id: Some(Uuid::nil()),
            issue_id: Some(Uuid::nil()),
            issue_project_id: Some(Uuid::nil()),
            issue_workspace_id: Some(Uuid::nil()),
            failure_reason: String::new(),
            phase_kind: String::new(),
            issue_state_id: None,
            runner_name: None,
            runner_host_label: None,
            machine_label: None,
            machine_host_label: None,
        };
        assert!(map_failure_comment_ids(&full).is_ok());
        let dangling = lifecycle::FailureRereadRow {
            issue_id: None,
            ..full
        };
        assert!(matches!(
            map_failure_comment_ids(&dangling),
            Err(SweepError::BadRow("comment issue row"))
        ));
    }

    // ------------------------------------------------------------------
    // Fan-out shape + arg parsing
    // ------------------------------------------------------------------

    #[test]
    fn terminal_effects_job_matches_delay_shape() {
        let run_id = Uuid::parse_str("12345678-1234-5678-1234-567812345678").expect("uuid");
        let job = terminal_effects_job(&run_id);
        assert_eq!(job.task, TERMINAL_EFFECTS_TASK);
        assert_eq!(job.args, json!(["12345678-1234-5678-1234-567812345678"]));
        assert_eq!(job.kwargs, json!({}));
    }

    fn job_with_args(args: Value) -> JobRow {
        JobRow {
            id: 1,
            celery_id: "task-id-1".to_owned(),
            task: TERMINAL_EFFECTS_TASK.to_owned(),
            args,
            kwargs: json!({}),
            queue: "celery".to_owned(),
            status: "running".to_owned(),
            attempts: 0,
            max_retries: 3,
            visible_at: Utc::now(),
            claimed_at: None,
            claimed_by: None,
            created_at: Utc::now(),
            last_error: None,
        }
    }

    #[test]
    fn parse_apply_arg_accepts_uuid_shapes() {
        let hyphenated = "12345678-1234-5678-1234-567812345678";
        assert_eq!(
            parse_apply_arg(&job_with_args(json!([hyphenated]))).expect("hyphenated"),
            Uuid::parse_str(hyphenated).expect("uuid")
        );
        assert!(
            parse_apply_arg(&job_with_args(json!(["12345678123456781234567812345678"]))).is_ok()
        );
        assert!(parse_apply_arg(&job_with_args(json!([]))).is_err());
        assert!(parse_apply_arg(&job_with_args(json!([42]))).is_err());
        assert!(parse_apply_arg(&job_with_args(json!(["not-a-uuid"]))).is_err());
        assert!(parse_apply_arg(&job_with_args(json!({}))).is_err());
    }

    // ------------------------------------------------------------------
    // Registration + fixture replay
    // ------------------------------------------------------------------

    struct NoopSeams;

    impl RunnerRunsSeams for NoopSeams {
        fn drain_runner(
            &self,
            _runner_id: Uuid,
        ) -> Pin<Box<dyn Future<Output = Result<(), SeamError>> + Send + '_>> {
            Box::pin(async move { Ok(()) })
        }
        fn drain_pod(
            &self,
            _pod_id: Uuid,
        ) -> Pin<Box<dyn Future<Output = Result<(), SeamError>> + Send + '_>> {
            Box::pin(async move { Ok(()) })
        }
        fn complete_project_move_handoff(
            &self,
            _run_id: Uuid,
        ) -> Pin<Box<dyn Future<Output = Result<(), SeamError>> + Send + '_>> {
            Box::pin(async move { Ok(()) })
        }
        fn disarm_on_terminal_signal(
            &self,
            _run_id: Uuid,
        ) -> Pin<Box<dyn Future<Output = Result<bool, SeamError>> + Send + '_>> {
            Box::pin(async move { Ok(false) })
        }
        fn apply_deferred_pause(
            &self,
            _run_id: Uuid,
        ) -> Pin<Box<dyn Future<Output = Result<(), SeamError>> + Send + '_>> {
            Box::pin(async move { Ok(()) })
        }
        fn agent_system_user(
            &self,
        ) -> Pin<Box<dyn Future<Output = Result<Uuid, SeamError>> + Send + '_>> {
            Box::pin(async move { Ok(Uuid::nil()) })
        }
        fn publish_chat_event(
            &self,
            _channel: String,
            _payload: String,
        ) -> Pin<Box<dyn Future<Output = Result<(), SeamError>> + Send + '_>> {
            Box::pin(async move { Ok(()) })
        }
        fn issue_transition_hook(
            &self,
        ) -> Option<std::sync::Arc<dyn opendash_services::domain::transition::IssueTransitionHook>>
        {
            None
        }
    }

    // Tokio: `PgPool::connect_lazy` spawns pool maintenance, so it
    // needs a runtime context even though it never connects.
    #[tokio::test]
    async fn registration_owns_all_six_names() {
        let pool =
            PgPool::connect_lazy("postgres://localhost/pidash_jobs_test").expect("lazy pool");
        let mut registry = Registry::new();
        register_runner_runs_tasks(&mut registry, pool, Arc::new(NoopSeams));
        for task in [
            SWEEP_RUN_MESSAGE_DEDUPE_TASK,
            SWEEP_CHAT_MESSAGE_DEDUPE_TASK,
            SWEEP_AGENT_CHAT_STATE_TASK,
            RECONCILE_STALLED_RUNS_TASK,
            TERMINAL_EFFECTS_TASK,
            RECONCILE_TERMINAL_EFFECTS_TASK,
        ] {
            assert!(registry.owns(task), "owns {task}");
            assert!(registry.get(task).is_some(), "handler for {task}");
        }
        assert!(!registry.owns("runner.sweep_old_streams"));
    }

    #[test]
    fn fixture_rows_pin_sweep_contracts() {
        let fx = fixture();
        // Dedupe: one old row gone per table, new rows kept.
        let dedupe = &fx["dedupe_sweeps"];
        assert_eq!(dedupe["run_returned"], json!(1));
        assert_eq!(dedupe["chat_returned"], json!(1));
        assert!(dedupe["run_old_gone"].as_bool().expect("bool"));
        assert!(dedupe["run_new_kept"].as_bool().expect("bool"));
        assert!(dedupe["chat_old_gone"].as_bool().expect("bool"));
        assert!(dedupe["chat_new_kept"].as_bool().expect("bool"));
        // Chat sweep: both service calls fire.
        assert_eq!(fx["sweep_agent_chat_state"]["calls"], json!([true, true]));
        // Stall: the reap set, the NULL exclusion, the poison survivor.
        let rows = &fx["reconcile_stalled_runs"]["rows"];
        for key in ["reap", "approvals_zero", "assigned"] {
            assert_eq!(rows[key]["status"], json!("failed"), "{key} reaped");
        }
        for key in [
            "observed_mismatch",
            "snapshot_stale",
            "event_fresh",
            "event_null",
            "approvals_pending",
            "poison",
        ] {
            assert_eq!(rows[key]["status"], json!("running"), "{key} survives");
        }
        assert_eq!(rows["event_null"]["error"], json!(""));
        assert_eq!(
            rows["awaiting_approval"]["status"],
            json!("awaiting_approval")
        );
        assert_eq!(fx["reconcile_stalled_runs"]["returned"], json!(3));
        // Terminal fan-out: full batch of 100.
        assert_eq!(fx["reconcile_terminal_effects"]["returned"], json!(100));
        assert_eq!(
            fx["reconcile_terminal_effects"]["delayed_count"],
            json!(100)
        );
        // Beat: the four scheduled names stay Django-owned; the apply
        // task is `.delay`-only.
        let beat = fx["beat_runner_entries"].as_object().expect("beat map");
        for task in [
            "runner.reconcile_stalled_runs",
            "runner.sweep_agent_chat_state",
            "runner.sweep_chat_message_dedupe",
            "runner.reconcile_agent_run_terminal_effects",
        ] {
            assert!(
                beat.values()
                    .any(|entry| entry.get("task").and_then(Value::as_str) == Some(task)),
                "beat still owns {task}"
            );
        }
        let unscheduled = fx["beat_not_scheduled"].as_array().expect("unscheduled");
        assert!(unscheduled
            .iter()
            .any(|name| name == "runner.apply_agent_run_terminal_effects (.delay only)"));
    }

    // ------------------------------------------------------------------
    // Live scenario runner (Django cross-check, ignored without a DB)
    // ------------------------------------------------------------------

    /// Recording seams for the live cross-check: every call is logged
    /// with raw ids; the runner resolves them to stable keys (run
    /// prompts, runner names) before writing the calls file.
    struct RecordingSeams {
        calls: std::sync::Mutex<Vec<Value>>,
        fail_actor: bool,
    }

    impl RecordingSeams {
        fn record(&self, value: Value) {
            self.calls.lock().expect("seam log").push(value);
        }
    }

    impl RunnerRunsSeams for RecordingSeams {
        fn drain_runner(
            &self,
            runner_id: Uuid,
        ) -> Pin<Box<dyn Future<Output = Result<(), SeamError>> + Send + '_>> {
            self.record(json!({"fn": "drain_runner", "args": [runner_id.to_string()]}));
            Box::pin(async move { Ok(()) })
        }
        fn drain_pod(
            &self,
            pod_id: Uuid,
        ) -> Pin<Box<dyn Future<Output = Result<(), SeamError>> + Send + '_>> {
            self.record(json!({"fn": "drain_pod", "args": [pod_id.to_string()]}));
            Box::pin(async move { Ok(()) })
        }
        fn complete_project_move_handoff(
            &self,
            run_id: Uuid,
        ) -> Pin<Box<dyn Future<Output = Result<(), SeamError>> + Send + '_>> {
            self.record(json!({"fn": "handoff", "args": [run_id.to_string()]}));
            Box::pin(async move { Ok(()) })
        }
        fn disarm_on_terminal_signal(
            &self,
            run_id: Uuid,
        ) -> Pin<Box<dyn Future<Output = Result<bool, SeamError>> + Send + '_>> {
            self.record(json!({"fn": "disarm", "args": [run_id.to_string()]}));
            Box::pin(async move { Ok(false) })
        }
        fn apply_deferred_pause(
            &self,
            run_id: Uuid,
        ) -> Pin<Box<dyn Future<Output = Result<(), SeamError>> + Send + '_>> {
            self.record(json!({"fn": "deferred_pause", "args": [run_id.to_string()]}));
            Box::pin(async move { Ok(()) })
        }
        fn agent_system_user(
            &self,
        ) -> Pin<Box<dyn Future<Output = Result<Uuid, SeamError>> + Send + '_>> {
            // The failure-comment actor: a fixed probe id keeps the
            // dump joinable (the Django side resolves its own user;
            // the diff compares modulo actor PK).
            let fail = self.fail_actor;
            Box::pin(async move {
                if fail {
                    Err("c2 poison".to_owned())
                } else {
                    Ok(Uuid::parse_str("00000000-0000-0000-0000-000000540000").expect("probe"))
                }
            })
        }
        fn publish_chat_event(
            &self,
            channel: String,
            payload: String,
        ) -> Pin<Box<dyn Future<Output = Result<(), SeamError>> + Send + '_>> {
            self.record(json!({"publish": channel, "payload": payload}));
            Box::pin(async move { Ok(()) })
        }
        fn issue_transition_hook(
            &self,
        ) -> Option<std::sync::Arc<dyn opendash_services::domain::transition::IssueTransitionHook>>
        {
            None
        }
    }

    /// Live cross-check runner, one scenario per invocation:
    ///
    /// ```sh
    /// export DATABASE_URL=postgres://localhost:5432/<seeded-scratch>
    /// export V540_SCENARIO=c V540_CALLS=/tmp/verify540_rs_calls_c.json
    /// cargo test -p pidash-jobs runner_runs::sweeps_chat::tests::live_run_scenario -- --ignored --nocapture
    /// ```
    ///
    /// The database must be migrated and seeded first
    /// (`/tmp/verify540_seed.py <scenario>`). Table state is dumped
    /// separately (`/tmp/verify540_dump.py`); this test writes only
    /// the executor's return value and resolved seam calls.
    /// Ignored by default so CI without a database stays green.
    #[tokio::test]
    #[ignore = "needs live scratch PG seeded for V540_SCENARIO via DATABASE_URL"]
    async fn live_run_scenario() {
        let url = std::env::var("DATABASE_URL").expect("export DATABASE_URL for the live test");
        let scenario = std::env::var("V540_SCENARIO").expect("export V540_SCENARIO=(a|b|c|c2|d|e)");
        let calls_path = std::env::var("V540_CALLS").expect("export V540_CALLS=<out json>");
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(5)
            .connect(&url)
            .await
            .expect("connect scratch database");
        crate::queue::ensure_schema(&opendash_db::sea_orm_connection(&pool))
            .await
            .expect("ensure queue schema");
        let seams = Arc::new(RecordingSeams {
            calls: std::sync::Mutex::new(Vec::new()),
            fail_actor: scenario == "c2",
        });
        let now = Utc::now();
        let returned: Value = match scenario.as_str() {
            "a" => {
                let run = sweep_run_message_dedupe(&pool, &now, 604800)
                    .await
                    .expect("run dedupe");
                let chat = sweep_chat_message_dedupe(&pool, &now, 604800)
                    .await
                    .expect("chat dedupe");
                json!({"run": run, "chat": chat})
            }
            "b" => json!(sweep_agent_chat_state(&pool, seams.as_ref(), &now)
                .await
                .expect("chat sweep")),
            "c" => json!(reconcile_stalled_runs(&pool, seams.as_ref(), &now, 360, 90)
                .await
                .expect("stall sweep")),
            "c2" => {
                let id: Uuid = sqlx::query_scalar(
                    "SELECT \"agent_run\".\"id\" FROM \"agent_run\" WHERE \"agent_run\".\"prompt\" = $1",
                )
                .bind("540:c2-me")
                .fetch_one(&pool)
                .await
                .expect("seeded run");
                json!(apply_agent_run_terminal_effects(&pool, seams.as_ref(), &id)
                    .await
                    .expect("apply"))
            }
            "d" => json!(reconcile_agent_run_terminal_effects(&pool)
                .await
                .expect("reconcile")),
            "e" => {
                let id: Uuid = sqlx::query_scalar(
                    "SELECT \"agent_run\".\"id\" FROM \"agent_run\" WHERE \"agent_run\".\"prompt\" = $1",
                )
                .bind("540:apply-me")
                .fetch_one(&pool)
                .await
                .expect("seeded run");
                json!(apply_agent_run_terminal_effects(&pool, seams.as_ref(), &id)
                    .await
                    .expect("apply"))
            }
            other => panic!("unknown V540_SCENARIO={other}"),
        };
        // Resolve recorded ids to stable keys (run prompts, runner names).
        let run_rows: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT \"agent_run\".\"id\", \"agent_run\".\"prompt\" FROM \"agent_run\"",
        )
        .fetch_all(&pool)
        .await
        .expect("run map");
        let runner_rows: Vec<(Uuid, String)> =
            sqlx::query_as("SELECT \"runner\".\"id\", \"runner\".\"name\" FROM \"runner\"")
                .fetch_all(&pool)
                .await
                .expect("runner map");
        let pod_ids: Vec<Uuid> = sqlx::query_scalar("SELECT \"pod\".\"id\" FROM \"pod\"")
            .fetch_all(&pool)
            .await
            .expect("pod map");
        let mut calls = seams.calls.lock().expect("seam log").clone();
        for call in &mut calls {
            if let Some(args) = call.get_mut("args").and_then(Value::as_array_mut) {
                for arg in args.iter_mut() {
                    let raw = arg.as_str().unwrap_or("").to_owned();
                    let Ok(id) = Uuid::parse_str(&raw) else {
                        continue;
                    };
                    if let Some((_, prompt)) = run_rows.iter().find(|(rid, _)| *rid == id) {
                        *arg = Value::String(prompt.clone());
                    } else if let Some((_, name)) = runner_rows.iter().find(|(rid, _)| *rid == id) {
                        *arg = Value::String(name.clone());
                    } else if pod_ids.contains(&id) {
                        *arg = Value::String("pod".to_owned());
                    }
                }
            }
        }
        std::fs::write(
            &calls_path,
            serde_json::to_string_pretty(&json!({
                "returned": returned,
                "calls": calls,
            }))
            .expect("json"),
        )
        .expect("write calls file");
        println!("scenario {scenario}: returned={returned} calls={calls_path}");
    }
}

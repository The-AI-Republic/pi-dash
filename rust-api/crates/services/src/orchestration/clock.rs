#![forbid(unsafe_code)]

//! Per-issue ticking clock: reconcile + handlers + primitives + thin senders (D-12 L5, stage 5).
//!
//! Port of the clock core of `apps/api/pi_dash/orchestration/scheduling.py`:
//!
//! * `PAUSED_STATE_NAME` (`:46`) — reused from L1, never re-ported.
//! * `is_paused_state` (`:205-207`) → [`is_paused_state`].
//! * `_project_ticking_enabled` (`:210-212`) → [`project_ticking_enabled`].
//! * `_clock_allowed` (`:215-217`) → [`clock_allowed`].
//! * `_compute_next_run_at` (`:220-222`) → [`compute_next_run_at`].
//! * `_issue_has_active_run` (`:225-228`) — a one-line wrapper over L2's
//!   [`active_run_for`](opendash_db::orchestration::runs::active_run_for); the
//!   handler resolves it and passes [`bool`] (never re-ported).
//! * `_lock_ticker` (`:231-251`) → [`lock_ticker_sql`] (read half) +
//!   [`create_ticker_sql`] / [`new_ticker_row`] (create half).
//! * `_TICKER_CLOCK_FIELDS` (`:254-265`) → [`TICKER_CLOCK_FIELDS`].
//! * `_save_clock` (`:268-269`) → [`SAVE_CLOCK_SQL`] (+ [`ClockWrite`]).
//! * `_clear_pending` (`:272-276`) → [`clear_pending`].
//! * `_stop_clock` (`:279-282`) → [`stop_clock`].
//! * `_queue_entry` (`:285-303`) → [`queue_entry`].
//! * `_stop_for_switch` (`:306-310`) → [`stop_for_switch`].
//! * `_retime_clock` (`:313-330`) → [`retime_clock`].
//! * `reconcile` (`:374-397`) → [`reconcile`].
//! * `_on_enter_or_move` (`:400-448`) → [`on_enter_or_move`].
//! * `_on_left_bucket` (`:451-459`) → [`on_left_bucket`].
//! * `_on_run_ended` (`:458-518`, `3869a226`) → [`on_run_ended`].
//! * `_on_human_run_requested` (`:521-534`) → [`on_human_run_requested`].
//! * `_on_retick` (`:537-580`) → [`on_retick`].
//! * `arm_ticker` (`:598-606`) → [`arm_ticker`].
//! * `disarm_ticker` (`:608-629`, `3869a226`) → [`disarm_ticker`].
//! * `maybe_disarm_on_terminal_signal` (`:631-641`, `3869a226`) → [`maybe_disarm_on_terminal_signal`].
//! * `reset_ticker_after_comment_and_run` (`:640-647`) → [`reset_ticker_after_comment_and_run`].
//!
//! The services crate carries no `sqlx` dependency, so — per the D-27/D-30/D-36
//! `queries.rs` precedent and the sibling [`super::blockers`] / [`super::relations`]
//! modules — SQL here is text plus symbolic `:name` placeholders; handlers
//! translate each `:name` to a positional `$n` in the statement's `*_PARAMS`
//! order (first appearance) when binding via `sqlx`. Row effects are pure
//! mutations over the merged [`IssueAgentTicker`] row plus a [`ClockWrite`]
//! telling the handler which statement to execute; see [`reconcile`]'s
//! handler contract for the lock → handler → save transaction the `:386`
//! `transaction.atomic()` becomes, and [`reconcile_log_line`] for the `:388`
//! post-commit log line.
//!
//! Read seams (reused, never re-ported): L1 [`TickerEvent`] / [`TickerDecision`]
//! / outcome vocabulary / [`StateRef`] phase registry (`opendash_types::orchestration`),
//! [`kind_for`](crate::prompting::recipes::kind_for) (`prompting::recipes`),
//! budget/interval helpers on [`IssueAgentTicker`] (`opendash_db::tasks_ticker`),
//! [`AgentRunStatus`] (`opendash_db::agent_runs`). Events carry ids and handlers
//! take re-read rows — the stateless shape L1's docs prescribe.
//!
//! Fixture: FX-ORCH-05 (`rust-api/fixtures/orchestration/fx05_clock/`:
//! `reconcile.enter_move.before_after.json`, `reconcile.left_bucket.before_after.json`,
//! `reconcile.run_ended.before_after.json`, `reconcile.human_retick.before_after.json`,
//! `clock_primitives.golden.json`, `thin_senders.golden.json`). The replay below pins
//! every decision, every after-row, and the SQL shapes; retime timestamps pin the
//! stage cadence window (fixture) plus exact math at fixed jitter (port) — never the
//! fixture's exact stamps, which pin CPython's RNG stream (see [`compute_next_run_at`]).
//!
//! Ported from `01a93e17216faea7bfc156b0f864cbbe420d1c52`;
//! `_on_run_ended` / `disarm_ticker` / `maybe_disarm_on_terminal_signal`
//! re-synced to `3869a226` (PDASHOSS01-248, unchanged on main since).
//!
//! Existing quirks ported as-is (translation, don't redesign):
//!
//! 1. `reconcile` never writes `used` — only `fire_tick`'s claim does. The
//!    UPDATE projects exactly [`TICKER_CLOCK_FIELDS`]; the test greps it.
//! 2. Stop reasons verbatim: `CAP_HIT` is never produced here (only the timer
//!    tick stamps it), `POOL_SPENT` parks without auto-pausing, and both
//!    `TERMINAL_SIGNAL` and `STOP_SIGNAL` are unreachable via [`disarm_ticker`]
//!    (refused with the `:615-618` (`3869a226`) `ValueError` string
//!    byte-verbatim, em dash included).
//! 3. The retick reasons use underscores (`no_ticker`, `not_ticking_state`,
//!    `budget_not_exhausted`) while the sibling handlers use hyphens
//!    (`no-ticker`, `not-in-bucket`) — ported as written.
//! 4. The unreachable infinite-pool guard (`:560-563`) is kept: `cap_reached()`
//!    is never true on an infinite pool so the budget guard above always
//!    returns first, but the sentinel must never leak into `granted`.
//! 5. Jitter is caller-drawn: Python draws inside `_compute_next_run_at` via
//!    `random.uniform`, whose stream no Rust RNG reproduces (the D-10
//!    `jitter_seconds` decision) — handlers take `jitter_secs` and the
//!    handler draws it via `opendash_db::tasks_ticker::jitter_seconds`.
//! 6. A created row is INSERTed once in its final shape instead of Python's
//!    INSERT-then-UPDATE — same end state, one round trip; `used` stays 0.

use chrono::{DateTime, Utc};
use serde_json::Value;
use thiserror::Error;
use uuid::Uuid;

use opendash_db::agent_runs::status::AgentRunStatus;
use opendash_db::tasks_ticker::{
    models::issue_agent_ticker::{
        IssueAgentTicker, COLUMNS as TICKER_COLUMNS, TABLE as TICKER_TABLE,
    },
    pool_size_or_default, TickerDisarmReason, INFINITE_MAX_TICKS,
};
use opendash_types::orchestration::{
    cadence_fields_for, default_outcome_for_kind, outcome_for_run, stage_runs_automatically,
    template_name_for, RunOutcomeRef, StageSwitches, StateRef, TickerDecision, TickerEvent,
    TickerEventKind, OUTCOME_WAITING_ON_HUMAN,
};
use opendash_types::runner_runs::{
    classify_failure, policy_for, repeated_failure_limit_for, AgentRunTrigger, FailurePolicy,
    FREE_RETRY_BACKOFF_SECONDS, FREE_RETRY_MAX_ATTEMPTS,
};

use super::quota_resume::{is_quota_reason, plan_quota_resume, QuotaResume};
use crate::prompting::recipes::{kind_for, WORK_KIND_CODING};
use opendash_compat::py::py_bool;

// ---------------------------------------------------------------------------
// Clock field list + handler-executed SQL
// ---------------------------------------------------------------------------

/// `_TICKER_CLOCK_FIELDS` (`scheduling.py:254-265`): the Django field names
/// `reconcile` ever writes, in source order. `used` is never here — only
/// `fire_tick`'s claim writes it. Pinned by P9.
pub const TICKER_CLOCK_FIELDS: &[&str] = &[
    "enabled",
    "disarm_reason",
    "next_run_at",
    "pending_entry",
    "pending_entry_free",
    "pending_entry_actor",
    "pending_entry_trigger",
    "granted",
    "resume_parent_run",
    "updated_at",
];

/// Bind order for [`lock_ticker_sql`].
pub const LOCK_TICKER_PARAMS: &[&str] = &["issue_id"];

/// `_lock_ticker` read half (`scheduling.py:236`): the issue's ticker row,
/// locked. Django renders the default-manager soft-delete scope
/// (`deleted_at IS NULL`) plus the pk ordering `.first()` adds on an
/// unordered model (`ORDER BY id ASC LIMIT 1`), then `FOR UPDATE` — kept
/// though unobservable (the issue FK is one-to-one).
pub fn lock_ticker_sql() -> String {
    format!(
        "SELECT {} FROM {TICKER_TABLE} WHERE issue_id = :issue_id AND deleted_at IS NULL ORDER BY id ASC LIMIT 1 FOR UPDATE",
        TICKER_COLUMNS.join(", "),
    )
}

/// Bind order for [`create_ticker_sql`] (first appearance).
pub const CREATE_TICKER_PARAMS: &[&str] = &[
    "now",
    "created_by_id",
    "id",
    "issue_id",
    "next_run_at",
    "enabled",
    "disarm_reason",
    "pending_entry",
    "pending_entry_free",
    "pending_entry_actor_id",
    "pending_entry_trigger",
    "resume_parent_run_id",
];

/// `_lock_ticker` create half (`scheduling.py:238-246`) as the
/// handler-executed INSERT — of the *final* row, not the create shape.
/// Python INSERTs the disabled / unarmed / zero-budget shape and then UPDATEs
/// it in the same transaction; the port INSERTs once, binding the post-handler
/// clock values (`:enabled`, `:disarm_reason`, `:next_run_at`, the pending
/// entry, `:resume_parent_run_id`) from the mutated row. Literals remain only
/// where no create-path handler can change the value: `used` / `granted` /
/// `waited` stay 0 (only `RETICK` touches `granted`, and it never creates;
/// `fire_tick` owns `used`), `user_disabled` stays `FALSE`, and the untouched
/// audit stamps stay NULL. `:now` stamps both `created_at` and `updated_at`
/// (Django calls `now()` twice across the two statements — unobservable
/// within one transaction, the L4 quirk-6 precedent); `:created_by_id` is the
/// crum user or NULL on system paths, while `updated_by_id` is always NULL on
/// create (`BaseModel.save`, `db/models/base.py:25-44`).
pub fn create_ticker_sql() -> String {
    format!(
        "INSERT INTO {TICKER_TABLE} ({}) VALUES (:now, :now, :created_by_id, NULL, NULL, :id, :issue_id, 0, 0, 0, FALSE, :next_run_at, NULL, :enabled, :disarm_reason, :pending_entry, :pending_entry_free, :pending_entry_actor_id, :pending_entry_trigger, :resume_parent_run_id)",
        TICKER_COLUMNS.join(", "),
    )
}

/// `_save_clock` (`scheduling.py:268-269`) as the handler-executed UPDATE.
/// `SET` order follows Django `_meta` field order (the L2 `INGEST_UPDATE_SQL`
/// precedent), not `update_fields` order; the FK fields render as their
/// attnames (`pending_entry_actor_id`, `resume_parent_run_id`).
pub const SAVE_CLOCK_SQL: &str = "UPDATE issue_agent_ticker SET updated_at = :updated_at, granted = :granted, next_run_at = :next_run_at, enabled = :enabled, disarm_reason = :disarm_reason, pending_entry = :pending_entry, pending_entry_free = :pending_entry_free, pending_entry_actor_id = :pending_entry_actor_id, pending_entry_trigger = :pending_entry_trigger, resume_parent_run_id = :resume_parent_run_id WHERE id = :id";

/// Bind order for [`SAVE_CLOCK_SQL`] (first appearance).
pub const SAVE_CLOCK_PARAMS: &[&str] = &[
    "updated_at",
    "granted",
    "next_run_at",
    "enabled",
    "disarm_reason",
    "pending_entry",
    "pending_entry_free",
    "pending_entry_actor_id",
    "pending_entry_trigger",
    "resume_parent_run_id",
    "id",
];

// ---------------------------------------------------------------------------
// Input views (re-read rows at the handler boundary)
// ---------------------------------------------------------------------------

/// The project columns the clock reads (`scheduling.py` reaches them via
/// `issue.project`). Each is `Option` for the `getattr(..., default)` rows
/// that somehow lack the field; `None` answers the documented default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectClockPolicy {
    /// `agent_ticking_enabled` (default `true`; `_project_ticking_enabled`, `:210-212`).
    pub agent_ticking_enabled: Option<bool>,
    /// `agent_default_max_ticks` (default 10, `-1` infinite; `pool_size`).
    pub agent_default_max_ticks: Option<i32>,
    /// `agent_default_interval_seconds` (impl cadence column).
    pub agent_default_interval_seconds: Option<i64>,
    /// `agent_review_default_interval_seconds` (review cadence column).
    pub agent_review_default_interval_seconds: Option<i64>,
    /// `agent_test_default_interval_seconds` (test cadence column).
    pub agent_test_default_interval_seconds: Option<i64>,
    /// `settings.agent_stages` resolved: does In Review run automatically?
    /// Defaults to `true`.
    pub review_enabled: bool,
    /// `settings.agent_stages` resolved: does In Test run automatically?
    /// Defaults to `true`.
    pub test_enabled: bool,
}

impl Default for ProjectClockPolicy {
    fn default() -> Self {
        Self {
            agent_ticking_enabled: None,
            agent_default_max_ticks: None,
            agent_default_interval_seconds: None,
            agent_review_default_interval_seconds: None,
            agent_test_default_interval_seconds: None,
            review_enabled: true,
            test_enabled: true,
        }
    }
}

impl ProjectClockPolicy {
    /// Fill the two stage switches from the project's `settings` blob
    /// (`agent_stages`). A blob that does not parse keeps both stages
    /// enabled, so a bad write never silently turns a stage off.
    pub fn with_stages(mut self, settings: &serde_json::Value) -> Self {
        // Read the one key on its own: a bad value under any other key
        // (a legacy `issue_run_policy`, say) must not turn stages back on.
        let switches = crate::domain::project_settings::stage_switches_of(settings);
        self.review_enabled = switches.review;
        self.test_enabled = switches.test;
        self
    }

    /// The switches [`stage_runs_automatically`] reads.
    pub fn stage_switches(&self) -> StageSwitches {
        StageSwitches {
            review: self.review_enabled,
            test: self.test_enabled,
        }
    }
}

/// The issue half the clock reads: its id, its current state, and its
/// project's clock policy. Python rebinds the caller's fresh issue onto the
/// locked row (`:247-251`) so the resolvers read the state the caller sees;
/// the handler re-reads its own rows and hands the values here instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockIssue<'a> {
    /// The issue id (only used for the create-shape row).
    pub issue_id: Uuid,
    /// The issue's current state (`None` when stateless).
    pub state: Option<StateRef<'a>>,
    /// The issue's project clock policy.
    pub policy: ProjectClockPolicy,
}

/// The run half `_on_run_ended` reads: status, kind, done payload, and
/// — for the failure policy (PDASHOSS01-183) — the stored reason, error,
/// resume handle and the failure streak. Handlers re-read the run row
/// (L1 events carry only its id) and resolve `failure_streak` via
/// `consecutive_failure_streak` over [`failure_reason_value`] (the same
/// reason the policy routes on); it is read only for a `FAILED` run.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RunEndedRef<'a> {
    /// The run's resting status.
    pub status: AgentRunStatus,
    /// The run's `phase_kind` (`""` when never set).
    pub phase_kind: &'a str,
    /// The run's `done_payload` (`None` when never yielded).
    pub done_payload: Option<&'a Value>,
    /// The stored `failure_reason` (`""` on non-failed / legacy rows).
    pub failure_reason: &'a str,
    /// The stored `error` (classified on the fly for legacy rows).
    pub error: &'a str,
    /// The run's `thread_id` resume handle (`""` when unset).
    pub thread_id: &'a str,
    /// `consecutive_failure_streak(issue, failure_reason_value(…))`.
    pub failure_streak: u32,
}

/// The reason `_apply_failure_policy` routes on (PDASHOSS01-183): the
/// stored value (stripped), else `classify(run.error)` for legacy rows
/// that predate the column. Handlers count the streak over this value.
pub fn failure_reason_value(stored: &str, error: &str) -> String {
    let stored =
        stored.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c));
    if stored.is_empty() {
        classify_failure(error, "", "").value().to_string()
    } else {
        stored.to_string()
    }
}

/// The fresh-session lever's write (`AgentRun.objects.filter(pk=run.pk)
/// .update(thread_id="")`, PDASHOSS01-183). `$1` is the run id.
pub const CLEAR_RUN_THREAD_SQL: &str =
    "UPDATE \"agent_run\" SET \"thread_id\" = '' WHERE \"agent_run\".\"id\" = $1";

// ---------------------------------------------------------------------------
// Pure clock primitives
// ---------------------------------------------------------------------------

/// `is_paused_state` (`scheduling.py:205-207`): the project's auto-pause
/// parking state — a name-only check (`Paused`, `backlog` group per migration
/// `0128_paused_state.py`); `None` is not paused.
pub fn is_paused_state(state: Option<&StateRef<'_>>) -> bool {
    state.is_some_and(|s| s.name == opendash_types::orchestration::PAUSED_STATE_NAME)
}

/// `_project_ticking_enabled` (`scheduling.py:210-212`): the project switch,
/// defaulting to `true` when the row lacks the field.
pub fn project_ticking_enabled(policy: &ProjectClockPolicy) -> bool {
    policy.agent_ticking_enabled.unwrap_or(true)
}

/// `pool_size` (`db/models/issue_agent_ticker.py:200-203`): the project's
/// per-issue pool, `-1` infinite, defaulting to 10 — via the merged
/// [`pool_size_or_default`](opendash_db::tasks_ticker::pool_size_or_default).
pub fn pool_size(policy: &ProjectClockPolicy) -> i32 {
    pool_size_or_default(policy.agent_default_max_ticks)
}

/// `effective_interval_seconds` (`db/models/issue_agent_ticker.py:185-198`):
/// the issue's current stage interval — the stage's project column via
/// `cadence_fields_for`, falling back to the stage default.
pub fn effective_interval_seconds(
    state: Option<&StateRef<'_>>,
    policy: &ProjectClockPolicy,
) -> i64 {
    let fields = cadence_fields_for(state);
    let column = match fields.project_interval {
        "agent_default_interval_seconds" => policy.agent_default_interval_seconds,
        "agent_review_default_interval_seconds" => policy.agent_review_default_interval_seconds,
        "agent_test_default_interval_seconds" => policy.agent_test_default_interval_seconds,
        // A future stage this struct predates: exactly Python's
        // `getattr(project, column, fields.default_interval)` fallback.
        _ => None,
    };
    column.unwrap_or(fields.default_interval)
}

/// `_clock_allowed` (`scheduling.py:215-217`): may this issue's clock run at
/// all (user / project switches)?
pub fn clock_allowed(ticker: &IssueAgentTicker, policy: &ProjectClockPolicy) -> bool {
    !ticker.user_disabled && project_ticking_enabled(policy)
}

/// `_compute_next_run_at` (`scheduling.py:220-222`): `base + interval +
/// jitter`, the jitter rounded to whole microseconds as
/// `timedelta(seconds=...)` does. The caller draws `jitter_secs` via
/// `opendash_db::tasks_ticker::jitter_seconds` — the port cannot reproduce
/// CPython's RNG stream (the D-10 decision), so the draw stays at the call
/// boundary and the goldens below pin the math.
pub fn compute_next_run_at(
    interval_seconds: i64,
    base: DateTime<Utc>,
    jitter_secs: f64,
) -> DateTime<Utc> {
    let jitter_micros = (jitter_secs * 1_000_000.0).round() as i64;
    base + chrono::Duration::seconds(interval_seconds)
        + chrono::Duration::microseconds(jitter_micros)
}

/// `_clear_pending` (`scheduling.py:272-276`).
pub fn clear_pending(ticker: &mut IssueAgentTicker) {
    ticker.pending_entry = false;
    ticker.pending_entry_free = false;
    ticker.pending_entry_actor_id = None;
    ticker.pending_entry_trigger = String::new();
}

/// `_stop_clock` (`scheduling.py:279-282`): reason stamped, pending cleared,
/// `next_run_at` kept.
pub fn stop_clock(ticker: &mut IssueAgentTicker, reason: &str) {
    ticker.enabled = false;
    ticker.disarm_reason = reason.to_string();
    clear_pending(ticker);
}

/// `_queue_entry` (`scheduling.py:285-303`): owe an entry run for the current
/// stage. `next_run_at = now` so the scanner picks it up next pass; `enabled`
/// even on a spent pool or a disabled clock (a human asked for *this* run —
/// `fire_tick` re-applies the switch after the claim). A free entry remembers
/// actor + trigger; a counting one clears both.
pub fn queue_entry(
    ticker: &mut IssueAgentTicker,
    now: DateTime<Utc>,
    free: bool,
    actor: Option<Uuid>,
    trigger: &str,
) {
    ticker.enabled = true;
    ticker.disarm_reason = TickerDisarmReason::None.as_str().to_string();
    ticker.next_run_at = Some(now);
    ticker.pending_entry = true;
    ticker.pending_entry_free = free;
    ticker.pending_entry_actor_id = if free { actor } else { None };
    ticker.pending_entry_trigger = if free {
        trigger.to_string()
    } else {
        String::new()
    };
}

/// `_stop_for_switch` (`scheduling.py:306-310`): the user switch stamps
/// `USER_DISABLED`, the project switch the empty (armed-string) reason.
pub fn stop_for_switch(ticker: &mut IssueAgentTicker) {
    let reason = if ticker.user_disabled {
        TickerDisarmReason::UserDisabled.as_str()
    } else {
        TickerDisarmReason::None.as_str()
    };
    stop_clock(ticker, reason);
}

/// `_retime_clock` (`scheduling.py:313-330`): arm the clock for the current
/// stage's interval if the pool allows. A spent pool stops with `POOL_SPENT`
/// (not `CAP_HIT` — that reason is reserved for the timer tick that consumed
/// the last run, and it alone auto-pauses).
pub fn retime_clock(
    ticker: &mut IssueAgentTicker,
    issue: &ClockIssue<'_>,
    now: DateTime<Utc>,
    jitter_secs: f64,
) {
    if !clock_allowed(ticker, &issue.policy) {
        stop_for_switch(ticker);
        return;
    }
    if ticker.cap_reached(pool_size(&issue.policy)) {
        stop_clock(ticker, TickerDisarmReason::PoolSpent.as_str());
        return;
    }
    ticker.enabled = true;
    ticker.disarm_reason = TickerDisarmReason::None.as_str().to_string();
    clear_pending(ticker);
    ticker.next_run_at = Some(compute_next_run_at(
        effective_interval_seconds(issue.state.as_ref(), &issue.policy),
        now,
        jitter_secs,
    ));
}

/// `_lock_ticker` create shape (`scheduling.py:238-246`) as a built row:
/// disabled, unarmed, zero budget. The handler INSERTs it via
/// [`create_ticker_sql`]; `id` is handler-generated, `now` stamps both audit
/// columns, `created_by` is the crum user or `None` on system paths.
pub fn new_ticker_row(
    id: Uuid,
    issue_id: Uuid,
    now: DateTime<Utc>,
    created_by: Option<Uuid>,
) -> IssueAgentTicker {
    IssueAgentTicker {
        id,
        created_at: now,
        updated_at: now,
        created_by_id: created_by,
        updated_by_id: None,
        deleted_at: None,
        issue_id,
        used: 0,
        granted: 0,
        waited: 0,
        user_disabled: false,
        next_run_at: None,
        last_tick_at: None,
        enabled: false,
        disarm_reason: TickerDisarmReason::None.as_str().to_string(),
        pending_entry: false,
        pending_entry_free: false,
        pending_entry_actor_id: None,
        pending_entry_trigger: String::new(),
        resume_parent_run_id: None,
    }
}

// ---------------------------------------------------------------------------
// Decisions + writes
// ---------------------------------------------------------------------------

/// Which write the handler must execute after a pure clock call — the
/// handler-executed half of `_save_clock`, plus the create-shape INSERT.
/// `reconcile` never writes `used` on any path: the UPDATE projects only
/// [`TICKER_CLOCK_FIELDS`], and the INSERT only ever carries the zero-budget
/// create shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockWrite {
    /// No write: a guard returned before any mutation.
    None,
    /// INSERT the (already mutated) row via [`create_ticker_sql`].
    Insert,
    /// UPDATE the row via [`SAVE_CLOCK_SQL`] (`:updated_at` is `now`).
    Update,
}

/// A pure clock call's answer: the [`TickerDecision`] for the caller to act
/// on plus the [`ClockWrite`] the handler must execute in the same transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClockOutcome {
    pub decision: TickerDecision,
    pub write: ClockWrite,
    /// The failure policy's fresh-session lever (PDASHOSS01-183): the
    /// handler clears the ended run's `thread_id`
    /// ([`CLEAR_RUN_THREAD_SQL`]) in the same transaction so the next
    /// continuation builds a fresh-session Assign instead of resuming the
    /// session that will fail again.
    pub clear_run_thread_id: bool,
}

/// A guard outcome: nothing mutated, nothing to write.
fn untouched(ticker: Option<Uuid>, reason: &str) -> ClockOutcome {
    ClockOutcome {
        decision: TickerDecision {
            ticker,
            reason: reason.to_string(),
            ..TickerDecision::default()
        },
        write: ClockWrite::None,
        clear_run_thread_id: false,
    }
}

// ---------------------------------------------------------------------------
// Event handlers
// ---------------------------------------------------------------------------

/// `_on_enter_or_move` (`scheduling.py:400-448`): the issue entered the
/// bucket, or moved between its rooms. No teardown, no rebuild — the same row
/// keeps `used` / `granted`; `ticker` is that post-lock row. `has_active_run`
/// is the L2 [`active_run_for`](opendash_db::orchestration::runs::active_run_for)
/// verdict the handler resolved. The write is always [`ClockWrite::Update`] —
/// [`reconcile`] upgrades it to `Insert` when it created the row in this call.
pub fn on_enter_or_move(
    ticker: &mut IssueAgentTicker,
    issue: &ClockIssue<'_>,
    event: &TickerEvent,
    has_active_run: bool,
    now: DateTime<Utc>,
    jitter_secs: f64,
) -> ClockOutcome {
    if let Some(resume_parent) = event.resume_parent {
        ticker.resume_parent_run_id = Some(resume_parent);
    }
    let mut decision = TickerDecision {
        ticker: Some(ticker.id),
        ..TickerDecision::default()
    };
    let allowed = clock_allowed(ticker, &issue.policy);
    if event.moved_by_run.is_some() {
        if ticker.cap_reached(pool_size(&issue.policy)) {
            // Pool spent: nothing fires; the issue parks in its truthful
            // state. `POOL_SPENT`, not `CAP_HIT`: parking must not auto-Pause
            // the issue out from under the Re-tick the §5.4 comment points at.
            stop_clock(ticker, TickerDisarmReason::PoolSpent.as_str());
            decision.parked = true;
            decision.reason = "pool-spent".to_string();
        } else if !allowed {
            stop_for_switch(ticker);
            decision.reason = "ticking-disabled".to_string();
        } else {
            // The agent moves from inside its own run, so a direct dispatch
            // would hit the single-active-run guard. Queue the entry; it counts.
            queue_entry(ticker, now, false, None, "");
            decision.queued = true;
            decision.reason = "entry-queued".to_string();
        }
    } else if !event.want_run {
        retime_clock(ticker, issue, now, jitter_secs);
        decision.reason = "retimed".to_string();
    } else if has_active_run {
        queue_entry(ticker, now, true, event.actor, &event.trigger);
        decision.queued = true;
        decision.reason = "free-entry-queued".to_string();
    } else {
        // Human move: one free run, always — even into a spent pool.
        retime_clock(ticker, issue, now, jitter_secs);
        decision.dispatch_now = true;
        decision.reason = "dispatch-now".to_string();
    }
    ClockOutcome {
        decision,
        write: ClockWrite::Update,
        clear_run_thread_id: false,
    }
}

/// `_on_left_bucket` (`scheduling.py:451-459`): the clock goes dormant; the
/// pool (`used` / `granted`) is kept.
pub fn on_left_bucket(
    ticker: Option<&mut IssueAgentTicker>,
    resume_parent: Option<Uuid>,
) -> ClockOutcome {
    let Some(ticker) = ticker else {
        return untouched(None, "no-ticker");
    };
    // Leaving In Progress for a stage that is switched off still remembers
    // the implementation run, so a later hand-back parents off it.
    if let Some(resume_parent) = resume_parent {
        ticker.resume_parent_run_id = Some(resume_parent);
    }
    stop_clock(ticker, TickerDisarmReason::LeftTickingState.as_str());
    ticker.next_run_at = None;
    ClockOutcome {
        decision: TickerDecision {
            ticker: Some(ticker.id),
            reason: "dormant".to_string(),
            ..TickerDecision::default()
        },
        write: ClockWrite::Update,
        clear_run_thread_id: false,
    }
}

/// A guard outcome that still carries the fresh-session lever.
fn untouched_with_thread(
    ticker: Option<Uuid>,
    reason: &str,
    clear_run_thread_id: bool,
) -> ClockOutcome {
    ClockOutcome {
        clear_run_thread_id,
        ..untouched(ticker, reason)
    }
}

/// `_run_ended_guard` (`scheduling.py`): why `_on_run_ended` ignores the
/// run's verdict, or `None`. The issue left the bucket, or the run belongs
/// to a stage the issue has already moved past — either way the finished
/// run must not touch the clock set for where the issue is now.
pub fn run_ended_guard(issue: &ClockIssue<'_>, run_phase_kind: &str) -> Option<&'static str> {
    if !stage_runs_automatically(issue.state.as_ref(), issue.policy.stage_switches()) {
        return Some("not-in-bucket");
    }
    let current_kind = kind_for(template_name_for(issue.state.as_ref()), WORK_KIND_CODING);
    if !run_phase_kind.is_empty() && run_phase_kind != current_kind {
        return Some("stage-moved-on");
    }
    None
}

/// `_free_retry_allowed` (`scheduling.py`): within the free-retry cap, on
/// an armed and allowed clock that owes no entry already.
fn free_retry_allowed(ticker: &IssueAgentTicker, policy: &ProjectClockPolicy, streak: u32) -> bool {
    streak <= FREE_RETRY_MAX_ATTEMPTS
        && ticker.enabled
        && !ticker.pending_entry
        && clock_allowed(ticker, policy)
}

/// `FailureClockEffect` (`scheduling.py`): what the failure policy will do
/// to the issue's clock for a failed run. Read by the failure comment,
/// which is posted *before* the run's `RUN_ENDED` reconciles (same
/// transaction, ticker unchanged in between), so the comment and the
/// notification never claim a pause or a silent retry the ticker does not
/// actually make.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FailureClockEffect {
    pub clock_stopped: bool,
    pub free_retry: bool,
    /// A provider-quota failure the clock resumes on its own
    /// (PDASHOSS01-512): when, and whether the provider named the reset.
    pub quota_resume: Option<QuotaResume>,
}

/// `failure_clock_effect(issue, run, reason)` (`scheduling.py`): predict
/// [`apply_failure_policy`]'s effect for a run failing with `reason`, with
/// the same guards and without mutating anything. `streak` is
/// `consecutive_failure_streak(issue, reason)`; it is ignored (and need
/// not be read) when `reason` is empty or the clock is not armed.
/// `detail` is the run's error, read for a provider-quota reset time, and
/// `now` the failure time the resume is planned from (PDASHOSS01-512).
pub fn failure_clock_effect(
    ticker: Option<&IssueAgentTicker>,
    issue: &ClockIssue<'_>,
    run_phase_kind: &str,
    reason: &str,
    streak: u32,
    detail: &str,
    now: DateTime<Utc>,
) -> FailureClockEffect {
    if reason.is_empty() {
        return FailureClockEffect::default();
    }
    // Only an armed clock is stopped (an already-stopped one, e.g.
    // CAP_HIT, stays as it is) and only an armed clock gets a free retry.
    let Some(ticker) = ticker.filter(|ticker| ticker.enabled) else {
        return FailureClockEffect::default();
    };
    if run_ended_guard(issue, run_phase_kind).is_some() {
        return FailureClockEffect::default();
    }
    if let Some(resume) = quota_resume_for(ticker, &issue.policy, reason, detail, streak, now) {
        return FailureClockEffect {
            quota_resume: Some(resume),
            ..FailureClockEffect::default()
        };
    }
    let policy = policy_for(reason);
    if streak >= repeated_failure_limit_for(reason) || policy == FailurePolicy::NeedsHuman {
        return FailureClockEffect {
            clock_stopped: true,
            ..FailureClockEffect::default()
        };
    }
    if policy == FailurePolicy::RetryFree && free_retry_allowed(ticker, &issue.policy, streak) {
        return FailureClockEffect {
            free_retry: true,
            ..FailureClockEffect::default()
        };
    }
    FailureClockEffect::default()
}

/// The timed resume for a provider-quota failure (PDASHOSS01-512), or
/// `None` when the policy does not apply: another reason, a clock that is
/// not armed or is switched off, or the resume attempts are used up (the
/// repeated-failure backstop then stops the clock).
fn quota_resume_for(
    ticker: &IssueAgentTicker,
    policy: &ProjectClockPolicy,
    reason: &str,
    detail: &str,
    streak: u32,
    now: DateTime<Utc>,
) -> Option<QuotaResume> {
    if !is_quota_reason(reason) || !ticker.enabled || !clock_allowed(ticker, policy) {
        return None;
    }
    plan_quota_resume(detail, streak, now)
}

/// What `_apply_failure_policy` answered: a decision (return it), or
/// `None` in Python — fall through to the normal keep-ticking path,
/// possibly after clearing the run's resume handle.
enum FailurePolicyStep {
    Decided(ClockOutcome),
    FallThrough { clear_thread: bool },
}

/// `_apply_failure_policy` (`scheduling.py`, PDASHOSS01-183): the
/// per-reason ticker policy for a run that FAILED without yielding.
///
/// * Backstop first, regardless of policy: `failure_streak >=
///   repeated_failure_limit_for(reason)` stops an armed clock with
///   `REPEATED_FAILURE` (a disarmed one — a prior `cap_hit` — survives).
/// * Provider quota first (PDASHOSS01-512): on an armed, allowed clock
///   within `QUOTA_RESUME_MAX_ATTEMPTS`, owe one free `tick` entry at the
///   reported reset (plus grace) or the capped backoff. Past the attempts,
///   or on a stopped or switched-off clock, the rules below apply.
/// * `NEEDS_HUMAN`: stop an armed clock with `FAILURE_NEEDS_HUMAN`.
/// * `RETRY_FREE`: within `FREE_RETRY_MAX_ATTEMPTS`, on an armed and
///   allowed clock that owes no entry already, queue a free `tick` entry
///   `FREE_RETRY_BACKOFF_SECONDS` out — `fire_tick` skips `used` on free
///   claims; otherwise fall through.
/// * `FRESH_SESSION`: clear the run's `thread_id` (when set) and fall
///   through.
/// * Everything else — the fail-safe default — falls through.
fn apply_failure_policy(
    ticker: &mut IssueAgentTicker,
    issue: &ClockIssue<'_>,
    run: &RunEndedRef<'_>,
    now: DateTime<Utc>,
) -> FailurePolicyStep {
    let ticker_id = ticker.id;
    let reason = failure_reason_value(run.failure_reason, run.error);
    let policy = policy_for(&reason);
    let streak = run.failure_streak;
    let stop = |ticker: &mut IssueAgentTicker, disarm: TickerDisarmReason, label: &str| {
        if ticker.enabled {
            // Only stop an armed clock — a prior `cap_hit` must survive so
            // the deferred auto-pause still fires.
            stop_clock(ticker, disarm.as_str());
            ClockOutcome {
                decision: TickerDecision {
                    ticker: Some(ticker_id),
                    reason: format!("failed:{reason}:{label}-stopped"),
                    ..TickerDecision::default()
                },
                write: ClockWrite::Update,
                clear_run_thread_id: false,
            }
        } else {
            untouched(
                Some(ticker_id),
                &format!("failed:{reason}:{label}-already-stopped"),
            )
        }
    };
    if let Some(resume) = quota_resume_for(ticker, &issue.policy, &reason, run.error, streak, now) {
        // Provider quota (PDASHOSS01-512): a retry fails until the limit
        // resets, so owe one free entry timed for the reset instead of
        // waiting for a person. An entry already owed keeps its actor and
        // trigger and is only pushed back; either way there is one entry
        // and `fire_tick`'s claim runs it once.
        if !ticker.pending_entry {
            queue_entry(ticker, now, true, None, AgentRunTrigger::Tick.value());
        }
        ticker.next_run_at = Some(resume.at);
        return FailurePolicyStep::Decided(ClockOutcome {
            decision: TickerDecision {
                ticker: Some(ticker_id),
                queued: true,
                reason: format!("failed:{reason}:quota-resume-{streak}"),
                ..TickerDecision::default()
            },
            write: ClockWrite::Update,
            clear_run_thread_id: false,
        });
    }
    if streak >= repeated_failure_limit_for(&reason) {
        return FailurePolicyStep::Decided(stop(
            ticker,
            TickerDisarmReason::RepeatedFailure,
            "repeated-failure",
        ));
    }
    match policy {
        FailurePolicy::NeedsHuman => FailurePolicyStep::Decided(stop(
            ticker,
            TickerDisarmReason::FailureNeedsHuman,
            "needs-human",
        )),
        FailurePolicy::RetryFree => {
            if free_retry_allowed(ticker, &issue.policy, streak) {
                // A free entry does not spend the pool and the scanner
                // admits pending rows regardless of cap. `TICK` trigger so
                // the retry is created as a machine run, not as a person.
                queue_entry(ticker, now, true, None, AgentRunTrigger::Tick.value());
                ticker.next_run_at =
                    Some(now + chrono::Duration::seconds(FREE_RETRY_BACKOFF_SECONDS));
                return FailurePolicyStep::Decided(ClockOutcome {
                    decision: TickerDecision {
                        ticker: Some(ticker_id),
                        queued: true,
                        reason: format!("failed:{reason}:free-retry-{streak}"),
                        ..TickerDecision::default()
                    },
                    write: ClockWrite::Update,
                    clear_run_thread_id: false,
                });
            }
            FailurePolicyStep::FallThrough {
                clear_thread: false,
            }
        }
        FailurePolicy::FreshSession => FailurePolicyStep::FallThrough {
            clear_thread: !run.thread_id.is_empty(),
        },
        FailurePolicy::RetryNormal => FailurePolicyStep::FallThrough {
            clear_thread: false,
        },
    }
}

/// `_on_run_ended` (`scheduling.py:458-518`, `3869a226`): a run on the
/// issue reached a resting status. `run` is the re-read run row (the event
/// carries only its id); `event.outcome` is used verbatim when present,
/// else resolved from the run's payload, else the informational default.
/// The clock stops only on the run's explicit
/// `done_payload.stop_ticking` (`STOP_SIGNAL`).
pub fn on_run_ended(
    ticker: Option<&mut IssueAgentTicker>,
    issue: &ClockIssue<'_>,
    event: &TickerEvent,
    run: &RunEndedRef<'_>,
    now: DateTime<Utc>,
    jitter_secs: f64,
) -> ClockOutcome {
    let Some(ticker) = ticker else {
        return untouched(None, "no-ticker");
    };
    let ticker_id = ticker.id;
    // The guard: a signal from a run whose stage the issue has already
    // left is ignored — `stop_ticking` included — so the clock already set
    // for the next stage survives.
    if let Some(guard) = run_ended_guard(issue, run.phase_kind) {
        return untouched(Some(ticker_id), guard);
    }
    let current_kind = kind_for(template_name_for(issue.state.as_ref()), WORK_KIND_CODING);
    let outcome = event.outcome.clone().or_else(|| {
        outcome_for_run(&RunOutcomeRef {
            done_payload: run.done_payload,
            phase_kind: run.phase_kind,
        })
        .map(str::to_string)
    });
    let failed_without_yield = outcome.is_none() && run.status == AgentRunStatus::Failed;
    let outcome = outcome.unwrap_or_else(|| {
        // No yield. The outcome is informational either way; keep ticking
        // so the next tick retries — whether the run completed silently,
        // paused on a question, was cancelled, or was refused. A *failed*
        // run goes through the per-reason failure policy below first: a
        // failure a retry cannot fix must stop the clock instead of
        // repeating identically until the pool is spent (PDASHOSS01-183).
        if run.status == AgentRunStatus::PausedAwaitingInput {
            OUTCOME_WAITING_ON_HUMAN.to_string()
        } else {
            let kind = if run.phase_kind.is_empty() {
                current_kind
            } else {
                run.phase_kind
            };
            default_outcome_for_kind(kind).to_string()
        }
    });
    let mut clear_run_thread_id = false;
    if failed_without_yield {
        // Before the pending-entry check: an owed entry would only repeat a
        // failure a retry cannot fix, so a needs-human / backstop stop wins
        // over it (`stop_clock` drops the entry). A free retry defers to an
        // owed entry instead of stacking a second one.
        match apply_failure_policy(ticker, issue, run, now) {
            FailurePolicyStep::Decided(outcome) => return outcome,
            FailurePolicyStep::FallThrough { clear_thread } => clear_run_thread_id = clear_thread,
        }
        // No policy override: fall through to the normal keep-ticking path.
    }
    if ticker.pending_entry {
        // Something (a human, a queued hand-off) already owes the next run
        // on this clock; the finished run's opinion does not override it.
        return untouched_with_thread(
            Some(ticker_id),
            &format!("{outcome}:pending-entry-kept"),
            clear_run_thread_id,
        );
    }
    // `payload.get("stop_ticking") is True`: a strict boolean-true test —
    // a missing key, `false`, `1`, or `"yes"` all keep ticking.
    let stop_ticking = run
        .done_payload
        .and_then(Value::as_object)
        .and_then(|payload| payload.get("stop_ticking"))
        .is_some_and(|flag| flag.as_bool() == Some(true));
    if stop_ticking {
        if ticker.enabled {
            // Only stop an armed clock — a prior `cap_hit` must survive so
            // the deferred auto-pause still fires (design §5.2).
            stop_clock(ticker, TickerDisarmReason::StopSignal.as_str());
            return ClockOutcome {
                decision: TickerDecision {
                    ticker: Some(ticker_id),
                    reason: format!("{outcome}:stopped"),
                    ..TickerDecision::default()
                },
                write: ClockWrite::Update,
                clear_run_thread_id,
            };
        }
        return untouched_with_thread(
            Some(ticker_id),
            &format!("{outcome}:already-stopped"),
            clear_run_thread_id,
        );
    }
    // No stop signal: keep ticking, whatever the outcome said. `fire_tick`
    // already re-timed the clock at claim for tick-started runs; make sure a
    // human-started run leaves a live clock behind too.
    if ticker.enabled
        && ticker.next_run_at.is_none()
        && !ticker.cap_reached(pool_size(&issue.policy))
    {
        ticker.next_run_at = Some(compute_next_run_at(
            effective_interval_seconds(issue.state.as_ref(), &issue.policy),
            now,
            jitter_secs,
        ));
        return ClockOutcome {
            decision: TickerDecision {
                ticker: Some(ticker_id),
                reason: format!("{outcome}:keep-ticking"),
                ..TickerDecision::default()
            },
            write: ClockWrite::Update,
            clear_run_thread_id,
        };
    }
    untouched_with_thread(
        Some(ticker_id),
        &format!("{outcome}:keep-ticking"),
        clear_run_thread_id,
    )
}

/// `_on_human_run_requested` (`scheduling.py:521-534`): Run AI / Comment & Run —
/// one free run now; re-time only if budget.
pub fn on_human_run_requested(
    ticker: &mut IssueAgentTicker,
    issue: &ClockIssue<'_>,
    event: &TickerEvent,
    has_active_run: bool,
    now: DateTime<Utc>,
    jitter_secs: f64,
) -> ClockOutcome {
    let mut decision = TickerDecision {
        ticker: Some(ticker.id),
        ..TickerDecision::default()
    };
    if event.want_run && has_active_run {
        queue_entry(ticker, now, true, event.actor, &event.trigger);
        decision.queued = true;
        decision.reason = "free-entry-queued".to_string();
    } else {
        retime_clock(ticker, issue, now, jitter_secs);
        decision.dispatch_now = event.want_run;
        decision.reason = if event.want_run {
            "dispatch-now".to_string()
        } else {
            "retimed".to_string()
        };
    }
    ClockOutcome {
        decision,
        write: ClockWrite::Update,
        clear_run_thread_id: false,
    }
}

/// `_on_retick` (`scheduling.py:537-580`): grant a fresh project-sized pool,
/// then fire now. The grant is one whole per-issue pool per press; all guards
/// must hold or the call is a no-op.
pub fn on_retick(
    ticker: Option<&mut IssueAgentTicker>,
    issue: &ClockIssue<'_>,
    event: &TickerEvent,
    has_active_run: bool,
    now: DateTime<Utc>,
    jitter_secs: f64,
) -> ClockOutcome {
    let Some(ticker) = ticker else {
        return untouched(None, "no_ticker");
    };
    let ticker_id = ticker.id;
    let paused = is_paused_state(issue.state.as_ref());
    if !stage_runs_automatically(issue.state.as_ref(), issue.policy.stage_switches()) && !paused {
        return untouched(Some(ticker_id), "not_ticking_state");
    }
    let pool = pool_size(&issue.policy);
    if !ticker.cap_reached(pool) {
        let failure_stopped = !ticker.enabled
            && ticker
                .disarm_reason
                .parse::<TickerDisarmReason>()
                .is_ok_and(TickerDisarmReason::is_failure_stop);
        if failure_stopped {
            // The clock was stopped by the failure policy (needs-human /
            // repeated failure) with budget left in the pool. Re-tick is
            // the advertised "I fixed it, run again" lever, so re-arm and
            // fire — without granting: there is budget to spend.
            // `granted` only signals the caller that the press took effect
            // and a run should dispatch (PDASHOSS01-183).
            let mut decision = TickerDecision {
                ticker: Some(ticker_id),
                granted: true,
                reason: "rearmed-after-failure".to_string(),
                ..TickerDecision::default()
            };
            if event.want_run && has_active_run {
                queue_entry(ticker, now, true, event.actor, &event.trigger);
                decision.queued = true;
            } else {
                retime_clock(ticker, issue, now, jitter_secs);
                decision.dispatch_now = event.want_run;
            }
            return ClockOutcome {
                decision,
                write: ClockWrite::Update,
                clear_run_thread_id: false,
            };
        }
        return untouched(Some(ticker_id), "budget_not_exhausted");
    }
    if pool == INFINITE_MAX_TICKS {
        // Unreachable given the cap guard above, but never fold the infinite
        // sentinel into `granted`.
        return untouched(Some(ticker_id), "budget_not_exhausted");
    }
    // `granted += max(0, pool)`; saturating (Python ints are unbounded but the
    // counter grows in pool-sized steps from a small base — overflow is unreachable).
    ticker.granted = ticker.granted.saturating_add(pool.max(0));
    let mut decision = TickerDecision {
        ticker: Some(ticker_id),
        granted: true,
        reason: "granted".to_string(),
        ..TickerDecision::default()
    };
    if paused {
        // The cap-hit auto-pause parked the issue outside the bucket. The
        // grant lands here; `re_tick_ticker` moves the issue back to In
        // Progress as a human move, which arms the clock and fires the run.
        decision.reason = "granted-from-paused".to_string();
        return ClockOutcome {
            decision,
            write: ClockWrite::Update,
            clear_run_thread_id: false,
        };
    }
    if event.want_run && has_active_run {
        queue_entry(ticker, now, true, event.actor, &event.trigger);
        decision.queued = true;
    } else {
        retime_clock(ticker, issue, now, jitter_secs);
        decision.dispatch_now = event.want_run;
    }
    ClockOutcome {
        decision,
        write: ClockWrite::Update,
        clear_run_thread_id: false,
    }
}

// ---------------------------------------------------------------------------
// Dispatcher
// ---------------------------------------------------------------------------

/// Failures of the pure clock layer.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ClockError {
    /// `reconcile` on an unknown event kind — the `ValueError` at `:385`.
    #[error("unknown ticker event kind '{kind}'")]
    UnknownEventKind {
        /// The offending kind, verbatim.
        kind: String,
    },
    /// `RUN_ENDED` without the ended run's re-read row — unreachable from live
    /// callers (the event always carries the run); Python would crash
    /// dereferencing it (`outcome_for_run(None)`).
    #[error("run_ended event without its run row")]
    RunEndedWithoutRun,
    /// `disarm_ticker` refused a run's stop signal (`TERMINAL_SIGNAL` /
    /// `STOP_SIGNAL`) — the `ValueError` at `:615-618` (`3869a226`),
    /// byte-verbatim (fixture S2d).
    #[error(
        "disarm_ticker overwrites disarm_reason — send a RUN_ENDED event (reconcile) for a run's stop signal so a prior CAP_HIT survives."
    )]
    TerminalSignalViaDisarm,
}

/// Whether the handler for `kind` locks-or-creates (`_lock_ticker(create=True)`,
/// `:231`). The handler INSERTs via [`create_ticker_sql`] when the lock misses
/// on these kinds; every other kind treats a miss as `no-ticker` / `no_ticker`.
pub fn creates_ticker(kind: &str) -> bool {
    kind == TickerEventKind::ENTERED_BUCKET
        || kind == TickerEventKind::MOVED_STAGE
        || kind == TickerEventKind::HUMAN_RUN_REQUESTED
}

/// `reconcile` (`scheduling.py:374-397`): apply one event to the issue's clock
/// and say what the caller should do.
///
/// Pure dispatcher over the event kind; unknown kinds answer
/// [`ClockError::UnknownEventKind`] (the `:385` `ValueError`).
///
/// Handler contract (the `:386` `transaction.atomic()` + `:388` log, which only
/// the executing handler can do): resolve `has_active_run` via L2's
/// [`active_run_for`](opendash_db::orchestration::runs::active_run_for) and `run`
/// by re-reading the event's run id, draw `jitter_secs` via
/// `opendash_db::tasks_ticker::jitter_seconds`, then inside ONE transaction — lock
/// the ticker row ([`lock_ticker_sql`]), call this with the row in `ticker`
/// (`None` when the lock missed), execute the returned [`ClockWrite`]
/// ([`create_ticker_sql`] on `Insert`, binding the row's post-handler clock
/// values, [`SAVE_CLOCK_SQL`] on `Update`), commit — and after commit log
/// [`reconcile_log_line`].
///
/// For create-kinds ([`creates_ticker`]) a missed lock builds the zero-budget
/// create-shape row in `ticker` (the `:238-246` INSERT half of `_lock_ticker`,
/// with `created_by` as the crum user) and the outcome write is `Insert`: one
/// INSERT of the final row instead of Python's INSERT-then-UPDATE — same end
/// state, one round trip, `used` still untouched (always 0 on this path).
#[allow(clippy::too_many_arguments)]
pub fn reconcile(
    ticker: &mut Option<IssueAgentTicker>,
    issue: &ClockIssue<'_>,
    event: &TickerEvent,
    run: Option<&RunEndedRef<'_>>,
    has_active_run: bool,
    now: DateTime<Utc>,
    jitter_secs: f64,
    created_by: Option<Uuid>,
) -> Result<ClockOutcome, ClockError> {
    let kind = event.kind.as_str();
    let created = creates_ticker(kind) && ticker.is_none();
    if created {
        *ticker = Some(new_ticker_row(
            Uuid::new_v4(),
            issue.issue_id,
            now,
            created_by,
        ));
    }
    let mut outcome = match kind {
        k if k == TickerEventKind::ENTERED_BUCKET || k == TickerEventKind::MOVED_STAGE => {
            let row = ticker
                .as_mut()
                .expect("enter/move always has a post-lock row");
            on_enter_or_move(row, issue, event, has_active_run, now, jitter_secs)
        }
        k if k == TickerEventKind::LEFT_BUCKET => {
            on_left_bucket(ticker.as_mut(), event.resume_parent)
        }
        k if k == TickerEventKind::RUN_ENDED => {
            let run = run.ok_or(ClockError::RunEndedWithoutRun)?;
            on_run_ended(ticker.as_mut(), issue, event, run, now, jitter_secs)
        }
        k if k == TickerEventKind::HUMAN_RUN_REQUESTED => {
            let row = ticker
                .as_mut()
                .expect("human_run_requested always has a post-lock row");
            on_human_run_requested(row, issue, event, has_active_run, now, jitter_secs)
        }
        k if k == TickerEventKind::RETICK => on_retick(
            ticker.as_mut(),
            issue,
            event,
            has_active_run,
            now,
            jitter_secs,
        ),
        _ => {
            return Err(ClockError::UnknownEventKind {
                kind: event.kind.clone(),
            });
        }
    };
    if created {
        outcome.write = ClockWrite::Insert;
    }
    Ok(outcome)
}

/// The `:388-396` post-commit log line, byte-verbatim (Python renders bools
/// `True`/`False`): `agent_ticker: reconcile issue=<uuid> event=<kind> ->
/// dispatch_now=<bool> queued=<bool> parked=<bool> reason=<reason>`.
pub fn reconcile_log_line(issue_id: &Uuid, event_kind: &str, decision: &TickerDecision) -> String {
    format!(
        "agent_ticker: reconcile issue={issue_id} event={event_kind} -> dispatch_now={} queued={} parked={} reason={}",
        py_bool(decision.dispatch_now),
        py_bool(decision.queued),
        py_bool(decision.parked),
        decision.reason,
    )
}

// ---------------------------------------------------------------------------
// Thin senders — kept for callers that predate `reconcile`
// ---------------------------------------------------------------------------

/// `arm_ticker` (`scheduling.py:598-606`): human re-engagement without a run —
/// re-time the clock for the current stage if the pool allows, never zeroing
/// `used`. Exactly Python's body — [`reconcile`] of
/// `human_run_requested(want_run=False)` — so a missing row is created, and the
/// write is [`ClockWrite::Insert`] then, [`ClockWrite::Update`] otherwise.
/// Python's `dispatch_immediate` kwarg is a caller-only signal the function
/// ignores (`noqa: ARG001`) — there is no such parameter here.
pub fn arm_ticker(
    ticker: &mut Option<IssueAgentTicker>,
    issue: &ClockIssue<'_>,
    now: DateTime<Utc>,
    jitter_secs: f64,
    created_by: Option<Uuid>,
) -> ClockOutcome {
    let event = TickerEvent::human_run_requested(false, None, "");
    // `has_active_run` is unread: `want_run = false` short-circuits the busy
    // check (`:525`), as in Python. Infallible: the kind is known and
    // `HUMAN_RUN_REQUESTED` needs no run row.
    reconcile(
        ticker,
        issue,
        &event,
        None,
        false,
        now,
        jitter_secs,
        created_by,
    )
    .expect("arm_ticker reconciles")
}

/// `disarm_ticker` (`scheduling.py:608-629`, `3869a226`): stop the clock
/// with `reason` (default `left_ticking_state`, passed by the caller —
/// Rust has no default args). Idempotent. `TERMINAL_SIGNAL` and
/// `STOP_SIGNAL` are refused with [`ClockError::TerminalSignalViaDisarm`]
/// so a prior `CAP_HIT` survives; the default also clears `next_run_at`,
/// a custom reason keeps it; no ticker answers `None` (no write).
/// Returns the row id; the handler executes [`SAVE_CLOCK_SQL`] iff `Some`.
pub fn disarm_ticker(
    ticker: Option<&mut IssueAgentTicker>,
    reason: &str,
) -> Result<Option<Uuid>, ClockError> {
    if reason == TickerDisarmReason::TerminalSignal.as_str()
        || reason == TickerDisarmReason::StopSignal.as_str()
    {
        return Err(ClockError::TerminalSignalViaDisarm);
    }
    let Some(ticker) = ticker else {
        return Ok(None);
    };
    stop_clock(ticker, reason);
    if reason == TickerDisarmReason::LeftTickingState.as_str() {
        ticker.next_run_at = None;
    }
    Ok(Some(ticker.id))
}

/// `maybe_disarm_on_terminal_signal` (`scheduling.py:631-641`,
/// `3869a226`): send `RUN_ENDED` for the run; `true` iff the clock was
/// stopped (reason ends `:stopped`). Historical name — only an explicit
/// `done_payload.stop_ticking` stops the clock (`STOP_SIGNAL`), never the
/// outcome itself. A run with no work item answers `(false, None)`
/// without sending. `run` is the re-read run row; the outcome (when sent)
/// carries the handler's write.
pub fn maybe_disarm_on_terminal_signal(
    ticker: &mut Option<IssueAgentTicker>,
    issue: &ClockIssue<'_>,
    run: &RunEndedRef<'_>,
    work_item: Option<Uuid>,
    now: DateTime<Utc>,
    jitter_secs: f64,
) -> (bool, Option<ClockOutcome>) {
    if work_item.is_none() {
        return (false, None);
    }
    let event = TickerEvent::run_ended(None, None);
    // `has_active_run` is unread on this path (`RUN_ENDED` never checks it);
    // `RUN_ENDED` never creates, so `created_by` is moot. Infallible: the
    // kind is known and the run row is present.
    let outcome = reconcile(
        ticker,
        issue,
        &event,
        Some(run),
        false,
        now,
        jitter_secs,
        None,
    )
    .expect("RUN_ENDED with a run row is infallible");
    let stopped = outcome.decision.reason.ends_with(":stopped");
    (stopped, Some(outcome))
}

/// `reset_ticker_after_comment_and_run` (`scheduling.py:640-647`): Comment & Run /
/// Run AI where the caller dispatches the run itself. Historical name — nothing
/// is *reset* any more (human-started runs are free); re-times the clock if the
/// pool has budget. Same [`reconcile`] event as [`arm_ticker`] under its
/// historical name, so a missing row is created here too.
pub fn reset_ticker_after_comment_and_run(
    ticker: &mut Option<IssueAgentTicker>,
    issue: &ClockIssue<'_>,
    now: DateTime<Utc>,
    jitter_secs: f64,
    created_by: Option<Uuid>,
) -> ClockOutcome {
    let event = TickerEvent::human_run_requested(false, None, "");
    reconcile(
        ticker,
        issue,
        &event,
        None,
        false,
        now,
        jitter_secs,
        created_by,
    )
    .expect("reset_ticker_after_comment_and_run reconciles")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestration::quota_resume::{
        QUOTA_RESUME_GRACE_SECONDS, QUOTA_RESUME_MAX_ATTEMPTS,
    };
    use opendash_db::tasks_ticker::JITTER_FRACTION;
    use serde_json::Value;

    // -- replay scaffolding --------------------------------------------------

    /// The fixture generator's frozen clock (`2026-06-01T12:00Z`).
    fn now() -> DateTime<Utc> {
        "2026-06-01T12:00:00Z".parse().expect("frozen now parses")
    }

    /// Fixed jitter for case replay: fractional (exercises the microsecond
    /// path) and binary-exact (`42.5 * 1e6` needs no rounding).
    const JITTER: f64 = 42.5;

    const TICKER_ID: Uuid = Uuid::from_u128(0x1111_1111_1111_1111_1111_1111_1111_1111);
    const ISSUE_ID: Uuid = Uuid::from_u128(0x2222_2222_2222_2222_2222_2222_2222_2222);
    const ACTOR_ID: Uuid = Uuid::from_u128(0x3333_3333_3333_3333_3333_3333_3333_3333);
    const RUN_ID: Uuid = Uuid::from_u128(0x4444_4444_4444_4444_4444_4444_4444_4444);

    fn fx(name: &str) -> Value {
        let path = format!(
            "{}/../../fixtures/orchestration/fx05_clock/{name}",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(&path).expect("fx05 fixture exists");
        serde_json::from_str(&text).expect("fx05 fixture parses")
    }

    /// Project `FX5`: ticking enabled, pool 10, impl/review/test 10800/3600/7200s.
    fn fx5_policy() -> ProjectClockPolicy {
        ProjectClockPolicy {
            agent_ticking_enabled: Some(true),
            agent_default_max_ticks: Some(10),
            agent_default_interval_seconds: Some(10800),
            agent_review_default_interval_seconds: Some(3600),
            agent_test_default_interval_seconds: Some(7200),
            review_enabled: true,
            test_enabled: true,
        }
    }

    fn in_progress() -> StateRef<'static> {
        StateRef {
            group: "started",
            name: "In Progress",
        }
    }

    fn in_review() -> StateRef<'static> {
        StateRef {
            group: "review",
            name: "In Review",
        }
    }

    fn in_test() -> StateRef<'static> {
        StateRef {
            group: "test",
            name: "In Test",
        }
    }

    fn done_state() -> StateRef<'static> {
        StateRef {
            group: "completed",
            name: "Done",
        }
    }

    /// The auto-pause parking state (`backlog` group per migration `0128`).
    fn paused_state() -> StateRef<'static> {
        StateRef {
            group: "backlog",
            name: "Paused",
        }
    }

    fn clock_issue(
        state: Option<StateRef<'static>>,
        policy: ProjectClockPolicy,
    ) -> ClockIssue<'static> {
        ClockIssue {
            issue_id: ISSUE_ID,
            state,
            policy,
        }
    }

    /// Build a ticker row from a fixture before/after object. Actor emails map
    /// to [`ACTOR_ID`] and `run-E*` labels to [`RUN_ID`] — the replay pins
    /// presence + equality, never the label text.
    fn ticker_from(row: &Value) -> IssueAgentTicker {
        IssueAgentTicker {
            id: TICKER_ID,
            created_at: now(),
            updated_at: now(),
            created_by_id: None,
            updated_by_id: None,
            deleted_at: None,
            issue_id: ISSUE_ID,
            used: row["used"].as_i64().expect("used") as i32,
            granted: row["granted"].as_i64().expect("granted") as i32,
            waited: row["waited"].as_i64().expect("waited") as i32,
            user_disabled: row["user_disabled"].as_bool().expect("user_disabled"),
            next_run_at: row["next_run_at"]
                .as_str()
                .map(|s| s.parse().expect("next_run_at parses")),
            last_tick_at: None,
            enabled: row["enabled"].as_bool().expect("enabled"),
            disarm_reason: row["disarm_reason"]
                .as_str()
                .expect("disarm_reason")
                .to_string(),
            pending_entry: row["pending_entry"].as_bool().expect("pending_entry"),
            pending_entry_free: row["pending_entry_free"]
                .as_bool()
                .expect("pending_entry_free"),
            pending_entry_actor_id: if row["pending_entry_actor"].is_null() {
                None
            } else {
                Some(ACTOR_ID)
            },
            pending_entry_trigger: row["pending_entry_trigger"]
                .as_str()
                .expect("pending_entry_trigger")
                .to_string(),
            resume_parent_run_id: if row["resume_parent_run"].is_null() {
                None
            } else {
                Some(RUN_ID)
            },
        }
    }

    /// The after-row, field for field — except `next_run_at`, which the caller
    /// passes explicitly (retime stamps pin the cadence window against the
    /// fixture plus exact math at fixed jitter, never the fixture's RNG-drawn
    /// stamp; see the module docs).
    #[allow(clippy::too_many_arguments)]
    fn assert_row(
        ticker: &IssueAgentTicker,
        expected: &Value,
        expected_next: Option<DateTime<Utc>>,
        ctx: &str,
    ) {
        assert_eq!(
            ticker.used,
            expected["used"].as_i64().expect("used") as i32,
            "{ctx}: used"
        );
        assert_eq!(
            ticker.granted,
            expected["granted"].as_i64().expect("granted") as i32,
            "{ctx}: granted"
        );
        assert_eq!(
            ticker.waited,
            expected["waited"].as_i64().expect("waited") as i32,
            "{ctx}: waited"
        );
        assert_eq!(
            ticker.user_disabled,
            expected["user_disabled"].as_bool().expect("user_disabled"),
            "{ctx}: user_disabled"
        );
        assert_eq!(
            ticker.enabled,
            expected["enabled"].as_bool().expect("enabled"),
            "{ctx}: enabled"
        );
        assert_eq!(
            ticker.disarm_reason,
            expected["disarm_reason"].as_str().expect("disarm_reason"),
            "{ctx}: disarm_reason"
        );
        assert_eq!(ticker.next_run_at, expected_next, "{ctx}: next_run_at");
        assert_eq!(ticker.last_tick_at, None, "{ctx}: last_tick_at");
        assert_eq!(
            ticker.pending_entry,
            expected["pending_entry"].as_bool().expect("pending_entry"),
            "{ctx}: pending_entry"
        );
        assert_eq!(
            ticker.pending_entry_free,
            expected["pending_entry_free"]
                .as_bool()
                .expect("pending_entry_free"),
            "{ctx}: pending_entry_free"
        );
        let expected_actor = if expected["pending_entry_actor"].is_null() {
            None
        } else {
            Some(ACTOR_ID)
        };
        assert_eq!(
            ticker.pending_entry_actor_id, expected_actor,
            "{ctx}: pending_entry_actor"
        );
        assert_eq!(
            ticker.pending_entry_trigger,
            expected["pending_entry_trigger"]
                .as_str()
                .expect("pending_entry_trigger"),
            "{ctx}: pending_entry_trigger"
        );
        let expected_resume = if expected["resume_parent_run"].is_null() {
            None
        } else {
            Some(RUN_ID)
        };
        assert_eq!(
            ticker.resume_parent_run_id, expected_resume,
            "{ctx}: resume_parent_run"
        );
    }

    fn assert_decision(
        decision: &TickerDecision,
        expected: &Value,
        ticker: Option<Uuid>,
        ctx: &str,
    ) {
        assert_eq!(
            decision.dispatch_now,
            expected["dispatch_now"].as_bool().expect("dispatch_now"),
            "{ctx}: dispatch_now"
        );
        assert_eq!(
            decision.queued,
            expected["queued"].as_bool().expect("queued"),
            "{ctx}: queued"
        );
        assert_eq!(
            decision.parked,
            expected["parked"].as_bool().expect("parked"),
            "{ctx}: parked"
        );
        assert_eq!(
            decision.granted,
            expected["granted"].as_bool().expect("granted"),
            "{ctx}: granted"
        );
        assert_eq!(
            decision.reason,
            expected["reason"].as_str().expect("reason"),
            "{ctx}: reason"
        );
        assert_eq!(decision.ticker, ticker, "{ctx}: decision.ticker");
    }

    /// Our retime stamp at fixed jitter, and the fixture's RNG-drawn stamp in
    /// the same stage's cadence window.
    fn assert_retimed(fixture_ts: &str, interval: i64, actual: Option<DateTime<Utc>>, ctx: &str) {
        let expected = now()
            + chrono::Duration::seconds(interval)
            + chrono::Duration::microseconds(42_500_000);
        assert_eq!(actual, Some(expected), "{ctx}: retimed stamp");
        let fixture: DateTime<Utc> = fixture_ts.parse().expect("fixture ts parses");
        let lo = now() + chrono::Duration::seconds(interval);
        let width = chrono::Duration::microseconds(interval * 1_000_000 / 10);
        assert_eq!(JITTER_FRACTION, 0.1, "window width is JITTER_FRACTION");
        assert!(
            fixture >= lo && fixture < lo + width,
            "{ctx}: fixture {fixture} not in [{lo}, {})",
            lo + width
        );
    }

    fn fixture_ts(row: &Value) -> &str {
        row["next_run_at"].as_str().expect("fixture next_run_at")
    }

    // -- SQL shapes + field lists --------------------------------------------

    #[test]
    fn clock_fields_match_p9_in_order() {
        let golden = fx("clock_primitives.golden.json");
        let expected = golden["primitives"]["P9_clock_fields"]["_TICKER_CLOCK_FIELDS"]
            .as_array()
            .expect("P9 list");
        let actual: Vec<Value> = TICKER_CLOCK_FIELDS
            .iter()
            .map(|f| Value::String(f.to_string()))
            .collect();
        assert_eq!(actual, *expected);
        assert_eq!(TICKER_CLOCK_FIELDS.len(), 10);
        assert!(
            !TICKER_CLOCK_FIELDS.contains(&"used"),
            "reconcile never writes used"
        );
    }

    #[test]
    fn lock_sql_pins_select_for_update_shape() {
        let sql = lock_ticker_sql();
        assert_eq!(
            sql,
            format!(
                "SELECT {} FROM issue_agent_ticker WHERE issue_id = :issue_id AND deleted_at IS NULL ORDER BY id ASC LIMIT 1 FOR UPDATE",
                TICKER_COLUMNS.join(", ")
            )
        );
        assert_eq!(TICKER_COLUMNS.len(), 20);
        assert_eq!(LOCK_TICKER_PARAMS, &["issue_id"]);
    }

    #[test]
    fn create_sql_pins_final_row_placeholders() {
        let sql = create_ticker_sql();
        let columns = sql
            .strip_prefix("INSERT INTO issue_agent_ticker (")
            .expect("insert prefix");
        let end = columns.find(") VALUES (").expect("values sep");
        let listed: Vec<&str> = columns[..end].split(", ").collect();
        assert_eq!(listed, TICKER_COLUMNS);
        let values = &columns[end + ") VALUES (".len()..columns.len() - 1];
        let bound: Vec<&str> = values.split(", ").collect();
        // One value per column (COLUMNS order): the two `:now` stamps, the
        // crum-or-NULL creator, NULL audit/future stamps, handler ids, the
        // zero budget no create-path handler can change, `FALSE` for the
        // never-mutated user switch — and placeholders for every clock value
        // the handler may have mutated (the INSERT persists the final row).
        assert_eq!(
            bound,
            [
                ":now",
                ":now",
                ":created_by_id",
                "NULL",
                "NULL",
                ":id",
                ":issue_id",
                "0",
                "0",
                "0",
                "FALSE",
                ":next_run_at",
                "NULL",
                ":enabled",
                ":disarm_reason",
                ":pending_entry",
                ":pending_entry_free",
                ":pending_entry_actor_id",
                ":pending_entry_trigger",
                ":resume_parent_run_id"
            ]
        );
        assert_eq!(
            CREATE_TICKER_PARAMS,
            &[
                "now",
                "created_by_id",
                "id",
                "issue_id",
                "next_run_at",
                "enabled",
                "disarm_reason",
                "pending_entry",
                "pending_entry_free",
                "pending_entry_actor_id",
                "pending_entry_trigger",
                "resume_parent_run_id"
            ]
        );
    }

    fn sql_bool(value: bool) -> String {
        if value {
            "TRUE".to_string()
        } else {
            "FALSE".to_string()
        }
    }

    /// Bind a post-handler row to the INSERT's VALUES list the way the handler
    /// binds it: placeholders resolve from the row, literals stay as written.
    /// Timestamps render as `ts:<rfc3339>` (or `NULL`) so presence is pinned
    /// without pinning CPython's RNG-drawn stamp.
    fn bind_create_row(row: &IssueAgentTicker) -> Vec<String> {
        let sql = create_ticker_sql();
        let start = sql.find(") VALUES (").expect("values sep") + ") VALUES (".len();
        let bound: Vec<&str> = sql[start..sql.len() - 1].split(", ").collect();
        assert_eq!(bound.len(), TICKER_COLUMNS.len(), "one value per column");
        bound
            .iter()
            .map(|value| match *value {
                ":now" => "now".to_string(),
                ":created_by_id" => row
                    .created_by_id
                    .map(|id| id.to_string())
                    .unwrap_or("NULL".to_string()),
                ":id" => row.id.to_string(),
                ":issue_id" => row.issue_id.to_string(),
                ":next_run_at" => row
                    .next_run_at
                    .map(|ts| format!("ts:{}", ts.to_rfc3339()))
                    .unwrap_or("NULL".to_string()),
                ":enabled" => sql_bool(row.enabled),
                ":disarm_reason" => format!("'{}'", row.disarm_reason),
                ":pending_entry" => sql_bool(row.pending_entry),
                ":pending_entry_free" => sql_bool(row.pending_entry_free),
                ":pending_entry_actor_id" => row
                    .pending_entry_actor_id
                    .map(|id| id.to_string())
                    .unwrap_or("NULL".to_string()),
                ":pending_entry_trigger" => format!("'{}'", row.pending_entry_trigger),
                ":resume_parent_run_id" => row
                    .resume_parent_run_id
                    .map(|id| id.to_string())
                    .unwrap_or("NULL".to_string()),
                literal => literal.to_string(),
            })
            .collect()
    }

    #[test]
    fn created_row_insert_persists_final_shape() {
        // Every created E-case, bound to the INSERT as the handler binds it:
        // the persisted row must equal the fixture after-row. A clock value
        // left as a create-shape literal here would strand the clock (disabled
        // / unarmed) while the decision says dispatch-now / queued.
        let golden = fx("reconcile.enter_move.before_after.json");
        let cases = [
            (
                "E1_human_enter_no_ticker",
                TickerEvent::entered_bucket(None, None, true, None),
                in_progress(),
                fx5_policy(),
                false,
            ),
            (
                "E2_human_enter_busy",
                TickerEvent::entered_bucket(None, None, true, Some(ACTOR_ID)),
                in_progress(),
                fx5_policy(),
                true,
            ),
            (
                "E6_human_move_project_disabled",
                TickerEvent::entered_bucket(None, None, true, None),
                in_progress(),
                ProjectClockPolicy {
                    agent_ticking_enabled: Some(false),
                    ..fx5_policy()
                },
                false,
            ),
            (
                "E10_move_remembers_resume_parent",
                TickerEvent::moved_stage(None, Some(RUN_ID), true, None),
                in_review(),
                fx5_policy(),
                false,
            ),
        ];
        for (name, event, state, policy, busy) in cases {
            let case = &golden["cases"][name];
            assert!(case["before"].is_null(), "{name}: created case");
            let issue = clock_issue(Some(state), policy);
            let mut slot: Option<IssueAgentTicker> = None;
            let outcome = reconcile(&mut slot, &issue, &event, None, busy, now(), JITTER, None)
                .expect("known kind reconciles");
            assert_eq!(outcome.write, ClockWrite::Insert, "{name}: write");
            let row = slot.as_ref().expect("created row survives");
            let after = &case["after"];
            let bound = bind_create_row(row);
            let expected = vec![
                "now".to_string(),
                "now".to_string(),
                "NULL".to_string(),
                "NULL".to_string(),
                "NULL".to_string(),
                row.id.to_string(),
                row.issue_id.to_string(),
                after["used"].to_string(),
                after["granted"].to_string(),
                after["waited"].to_string(),
                sql_bool(after["user_disabled"].as_bool().expect("user_disabled")),
                row.next_run_at
                    .map(|ts| format!("ts:{}", ts.to_rfc3339()))
                    .unwrap_or("NULL".to_string()),
                "NULL".to_string(),
                sql_bool(after["enabled"].as_bool().expect("enabled")),
                format!("'{}'", after["disarm_reason"].as_str().expect("reason")),
                sql_bool(after["pending_entry"].as_bool().expect("pending")),
                sql_bool(after["pending_entry_free"].as_bool().expect("free")),
                row.pending_entry_actor_id
                    .map(|id| id.to_string())
                    .unwrap_or("NULL".to_string()),
                format!(
                    "'{}'",
                    after["pending_entry_trigger"].as_str().expect("trigger")
                ),
                row.resume_parent_run_id
                    .map(|id| id.to_string())
                    .unwrap_or("NULL".to_string()),
            ];
            assert_eq!(bound, expected, "{name}: INSERT persists the final row");
        }
    }

    #[test]
    fn save_sql_projects_clock_fields_in_meta_order() {
        let set = SAVE_CLOCK_SQL
            .strip_prefix("UPDATE issue_agent_ticker SET ")
            .expect("update prefix");
        let end = set.find(" WHERE id = :id").expect("where pk");
        let assigned: Vec<&str> = set[..end].split(", ").collect();
        // Django `_meta` field order (COLUMNS filtered to the clock fields),
        // FK fields as attnames — not `update_fields` order.
        let expected: Vec<String> = TICKER_COLUMNS
            .iter()
            .filter(|c| {
                let field = c.strip_suffix("_id").unwrap_or(c);
                TICKER_CLOCK_FIELDS.contains(c) || TICKER_CLOCK_FIELDS.contains(&field)
            })
            .map(|c| format!("{c} = :{c}"))
            .collect();
        assert_eq!(assigned, expected);
        assert_eq!(assigned.len(), 10);
        assert!(
            !SAVE_CLOCK_SQL.contains("used"),
            "reconcile never writes used"
        );
        assert_eq!(
            SAVE_CLOCK_PARAMS,
            &[
                "updated_at",
                "granted",
                "next_run_at",
                "enabled",
                "disarm_reason",
                "pending_entry",
                "pending_entry_free",
                "pending_entry_actor_id",
                "pending_entry_trigger",
                "resume_parent_run_id",
                "id"
            ]
        );
    }

    // -- primitive goldens ---------------------------------------------------

    #[test]
    fn lock_create_shape_matches_p1() {
        let golden = fx("clock_primitives.golden.json");
        let after = &golden["primitives"]["P1_lock_create_shape"]["after"];
        let row = new_ticker_row(TICKER_ID, ISSUE_ID, now(), None);
        assert_row(&row, after, None, "P1");
        assert_eq!(row.issue_id, ISSUE_ID, "P1: issue rebound");
        assert_eq!(row.created_by_id, None, "P1: no crum user");
        assert_eq!(row.updated_by_id, None, "P1: updated_by NULL on create");
    }

    #[test]
    fn compute_next_run_at_pins_p10_math() {
        // Exact math at fixed jitter (binary-exact fractions only).
        assert_eq!(
            compute_next_run_at(10800, now(), 0.0),
            now() + chrono::Duration::seconds(10800)
        );
        assert_eq!(
            compute_next_run_at(10800, now(), 42.5),
            now() + chrono::Duration::seconds(10800) + chrono::Duration::microseconds(42_500_000)
        );
        assert_eq!(
            compute_next_run_at(3600, now(), 0.25),
            now() + chrono::Duration::seconds(3600) + chrono::Duration::microseconds(250_000)
        );
        // P10: the fixture stamp sits in the drawn window (the draw itself is
        // CPython's stream, unreproducible by design).
        let golden = fx("clock_primitives.golden.json");
        let stamp = golden["primitives"]["P10_compute_next_run_at"]["interval_10800"]
            .as_str()
            .expect("P10 stamp");
        let fixture: DateTime<Utc> = stamp.parse().expect("P10 parses");
        let lo = now() + chrono::Duration::seconds(10800);
        assert!(
            fixture >= lo && fixture < lo + chrono::Duration::seconds(1080),
            "P10 window"
        );
    }

    #[test]
    fn retime_resolves_per_stage_cadence_p4() {
        let golden = fx("clock_primitives.golden.json");
        for (case, state, interval) in [
            ("P4_retime_impl", in_progress(), 10800),
            ("P4_retime_review", in_review(), 3600),
            (
                "P4_retime_test",
                StateRef {
                    group: "test",
                    name: "In Test",
                },
                7200,
            ),
        ] {
            let after = &golden["primitives"][case]["after"];
            let issue = clock_issue(Some(state), fx5_policy());
            let mut ticker = ticker_from(after);
            // Reset the clock half so the retime is observable; budget survives.
            ticker.enabled = false;
            ticker.next_run_at = None;
            retime_clock(&mut ticker, &issue, now(), JITTER);
            assert!(ticker.enabled, "{case}: armed");
            assert_eq!(ticker.disarm_reason, "", "{case}: armed string");
            assert_row(
                &ticker,
                after,
                Some(compute_next_run_at(interval, now(), JITTER)),
                case,
            );
            assert_retimed(fixture_ts(after), interval, ticker.next_run_at, case);
        }
    }

    #[test]
    fn retime_spent_and_disabled_p5_p6() {
        let golden = fx("clock_primitives.golden.json");
        // P5: spent pool stops with POOL_SPENT, next_run_at kept (was None).
        let case = &golden["primitives"]["P5_retime_spent_pool"];
        let issue = clock_issue(Some(in_progress()), fx5_policy());
        let mut ticker = ticker_from(&case["before"]);
        retime_clock(&mut ticker, &issue, now(), JITTER);
        assert_row(&ticker, &case["after"], None, "P5");
        // P6a: user switch stamps USER_DISABLED.
        let case = &golden["primitives"]["P6a_retime_user_disabled"];
        let mut ticker = ticker_from(&case["before"]);
        retime_clock(&mut ticker, &issue, now(), JITTER);
        assert_row(&ticker, &case["after"], None, "P6a");
        // P6b: project switch stamps the empty reason (stopped, not armed).
        let case = &golden["primitives"]["P6b_retime_project_disabled"];
        let mut disabled = fx5_policy();
        disabled.agent_ticking_enabled = Some(false);
        let issue = clock_issue(Some(in_progress()), disabled);
        let mut ticker = ticker_from(&case["before"]);
        retime_clock(&mut ticker, &issue, now(), JITTER);
        assert_row(&ticker, &case["after"], None, "P6b");
    }

    #[test]
    fn queue_free_vs_counting_p7() {
        let golden = fx("clock_primitives.golden.json");
        // P7a: a free entry remembers actor + trigger, next_run_at = now.
        let after = &golden["primitives"]["P7a_queue_free"]["after"];
        let mut ticker = ticker_from(after);
        ticker.enabled = false;
        ticker.pending_entry = false;
        queue_entry(&mut ticker, now(), true, Some(ACTOR_ID), "run_ai");
        assert_row(&ticker, after, Some(now()), "P7a");
        // P7b: a counting entry clears both even when handed them.
        let after = &golden["primitives"]["P7b_queue_counting"]["after"];
        let mut ticker = ticker_from(after);
        ticker.enabled = false;
        ticker.pending_entry = false;
        queue_entry(&mut ticker, now(), false, Some(ACTOR_ID), "run_ai");
        assert_row(&ticker, after, Some(now()), "P7b");
    }

    #[test]
    fn stop_clock_keeps_next_run_at_p8() {
        let golden = fx("clock_primitives.golden.json");
        let case = &golden["primitives"]["P8_stop_clock"];
        let mut ticker = ticker_from(&case["before"]);
        stop_clock(&mut ticker, TickerDisarmReason::CapHit.as_str());
        let kept: DateTime<Utc> = fixture_ts(&case["before"]).parse().expect("before ts");
        assert_row(&ticker, &case["after"], Some(kept), "P8");
    }

    #[test]
    fn paused_allowed_and_pool_checks() {
        assert!(is_paused_state(Some(&paused_state())));
        assert!(!is_paused_state(Some(&in_progress())));
        assert!(!is_paused_state(None));
        assert!(project_ticking_enabled(&fx5_policy()));
        assert!(
            project_ticking_enabled(&ProjectClockPolicy::default()),
            "getattr default true"
        );
        let mut off = fx5_policy();
        off.agent_ticking_enabled = Some(false);
        assert!(!project_ticking_enabled(&off));
        assert_eq!(pool_size(&fx5_policy()), 10);
        assert_eq!(pool_size(&ProjectClockPolicy::default()), 10);
        assert_eq!(
            pool_size(&ProjectClockPolicy {
                agent_default_max_ticks: Some(-1),
                ..Default::default()
            }),
            -1
        );
        let row = new_ticker_row(TICKER_ID, ISSUE_ID, now(), None);
        assert!(clock_allowed(&row, &fx5_policy()));
        let mut disabled = row.clone();
        disabled.user_disabled = true;
        assert!(!clock_allowed(&disabled, &fx5_policy()));
        assert!(!clock_allowed(&row, &off));
        // Cadence falls back to the impl pair outside the registry.
        assert_eq!(
            effective_interval_seconds(Some(&in_progress()), &fx5_policy()),
            10800
        );
        assert_eq!(
            effective_interval_seconds(Some(&in_review()), &fx5_policy()),
            3600
        );
        assert_eq!(
            effective_interval_seconds(Some(&done_state()), &fx5_policy()),
            10800
        );
        assert_eq!(effective_interval_seconds(None, &fx5_policy()), 10800);
    }

    // -- enter/move table ----------------------------------------------------

    /// Run one enter/move case through `reconcile` and pin decision + after-row + write.
    #[allow(clippy::too_many_arguments)]
    fn replay_enter_move(
        name: &str,
        event: &TickerEvent,
        state: StateRef<'static>,
        policy: ProjectClockPolicy,
        busy: bool,
        expected_write: ClockWrite,
        expected_next: Option<DateTime<Utc>>,
    ) {
        let golden = fx("reconcile.enter_move.before_after.json");
        let case = &golden["cases"][name];
        let issue = clock_issue(Some(state), policy);
        let mut slot = if case["before"].is_null() {
            None
        } else {
            Some(ticker_from(&case["before"]))
        };
        let outcome = reconcile(&mut slot, &issue, event, None, busy, now(), JITTER, None)
            .expect("known kind reconciles");
        let row = slot.as_ref().expect("enter/move always leaves a row");
        assert_eq!(outcome.write, expected_write, "{name}: write");
        assert_decision(&outcome.decision, &case["decision"], Some(row.id), name);
        assert_row(row, &case["after"], expected_next, name);
        if case["before"].is_null() {
            assert_eq!(row.issue_id, ISSUE_ID, "{name}: created for this issue");
            assert_eq!(row.created_by_id, None, "{name}: no crum user");
        } else {
            assert_eq!(row.id, TICKER_ID, "{name}: same row rebound");
        }
    }

    #[test]
    fn enter_move_table_replays_e1_e11() {
        let retimed = |interval: i64| Some(compute_next_run_at(interval, now(), JITTER));
        // E1: human enter, no ticker → dispatch-now + armed (created).
        replay_enter_move(
            "E1_human_enter_no_ticker",
            &TickerEvent::entered_bucket(None, None, true, None),
            in_progress(),
            fx5_policy(),
            false,
            ClockWrite::Insert,
            retimed(10800),
        );
        // E2: human enter while busy → free entry queued with actor + trigger.
        replay_enter_move(
            "E2_human_enter_busy",
            &TickerEvent::entered_bucket(None, None, true, Some(ACTOR_ID)),
            in_progress(),
            fx5_policy(),
            true,
            ClockWrite::Insert,
            Some(now()),
        );
        // E3: human move, no run wanted → retimed.
        replay_enter_move(
            "E3_human_move_no_run_wanted",
            &TickerEvent::moved_stage(None, None, false, None),
            in_progress(),
            fx5_policy(),
            false,
            ClockWrite::Update,
            retimed(10800),
        );
        // E4: human move into a spent pool → dispatch-now + POOL_SPENT stop.
        replay_enter_move(
            "E4_human_move_spent_pool",
            &TickerEvent::moved_stage(None, None, true, None),
            in_progress(),
            fx5_policy(),
            false,
            ClockWrite::Update,
            None,
        );
        // E5: user-disabled → dispatch-now + USER_DISABLED stop.
        replay_enter_move(
            "E5_human_move_user_disabled",
            &TickerEvent::entered_bucket(None, None, true, None),
            in_progress(),
            fx5_policy(),
            false,
            ClockWrite::Update,
            None,
        );
        // E6: project-disabled (FX5B) → dispatch-now + stopped, empty reason.
        let mut fx5b = fx5_policy();
        fx5b.agent_ticking_enabled = Some(false);
        replay_enter_move(
            "E6_human_move_project_disabled",
            &TickerEvent::entered_bucket(None, None, true, None),
            in_progress(),
            fx5b,
            false,
            ClockWrite::Insert,
            None,
        );
        // E7: agent move with budget → counting entry queued.
        replay_enter_move(
            "E7_agent_move_budget",
            &TickerEvent::moved_stage(Some(RUN_ID), None, true, None),
            in_progress(),
            fx5_policy(),
            false,
            ClockWrite::Update,
            Some(now()),
        );
        // E8: agent move, pool spent → parked.
        replay_enter_move(
            "E8_agent_move_pool_spent",
            &TickerEvent::moved_stage(Some(RUN_ID), None, true, None),
            in_progress(),
            fx5_policy(),
            false,
            ClockWrite::Update,
            None,
        );
        // E9: agent move while user-disabled → ticking-disabled.
        replay_enter_move(
            "E9_agent_move_disabled",
            &TickerEvent::moved_stage(Some(RUN_ID), None, true, None),
            in_progress(),
            fx5_policy(),
            false,
            ClockWrite::Update,
            None,
        );
        // E10: cross-stage move captures the resume parent; review cadence.
        replay_enter_move(
            "E10_move_remembers_resume_parent",
            &TickerEvent::moved_stage(None, Some(RUN_ID), true, None),
            in_review(),
            fx5_policy(),
            false,
            ClockWrite::Insert,
            retimed(3600),
        );
        // E11: a human move clears `stop_signal` exactly as it cleared
        // `terminal_signal` (`3869a226`).
        replay_enter_move(
            "E11_human_move_rearms_stop_signal",
            &TickerEvent::moved_stage(None, None, false, None),
            in_review(),
            fx5_policy(),
            false,
            ClockWrite::Update,
            retimed(3600),
        );
        // Retime cadence windows against the fixture stamps.
        let golden = fx("reconcile.enter_move.before_after.json");
        for (name, interval) in [
            ("E1_human_enter_no_ticker", 10800),
            ("E3_human_move_no_run_wanted", 10800),
            ("E10_move_remembers_resume_parent", 3600),
            ("E11_human_move_rearms_stop_signal", 3600),
        ] {
            let after = &golden["cases"][name]["after"];
            assert_retimed(
                fixture_ts(after),
                interval,
                Some(compute_next_run_at(interval, now(), JITTER)),
                name,
            );
        }
        assert_eq!(
            golden["cases"].as_object().expect("cases").len(),
            11,
            "all E cases replayed"
        );
    }

    // -- left-bucket table ---------------------------------------------------

    #[test]
    fn left_bucket_table_replays_l1_l2() {
        let golden = fx("reconcile.left_bucket.before_after.json");
        // L1: dormant with the pool kept (used/granted survive, next cleared).
        let case = &golden["cases"]["L1_left_bucket_dormant_keeps_pool"];
        let issue = clock_issue(Some(done_state()), fx5_policy());
        let mut slot = Some(ticker_from(&case["before"]));
        let outcome = reconcile(
            &mut slot,
            &issue,
            &TickerEvent::left_bucket(),
            None,
            false,
            now(),
            JITTER,
            None,
        )
        .expect("known kind reconciles");
        let row = slot.as_ref().expect("L1 leaves a row");
        assert_eq!(outcome.write, ClockWrite::Update, "L1: write");
        assert_decision(&outcome.decision, &case["decision"], Some(TICKER_ID), "L1");
        assert_row(row, &case["after"], None, "L1");
        // L2: no ticker is a no-op.
        let case = &golden["cases"]["L2_left_bucket_no_ticker"];
        let mut slot: Option<IssueAgentTicker> = None;
        let outcome = reconcile(
            &mut slot,
            &issue,
            &TickerEvent::left_bucket(),
            None,
            false,
            now(),
            JITTER,
            None,
        )
        .expect("known kind reconciles");
        assert_eq!(outcome.write, ClockWrite::None, "L2: write");
        assert_decision(&outcome.decision, &case["decision"], None, "L2");
        assert!(slot.is_none(), "L2: no row created");
        assert_eq!(
            golden["cases"].as_object().expect("cases").len(),
            2,
            "all L cases replayed"
        );
    }

    // -- run-ended table -----------------------------------------------------

    /// Run one run-ended case through `reconcile` and pin decision + after-row + write.
    #[allow(clippy::too_many_arguments)]
    fn replay_run_ended(
        name: &str,
        state: StateRef<'static>,
        run: &RunEndedRef<'_>,
        outcome: Option<&str>,
        expected_write: ClockWrite,
        expected_next: Option<DateTime<Utc>>,
    ) {
        let golden = fx("reconcile.run_ended.before_after.json");
        let case = &golden["cases"][name];
        let issue = clock_issue(Some(state), fx5_policy());
        let mut slot = if case["before"].is_null() {
            None
        } else {
            Some(ticker_from(&case["before"]))
        };
        let event = TickerEvent::run_ended(Some(RUN_ID), outcome);
        let outcome = reconcile(
            &mut slot,
            &issue,
            &event,
            Some(run),
            false,
            now(),
            JITTER,
            None,
        )
        .expect("known kind reconciles");
        assert_eq!(outcome.write, expected_write, "{name}: write");
        match slot.as_ref() {
            None => assert_decision(&outcome.decision, &case["decision"], None, name),
            Some(row) => {
                assert_decision(&outcome.decision, &case["decision"], Some(TICKER_ID), name);
                assert_row(row, &case["after"], expected_next, name);
            }
        }
    }

    #[test]
    fn run_ended_table_replays_r1_r8() {
        let completed_review = RunEndedRef {
            status: AgentRunStatus::Completed,
            phase_kind: "review",
            done_payload: None,
            failure_reason: "",
            error: "",
            thread_id: "",
            failure_streak: 0,
        };
        let completed_coding = RunEndedRef {
            status: AgentRunStatus::Completed,
            phase_kind: "coding-task",
            done_payload: None,
            failure_reason: "",
            error: "",
            thread_id: "",
            failure_streak: 0,
        };
        let completed_test = RunEndedRef {
            status: AgentRunStatus::Completed,
            phase_kind: "test",
            done_payload: None,
            failure_reason: "",
            error: "",
            thread_id: "",
            failure_streak: 0,
        };
        let stop_flag = serde_json::json!({"stop_ticking": true});
        let stop_review = RunEndedRef {
            status: AgentRunStatus::Completed,
            phase_kind: "review",
            done_payload: Some(&stop_flag),
            failure_reason: "",
            error: "",
            thread_id: "",
            failure_streak: 0,
        };
        let stop_coding = RunEndedRef {
            status: AgentRunStatus::Completed,
            phase_kind: "coding-task",
            done_payload: Some(&stop_flag),
            failure_reason: "",
            error: "",
            thread_id: "",
            failure_streak: 0,
        };
        let false_flag = serde_json::json!({"stop_ticking": false});
        let no_stop_coding = RunEndedRef {
            status: AgentRunStatus::Completed,
            phase_kind: "coding-task",
            done_payload: Some(&false_flag),
            failure_reason: "",
            error: "",
            thread_id: "",
            failure_streak: 0,
        };
        // R1 × 5: outcomes are informational — every outcome without the
        // flag keeps ticking (`3869a226`).
        let kept = Some(now());
        for (name, outcome) in [
            ("R1_done_keeps_ticking", "done"),
            ("R1_blocked_keeps_ticking", "blocked"),
            ("R1_waiting_on_human_keeps_ticking", "waiting_on_human"),
            ("R1_progressed_keeps_ticking", "progressed"),
            (
                "R1_waiting_on_external_keeps_ticking",
                "waiting_on_external",
            ),
        ] {
            replay_run_ended(
                name,
                in_review(),
                &completed_review,
                Some(outcome),
                ClockWrite::None,
                kept,
            );
        }
        // R1t: same in the test stage.
        replay_run_ended(
            "R1t_test_stage_done_keeps_ticking",
            in_test(),
            &completed_test,
            Some("done"),
            ClockWrite::None,
            kept,
        );
        // R1s × 5: the flag stops the clock with any outcome (STOP_SIGNAL,
        // next_run_at kept).
        for (name, outcome) in [
            ("R1s_stop_done", "done"),
            ("R1s_stop_blocked", "blocked"),
            ("R1s_stop_waiting_on_human", "waiting_on_human"),
            ("R1s_stop_progressed", "progressed"),
            ("R1s_stop_waiting_on_external", "waiting_on_external"),
        ] {
            replay_run_ended(
                name,
                in_review(),
                &stop_review,
                Some(outcome),
                ClockWrite::Update,
                kept,
            );
        }
        // R1f: `stop_ticking: false` is not a stop (impl cadence re-arms
        // the dateless clock, as R2 does).
        let rearmed = Some(compute_next_run_at(10800, now(), JITTER));
        replay_run_ended(
            "R1f_stop_false_keeps_ticking",
            in_progress(),
            &no_stop_coding,
            Some("done"),
            ClockWrite::Update,
            rearmed,
        );
        // R2 × 2: continuing outcomes re-arm a dateless clock (impl cadence).
        for (name, outcome) in [
            ("R2_continuing_progressed", "progressed"),
            ("R2_continuing_waiting_on_external", "waiting_on_external"),
        ] {
            replay_run_ended(
                name,
                in_progress(),
                &completed_coding,
                Some(outcome),
                ClockWrite::Update,
                rearmed,
            );
        }
        // R2c: continuing with next_run_at set → untouched, no save.
        replay_run_ended(
            "R2c_continuing_keeps_next_run_at",
            in_progress(),
            &completed_coding,
            Some("progressed"),
            ClockWrite::None,
            kept,
        );
        // R3: the kind guard — a coding run's signal, `stop_ticking`
        // included, must not stop the review clock; the queued next-stage
        // entry survives.
        replay_run_ended(
            "R3_stage_moved_on_guard",
            in_review(),
            &stop_coding,
            Some("done"),
            ClockWrite::None,
            kept,
        );
        // R4a: completed coding-task without yield → progressed (kept ticking).
        replay_run_ended(
            "R4a_no_yield_completed_coding",
            in_progress(),
            &completed_coding,
            None,
            ClockWrite::None,
            kept,
        );
        // R4b: completed review without yield → progressed (kept ticking).
        replay_run_ended(
            "R4b_no_yield_completed_review",
            in_review(),
            &completed_review,
            None,
            ClockWrite::None,
            kept,
        );
        // R4b2: completed test without yield → progressed (kept ticking).
        replay_run_ended(
            "R4b2_no_yield_completed_test",
            in_test(),
            &completed_test,
            None,
            ClockWrite::None,
            kept,
        );
        // R4c: paused_awaiting_input without payload → waiting_on_human,
        // informational — kept ticking. The fixture does not pin the run
        // kind; `""` (the model default) passes the guard via the falsy
        // branch.
        let paused = RunEndedRef {
            status: AgentRunStatus::PausedAwaitingInput,
            phase_kind: "",
            done_payload: None,
            failure_reason: "",
            error: "",
            thread_id: "",
            failure_streak: 0,
        };
        replay_run_ended(
            "R4c_no_yield_paused_awaiting",
            in_progress(),
            &paused,
            None,
            ClockWrite::None,
            kept,
        );
        // R4d: failed without payload → progressed (a crash never stops).
        let failed = RunEndedRef {
            status: AgentRunStatus::Failed,
            phase_kind: "",
            done_payload: None,
            failure_reason: "",
            error: "",
            thread_id: "",
            failure_streak: 0,
        };
        replay_run_ended(
            "R4d_no_yield_failed",
            in_progress(),
            &failed,
            None,
            ClockWrite::None,
            kept,
        );
        // R5: a queued entry outranks the finished run's stop signal.
        replay_run_ended(
            "R5_pending_entry_kept",
            in_review(),
            &stop_review,
            Some("done"),
            ClockWrite::None,
            kept,
        );
        // R6: a stop on a disarmed clock preserves the prior cap_hit.
        replay_run_ended(
            "R6_prior_cap_hit_preserved",
            in_progress(),
            &stop_coding,
            Some("done"),
            ClockWrite::None,
            None,
        );
        // R7: outside the bucket → not-in-bucket (the run is unread).
        replay_run_ended(
            "R7_not_in_bucket",
            done_state(),
            &stop_coding,
            Some("done"),
            ClockWrite::None,
            None,
        );
        // R8: no ticker → no-ticker.
        replay_run_ended(
            "R8_no_ticker",
            in_progress(),
            &completed_coding,
            Some("done"),
            ClockWrite::None,
            None,
        );
        // Retime cadence windows against the fixture stamps.
        let golden = fx("reconcile.run_ended.before_after.json");
        for name in [
            "R1f_stop_false_keeps_ticking",
            "R2_continuing_progressed",
            "R2_continuing_waiting_on_external",
        ] {
            let after = &golden["cases"][name]["after"];
            assert_retimed(fixture_ts(after), 10800, rearmed, name);
        }
        assert_eq!(
            golden["cases"].as_object().expect("cases").len(),
            25,
            "all R cases replayed"
        );
    }

    #[test]
    fn run_ended_resolves_outcome_from_payload() {
        // Beyond the fixtures: `event.outcome = None` with a status-bearing
        // payload resolves through L1's `outcome_for_run` (the R-cases pin the
        // verbatim and the no-yield paths; L1 pins the parser itself). The
        // resolved outcome is informational — no flag, no stop.
        let payload = serde_json::json!({"status": "blocked"});
        let run = RunEndedRef {
            status: AgentRunStatus::Completed,
            phase_kind: "review",
            done_payload: Some(&payload),
            failure_reason: "",
            error: "",
            thread_id: "",
            failure_streak: 0,
        };
        let issue = clock_issue(Some(in_review()), fx5_policy());
        let mut row = new_ticker_row(TICKER_ID, ISSUE_ID, now(), None);
        row.enabled = true;
        row.next_run_at = Some(now());
        let mut slot = Some(row);
        let event = TickerEvent::run_ended(Some(RUN_ID), None);
        let outcome = reconcile(
            &mut slot,
            &issue,
            &event,
            Some(&run),
            false,
            now(),
            JITTER,
            None,
        )
        .expect("known kind reconciles");
        assert_eq!(outcome.decision.reason, "blocked:keep-ticking");
        assert_eq!(outcome.write, ClockWrite::None);
        let row = slot.as_ref().expect("row survives");
        assert!(row.enabled, "no flag keeps the clock armed");
        assert_eq!(row.disarm_reason, "");
    }

    #[test]
    fn run_ended_crash_with_stop_signal_honors_the_yield() {
        // Beyond the fixtures (`3869a226` `test_a_yield_survives_a_crash`):
        // the agent yielded with a stop signal, then the process died.
        let payload = serde_json::json!({
            "status": "done",
            "stop_ticking": true,
            "yielded_at": "2026-09-13T00:00:00Z",
        });
        let run = RunEndedRef {
            status: AgentRunStatus::Failed,
            phase_kind: "review",
            done_payload: Some(&payload),
            failure_reason: "",
            error: "",
            thread_id: "",
            failure_streak: 0,
        };
        let issue = clock_issue(Some(in_review()), fx5_policy());
        let mut row = new_ticker_row(TICKER_ID, ISSUE_ID, now(), None);
        row.enabled = true;
        row.next_run_at = Some(now());
        let mut slot = Some(row);
        let event = TickerEvent::run_ended(Some(RUN_ID), None);
        let outcome = reconcile(
            &mut slot,
            &issue,
            &event,
            Some(&run),
            false,
            now(),
            JITTER,
            None,
        )
        .expect("known kind reconciles");
        assert_eq!(outcome.decision.reason, "done:stopped");
        assert_eq!(outcome.write, ClockWrite::Update);
        let row = slot.as_ref().expect("row survives");
        assert_eq!(row.disarm_reason, "stop_signal");
        assert_eq!(row.next_run_at, Some(now()), "stopping keeps next_run_at");
    }

    // -- per-reason failure policy (PDASHOSS01-183) ------------------------
    //
    // Mirrors `test_reconcile.py`'s failure-policy cases; the streak is the
    // handler-resolved `consecutive_failure_streak` (the run itself counts).

    fn armed_row(used: i32) -> IssueAgentTicker {
        let mut row = new_ticker_row(TICKER_ID, ISSUE_ID, now(), None);
        row.enabled = true;
        row.used = used;
        row.next_run_at = Some(now());
        row
    }

    fn failed_run<'a>(
        reason: &'a str,
        error: &'a str,
        thread_id: &'a str,
        streak: u32,
    ) -> RunEndedRef<'a> {
        RunEndedRef {
            status: AgentRunStatus::Failed,
            phase_kind: "coding-task",
            done_payload: None,
            failure_reason: reason,
            error,
            thread_id,
            failure_streak: streak,
        }
    }

    fn run_ended_with(
        row: IssueAgentTicker,
        run: &RunEndedRef<'_>,
    ) -> (ClockOutcome, IssueAgentTicker) {
        let issue = clock_issue(Some(in_progress()), fx5_policy());
        let mut slot = Some(row);
        let event = TickerEvent::run_ended(Some(RUN_ID), None);
        let outcome = reconcile(
            &mut slot,
            &issue,
            &event,
            Some(run),
            false,
            now(),
            JITTER,
            None,
        )
        .expect("run_ended reconciles");
        (outcome, slot.expect("row survives"))
    }

    #[test]
    fn needs_human_failure_stops_the_clock_without_spending_ticks() {
        let run = failed_run(
            "agent_error.provider_auth_or_access",
            "401 authentication_failed",
            "",
            1,
        );
        let (outcome, row) = run_ended_with(armed_row(2), &run);
        assert_eq!(
            outcome.decision.reason,
            "failed:agent_error.provider_auth_or_access:needs-human-stopped"
        );
        assert_eq!(outcome.write, ClockWrite::Update);
        assert!(!row.enabled);
        assert_eq!(row.disarm_reason, "failure_needs_human");
        assert_eq!(row.used, 2, "nothing spent by the stop");
        assert!(!outcome.clear_run_thread_id);
    }

    #[test]
    fn needs_human_failure_stops_the_clock_over_a_pending_entry() {
        let mut row = armed_row(2);
        row.pending_entry = true;
        row.pending_entry_free = true;
        let run = failed_run("agent_error.provider_auth_or_access", "", "", 1);
        let (outcome, row) = run_ended_with(row, &run);
        assert_eq!(
            outcome.decision.reason,
            "failed:agent_error.provider_auth_or_access:needs-human-stopped"
        );
        assert!(!row.enabled);
        assert_eq!(row.disarm_reason, "failure_needs_human");
        assert!(!row.pending_entry, "the doomed owed entry is dropped");
    }

    #[test]
    fn free_retry_defers_to_a_pending_entry() {
        let mut row = armed_row(2);
        row.pending_entry = true;
        row.pending_entry_free = true;
        let run = failed_run("agent_error.provider_network", "", "", 1);
        let (outcome, row) = run_ended_with(row, &run);
        assert!(outcome.decision.reason.ends_with(":pending-entry-kept"));
        assert!(row.pending_entry);
        assert_eq!(row.next_run_at, Some(now()), "not pushed back by a backoff");
    }

    // -- provider-quota auto-resume (PDASHOSS01-512) ------------------------

    const QUOTA: &str = "agent_error.provider_quota_limit";

    fn at(text: &str) -> DateTime<Utc> {
        text.parse().expect("timestamp parses")
    }

    #[test]
    fn quota_failure_with_a_known_reset_requeues_after_the_reset_not_before() {
        // now() is 2026-06-01T12:00Z; the provider says it resets at 2am UTC
        // the next day.
        let run = failed_run(
            QUOTA,
            "You've hit your usage limit. Usage limit reached, resets Jun 2, 2am (UTC)",
            "",
            1,
        );
        let (outcome, row) = run_ended_with(armed_row(3), &run);
        assert_eq!(
            outcome.decision.reason,
            format!("failed:{QUOTA}:quota-resume-1")
        );
        assert!(outcome.decision.queued);
        assert_eq!(outcome.write, ClockWrite::Update);
        assert!(row.enabled, "the clock stays armed for the timed resume");
        assert_eq!(row.disarm_reason, "");
        assert!(row.pending_entry);
        assert!(row.pending_entry_free, "the resume does not spend the pool");
        assert_eq!(row.pending_entry_trigger, "tick");
        assert_eq!(row.pending_entry_actor_id, None);
        assert_eq!(row.used, 3);
        let resume = row.next_run_at.expect("resume time stored");
        assert!(resume > at("2026-06-02T02:00:00Z"), "not before the reset");
        assert_eq!(
            resume,
            at("2026-06-02T02:00:00Z") + chrono::Duration::seconds(QUOTA_RESUME_GRACE_SECONDS)
        );
    }

    /// OPENDASH-524: Antigravity's chat-text notice, as the runner now
    /// fails the run with it, classifies as a provider quota limit on the
    /// write path, and the issue resumes at the reset plus the grace
    /// without spending budget.
    #[test]
    fn antigravity_quota_notice_resumes_after_its_reset_without_spending() {
        let notice = "antigravity: ⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 94h38m9s.";
        let reason = opendash_types::runner_runs::classify_failure(notice, "agent_crash", "");
        assert_eq!(reason.value(), QUOTA);
        let stored = opendash_types::runner_runs::enrich_run_error_for_reason(
            Some(notice),
            None,
            None,
            Some(reason.value()),
        );
        let run = failed_run(QUOTA, &stored, "", 1);
        let (outcome, row) = run_ended_with(armed_row(3), &run);
        assert_eq!(
            outcome.decision.reason,
            format!("failed:{QUOTA}:quota-resume-1")
        );
        assert!(row.enabled && row.pending_entry && row.pending_entry_free);
        assert_eq!(row.used, 3, "the resume spends nothing");
        // now() is 2026-06-01T12:00Z; 94h38m9s later, plus the grace.
        assert_eq!(
            row.next_run_at,
            Some(
                at("2026-06-05T10:38:09Z") + chrono::Duration::seconds(QUOTA_RESUME_GRACE_SECONDS)
            )
        );
    }

    #[test]
    fn quota_failure_with_an_epoch_reset_requeues_at_that_instant() {
        let run = failed_run(
            QUOTA,
            r#"{"error":{"type":"usage_limit_reached","resets_at":1780365600}}"#,
            "",
            1,
        );
        let (_, row) = run_ended_with(armed_row(3), &run);
        assert_eq!(
            row.next_run_at,
            Some(
                DateTime::<Utc>::from_timestamp(1_780_365_600, 0).unwrap()
                    + chrono::Duration::seconds(QUOTA_RESUME_GRACE_SECONDS)
            )
        );
    }

    #[test]
    fn quota_failure_without_a_reset_retries_on_a_capped_backoff() {
        for (streak, hours) in [(1, 1), (2, 4), (3, 12), (4, 12), (6, 12)] {
            let run = failed_run(QUOTA, "Your credit balance is too low", "", streak);
            let (outcome, row) = run_ended_with(armed_row(3), &run);
            assert_eq!(
                outcome.decision.reason,
                format!("failed:{QUOTA}:quota-resume-{streak}"),
                "streak {streak}"
            );
            assert!(row.enabled && row.pending_entry && row.pending_entry_free);
            assert_eq!(
                row.next_run_at,
                Some(now() + chrono::Duration::hours(hours)),
                "streak {streak}"
            );
        }
    }

    #[test]
    fn quota_auto_resume_gives_up_after_its_attempts_and_stops_the_clock() {
        let run = failed_run(
            QUOTA,
            "Your credit balance is too low",
            "",
            QUOTA_RESUME_MAX_ATTEMPTS + 1,
        );
        let (outcome, row) = run_ended_with(armed_row(3), &run);
        assert_eq!(
            outcome.decision.reason,
            format!("failed:{QUOTA}:repeated-failure-stopped")
        );
        assert!(!row.enabled);
        assert_eq!(row.disarm_reason, "repeated_failure");
        assert!(!row.pending_entry);
    }

    #[test]
    fn non_quota_needs_human_failure_is_not_auto_resumed() {
        for (reason, error) in [
            (
                "agent_error.provider_auth_or_access",
                "401 authentication_failed; resets Jun 2, 2am (UTC)",
            ),
            ("agent_error.missing_executable", "codex: command not found"),
        ] {
            let run = failed_run(reason, error, "", 1);
            let (outcome, row) = run_ended_with(armed_row(2), &run);
            assert_eq!(
                outcome.decision.reason,
                format!("failed:{reason}:needs-human-stopped")
            );
            assert!(!row.enabled);
            assert_eq!(row.disarm_reason, "failure_needs_human");
            assert!(!row.pending_entry, "nothing re-queued for {reason}");
        }
    }

    #[test]
    fn second_quota_failure_after_resume_pauses_again_with_the_new_reset() {
        // First failure: wait for the Jun 2 reset.
        let first = failed_run(QUOTA, "limit reached; resets Jun 2, 2am (UTC)", "", 1);
        let (_, row) = run_ended_with(armed_row(3), &first);
        // fire_tick claims the owed entry and the resumed run starts.
        let mut row = IssueAgentTicker {
            pending_entry: false,
            pending_entry_free: false,
            pending_entry_trigger: String::new(),
            ..row
        };
        row.next_run_at = Some(now());
        // The resumed run hits the quota again with a later reset.
        let second = failed_run(QUOTA, "limit reached; resets Jun 9, 2am (UTC)", "", 2);
        let (outcome, row) = run_ended_with(row, &second);
        assert_eq!(
            outcome.decision.reason,
            format!("failed:{QUOTA}:quota-resume-2")
        );
        assert!(row.pending_entry, "one owed entry, not two");
        assert_eq!(
            row.next_run_at,
            Some(
                at("2026-06-09T02:00:00Z") + chrono::Duration::seconds(QUOTA_RESUME_GRACE_SECONDS)
            )
        );
        assert_eq!(row.used, 3, "neither resume spent the pool");
    }

    #[test]
    fn quota_failure_defers_an_owed_entry_instead_of_firing_it_into_the_limit() {
        let mut row = armed_row(2);
        row.pending_entry = true;
        row.pending_entry_free = true;
        row.pending_entry_actor_id = Some(ACTOR_ID);
        row.pending_entry_trigger = "run_ai".to_string();
        let run = failed_run(QUOTA, "limit reached; resets Jun 2, 2am (UTC)", "", 1);
        let (outcome, row) = run_ended_with(row, &run);
        assert_eq!(
            outcome.decision.reason,
            format!("failed:{QUOTA}:quota-resume-1")
        );
        assert!(row.pending_entry);
        assert_eq!(
            row.pending_entry_actor_id,
            Some(ACTOR_ID),
            "the owed entry is kept"
        );
        assert_eq!(row.pending_entry_trigger, "run_ai");
        assert!(row.next_run_at > Some(at("2026-06-02T02:00:00Z")));
    }

    #[test]
    fn quota_failure_on_a_stopped_or_switched_off_clock_does_not_resume() {
        let mut row = armed_row(10);
        row.enabled = false;
        row.disarm_reason = "cap_hit".to_string();
        let run = failed_run(QUOTA, "limit reached; resets Jun 2, 2am (UTC)", "", 1);
        let (outcome, row) = run_ended_with(row, &run);
        assert_eq!(outcome.write, ClockWrite::None);
        assert_eq!(row.disarm_reason, "cap_hit");
        assert!(!row.pending_entry);

        let mut row = armed_row(2);
        row.user_disabled = true;
        let (outcome, row) = run_ended_with(row, &run);
        assert_eq!(
            outcome.decision.reason,
            format!("failed:{QUOTA}:needs-human-stopped")
        );
        assert!(!row.pending_entry);
    }

    #[test]
    fn failure_clock_effect_predicts_the_quota_resume() {
        let issue = clock_issue(Some(in_progress()), fx5_policy());
        let armed = armed_row(2);
        let effect = failure_clock_effect(
            Some(&armed),
            &issue,
            "coding-task",
            QUOTA,
            1,
            "limit reached; resets Jun 2, 2am (UTC)",
            now(),
        );
        assert!(!effect.clock_stopped);
        assert!(!effect.free_retry);
        assert_eq!(
            effect.quota_resume,
            Some(QuotaResume {
                at: at("2026-06-02T02:00:00Z")
                    + chrono::Duration::seconds(QUOTA_RESUME_GRACE_SECONDS),
                reset_known: true,
            })
        );
        let effect = failure_clock_effect(
            Some(&armed),
            &issue,
            "coding-task",
            QUOTA,
            1,
            "Your credit balance is too low",
            now(),
        );
        assert_eq!(
            effect.quota_resume,
            Some(QuotaResume {
                at: now() + chrono::Duration::hours(1),
                reset_known: false,
            })
        );
        let effect = failure_clock_effect(
            Some(&armed),
            &issue,
            "coding-task",
            QUOTA,
            QUOTA_RESUME_MAX_ATTEMPTS + 1,
            "",
            now(),
        );
        assert!(effect.clock_stopped);
        assert_eq!(effect.quota_resume, None);
    }

    #[test]
    fn context_overflow_clears_the_thread_even_with_a_pending_entry() {
        let mut row = armed_row(2);
        row.pending_entry = true;
        let run = failed_run("agent_error.context_overflow", "", "thread-abc", 1);
        let (outcome, _) = run_ended_with(row, &run);
        assert!(outcome.decision.reason.ends_with(":pending-entry-kept"));
        assert!(outcome.clear_run_thread_id);
    }

    #[test]
    fn failure_clock_effect_matches_the_policy_it_predicts() {
        let issue = clock_issue(Some(in_progress()), fx5_policy());
        let armed = armed_row(2);
        let effect = |ticker: Option<&IssueAgentTicker>, reason: &str, streak: u32| {
            failure_clock_effect(ticker, &issue, "coding-task", reason, streak, "", now())
        };
        let stopped = FailureClockEffect {
            clock_stopped: true,
            ..FailureClockEffect::default()
        };
        let retry = FailureClockEffect {
            free_retry: true,
            ..FailureClockEffect::default()
        };
        assert_eq!(
            effect(Some(&armed), "agent_error.provider_auth_or_access", 1),
            stopped
        );
        assert_eq!(
            effect(Some(&armed), "agent_error.provider_network", 1),
            retry
        );
        assert_eq!(
            effect(Some(&armed), "agent_error.provider_network", 4),
            stopped
        );
        assert_eq!(
            effect(Some(&armed), "agent_error.process_failure", 3),
            stopped
        );
        assert_eq!(
            effect(Some(&armed), "agent_error.process_failure", 1),
            FailureClockEffect::default()
        );
        // No armed clock: the policy stops nothing and retries nothing.
        let mut off = armed_row(2);
        off.enabled = false;
        for reason in [
            "agent_error.provider_auth_or_access",
            "agent_error.provider_network",
        ] {
            assert_eq!(effect(Some(&off), reason, 4), FailureClockEffect::default());
            assert_eq!(effect(None, reason, 4), FailureClockEffect::default());
        }
        // An owed entry takes the free retry's place.
        let mut owed = armed_row(2);
        owed.pending_entry = true;
        assert_eq!(
            effect(Some(&owed), "agent_error.provider_network", 1),
            FailureClockEffect::default()
        );
        // Outside the bucket / a stage the issue moved past.
        let todo = clock_issue(None, fx5_policy());
        assert_eq!(
            failure_clock_effect(
                Some(&armed),
                &todo,
                "",
                "agent_error.provider_auth_or_access",
                1,
                "",
                now()
            ),
            FailureClockEffect::default()
        );
        assert_eq!(
            failure_clock_effect(
                Some(&armed),
                &issue,
                "review",
                "agent_error.provider_auth_or_access",
                1,
                "",
                now()
            ),
            FailureClockEffect::default()
        );
    }

    #[test]
    fn needs_human_failure_does_not_overwrite_a_prior_cap_hit() {
        let mut row = armed_row(10);
        row.enabled = false;
        row.disarm_reason = "cap_hit".to_string();
        let run = failed_run("agent_error.provider_auth_or_access", "", "", 1);
        let (outcome, row) = run_ended_with(row, &run);
        assert!(outcome
            .decision
            .reason
            .ends_with(":needs-human-already-stopped"));
        assert_eq!(outcome.write, ClockWrite::None);
        assert_eq!(row.disarm_reason, "cap_hit");
    }

    /// FX5 with the given optional stages switched (lean workflow §6).
    fn policy_with_stages(review: bool, test: bool) -> ProjectClockPolicy {
        ProjectClockPolicy {
            review_enabled: review,
            test_enabled: test,
            ..fx5_policy()
        }
    }

    #[test]
    fn with_stages_reads_the_settings_blob() {
        let custom = fx5_policy().with_stages(&serde_json::json!({
            "agent_stages": {"mode": "custom", "review": false, "test": true}
        }));
        assert!(!custom.review_enabled);
        assert!(custom.test_enabled);
        // Auto ignores the stored toggles.
        let auto = fx5_policy().with_stages(&serde_json::json!({
            "agent_stages": {"mode": "auto", "review": false, "test": false}
        }));
        assert!(auto.review_enabled && auto.test_enabled);
        // Missing key, a bad blob, or null all keep both stages on.
        for blob in [
            serde_json::json!({}),
            serde_json::json!({"agent_stages": "nope"}),
            serde_json::Value::Null,
        ] {
            let policy = fx5_policy().with_stages(&blob);
            assert!(policy.review_enabled && policy.test_enabled, "{blob}");
        }
        // A bad value under another key does not reset the stages.
        let policy = fx5_policy().with_stages(&serde_json::json!({
            "issue_run_policy": "legacy_value",
            "agent_stages": {"mode": "custom", "review": false}
        }));
        assert!(!policy.review_enabled);
        assert!(policy.test_enabled);
        assert!(ProjectClockPolicy::default().review_enabled);
        assert!(ProjectClockPolicy::default().test_enabled);
    }

    #[test]
    fn run_ended_in_a_switched_off_stage_is_not_in_bucket() {
        // A manual run in a stage that is off (D6) ends without touching the
        // clock: nothing re-runs there.
        let off = clock_issue(Some(in_review()), policy_with_stages(false, true));
        assert_eq!(run_ended_guard(&off, "review"), Some("not-in-bucket"));
        let off = clock_issue(Some(in_test()), policy_with_stages(true, false));
        assert_eq!(run_ended_guard(&off, "test"), Some("not-in-bucket"));
        // Switched on, the same run is judged normally.
        let on = clock_issue(Some(in_review()), policy_with_stages(true, false));
        assert_eq!(run_ended_guard(&on, "review"), None);
        // In Progress has no switch.
        let progress = clock_issue(Some(in_progress()), policy_with_stages(false, false));
        assert_eq!(run_ended_guard(&progress, "coding-task"), None);
    }

    #[test]
    fn retick_in_paused_with_budget_left_answers_budget_not_exhausted() {
        // §6.4 (revised): a switched-off stage no longer disarms, so Re-tick
        // keeps its earlier behaviour here.
        let mut row = armed_row(2);
        row.enabled = false;
        row.disarm_reason = TickerDisarmReason::LeftTickingState.as_str().to_string();
        let paused = clock_issue(Some(paused_state()), policy_with_stages(true, true));
        let mut slot = Some(row);
        let outcome = reconcile(
            &mut slot,
            &paused,
            &TickerEvent::retick(true, None),
            None,
            false,
            now(),
            JITTER,
            None,
        )
        .expect("retick reconciles");
        assert_eq!(outcome.decision.reason, "budget_not_exhausted");
        assert!(!outcome.decision.dispatch_now);
        assert!(!slot.expect("row").enabled, "stays disarmed in Paused");
    }

    #[test]
    fn retick_in_a_switched_off_stage_is_refused() {
        let stopped = || {
            let mut row = armed_row(2);
            row.enabled = false;
            row.disarm_reason = "failure_needs_human".to_string();
            Some(row)
        };
        let off = clock_issue(Some(in_review()), policy_with_stages(false, true));
        let mut slot = stopped();
        let outcome = reconcile(
            &mut slot,
            &off,
            &TickerEvent::retick(true, None),
            None,
            false,
            now(),
            JITTER,
            None,
        )
        .expect("retick reconciles");
        assert_eq!(outcome.decision.reason, "not_ticking_state");
        assert!(!outcome.decision.dispatch_now);
        assert!(!slot.expect("row").enabled, "clock stays stopped");

        // The same stop re-arms when the stage is on.
        let on = clock_issue(Some(in_review()), policy_with_stages(true, true));
        let mut slot = stopped();
        let outcome = reconcile(
            &mut slot,
            &on,
            &TickerEvent::retick(true, None),
            None,
            false,
            now(),
            JITTER,
            None,
        )
        .expect("retick reconciles");
        assert_eq!(outcome.decision.reason, "rearmed-after-failure");
    }

    #[test]
    fn retick_rearms_a_failure_stop_without_granting() {
        for reason in ["failure_needs_human", "repeated_failure"] {
            let issue = clock_issue(Some(in_progress()), fx5_policy());
            let mut row = armed_row(2);
            row.enabled = false;
            row.disarm_reason = reason.to_string();
            let mut slot = Some(row);
            let outcome = reconcile(
                &mut slot,
                &issue,
                &TickerEvent::retick(true, None),
                None,
                false,
                now(),
                JITTER,
                None,
            )
            .expect("retick reconciles");
            assert_eq!(outcome.decision.reason, "rearmed-after-failure", "{reason}");
            assert!(outcome.decision.granted);
            assert!(outcome.decision.dispatch_now);
            let row = slot.expect("row");
            assert_eq!(row.granted, 0, "no fresh pool");
            assert!(row.enabled);
            assert_eq!(row.disarm_reason, "");
        }
        // Any other stop with budget left is still a no-op.
        let issue = clock_issue(Some(in_progress()), fx5_policy());
        let mut row = armed_row(2);
        row.enabled = false;
        row.disarm_reason = "stop_signal".to_string();
        let mut slot = Some(row);
        let outcome = reconcile(
            &mut slot,
            &issue,
            &TickerEvent::retick(true, None),
            None,
            false,
            now(),
            JITTER,
            None,
        )
        .expect("retick reconciles");
        assert_eq!(outcome.decision.reason, "budget_not_exhausted");
    }

    #[test]
    fn transient_network_failure_free_retries_on_a_short_backoff() {
        let run = failed_run(
            "agent_error.provider_network",
            "connection reset by peer",
            "",
            1,
        );
        let (outcome, row) = run_ended_with(armed_row(3), &run);
        assert_eq!(
            outcome.decision.reason,
            "failed:agent_error.provider_network:free-retry-1"
        );
        assert!(outcome.decision.queued);
        assert!(row.pending_entry);
        assert!(row.pending_entry_free, "fire_tick will not spend the pool");
        assert_eq!(row.pending_entry_trigger, "tick");
        assert_eq!(row.pending_entry_actor_id, None);
        assert_eq!(row.used, 3);
        assert_eq!(
            row.next_run_at,
            Some(now() + chrono::Duration::seconds(FREE_RETRY_BACKOFF_SECONDS))
        );
    }

    #[test]
    fn free_retries_are_capped_then_the_backstop_stops_the_clock() {
        // Streak 3 is the last free retry; the 4th same-reason failure hits
        // the backstop (`max(3, FREE_RETRY_MAX_ATTEMPTS + 1)`).
        let run = failed_run("agent_error.provider_network", "", "", 3);
        let (outcome, _) = run_ended_with(armed_row(3), &run);
        assert_eq!(
            outcome.decision.reason,
            "failed:agent_error.provider_network:free-retry-3"
        );
        let run = failed_run("agent_error.provider_network", "", "", 4);
        let (outcome, row) = run_ended_with(armed_row(3), &run);
        assert_eq!(
            outcome.decision.reason,
            "failed:agent_error.provider_network:repeated-failure-stopped"
        );
        assert!(!row.enabled);
        assert_eq!(row.disarm_reason, "repeated_failure");
    }

    #[test]
    fn engine_start_timeout_free_retries_then_falls_back() {
        // NEWPIDASH-420: a start timeout never reached the agent, so the
        // run retries free; after FREE_RETRY_MAX_ATTEMPTS consecutive start
        // timeouts the backstop stops the clock instead of retrying free
        // forever.
        let run = failed_run(
            "agent_start_timeout",
            "timed out waiting for muse exec's run.lifecycle.started record: deadline has elapsed",
            "",
            1,
        );
        let (outcome, row) = run_ended_with(armed_row(3), &run);
        assert_eq!(
            outcome.decision.reason,
            "failed:agent_start_timeout:free-retry-1"
        );
        assert!(outcome.decision.queued);
        assert!(row.pending_entry_free, "fire_tick will not spend the pool");
        let run = failed_run("agent_start_timeout", "", "", 3);
        let (outcome, _) = run_ended_with(armed_row(3), &run);
        assert_eq!(
            outcome.decision.reason,
            "failed:agent_start_timeout:free-retry-3"
        );
        let run = failed_run("agent_start_timeout", "", "", 4);
        let (outcome, row) = run_ended_with(armed_row(3), &run);
        assert_eq!(
            outcome.decision.reason,
            "failed:agent_start_timeout:repeated-failure-stopped"
        );
        assert!(!row.enabled);
        assert_eq!(row.disarm_reason, "repeated_failure");
    }

    #[test]
    fn free_retry_on_a_switched_off_clock_falls_through() {
        let mut row = armed_row(3);
        row.user_disabled = true;
        let run = failed_run("agent_error.provider_network", "", "", 1);
        let (outcome, row) = run_ended_with(row, &run);
        assert_eq!(outcome.decision.reason, "progressed:keep-ticking");
        assert!(!row.pending_entry);
    }

    #[test]
    fn repeated_same_reason_failures_stop_the_clock_regardless_of_policy() {
        let run = failed_run("agent_error.process_failure", "", "", 3);
        let (outcome, row) = run_ended_with(armed_row(3), &run);
        assert_eq!(
            outcome.decision.reason,
            "failed:agent_error.process_failure:repeated-failure-stopped"
        );
        assert_eq!(row.disarm_reason, "repeated_failure");
        // A shorter streak (a success in between) keeps the normal clock.
        let run = failed_run("agent_error.process_failure", "", "", 1);
        let (outcome, row) = run_ended_with(armed_row(3), &run);
        assert_eq!(outcome.decision.reason, "progressed:keep-ticking");
        assert!(row.enabled);
    }

    #[test]
    fn context_overflow_clears_the_thread_for_a_fresh_session() {
        let run = failed_run(
            "agent_error.context_overflow",
            "prompt is too long: 213462 tokens > 200000 maximum",
            "thread-abc",
            1,
        );
        let (outcome, row) = run_ended_with(armed_row(3), &run);
        assert_eq!(outcome.decision.reason, "progressed:keep-ticking");
        assert!(outcome.clear_run_thread_id);
        assert!(row.enabled);
        // No resume handle: nothing to clear.
        let run = failed_run("agent_error.context_overflow", "", "", 1);
        let (outcome, _) = run_ended_with(armed_row(3), &run);
        assert!(!outcome.clear_run_thread_id);
    }

    #[test]
    fn unclassified_failure_keeps_todays_behaviour() {
        let run = failed_run("agent_error.unknown", "", "", 1);
        let (outcome, row) = run_ended_with(armed_row(3), &run);
        assert_eq!(outcome.decision.reason, "progressed:keep-ticking");
        assert!(row.enabled);
    }

    #[test]
    fn legacy_row_without_a_reason_classifies_its_error() {
        // A pre-taxonomy row: `classify(run.error)` routes it.
        let run = failed_run("", "Invalid API key · Please run /login", "", 0);
        let (outcome, _) = run_ended_with(armed_row(3), &run);
        assert_eq!(
            outcome.decision.reason,
            "failed:agent_error.provider_auth_or_access:needs-human-stopped"
        );
        assert_eq!(
            failure_reason_value("  timeout  ", "ignored"),
            "timeout",
            "stored value wins, stripped"
        );
    }

    #[test]
    fn failed_run_that_already_yielded_keeps_its_outcome() {
        let payload = serde_json::json!({"status": "waiting_on_human", "yielded_at": "x"});
        let run = RunEndedRef {
            done_payload: Some(&payload),
            ..failed_run("agent_error.provider_network", "", "", 1)
        };
        let (outcome, row) = run_ended_with(armed_row(3), &run);
        assert_eq!(outcome.decision.reason, "waiting_on_human:keep-ticking");
        assert!(row.enabled);
        assert_eq!(row.disarm_reason, "");
    }

    #[test]
    fn run_ended_stop_ticking_must_be_boolean_true() {
        // Beyond the fixtures: `payload.get("stop_ticking") is True` is
        // strict — `1` and `"yes"` are truthy but not `True`.
        for flag in [
            serde_json::json!(1),
            serde_json::json!("yes"),
            serde_json::Value::Null,
        ] {
            let payload = serde_json::json!({"status": "done", "stop_ticking": flag});
            let run = RunEndedRef {
                status: AgentRunStatus::Completed,
                phase_kind: "review",
                done_payload: Some(&payload),
                failure_reason: "",
                error: "",
                thread_id: "",
                failure_streak: 0,
            };
            let issue = clock_issue(Some(in_review()), fx5_policy());
            let mut row = new_ticker_row(TICKER_ID, ISSUE_ID, now(), None);
            row.enabled = true;
            row.next_run_at = Some(now());
            let mut slot = Some(row);
            let event = TickerEvent::run_ended(Some(RUN_ID), None);
            let outcome = reconcile(
                &mut slot,
                &issue,
                &event,
                Some(&run),
                false,
                now(),
                JITTER,
                None,
            )
            .expect("known kind reconciles");
            assert_eq!(
                outcome.decision.reason, "done:keep-ticking",
                "flag {flag} is not a stop"
            );
            assert_eq!(outcome.write, ClockWrite::None);
            assert!(slot.as_ref().expect("row survives").enabled);
        }
    }

    // -- human-requested + retick table ---------------------------------------

    /// Run one human/retick case through `reconcile` and pin decision + after-row + write.
    #[allow(clippy::too_many_arguments)]
    fn replay_human_retick(
        name: &str,
        event: &TickerEvent,
        state: StateRef<'static>,
        policy: ProjectClockPolicy,
        busy: bool,
        expected_write: ClockWrite,
        expected_next: Option<DateTime<Utc>>,
    ) {
        let golden = fx("reconcile.human_retick.before_after.json");
        let case = &golden["cases"][name];
        let issue = clock_issue(Some(state), policy);
        let mut slot = if case["before"].is_null() {
            None
        } else {
            Some(ticker_from(&case["before"]))
        };
        let outcome = reconcile(&mut slot, &issue, event, None, busy, now(), JITTER, None)
            .expect("known kind reconciles");
        assert_eq!(outcome.write, expected_write, "{name}: write");
        match slot.as_ref() {
            None => assert_decision(&outcome.decision, &case["decision"], None, name),
            Some(row) => {
                let expected_id = if case["before"].is_null() {
                    row.id
                } else {
                    TICKER_ID
                };
                assert_decision(
                    &outcome.decision,
                    &case["decision"],
                    Some(expected_id),
                    name,
                );
                assert_row(row, &case["after"], expected_next, name);
            }
        }
    }

    #[test]
    fn human_retick_table_replays_h1_t5() {
        let retimed = Some(compute_next_run_at(10800, now(), JITTER));
        // H1: free human run → dispatch-now + re-armed (used untouched).
        replay_human_retick(
            "H1_human_run_free",
            &TickerEvent::human_run_requested(true, None, ""),
            in_progress(),
            fx5_policy(),
            false,
            ClockWrite::Update,
            retimed,
        );
        // H1s: same from a stop-signal disarm (`3869a226` — cleared
        // exactly as a legacy `terminal_signal`).
        replay_human_retick(
            "H1s_human_run_free_from_stop_signal",
            &TickerEvent::human_run_requested(true, None, ""),
            in_progress(),
            fx5_policy(),
            false,
            ClockWrite::Update,
            retimed,
        );
        // H2: busy human run → free entry with actor + explicit trigger.
        replay_human_retick(
            "H2_human_run_busy",
            &TickerEvent::human_run_requested(true, Some(ACTOR_ID), "comment_and_run"),
            in_progress(),
            fx5_policy(),
            true,
            ClockWrite::Update,
            Some(now()),
        );
        // H3: no run wanted → retimed, no dispatch.
        replay_human_retick(
            "H3_human_run_no_run_wanted",
            &TickerEvent::human_run_requested(false, None, ""),
            in_progress(),
            fx5_policy(),
            false,
            ClockWrite::Update,
            retimed,
        );
        // T1: one fresh pool granted (0 → 10) + dispatch.
        replay_human_retick(
            "T1_retick_grant_dispatch",
            &TickerEvent::retick(true, None),
            in_progress(),
            fx5_policy(),
            false,
            ClockWrite::Update,
            retimed,
        );
        // T2a/b/c: the three guards (note the underscores).
        replay_human_retick(
            "T2a_retick_no_ticker",
            &TickerEvent::retick(true, None),
            in_progress(),
            fx5_policy(),
            false,
            ClockWrite::None,
            None,
        );
        replay_human_retick(
            "T2b_retick_not_ticking_state",
            &TickerEvent::retick(true, None),
            done_state(),
            fx5_policy(),
            false,
            ClockWrite::None,
            None,
        );
        replay_human_retick(
            "T2c_retick_budget_not_exhausted",
            &TickerEvent::retick(true, None),
            in_progress(),
            fx5_policy(),
            false,
            ClockWrite::None,
            None,
        );
        // T2d: infinite pool (FX5I) returns via the budget guard — the
        // sentinel check below it is unreachable by construction.
        let mut infinite = fx5_policy();
        infinite.agent_default_max_ticks = Some(-1);
        replay_human_retick(
            "T2d_retick_infinite_pool",
            &TickerEvent::retick(true, None),
            in_progress(),
            infinite,
            false,
            ClockWrite::None,
            None,
        );
        // T4: grant + free-entry queue while busy.
        replay_human_retick(
            "T4_retick_busy",
            &TickerEvent::retick(true, Some(ACTOR_ID)),
            in_progress(),
            fx5_policy(),
            true,
            ClockWrite::Update,
            Some(now()),
        );
        // T5: granted-from-paused — the grant lands, the clock is untouched.
        replay_human_retick(
            "T5_retick_from_paused",
            &TickerEvent::retick(true, None),
            paused_state(),
            fx5_policy(),
            false,
            ClockWrite::Update,
            None,
        );
        // Retime cadence windows against the fixture stamps.
        let golden = fx("reconcile.human_retick.before_after.json");
        for name in [
            "H1_human_run_free",
            "H1s_human_run_free_from_stop_signal",
            "H3_human_run_no_run_wanted",
            "T1_retick_grant_dispatch",
        ] {
            let after = &golden["cases"][name]["after"];
            assert_retimed(fixture_ts(after), 10800, retimed, name);
        }
        assert_eq!(
            golden["cases"].as_object().expect("cases").len(),
            11,
            "all H/T cases replayed"
        );
    }

    // -- dispatcher ----------------------------------------------------------

    #[test]
    fn creates_ticker_table() {
        assert!(creates_ticker(TickerEventKind::ENTERED_BUCKET));
        assert!(creates_ticker(TickerEventKind::MOVED_STAGE));
        assert!(!creates_ticker(TickerEventKind::LEFT_BUCKET));
        assert!(!creates_ticker(TickerEventKind::RUN_ENDED));
        assert!(creates_ticker(TickerEventKind::HUMAN_RUN_REQUESTED));
        assert!(!creates_ticker(TickerEventKind::RETICK));
        assert!(!creates_ticker("bogus"));
    }

    #[test]
    fn dispatcher_rejects_unknown_kind() {
        let issue = clock_issue(Some(in_progress()), fx5_policy());
        let mut slot = Some(new_ticker_row(TICKER_ID, ISSUE_ID, now(), None));
        let event = TickerEvent {
            kind: "bogus".to_string(),
            moved_by_run: None,
            resume_parent: None,
            run: None,
            outcome: None,
            want_run: true,
            actor: None,
            trigger: String::new(),
        };
        let err = reconcile(&mut slot, &issue, &event, None, false, now(), JITTER, None)
            .expect_err("unknown kind fails");
        assert_eq!(
            err,
            ClockError::UnknownEventKind {
                kind: "bogus".to_string()
            }
        );
        assert_eq!(err.to_string(), "unknown ticker event kind 'bogus'");
    }

    #[test]
    fn dispatcher_requires_run_for_run_ended() {
        let issue = clock_issue(Some(in_progress()), fx5_policy());
        let mut slot = Some(new_ticker_row(TICKER_ID, ISSUE_ID, now(), None));
        let event = TickerEvent::run_ended(Some(RUN_ID), Some("done"));
        let err = reconcile(&mut slot, &issue, &event, None, false, now(), JITTER, None)
            .expect_err("run_ended without a run fails");
        assert_eq!(err, ClockError::RunEndedWithoutRun);
    }

    #[test]
    fn reconcile_log_line_verbatim() {
        let decision = TickerDecision {
            ticker: Some(TICKER_ID),
            dispatch_now: true,
            queued: false,
            parked: false,
            granted: false,
            reason: "dispatch-now".to_string(),
        };
        assert_eq!(
            reconcile_log_line(&ISSUE_ID, TickerEventKind::ENTERED_BUCKET, &decision),
            format!(
                "agent_ticker: reconcile issue={ISSUE_ID} event=entered_bucket -> dispatch_now=True queued=False parked=False reason=dispatch-now"
            )
        );
        let parked = TickerDecision {
            ticker: Some(TICKER_ID),
            parked: true,
            reason: "pool-spent".to_string(),
            ..TickerDecision::default()
        };
        assert_eq!(
            reconcile_log_line(&ISSUE_ID, TickerEventKind::MOVED_STAGE, &parked),
            format!(
                "agent_ticker: reconcile issue={ISSUE_ID} event=moved_stage -> dispatch_now=False queued=False parked=True reason=pool-spent"
            )
        );
    }

    // -- thin senders --------------------------------------------------------

    #[test]
    fn senders_replay_s1_s4() {
        let golden = fx("thin_senders.golden.json");
        let issue = clock_issue(Some(in_progress()), fx5_policy());
        let retimed = Some(compute_next_run_at(10800, now(), JITTER));
        // S1: arm re-times, `used` untouched.
        let case = &golden["cases"]["S1_arm"];
        let mut slot = Some(ticker_from(&case["before"]));
        let outcome = arm_ticker(&mut slot, &issue, now(), JITTER, None);
        assert_eq!(outcome.write, ClockWrite::Update, "S1: write");
        assert_eq!(outcome.decision.ticker, Some(TICKER_ID), "S1: ticker");
        let row = slot.as_ref().expect("S1 row");
        assert_row(row, &case["after"], retimed, "S1");
        assert_retimed(fixture_ts(&case["after"]), 10800, retimed, "S1");
        // S1b (beyond the fixtures): arm creates a missing row, like Python's
        // `reconcile(create=True)` path.
        let mut slot: Option<IssueAgentTicker> = None;
        let outcome = arm_ticker(&mut slot, &issue, now(), JITTER, None);
        assert_eq!(outcome.write, ClockWrite::Insert, "S1b: write");
        let row = slot.as_ref().expect("S1b row");
        assert!(row.enabled, "S1b: armed");
        assert_eq!(row.next_run_at, retimed, "S1b: retimed");
        assert_eq!(row.used, 0, "S1b: used untouched");
        // S2a: default disarm stamps LEFT_TICKING_STATE and clears next_run_at.
        let case = &golden["cases"]["S2a_disarm_default"];
        let mut row = ticker_from(&case["before"]);
        let id = disarm_ticker(
            Some(&mut row),
            TickerDisarmReason::LeftTickingState.as_str(),
        )
        .expect("default disarms");
        assert_eq!(id, Some(TICKER_ID), "S2a: ticker");
        assert_row(&row, &case["after"], None, "S2a");
        // S2b: a custom reason keeps next_run_at.
        let case = &golden["cases"]["S2b_disarm_custom_reason"];
        let mut row = ticker_from(&case["before"]);
        let kept: DateTime<Utc> = fixture_ts(&case["before"]).parse().expect("S2b before ts");
        let id = disarm_ticker(Some(&mut row), TickerDisarmReason::UserDisabled.as_str())
            .expect("custom disarms");
        assert_eq!(id, Some(TICKER_ID), "S2b: ticker");
        assert_row(&row, &case["after"], Some(kept), "S2b");
        // S2c: no ticker answers None.
        let id = disarm_ticker(None, TickerDisarmReason::LeftTickingState.as_str())
            .expect("no ticker ok");
        assert_eq!(id, None, "S2c");
        // S2d: both signal reasons refused, string verbatim (em dash included).
        for reason in [
            TickerDisarmReason::TerminalSignal.as_str(),
            TickerDisarmReason::StopSignal.as_str(),
        ] {
            let err = disarm_ticker(None, reason).expect_err("refused");
            assert_eq!(err, ClockError::TerminalSignalViaDisarm);
            assert_eq!(
                err.to_string(),
                golden["cases"]["S2d_disarm_terminal_signal"]["value_error"]
                    .as_str()
                    .expect("S2d string"),
                "S2d: {reason}"
            );
        }
        // S3a: a run whose yield carries the stop flag → true, clock
        // stopped with STOP_SIGNAL; a second call is a no-op because the
        // ticker is already disabled (this protects the cap-hit path).
        let case = &golden["cases"]["S3a_maybe_disarm_stopping"];
        let stop_payload = serde_json::json!({"status": "waiting_on_human", "stop_ticking": true});
        let stopping = RunEndedRef {
            status: AgentRunStatus::Completed,
            phase_kind: "review",
            done_payload: Some(&stop_payload),
            failure_reason: "",
            error: "",
            thread_id: "",
            failure_streak: 0,
        };
        let review_issue = clock_issue(Some(in_review()), fx5_policy());
        let mut slot = Some(ticker_from(&case["before"]));
        let (stopped, outcome) = maybe_disarm_on_terminal_signal(
            &mut slot,
            &review_issue,
            &stopping,
            Some(ISSUE_ID),
            now(),
            JITTER,
        );
        assert!(stopped, "S3a: stopped");
        let outcome = outcome.expect("S3a: outcome");
        assert_eq!(
            outcome.decision.reason, "waiting_on_human:stopped",
            "S3a: reason"
        );
        assert_eq!(outcome.write, ClockWrite::Update, "S3a: write");
        assert_row(
            slot.as_ref().expect("S3a row"),
            &case["after"],
            Some(kept),
            "S3a",
        );
        let (stopped, outcome) = maybe_disarm_on_terminal_signal(
            &mut slot,
            &review_issue,
            &stopping,
            Some(ISSUE_ID),
            now(),
            JITTER,
        );
        assert!(!stopped, "S3a: second call is a no-op");
        let outcome = outcome.expect("S3a: second outcome");
        assert_eq!(
            outcome.decision.reason, "waiting_on_human:already-stopped",
            "S3a: second reason"
        );
        assert_eq!(
            slot.as_ref().expect("S3a row").disarm_reason,
            "stop_signal",
            "S3a: reason survives"
        );
        // S3a2: a `completed` (legacy alias for `done`) without the flag
        // is informational → false, clock untouched.
        let case = &golden["cases"]["S3a2_maybe_disarm_no_flag"];
        let completed_payload = serde_json::json!({"status": "completed", "summary": "looks good"});
        let no_flag = RunEndedRef {
            status: AgentRunStatus::Completed,
            phase_kind: "coding-task",
            done_payload: Some(&completed_payload),
            failure_reason: "",
            error: "",
            thread_id: "",
            failure_streak: 0,
        };
        let mut slot = Some(ticker_from(&case["before"]));
        let (stopped, outcome) = maybe_disarm_on_terminal_signal(
            &mut slot,
            &issue,
            &no_flag,
            Some(ISSUE_ID),
            now(),
            JITTER,
        );
        assert!(!stopped, "S3a2: kept ticking");
        let outcome = outcome.expect("S3a2: outcome");
        assert_eq!(outcome.decision.reason, "done:keep-ticking", "S3a2: reason");
        assert_eq!(outcome.write, ClockWrite::None, "S3a2: write");
        assert_row(
            slot.as_ref().expect("S3a2 row"),
            &case["after"],
            Some(kept),
            "S3a2",
        );
        // S3b: continuing run → false, clock untouched.
        let case = &golden["cases"]["S3b_maybe_disarm_continuing"];
        let continuing = RunEndedRef {
            status: AgentRunStatus::Completed,
            phase_kind: "coding-task",
            done_payload: None,
            failure_reason: "",
            error: "",
            thread_id: "",
            failure_streak: 0,
        };
        let mut slot = Some(ticker_from(&case["before"]));
        let (stopped, outcome) = maybe_disarm_on_terminal_signal(
            &mut slot,
            &issue,
            &continuing,
            Some(ISSUE_ID),
            now(),
            JITTER,
        );
        assert!(!stopped, "S3b: kept ticking");
        let outcome = outcome.expect("S3b: outcome");
        assert_eq!(
            outcome.decision.reason, "progressed:keep-ticking",
            "S3b: reason"
        );
        assert_eq!(outcome.write, ClockWrite::None, "S3b: write");
        assert_row(
            slot.as_ref().expect("S3b row"),
            &case["after"],
            Some(kept),
            "S3b",
        );
        // S3c: a run with no work item sends nothing.
        let mut slot = Some(ticker_from(&case["before"]));
        let (stopped, outcome) =
            maybe_disarm_on_terminal_signal(&mut slot, &issue, &continuing, None, now(), JITTER);
        assert!(!stopped, "S3c");
        assert!(outcome.is_none(), "S3c: no event sent");
        // S4a: reset re-times like arm.
        let case = &golden["cases"]["S4a_reset"];
        let mut slot = Some(ticker_from(&case["before"]));
        let outcome = reset_ticker_after_comment_and_run(&mut slot, &issue, now(), JITTER, None);
        assert_eq!(outcome.write, ClockWrite::Update, "S4a: write");
        assert_row(
            slot.as_ref().expect("S4a row"),
            &case["after"],
            retimed,
            "S4a",
        );
        // S4b: reset on a spent pool parks with POOL_SPENT.
        let case = &golden["cases"]["S4b_reset_spent_pool"];
        let mut slot = Some(ticker_from(&case["before"]));
        let outcome = reset_ticker_after_comment_and_run(&mut slot, &issue, now(), JITTER, None);
        assert_eq!(outcome.write, ClockWrite::Update, "S4b: write");
        assert_row(slot.as_ref().expect("S4b row"), &case["after"], None, "S4b");
        // S4c (beyond the fixtures): reset creates a missing row too.
        let mut slot: Option<IssueAgentTicker> = None;
        let outcome = reset_ticker_after_comment_and_run(&mut slot, &issue, now(), JITTER, None);
        assert_eq!(outcome.write, ClockWrite::Insert, "S4c: write");
        let row = slot.as_ref().expect("S4c row");
        assert!(row.enabled, "S4c: armed");
        assert_eq!(row.next_run_at, retimed, "S4c: retimed");
        assert_eq!(
            golden["cases"].as_object().expect("cases").len(),
            11,
            "all S cases replayed"
        );
    }

    // -- cross-case audits ---------------------------------------------------

    #[test]
    fn stop_reasons_verbatim_and_cap_hit_never_produced() {
        // Fixture-side half of the audit: every after-row reason is a known
        // disarm string, and `cap_hit` only ever survives from a before-row
        // (the timer tick owns it). The replay tests pin the port's reasons
        // exact against these rows, so together they prove the port never
        // produces a fresh `cap_hit`.
        let allowed = [
            "",
            "left_ticking_state",
            "pool_spent",
            "terminal_signal",
            "stop_signal",
            "user_disabled",
            "cap_hit",
        ];
        for name in [
            "reconcile.enter_move.before_after.json",
            "reconcile.left_bucket.before_after.json",
            "reconcile.run_ended.before_after.json",
            "reconcile.human_retick.before_after.json",
        ] {
            let golden = fx(name);
            for (case_name, case) in golden["cases"].as_object().expect("cases") {
                let after = &case["after"];
                if after.is_null() {
                    continue;
                }
                let reason = after["disarm_reason"].as_str().expect("after reason");
                assert!(allowed.contains(&reason), "{name} {case_name}: {reason}");
                if reason == "cap_hit" {
                    assert_eq!(
                        case["before"]["disarm_reason"].as_str(),
                        Some("cap_hit"),
                        "{name} {case_name}: cap_hit must survive, never arise"
                    );
                }
            }
        }
    }

    #[test]
    fn any_in_range_draw_lands_in_window() {
        // The handler-side draw composes with the math: any draw in
        // `[0, width)` lands the stamp in-window. Draws are fixed values, not
        // live RNG output — `pidash-db` (rand 0.8) and this crate (rand 0.9)
        // resolve different `rand` majors, so no RNG crosses the call boundary;
        // the draw distribution is D-10's tested responsibility.
        for interval in [3600_i64, 7200, 10800] {
            let width_micros = interval * 1_000_000 / 10;
            for micros in [0, 1, 42_500_000, width_micros - 2] {
                let draw = micros as f64 / 1_000_000.0;
                let stamp = compute_next_run_at(interval, now(), draw);
                let lo = now() + chrono::Duration::seconds(interval);
                let width = chrono::Duration::microseconds(width_micros);
                assert!(
                    stamp >= lo && stamp < lo + width,
                    "interval {interval} draw {draw}"
                );
            }
        }
    }
}

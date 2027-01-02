#![forbid(unsafe_code)]

//! Run-lifecycle handlers (D-15, stage 5).
//!
//! Pure port of `apps/api/pi_dash/runner/services/run_lifecycle.py:1-463`:
//! `_usage_updates` (`:80-100`), `apply_run_paused` (`:158-244`),
//! `apply_run_resume_unavailable` (`:247-295`),
//! `apply_assign_rejected_busy` (`:298-322`), `_post_failure_comment`
//! (`:341-399`) and `finalize_run_terminal` (`:402-463`), plus the
//! shared normalizers (`:56-64`). `TERMINAL_RUN_STATUSES` is reused
//! from L1, `merge_usage` from L1, `enrich_run_error` from L1, and
//! `merge_done_payload` from the sibling [`super::finalization`]
//! module (the source's circular import, cut at the module edge).
//!
//! Every entry point takes pre-fetched facts and returns a plan: typed
//! updates, the exact SQL text (`$N` placeholders) and ordered
//! [`LifecycleEffect`]s. Transaction boundaries per entry point:
//!
//! * Pause: phase 1 (lock + update) runs in one transaction; phase 2
//!   re-reads the run and inserts the question comment in autocommit;
//!   phase 3 (`PauseAndDrain`: orchestration, then runner drain) is
//!   registered with `on_commit` — deferred to the request commit at
//!   every real call site, since the run endpoints wrap the call in
//!   `transaction.atomic()`.
//! * Requeue pair: the caller holds the transaction (the endpoints
//!   pass an already-locked row); the pod drain is `on_commit`.
//! * Terminal: the updates plan feeds `finalize_agent_run`, whose own
//!   transaction + `on_commit` publish live in [`super::finalization`].
//!
//! Fixture: FX-RUN-05 (`apply_run_paused`, `resume_unavailable`,
//! `assign_rejected_busy`, `finalize_run_terminal`,
//! `post_failure_comment` sections).

use opendash_db::app_pages::strip::{django_strip_tags, ml_strip_tags};
use opendash_db::entity as orm;
use opendash_db::runner_runs::agent_run;
use opendash_types::runner_runs::{
    classify_failure, classify_run_error_for_reason, enrich_run_error_for_reason, merge_usage,
    AgentRunStatus, RefusalCategory, RunFailureReason, RunnerInfo,
};
use serde_json::Value;
use uuid::Uuid;

use super::finalization::{merge_done_payload, plan_finalize_values, FinalizeValues};
use super::{
    py_str, py_strip, py_truthy, qualified_columns, truncate_chars, LifecycleEffect, SetValue,
    ISSUE_COLUMNS, PROJECT_COLUMNS, STATE_COLUMNS,
};
use crate::orchestration::clock::FailureClockEffect;
use crate::orchestration::quota_resume::QuotaResume;

/// `PROJECT_MOVE_HANDOFF_CONFIG_KEY`
/// (`orchestration/service.py:57`): the `run_config` key whose
/// truthy value marks a source-project run stopped for a move.
pub const PROJECT_MOVE_HANDOFF_CONFIG_KEY: &str = "_project_move_handoff";

/// `error` truncation in `finalize_run_terminal` (`[:16000]`, chars).
pub const RUN_ERROR_MAX_CHARS: usize = 16_000;

/// `llm_model` truncation (`[:128]`, chars).
pub const LLM_MODEL_MAX_CHARS: usize = 128;

/// Detail prefixes that suppress the failure comment
/// (`run_lifecycle.py:335-338`), in tuple order. NEWPIDASH-253 (DIFF-42)
/// drops `daemon shutdown requested`: daemon-restart failures now post
/// like any other failure (see [`failure_comment_gate`]), so only the
/// stall-reaper prefix remains infra noise.
pub const INFRA_FAILURE_DETAIL_PREFIXES: [&str; 1] = ["agent stalled: no events for >"];

/// `fire_tick` Celery wire name (`bgtasks/agent_ticker.py:77`).
pub const FIRE_TICK_TASK: &str = "open_dash.bgtasks.agent_ticker.fire_tick";

/// `runner_live_state` columns in Django `_meta` order (captured from
/// `RunnerLiveState._meta.concrete_fields`): the pause/terminal paths
/// fetch the full row, not the L2 read subset. D-14 owns the write
/// path and extends the L2 module; this list pins the `SELECT` text.
const LIVE_STATE_COLUMNS: &[&str] = &[
    "runner_id",
    "observed_run_id",
    "last_event_at",
    "last_event_kind",
    "last_event_summary",
    "agent_pid",
    "agent_subprocess_alive",
    "approvals_pending",
    "usage",
    "llm_model",
    "turn_count",
    "agent_health",
    "agent_last_activity_at",
    "updated_at",
];

/// How a lifecycle plan fails. Each variant is a Python exception the
/// source raises for the same input; the executing layer maps them to
/// the same 500 the Django handler renders.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LifecycleError {
    /// `payload.get` on a truthy non-dict pause payload (`AttributeError`).
    #[error("pause payload must be an object")]
    PausePayloadNotObject,
    /// `(autonomy or {}).get` on a truthy non-dict `autonomy` (`AttributeError`).
    #[error("pause payload autonomy must be an object")]
    PauseAutonomyNotObject,
    /// `.strip()` / `[:16000]` on a truthy non-string terminal detail
    /// (`AttributeError` / `TypeError`).
    #[error("terminal error detail must be a string")]
    TerminalErrorDetailNotString,
    /// `finalize_agent_run` with a non-terminal status (`ValueError`,
    /// message kept verbatim).
    #[error("new_status must be terminal")]
    NonTerminalStatus,
}

/// `_has_project_move_handoff` (`run_lifecycle.py:50-53`):
/// `bool((run_config or {}).get(KEY))`. A truthy non-object config
/// raises `AttributeError` in Django; that shape is unreachable from
/// real writes (the column is dict-defaulted), so it reads as absent.
pub fn has_project_move_handoff(run_config: &Value) -> bool {
    match run_config.as_object() {
        Some(map) => map
            .get(PROJECT_MOVE_HANDOFF_CONFIG_KEY)
            .map(py_truthy)
            .unwrap_or(false),
        None => false,
    }
}

/// `_normalize_model` (`run_lifecycle.py:56-57`):
/// `str(raw or "").strip()[:128]` (chars, never splitting UTF-8).
pub fn normalize_model(raw: &Value) -> String {
    if !py_truthy(raw) {
        return String::new();
    }
    truncate_chars(py_strip(&py_str(raw)), LLM_MODEL_MAX_CHARS)
}

/// `_normalize_refusal_category` (`run_lifecycle.py:60-64`): lowercased
/// membership against the known values, `Unknown` for anything else.
pub fn normalize_refusal_category(raw: &Value) -> RefusalCategory {
    if !py_truthy(raw) {
        return RefusalCategory::Unknown;
    }
    let lowered = py_strip(&py_str(raw)).to_lowercase();
    RefusalCategory::from_value(&lowered).unwrap_or(RefusalCategory::Unknown)
}

/// `_payload_usage` (`run_lifecycle.py:67-70`): the done payload's
/// `usage`, or null when the payload is not a dict or has none.
pub fn payload_usage(payload: &Value) -> Value {
    payload
        .as_object()
        .and_then(|map| map.get("usage"))
        .cloned()
        .unwrap_or(Value::Null)
}

/// The live-state snapshot `_usage_updates` reads: `usage` plus the
/// nullable `llm_model`.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveStateUsageFacts {
    pub usage: Value,
    pub llm_model: Option<String>,
}

/// The `AgentRun` usage/model writes (`usage` only when at least one
/// source reported something; `llm_model` only when the snapshot has
/// a non-empty one, truncated to 128 chars).
#[derive(Debug, Clone, PartialEq)]
pub struct UsageUpdates {
    pub usage: Option<Value>,
    pub llm_model: Option<String>,
}

/// `_usage_updates` (`run_lifecycle.py:80-100`): three-source merge —
/// live-state snapshot, done payload `usage`, terminal frame `tokens`
/// — fresher winning per counter via L1, plus the snapshot model.
pub fn usage_updates(
    state: Option<&LiveStateUsageFacts>,
    payload_usage: &Value,
    tokens: &Value,
) -> UsageUpdates {
    let state_usage = state
        .map(|facts| facts.usage.clone())
        .unwrap_or(Value::Null);
    let merged = merge_usage(&[state_usage, payload_usage.clone(), tokens.clone()]);
    UsageUpdates {
        usage: if py_truthy(&merged) {
            Some(merged)
        } else {
            None
        },
        llm_model: state
            .and_then(|facts| facts.llm_model.clone())
            .filter(|model| !model.is_empty())
            .map(|model| truncate_chars(&model, LLM_MODEL_MAX_CHARS)),
    }
}

/// Pause-lock predicate (`apply_run_paused:180-186`): the row must be
/// neither terminal nor `CANCEL_REQUESTED`. Id/runner equality is the
/// SQL's job; this pins the status matrix for unit tests.
pub fn pause_lock_passes(row_status: AgentRunStatus) -> bool {
    !row_status.is_terminal() && row_status != AgentRunStatus::CancelRequested
}

/// Requeue-lock predicate (`apply_run_resume_unavailable:264-269`):
/// the row must be non-terminal.
pub fn requeue_lock_passes(row_status: AgentRunStatus) -> bool {
    !row_status.is_terminal()
}

/// Pause lock (`apply_run_paused:180-186`): full `agent_run` row by
/// id + runner, excluding terminal states and `CANCEL_REQUESTED`,
/// `ORDER BY created_at DESC LIMIT 1 FOR UPDATE`. Params: `$1` run
/// id, `$2` runner id, `$3..$7` the terminal values in tuple order,
/// `$8` `cancel_requested`.
pub fn lock_run_for_pause_sql() -> String {
    format!(
        "SELECT {} FROM \"agent_run\" WHERE (\"agent_run\".\"id\" = $1 AND \
         \"agent_run\".\"runner_id\" = $2 AND NOT (\"agent_run\".\"status\" IN \
         ($3, $4, $5, $6, $7)) AND NOT (\"agent_run\".\"status\" = $8)) \
         ORDER BY \"agent_run\".\"created_at\" DESC LIMIT 1 FOR UPDATE",
        qualified_columns("agent_run", agent_run::COLUMNS)
    )
}

/// Requeue fallback lock (`apply_run_resume_unavailable:264-269`):
/// same shape without the `CANCEL_REQUESTED` exclusion. Params: `$1`
/// run id, `$2` runner id, `$3..$7` terminal values.
pub fn lock_run_for_requeue_sql() -> String {
    format!(
        "SELECT {} FROM \"agent_run\" WHERE (\"agent_run\".\"id\" = $1 AND \
         \"agent_run\".\"runner_id\" = $2 AND NOT (\"agent_run\".\"status\" IN \
         ($3, $4, $5, $6, $7))) ORDER BY \"agent_run\".\"created_at\" DESC \
         LIMIT 1 FOR UPDATE",
        qualified_columns("agent_run", agent_run::COLUMNS)
    )
}

/// Live-state read (`_matching_live_state`, `run_lifecycle.py:73-77`):
/// full row by runner + observed run id. No `ORDER BY` (the model has
/// no `Meta.ordering`). Params follow Django's empirical `WHERE`
/// order: `$1` observed run id, `$2` runner id.
pub fn live_state_by_runner_sql() -> String {
    format!(
        "SELECT {} FROM \"runner_live_state\" WHERE \
         (\"runner_live_state\".\"observed_run_id\" = $1 AND \
         \"runner_live_state\".\"runner_id\" = $2) LIMIT 1",
        qualified_columns("runner_live_state", LIVE_STATE_COLUMNS)
    )
}

/// Pause phase-2 re-read (`apply_run_paused:197`):
/// `select_related("work_item").get(id)` — 42 + 34 columns, `.get()`
/// so no `LIMIT`. A missing row returns from the whole function
/// *before* the `on_commit` registration, skipping the drain too.
/// Param: `$1` run id.
pub fn pause_reread_sql() -> String {
    format!(
        "SELECT {}, {} FROM \"agent_run\" LEFT OUTER JOIN \"issues\" ON \
         (\"agent_run\".\"work_item_id\" = \"issues\".\"id\") WHERE \
         \"agent_run\".\"id\" = $1 ORDER BY \"agent_run\".\"created_at\" DESC",
        qualified_columns("agent_run", agent_run::COLUMNS),
        qualified_columns("issues", ISSUE_COLUMNS)
    )
}

/// `_pause_and_drain` re-read (`apply_run_paused:231-239`):
/// `select_related("work_item", "work_item__state",
/// "work_item__project").filter(pk).first()` — 42 + 34 + 46 + 18
/// columns. Join order follows Django's field-definition order
/// (projects before states), not the argument order. Param: `$1` run id.
pub fn pause_drain_reread_sql() -> String {
    format!(
        "SELECT {}, {}, {}, {} FROM \"agent_run\" LEFT OUTER JOIN \"issues\" ON \
         (\"agent_run\".\"work_item_id\" = \"issues\".\"id\") LEFT OUTER JOIN \
         \"projects\" ON (\"issues\".\"project_id\" = \"projects\".\"id\") LEFT OUTER JOIN \
         \"states\" ON (\"issues\".\"state_id\" = \"states\".\"id\") WHERE \
         \"agent_run\".\"id\" = $1 ORDER BY \"agent_run\".\"created_at\" DESC LIMIT 1",
        qualified_columns("agent_run", agent_run::COLUMNS),
        qualified_columns("issues", ISSUE_COLUMNS),
        qualified_columns("projects", PROJECT_COLUMNS),
        qualified_columns("states", STATE_COLUMNS)
    )
}

/// Failure-comment re-read (`_post_failure_comment:367`):
/// `select_related("work_item", "work_item__project").filter(pk).first()` —
/// 42 + 34 + 46 columns, plus the NEWPIDASH-253 (DIFF-42) runner +
/// dev-machine legs for the trailing `Runner:` line. Param: `$1` run id.
pub fn failure_reread_sql() -> String {
    format!(
        "SELECT {}, {}, {}, \"runner\".\"name\" AS \"runner_name\", \"runner\".\"host_label\" AS \"runner_host_label\", \
         \"dev_machine\".\"label\" AS \"machine_label\", \"dev_machine\".\"host_label\" AS \"machine_host_label\" FROM \"agent_run\" \
         LEFT OUTER JOIN \"issues\" ON \
         (\"agent_run\".\"work_item_id\" = \"issues\".\"id\") LEFT OUTER JOIN \
         \"projects\" ON (\"issues\".\"project_id\" = \"projects\".\"id\") LEFT OUTER JOIN \
         \"runner\" ON (\"agent_run\".\"runner_id\" = \"runner\".\"id\") LEFT OUTER JOIN \
         \"dev_machine\" ON (\"runner\".\"dev_machine_id\" = \"dev_machine\".\"id\") WHERE \
         \"agent_run\".\"id\" = $1 ORDER BY \"agent_run\".\"created_at\" DESC LIMIT 1",
        qualified_columns("agent_run", agent_run::COLUMNS),
        qualified_columns("issues", ISSUE_COLUMNS),
        qualified_columns("projects", PROJECT_COLUMNS)
    )
}

/// Pending-entry ticker lookup (`_fire_pending_entry:148-152`):
/// `filter(issue_id, enabled, pending_entry).values_list("id").first()`.
/// The default manager adds `deleted_at IS NULL`; the two booleans
/// render as bare columns; no `ORDER BY`. Param: `$1` issue id.
pub fn ticker_pending_entry_sql() -> &'static str {
    "SELECT \"issue_agent_ticker\".\"id\" FROM \"issue_agent_ticker\" WHERE \
     (\"issue_agent_ticker\".\"deleted_at\" IS NULL AND \
     \"issue_agent_ticker\".\"enabled\" AND \"issue_agent_ticker\".\"issue_id\" = $1 AND \
     \"issue_agent_ticker\".\"pending_entry\") LIMIT 1"
}

/// Failure-comment dedupe check (`_post_failure_comment:370-375`):
/// `(issue, speaker_agent_run_id, SYSTEM)` existence, soft-deleted
/// rows excluded by the default manager. Params: `$1` issue id,
/// `$2` speaker run id, `$3` speaker type (`system`).
pub fn comment_dedupe_exists_sql() -> &'static str {
    "SELECT 1 AS \"a\" FROM \"issue_comments\" WHERE \
     (\"issue_comments\".\"deleted_at\" IS NULL AND \"issue_comments\".\"issue_id\" = $1 AND \
     \"issue_comments\".\"speaker_agent_run_id\" = $2 AND \
     \"issue_comments\".\"speaker_type\" = $3) LIMIT 1"
}

/// `IssueComment` speaker (`db/models/issue.py:551-554`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommentSpeaker {
    Human,
    Agent,
    System,
    Integration,
}

impl CommentSpeaker {
    pub fn value(&self) -> &'static str {
        match self {
            CommentSpeaker::Human => "human",
            CommentSpeaker::Agent => "agent",
            CommentSpeaker::System => "system",
            CommentSpeaker::Integration => "integration",
        }
    }
}

impl std::fmt::Display for CommentSpeaker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.value())
    }
}

/// A comment's derived content: the `comment_html` plus everything
/// `IssueComment.save` / `Description.save` derive from it.
/// `comment_stripped` uses `MLStripper` (entities decoded);
/// `description_stripped` uses Django's `strip_tags` (entities
/// verbatim) — `Description.save` recomputes it, discarding the
/// value `IssueComment.save` passes. `comment_json` is always `{}`.
#[derive(Debug, Clone, PartialEq)]
pub struct CommentPlan {
    pub comment_html: String,
    pub comment_stripped: String,
    pub description_stripped: String,
    pub speaker: CommentSpeaker,
    pub speaker_label: String,
    pub speaker_agent_run_id: Option<Uuid>,
}

impl CommentPlan {
    /// Pause comment (`apply_run_paused:220-226`): speaker fields left
    /// at their defaults (`human` / `""` / null).
    pub fn pause(comment_html: String) -> Self {
        Self {
            comment_stripped: ml_strip_tags(&comment_html),
            description_stripped: django_strip_tags(&comment_html),
            comment_html,
            speaker: CommentSpeaker::Human,
            speaker_label: String::new(),
            speaker_agent_run_id: None,
        }
    }

    /// Plain `SYSTEM` comment (the sample result, PDASHOSS01-395):
    /// speaker label and run stay at their defaults (`""` / null).
    pub fn system(comment_html: String) -> Self {
        Self {
            comment_stripped: ml_strip_tags(&comment_html),
            description_stripped: django_strip_tags(&comment_html),
            comment_html,
            speaker: CommentSpeaker::System,
            speaker_label: String::new(),
            speaker_agent_run_id: None,
        }
    }

    /// Failure comment (`_post_failure_comment:390-399`): `SYSTEM` /
    /// `"Open Dash"` / run id.
    pub fn failure(comment_html: String, run_id: Uuid) -> Self {
        Self {
            comment_stripped: ml_strip_tags(&comment_html),
            description_stripped: django_strip_tags(&comment_html),
            comment_html,
            speaker: CommentSpeaker::System,
            speaker_label: "Open Dash".to_owned(),
            speaker_agent_run_id: Some(run_id),
        }
    }
}

/// Bindings for the comment `INSERT`: the fetched ids plus the plan.
/// `created_at`/`updated_at` each bind their own `now()` (two
/// `pre_save` calls); `created_by/updated_by` bind the ambient
/// request user on request-inline lifecycle drains (the runner owner
/// on daemon endpoints, the requester on web paths), `None` on worker
/// paths (workers carry no `crum` user).
#[derive(Debug, Clone, PartialEq)]
pub struct CommentInsert {
    pub comment_id: Uuid,
    pub issue_id: Uuid,
    pub project_id: Uuid,
    pub workspace_id: Uuid,
    pub actor_id: Option<Uuid>,
    pub created_by_id: Option<Uuid>,
    pub updated_by_id: Option<Uuid>,
    pub plan: CommentPlan,
}

/// `html.escape(str, quote=True)`: what `format_html` applies to each
/// argument (`&`, `<`, `>`, `"`, `'`).
fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            c => out.push(c),
        }
    }
    out
}

/// Pause phase-1 writes (`apply_run_paused:191-195`): status becomes
/// `PAUSED_AWAITING_INPUT`, `done_payload` merges over the locked
/// row's (keeping an earlier `yield`), usage/model follow
/// [`usage_updates`] with the frame model winning.
#[derive(Debug, Clone, PartialEq)]
pub struct PauseUpdatePlan {
    pub done_payload: Value,
    pub usage: Option<Value>,
    pub llm_model: Option<String>,
}

/// Plan the pause row update. `stored_done_payload` is the locked
/// row's `done_payload`; `payload` the pause frame; `tokens`/`model`
/// the frame's usage/model; `live` the live-state snapshot, if any.
/// Total — even a non-dict payload plans here; only the phase-2
/// comment can fail (after this update commits).
pub fn plan_pause_update(
    stored_done_payload: &Value,
    payload: &Value,
    tokens: &Value,
    model: &Value,
    live: Option<&LiveStateUsageFacts>,
) -> PauseUpdatePlan {
    let updates = usage_updates(live, &payload_usage(payload), tokens);
    let mut llm_model = updates.llm_model;
    let model_value = normalize_model(model);
    if !model_value.is_empty() {
        llm_model = Some(model_value);
    }
    PauseUpdatePlan {
        done_payload: merge_done_payload(stored_done_payload, payload),
        usage: updates.usage,
        llm_model,
    }
}

/// Pause `UPDATE` (`apply_run_paused:191-195`): `SET` order is
/// `status`, `done_payload`, then `usage`/`llm_model` when the plan
/// carries them. Params: `$1` `paused_awaiting_input`, `$2` merged
/// payload, `$N` usage jsonb / model text, `$N` run id.
pub fn pause_update_sql(plan: &PauseUpdatePlan) -> String {
    let mut set = vec![
        "\"status\" = $1".to_owned(),
        "\"done_payload\" = $2".to_owned(),
    ];
    let mut next = 3;
    for column in ["usage", "llm_model"] {
        let present = match column {
            "usage" => plan.usage.is_some(),
            _ => plan.llm_model.is_some(),
        };
        if present {
            set.push(format!("\"{column}\" = ${next}"));
            next += 1;
        }
    }
    format!(
        "UPDATE \"agent_run\" SET {} WHERE \"agent_run\".\"id\" = ${next}",
        set.join(", ")
    )
}

/// Pause question/summary HTML (`apply_run_paused:207-218`): the
/// question block, then the summary block, joined with no separator.
/// `None` when both are absent (no comment row). Arguments are
/// escaped exactly like `format_html`.
pub fn pause_comment_html(question: Option<&str>, summary: Option<&str>) -> Option<String> {
    let mut parts = String::new();
    if let Some(question) = question {
        parts.push_str(&format!(
            "<p><strong>Agent paused — question:</strong></p><p>{}</p>",
            escape_html(question)
        ));
    }
    if let Some(summary) = summary {
        parts.push_str(&format!(
            "<p><em>Summary so far:</em> {}</p>",
            escape_html(summary)
        ));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts)
    }
}

/// Plan the pause comment from the frame (`apply_run_paused:201-226`).
/// The question is `(payload.autonomy or {}).question_for_human`, the
/// summary `payload.summary`, each kept when truthy (raw) and
/// stringified for the template. `Ok(None)` means no comment.
/// `Err` is the source's `AttributeError` for a truthy non-dict
/// payload or autonomy value.
pub fn plan_pause_comment(payload: &Value) -> Result<Option<CommentPlan>, LifecycleError> {
    let fields = payload
        .as_object()
        .ok_or(LifecycleError::PausePayloadNotObject)?;
    let question = match fields.get("autonomy") {
        None => None,
        Some(value) if !py_truthy(value) => None,
        Some(Value::Object(autonomy)) => autonomy
            .get("question_for_human")
            .filter(|q| py_truthy(q))
            .map(py_str),
        Some(_) => return Err(LifecycleError::PauseAutonomyNotObject),
    };
    let summary = fields.get("summary").filter(|s| py_truthy(s)).map(py_str);
    match pause_comment_html(question.as_deref(), summary.as_deref()) {
        None => Ok(None),
        Some(html) => Ok(Some(CommentPlan::pause(html))),
    }
}

/// The locked row `apply_run_resume_unavailable` resets. `parent_thread_id`
/// is `Some` exactly when a parent row exists; Django raises
/// `DoesNotExist` when `parent_run_id` is set but the row is missing,
/// so the executing layer must fail the same way instead of passing
/// `None` for a dangling id (impossible under the FK constraint).
#[derive(Debug, Clone, PartialEq)]
pub struct RequeueRunFacts {
    pub id: Uuid,
    pub pod_id: Option<Uuid>,
    pub parent_run_id: Option<Uuid>,
    pub parent_thread_id: Option<String>,
    pub pin_kind: String,
}

/// Requeue writes (`apply_run_resume_unavailable:272-295`): the run
/// row back to `QUEUED` with runner/pin/assigned/queue cleared, the
/// parent thread cleared when set (saved *before* the run row, both
/// inside the caller's transaction), and the pod drain `on_commit`.
/// `keep_pin` for a dedicated pin: Django drops the pin only for
/// locality pins (`if run.pin_kind != PinKind.DEDICATED`), so a
/// dedicated run is re-queued still pinned to its runner (§9.3).
#[derive(Debug, Clone, PartialEq)]
pub struct RequeuePlan {
    pub run_id: Uuid,
    pub parent_thread_clear: Option<Uuid>,
    pub after_commit: Option<LifecycleEffect>,
    pub keep_pin: bool,
}

/// Plan the requeue from the locked row. `None` from the fallback
/// lock means no-op (no plan, no effects).
pub fn plan_requeue_from_locked(run: &RequeueRunFacts) -> RequeuePlan {
    debug_assert!(
        run.parent_run_id.is_none() || run.parent_thread_id.is_some(),
        "dangling parent_run_id raises DoesNotExist in Django",
    );
    let parent_thread_clear = match (&run.parent_run_id, &run.parent_thread_id) {
        (Some(parent_id), Some(thread)) if !thread.is_empty() => Some(*parent_id),
        _ => None,
    };
    RequeuePlan {
        run_id: run.id,
        parent_thread_clear,
        after_commit: run
            .pod_id
            .map(|pod_id| LifecycleEffect::DrainPod { pod_id }),
        keep_pin: run.pin_kind == "dedicated",
    }
}

/// Requeue `UPDATE` (`apply_run_resume_unavailable:282-290`):
/// `save(update_fields=["status", "runner", "pinned_runner",
/// "assigned_at"])`, in that order. Params: `$1`
/// `queued`, `$2..$4` null, `$5` run id. Zero rows raise
/// `DatabaseError`.
pub fn requeue_update_sql() -> &'static str {
    "UPDATE \"agent_run\" SET \"status\" = $1, \"runner_id\" = $2, \
     \"pinned_runner_id\" = $3, \"assigned_at\" = $4, \"capacity_wait\" = $5 \
     WHERE \"agent_run\".\"id\" = $6"
}

/// Requeue `UPDATE` for a dedicated pin
/// (`apply_run_resume_unavailable:282-290`):
/// `save(update_fields=["status", "runner", "assigned_at"])`, in that
/// order — the pin is kept (§9.3). Params: `$1` `queued`, `$2..$3`
/// null, `$4` run id.
pub fn requeue_update_keep_pin_sql() -> &'static str {
    "UPDATE \"agent_run\" SET \"status\" = $1, \"runner_id\" = $2, \
     \"assigned_at\" = $3, \"capacity_wait\" = $4 \
     WHERE \"agent_run\".\"id\" = $5"
}

/// Parent thread clear (`apply_run_resume_unavailable:279-281`):
/// single-column `UPDATE` to `""`. Params: `$1` `""`, `$2` parent id.
pub fn parent_thread_clear_sql() -> &'static str {
    "UPDATE \"agent_run\" SET \"thread_id\" = $1 WHERE \"agent_run\".\"id\" = $2"
}

/// The busy rejection (`apply_assign_rejected_busy:321-322`): flip the
/// runner to `BUSY` first — so the pod drain cannot instantly
/// re-assign the run to the runner that just NACKed it — then the
/// shared requeue.
#[derive(Debug, Clone, PartialEq)]
pub struct AssignRejectedBusyPlan {
    pub busy_flip_runner_id: Uuid,
    pub requeue: RequeuePlan,
}

/// Plan the busy rejection: the flip plus [`plan_requeue_from_locked`].
pub fn plan_assign_rejected_busy(runner_id: Uuid, run: &RequeueRunFacts) -> AssignRejectedBusyPlan {
    AssignRejectedBusyPlan {
        busy_flip_runner_id: runner_id,
        requeue: plan_requeue_from_locked(run),
    }
}

/// The Muse auth-missing rejection: same DB effect as
/// [`plan_assign_rejected_busy`] (BUSY flip + requeue) so the pod drain
/// cannot instantly re-dispatch `agent_auth_missing` to the same
/// credential-less runner. Wire name `agent_auth_missing` distinguishes
/// telemetry from `assign_rejected_busy`.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentAuthMissingPlan {
    pub busy_flip_runner_id: Uuid,
    pub requeue: RequeuePlan,
}

/// Plan the auth-missing rejection: the flip plus [`plan_requeue_from_locked`].
pub fn plan_agent_auth_missing(runner_id: Uuid, run: &RequeueRunFacts) -> AgentAuthMissingPlan {
    AgentAuthMissingPlan {
        busy_flip_runner_id: runner_id,
        requeue: plan_requeue_from_locked(run),
    }
}

/// Runner `BUSY` flip (`apply_assign_rejected_busy:321`): single-column
/// update, no timestamp touch. Params: `$1` `busy`, `$2` runner id.
pub fn runner_busy_update_sql() -> &'static str {
    "UPDATE \"runner\" SET \"status\" = $1 WHERE \"runner\".\"id\" = $2"
}

/// Inputs to `finalize_run_terminal` (`run_lifecycle.py:402-412`).
/// `done_payload`/`tokens`/`model`/`refusal_category` are raw frame
/// values; `error_detail` the raw `detail` (stringified-and-checked,
/// since Django crashes on truthy non-strings here); `live` the
/// live-state snapshot; `runner` the enrich signals for `FAILED`;
/// `runner_failure_reason` the raw frame `reason` (the runner protocol's
/// `FailureReason`, PDASHOSS01-183 — `Null` on paths without one).
/// (`RunnerInfo` has no `PartialEq`, so neither does this struct.)
#[derive(Debug, Clone)]
pub struct TerminalUpdateInputs<'a> {
    pub status: AgentRunStatus,
    pub done_payload: &'a Value,
    pub error_detail: &'a Value,
    pub runner_failure_reason: &'a Value,
    pub refusal_category: &'a Value,
    pub tokens: &'a Value,
    pub model: &'a Value,
    pub live: Option<&'a LiveStateUsageFacts>,
    pub runner: Option<&'a RunnerInfo<'a>>,
}

/// Per-status terminal writes (`finalize_run_terminal:426-449`).
/// `status`/`ended_at` are always written (base of
/// the finalize values); `done_payload` only on `COMPLETED` (verbatim,
/// pre-merge — the merge runs in the finalize step against the locked
/// row); `error` on `COMPLETED` (`""`), `FAILED` (enriched, only when
/// the detail is non-empty) and `REFUSED` (raw, same gate);
/// `refusal_category` always on `REFUSED`; `failure_reason` always on
/// `FAILED` (classified from the *raw* detail plus the runner reason,
/// before enrichment — PDASHOSS01-183). Usage/model follow
/// [`usage_updates`] with the frame model winning.
#[derive(Debug, Clone, PartialEq)]
pub struct TerminalUpdates {
    pub status: AgentRunStatus,
    pub done_payload: Option<Value>,
    pub failure_reason: Option<String>,
    pub error: Option<String>,
    pub refusal_category: Option<RefusalCategory>,
    pub usage: Option<Value>,
    pub llm_model: Option<String>,
}

/// Plan the terminal writes. A late call for an already-closed run is
/// *not* decided here — first-writer-wins lives in the finalize lock;
/// the executing layer logs `run_lifecycle: ignoring late terminal
/// transition for closed run %s` (info, `pi_dash.runner.services.run_lifecycle`)
/// when the finalize step reports no row.
pub fn plan_terminal_updates(
    inputs: &TerminalUpdateInputs,
) -> Result<TerminalUpdates, LifecycleError> {
    let mut updates = TerminalUpdates {
        status: inputs.status,
        done_payload: None,
        failure_reason: None,
        error: None,
        refusal_category: None,
        usage: None,
        llm_model: None,
    };
    if inputs.status == AgentRunStatus::Completed {
        updates.done_payload = Some(inputs.done_payload.clone());
        updates.error = Some(String::new());
    }
    if inputs.status == AgentRunStatus::Failed {
        // `classify(error_detail, runner_reason=str(runner_failure_reason
        // or ""))`: `str(raw or "")` inside `classify`. A truthy
        // non-string detail classifies by its `str()` here and then
        // crashes the enrich step below, exactly as the source does.
        let raw = if py_truthy(inputs.error_detail) {
            py_str(inputs.error_detail)
        } else {
            String::new()
        };
        let runner_reason = if py_truthy(inputs.runner_failure_reason) {
            py_str(inputs.runner_failure_reason)
        } else {
            String::new()
        };
        updates.failure_reason = Some(
            classify_failure(&raw, &runner_reason, "")
                .value()
                .to_owned(),
        );
    }
    if inputs.status == AgentRunStatus::Failed && py_truthy(inputs.error_detail) {
        let detail = terminal_detail_str(inputs.error_detail)?;
        let model_owned = if py_truthy(inputs.model) {
            py_str(inputs.model)
        } else {
            String::new()
        };
        let enriched = enrich_run_error_for_reason(
            Some(detail),
            inputs.runner,
            Some(&model_owned),
            updates.failure_reason.as_deref(),
        );
        updates.error = Some(truncate_chars(&enriched, RUN_ERROR_MAX_CHARS));
    }
    if inputs.status == AgentRunStatus::Refused {
        updates.refusal_category = Some(normalize_refusal_category(inputs.refusal_category));
        if py_truthy(inputs.error_detail) {
            let detail = terminal_detail_str(inputs.error_detail)?;
            updates.error = Some(truncate_chars(detail, RUN_ERROR_MAX_CHARS));
        }
    }
    let merged = usage_updates(
        inputs.live,
        &payload_usage(inputs.done_payload),
        inputs.tokens,
    );
    updates.usage = merged.usage;
    updates.llm_model = merged.llm_model;
    let model_value = normalize_model(inputs.model);
    if !model_value.is_empty() {
        updates.llm_model = Some(model_value);
    }
    Ok(updates)
}

/// The truthy terminal detail as a string, or the source's crash for a
/// truthy non-string (`AttributeError` on `.strip`, `TypeError` on
/// `[:16000]`).
fn terminal_detail_str(detail: &Value) -> Result<&str, LifecycleError> {
    detail
        .as_str()
        .ok_or(LifecycleError::TerminalErrorDetailNotString)
}

/// Caller-`updates` extras for the finalize values, in exact dict
/// insertion order: per-status keys first (`done_payload`, `error` /
/// `refusal_category`, `error` / `failure_reason`, `error`), then `usage`,
/// then `llm_model`. `status`/`ended_at` are *not* extras —
/// they overwrite the finalize base in place.
pub fn terminal_extras(updates: &TerminalUpdates) -> Vec<(&'static str, SetValue)> {
    let mut extras = Vec::new();
    match updates.status {
        AgentRunStatus::Completed => {
            if let Some(payload) = &updates.done_payload {
                extras.push(("done_payload", SetValue::Json(payload.clone())));
            }
            if let Some(error) = &updates.error {
                extras.push(("error", SetValue::Text(error.clone())));
            }
        }
        AgentRunStatus::Refused => {
            if let Some(category) = &updates.refusal_category {
                extras.push((
                    "refusal_category",
                    SetValue::Text(category.value().to_owned()),
                ));
            }
            if let Some(error) = &updates.error {
                extras.push(("error", SetValue::Text(error.clone())));
            }
        }
        _ => {
            if let Some(reason) = &updates.failure_reason {
                extras.push(("failure_reason", SetValue::Text(reason.clone())));
            }
            if let Some(error) = &updates.error {
                extras.push(("error", SetValue::Text(error.clone())));
            }
        }
    }
    if let Some(usage) = &updates.usage {
        extras.push(("usage", SetValue::Json(usage.clone())));
    }
    if let Some(model) = &updates.llm_model {
        extras.push(("llm_model", SetValue::Text(model.clone())));
    }
    extras
}

/// Composed terminal path (`finalize_run_terminal:450-457`): the updates
/// plan plus the finalize values (expected runner bound by the
/// executing layer in the lock). Non-terminal statuses fail here, as
/// `finalize_agent_run` raises `ValueError` in the source.
pub fn plan_terminal_finalize(
    inputs: &TerminalUpdateInputs,
) -> Result<FinalizeValues, LifecycleError> {
    let updates = plan_terminal_updates(inputs)?;
    let extras = terminal_extras(&updates);
    plan_finalize_values(updates.status, &extras).map_err(|_| LifecycleError::NonTerminalStatus)
}

/// Infra-flavored detail check (`_post_failure_comment:363-365`):
/// case-sensitive prefix match on the *stripped* detail.
pub fn is_infra_failure_detail(stripped_detail: &str) -> bool {
    INFRA_FAILURE_DETAIL_PREFIXES
        .iter()
        .any(|prefix| stripped_detail.starts_with(prefix))
}

/// The failure comment's input (`_post_failure_comment`): the stripped
/// detail it will render, for the run it belongs to, and whether that
/// detail is infra noise. Everything else the comment needs — the stored
/// `failure_reason`, the clock effect, the dedupe verdict — is read by the
/// executing layer after the run re-read (PDASHOSS01-183), then fed to
/// [`failure_comment_gate`] and [`FailureCommentPlan::render`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailureCommentPlan {
    pub run_id: Uuid,
    pub detail: String,
    /// The detail starts with an [`INFRA_FAILURE_DETAIL_PREFIXES`] entry:
    /// kept off the thread unless the failure stops the clock.
    pub infra: bool,
}

/// Plan the failure comment (`_post_failure_comment`): strip and flag
/// infra noise. The executing layer then runs the row re-read, the clock
/// effect, the gate and the dedupe check (each can mean silence).
pub fn plan_failure_comment(error: &str, run_id: Uuid) -> FailureCommentPlan {
    let detail = py_strip(error);
    FailureCommentPlan {
        run_id,
        detail: detail.to_owned(),
        infra: is_infra_failure_detail(detail),
    }
}

/// The per-reason gate (`_post_failure_comment`, PDASHOSS01-183) run
/// after the re-read and before the dedupe check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureCommentGate {
    /// Silence: a failure the policy is about to free-retry, or infra
    /// noise that does not stop the clock.
    Suppress,
    /// Post the comment; `clock_stopped` adds the paused paragraph and
    /// raises the clock-stopped notification after the insert.
    Post { clock_stopped: bool },
}

/// Decide the gate from the predicted clock effect
/// ([`failure_clock_effect`][crate::orchestration::clock::failure_clock_effect],
/// the decision `_apply_failure_policy` makes when the run's `RUN_ENDED`
/// reconciles right after this hook): a free retry is silent; infra noise
/// is silent unless the clock stops — the user must hear about that.
/// NEWPIDASH-253 (DIFF-42) exempts `daemon_restart`: a daemon stop is
/// never silently free-retried — it always posts (one comment per
/// in-flight run, stating the trigger), even below the backstop.
pub fn failure_comment_gate(
    plan: &FailureCommentPlan,
    failure_reason: &str,
    effect: FailureClockEffect,
) -> FailureCommentGate {
    if RunFailureReason::from_value(py_strip(failure_reason))
        == Some(RunFailureReason::DaemonRestart)
    {
        return FailureCommentGate::Post {
            clock_stopped: effect.clock_stopped,
        };
    }
    if effect.free_retry {
        return FailureCommentGate::Suppress;
    }
    // A provider-quota auto-resume (PDASHOSS01-512) always posts: the issue
    // waits hours for the reset and the comment is what says so.
    if plan.infra && !effect.clock_stopped && effect.quota_resume.is_none() {
        return FailureCommentGate::Suppress;
    }
    FailureCommentGate::Post {
        clock_stopped: effect.clock_stopped,
    }
}

/// The paused paragraph's text (`_post_failure_comment`).
const CLOCK_STOPPED_PARAGRAPH: &str = "Automatic runs on this issue are paused — no further tick budget will be spent on this failure. Once it is fixed, press Re-tick (or Run AI) to resume.";

/// The auto-resume paragraph for a provider-quota failure (PDASHOSS01-512),
/// in place of the paused paragraph. Re-tick is not offered: the clock is
/// still armed, so only Run AI starts a run sooner.
pub fn quota_resume_paragraph(resume: &QuotaResume) -> String {
    let at = resume.at.format("%b %-d, %Y %H:%M UTC");
    if resume.reset_known {
        format!(
            "Automatic runs on this issue are paused until the provider quota resets. Open Dash will resume the issue on its own after {at}. Press Run AI to try sooner."
        )
    } else {
        format!(
            "Automatic runs on this issue are paused. The provider didn't say when the quota resets, so Open Dash will try again on its own after {at}. Press Run AI to try sooner."
        )
    }
}

/// Where a run ran, for the trailing `Runner:` line (NEWPIDASH-253,
/// DIFF-42). `machine` is already resolved (dev-machine label, else
/// dev-machine host label, else runner host label); `None` means no
/// machine label was stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerIdentity {
    pub runner_name: String,
    pub machine: Option<String>,
}

impl RunnerIdentity {
    /// Resolve the machine label exactly as diagnostics `_runner_location`
    /// does: dev-machine `label` wins over `host_label`, falling back to
    /// the runner's `host_label`. Returns `None` when there is no runner
    /// name to display (the comment then omits the line).
    pub fn new(
        runner_name: Option<&str>,
        runner_host_label: Option<&str>,
        machine_label: Option<&str>,
        machine_host_label: Option<&str>,
    ) -> Option<Self> {
        let name = py_strip(runner_name.unwrap_or(""));
        if name.is_empty() {
            return None;
        }
        let mut machine = py_strip(machine_label.unwrap_or(""));
        if machine.is_empty() {
            machine = py_strip(machine_host_label.unwrap_or(""));
        }
        if machine.is_empty() {
            machine = py_strip(runner_host_label.unwrap_or(""));
        }
        Some(Self {
            runner_name: name.to_owned(),
            machine: if machine.is_empty() {
                None
            } else {
                Some(machine.to_owned())
            },
        })
    }

    /// The `Runner:` line's text (NEWPIDASH-253): `Runner: <name> on
    /// <machine>`, or `Runner: <name>` without a machine.
    pub fn line(&self) -> String {
        match &self.machine {
            Some(machine) => format!("Runner: {} on {machine}", self.runner_name),
            None => format!("Runner: {}", self.runner_name),
        }
    }
}

/// A rendered failure comment plus what the clock-stopped notification
/// reuses (`label`, `action`).
#[derive(Debug, Clone, PartialEq)]
pub struct RenderedFailureComment {
    pub comment: CommentPlan,
    pub clock_stopped: bool,
    pub label: String,
    pub action: String,
}

impl FailureCommentPlan {
    /// Render the body (`_post_failure_comment`, PDASHOSS01-183): the
    /// reason label + action header (plain `Run failed.` for an unknown or
    /// empty reason), the paused paragraph when the clock stopped, then
    /// the `<pre>` detail — or `(no diagnostic detail)` when there is
    /// neither a detail nor a label — then the trailing `Runner:` line
    /// (NEWPIDASH-253, DIFF-42) when `runner` is `Some`. Each argument
    /// escaped as `format_html` does.
    pub fn render(
        &self,
        failure_reason: &str,
        clock_stopped: bool,
        runner: Option<&RunnerIdentity>,
    ) -> RenderedFailureComment {
        self.render_with_quota_resume(failure_reason, clock_stopped, None, runner)
    }

    /// [`Self::render`] plus the provider-quota auto-resume paragraph
    /// (PDASHOSS01-512) when the clock effect planned one; it takes the
    /// paused paragraph's place.
    pub fn render_with_quota_resume(
        &self,
        failure_reason: &str,
        clock_stopped: bool,
        quota_resume: Option<&QuotaResume>,
        runner: Option<&RunnerIdentity>,
    ) -> RenderedFailureComment {
        let reason = py_strip(failure_reason);
        let label = RunFailureReason::from_value(reason)
            .map(|known| known.label())
            .unwrap_or("");
        let action = classify_run_error_for_reason(Some(&self.detail), Some(reason))
            .map(|diagnostic| diagnostic.action)
            .unwrap_or_default();
        let mut html = String::new();
        if label.is_empty() {
            html.push_str("<p><strong>Run failed.</strong></p>");
        } else {
            let suffix = if action.is_empty() {
                String::new()
            } else {
                format!(" {action}")
            };
            html.push_str(&format!(
                "<p><strong>Run failed — {}.</strong>{}</p>",
                escape_html(label),
                escape_html(&suffix)
            ));
        }
        if let Some(resume) = quota_resume {
            html.push_str(&format!(
                "<p>{}</p>",
                escape_html(&quota_resume_paragraph(resume))
            ));
        } else if clock_stopped {
            html.push_str(&format!("<p>{}</p>", escape_html(CLOCK_STOPPED_PARAGRAPH)));
        }
        if !self.detail.is_empty() {
            html.push_str(&format!("<pre>{}</pre>", escape_html(&self.detail)));
        } else if label.is_empty() {
            html.push_str(&format!("<p>{}</p>", escape_html("(no diagnostic detail)")));
        }
        if let Some(identity) = runner {
            html.push_str(&format!("<p>{}</p>", escape_html(&identity.line())));
        }
        RenderedFailureComment {
            comment: CommentPlan::failure(html, self.run_id),
            clock_stopped,
            label: label.to_owned(),
            action,
        }
    }
}

/// `Notification.sender` for the clock-stopped notification
/// (`_notify_clock_stopped`, PDASHOSS01-183).
pub const CLOCK_STOPPED_SENDER: &str = "in_app:agent_runs:clock_stopped";

/// `Notification.entity_name` for the clock-stopped notification.
pub const CLOCK_STOPPED_ENTITY_NAME: &str = "issue";

/// One receiver candidate (`issue.created_by`, then `run.runner.owner`):
/// the user id when the FK is set, plus the two flags the filter reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReceiverCandidate {
    pub user_id: Option<Uuid>,
    pub is_active: bool,
    pub is_bot: bool,
}

/// `_notify_clock_stopped`'s receiver loop: candidates in order, the
/// first occurrence of an id wins, inactive users and bots are skipped.
/// An empty answer means no notification at all.
pub fn clock_stopped_receivers(candidates: &[ReceiverCandidate]) -> Vec<Uuid> {
    let mut receivers: Vec<Uuid> = Vec::new();
    for candidate in candidates {
        let Some(user_id) = candidate.user_id else {
            continue;
        };
        if receivers.contains(&user_id) {
            continue;
        }
        if !candidate.is_active || candidate.is_bot {
            continue;
        }
        receivers.push(user_id);
    }
    receivers
}

/// `_notify_clock_stopped`'s `message_html` (`format_html`, each argument
/// escaped).
pub fn clock_stopped_message_html(issue_name: &str, label: &str, action: &str) -> String {
    let label = if label.is_empty() {
        "the last run failed"
    } else {
        label
    };
    let action = if action.is_empty() {
        "Fix the cause, then press Re-tick to resume."
    } else {
        action
    };
    format!(
        "<p>Automatic agent runs on <strong>{}</strong> are paused: {}. {}</p>",
        escape_html(issue_name),
        escape_html(label),
        escape_html(action)
    )
}

/// The issue half of the clock-stopped notification's `data`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockStoppedIssue<'a> {
    pub id: Uuid,
    pub name: &'a str,
    /// `str(issue.project.identifier) if issue.project_id else ""`.
    pub project_identifier: &'a str,
    pub sequence_id: i32,
}

/// `_notify_clock_stopped`'s `data` payload, in the source dict order.
pub fn clock_stopped_data(
    issue: &ClockStoppedIssue<'_>,
    run_id: Uuid,
    failure_reason: &str,
    action: &str,
) -> Value {
    serde_json::json!({
        "issue": {
            "id": issue.id.to_string(),
            "name": issue.name,
            "identifier": issue.project_identifier,
            "sequence_id": issue.sequence_id,
        },
        "agent_run": {
            "id": run_id.to_string(),
            "failure_reason": failure_reason,
            "action": action,
        },
    })
}

/// Clock-stopped notification `INSERT` (`Notification.objects.bulk_create`
/// — no `save()`, so the audit FKs stay NULL), one row per call: `$1` id,
/// `$2`/`$3` now, `$4` workspace, `$5` project, `$6` data, `$7` issue id
/// (`entity_identifier`), `$8` `"issue"`, `$9` title (issue name), `$10`
/// message html, `$11` sender, `$12` receiver. `message`,
/// `message_stripped`, `triggered_by` and the three state stamps are NULL.
pub fn clock_stopped_notification_insert_sql() -> &'static str {
    "INSERT INTO \"notifications\" (\"id\", \"created_at\", \"updated_at\", \"created_by_id\", \"updated_by_id\", \"deleted_at\", \"workspace_id\", \"project_id\", \"data\", \"entity_identifier\", \"entity_name\", \"title\", \"message\", \"message_html\", \"message_stripped\", \"sender\", \"triggered_by_id\", \"receiver_id\", \"read_at\", \"snoozed_till\", \"archived_at\") VALUES ($1, $2, $3, NULL, NULL, NULL, $4, $5, $6, $7, $8, $9, NULL, $10, NULL, $11, NULL, $12, NULL, NULL, NULL)"
}

// ---------------------------------------------------------------------------
// SeaORM lifecycle kernel
// ---------------------------------------------------------------------------
//
// The statements above as SeaORM / sea-query builders for the executing
// drivers (`opendash_db::orm_tx::TxConn` over the endpoint transaction, or
// a pool connection). Same predicates, locks, ordering and `LIMIT`s as
// the text twins; each read projects only the columns its planner
// consumes (the full-row `select_related` fetches carry nothing else
// into the plans).

/// `_matching_live_state` ([`live_state_by_runner_sql`]): the usage and
/// model snapshot for the run on this runner, `LIMIT 1`, no ordering.
pub fn live_state_usage_select(
    runner_id: Uuid,
    run_id: Uuid,
) -> sea_orm::Selector<sea_orm::SelectGetableTuple<(Value, Option<String>)>> {
    use orm::runner_live_state::{Column, Entity};
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};
    Entity::find()
        .select_only()
        .columns([Column::Usage, Column::LlmModel])
        .filter(Column::ObservedRunId.eq(run_id))
        .filter(Column::RunnerId.eq(runner_id))
        .limit(1)
        .into_tuple::<(Value, Option<String>)>()
}

/// Run [`live_state_usage_select`]: the snapshot facts, or `None` when
/// the runner recorded none for this run.
pub async fn live_state_usage_facts(
    db: &impl sea_orm::ConnectionTrait,
    runner_id: Uuid,
    run_id: Uuid,
) -> Result<Option<LiveStateUsageFacts>, sea_orm::DbErr> {
    Ok(live_state_usage_select(runner_id, run_id)
        .one(db)
        .await?
        .map(|(usage, llm_model)| LiveStateUsageFacts { usage, llm_model }))
}

/// Pause lock ([`lock_run_for_pause_sql`]): the run by id + runner,
/// neither terminal nor `CANCEL_REQUESTED`, `ORDER BY created_at DESC
/// LIMIT 1 FOR UPDATE`; reads the id and the stored `done_payload`.
pub fn lock_run_for_pause_select(
    run_id: Uuid,
    runner_id: Uuid,
) -> sea_orm::Selector<sea_orm::SelectGetableTuple<(Uuid, Option<Value>)>> {
    use orm::agent_run::{Column, Entity};
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
    Entity::find()
        .select_only()
        .columns([Column::Id, Column::DonePayload])
        .filter(Column::Id.eq(run_id))
        .filter(Column::RunnerId.eq(runner_id))
        .filter(
            Column::Status.is_not_in(
                opendash_types::runner_runs::TERMINAL_RUN_STATUSES
                    .iter()
                    .map(AgentRunStatus::value),
            ),
        )
        .filter(Column::Status.ne(AgentRunStatus::CancelRequested.value()))
        .order_by_desc(Column::CreatedAt)
        .limit(1)
        .lock_exclusive()
        .into_tuple::<(Uuid, Option<Value>)>()
}

/// Run [`lock_run_for_pause_select`]: `(id, stored done_payload)`, or
/// `None` on a lost race.
pub async fn lock_run_for_pause(
    db: &impl sea_orm::ConnectionTrait,
    run_id: Uuid,
    runner_id: Uuid,
) -> Result<Option<(Uuid, Option<Value>)>, sea_orm::DbErr> {
    lock_run_for_pause_select(run_id, runner_id).one(db).await
}

/// Pause `UPDATE` ([`pause_update_sql`]): `status`, the merged
/// `done_payload`, then `usage` / `llm_model` when the plan carries
/// them.
pub fn pause_update_statement(
    plan: &PauseUpdatePlan,
    run_id: Uuid,
) -> sea_orm::UpdateMany<orm::agent_run::Entity> {
    use orm::agent_run::{Column, Entity};
    use sea_orm::sea_query::Expr;
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    let mut update = Entity::update_many()
        .col_expr(
            Column::Status,
            Expr::value(AgentRunStatus::PausedAwaitingInput.value()),
        )
        .col_expr(Column::DonePayload, Expr::value(plan.done_payload.clone()));
    if let Some(usage) = &plan.usage {
        update = update.col_expr(Column::Usage, Expr::value(usage.clone()));
    }
    if let Some(model) = &plan.llm_model {
        update = update.col_expr(Column::LlmModel, Expr::value(model.clone()));
    }
    update.filter(Column::Id.eq(run_id))
}

/// Run [`pause_update_statement`]; returns the rows written.
pub async fn pause_update(
    db: &impl sea_orm::ConnectionTrait,
    plan: &PauseUpdatePlan,
    run_id: Uuid,
) -> Result<u64, sea_orm::DbErr> {
    Ok(pause_update_statement(plan, run_id)
        .exec(db)
        .await?
        .rows_affected)
}

/// The failure-comment re-read ([`failure_reread_sql`]): the run's work
/// item plus the joined issue's id / project / workspace (`None` without
/// an issue row — `LEFT JOIN`). The `projects` leg Django adds is a
/// primary-key join nothing reads. NEWPIDASH-253 (DIFF-42) adds the
/// runner + dev-machine legs for [`RunnerIdentity`] (`None` without a
/// `runner_id` or without those rows — the comment omits the line).
#[derive(Debug, Clone, PartialEq, Eq, sea_orm::FromQueryResult)]
pub struct FailureRereadRow {
    pub work_item_id: Option<Uuid>,
    pub issue_id: Option<Uuid>,
    pub issue_project_id: Option<Uuid>,
    pub issue_workspace_id: Option<Uuid>,
    /// The stored canonical reason (PDASHOSS01-183); blank pre-backfill.
    pub failure_reason: String,
    /// The run's `phase_kind` (`""` when never set) — the failure policy's
    /// stage guard.
    pub phase_kind: String,
    /// The joined issue's `state_id` — the failure policy's bucket guard.
    pub issue_state_id: Option<Uuid>,
    pub runner_name: Option<String>,
    pub runner_host_label: Option<String>,
    pub machine_label: Option<String>,
    pub machine_host_label: Option<String>,
}

impl FailureRereadRow {
    /// The trailing `Runner:` identity for this run (NEWPIDASH-253):
    /// `None` when the run has no runner name to display.
    pub fn runner_identity(&self) -> Option<RunnerIdentity> {
        RunnerIdentity::new(
            self.runner_name.as_deref(),
            self.runner_host_label.as_deref(),
            self.machine_label.as_deref(),
            self.machine_host_label.as_deref(),
        )
    }
}

/// `agent_run.work_item_id -> issues.id` (trimmed from the entity).
fn work_item_rel() -> sea_orm::RelationDef {
    use sea_orm::EntityTrait;
    orm::agent_run::Entity::belongs_to(orm::issues::Entity)
        .from(orm::agent_run::Column::WorkItemId)
        .to(orm::issues::Column::Id)
        .into()
}

/// `agent_run.runner_id -> runner.id` (NEWPIDASH-253).
fn failure_runner_rel() -> sea_orm::RelationDef {
    use sea_orm::EntityTrait;
    orm::agent_run::Entity::belongs_to(orm::runner::Entity)
        .from(orm::agent_run::Column::RunnerId)
        .to(orm::runner::Column::Id)
        .into()
}

/// `runner.dev_machine_id -> dev_machine.id` (NEWPIDASH-253).
fn failure_dev_machine_rel() -> sea_orm::RelationDef {
    use sea_orm::EntityTrait;
    orm::runner::Entity::belongs_to(orm::dev_machine::Entity)
        .from(orm::runner::Column::DevMachineId)
        .to(orm::dev_machine::Column::Id)
        .into()
}

/// Failure re-read ([`failure_reread_sql`]): run `LEFT JOIN issues` +
/// `LEFT JOIN runner` + `LEFT JOIN dev_machine`,
/// `ORDER BY created_at DESC LIMIT 1`.
pub fn failure_reread_select(
    run_id: Uuid,
) -> sea_orm::Selector<sea_orm::SelectModel<FailureRereadRow>> {
    use orm::agent_run::{Column, Entity};
    use sea_orm::{ColumnTrait, EntityTrait, JoinType, QueryFilter, QueryOrder, QuerySelect};
    Entity::find()
        .select_only()
        .column(Column::WorkItemId)
        .column_as(orm::issues::Column::Id, "issue_id")
        .column_as(orm::issues::Column::ProjectId, "issue_project_id")
        .column_as(orm::issues::Column::WorkspaceId, "issue_workspace_id")
        .column(Column::FailureReason)
        .column(Column::PhaseKind)
        .column_as(orm::issues::Column::StateId, "issue_state_id")
        .column_as(orm::runner::Column::Name, "runner_name")
        .column_as(orm::runner::Column::HostLabel, "runner_host_label")
        .column_as(orm::dev_machine::Column::Label, "machine_label")
        .column_as(orm::dev_machine::Column::HostLabel, "machine_host_label")
        .join(JoinType::LeftJoin, work_item_rel())
        .join(JoinType::LeftJoin, failure_runner_rel())
        .join(JoinType::LeftJoin, failure_dev_machine_rel())
        .filter(Column::Id.eq(run_id))
        .order_by_desc(Column::CreatedAt)
        .limit(1)
        .into_model::<FailureRereadRow>()
}

/// Run [`failure_reread_select`].
pub async fn failure_reread(
    db: &impl sea_orm::ConnectionTrait,
    run_id: Uuid,
) -> Result<Option<FailureRereadRow>, sea_orm::DbErr> {
    failure_reread_select(run_id).one(db).await
}

/// Pending-entry ticker lookup ([`ticker_pending_entry_sql`]): the live,
/// enabled, pending ticker of the issue, `LIMIT 1`, no ordering.
pub fn ticker_pending_entry_select(
    issue_id: Uuid,
) -> sea_orm::Selector<sea_orm::SelectGetableTuple<Uuid>> {
    use orm::issue_agent_ticker::{Column, Entity};
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};
    Entity::find()
        .select_only()
        .column(Column::Id)
        .filter(Column::DeletedAt.is_null())
        .filter(Column::Enabled.eq(true))
        .filter(Column::IssueId.eq(issue_id))
        .filter(Column::PendingEntry.eq(true))
        .limit(1)
        .into_tuple::<Uuid>()
}

/// Run [`ticker_pending_entry_select`].
pub async fn ticker_pending_entry(
    db: &impl sea_orm::ConnectionTrait,
    issue_id: Uuid,
) -> Result<Option<Uuid>, sea_orm::DbErr> {
    ticker_pending_entry_select(issue_id).one(db).await
}

/// Failure-comment dedupe probe ([`comment_dedupe_exists_sql`]): a live
/// comment by this speaker run on the issue, `LIMIT 1`.
pub fn comment_dedupe_select(
    issue_id: Uuid,
    speaker_run_id: Uuid,
    speaker: CommentSpeaker,
) -> sea_orm::Selector<sea_orm::SelectGetableTuple<Uuid>> {
    use orm::issue_comments::{Column, Entity};
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};
    Entity::find()
        .select_only()
        .column(Column::Id)
        .filter(Column::DeletedAt.is_null())
        .filter(Column::IssueId.eq(issue_id))
        .filter(Column::SpeakerAgentRunId.eq(speaker_run_id))
        .filter(Column::SpeakerType.eq(speaker.value()))
        .limit(1)
        .into_tuple::<Uuid>()
}

/// Run [`comment_dedupe_select`]: whether such a comment exists.
pub async fn comment_dedupe_exists(
    db: &impl sea_orm::ConnectionTrait,
    issue_id: Uuid,
    speaker_run_id: Uuid,
    speaker: CommentSpeaker,
) -> Result<bool, sea_orm::DbErr> {
    Ok(comment_dedupe_select(issue_id, speaker_run_id, speaker)
        .one(db)
        .await?
        .is_some())
}

/// Parent thread clear ([`parent_thread_clear_sql`]): `thread_id = ''`
/// on the parent row.
pub fn parent_thread_clear_statement(
    parent_id: Uuid,
) -> sea_orm::UpdateMany<orm::agent_run::Entity> {
    use orm::agent_run::{Column, Entity};
    use sea_orm::sea_query::Expr;
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    Entity::update_many()
        .col_expr(Column::ThreadId, Expr::value(String::new()))
        .filter(Column::Id.eq(parent_id))
}

/// Run [`parent_thread_clear_statement`]; returns the rows written.
pub async fn parent_thread_clear(
    db: &impl sea_orm::ConnectionTrait,
    parent_id: Uuid,
) -> Result<u64, sea_orm::DbErr> {
    Ok(parent_thread_clear_statement(parent_id)
        .exec(db)
        .await?
        .rows_affected)
}

/// Requeue `UPDATE` ([`requeue_update_sql`]): `QUEUED`, runner /
/// pinned runner / `assigned_at` cleared.
pub fn requeue_update_statement(run_id: Uuid) -> sea_orm::UpdateMany<orm::agent_run::Entity> {
    use orm::agent_run::{Column, Entity};
    use sea_orm::sea_query::{Expr, Keyword, SimpleExpr};
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    Entity::update_many()
        .col_expr(Column::Status, Expr::value(AgentRunStatus::Queued.value()))
        .col_expr(Column::RunnerId, SimpleExpr::Keyword(Keyword::Null))
        .col_expr(Column::PinnedRunnerId, SimpleExpr::Keyword(Keyword::Null))
        .col_expr(Column::AssignedAt, SimpleExpr::Keyword(Keyword::Null))
        .col_expr(Column::CapacityWait, SimpleExpr::Keyword(Keyword::Null))
        .filter(Column::Id.eq(run_id))
}

/// Run [`requeue_update_statement`]; returns the rows written.
pub async fn requeue_update(
    db: &impl sea_orm::ConnectionTrait,
    run_id: Uuid,
) -> Result<u64, sea_orm::DbErr> {
    Ok(requeue_update_statement(run_id)
        .exec(db)
        .await?
        .rows_affected)
}

/// Requeue `UPDATE` for a dedicated pin (`apply_run_resume_unavailable:
/// 272-290`): `save(update_fields=["status", "runner", "assigned_at"])`
/// — the pin and its kind are kept, so the run is re-queued still
/// pinned to the issue's dedicated runner (§9.3).
pub fn requeue_update_keep_pin_statement(
    run_id: Uuid,
) -> sea_orm::UpdateMany<orm::agent_run::Entity> {
    use orm::agent_run::{Column, Entity};
    use sea_orm::sea_query::{Expr, Keyword, SimpleExpr};
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    Entity::update_many()
        .col_expr(Column::Status, Expr::value(AgentRunStatus::Queued.value()))
        .col_expr(Column::RunnerId, SimpleExpr::Keyword(Keyword::Null))
        .col_expr(Column::AssignedAt, SimpleExpr::Keyword(Keyword::Null))
        .col_expr(Column::CapacityWait, SimpleExpr::Keyword(Keyword::Null))
        .filter(Column::Id.eq(run_id))
}

/// Run [`requeue_update_keep_pin_statement`]; returns the rows written.
pub async fn requeue_update_keep_pin(
    db: &impl sea_orm::ConnectionTrait,
    run_id: Uuid,
) -> Result<u64, sea_orm::DbErr> {
    Ok(requeue_update_keep_pin_statement(run_id)
        .exec(db)
        .await?
        .rows_affected)
}

/// Runner `BUSY` flip ([`runner_busy_update_sql`]): single-column
/// update, no timestamp touch.
pub fn runner_busy_update_statement(runner_id: Uuid) -> sea_orm::UpdateMany<orm::runner::Entity> {
    use orm::runner::{Column, Entity};
    use sea_orm::sea_query::Expr;
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    Entity::update_many()
        .col_expr(Column::Status, Expr::value("busy"))
        .filter(Column::Id.eq(runner_id))
}

/// Run [`runner_busy_update_statement`]; zero rows are fine (a queryset
/// `update`).
pub async fn runner_busy_update(
    db: &impl sea_orm::ConnectionTrait,
    runner_id: Uuid,
) -> Result<u64, sea_orm::DbErr> {
    Ok(runner_busy_update_statement(runner_id)
        .exec(db)
        .await?
        .rows_affected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendash_types::runner_runs::TERMINAL_RUN_STATUSES;
    use serde_json::json;

    static FIXTURE: &str =
        include_str!("../../../../fixtures/runner_runs/fx-run-05-lifecycle.golden.json");

    fn fixture() -> Value {
        serde_json::from_str(FIXTURE).expect("fixture parses")
    }

    fn json_value(text: &str) -> Value {
        serde_json::from_str(text).expect("json parses")
    }

    // ------------------------------------------------------------------
    // normalizers
    // ------------------------------------------------------------------

    #[test]
    fn terminal_in_list_matches_l1_tuple_order() {
        // The order every lock statement binds its `IN` list in.
        let l1: Vec<&str> = TERMINAL_RUN_STATUSES.iter().map(|s| s.value()).collect();
        assert_eq!(
            l1,
            ["completed", "failed", "cancelled", "blocked", "refused"]
        );
    }

    #[test]
    fn normalize_model_matches_python_battery() {
        // Differential oracle: /tmp/dj534diff.py `model:*` (real `str(raw or "").strip()[:128]`).
        let cases: Vec<(Value, &str)> = vec![
            (Value::Null, ""),
            (json!(true), "True"),
            (json!(false), ""),
            (json!(5), "5"),
            (json!(-3), "-3"),
            (json!(5.0), "5.0"),
            (json!(0.1), "0.1"),
            (json!(1e16), "1e+16"),
            (json!(1e-5), "1e-05"),
            (json!("abc"), "abc"),
            (json!("  \t x \n "), "x"),
            (json!("\u{1c}full\u{1c}"), "full"),
            (json!([]), ""),
            (json!({}), ""),
        ];
        for (input, expected) in cases {
            assert_eq!(normalize_model(&input), expected, "input {input}");
        }
        // Beyond u64 the digits are already f64: renders like the
        // equivalent float (see `py_num_str`).
        let big = json_value("1000000000000000000000000000000");
        assert_eq!(normalize_model(&big), "1e+30");
        // Containers stringify in repr form (key order follows the map).
        assert_eq!(normalize_model(&json!([1, "a"])), "[1, 'a']");
        assert_eq!(normalize_model(&json!({"a": 1})), "{'a': 1}");
        // 128 chars, never splitting UTF-8.
        assert_eq!(normalize_model(&json!("y".repeat(200))).len(), 128);
        let wide = normalize_model(&json!("—".repeat(200)));
        assert_eq!(wide.chars().count(), 128);
        assert_eq!(wide, "—".repeat(128));
    }

    #[test]
    fn normalize_refusal_category_matches_python_battery() {
        // Differential oracle: /tmp/dj534diff.py `ref:*`.
        let cases: Vec<(Value, RefusalCategory)> = vec![
            (json!("cyber"), RefusalCategory::Cyber),
            (json!("CYBER"), RefusalCategory::Cyber),
            (json!(" Cyber "), RefusalCategory::Cyber),
            (json!("bio"), RefusalCategory::Bio),
            (
                json!("reasoning_extraction"),
                RefusalCategory::ReasoningExtraction,
            ),
            (json!("bogus"), RefusalCategory::Unknown),
            (json!(""), RefusalCategory::Unknown),
            (Value::Null, RefusalCategory::Unknown),
            (json!(0), RefusalCategory::Unknown),
            (json!(5), RefusalCategory::Unknown),
            (json!(true), RefusalCategory::Unknown),
            (json!("UNKNOWN"), RefusalCategory::Unknown),
        ];
        for (input, expected) in cases {
            assert_eq!(
                normalize_refusal_category(&input),
                expected,
                "input {input}"
            );
        }
    }

    #[test]
    fn has_project_move_handoff_reads_config_key() {
        assert_eq!(PROJECT_MOVE_HANDOFF_CONFIG_KEY, "_project_move_handoff");
        assert!(!has_project_move_handoff(&json!({})));
        assert!(!has_project_move_handoff(&Value::Null));
        assert!(!has_project_move_handoff(&json!({"other": 1})));
        assert!(!has_project_move_handoff(
            &json!({"_project_move_handoff": {}})
        ));
        assert!(!has_project_move_handoff(
            &json!({"_project_move_handoff": ""})
        ));
        assert!(has_project_move_handoff(
            &json!({"_project_move_handoff": {"target": "p"}})
        ));
        assert!(has_project_move_handoff(
            &json!({"_project_move_handoff": "x"})
        ));
        // Unreachable shape (dict-defaulted column): reads as absent.
        assert!(!has_project_move_handoff(&json!("nope")));
    }

    #[test]
    fn payload_usage_extracts_usage_or_null() {
        assert_eq!(
            payload_usage(&json!({"usage": {"input": 1}})),
            json!({"input": 1})
        );
        assert_eq!(payload_usage(&json!({"conclusion": "x"})), Value::Null);
        assert_eq!(payload_usage(&Value::Null), Value::Null);
        assert_eq!(payload_usage(&json!([1])), Value::Null);
    }

    // ------------------------------------------------------------------
    // usage updates
    // ------------------------------------------------------------------

    fn live_state(usage: Value, llm_model: Option<&str>) -> LiveStateUsageFacts {
        LiveStateUsageFacts {
            usage,
            llm_model: llm_model.map(str::to_owned),
        }
    }

    #[test]
    fn usage_updates_merge_three_sources_fresher_wins() {
        let live = live_state(json!({"input_tokens": 1}), Some("live-model"));
        let updates = usage_updates(
            Some(&live),
            &json!({"input_tokens": 12}),
            &json!({"input": 20, "output": 5, "total": 15}),
        );
        let usage = updates.usage.expect("usage reported");
        // Provider-shape payload normalizes; canonical tokens win per key.
        assert_eq!(usage.get("input").and_then(Value::as_i64), Some(20));
        assert_eq!(usage.get("output").and_then(Value::as_i64), Some(5));
        assert_eq!(usage.get("total").and_then(Value::as_i64), Some(15));
        assert_eq!(updates.llm_model.as_deref(), Some("live-model"));
    }

    #[test]
    fn usage_updates_empty_when_nothing_reported() {
        assert_eq!(
            usage_updates(None, &Value::Null, &Value::Null),
            UsageUpdates {
                usage: None,
                llm_model: None,
            }
        );
        let live = live_state(json!({}), None);
        let updates = usage_updates(Some(&live), &Value::Null, &Value::Null);
        assert_eq!(updates.usage, None);
        assert_eq!(updates.llm_model, None);
    }

    #[test]
    fn usage_updates_truncates_snapshot_model() {
        let live = live_state(json!({"input": 1}), Some(&"m".repeat(200)));
        let updates = usage_updates(Some(&live), &Value::Null, &Value::Null);
        assert_eq!(updates.llm_model.as_deref().map(str::len), Some(128));
        let live = live_state(json!({"input": 1}), Some(""));
        assert_eq!(
            usage_updates(Some(&live), &Value::Null, &Value::Null).llm_model,
            None
        );
    }

    // ------------------------------------------------------------------
    // pause
    // ------------------------------------------------------------------

    #[test]
    fn pause_lock_matrix() {
        use AgentRunStatus::*;
        for status in [
            Queued,
            Assigned,
            WaitingForWorktree,
            Running,
            AwaitingApproval,
            AwaitingReauth,
            PausedAwaitingInput,
        ] {
            assert!(pause_lock_passes(status), "{status} locks");
        }
        for status in [
            CancelRequested,
            Completed,
            Failed,
            Cancelled,
            Blocked,
            Refused,
        ] {
            assert!(!pause_lock_passes(status), "{status} no-ops");
        }
        let fx = fixture();
        let noops = fx.get("apply_run_paused_noops").expect("noops");
        assert_eq!(
            noops.get("terminal_still").and_then(Value::as_str),
            Some("completed")
        );
        assert_eq!(
            noops.get("cancel_requested_still").and_then(Value::as_str),
            Some("cancel_requested")
        );
        assert_eq!(
            noops.get("no_work_item_status").and_then(Value::as_str),
            Some("paused_awaiting_input")
        );
    }

    #[test]
    fn requeue_lock_matrix() {
        for status in TERMINAL_RUN_STATUSES {
            assert!(!requeue_lock_passes(status), "{status} no-ops");
        }
        assert!(requeue_lock_passes(AgentRunStatus::Running));
        assert!(requeue_lock_passes(AgentRunStatus::CancelRequested));
        assert!(requeue_lock_passes(AgentRunStatus::Assigned));
        let fx = fixture();
        assert_eq!(
            fx["resume_unavailable_extra"]
                .get("terminal_still")
                .and_then(Value::as_str),
            Some("failed")
        );
    }

    #[test]
    fn pause_update_merges_payload_and_overrides_model() {
        let stored = json!({"status": "progressed", "note": "n", "yielded_at": "t"});
        let payload = json!({"summary": "did things"});
        let live = live_state(json!({"input": 1}), Some("live-model"));
        let plan = plan_pause_update(
            &stored,
            &payload,
            &Value::Null,
            &json!("frame-model"),
            Some(&live),
        );
        // Yield keys survive onto the incoming payload.
        assert_eq!(
            plan.done_payload.get("summary").and_then(Value::as_str),
            Some("did things")
        );
        assert_eq!(
            plan.done_payload.get("status").and_then(Value::as_str),
            Some("progressed")
        );
        assert_eq!(
            plan.done_payload.get("yielded_at").and_then(Value::as_str),
            Some("t")
        );
        // Frame model beats the snapshot.
        assert_eq!(plan.llm_model.as_deref(), Some("frame-model"));
        assert!(plan.usage.is_some());
        // No model anywhere: snapshot-absent stays absent.
        let plan = plan_pause_update(&stored, &payload, &Value::Null, &Value::Null, None);
        assert_eq!(plan.llm_model, None);
        // Empty-string model does not override either.
        let plan = plan_pause_update(&stored, &payload, &Value::Null, &json!(""), Some(&live));
        assert_eq!(plan.llm_model.as_deref(), Some("live-model"));
    }

    #[test]
    fn pause_comment_html_matches_fixture() {
        let fx = fixture();
        let html = fx["apply_run_paused"]["comments"][0]
            .get("comment_html")
            .and_then(Value::as_str)
            .expect("comment html");
        assert_eq!(
            pause_comment_html(Some("Which DB?"), Some("did things")).as_deref(),
            Some(html)
        );
        assert_eq!(
            pause_comment_html(Some("Which DB?"), None).as_deref(),
            Some("<p><strong>Agent paused — question:</strong></p><p>Which DB?</p>")
        );
        assert_eq!(
            pause_comment_html(None, Some("did things")).as_deref(),
            Some("<p><em>Summary so far:</em> did things</p>")
        );
        assert_eq!(pause_comment_html(None, None), None);
    }

    #[test]
    fn pause_comment_escapes_like_format_html() {
        // Differential oracle: /tmp/dj534diff.py `pause_escape`.
        assert_eq!(
            pause_comment_html(None, Some("a&b<\"c'>")).as_deref(),
            Some("<p><em>Summary so far:</em> a&amp;b&lt;&quot;c&#x27;&gt;</p>")
        );
        assert_eq!(
            pause_comment_html(Some("cost <5€ & >3¥"), None).as_deref(),
            Some(
                "<p><strong>Agent paused — question:</strong></p>\
                 <p>cost &lt;5€ &amp; &gt;3¥</p>"
            )
        );
    }

    #[test]
    fn plan_pause_comment_extracts_and_validates() {
        let fx = fixture();
        let html = fx["apply_run_paused"]["comments"][0]
            .get("comment_html")
            .and_then(Value::as_str)
            .expect("comment html");
        let payload = json!({
            "summary": "did things",
            "autonomy": {"question_for_human": "Which DB?"},
        });
        let plan = plan_pause_comment(&payload)
            .expect("plans")
            .expect("comment");
        assert_eq!(plan.comment_html, html);
        assert_eq!(plan.speaker, CommentSpeaker::Human);
        assert_eq!(plan.speaker_label, "");
        assert_eq!(plan.speaker_agent_run_id, None);
        // No question/summary: no comment.
        assert_eq!(
            plan_pause_comment(&json!({"other": 1})).expect("plans"),
            None
        );
        assert_eq!(
            plan_pause_comment(&json!({"autonomy": Value::Null})).expect("plans"),
            None
        );
        // Non-string truthy values stringify for the template.
        let plan = plan_pause_comment(&json!({"summary": 5}))
            .expect("plans")
            .expect("comment");
        assert!(plan
            .comment_html
            .ends_with("<p><em>Summary so far:</em> 5</p>"));
        // Truthy non-dict shapes are the source's AttributeError.
        assert_eq!(
            plan_pause_comment(&json!([1])),
            Err(LifecycleError::PausePayloadNotObject)
        );
        assert_eq!(
            plan_pause_comment(&json!({"autonomy": "x"})),
            Err(LifecycleError::PauseAutonomyNotObject)
        );
    }

    #[test]
    fn comment_strips_decode_and_verbatim() {
        // Differential oracle: /tmp/dj534diff.py `ml:*` / `dj:*`.
        let plain = "<p><strong>Agent paused — question:</strong></p>\
             <p>Which DB?</p><p><em>Summary so far:</em> did things</p>";
        let plan = CommentPlan::pause(plain.to_owned());
        assert_eq!(
            plan.comment_stripped,
            "Agent paused — question:Which DB?Summary so far: did things"
        );
        assert_eq!(
            plan.description_stripped,
            "Agent paused — question:Which DB?Summary so far: did things"
        );
        // Entities: MLStripper decodes, Django keeps verbatim.
        let escaped = "<p><em>Summary so far:</em> a&amp;b&lt;&quot;c&#x27;&gt;</p>";
        let plan = CommentPlan::pause(escaped.to_owned());
        assert_eq!(plan.comment_stripped, "Summary so far: a&b<\"c'>");
        assert_eq!(
            plan.description_stripped,
            "Summary so far: a&amp;b&lt;&quot;c&#x27;&gt;"
        );
        let failure = CommentPlan::failure(
            "<p><strong>Run failed.</strong></p><pre>boom detail</pre>".to_owned(),
            Uuid::nil(),
        );
        assert_eq!(failure.comment_stripped, "Run failed.boom detail");
        assert_eq!(failure.description_stripped, "Run failed.boom detail");
        assert_eq!(failure.speaker, CommentSpeaker::System);
        assert_eq!(failure.speaker_label, "Open Dash");
        assert_eq!(failure.speaker_agent_run_id, Some(Uuid::nil()));
    }

    #[test]
    fn django_strip_twin_matches_basics() {
        assert_eq!(django_strip_tags("<p>why</p>"), "why");
        assert_eq!(django_strip_tags("plain"), "plain");
        assert_eq!(django_strip_tags(""), "");
        assert_eq!(django_strip_tags("<p>a</p><p>b</p>"), "ab");
        assert_eq!(django_strip_tags("a &amp; b"), "a &amp; b");
        assert_eq!(django_strip_tags("a < b"), "a < b");
        assert_eq!(django_strip_tags("a < b > c"), "a < b > c");
    }

    // ------------------------------------------------------------------
    // requeue
    // ------------------------------------------------------------------

    fn requeue_facts() -> RequeueRunFacts {
        RequeueRunFacts {
            id: Uuid::nil(),
            pod_id: Some(Uuid::nil()),
            parent_run_id: Some(Uuid::nil()),
            parent_thread_id: Some("thread-1".to_owned()),
            pin_kind: "locality".to_owned(),
        }
    }

    #[test]
    fn requeue_plan_resets_and_drains_pod() {
        let fx = fixture();
        let row = fx.get("resume_unavailable").expect("resume section")["row"].clone();
        assert_eq!(row.get("status").and_then(Value::as_str), Some("queued"));
        assert!(row.get("runner").unwrap().is_null());
        assert!(row.get("pinned").unwrap().is_null());
        assert!(row.get("assigned_at").unwrap().is_null());
        assert_eq!(
            fx["resume_unavailable"]
                .get("parent_thread_id")
                .and_then(Value::as_str),
            Some("''")
        );

        let plan = plan_requeue_from_locked(&requeue_facts());
        assert_eq!(plan.run_id, Uuid::nil());
        // Locality pin: dropped (Django's pre-design requeue).
        assert!(!plan.keep_pin);
        assert_eq!(plan.parent_thread_clear, Some(Uuid::nil()));
        assert_eq!(
            plan.after_commit,
            Some(LifecycleEffect::DrainPod {
                pod_id: Uuid::nil()
            })
        );
        // No parent / empty thread: no clear.
        let mut facts = requeue_facts();
        facts.parent_thread_id = Some(String::new());
        assert_eq!(plan_requeue_from_locked(&facts).parent_thread_clear, None);
        facts.parent_run_id = None;
        facts.parent_thread_id = None;
        assert_eq!(plan_requeue_from_locked(&facts).parent_thread_clear, None);
        // No pod: no drain.
        facts.pod_id = None;
        assert_eq!(plan_requeue_from_locked(&facts).after_commit, None);
    }

    #[test]
    fn requeue_keeps_dedicated_pin() {
        // Dedicated pin: kept (§9.3) — the run goes back to QUEUED
        // still pinned to the issue's dedicated runner.
        let mut facts = requeue_facts();
        facts.pin_kind = "dedicated".to_owned();
        let plan = plan_requeue_from_locked(&facts);
        assert!(plan.keep_pin);
        assert_eq!(plan.parent_thread_clear, Some(Uuid::nil()));
        assert_eq!(
            plan.after_commit,
            Some(LifecycleEffect::DrainPod {
                pod_id: Uuid::nil()
            })
        );
        assert_eq!(
            requeue_update_keep_pin_sql(),
            "UPDATE \"agent_run\" SET \"status\" = $1, \"runner_id\" = $2, \
             \"assigned_at\" = $3, \"capacity_wait\" = $4 \
             WHERE \"agent_run\".\"id\" = $5"
        );
    }

    #[test]
    fn busy_plan_flips_runner_first() {
        let fx = fixture();
        let busy = fx.get("assign_rejected_busy").expect("busy section");
        assert_eq!(
            busy.get("run_status").and_then(Value::as_str),
            Some("queued")
        );
        assert!(busy.get("run_runner").unwrap().is_null());
        assert_eq!(
            busy.get("runner_status").and_then(Value::as_str),
            Some("busy")
        );
        let plan = plan_assign_rejected_busy(Uuid::nil(), &requeue_facts());
        assert_eq!(plan.busy_flip_runner_id, Uuid::nil());
        assert_eq!(plan.requeue, plan_requeue_from_locked(&requeue_facts()));
    }

    #[test]
    fn agent_auth_missing_plan_matches_busy_effect() {
        // `agent_auth_missing` reuses the busy rejection's DB effect: BUSY flip
        // + shared requeue, with a distinct plan type for telemetry.
        let plan = plan_agent_auth_missing(Uuid::nil(), &requeue_facts());
        assert_eq!(plan.busy_flip_runner_id, Uuid::nil());
        assert_eq!(plan.requeue, plan_requeue_from_locked(&requeue_facts()));
    }

    // ------------------------------------------------------------------
    // terminal updates
    // ------------------------------------------------------------------

    fn terminal_inputs<'a>(
        status: AgentRunStatus,
        done_payload: &'a Value,
        error_detail: &'a Value,
        refusal_category: &'a Value,
        tokens: &'a Value,
        model: &'a Value,
    ) -> TerminalUpdateInputs<'a> {
        TerminalUpdateInputs {
            status,
            done_payload,
            error_detail,
            runner_failure_reason: &Value::Null,
            refusal_category,
            tokens,
            model,
            live: None,
            runner: None,
        }
    }

    #[test]
    fn terminal_completed_writes_payload_and_clears_error() {
        let fx = fixture();
        let gold = fx["finalize_run_terminal"]["completed"].clone();
        let done = json!({"usage": {"input_tokens": 12}, "conclusion": "ok"});
        let inputs = terminal_inputs(
            AgentRunStatus::Completed,
            &done,
            &Value::Null,
            &Value::Null,
            &Value::Null,
            &Value::Null,
        );
        let updates = plan_terminal_updates(&inputs).expect("plans");
        assert_eq!(updates.done_payload.as_ref(), Some(&done));
        assert_eq!(updates.error.as_deref(), Some(""));
        assert_eq!(updates.refusal_category, None);
        assert_eq!(updates.done_payload, gold.get("done_payload").cloned());
        assert_eq!(
            gold.get("error").and_then(Value::as_str),
            Some("''"),
            "cleared error renders as empty",
        );
        assert_eq!(
            gold.get("status").and_then(Value::as_str),
            Some("completed")
        );
    }

    #[test]
    fn terminal_failed_enriches_and_truncates() {
        let fx = fixture();
        let detail = json!("invalid authentication credentials (401) for /Users/x");
        let inputs = terminal_inputs(
            AgentRunStatus::Failed,
            &Value::Null,
            &detail,
            &Value::Null,
            &Value::Null,
            &Value::Null,
        );
        let updates = plan_terminal_updates(&inputs).expect("plans");
        let error = updates.error.expect("error written");
        // Same enrich head shape as the fixture's auth failure.
        assert!(error.starts_with("401 authentication_failed\nAI agent: "));
        assert!(error.contains("Raw agent error:"));
        assert!(error.len() <= RUN_ERROR_MAX_CHARS);
        assert_eq!(
            fx["finalize_run_terminal"]
                .get("failed_enriched_has_marker")
                .and_then(Value::as_bool),
            Some(true)
        );
        // 16000-char cap.
        let long = json!("E".repeat(20_000));
        let inputs = terminal_inputs(
            AgentRunStatus::Failed,
            &Value::Null,
            &long,
            &Value::Null,
            &Value::Null,
            &Value::Null,
        );
        let updates = plan_terminal_updates(&inputs).expect("plans");
        assert_eq!(updates.error.expect("error").chars().count(), 16_000);
        assert_eq!(
            fx["finalize_run_terminal"]
                .get("failed_truncated_len")
                .and_then(Value::as_u64),
            Some(16_000)
        );
        // Empty detail: no error write at all.
        let empty = json!("");
        let inputs = terminal_inputs(
            AgentRunStatus::Failed,
            &Value::Null,
            &empty,
            &Value::Null,
            &Value::Null,
            &Value::Null,
        );
        assert_eq!(plan_terminal_updates(&inputs).expect("plans").error, None);
        // Truthy non-string detail: the source's crash.
        let number = json!(5);
        let inputs = terminal_inputs(
            AgentRunStatus::Failed,
            &Value::Null,
            &number,
            &Value::Null,
            &Value::Null,
            &Value::Null,
        );
        assert_eq!(
            plan_terminal_updates(&inputs),
            Err(LifecycleError::TerminalErrorDetailNotString)
        );
    }

    #[test]
    fn terminal_refused_normalizes_category() {
        let fx = fixture();
        let refused = fx["finalize_run_terminal"]["refused"].clone();
        let detail = json!("declined hard");
        let category = json!("cyber");
        let inputs = terminal_inputs(
            AgentRunStatus::Refused,
            &Value::Null,
            &detail,
            &category,
            &Value::Null,
            &Value::Null,
        );
        let updates = plan_terminal_updates(&inputs).expect("plans");
        assert_eq!(updates.refusal_category, Some(RefusalCategory::Cyber));
        assert_eq!(updates.error.as_deref(), Some("declined hard"));
        assert_eq!(
            refused.get("category").and_then(Value::as_str),
            Some("cyber")
        );
        assert_eq!(
            refused.get("error").and_then(Value::as_str),
            Some("declined hard")
        );
        // Bad category + empty detail.
        let bad = fx["finalize_run_terminal"]["refused_bad_category"].clone();
        let empty = json!("");
        let bogus = json!("bogus");
        let inputs = terminal_inputs(
            AgentRunStatus::Refused,
            &Value::Null,
            &empty,
            &bogus,
            &Value::Null,
            &Value::Null,
        );
        let updates = plan_terminal_updates(&inputs).expect("plans");
        assert_eq!(updates.refusal_category, Some(RefusalCategory::Unknown));
        assert_eq!(updates.error, None);
        assert_eq!(bad.get("category").and_then(Value::as_str), Some("unknown"));
        assert_eq!(bad.get("error").and_then(Value::as_str), Some("''"));
    }

    #[test]
    fn terminal_cancelled_writes_neither_payload_nor_error() {
        let fx = fixture();
        let gold = fx["finalize_run_terminal"]["cancelled"].clone();
        let done = json!({"new": true});
        let ignored = json!("ignored");
        let inputs = terminal_inputs(
            AgentRunStatus::Cancelled,
            &done,
            &ignored,
            &Value::Null,
            &Value::Null,
            &Value::Null,
        );
        let updates = plan_terminal_updates(&inputs).expect("plans");
        assert_eq!(updates.done_payload, None);
        assert_eq!(updates.error, None);
        assert_eq!(updates.refusal_category, None);
        // Stored values survive untouched.
        assert_eq!(
            gold.get("done_payload"),
            Some(&json!({"old": true})),
            "cancelled keeps stored payload",
        );
        assert_eq!(
            gold.get("error").and_then(Value::as_str),
            Some("'old-err'"),
            "cancelled keeps stored error",
        );
    }

    #[test]
    fn terminal_extras_follow_dict_insertion_order() {
        // COMPLETED: done_payload, error, usage, llm_model.
        let done = json!({"conclusion": "ok"});
        let tokens = json!({"input": 1});
        let model = json!("m");
        let inputs = terminal_inputs(
            AgentRunStatus::Completed,
            &done,
            &Value::Null,
            &Value::Null,
            &tokens,
            &model,
        );
        let updates = plan_terminal_updates(&inputs).expect("plans");
        let keys: Vec<&str> = terminal_extras(&updates)
            .iter()
            .map(|(column, _)| *column)
            .collect();
        assert_eq!(keys, ["done_payload", "error", "usage", "llm_model"]);
        // REFUSED: refusal_category, error, usage, llm_model.
        let detail = json!("d");
        let category = json!("cyber");
        let inputs = terminal_inputs(
            AgentRunStatus::Refused,
            &Value::Null,
            &detail,
            &category,
            &Value::Null,
            &Value::Null,
        );
        let updates = plan_terminal_updates(&inputs).expect("plans");
        let keys: Vec<&str> = terminal_extras(&updates)
            .iter()
            .map(|(column, _)| *column)
            .collect();
        assert_eq!(keys, ["refusal_category", "error"]);
        // FAILED without detail: usage only when reported.
        let empty = json!("");
        let inputs = terminal_inputs(
            AgentRunStatus::Failed,
            &Value::Null,
            &empty,
            &Value::Null,
            &Value::Null,
            &Value::Null,
        );
        let updates = plan_terminal_updates(&inputs).expect("plans");
        // Only the canonical reason (PDASHOSS01-183): every FAILED row
        // carries one, detail or not.
        let keys: Vec<&str> = terminal_extras(&updates).iter().map(|(k, _)| *k).collect();
        assert_eq!(keys, ["failure_reason"]);
    }

    #[test]
    fn terminal_finalize_composes_and_rejects_nonterminal() {
        let done = json!({"conclusion": "ok"});
        let inputs = terminal_inputs(
            AgentRunStatus::Completed,
            &done,
            &Value::Null,
            &Value::Null,
            &Value::Null,
            &Value::Null,
        );
        let values = plan_terminal_finalize(&inputs).expect("plans");
        let columns: Vec<&str> = values.clauses.iter().map(|c| c.column).collect();
        assert_eq!(
            columns,
            [
                "status",
                "ended_at",
                "terminal_hooks_applied_at",
                "terminal_capacity_released_at",
                "done_payload",
                "error_details",
            ]
        );
        let inputs = terminal_inputs(
            AgentRunStatus::Running,
            &Value::Null,
            &Value::Null,
            &Value::Null,
            &Value::Null,
            &Value::Null,
        );
        assert_eq!(
            plan_terminal_finalize(&inputs),
            Err(LifecycleError::NonTerminalStatus)
        );
        // Late-terminal + wrong-runner fixture pins (decided by the lock).
        let fx = fixture();
        let late = fx["finalize_run_terminal"]["late_terminal"].clone();
        assert_eq!(
            late.get("after_status").and_then(Value::as_str),
            Some("cancelled")
        );
        assert_eq!(
            late["before"].get("ended_at").and_then(Value::as_str),
            late.get("after_ended").and_then(Value::as_str)
        );
        assert_eq!(
            fx["finalize_run_terminal"]
                .get("wrong_runner_status")
                .and_then(Value::as_str),
            Some("running")
        );
    }

    // ------------------------------------------------------------------
    // failure comment
    // ------------------------------------------------------------------

    /// The pre-taxonomy comment: a re-read row with no stored
    /// `failure_reason` (legacy rows) renders exactly the FX-RUN-05 body.
    fn legacy_comment(detail: &str, run_id: Uuid) -> Option<CommentPlan> {
        let plan = plan_failure_comment(detail, run_id);
        match failure_comment_gate(&plan, "", FailureClockEffect::default()) {
            FailureCommentGate::Suppress => None,
            FailureCommentGate::Post { clock_stopped } => {
                Some(plan.render("", clock_stopped, None).comment)
            }
        }
    }

    fn fx10() -> Value {
        serde_json::from_str(include_str!(
            "../../../../fixtures/runner_runs/fx-run-10-failure.golden.json"
        ))
        .expect("FX-RUN-10 parses")
    }

    /// FX-RUN-10 `failure_comment`: the real `_post_failure_comment` body
    /// for every reason × detail × streak × armed clock (I/O mocked; the
    /// real `failure_clock_effect` over an injected streak and ticker on an
    /// in-bucket, same-stage, allowed clock) — clock effect, gate, render
    /// and the notify decision.
    #[test]
    fn failure_comment_replays_fx_run_10() {
        let fx = fx10();
        let rows = fx["failure_comment"].as_array().expect("rows");
        assert_eq!(rows.len(), 960);
        let issue = crate::orchestration::clock::ClockIssue {
            issue_id: Uuid::nil(),
            state: Some(opendash_types::orchestration::StateRef {
                group: "started",
                name: "In Progress",
            }),
            policy: Default::default(),
        };
        for row in rows {
            let detail = row["detail"].as_str().expect("detail");
            let reason = row["failure_reason"].as_str().expect("reason");
            let streak = row["streak"].as_u64().expect("streak") as u32;
            let armed = row["armed"].as_bool().expect("armed");
            let mut ticker = crate::orchestration::clock::new_ticker_row(
                Uuid::nil(),
                Uuid::nil(),
                chrono::Utc::now(),
                None,
            );
            ticker.enabled = armed;
            let effect = crate::orchestration::clock::failure_clock_effect(
                Some(&ticker),
                &issue,
                "",
                py_strip(reason),
                streak,
                detail,
                chrono::Utc::now(),
            );
            let plan = plan_failure_comment(detail, Uuid::nil());
            let rendered = match failure_comment_gate(&plan, reason, effect) {
                FailureCommentGate::Suppress => None,
                FailureCommentGate::Post { clock_stopped } => Some(plan.render_with_quota_resume(
                    reason,
                    clock_stopped,
                    effect.quota_resume.as_ref(),
                    None,
                )),
            };
            let case = format!("({detail:?}, {reason:?}, streak={streak}, armed={armed})");
            // PDASHOSS01-512 (DIFF-81): an armed quota failure within the
            // resume attempts no longer stops the clock. Django's row posts
            // the paused paragraph and notifies; the new system posts the
            // same comment with the auto-resume paragraph in its place and
            // raises no clock-stopped notification.
            if let Some(resume) = effect.quota_resume.as_ref() {
                assert_eq!(
                    py_strip(reason),
                    "agent_error.provider_quota_limit",
                    "only quota resumes {case}"
                );
                let django = row["html"].as_str().expect("Django posts quota rows");
                let paused = format!("<p>{}</p>", escape_html(CLOCK_STOPPED_PARAGRAPH));
                assert!(django.contains(&paused), "Django paused paragraph {case}");
                let expected = django.replace(
                    &paused,
                    &format!("<p>{}</p>", escape_html(&quota_resume_paragraph(resume))),
                );
                let rendered = rendered.as_ref().expect("quota resume posts");
                assert_eq!(rendered.comment.comment_html, expected, "html {case}");
                assert!(!rendered.clock_stopped, "no clock-stopped notice {case}");
                continue;
            }
            // NEWPIDASH-253 (DIFF-42): daemon-shutdown details always post
            // in the new system (infra list is stalled-only, and
            // `daemon_restart` is exempt from the free-retry gate), so
            // Django's suppressed (null html) rows for them now render.
            // Expect the fixed behaviour there; every other row keeps the
            // Django html byte-exact.
            if row["html"].is_null()
                && (py_strip(reason) == "daemon_restart"
                    || py_strip(detail).starts_with("daemon shutdown requested"))
            {
                // DIFF-42: daemon_restart rows must now post — assert presence
                // so a still-suppressed daemon fails here, not null==null below.
                // Detail-only daemon rows with other RetryFree reasons (e.g.
                // `network`, streak 0) still suppress on free-retry by design,
                // so they keep the lenient Some→assert / None→fall-through shape.
                if py_strip(reason) == "daemon_restart" {
                    let rendered = rendered
                        .as_ref()
                        .unwrap_or_else(|| panic!("daemon must post (DIFF-42) {case}"));
                    assert!(
                        rendered.comment.comment_html.contains("Run failed"),
                        "daemon html {case}"
                    );
                    assert!(
                        !py_strip(detail).is_empty() || !rendered.comment.comment_html.is_empty(),
                        "daemon html {case}"
                    );
                    let notified = rendered.clock_stopped;
                    assert_eq!(Value::Bool(notified), row["notified"], "notified {case}");
                    continue;
                }
                if let Some(rendered) = rendered.as_ref() {
                    assert!(
                        rendered.comment.comment_html.contains("Run failed"),
                        "daemon html {case}"
                    );
                    assert!(
                        !py_strip(detail).is_empty() || !rendered.comment.comment_html.is_empty(),
                        "daemon html {case}"
                    );
                    let notified = rendered.clock_stopped;
                    assert_eq!(Value::Bool(notified), row["notified"], "notified {case}");
                    continue;
                }
            }
            assert_eq!(
                rendered.as_ref().map(|r| r.comment.comment_html.as_str()),
                row["html"].as_str(),
                "html {case}"
            );
            let notified = rendered.as_ref().is_some_and(|r| r.clock_stopped);
            assert_eq!(Value::Bool(notified), row["notified"], "notified {case}");
            if notified {
                let rendered = rendered.as_ref().expect("rendered");
                assert_eq!(
                    Some(rendered.label.as_str()),
                    row["notify_label"].as_str(),
                    "label {case}"
                );
                assert_eq!(
                    Some(rendered.action.as_str()),
                    row["notify_action"].as_str(),
                    "action {case}"
                );
            }
        }
    }

    #[test]
    fn clock_stopped_notification_replays_fx_run_10() {
        let fx = fx10();
        let rows = fx["clock_stopped_notification"].as_array().expect("rows");
        assert_eq!(rows.len(), 3);
        for row in rows {
            assert_eq!(
                Some(
                    clock_stopped_message_html(
                        row["issue_name"].as_str().expect("name"),
                        row["label"].as_str().expect("label"),
                        row["action"].as_str().expect("action"),
                    )
                    .as_str()
                ),
                row["message_html"].as_str()
            );
        }
        assert_eq!(CLOCK_STOPPED_SENDER, "in_app:agent_runs:clock_stopped");
    }

    #[test]
    fn clock_stopped_receivers_dedupe_and_filter_in_order() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let active = |id| ReceiverCandidate {
            user_id: Some(id),
            is_active: true,
            is_bot: false,
        };
        assert_eq!(clock_stopped_receivers(&[active(a), active(b)]), vec![a, b]);
        assert_eq!(clock_stopped_receivers(&[active(a), active(a)]), vec![a]);
        let bot = ReceiverCandidate {
            is_bot: true,
            ..active(a)
        };
        let inactive = ReceiverCandidate {
            is_active: false,
            ..active(b)
        };
        assert!(clock_stopped_receivers(&[bot, inactive]).is_empty());
        let none = ReceiverCandidate {
            user_id: None,
            is_active: true,
            is_bot: false,
        };
        assert_eq!(clock_stopped_receivers(&[none, active(b)]), vec![b]);
        let data = clock_stopped_data(
            &ClockStoppedIssue {
                id: a,
                name: "n",
                project_identifier: "PROJ",
                sequence_id: 7,
            },
            b,
            "timeout",
            "act",
        );
        assert_eq!(data["issue"]["identifier"], "PROJ");
        assert_eq!(data["issue"]["sequence_id"], 7);
        assert_eq!(data["agent_run"]["failure_reason"], "timeout");
    }

    #[test]
    fn terminal_failed_quota_names_provider_runner_and_reset() {
        // PDASHOSS01-435: the stored error (and so the run record's
        // `error_diagnostic.quota` and the failure comment) names the
        // provider account, the runner and the reset time.
        let detail = json!(
            "Core error: You've hit your usage limit. Upgrade to Pro or try again at 3:05 PM.\n\nError trace:\n- watchdog: agent reported failure"
        );
        let reason = json!("agent_crash");
        let null = Value::Null;
        let caps = json!(["agent:codex"]);
        let runner = RunnerInfo {
            name: Some("mini-codex-01"),
            host_label: Some(""),
            capabilities: Some(&caps),
            dev_machine: None,
        };
        let mut inputs =
            terminal_inputs(AgentRunStatus::Failed, &null, &detail, &null, &null, &null);
        inputs.runner_failure_reason = &reason;
        inputs.runner = Some(&runner);
        let updates = plan_terminal_updates(&inputs).expect("plans");
        assert_eq!(
            updates.failure_reason.as_deref(),
            Some("agent_error.provider_quota_limit")
        );
        let error = updates.error.expect("error written");
        assert!(error.starts_with(
            "Provider quota limit: Codex on runner \"mini-codex-01\"; resets at 3:05 PM.\nProvider: Codex\nRunner: mini-codex-01\nResets at: 3:05 PM\nProvider message: You've hit your usage limit."
        ));
        let diagnostic =
            classify_run_error_for_reason(Some(&error), updates.failure_reason.as_deref())
                .expect("classifies");
        let quota = diagnostic.quota.expect("quota context");
        assert_eq!(quota.provider.as_deref(), Some("Codex"));
        assert_eq!(quota.runner_name.as_deref(), Some("mini-codex-01"));
        assert_eq!(quota.resets_at.as_deref(), Some("3:05 PM"));
        assert_eq!(
            diagnostic.action,
            "The Codex account on runner \"mini-codex-01\" is out of quota or credits (resets 3:05 PM). Add credits or raise the limit, then re-run."
        );

        // No reset time reported: provider and runner are still named.
        let detail = json!("API Error: 402 Your credit balance is too low");
        inputs.error_detail = &detail;
        let updates = plan_terminal_updates(&inputs).expect("plans");
        let error = updates.error.expect("error written");
        assert!(error.contains("Provider: Codex\nRunner: mini-codex-01\nResets at: not reported\n"));
        let quota = classify_run_error_for_reason(Some(&error), updates.failure_reason.as_deref())
            .and_then(|d| d.quota)
            .expect("quota context");
        assert_eq!(quota.resets_at, None);
        assert_eq!(quota.provider.as_deref(), Some("Codex"));
        assert_eq!(quota.runner_name.as_deref(), Some("mini-codex-01"));
    }

    #[test]
    fn terminal_failed_classifies_raw_detail_with_runner_reason() {
        let detail = json!("401 Unauthorized");
        let reason = json!("agent_crash");
        let null = Value::Null;
        let mut inputs =
            terminal_inputs(AgentRunStatus::Failed, &null, &detail, &null, &null, &null);
        inputs.runner_failure_reason = &reason;
        let updates = plan_terminal_updates(&inputs).expect("plans");
        assert_eq!(
            updates.failure_reason.as_deref(),
            Some("agent_error.provider_auth_or_access")
        );
        // Classified before enrichment: the stored error is enriched, the
        // reason came from the raw detail; `failure_reason` precedes
        // `error` in the dict order.
        let keys: Vec<&str> = terminal_extras(&updates).iter().map(|(k, _)| *k).collect();
        assert_eq!(&keys[..2], ["failure_reason", "error"]);
        // Old runners' bare reasons stay platform-side.
        let workspace = json!("workspace_setup");
        inputs.runner_failure_reason = &workspace;
        let updates = plan_terminal_updates(&inputs).expect("plans");
        assert_eq!(updates.failure_reason.as_deref(), Some("workspace_setup"));
        // No detail at all still classifies (the invariant).
        inputs.error_detail = &null;
        inputs.runner_failure_reason = &null;
        let updates = plan_terminal_updates(&inputs).expect("plans");
        assert_eq!(
            updates.failure_reason.as_deref(),
            Some("agent_error.unknown")
        );
        // Non-FAILED terminal states never write it.
        let completed =
            terminal_inputs(AgentRunStatus::Completed, &null, &null, &null, &null, &null);
        assert_eq!(
            plan_terminal_updates(&completed)
                .expect("plans")
                .failure_reason,
            None
        );
    }

    fn failure_case<'a>(fx: &'a Value, name: &str) -> &'a Value {
        fx.get("post_failure_comment")
            .and_then(Value::as_array)
            .expect("failure cases")
            .iter()
            .find(|c| c.get("case").and_then(Value::as_str) == Some(name))
            .unwrap_or_else(|| panic!("case {name}"))
    }

    #[test]
    fn failure_comment_matches_fixture() {
        let fx = fixture();
        let gold = failure_case(&fx, "normal");
        let plan = legacy_comment("boom detail", Uuid::nil()).expect("comment");
        assert_eq!(
            plan.comment_html,
            gold["comment"]
                .get("comment_html")
                .and_then(Value::as_str)
                .expect("html")
        );
        assert_eq!(
            gold["comment"].get("speaker_type").and_then(Value::as_str),
            Some("system")
        );
        assert_eq!(
            gold["comment"].get("speaker_label").and_then(Value::as_str),
            Some("Open Dash")
        );
        assert_eq!(plan.speaker, CommentSpeaker::System);
        // Detail is stripped before render.
        let plan = legacy_comment("  boom detail\n", Uuid::nil()).expect("comment");
        assert!(plan.comment_html.ends_with("<pre>boom detail</pre>"));
    }

    #[test]
    fn failure_comment_suppresses_infra_prefixes() {
        // NEWPIDASH-253 (DIFF-42): `daemon shutdown requested` no longer
        // suppresses — daemon-restart failures post like any other.
        assert_eq!(
            INFRA_FAILURE_DETAIL_PREFIXES,
            ["agent stalled: no events for >"]
        );
        assert_eq!(
            legacy_comment("agent stalled: no events for >30s", Uuid::nil()),
            None,
            "stalled prefix still suppressed"
        );
        // Daemon details now post (legacy reason "" has no free_retry).
        for detail in [
            "daemon shutdown requested",
            "daemon shutdown requested (SIGTERM; previous exit: oom-kill)",
        ] {
            let plan = legacy_comment(detail, Uuid::nil()).expect("daemon posts");
            assert!(plan.comment_html.contains("Run failed."), "posts: {detail}");
        }
        let fx = fixture();
        assert_eq!(
            failure_case(&fx, "infra-prefixes-suppressed")
                .get("count")
                .and_then(Value::as_u64),
            Some(0)
        );
        // Case-sensitive: caps variant posts.
        let caps = failure_case(&fx, "prefix-case-sensitive?");
        let plan = legacy_comment("Daemon Shutdown Requested (caps)", Uuid::nil()).expect("posts");
        assert_eq!(
            plan.comment_html,
            caps.get("html").and_then(Value::as_str).expect("html")
        );
        assert_eq!(caps.get("count").and_then(Value::as_u64), Some(1));
    }

    #[test]
    fn daemon_restart_always_posts_even_on_free_retry() {
        // DIFF-42: the gate never silently free-retries a daemon stop.
        let plan = plan_failure_comment("daemon shutdown requested (SIGTERM)", Uuid::nil());
        let free_retry = FailureClockEffect {
            free_retry: true,
            ..FailureClockEffect::default()
        };
        match failure_comment_gate(&plan, "daemon_restart", free_retry) {
            FailureCommentGate::Post {
                clock_stopped: false,
            } => {}
            gate => panic!("daemon_restart must post on free_retry, got {gate:?}"),
        }
        // Every other free-retry reason stays silent.
        let other = plan_failure_comment("boom detail", Uuid::nil());
        assert_eq!(
            failure_comment_gate(&other, "network", free_retry),
            FailureCommentGate::Suppress
        );
        // The clock-stopped flag still flows through for daemon_restart.
        let stopped = FailureClockEffect {
            clock_stopped: true,
            ..FailureClockEffect::default()
        };
        assert_eq!(
            failure_comment_gate(&plan, "daemon_restart", stopped),
            FailureCommentGate::Post {
                clock_stopped: true
            }
        );
    }

    #[test]
    fn runner_identity_resolves_machine_and_omits_without_runner() {
        let identity = RunnerIdentity::new(
            Some("home-muse-frontend-04"),
            Some("runner-host"),
            Some("rich-ThinkCentre-M90t"),
            Some("dev-host"),
        )
        .expect("identity");
        assert_eq!(
            identity.line(),
            "Runner: home-muse-frontend-04 on rich-ThinkCentre-M90t"
        );
        // Dev label wins over dev host label, which wins over runner host.
        let fallback = RunnerIdentity::new(Some("r"), Some("runner-host"), None, Some("dev-host"))
            .expect("fallback");
        assert_eq!(fallback.line(), "Runner: r on dev-host");
        let runner_host =
            RunnerIdentity::new(Some("r"), Some("runner-host"), None, None).expect("runner host");
        assert_eq!(runner_host.line(), "Runner: r on runner-host");
        let bare = RunnerIdentity::new(Some("r"), None, None, None).expect("bare");
        assert_eq!(bare.line(), "Runner: r");
        assert_eq!(RunnerIdentity::new(None, None, None, None), None);
        assert_eq!(RunnerIdentity::new(Some("  "), None, None, None), None);
        // The rendered comment ends with the escaped line.
        let plan = plan_failure_comment("boom detail", Uuid::nil());
        let html = plan
            .render("internal", false, Some(&identity))
            .comment
            .comment_html;
        assert!(
            html.ends_with("<p>Runner: home-muse-frontend-04 on rich-ThinkCentre-M90t</p>"),
            "{html}"
        );
        // No runner: no line (cloud runs).
        let bare_html = plan.render("internal", false, None).comment.comment_html;
        assert!(!bare_html.contains("Runner:"), "{bare_html}");
    }

    #[test]
    fn failure_shapes_name_runner_and_machine() {
        // NEWPIDASH-253 Done-when: the three shapes each end with the
        // Runner line. Reaped, start-timeout/offline and daemon-shutdown
        // all funnel through this render.
        let identity = RunnerIdentity::new(
            Some("home-muse-frontend-04"),
            None,
            Some("rich-ThinkCentre-M90t"),
            None,
        )
        .expect("identity");
        let line = "<p>Runner: home-muse-frontend-04 on rich-ThinkCentre-M90t</p>";
        // Reaped (runner_offline): plain-words detail, Runner line.
        let reaped = plan_failure_comment(
            "run reaped: the runner daemon restarted and no longer knows this run (runner reported in_flight_run=(none) but cloud had this run marked busy)",
            Uuid::nil(),
        );
        let html = reaped
            .render("runner_offline", false, Some(&identity))
            .comment
            .comment_html;
        assert!(html.ends_with(line), "reaped: {html}");
        assert!(
            html.contains("daemon restarted and no longer knows this run"),
            "reaped: {html}"
        );
        // Start-timeout / offline sweep (runner_offline).
        let offline = plan_failure_comment(
            "runner offline: no heartbeat for >3600s while this run was assigned to it",
            Uuid::nil(),
        );
        let html = offline
            .render("runner_offline", false, Some(&identity))
            .comment
            .comment_html;
        assert!(html.ends_with(line), "offline: {html}");
        // Daemon-shutdown (daemon_restart) with the SIGTERM trigger.
        let daemon = plan_failure_comment(
            "daemon shutdown requested (SIGTERM; previous exit: oom-kill)",
            Uuid::nil(),
        );
        let html = daemon
            .render("daemon_restart", false, Some(&identity))
            .comment
            .comment_html;
        assert!(html.ends_with(line), "daemon: {html}");
        assert!(html.contains("SIGTERM"), "daemon: {html}");
        assert!(html.contains("oom-kill"), "daemon: {html}");
    }

    #[test]
    fn failure_comment_empty_detail_posts_placeholder() {
        let fx = fixture();
        let gold = failure_case(&fx, "empty-detail");
        for detail in ["", "   "] {
            let plan = legacy_comment(detail, Uuid::nil()).expect("placeholder posts");
            assert_eq!(
                plan.comment_html,
                gold.get("html").and_then(Value::as_str).expect("html")
            );
        }
        assert_eq!(
            gold.get("html").and_then(Value::as_str),
            Some("<p><strong>Run failed.</strong></p><p>(no diagnostic detail)</p>")
        );
    }

    // ------------------------------------------------------------------
    // SQL
    // ------------------------------------------------------------------

    /// Split a `SELECT` list into `(table, column-count)` runs.
    fn select_runs(sql: &str) -> Vec<(String, usize)> {
        let list = sql
            .strip_prefix("SELECT ")
            .expect("SELECT")
            .split(" FROM ")
            .next()
            .expect("FROM");
        let mut runs: Vec<(String, usize)> = Vec::new();
        for column in list.split(", ") {
            let table = column.split('.').next().expect("table").to_owned();
            match runs.last_mut() {
                Some((last, count)) if *last == table => *count += 1,
                _ => runs.push((table, 1)),
            }
        }
        runs
    }

    #[test]
    fn live_state_sql_matches_django() {
        assert_eq!(
            live_state_by_runner_sql(),
            "SELECT \"runner_live_state\".\"runner_id\", \
             \"runner_live_state\".\"observed_run_id\", \
             \"runner_live_state\".\"last_event_at\", \
             \"runner_live_state\".\"last_event_kind\", \
             \"runner_live_state\".\"last_event_summary\", \
             \"runner_live_state\".\"agent_pid\", \
             \"runner_live_state\".\"agent_subprocess_alive\", \
             \"runner_live_state\".\"approvals_pending\", \
             \"runner_live_state\".\"usage\", \
             \"runner_live_state\".\"llm_model\", \
             \"runner_live_state\".\"turn_count\", \
             \"runner_live_state\".\"agent_health\", \
             \"runner_live_state\".\"agent_last_activity_at\", \
             \"runner_live_state\".\"updated_at\" \
             FROM \"runner_live_state\" \
             WHERE (\"runner_live_state\".\"observed_run_id\" = $1 AND \
             \"runner_live_state\".\"runner_id\" = $2) LIMIT 1"
        );
        assert_eq!(LIVE_STATE_COLUMNS.len(), 14);
    }

    #[test]
    fn lock_sql_match_django_tails() {
        // NEWPIDASH-241 T1: agent_run projections carry 45 columns
        // (42 Django baseline + 3 native-owned); tails are unchanged.
        let pause = lock_run_for_pause_sql();
        assert!(pause.starts_with("SELECT \"agent_run\".\"id\", "), "prefix");
        assert_eq!(select_runs(&pause), vec![("\"agent_run\"".to_owned(), 45)]);
        assert!(
            pause.ends_with(
                " FROM \"agent_run\" WHERE (\"agent_run\".\"id\" = $1 AND \
                 \"agent_run\".\"runner_id\" = $2 AND NOT (\"agent_run\".\"status\" IN \
                 ($3, $4, $5, $6, $7)) AND NOT (\"agent_run\".\"status\" = $8)) \
                 ORDER BY \"agent_run\".\"created_at\" DESC LIMIT 1 FOR UPDATE"
            ),
            "tail: {pause}"
        );
        let requeue = lock_run_for_requeue_sql();
        assert_eq!(
            select_runs(&requeue),
            vec![("\"agent_run\"".to_owned(), 45)]
        );
        assert!(
            requeue.ends_with(
                " FROM \"agent_run\" WHERE (\"agent_run\".\"id\" = $1 AND \
                 \"agent_run\".\"runner_id\" = $2 AND NOT (\"agent_run\".\"status\" IN \
                 ($3, $4, $5, $6, $7))) ORDER BY \"agent_run\".\"created_at\" DESC \
                 LIMIT 1 FOR UPDATE"
            ),
            "tail: {requeue}"
        );
    }

    #[test]
    fn reread_sql_match_django_shapes() {
        let reread = pause_reread_sql();
        assert_eq!(
            select_runs(&reread),
            vec![
                ("\"agent_run\"".to_owned(), 45),
                ("\"issues\"".to_owned(), 35),
            ]
        );
        assert!(
            reread.ends_with(
                " FROM \"agent_run\" LEFT OUTER JOIN \"issues\" ON \
                 (\"agent_run\".\"work_item_id\" = \"issues\".\"id\") WHERE \
                 \"agent_run\".\"id\" = $1 ORDER BY \"agent_run\".\"created_at\" DESC"
            ),
            "get() has no LIMIT: {reread}"
        );
        let drain = pause_drain_reread_sql();
        assert_eq!(
            select_runs(&drain),
            vec![
                ("\"agent_run\"".to_owned(), 45),
                ("\"issues\"".to_owned(), 35),
                ("\"projects\"".to_owned(), 47),
                ("\"states\"".to_owned(), 18),
            ]
        );
        assert!(
            drain.ends_with(
                " FROM \"agent_run\" LEFT OUTER JOIN \"issues\" ON \
                 (\"agent_run\".\"work_item_id\" = \"issues\".\"id\") LEFT OUTER JOIN \
                 \"projects\" ON (\"issues\".\"project_id\" = \"projects\".\"id\") LEFT OUTER JOIN \
                 \"states\" ON (\"issues\".\"state_id\" = \"states\".\"id\") WHERE \
                 \"agent_run\".\"id\" = $1 ORDER BY \"agent_run\".\"created_at\" DESC LIMIT 1"
            ),
            "tail: {drain}"
        );
        let failure = failure_reread_sql();
        // NEWPIDASH-253 (DIFF-42): + runner name/host + dev label/host.
        assert_eq!(
            select_runs(&failure),
            vec![
                ("\"agent_run\"".to_owned(), 45),
                ("\"issues\"".to_owned(), 35),
                ("\"projects\"".to_owned(), 47),
                ("\"runner\"".to_owned(), 2),
                ("\"dev_machine\"".to_owned(), 2),
            ]
        );
        assert!(
            failure.ends_with(
                " FROM \"agent_run\" LEFT OUTER JOIN \"issues\" ON \
                 (\"agent_run\".\"work_item_id\" = \"issues\".\"id\") LEFT OUTER JOIN \
                 \"projects\" ON (\"issues\".\"project_id\" = \"projects\".\"id\") LEFT OUTER JOIN \
                 \"runner\" ON (\"agent_run\".\"runner_id\" = \"runner\".\"id\") LEFT OUTER JOIN \
                 \"dev_machine\" ON (\"runner\".\"dev_machine_id\" = \"dev_machine\".\"id\") WHERE \
                 \"agent_run\".\"id\" = $1 ORDER BY \"agent_run\".\"created_at\" DESC LIMIT 1"
            ),
            "tail: {failure}"
        );
        // Raw-SQL guard: the four DIFF-42 columns must carry distinct
        // aliases matching FailureRereadRow (two bare host_labels would be
        // a duplicate output column).
        for alias in [
            "\"runner\".\"name\" AS \"runner_name\"",
            "\"runner\".\"host_label\" AS \"runner_host_label\"",
            "\"dev_machine\".\"label\" AS \"machine_label\"",
            "\"dev_machine\".\"host_label\" AS \"machine_host_label\"",
        ] {
            assert!(failure.contains(alias), "alias {alias}: {failure}");
        }
    }

    #[test]
    fn ticker_and_dedupe_sql_match_django() {
        assert_eq!(
            ticker_pending_entry_sql(),
            "SELECT \"issue_agent_ticker\".\"id\" FROM \"issue_agent_ticker\" WHERE \
             (\"issue_agent_ticker\".\"deleted_at\" IS NULL AND \
             \"issue_agent_ticker\".\"enabled\" AND \"issue_agent_ticker\".\"issue_id\" = $1 AND \
             \"issue_agent_ticker\".\"pending_entry\") LIMIT 1"
        );
        assert_eq!(FIRE_TICK_TASK, "open_dash.bgtasks.agent_ticker.fire_tick");
        assert_eq!(
            comment_dedupe_exists_sql(),
            "SELECT 1 AS \"a\" FROM \"issue_comments\" WHERE \
             (\"issue_comments\".\"deleted_at\" IS NULL AND \"issue_comments\".\"issue_id\" = $1 AND \
             \"issue_comments\".\"speaker_agent_run_id\" = $2 AND \
             \"issue_comments\".\"speaker_type\" = $3) LIMIT 1"
        );
    }

    #[test]
    fn pause_update_sql_orders_set_columns() {
        let full = PauseUpdatePlan {
            done_payload: json!({}),
            usage: Some(json!({"input": 1})),
            llm_model: Some("m".to_owned()),
        };
        assert_eq!(
            pause_update_sql(&full),
            "UPDATE \"agent_run\" SET \"status\" = $1, \"done_payload\" = $2, \"usage\" = $3, \
             \"llm_model\" = $4 WHERE \"agent_run\".\"id\" = $5"
        );
        let bare = PauseUpdatePlan {
            done_payload: json!({}),
            usage: None,
            llm_model: None,
        };
        assert_eq!(
            pause_update_sql(&bare),
            "UPDATE \"agent_run\" SET \"status\" = $1, \"done_payload\" = $2 \
             WHERE \"agent_run\".\"id\" = $3"
        );
        let usage_only = PauseUpdatePlan {
            done_payload: json!({}),
            usage: Some(json!({"input": 1})),
            llm_model: None,
        };
        assert_eq!(
            pause_update_sql(&usage_only),
            "UPDATE \"agent_run\" SET \"status\" = $1, \"done_payload\" = $2, \"usage\" = $3 \
             WHERE \"agent_run\".\"id\" = $4"
        );
    }

    #[test]
    fn requeue_busy_and_insert_sql_shapes() {
        assert_eq!(
            requeue_update_sql(),
            "UPDATE \"agent_run\" SET \"status\" = $1, \"runner_id\" = $2, \
             \"pinned_runner_id\" = $3, \"assigned_at\" = $4, \"capacity_wait\" = $5 \
             WHERE \"agent_run\".\"id\" = $6"
        );
        assert_eq!(
            parent_thread_clear_sql(),
            "UPDATE \"agent_run\" SET \"thread_id\" = $1 WHERE \"agent_run\".\"id\" = $2"
        );
        assert_eq!(
            runner_busy_update_sql(),
            "UPDATE \"runner\" SET \"status\" = $1 WHERE \"runner\".\"id\" = $2"
        );
    }

    #[test]
    fn column_snapshots_match_django_meta() {
        assert_eq!(
            LIVE_STATE_COLUMNS.to_vec(),
            [
                "runner_id",
                "observed_run_id",
                "last_event_at",
                "last_event_kind",
                "last_event_summary",
                "agent_pid",
                "agent_subprocess_alive",
                "approvals_pending",
                "usage",
                "llm_model",
                "turn_count",
                "agent_health",
                "agent_last_activity_at",
                "updated_at",
            ]
        );
        // The L2 read subset is covered by the full row.
        for column in opendash_db::runner_runs::live_state::READ_COLUMNS {
            assert!(
                LIVE_STATE_COLUMNS.contains(column),
                "read column {column} selected"
            );
        }
    }

    // ------------------------------------------------------------------
    // Live kernel round trips (session temp tables, rolled back)
    // ------------------------------------------------------------------

    /// A one-connection pool on the scratch `DATABASE_URL`, or `None`
    /// (skip) without one.
    async fn temp_table_pool() -> Option<sqlx::PgPool> {
        let Ok(url) = std::env::var("DATABASE_URL") else {
            eprintln!("skipping live-db test: DATABASE_URL is not set");
            return None;
        };
        Some(
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(1)
                .connect(&url)
                .await
                .expect("connect to scratch DATABASE_URL"),
        )
    }

    /// Session temp copies that shadow the real tables for this
    /// transaction (no constraints, no foreign keys, no generated
    /// columns: the test seeds what the entities decode).
    async fn temp_tables(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, tables: &[&str]) {
        for table in tables {
            sqlx::query(&format!(
                "CREATE TEMP TABLE {table} AS SELECT * FROM public.{table} WITH NO DATA"
            ))
            .execute(&mut **tx)
            .await
            .expect("temp table");
        }
    }

    /// Seed one `agent_run` row with every NOT NULL column the entity
    /// decodes (the executor, status, runner, work item, parent and
    /// `error_details` vary per test).
    #[allow(clippy::too_many_arguments)]
    async fn seed_run(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        id: Uuid,
        status: &str,
        executor_kind: &str,
        runner_id: Option<Uuid>,
        work_item_id: Option<Uuid>,
        parent_run_id: Option<Uuid>,
        scheduler_binding_id: Option<Uuid>,
        pod_id: Uuid,
        error_details: Value,
    ) {
        sqlx::query(
            "INSERT INTO agent_run (id, workspace_id, created_by_id, pod_id, runner_id, \
             work_item_id, parent_run_id, scheduler_binding_id, status, executor_kind, \
             dispatch_attempts, cancel_reason, tool_plan, prompt, trigger, phase_kind, \
             run_config, required_capabilities, thread_id, agent_metadata, error_details, \
             llm_model, usage, created_at, done_payload) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, \
             $9, $10, 0, '', '{}', '', 'direct', 'work', '{}', '[]', 'thread', '{}', $11, '', \
             '{}', now(), NULL)",
        )
        .bind(id)
        .bind(Uuid::new_v4())
        .bind(Uuid::new_v4())
        .bind(pod_id)
        .bind(runner_id)
        .bind(work_item_id)
        .bind(parent_run_id)
        .bind(scheduler_binding_id)
        .bind(status)
        .bind(executor_kind)
        .bind(error_details)
        .execute(&mut **tx)
        .await
        .expect("seed run");
    }

    /// The lifecycle kernel on temp tables: the live-state snapshot, the
    /// pause lock + update, the failure re-read through the issue join,
    /// the ticker and comment probes, the requeue pair and the runner
    /// flip.
    #[tokio::test]
    async fn live_pause_requeue_and_hook_reads() {
        let Some(pool) = temp_table_pool().await else {
            return;
        };
        let mut tx = pool.begin().await.expect("begin");
        temp_tables(
            &mut tx,
            &[
                "agent_run",
                "runner",
                "runner_live_state",
                "issues",
                "issue_agent_ticker",
                "issue_comments",
            ],
        )
        .await;
        let run = Uuid::new_v4();
        let parent = Uuid::new_v4();
        let runner = Uuid::new_v4();
        let issue = Uuid::new_v4();
        let project = Uuid::new_v4();
        let workspace = Uuid::new_v4();
        let ticker = Uuid::new_v4();
        let pod_id = Uuid::new_v4();
        seed_run(
            &mut tx,
            parent,
            "running",
            "local_runner",
            Some(runner),
            None,
            None,
            None,
            pod_id,
            serde_json::json!({}),
        )
        .await;
        sqlx::query("UPDATE agent_run SET thread_id = 'parent-thread' WHERE id = $1")
            .bind(parent)
            .execute(&mut *tx)
            .await
            .expect("parent thread");
        seed_run(
            &mut tx,
            run,
            "running",
            "local_runner",
            Some(runner),
            Some(issue),
            Some(parent),
            None,
            pod_id,
            serde_json::json!({}),
        )
        .await;
        sqlx::query("INSERT INTO runner (id, name, capabilities, status, os, arch, runner_version, protocol_version, created_at, updated_at, owner_id, workspace_id, pod_id, host_label, refresh_token_hash, refresh_token_fingerprint, refresh_token_generation, previous_refresh_token_hash, access_token_signing_key_version, enrollment_token_hash, enrollment_token_fingerprint, revoked_reason, visibility, dev_metadata, provisioning) VALUES ($1, 'r', '{}', 'online', 'linux', 'x64', '1', 1, now(), now(), $2, $3, $4, 'h', '', '', 0, '', 1, '', '', '', 0, '{}', 'manual')")
            .bind(runner).bind(Uuid::new_v4()).bind(workspace).bind(pod_id)
            .execute(&mut *tx).await.expect("seed runner");
        sqlx::query("INSERT INTO runner_live_state (runner_id, observed_run_id, usage, llm_model, updated_at) VALUES ($1, $2, '{\"input\": 3}', 'gpt', now())")
            .bind(runner).bind(run)
            .execute(&mut *tx).await.expect("seed live state");
        sqlx::query("INSERT INTO issues (id, created_at, updated_at, name, project_id, workspace_id) VALUES ($1, now(), now(), 'i', $2, $3)")
            .bind(issue).bind(project).bind(workspace)
            .execute(&mut *tx).await.expect("seed issue");
        sqlx::query("INSERT INTO issue_agent_ticker (id, issue_id, enabled, pending_entry, created_at, updated_at) VALUES ($1, $2, true, true, now(), now())")
            .bind(ticker).bind(issue)
            .execute(&mut *tx).await.expect("seed ticker");
        sqlx::query("INSERT INTO issue_comments (id, issue_id, speaker_agent_run_id, speaker_type, created_at, updated_at, project_id, workspace_id, comment_stripped, comment_html, comment_json, access, speaker_label, attachments, labels) VALUES ($1, $2, $3, 'system', now(), now(), $4, $5, '', '', '{}', 'INTERNAL', '', '{}', '{}')")
            .bind(Uuid::new_v4()).bind(issue).bind(run).bind(project).bind(workspace)
            .execute(&mut *tx).await.expect("seed comment");
        let conn = opendash_db::orm_tx::TxConn::new(&mut tx);
        assert_eq!(
            live_state_usage_facts(&conn, runner, run)
                .await
                .expect("live"),
            Some(LiveStateUsageFacts {
                usage: serde_json::json!({"input": 3}),
                llm_model: Some("gpt".to_owned()),
            })
        );
        assert_eq!(
            live_state_usage_facts(&conn, Uuid::new_v4(), run)
                .await
                .expect("live"),
            None
        );
        // The pause lock: id + runner must match.
        assert!(lock_run_for_pause(&conn, run, Uuid::new_v4())
            .await
            .expect("pause lock")
            .is_none());
        let (locked_id, stored) = lock_run_for_pause(&conn, run, runner)
            .await
            .expect("pause lock")
            .expect("row");
        assert_eq!(locked_id, run);
        assert_eq!(stored, None);
        let plan = plan_pause_update(
            &Value::Null,
            &serde_json::json!({"question": "q"}),
            &Value::Null,
            &serde_json::json!("claude"),
            None,
        );
        assert_eq!(pause_update(&conn, &plan, run).await.expect("pause"), 1);
        {
            use sea_orm::EntityTrait;
            let row = orm::agent_run::Entity::find_by_id(run)
                .one(&conn)
                .await
                .expect("reread")
                .expect("row");
            assert_eq!(row.status, "paused_awaiting_input");
            assert_eq!(row.done_payload, Some(serde_json::json!({"question": "q"})));
            assert_eq!(row.llm_model, "claude");
        }
        // Paused rows no longer lock for pause... but still requeue.
        let reread = failure_reread(&conn, run)
            .await
            .expect("reread")
            .expect("row");
        assert_eq!(
            reread,
            FailureRereadRow {
                work_item_id: Some(issue),
                issue_id: Some(issue),
                issue_project_id: Some(project),
                issue_workspace_id: Some(workspace),
                failure_reason: String::new(),
                phase_kind: String::new(),
                issue_state_id: reread.issue_state_id,
                runner_name: None,
                runner_host_label: None,
                machine_label: None,
                machine_host_label: None,
            }
        );
        assert_eq!(
            ticker_pending_entry(&conn, issue).await.expect("ticker"),
            Some(ticker)
        );
        assert!(
            comment_dedupe_exists(&conn, issue, run, CommentSpeaker::System)
                .await
                .expect("dedupe")
        );
        assert!(
            !comment_dedupe_exists(&conn, issue, run, CommentSpeaker::Human)
                .await
                .expect("dedupe")
        );
        assert_eq!(parent_thread_clear(&conn, parent).await.expect("clear"), 1);
        assert_eq!(requeue_update(&conn, run).await.expect("requeue"), 1);
        assert_eq!(runner_busy_update(&conn, runner).await.expect("busy"), 1);
        {
            use sea_orm::EntityTrait;
            let row = orm::agent_run::Entity::find_by_id(run)
                .one(&conn)
                .await
                .expect("reread")
                .expect("row");
            assert_eq!(row.status, "queued");
            assert_eq!(row.runner_id, None);
            let parent_row = orm::agent_run::Entity::find_by_id(parent)
                .one(&conn)
                .await
                .expect("parent")
                .expect("row");
            assert_eq!(parent_row.thread_id, "");
            let runner_row = orm::runner::Entity::find_by_id(runner)
                .one(&conn)
                .await
                .expect("runner")
                .expect("row");
            assert_eq!(runner_row.status, "busy");
        }
        tx.rollback().await.expect("rollback");
    }
}

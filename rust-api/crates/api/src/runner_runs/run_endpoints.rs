//! Run daemon endpoints (D-15 L8, stage 5, PIDASHCONV-543).
//!
//! Ports `apps/api/pi_dash/runner/views/run_endpoints.py:1-510`: the 12
//! `POST /api/v1/runner/runs/<run_id>/...` endpoints (`accept`, `queued`,
//! `started`, `events`, `approvals`, `awaiting-reauth`, `complete`,
//! `pause`, `fail`, `cancelled`, `resumed`, `stream/upgrade`) plus the
//! `_RunEndpointBase` shared base (`_resolve`, `_lock_non_terminal`,
//! `_cancellation_pending`, `_record_dedupe`).
//!
//! # Execution model
//!
//! * Every endpoint runs one sqlx transaction, collects post-commit
//!   effects, commits, then drains them before responding — Python's
//!   synchronous `on_commit` order. Each drain site keeps Python's
//!   isolation, documented at the call.
//! * L4 plans execute here: [`opendash_services::runner_runs`] planners
//!   decide, this module binds and runs. Param-style kernel SQL
//!   (`$N`, `lifecycle`/`finalization`) runs verbatim; `SELECT`s are
//!   behavior-equal targeted column reads (the L2 rows carry no
//!   `FromRow`, and foundation crates are read-only, so full-row
//!   fetches cannot map) — same predicates, same locks, same
//!   `ORDER BY`/`LIMIT`, fewer columns. The gate compares behavior,
//!   never statement text.
//! * Frame coercions (`int()`, `.lower()`, `str()`, `or` defaults) are
//!   pure helpers below, unit-tested against FX-RUN-09.
//!
//! # Ported bugs (also listed in the PR)
//!
//! * None of the run endpoints carries a known bug; the retired
//!   `queued` ack-only shape (`run_endpoints.py:130-150`) is behavior,
//!   ported as-is.
//!
//! # Documented approximations (no contract input covers them)
//!
//! * `expires_at` binds as text with a `::timestamptz` cast: the same
//!   ISO strings Django accepts parse identically; garbage 500s on
//!   both sides.
//! * `int("1_0")` (underscore digits) 500s here where CPython reads
//!   `10`; absurd from a runner frame.
//! * A non-UUID `run_id` segment answers the endpoint's JSON 404 (the
//!   `assistant/events.rs` precedent); Django's `<uuid:>` converter
//!   404s at URL resolution instead. Same status, JSON not HTML.

// Every handler returns a fully-rendered `Response` by design (the
// intake `parse_body` precedent, which carries the same allow).
#![allow(clippy::result_large_err)]

use axum::extract::{Path, State};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use chrono::{DateTime, Utc};
use sea_orm::sea_query::{Alias, Expr, Keyword, Query, SimpleExpr};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QuerySelect, Set};
use serde_json::Value;
use sqlx::{Acquire, PgPool};
use uuid::Uuid;

use opendash_db::entity as orm;
use opendash_db::orm_tx::TxConn;
use opendash_db::pool::sea_orm_connection;
use opendash_services::domain::comments as comment_domain;
use opendash_services::domain::scope::{ScopeError, ScopedIssue};
use opendash_services::runner_runs::failure_effects;
use opendash_services::runner_runs::finalization as finalize_kernel;
use opendash_services::runner_runs::lifecycle as lifecycle_kernel;
use opendash_services::runner_runs::{LifecycleEffect, LiveStateUsageFacts};
use opendash_services::runner_sessions::live_drains;
use opendash_types::runner_runs::{
    AgentRunStatus, DevMachineInfo, RunnerInfo, TERMINAL_RUN_STATUSES,
};

use super::{
    authenticate_daemon, frame_model, frame_text, is_uuid_path_segment, json_response, pool_of,
    py_truthy, read_request_data, resolve_runner_for_run, server_error, truncate_chars,
    view_response, DaemonRunner, LivePorts, RunnerPorts, ALLOW_RUN_DAEMON,
};
use crate::state::AppState;
use opendash_compat::db::is_unique_violation;
use opendash_compat::py::py_str;

/// `agent_run` status flip shared by `accept`, `approvals`,
/// `awaiting-reauth` and `resumed` (`run.save(update_fields=["status"])`).
fn run_status_update(
    status: AgentRunStatus,
    run_id: Uuid,
) -> sea_orm::UpdateMany<orm::agent_run::Entity> {
    use orm::agent_run::{Column, Entity};
    Entity::update_many()
        .col_expr(Column::Status, Expr::value(status.value()))
        .filter(Column::Id.eq(run_id))
}

/// `expires_at` as the daemon sent it: a string binds as text and lets
/// Postgres parse it (`::timestamptz`, the same strings psycopg sends),
/// a missing value writes `NULL`.
fn expires_at_expr(expires_at: Option<&str>) -> SimpleExpr {
    match expires_at {
        Some(text) => Expr::val(text.to_owned()).cast_as(Alias::new("timestamptz")),
        None => SimpleExpr::Keyword(Keyword::Null),
    }
}

// ---------------------------------------------------------------------------
// Pure frame helpers (unit-tested against FX-RUN-09)
// ---------------------------------------------------------------------------

/// `MAX_EVENT_PAYLOAD_BYTES` (`run_endpoints.py:45`).
pub const MAX_EVENT_PAYLOAD_BYTES: usize = 64 * 1024;

/// A frame-coercion failure: the source's `AttributeError` /
/// `TypeError` / `ValueError` / `ValidationError` on the same input.
/// Callers map every variant to the same 500.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameError;

/// `_idempotency_key` (`run_endpoints.py:48-49`): the stripped header.
pub fn idempotency_key(headers: &HeaderMap) -> String {
    headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_owned()
}

/// Whether a status value is terminal (`run.is_terminal` /
/// `_lock_non_terminal`, `run_endpoints.py:93-99`). Unknown values are
/// not terminal, exactly as the Python `in` test treats them.
pub fn is_terminal_status(status: &str) -> bool {
    TERMINAL_RUN_STATUSES
        .iter()
        .any(|terminal| terminal.value() == status)
}

/// `int(value)` for a JSON frame value (`run_endpoints.py:215`):
/// bools as 0/1, ints verbatim, floats truncated toward zero,
/// strings stripped then parsed (`+`/`-` accepted). `Err` is the
/// source's `ValueError`/`TypeError` (500). The caller applies the
/// `or 0` default before calling.
pub fn py_int(value: &Value) -> Result<i64, FrameError> {
    match value {
        Value::Bool(true) => Ok(1),
        Value::Bool(false) => Ok(0),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(i)
            } else if let Some(u) = n.as_u64() {
                i64::try_from(u).map_err(|_| FrameError)
            } else if let Some(f) = n.as_f64() {
                // `int()` truncates toward zero; out-of-range is
                // `OverflowError` (500 either way).
                if f.is_finite() && f >= i64::MIN as f64 && f <= i64::MAX as f64 {
                    Ok(f.trunc() as i64)
                } else {
                    Err(FrameError)
                }
            } else {
                Err(FrameError)
            }
        }
        Value::String(text) => {
            let stripped: String = text
                .trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
                .to_owned();
            if stripped.is_empty() {
                return Err(FrameError);
            }
            stripped.parse::<i64>().map_err(|_| FrameError)
        }
        Value::Null | Value::Array(_) | Value::Object(_) => Err(FrameError),
    }
}

/// `request.data.get("events") or [request.data]`
/// (`run_endpoints.py:212`): the batch, or the whole body as one
/// event. `Err` is the source's `AttributeError` on a non-dict body
/// (500).
pub fn event_batch_items(data: &Value) -> Result<Vec<&Value>, FrameError> {
    let obj = data.as_object().ok_or(FrameError)?;
    match obj.get("events") {
        Some(events) if py_truthy(events) => match events.as_array() {
            Some(items) => Ok(items.iter().collect()),
            // A truthy non-list `events` iterates element-wise in
            // Python (`for ev in "ab"` yields chars); each char is a
            // non-dict and 500s on `.get` — but a truthy non-list
            // never reaches a per-item `.get` here, so model the
            // outcome directly: strings/dicts iterate into non-dict
            // items (500), numbers are not iterable (500).
            None => Err(FrameError),
        },
        _ => Ok(vec![data]),
    }
}

// `py_str_value`/`py_repr_value`/`py_repr_str` moved to
// `opendash_compat::py::py_str` (identical body, PIDASHCONV-1623).

/// `(request.data.get("reason") or "")` then `== name`
/// (`run_endpoints.py:356,380,403`): falsy maps to `""`, strings
/// compare, every other truthy value compares unequal (no crash —
/// `==` never raises).
pub fn reason_is(data: &Value, name: &str) -> bool {
    let reason = data
        .as_object()
        .and_then(|obj| obj.get("reason"))
        .filter(|value| py_truthy(value))
        .and_then(Value::as_str)
        .unwrap_or("");
    reason == name
}

/// `request.data.get("tokens") or request.data.get("usage")`
/// (`run_endpoints.py:305,335,411,419,439`): the fresher usage frame,
/// or null. Non-dict bodies read as null — every call site passes
/// the value straight into the merge kernels, which treat null as
/// absent, so no `AttributeError` arm exists here (unlike the
/// endpoints that call `.get` on a field and then a method).
pub fn frame_tokens(data: &Value) -> Value {
    let obj = match data.as_object() {
        Some(obj) => obj,
        None => return Value::Null,
    };
    match obj.get("tokens") {
        Some(tokens) if py_truthy(tokens) => tokens.clone(),
        _ => obj.get("usage").cloned().unwrap_or(Value::Null),
    }
}

/// `(request.data.get("kind") or "").lower()` mapped through the
/// approval table (`run_endpoints.py:252-257`). `Err` is the source's
/// `AttributeError` on a truthy non-string (500).
pub fn run_approval_kind(data: &Value) -> Result<&'static str, FrameError> {
    let raw = data
        .as_object()
        .ok_or(FrameError)?
        .get("kind")
        .filter(|value| py_truthy(value));
    let text = match raw {
        None => return Ok("other"),
        Some(Value::String(text)) => text,
        Some(_) => return Err(FrameError),
    };
    Ok(match text.to_lowercase().as_str() {
        "command_execution" => "command_execution",
        "file_change" => "file_change",
        "network_access" => "network_access",
        _ => "other",
    })
}

/// `request.data.get("approval_id")` as a UUID for
/// `update_or_create(id=...)` (`run_endpoints.py:258-268`): missing
/// or null mints a fresh id (the field default), strings parse, and
/// everything else is the source's `ValidationError`/`DataError`
/// (500).
pub fn approval_id(data: &Value) -> Result<Uuid, FrameError> {
    let raw = data.as_object().ok_or(FrameError)?.get("approval_id");
    match raw {
        None | Some(Value::Null) => Ok(Uuid::new_v4()),
        Some(Value::String(text)) => text.parse::<Uuid>().map_err(|_| FrameError),
        Some(_) => Err(FrameError),
    }
}

/// `request.data.get("expires_at")` as an optional timestamptz input
/// (`run_endpoints.py:266`, `chat.py:652`): only a missing key or
/// `null` binds NULL. Both endpoints pass the raw JSON value into
/// `update_or_create` on a plain `DateTimeField(null=True)`
/// (`models.py:1240,1413`), whose `to_python` returns `None` solely
/// for `None` — `""` raises `ValidationError`, `[]`/`{}` raise
/// `TypeError` (both uncaught, 500). Strings bind as text for
/// Postgres to parse; everything else is the source's 500.
pub fn expires_at_text(data: &Value) -> Result<Option<String>, FrameError> {
    let raw = data.as_object().ok_or(FrameError)?.get("expires_at");
    match raw {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if !text.is_empty() => Ok(Some(text.clone())),
        Some(_) => Err(FrameError),
    }
}

/// `(request.data.get("stream") or "events").lower()` for the stream
/// upgrade (`run_endpoints.py:473`): `None` is a non-dict body (the
/// source's `AttributeError`, 500); `Some(Err)` is an invalid stream
/// name (400 `invalid_stream`).
pub fn stream_param(data: &Value) -> Option<Result<String, FrameError>> {
    let obj = data.as_object()?;
    let raw = obj.get("stream").filter(|value| py_truthy(value));
    let text = match raw {
        None => return Some(Ok("events".to_owned())),
        Some(Value::String(text)) => text.to_lowercase(),
        Some(_) => return None,
    };
    if text == "log" || text == "events" {
        Some(Ok(text))
    } else {
        Some(Err(FrameError))
    }
}

/// The 64KiB event-payload rule (`run_endpoints.py:220-228`):
/// payloads whose `json.dumps` rendering exceeds
/// [`MAX_EVENT_PAYLOAD_BYTES`] are replaced by the truncation marker
/// (keys in source order: `_truncated`, `original_size_bytes`).
pub fn truncate_event_payload(payload: &Value) -> Value {
    let encoded = crate::assistant::events::py_dumps(payload);
    if encoded.len() > MAX_EVENT_PAYLOAD_BYTES {
        serde_json::json!({
            "_truncated": true,
            "original_size_bytes": encoded.len(),
        })
    } else {
        payload.clone()
    }
}

/// `ws_upgrade_ticket:{ticket}` (`run_endpoints.py:493`).
pub fn ticket_key(ticket: &str) -> String {
    format!("ws_upgrade_ticket:{ticket}")
}

/// The ticket payload (`run_endpoints.py:494-501`): `run_id`,
/// `stream`, `runner_id` (`""` when unauthenticated — unreachable
/// past `_resolve`, kept for exactness), `expires_at` as
/// `timezone.now() + 60s` in `isoformat()` (`+00:00`, microseconds).
/// Rendered with `json.dumps` separators (`", "` / `": "`) in source
/// key order — Redis bytes, never served, but the gate diffs them.
pub fn ticket_payload(
    run_id: &Uuid,
    stream: &str,
    runner_id: Option<&Uuid>,
    now: &DateTime<Utc>,
) -> String {
    let expires = (*now + chrono::Duration::seconds(60))
        .to_rfc3339_opts(chrono::SecondsFormat::Micros, false);
    crate::assistant::events::py_dumps(&serde_json::json!({
        "run_id": run_id.to_string(),
        "stream": stream,
        "runner_id": runner_id.map(ToString::to_string).unwrap_or_default(),
        "expires_at": expires,
    }))
}

// ---------------------------------------------------------------------------
// Shared base (`_RunEndpointBase`, `run_endpoints.py:75-105`)
// ---------------------------------------------------------------------------

/// The `_resolve` fetch (`run_endpoints.py:82-91`): the run's identity
/// plus the status the events endpoint's terminal check reads.
pub struct ResolvedRun {
    pub id: Uuid,
    pub runner_id: Option<Uuid>,
    pub status: String,
}

/// `_resolve`: the run row by id, 404 when missing, 403 unless the
/// authenticated runner owns it. `runner` is `None` for anonymous
/// callers, which always resolve "not owned" (403, never 401).
pub async fn resolve_run(
    pool: &PgPool,
    run_id: Uuid,
    runner: Option<&DaemonRunner>,
) -> Result<ResolvedRun, Response> {
    use orm::agent_run::{Column, Entity};
    let row = Entity::find()
        .select_only()
        .columns([Column::Id, Column::RunnerId, Column::Status])
        .filter(Column::Id.eq(run_id))
        .into_tuple::<(Uuid, Option<Uuid>, String)>()
        .one(&sea_orm_connection(pool))
        .await
        .map_err(|_| server_error())?;
    let Some((id, runner_id, status)) = row else {
        return Err(json_response(
            StatusCode::NOT_FOUND,
            r#"{"error":"run_not_found"}"#.to_owned(),
        ));
    };
    if !resolve_runner_for_run(runner_id, runner) {
        return Err(json_response(
            StatusCode::FORBIDDEN,
            r#"{"error":"run_not_owned_by_runner"}"#.to_owned(),
        ));
    }
    Ok(ResolvedRun {
        id,
        runner_id,
        status,
    })
}

type LockedRunRow = (Uuid, Option<Uuid>, Uuid, Option<Uuid>, String, String);

/// The `_lock_non_terminal` fetch (`run_endpoints.py:93-99`): the
/// locked row's identity, status, and the requeue facts.
pub struct LockedRun {
    pub id: Uuid,
    pub runner_id: Option<Uuid>,
    pub pod_id: Option<Uuid>,
    pub parent_run_id: Option<Uuid>,
    pub status: String,
    pub pin_kind: String,
}

/// `_lock_non_terminal`: re-read under `FOR UPDATE`, answering
/// `{"ok": true, "terminal": true}` (200, no dedupe rollback — the
/// caller already recorded it) when the row is gone or terminal.
pub async fn lock_non_terminal(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    run_id: Uuid,
) -> Result<LockedRun, Response> {
    use orm::agent_run::{Column, Entity};
    let row: Option<LockedRunRow> = Entity::find()
        .select_only()
        .columns([
            Column::Id,
            Column::RunnerId,
            Column::PodId,
            Column::ParentRunId,
            Column::Status,
            Column::PinKind,
        ])
        .filter(Column::Id.eq(run_id))
        .limit(1)
        .lock_exclusive()
        .into_tuple::<LockedRunRow>()
        .one(&TxConn::new(tx))
        .await
        .map_err(|_| server_error())?;
    let Some((id, runner_id, pod_id, parent_run_id, status, pin_kind)) = row else {
        return Err(json_response(
            StatusCode::NOT_FOUND,
            r#"{"error":"run_not_found"}"#.to_owned(),
        ));
    };
    if is_terminal_status(&status) {
        return Err(json_response(
            StatusCode::OK,
            r#"{"ok":true,"terminal":true}"#.to_owned(),
        ));
    }
    Ok(LockedRun {
        id,
        runner_id,
        pod_id: Some(pod_id),
        parent_run_id,
        status,
        pin_kind,
    })
}

/// `_cancellation_pending` (`run_endpoints.py:101-105`).
pub fn cancellation_pending_response(locked: &LockedRun) -> Option<Response> {
    if locked.status == AgentRunStatus::CancelRequested.value() {
        Some(json_response(
            StatusCode::OK,
            r#"{"ok":true,"cancel_requested":true,"ignored":true}"#.to_owned(),
        ))
    } else {
        None
    }
}

/// `_record_dedupe` (`run_endpoints.py:52-72`): insert the
/// (`run`, `message_id[:128]`) row under a savepoint; a unique
/// violation rolls back to the savepoint and reports a duplicate,
/// keeping the outer transaction valid. An empty key records
/// nothing and reports fresh.
pub async fn record_dedupe(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    run_id: Uuid,
    message_id: &str,
) -> Result<bool, Response> {
    if message_id.is_empty() {
        return Ok(true);
    }
    let key = truncate_chars(message_id, 128);
    // The savepoint is an sqlx nested transaction: a duplicate aborts
    // only it, and the outer transaction stays valid.
    let mut savepoint = tx.begin().await.map_err(|_| server_error())?;
    let inserted = orm::run_message_dedupe::Entity::insert(orm::run_message_dedupe::ActiveModel {
        id: sea_orm::NotSet,
        run_id: Set(run_id),
        message_id: Set(key),
        created_at: Set(Utc::now().into()),
    })
    .exec(&TxConn::new(&mut savepoint))
    .await;
    match inserted {
        Ok(_) => {
            savepoint.commit().await.map_err(|_| server_error())?;
            Ok(true)
        }
        Err(error) => {
            let unique_violation = is_unique_violation(&opendash_db::orm_tx::into_sqlx(error));
            savepoint.rollback().await.map_err(|_| server_error())?;
            if unique_violation {
                Ok(false)
            } else {
                Err(server_error())
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Comment writes (`IssueComment.objects.create`, both lifecycle paths)
// ---------------------------------------------------------------------------

/// Insert a planned comment via the domain executor twins
/// (`insert_comment_row` → `insert_description_row` →
/// `link_comment_description`, in Django order). Runs inside the
/// caller's transaction (the pause path) or savepoint (the failure
/// path). The four `now()` reads keep their positions: two for the
/// comment stamps, two for the description stamps. The description
/// stripped value binds verbatim (empty stays `""`, never NULL).
pub async fn insert_comment(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    insert: &lifecycle_kernel::CommentInsert,
) -> Result<(), sqlx::Error> {
    let empty_json = Value::Object(Default::default());
    // `attachments` / `labels` are Postgres `varchar[]` (`ArrayField`,
    // `db/models/issue.py:563-566`), not jsonb: bind typed empty
    // arrays (the v1 social comment insert's binding).
    let empty_list: Vec<String> = Vec::new();
    // The lifecycle plan names the issue and project explicitly; the
    // handle proves they belong together (NEWPIDASH-459) before writing
    // inside the caller's transaction.
    let scope = ScopedIssue::resolve(&TxConn::new(tx), insert.issue_id, insert.project_id)
        .await
        .map_err(|error| match error {
            ScopeError::NotFound => sqlx::Error::RowNotFound,
            ScopeError::Db(error) => opendash_db::orm_tx::into_sqlx(error),
        })?;
    let rows = comment_domain::CommentRows {
        id: insert.comment_id,
        description_id: Uuid::new_v4(),
        created_at: Utc::now(),
        updated_at: Utc::now(),
        desc_created_at: Utc::now(),
        desc_updated_at: Utc::now(),
        issue: scope,
        actor_id: insert.actor_id,
        created_by: insert.created_by_id,
        updated_by: insert.updated_by_id,
        deleted_at: None,
        html: &insert.plan.comment_html,
        json: &empty_json,
        stripped: &insert.plan.comment_stripped,
        desc_stripped: Some(&insert.plan.description_stripped),
        access: "INTERNAL",
        speaker_type: insert.plan.speaker.value(),
        speaker_label: &insert.plan.speaker_label,
        speaker_agent_run_id: insert.plan.speaker_agent_run_id,
        external_id: None,
        external_source: None,
        parent_id: None,
        attachments: &empty_list,
        labels: &empty_list,
        edited_at: None,
    };
    comment_domain::insert_comment_row(&opendash_db::orm_tx::TxConn::new(tx), &rows).await?;
    comment_domain::insert_description_row(&opendash_db::orm_tx::TxConn::new(tx), &rows).await?;
    comment_domain::link_comment_description(
        &opendash_db::orm_tx::TxConn::new(tx),
        rows.id,
        rows.description_id,
    )
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// L4 executors (`run_lifecycle.py` + `agent_run_finalization.py`)
// ---------------------------------------------------------------------------

/// Build the enrich signals (`RunnerInfo`) from the authenticated
/// daemon runner for `FAILED` terminal frames.
fn runner_info(runner: &DaemonRunner) -> RunnerInfo<'_> {
    let dev_machine = match (&runner.dev_label, &runner.dev_host_label) {
        (None, None) => None,
        (label, host_label) => Some(DevMachineInfo {
            label: label.as_deref(),
            host_label: host_label.as_deref(),
        }),
    };
    RunnerInfo {
        name: Some(runner.name.as_str()),
        host_label: Some(runner.host_label.as_str()),
        capabilities: Some(&runner.capabilities),
        dev_machine,
    }
}

/// `_matching_live_state` (`run_lifecycle.py:73-77`): the usage facts,
/// or `None` when the runner recorded no snapshot for this run.
async fn live_state_facts(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    runner_id: Uuid,
    run_id: Uuid,
) -> Result<Option<LiveStateUsageFacts>, Response> {
    lifecycle_kernel::live_state_usage_facts(&TxConn::new(tx), runner_id, run_id)
        .await
        .map_err(|_| server_error())
}

/// `finalize_run_terminal` (`run_lifecycle.py:402-463`) inside the
/// endpoint transaction (`runner_failure_reason` is the `RunFailed`
/// frame's `reason`, `Null` elsewhere): plan, first-writer-wins lock, merge,
/// update, cloud-only terminal event. Returns the post-commit
/// effects (`_publish_effects`); a lost race logs and returns none.
#[allow(clippy::too_many_arguments)]
pub async fn execute_finalize_terminal(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    runner: &DaemonRunner,
    run_id: Uuid,
    status: AgentRunStatus,
    done_payload: &Value,
    error_detail: &Value,
    refusal_category: &Value,
    tokens: &Value,
    model: &Value,
    runner_failure_reason: &Value,
) -> Result<Vec<LifecycleEffect>, Response> {
    let live = live_state_facts(tx, runner.id, run_id).await?;
    let info = runner_info(runner);
    let inputs = lifecycle_kernel::TerminalUpdateInputs {
        status,
        done_payload,
        error_detail,
        runner_failure_reason,
        refusal_category,
        tokens,
        model,
        live: live.as_ref(),
        runner: Some(&info),
    };
    let mut values =
        lifecycle_kernel::plan_terminal_finalize(&inputs).map_err(|_| server_error())?;
    let conn = TxConn::new(tx);
    // `lock_run_for_finalize(expected_runner_id=runner.id)`: the
    // first-writer-wins lock; the stored payload merges before the write.
    let Some(locked) = finalize_kernel::lock_run_for_finalize(&conn, run_id, Some(runner.id), None)
        .await
        .map_err(|_| server_error())?
    else {
        tracing::info!(
            run_id = %run_id,
            "run_lifecycle: ignoring late terminal transition for closed run"
        );
        return Ok(Vec::new());
    };
    finalize_kernel::apply_done_payload_merge(
        &mut values,
        locked.done_payload.as_ref().unwrap_or(&Value::Null),
    );
    let now = Utc::now();
    finalize_kernel::finalize_update(&conn, &values, locked.id, now)
        .await
        .map_err(|_| server_error())?;
    Ok(finalize_kernel::plan_publish_effects(run_id).to_vec())
}

/// `apply_run_paused` (`run_lifecycle.py:158-244`) inside the endpoint
/// transaction: live-state read, pause lock + phase-1 update, phase-2
/// re-read, pause comment. Returns the post-commit effects
/// (`_pause_and_drain`); a lost race or a vanished row returns none
/// (the drain is skipped too, `run_lifecycle.py:196-199`).
pub async fn execute_apply_paused(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ports: &impl RunnerPorts,
    runner: &DaemonRunner,
    run_id: Uuid,
    payload: &Value,
    tokens: &Value,
    model: &Value,
) -> Result<Vec<LifecycleEffect>, Response> {
    let live = live_state_facts(tx, runner.id, run_id).await?;
    let conn = TxConn::new(tx);
    // `lock_run_for_pause`: the id and the stored payload under the lock.
    let pausing = lifecycle_kernel::lock_run_for_pause(&conn, run_id, runner.id)
        .await
        .map_err(|_| server_error())?;
    let Some((pausing_id, stored_payload)) = pausing else {
        return Ok(Vec::new());
    };
    let plan = lifecycle_kernel::plan_pause_update(
        stored_payload.as_ref().unwrap_or(&Value::Null),
        payload,
        tokens,
        model,
        live.as_ref(),
    );
    lifecycle_kernel::pause_update(&conn, &plan, pausing_id)
        .await
        .map_err(|_| server_error())?;
    // Phase-2 re-read (`pause_reread_sql`): a missing row returns
    // before the `on_commit` registration — no comment, no drain.
    let work_item: Option<Option<Uuid>> = orm::agent_run::Entity::find()
        .select_only()
        .column(orm::agent_run::Column::WorkItemId)
        .filter(orm::agent_run::Column::Id.eq(run_id))
        .into_tuple::<Option<Uuid>>()
        .one(&conn)
        .await
        .map_err(|_| server_error())?;
    let Some(work_item_id) = work_item else {
        return Ok(Vec::new());
    };
    if let Some(issue_id) = work_item_id {
        let comment = lifecycle_kernel::plan_pause_comment(payload).map_err(|_| server_error())?;
        if let Some(plan) = comment {
            // `run.work_item.project` / `.workspace` through the
            // `select_related` join: a dangling issue is the source's
            // `AttributeError` on `None` (500).
            let issue = orm::issues::Entity::find()
                .select_only()
                .columns([
                    orm::issues::Column::ProjectId,
                    orm::issues::Column::WorkspaceId,
                ])
                .filter(orm::issues::Column::Id.eq(issue_id))
                .into_tuple::<(Uuid, Uuid)>()
                .one(&conn)
                .await
                .map_err(|_| server_error())?;
            let Some((project_id, workspace_id)) = issue else {
                return Err(server_error());
            };
            let actor_id = ports
                .agent_system_user_id()
                .await
                .map_err(|_| server_error())?;
            // `BaseModel.save` stamps the crum request user (`runner.owner`
            // on daemon endpoints, `authentication.py:118`) as `created_by`
            // and leaves `updated_by` NULL on create — including the
            // `Description` row `IssueComment.save` creates.
            insert_comment(
                tx,
                &lifecycle_kernel::CommentInsert {
                    comment_id: Uuid::new_v4(),
                    issue_id,
                    project_id,
                    workspace_id,
                    actor_id: Some(actor_id),
                    created_by_id: Some(runner.owner_id),
                    updated_by_id: None,
                    plan,
                },
            )
            .await
            .map_err(|_| server_error())?;
        }
    }
    Ok(vec![LifecycleEffect::PauseAndDrain {
        run_id,
        runner_id: runner.id,
    }])
}

/// `apply_run_resume_unavailable` (`run_lifecycle.py:247-295`) inside
/// the endpoint transaction: the caller always passes its locked row,
/// so the fallback lock never runs here. Returns the post-commit pod
/// drain, if the run has a pod.
pub async fn execute_requeue(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    locked: &LockedRun,
) -> Result<Vec<LifecycleEffect>, Response> {
    let parent_thread_id = match locked.parent_run_id {
        Some(parent_id) => {
            // `run.parent_run.thread_id`: a dangling parent id is the
            // source's `DoesNotExist` (500); impossible under the FK.
            let thread: Option<String> = orm::agent_run::Entity::find()
                .select_only()
                .column(orm::agent_run::Column::ThreadId)
                .filter(orm::agent_run::Column::Id.eq(parent_id))
                .into_tuple::<String>()
                .one(&TxConn::new(tx))
                .await
                .map_err(|_| server_error())?;
            match thread {
                Some(thread) => Some(thread),
                None => return Err(server_error()),
            }
        }
        None => None,
    };
    let plan = lifecycle_kernel::plan_requeue_from_locked(&lifecycle_kernel::RequeueRunFacts {
        id: locked.id,
        pod_id: locked.pod_id,
        parent_run_id: locked.parent_run_id,
        parent_thread_id,
        pin_kind: locked.pin_kind.clone(),
    });
    // The parent thread clears *before* the run row, in the same
    // transaction (`run_lifecycle.py:279-290`).
    let conn = TxConn::new(tx);
    if let Some(parent_id) = plan.parent_thread_clear {
        let cleared = lifecycle_kernel::parent_thread_clear(&conn, parent_id)
            .await
            .map_err(|_| server_error())?;
        if cleared == 0 {
            // `save()` on a vanished row is `DatabaseError` (500).
            return Err(server_error());
        }
    }
    // A dedicated pin is kept (§9.3); a locality pin is dropped.
    let updated = if plan.keep_pin {
        lifecycle_kernel::requeue_update_keep_pin(&conn, locked.id)
            .await
            .map_err(|_| server_error())?
    } else {
        lifecycle_kernel::requeue_update(&conn, locked.id)
            .await
            .map_err(|_| server_error())?
    };
    if updated == 0 {
        return Err(server_error());
    }
    Ok(plan.after_commit.into_iter().collect())
}

/// `apply_assign_rejected_busy` (`run_lifecycle.py:298-322`): flip the
/// runner to `BUSY` first (a queryset `update` — zero rows are fine),
/// then the shared requeue.
pub async fn execute_assign_rejected_busy(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    runner_id: Uuid,
    locked: &LockedRun,
) -> Result<Vec<LifecycleEffect>, Response> {
    lifecycle_kernel::runner_busy_update(&TxConn::new(tx), runner_id)
        .await
        .map_err(|_| server_error())?;
    execute_requeue(tx, locked).await
}

/// `apply_agent_auth_missing` (`run_lifecycle.py` recent): same DB effect as
/// `execute_assign_rejected_busy` (BUSY flip + requeue) for
/// `agent_auth_missing` NACKs, distinguished by wire name, plus the failure
/// comment with agent/runner/machine/fix so a credential-less pod is not
/// silent. The comment is posted synchronously inside the endpoint
/// transaction (like Django's `_post_failure_comment` inside
/// `apply_agent_auth_missing`); effects are only the post-commit pod drain.
pub async fn execute_agent_auth_missing(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    runner_id: Uuid,
    locked: &LockedRun,
    ports: &LivePorts,
    detail: &str,
    created_by: Option<Uuid>,
) -> Result<Vec<LifecycleEffect>, Response> {
    lifecycle_kernel::runner_busy_update(&TxConn::new(tx), runner_id)
        .await
        .map_err(|_| server_error())?;
    let effects = execute_requeue(tx, locked).await?;
    if !detail.is_empty() {
        // Posting the failure comment is best-effort here: the run is
        // already requeued, so a comment failure must not fail the
        // endpoint's reschedule. Log via the existing terminal-error
        // path would over-report; instead swallow and continue.
        let _ = post_failure_comment(tx, ports, locked.id, detail, created_by).await;
    }
    Ok(effects)
}

// ---------------------------------------------------------------------------
// Terminal effects (`apply_terminal_effects`) + post-commit drain
// ---------------------------------------------------------------------------

/// How [`execute_terminal_effects`] failed. The caller
/// ([`drain_lifecycle_effects`]) logs every variant — the whole call
/// is isolated in `_publish_effects`.
#[derive(Debug)]
pub enum TerminalEffectsError {
    Database(String),
    Ports(String),
}

/// `apply_terminal_effects` (`agent_run_finalization.py:105-199`):
/// hooks once behind `terminal_hooks_applied_at` (failure comment
/// and scheduler hook each in their own savepoint), a pending
/// handoff after the hooks transaction, then capacity release
/// at-least-once. Returns `false` when the run is not terminal.
/// `Err` propagates to the `_publish_effects` log (isolated there),
/// except the capacity dispatch/drains, which propagate with the
/// marker unset for the reconciler — also via `Err`, since the
/// caller logs without writing anything. `created_by` is the ambient
/// crum request user the failure comment (and its description) bind
/// as `created_by_id`: the runner owner on daemon endpoints, the web
/// requester on web paths, `None` on worker paths.
pub async fn execute_terminal_effects(
    pool: &PgPool,
    ports: &impl RunnerPorts,
    run_id: Uuid,
    created_by: Option<Uuid>,
) -> Result<bool, TerminalEffectsError> {
    let db = |error: sqlx::Error| TerminalEffectsError::Database(error.to_string());
    let orm_err = |error: sea_orm::DbErr| TerminalEffectsError::Database(error.to_string());
    let mut hooks = opendash_db::tx::Transaction::begin(pool)
        .await
        .map_err(db)?;
    // Lock order: issue → run (`finalization.py:115-125`).
    let (_work_item_id, locked) = {
        let conn = TxConn::new(hooks.inner());
        let work_item_id: Option<Uuid> = finalize_kernel::select_run_work_item_id(&conn, run_id)
            .await
            .map_err(orm_err)?
            .flatten();
        if let Some(issue_id) = work_item_id {
            finalize_kernel::lock_issue(&conn, issue_id)
                .await
                .map_err(orm_err)?;
        }
        // `lock_run_for_effects`: the terminal row's hook facts under
        // `FOR UPDATE OF "agent_run"`.
        (
            work_item_id,
            finalize_kernel::lock_run_for_effects(&conn, run_id)
                .await
                .map_err(orm_err)?,
        )
    };
    let Some(locked) = locked else {
        return Ok(false);
    };
    let status = AgentRunStatus::from_value(&locked.status)
        .ok_or_else(|| TerminalEffectsError::Database("unknown terminal status".to_owned()))?;
    let error = locked.error().to_owned();
    let refusal_category = locked.refusal_category().to_owned();
    let binding_id = locked.scheduler_binding_id;
    let mut pending_handoff = false;
    let mut sample_state_move = None;
    if locked.terminal_hooks_applied_at.is_none() {
        let handoff = lifecycle_kernel::has_project_move_handoff(&locked.run_config);
        if status == AgentRunStatus::Failed && !handoff {
            // Best-effort comment behind a savepoint (an sqlx nested
            // transaction): a comment database failure must not poison
            // the hooks transaction or strand terminal capacity.
            let mut savepoint = hooks.inner().begin().await.map_err(db)?;
            let commented =
                post_failure_comment(&mut savepoint, ports, run_id, &error, created_by).await;
            match commented {
                Ok(()) => {
                    savepoint.commit().await.map_err(db)?;
                }
                Err(error) => {
                    savepoint.rollback().await.map_err(db)?;
                    tracing::error!(
                        ?error,
                        run_id = %run_id,
                        "run_lifecycle: failed to post failure comment"
                    );
                }
            }
        }
        if handoff {
            pending_handoff = true;
        } else {
            // `_apply_post_run_orchestration` runs inside Django's
            // `transaction.atomic()`; the deferred pause re-locks the
            // issue row this transaction already holds, so it runs on
            // this transaction (a second connection self-deadlocks).
            // Its sub-calls are isolated (log + continue), so a port
            // error is the source's unisolated retire: abort and
            // propagate to the `_publish_effects` log.
            hooks = ports
                .post_run_orchestration_in_tx(hooks, pool, run_id)
                .await
                .map_err(|error| TerminalEffectsError::Ports(format!("{error:?}")))?;
        }
        if opendash_services::runner_runs::sample::is_sample_run(&locked.run_config) {
            // The first-run sample (PDASHOSS01-395): post the verified
            // result and move the issue to Done, isolated behind its own
            // savepoint like the scheduler hook.
            let mut savepoint = hooks.inner().begin().await.map_err(db)?;
            let applied = apply_sample_hook(&mut savepoint, ports, run_id, created_by).await;
            match applied {
                Ok(state_move) => {
                    savepoint.commit().await.map_err(db)?;
                    sample_state_move = state_move;
                }
                Err(error) => {
                    savepoint.rollback().await.map_err(db)?;
                    tracing::error!(
                        ?error,
                        run_id = %run_id,
                        "sample: failed to apply the result"
                    );
                }
            }
        }
        if let Some(binding_id) = binding_id {
            // The savepoint pair always runs around the hook call;
            // the `UPDATE` only when the hook rewrites `last_error`.
            let mut savepoint = hooks.inner().begin().await.map_err(db)?;
            let hooked = apply_scheduler_hook(
                &mut savepoint,
                binding_id,
                status,
                &refusal_category,
                &error,
            )
            .await;
            match hooked {
                Ok(()) => {
                    savepoint.commit().await.map_err(db)?;
                }
                Err(error) => {
                    savepoint.rollback().await.map_err(db)?;
                    tracing::error!(
                        ?error,
                        run_id = %run_id,
                        "scheduler.terminate_hook: failed"
                    );
                }
            }
        }
        let marked =
            finalize_kernel::update_hooks_marker(&TxConn::new(hooks.inner()), run_id, Utc::now())
                .await
                .map_err(orm_err)?;
        if marked == 0 {
            // `save()` on a vanished row is `DatabaseError`.
            return Err(TerminalEffectsError::Database(
                "hooks marker matched no row".to_owned(),
            ));
        }
        hooks.commit().await.map_err(db)?;
    } else {
        hooks.rollback().await.map_err(db)?;
    }

    if let Some(state_move) = sample_state_move {
        // The sample's move to Done fires its `issue.save()` signals
        // once the hooks transaction has committed.
        opendash_services::runner_runs::sample::fire_state_move(
            ports.issue_transition_hook().as_ref(),
            state_move,
        )
        .await;
    }

    if pending_handoff {
        // After the hooks transaction (lock order), isolated: the
        // terminal transition already committed, so a handoff
        // failure must not strand capacity release.
        if let Err(error) = ports
            .complete_project_move_handoff(run_id, created_by)
            .await
        {
            tracing::error!(
                ?error,
                run_id = %run_id,
                "failed to complete project-move handoff"
            );
        }
    }

    // Capacity re-read (`select_run_for_capacity`, a `.get()` — a
    // missing row raises, unguarded in the source).
    let orm_pool = sea_orm_connection(pool);
    let capacity = finalize_kernel::select_run_for_capacity(&orm_pool, run_id)
        .await
        .map_err(orm_err)?;
    let Some(capacity) = capacity else {
        return Err(TerminalEffectsError::Database(
            "capacity re-read found no row".to_owned(),
        ));
    };
    if capacity.terminal_capacity_released_at.is_none() {
        // Drains run *before* the marker write, unisolated — a
        // failure leaves the marker unset for the reconciler.
        // (P4: the cloud dispatch arm died with dispatch_waiting.)
        {
            if let Some(runner_id) = capacity.runner_id {
                // `release_runner_if_idle` (PDASHOSS01-231): every
                // finalization path frees a stale `busy` runner before
                // the drains, or they can never assign it.
                live_drains::release_runner_if_idle(&orm_pool, runner_id)
                    .await
                    .map_err(orm_err)?;
                ports
                    .drain_for_runner_by_id(runner_id)
                    .await
                    .map_err(|error| TerminalEffectsError::Ports(format!("{error:?}")))?;
            }
            ports
                .drain_pod_by_id(capacity.pod_id)
                .await
                .map_err(|error| TerminalEffectsError::Ports(format!("{error:?}")))?;
        }
        finalize_kernel::update_capacity_marker(&orm_pool, run_id, Utc::now())
            .await
            .map_err(orm_err)?;
    }
    Ok(true)
}

/// `_post_failure_comment` (`run_lifecycle.py:341-399`) inside the
/// failure savepoint: suppressed for infra noise, silent without a
/// work item or on a dedupe hit, otherwise one `SYSTEM` comment from
/// the agent user. `Err` rolls back to the savepoint (logged by the
/// caller). `created_by` is the ambient crum request user (see
/// [`execute_terminal_effects`]).
async fn post_failure_comment(
    hooks: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ports: &impl RunnerPorts,
    run_id: Uuid,
    error: &str,
    created_by: Option<Uuid>,
) -> Result<(), TerminalEffectsError> {
    let db = |error: sqlx::Error| TerminalEffectsError::Database(error.to_string());
    let orm_err = |error: sea_orm::DbErr| TerminalEffectsError::Database(error.to_string());
    let plan = lifecycle_kernel::plan_failure_comment(error, run_id);
    let (
        work_item_id,
        project_id,
        workspace_id,
        failure_reason,
        runner_identity,
        clock_stopped,
        quota_resume,
    ) = {
        let conn = TxConn::new(hooks);
        // `failure_reread`: run + work item (+ project + runner/machine), first row.
        let reread = lifecycle_kernel::failure_reread(&conn, run_id)
            .await
            .map_err(orm_err)?;
        let Some(reread) = reread else {
            return Ok(());
        };
        let (work_item, project, workspace) = match &reread {
            lifecycle_kernel::FailureRereadRow {
                work_item_id: Some(work_item),
                issue_project_id: Some(project),
                issue_workspace_id: Some(workspace),
                ..
            } => (*work_item, *project, *workspace),
            _ => return Ok(()),
        };
        let reason = reread.failure_reason.clone();
        let identity = reread.runner_identity();
        // Route on the stored canonical reason (PDASHOSS01-183), predicting
        // the `RUN_ENDED` failure policy that follows on this transaction.
        let effect = failure_effects::failure_clock_effect(&conn, &reread, &plan.detail)
            .await
            .map_err(orm_err)?;
        let clock_stopped = match lifecycle_kernel::failure_comment_gate(&plan, &reason, effect) {
            lifecycle_kernel::FailureCommentGate::Suppress => return Ok(()),
            lifecycle_kernel::FailureCommentGate::Post { clock_stopped } => clock_stopped,
        };
        let dupe = lifecycle_kernel::comment_dedupe_exists(
            &conn,
            work_item,
            run_id,
            lifecycle_kernel::CommentSpeaker::System,
        )
        .await
        .map_err(orm_err)?;
        if dupe {
            return Ok(());
        }
        (
            work_item,
            project,
            workspace,
            reason,
            identity,
            clock_stopped,
            effect.quota_resume,
        )
    };
    let rendered = plan.render_with_quota_resume(
        &failure_reason,
        clock_stopped,
        quota_resume.as_ref(),
        runner_identity.as_ref(),
    );
    let actor_id = ports
        .agent_system_user_id()
        .await
        .map_err(|error| TerminalEffectsError::Ports(format!("{error:?}")))?;
    // `created_by` is the ambient crum request user (`BaseModel.save`):
    // the runner owner on daemon endpoints, the web requester on web
    // paths, `None` on worker paths (which carry no crum user).
    // `updated_by` stays NULL on create.
    insert_comment(
        hooks,
        &lifecycle_kernel::CommentInsert {
            comment_id: Uuid::new_v4(),
            issue_id: work_item_id,
            project_id,
            workspace_id,
            actor_id: Some(actor_id),
            created_by_id: created_by,
            updated_by_id: None,
            plan: rendered.comment.clone(),
        },
    )
    .await
    .map_err(db)?;
    if rendered.clock_stopped {
        // A stopped clock with nobody told is the failure mode the
        // taxonomy exists to prevent: notify the issue's creator and the
        // runner's owner. Isolated like the source's `try/except` — a
        // notification failure is logged and never drops the comment.
        // An sqlx nested transaction (savepoint): a notify database
        // failure aborts only it, leaving the hooks transaction valid.
        let mut savepoint = hooks.begin().await.map_err(db)?;
        let notified = failure_effects::notify_clock_stopped(
            &TxConn::new(&mut savepoint),
            run_id,
            work_item_id,
            &failure_reason,
            &rendered.label,
            &rendered.action,
        )
        .await;
        match notified {
            Ok(_) => {
                savepoint.commit().await.map_err(db)?;
            }
            Err(error) => {
                savepoint.rollback().await.map_err(db)?;
                tracing::error!(
                    ?error,
                    run_id = %run_id,
                    "run_lifecycle: clock-stop notification failed"
                );
            }
        }
    }
    Ok(())
}

/// `apply_sample_result(run)` (`runner/services/sample.py`) inside the
/// sample savepoint. `Err` rolls back to the savepoint (logged by the
/// caller); `Ok` carries the state move to fire after commit.
async fn apply_sample_hook(
    hooks: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ports: &impl RunnerPorts,
    run_id: Uuid,
    created_by: Option<Uuid>,
) -> Result<Option<opendash_services::runner_runs::sample::SampleStateMove>, TerminalEffectsError> {
    let agent_user_id = ports
        .agent_system_user_id()
        .await
        .map_err(|error| TerminalEffectsError::Ports(format!("{error:?}")))?;
    opendash_services::runner_runs::sample::apply_sample_result(
        hooks,
        run_id,
        opendash_services::runner_runs::sample::SampleActors {
            agent_user_id,
            created_by,
        },
    )
    .await
    .map_err(|error| TerminalEffectsError::Database(error.to_string()))
}

/// `update_scheduler_binding_on_terminate` (`scheduler_hook.py:17-42`)
/// inside the scheduler savepoint: no write on a missing binding or
/// an unchanged value; zero rows on a planned write are
/// `DatabaseError` (logged by the caller).
async fn apply_scheduler_hook(
    hooks: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    binding_id: Uuid,
    status: AgentRunStatus,
    refusal_category: &str,
    error: &str,
) -> Result<(), TerminalEffectsError> {
    use opendash_services::runner_runs::SchedulerHookPlan;
    let db = |error: sea_orm::DbErr| TerminalEffectsError::Database(error.to_string());
    let conn = TxConn::new(hooks);
    let last_error: Option<String> = orm::scheduler_bindings::Entity::find()
        .select_only()
        .column(orm::scheduler_bindings::Column::LastError)
        .filter(orm::scheduler_bindings::Column::Id.eq(binding_id))
        .into_tuple::<String>()
        .one(&conn)
        .await
        .map_err(db)?;
    let facts = last_error.map(|last_error| opendash_services::runner_runs::BindingFacts {
        id: binding_id,
        last_error,
    });
    let plan = opendash_services::runner_runs::plan_scheduler_hook(
        facts.as_ref(),
        status,
        refusal_category,
        error,
    );
    let message = match plan {
        SchedulerHookPlan::Noop => return Ok(()),
        SchedulerHookPlan::ClearError { .. } => String::new(),
        SchedulerHookPlan::SetError { message, .. } => message,
    };
    let updated = opendash_services::runner_runs::scheduler_hook::update_scheduler_binding(
        &conn,
        binding_id,
        &message,
        Utc::now(),
    )
    .await
    .map_err(db)?;
    if updated == 0 {
        return Err(TerminalEffectsError::Database(
            "scheduler binding matched no row".to_owned(),
        ));
    }
    Ok(())
}

/// Drain collected [`LifecycleEffect`]s after commit, in order, with
/// Python's per-site isolation:
/// * `PauseAndDrain`'s re-read miss skips only the orchestration; the
///   runner drain runs unconditionally (`_pause_and_drain`,
///   `run_lifecycle.py:230-238`). Both propagate — a 500 with
///   committed rows.
/// * `PostRunOrchestration`, `FireTick`, `DrainRunner`, `DrainPod`
///   propagate (direct `on_commit` registrations
///   or unisolated inline calls).
/// * `PublishTerminalEffects` and `ApplyTerminalEffectsInline` are
///   isolated with `_publish_effects`' log lines; `DrainTasks`-style
///   chat effects never appear here.
///
/// The returns are the source's isolation semantics, not dead arms: a
/// real drain (or dispatch) failure propagates (`server_error()`), and
/// the isolated effects log and continue. `terminal_created_by` is the
/// ambient crum request user for the inline terminal effects (see
/// [`execute_terminal_effects`]).
pub async fn drain_lifecycle_effects(
    pool: &PgPool,
    ports: &impl RunnerPorts,
    effects: Vec<LifecycleEffect>,
    terminal_created_by: Option<Uuid>,
) -> Result<(), Response> {
    for effect in effects {
        match effect {
            LifecycleEffect::PauseAndDrain { run_id, runner_id } => {
                let present: Option<Uuid> = orm::agent_run::Entity::find()
                    .select_only()
                    .column(orm::agent_run::Column::Id)
                    .filter(orm::agent_run::Column::Id.eq(run_id))
                    .into_tuple::<Uuid>()
                    .one(&sea_orm_connection(pool))
                    .await
                    .map_err(|_| server_error())?;
                if present.is_some() {
                    ports
                        .post_run_orchestration(run_id)
                        .await
                        .map_err(|_| server_error())?;
                }
                ports
                    .drain_for_runner_by_id(runner_id)
                    .await
                    .map_err(|_| server_error())?;
            }
            LifecycleEffect::PostRunOrchestration { run_id } => {
                ports
                    .post_run_orchestration(run_id)
                    .await
                    .map_err(|_| server_error())?;
            }
            LifecycleEffect::FireTick { ticker_id } => {
                ports
                    .emit_fire_tick(ticker_id)
                    .await
                    .map_err(|_| server_error())?;
            }
            LifecycleEffect::DrainRunner { runner_id } => {
                ports
                    .drain_for_runner_by_id(runner_id)
                    .await
                    .map_err(|_| server_error())?;
            }
            LifecycleEffect::DrainPod { pod_id } => {
                ports
                    .drain_pod_by_id(pod_id)
                    .await
                    .map_err(|_| server_error())?;
            }

            LifecycleEffect::CompleteProjectMoveHandoff { run_id } => {
                if let Err(error) = ports
                    .complete_project_move_handoff(run_id, terminal_created_by)
                    .await
                {
                    tracing::error!(
                        ?error,
                        run_id = %run_id,
                        "failed to complete project-move handoff"
                    );
                }
            }
            LifecycleEffect::PublishTerminalEffects { run_id } => {
                if let Err(error) = ports.emit_terminal_effects(run_id).await {
                    tracing::error!(
                        ?error,
                        run_id = %run_id,
                        "failed to publish terminal effects"
                    );
                }
            }
            LifecycleEffect::ApplyTerminalEffectsInline { run_id } => {
                if let Err(error) =
                    execute_terminal_effects(pool, ports, run_id, terminal_created_by).await
                {
                    tracing::error!(
                        ?error,
                        run_id = %run_id,
                        "failed to apply terminal effects"
                    );
                }
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Handlers (12 run endpoints)
// ---------------------------------------------------------------------------

/// The request head every run endpoint resolves: the authenticated
/// runner (`None` when anonymous), the parsed run id, the DRF
/// `request.data` body, and the idempotency key.
struct DaemonRequest {
    runner: Option<DaemonRunner>,
    run_id: Uuid,
    data: Value,
    key: String,
}

/// Authenticate (DRF `initial`, before parsing) and read
/// `request.data`. Used by the eight endpoints that touch the body;
/// the other four ([`daemon_preamble_nobody`]) never parse, so a
/// malformed body still acks there, exactly as in Python.
async fn daemon_preamble(
    state: &AppState,
    run_id_raw: &str,
    req: Request<axum::body::Body>,
) -> Result<(PgPool, DaemonRequest), Response> {
    // Resolver first (Django 404s non-converter segments before any
    // view code — and before touching the database): proxy the
    // untouched request so Django's framework 404 answers byte for
    // byte (the `runner_poll.rs` `parse_uuid` precedent).
    if !is_uuid_path_segment(run_id_raw) {
        return Err(crate::edge::proxy(State(state.clone()), req).await);
    }
    let pool = pool_of(state)?.clone();
    let run_id: Uuid = run_id_raw.parse().expect("checked segment");
    let secret = state.settings().secret_key.clone();
    let runner = authenticate_daemon(&pool, secret.as_bytes(), req.headers()).await?;
    let key = idempotency_key(req.headers());
    let data = read_request_data(state, req).await?;
    Ok((
        pool,
        DaemonRequest {
            runner,
            run_id,
            data,
            key,
        },
    ))
}

/// [`daemon_preamble`] without the body read, for `accept`, `queued`,
/// `awaiting-reauth` and `resumed`, which never touch `request.data`.
/// Takes the whole request (headers only are read) so a non-converter
/// run id can fall through to Django's resolver 404.
async fn daemon_preamble_nobody(
    state: &AppState,
    run_id_raw: &str,
    req: Request<axum::body::Body>,
) -> Result<(PgPool, DaemonRunner, Uuid, String), Response> {
    // Resolver first (see [`daemon_preamble`]).
    if !is_uuid_path_segment(run_id_raw) {
        return Err(crate::edge::proxy(State(state.clone()), req).await);
    }
    let pool = pool_of(state)?.clone();
    let run_id: Uuid = run_id_raw.parse().expect("checked segment");
    let secret = state.settings().secret_key.clone();
    let runner = authenticate_daemon(&pool, secret.as_bytes(), req.headers()).await?;
    let key = idempotency_key(req.headers());
    // `_resolve` runs next and 403s anonymous callers; unwrap here
    // would mistranslate that into a 500, so resolve inline.
    let run = resolve_run(&pool, run_id, runner.as_ref()).await?;
    let Some(runner) = runner else {
        // Unreachable: `resolve_run` 403s when `runner` is `None`.
        return Err(server_error());
    };
    Ok((pool, runner, run.id, key))
}

/// Commit the endpoint transaction, mapping a commit failure to the
/// 500 the source's `Atomic.__exit__` raises.
async fn commit_tx(tx: sqlx::Transaction<'_, sqlx::Postgres>) -> Result<(), Response> {
    tx.commit().await.map_err(|_| server_error())
}

/// `POST runs/<run_id>/accept/` (`run_endpoints.py:108-127`): dedupe,
/// lock, cancel check, then `RUNNING` with the worktree position
/// cleared.
pub async fn run_accept(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    view_response(
        run_accept_inner(State(state), Path(run_id), req).await,
        ALLOW_RUN_DAEMON,
    )
}

async fn run_accept_inner(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    let (pool, preamble) = match daemon_preamble(&state, &run_id, req).await {
        Ok(preamble) => preamble,
        Err(response) => return response,
    };
    // `_resolve` (`run_endpoints.py:81-90`): 404 unknown run, 403 a run
    // this runner does not own, before any write.
    let run = match resolve_run(&pool, preamble.run_id, preamble.runner.as_ref()).await {
        Ok(run) => run,
        Err(response) => return response,
    };
    let (pool, _runner, run_id, key) =
        (pool, preamble.runner.clone(), run.id, preamble.key.clone());
    let data = preamble.data.clone();
    // Fencing will be checked inside transaction after locking.
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return server_error(),
    };
    match record_dedupe(&mut tx, run_id, &key).await {
        Ok(true) => {}
        Ok(false) => {
            if commit_tx(tx).await.is_err() {
                return server_error();
            }
            return json_response(StatusCode::OK, r#"{"ok":true,"duplicate":true}"#.to_owned());
        }
        Err(response) => return response,
    }
    let locked = match lock_non_terminal(&mut tx, run_id).await {
        Ok(locked) => locked,
        Err(closed) => {
            // Normal block exit: the dedupe commits with the answer.
            if commit_tx(tx).await.is_err() {
                return server_error();
            }
            return closed;
        }
    };
    if let Some(pending) = cancellation_pending_response(&locked) {
        if commit_tx(tx).await.is_err() {
            return server_error();
        }
        return pending;
    }
    // NEWPIDASH-241 T2: fence protocol-1 attempts (require_session=True for Accept).
    // Session/token must match, otherwise 400/409. Legacy skips.
    {
        // locked is subset (id/runner/pod/status) — fetch protocol/token for fencing
        let (protocol, stored_token) = {
            let conn = TxConn::new(&mut tx);
            use opendash_db::entity::agent_run;
            use sea_orm::{ColumnTrait, QueryFilter};
            let row = agent_run::Entity::find_by_id(locked.id)
                .select_only()
                .columns([
                    agent_run::Column::AssignmentProtocol,
                    agent_run::Column::AssignmentToken,
                ])
                .filter(agent_run::Column::Id.eq(locked.id))
                .into_tuple::<(i16, Option<Uuid>)>()
                .one(&conn)
                .await
                .ok()
                .flatten();
            match row {
                Some((p, t)) => (p, t),
                None => (0, None),
            }
        };
        // Parse session/token from body data
        let data_obj = data.as_object();
        let session_id = data_obj
            .and_then(|o| o.get("session_id"))
            .and_then(|v| v.as_str())
            .and_then(|s| {
                opendash_services::runner_runs::capacity::parse_uuid(&serde_json::Value::String(
                    s.to_owned(),
                ))
            });
        // Active session for runner (already locked runner row? fetch)
        let active_session_id = {
            let conn = TxConn::new(&mut tx);
            use opendash_db::entity::runner_session;
            use sea_orm::{ColumnTrait, QueryFilter};
            runner_session::Entity::find()
                .filter(runner_session::Column::RunnerId.eq(locked.runner_id.unwrap_or(locked.id)))
                .filter(runner_session::Column::RevokedAt.is_null())
                .one(&conn)
                .await
                .ok()
                .flatten()
                .map(|s| s.id)
        };
        let provided_token = data_obj
            .and_then(|o| o.get("assignment_token"))
            .and_then(|v| {
                if v.is_null() {
                    None
                } else {
                    opendash_services::runner_runs::capacity::parse_uuid(v)
                }
            });
        if let Err(kind) = opendash_services::runner_runs::capacity::fence_attempt(
            protocol,
            session_id,
            active_session_id,
            provided_token,
            stored_token,
            true,
        ) {
            let code = if kind == "session_evicted" || kind == "stale_assignment" {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            let body = format!(r#"{{"error":"{kind}"}}"#);
            let _ = tx.rollback().await;
            return json_response(code, body);
        }
    }
    // Clear capacity_wait on Accept (T2): the run is now executing.
    {
        let conn = TxConn::new(&mut tx);
        use sea_orm::ColumnTrait;
        let _ = orm::agent_run::Entity::update_many()
            .col_expr(
                orm::agent_run::Column::Status,
                sea_orm::sea_query::Expr::val(AgentRunStatus::Running.value()).into(),
            )
            .col_expr(
                orm::agent_run::Column::CapacityWait,
                sea_orm::sea_query::Expr::val(None::<serde_json::Value>).into(),
            )
            .filter(orm::agent_run::Column::Id.eq(locked.id))
            .exec(&conn)
            .await;
    }
    if run_status_update(AgentRunStatus::Running, locked.id)
        .exec(&TxConn::new(&mut tx))
        .await
        .is_err()
    {
        return server_error();
    }
    if commit_tx(tx).await.is_err() {
        return server_error();
    }
    json_response(StatusCode::OK, r#"{"ok":true}"#.to_owned())
}

/// `POST runs/<run_id>/queued/` (`run_endpoints.py:130-150`): the
/// retired worktree-queue notice — acknowledge and drop, no side
/// effect, no dedupe, no lock, no body read.
pub async fn run_queued(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    view_response(
        run_queued_inner(State(state), Path(run_id), req).await,
        ALLOW_RUN_DAEMON,
    )
}

async fn run_queued_inner(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    let (pool, _runner, _run_id, _key) = match daemon_preamble_nobody(&state, &run_id, req).await {
        Ok(preamble) => preamble,
        Err(response) => return response,
    };
    let _ = pool;
    json_response(StatusCode::OK, r#"{"ok":true,"ignored":true}"#.to_owned())
}

/// `POST runs/<run_id>/started/` (`run_endpoints.py:153-191`): dedupe,
/// lock, cancel check, then the `RUNNING` stamp with thread ids,
/// session metadata, and the optional model.
pub async fn run_started(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    view_response(
        run_started_inner(State(state), Path(run_id), req).await,
        ALLOW_RUN_DAEMON,
    )
}

async fn run_started_inner(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    let (pool, preamble) = match daemon_preamble(&state, &run_id, req).await {
        Ok(preamble) => preamble,
        Err(response) => return response,
    };
    let run = match resolve_run(&pool, preamble.run_id, preamble.runner.as_ref()).await {
        Ok(run) => run,
        Err(response) => return response,
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return server_error(),
    };
    match record_dedupe(&mut tx, run.id, &preamble.key).await {
        Ok(true) => {}
        Ok(false) => {
            if commit_tx(tx).await.is_err() {
                return server_error();
            }
            return json_response(StatusCode::OK, r#"{"ok":true,"duplicate":true}"#.to_owned());
        }
        Err(response) => return response,
    }
    let locked = match lock_non_terminal(&mut tx, run.id).await {
        Ok(locked) => locked,
        Err(closed) => {
            if commit_tx(tx).await.is_err() {
                return server_error();
            }
            return closed;
        }
    };
    if let Some(pending) = cancellation_pending_response(&locked) {
        if commit_tx(tx).await.is_err() {
            return server_error();
        }
        return pending;
    }
    let data = preamble.data.as_object();
    let get = |key: &str| data.and_then(|obj| obj.get(key)).unwrap_or(&Value::Null);
    // A non-dict body is the source's `AttributeError` on `.get`
    // (500) — but only *here*, after the cancel check.
    if preamble.data.as_object().is_none() {
        return server_error();
    }
    let thread_id = match frame_text(get("thread_id"), 128) {
        Ok(thread_id) => thread_id,
        Err(response) => return response,
    };
    let local_thread_id = match get("local_thread_id") {
        value if !py_truthy(value) => thread_id.clone(),
        Value::String(text) => truncate_chars(text, 128),
        _ => return server_error(),
    };
    let local_session_id = match frame_text(get("local_session_id"), 128) {
        Ok(local_session_id) => local_session_id,
        Err(response) => return response,
    };
    let agent_kind = match frame_text(get("agent_kind"), 24) {
        Ok(agent_kind) => agent_kind,
        Err(response) => return response,
    };
    let model = frame_model(get("model"));
    let mut metadata = serde_json::Map::with_capacity(3);
    metadata.insert(
        "local_session_id".to_owned(),
        Value::String(local_session_id),
    );
    metadata.insert("local_thread_id".to_owned(), Value::String(local_thread_id));
    metadata.insert("agent_kind".to_owned(), Value::String(agent_kind));
    let started_at = Utc::now();
    {
        use orm::agent_run::{Column, Entity};
        let mut update = Entity::update_many()
            .col_expr(Column::Status, Expr::value(AgentRunStatus::Running.value()))
            .col_expr(Column::ThreadId, Expr::value(thread_id.clone()))
            .col_expr(Column::StartedAt, Expr::value(started_at))
            .col_expr(Column::AgentMetadata, Expr::value(Value::Object(metadata)));
        if !model.is_empty() {
            update = update.col_expr(Column::LlmModel, Expr::value(truncate_chars(&model, 128)));
        }
        if update
            .filter(Column::Id.eq(locked.id))
            .exec(&TxConn::new(&mut tx))
            .await
            .is_err()
        {
            return server_error();
        }
    }
    if commit_tx(tx).await.is_err() {
        return server_error();
    }
    json_response(StatusCode::OK, r#"{"ok":true}"#.to_owned())
}

/// `POST runs/<run_id>/events/` (`run_endpoints.py:194-235`): the
/// terminal check runs *before* the transaction (no dedupe recorded
/// for late batches); inside, the per-batch dedupe guards the
/// per-`seq` upserts.
pub async fn run_events(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    view_response(
        run_events_inner(State(state), Path(run_id), req).await,
        ALLOW_RUN_DAEMON,
    )
}

async fn run_events_inner(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    let (pool, preamble) = match daemon_preamble(&state, &run_id, req).await {
        Ok(preamble) => preamble,
        Err(response) => return response,
    };
    let run = match resolve_run(&pool, preamble.run_id, preamble.runner.as_ref()).await {
        Ok(run) => run,
        Err(response) => return response,
    };
    if is_terminal_status(&run.status) {
        return json_response(
            StatusCode::OK,
            r#"{"ok":true,"terminal":true,"accepted":0}"#.to_owned(),
        );
    }
    let items = match event_batch_items(&preamble.data) {
        Ok(items) => items,
        Err(FrameError) => return server_error(),
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return server_error(),
    };
    match record_dedupe(&mut tx, run.id, &preamble.key).await {
        Ok(true) => {}
        Ok(false) => {
            if commit_tx(tx).await.is_err() {
                return server_error();
            }
            return json_response(StatusCode::OK, r#"{"ok":true,"duplicate":true}"#.to_owned());
        }
        Err(response) => return response,
    }
    let mut accepted = 0;
    for ev in items {
        let Some(obj) = ev.as_object() else {
            return server_error();
        };
        // `int(ev.get("seq") or 0)`.
        let zero = Value::Number(0.into());
        let seq_base = obj
            .get("seq")
            .filter(|value| py_truthy(value))
            .unwrap_or(&zero);
        let seq = match py_int(seq_base) {
            Ok(seq) => seq,
            Err(FrameError) => return server_error(),
        };
        let kind = match frame_text(obj.get("kind").unwrap_or(&Value::Null), 64) {
            Ok(kind) => kind,
            Err(response) => return response,
        };
        if kind.is_empty() {
            continue;
        }
        let payload = match obj.get("payload") {
            Some(payload) if py_truthy(payload) => payload.clone(),
            _ => Value::Object(Default::default()),
        };
        let payload = truncate_event_payload(&payload);
        // `seq` is an `IntegerField`: a value outside `int4` is the
        // source's `DataError` (500).
        let Ok(seq) = i32::try_from(seq) else {
            return server_error();
        };
        // `update_or_create(agent_run=run, seq=seq)`: the get, then
        // the update or the create.
        use orm::agent_run_event::{ActiveModel, Column, Entity};
        let conn = TxConn::new(&mut tx);
        let existing: Option<i64> = match Entity::find()
            .select_only()
            .column(Column::Id)
            .filter(Column::AgentRunId.eq(run.id))
            .filter(Column::Seq.eq(seq))
            .into_tuple::<i64>()
            .one(&conn)
            .await
        {
            Ok(existing) => existing,
            Err(_) => return server_error(),
        };
        match existing {
            Some(id) => {
                if Entity::update_many()
                    .col_expr(Column::Kind, Expr::value(kind.clone()))
                    .col_expr(Column::Payload, Expr::value(payload.clone()))
                    .filter(Column::Id.eq(id))
                    .exec(&conn)
                    .await
                    .is_err()
                {
                    return server_error();
                }
            }
            None => {
                if Entity::insert(ActiveModel {
                    id: sea_orm::NotSet,
                    seq: Set(seq),
                    kind: Set(kind.clone()),
                    payload: Set(payload.clone()),
                    created_at: Set(Utc::now().into()),
                    agent_run_id: Set(run.id),
                })
                .exec(&conn)
                .await
                .is_err()
                {
                    return server_error();
                }
            }
        }
        accepted += 1;
    }
    if commit_tx(tx).await.is_err() {
        return server_error();
    }
    json_response(
        StatusCode::OK,
        serde_json::json!({"ok": true, "accepted": accepted}).to_string(),
    )
}

/// `POST runs/<run_id>/approvals/` (`run_endpoints.py:238-270`):
/// dedupe, lock, cancel check, then the approval upsert (which
/// resets the row to `PENDING`) and the run to `AWAITING_APPROVAL`.
pub async fn run_approval(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    view_response(
        run_approval_inner(State(state), Path(run_id), req).await,
        ALLOW_RUN_DAEMON,
    )
}

async fn run_approval_inner(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    let (pool, preamble) = match daemon_preamble(&state, &run_id, req).await {
        Ok(preamble) => preamble,
        Err(response) => return response,
    };
    let run = match resolve_run(&pool, preamble.run_id, preamble.runner.as_ref()).await {
        Ok(run) => run,
        Err(response) => return response,
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return server_error(),
    };
    match record_dedupe(&mut tx, run.id, &preamble.key).await {
        Ok(true) => {}
        Ok(false) => {
            if commit_tx(tx).await.is_err() {
                return server_error();
            }
            return json_response(StatusCode::OK, r#"{"ok":true,"duplicate":true}"#.to_owned());
        }
        Err(response) => return response,
    }
    let locked = match lock_non_terminal(&mut tx, run.id).await {
        Ok(locked) => locked,
        Err(closed) => {
            if commit_tx(tx).await.is_err() {
                return server_error();
            }
            return closed;
        }
    };
    if let Some(pending) = cancellation_pending_response(&locked) {
        if commit_tx(tx).await.is_err() {
            return server_error();
        }
        return pending;
    }
    // Field reads land here, after the cancel check, exactly as in
    // the source — a cancel-pending run with a garbage body answers
    // `ignored`, not 500.
    let approval_uuid = match approval_id(&preamble.data) {
        Ok(approval_uuid) => approval_uuid,
        Err(FrameError) => return server_error(),
    };
    let kind = match run_approval_kind(&preamble.data) {
        Ok(kind) => kind,
        Err(FrameError) => return server_error(),
    };
    let payload = match preamble.data.get("payload") {
        Some(payload) if py_truthy(payload) => payload.clone(),
        _ => Value::Object(Default::default()),
    };
    let reason = match preamble.data.get("reason") {
        Some(reason) if py_truthy(reason) => py_str(reason),
        _ => String::new(),
    };
    let expires_at = match expires_at_text(&preamble.data) {
        Ok(expires_at) => expires_at,
        Err(FrameError) => return server_error(),
    };
    // `update_or_create(id=...)`: the get, then the update or the
    // create. The update rewrites the defaults wholesale — status
    // back to `pending` included.
    use orm::agent_run_approval::{Column, Entity};
    let conn = TxConn::new(&mut tx);
    let existing: Option<Uuid> = match Entity::find()
        .select_only()
        .column(Column::Id)
        .filter(Column::Id.eq(approval_uuid))
        .into_tuple::<Uuid>()
        .one(&conn)
        .await
    {
        Ok(existing) => existing,
        Err(_) => return server_error(),
    };
    match existing {
        Some(id) => {
            if Entity::update_many()
                .col_expr(Column::AgentRunId, Expr::value(locked.id))
                .col_expr(Column::Kind, Expr::value(kind))
                .col_expr(Column::Payload, Expr::value(payload.clone()))
                .col_expr(Column::Reason, Expr::value(reason.clone()))
                .col_expr(Column::Status, Expr::value("pending"))
                .col_expr(Column::ExpiresAt, expires_at_expr(expires_at.as_deref()))
                .filter(Column::Id.eq(id))
                .exec(&conn)
                .await
                .is_err()
            {
                return server_error();
            }
        }
        None => {
            // A sea-query insert: `expires_at` is a cast expression, not
            // a bound value, so the active model cannot carry it.
            let mut insert = Query::insert();
            insert
                .into_table(Entity)
                .columns([
                    Column::Id,
                    Column::AgentRunId,
                    Column::Kind,
                    Column::Payload,
                    Column::Reason,
                    Column::Status,
                    Column::DecisionSource,
                    Column::DecidedById,
                    Column::RequestedAt,
                    Column::ExpiresAt,
                    Column::DecidedAt,
                ])
                .values_panic([
                    approval_uuid.into(),
                    locked.id.into(),
                    kind.into(),
                    payload.clone().into(),
                    reason.clone().into(),
                    "pending".into(),
                    "".into(),
                    Option::<Uuid>::None.into(),
                    Utc::now().into(),
                    expires_at_expr(expires_at.as_deref()),
                    Option::<DateTime<Utc>>::None.into(),
                ]);
            let statement = conn.get_database_backend().build(&insert);
            if conn.execute(statement).await.is_err() {
                return server_error();
            }
        }
    }
    if run_status_update(AgentRunStatus::AwaitingApproval, locked.id)
        .exec(&conn)
        .await
        .is_err()
    {
        return server_error();
    }
    if commit_tx(tx).await.is_err() {
        return server_error();
    }
    json_response(StatusCode::OK, r#"{"ok":true}"#.to_owned())
}

/// `POST runs/<run_id>/awaiting-reauth/` (`run_endpoints.py:273-287`):
/// dedupe, lock, cancel check, then `AWAITING_REAUTH`.
pub async fn run_awaiting_reauth(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    view_response(
        run_awaiting_reauth_inner(State(state), Path(run_id), req).await,
        ALLOW_RUN_DAEMON,
    )
}

async fn run_awaiting_reauth_inner(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    let (pool, _runner, run_id, key) = match daemon_preamble_nobody(&state, &run_id, req).await {
        Ok(preamble) => preamble,
        Err(response) => return response,
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return server_error(),
    };
    match record_dedupe(&mut tx, run_id, &key).await {
        Ok(true) => {}
        Ok(false) => {
            if commit_tx(tx).await.is_err() {
                return server_error();
            }
            return json_response(StatusCode::OK, r#"{"ok":true,"duplicate":true}"#.to_owned());
        }
        Err(response) => return response,
    }
    let locked = match lock_non_terminal(&mut tx, run_id).await {
        Ok(locked) => locked,
        Err(closed) => {
            if commit_tx(tx).await.is_err() {
                return server_error();
            }
            return closed;
        }
    };
    if let Some(pending) = cancellation_pending_response(&locked) {
        if commit_tx(tx).await.is_err() {
            return server_error();
        }
        return pending;
    }
    if run_status_update(AgentRunStatus::AwaitingReauth, locked.id)
        .exec(&TxConn::new(&mut tx))
        .await
        .is_err()
    {
        return server_error();
    }
    if commit_tx(tx).await.is_err() {
        return server_error();
    }
    json_response(StatusCode::OK, r#"{"ok":true}"#.to_owned())
}

/// `POST runs/<run_id>/complete/` (`run_endpoints.py:290-308`):
/// dedupe, then the terminal finalize (which carries its own
/// first-writer-wins lock — no `_lock_non_terminal` here).
pub async fn run_completed(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    view_response(
        run_completed_inner(State(state), Path(run_id), req).await,
        ALLOW_RUN_DAEMON,
    )
}

async fn run_completed_inner(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    let (pool, preamble) = match daemon_preamble(&state, &run_id, req).await {
        Ok(preamble) => preamble,
        Err(response) => return response,
    };
    let run = match resolve_run(&pool, preamble.run_id, preamble.runner.as_ref()).await {
        Ok(run) => run,
        Err(response) => return response,
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return server_error(),
    };
    match record_dedupe(&mut tx, run.id, &preamble.key).await {
        Ok(true) => {}
        Ok(false) => {
            if commit_tx(tx).await.is_err() {
                return server_error();
            }
            return json_response(StatusCode::OK, r#"{"ok":true,"duplicate":true}"#.to_owned());
        }
        Err(response) => return response,
    }
    let mut effects = Vec::new();
    if let Some(runner) = preamble.runner.as_ref() {
        // A non-dict body is the source's `AttributeError` on `.get`
        // (500) — but only *here*, after the dedupe and the runner
        // check (`run_endpoints.py:296-306`).
        if preamble.data.as_object().is_none() {
            return server_error();
        }
        let done_payload = preamble
            .data
            .get("done_payload")
            .cloned()
            .unwrap_or(Value::Null);
        let tokens = frame_tokens(&preamble.data);
        let model = preamble.data.get("model").cloned().unwrap_or(Value::Null);
        effects = match execute_finalize_terminal(
            &mut tx,
            runner,
            run.id,
            AgentRunStatus::Completed,
            &done_payload,
            &Value::Null,
            &Value::Null,
            &tokens,
            &model,
            &Value::Null,
        )
        .await
        {
            Ok(effects) => effects,
            Err(response) => return response,
        };
    }
    if commit_tx(tx).await.is_err() {
        return server_error();
    }
    if !effects.is_empty() {
        let ports = LivePorts::new(pool.clone(), &state);
        // Daemon request: the crum user is the runner owner.
        let terminal_created_by = preamble.runner.as_ref().map(|runner| runner.owner_id);
        if drain_lifecycle_effects(&pool, &ports, effects, terminal_created_by)
            .await
            .is_err()
        {
            return server_error();
        }
    }
    json_response(StatusCode::OK, r#"{"ok":true}"#.to_owned())
}

/// `POST runs/<run_id>/pause/` (`run_endpoints.py:311-338`): dedupe,
/// lock, cancel check, then the pause path (phase-1 update, phase-2
/// comment, post-commit drain).
pub async fn run_paused(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    view_response(
        run_paused_inner(State(state), Path(run_id), req).await,
        ALLOW_RUN_DAEMON,
    )
}

async fn run_paused_inner(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    let (pool, preamble) = match daemon_preamble(&state, &run_id, req).await {
        Ok(preamble) => preamble,
        Err(response) => return response,
    };
    let run = match resolve_run(&pool, preamble.run_id, preamble.runner.as_ref()).await {
        Ok(run) => run,
        Err(response) => return response,
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return server_error(),
    };
    match record_dedupe(&mut tx, run.id, &preamble.key).await {
        Ok(true) => {}
        Ok(false) => {
            if commit_tx(tx).await.is_err() {
                return server_error();
            }
            return json_response(StatusCode::OK, r#"{"ok":true,"duplicate":true}"#.to_owned());
        }
        Err(response) => return response,
    }
    let locked = match lock_non_terminal(&mut tx, run.id).await {
        Ok(locked) => locked,
        Err(closed) => {
            if commit_tx(tx).await.is_err() {
                return server_error();
            }
            return closed;
        }
    };
    if let Some(pending) = cancellation_pending_response(&locked) {
        if commit_tx(tx).await.is_err() {
            return server_error();
        }
        return pending;
    }
    let Some(runner) = preamble.runner.as_ref() else {
        // Unreachable past `_resolve`, kept for exactness.
        if commit_tx(tx).await.is_err() {
            return server_error();
        }
        return json_response(StatusCode::OK, r#"{"ok":true}"#.to_owned());
    };
    // `request.data.get("payload") or {}` — a non-dict body is the
    // source's `AttributeError` (500), after the cancel check.
    let payload = match preamble.data.as_object() {
        Some(obj) => obj
            .get("payload")
            .filter(|value| py_truthy(value))
            .cloned()
            .unwrap_or(Value::Object(Default::default())),
        None => return server_error(),
    };
    let tokens = frame_tokens(&preamble.data);
    let model = preamble.data.get("model").cloned().unwrap_or(Value::Null);
    let ports = LivePorts::new(pool.clone(), &state);
    let effects = match execute_apply_paused(
        &mut tx, &ports, runner, run.id, &payload, &tokens, &model,
    )
    .await
    {
        Ok(effects) => effects,
        Err(response) => return response,
    };
    if commit_tx(tx).await.is_err() {
        return server_error();
    }
    if !effects.is_empty()
        && drain_lifecycle_effects(&pool, &ports, effects, Some(runner.owner_id))
            .await
            .is_err()
    {
        return server_error();
    }
    json_response(StatusCode::OK, r#"{"ok":true}"#.to_owned())
}

/// `POST runs/<run_id>/fail/` (`run_endpoints.py:341-422`): dedupe,
/// then the four reason branches — `resume_unavailable` and
/// `assign_rejected_busy` re-queue (or satisfy a pending cancel),
/// `refusal` finalizes `REFUSED`, anything else finalizes `FAILED`.
pub async fn run_failed(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    view_response(
        run_failed_inner(State(state), Path(run_id), req).await,
        ALLOW_RUN_DAEMON,
    )
}

async fn run_failed_inner(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    let (pool, preamble) = match daemon_preamble(&state, &run_id, req).await {
        Ok(preamble) => preamble,
        Err(response) => return response,
    };
    let run = match resolve_run(&pool, preamble.run_id, preamble.runner.as_ref()).await {
        Ok(run) => run,
        Err(response) => return response,
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return server_error(),
    };
    match record_dedupe(&mut tx, run.id, &preamble.key).await {
        Ok(true) => {}
        Ok(false) => {
            if commit_tx(tx).await.is_err() {
                return server_error();
            }
            return json_response(StatusCode::OK, r#"{"ok":true,"duplicate":true}"#.to_owned());
        }
        Err(response) => return response,
    }
    let Some(runner) = preamble.runner.as_ref() else {
        // Unreachable past `_resolve`, kept for exactness.
        if commit_tx(tx).await.is_err() {
            return server_error();
        }
        return json_response(StatusCode::OK, r#"{"ok":true}"#.to_owned());
    };
    // A non-dict body is the source's `AttributeError` on `.get`
    // (500) — but only *here*, after the dedupe and the runner check,
    // before the first `reason` read (`run_endpoints.py:352`).
    if preamble.data.as_object().is_none() {
        return server_error();
    }
    let ports = LivePorts::new(pool.clone(), &state);
    if reason_is(&preamble.data, "resume_unavailable") {
        return run_failed_requeue(&pool, &ports, tx, runner, run.id, false).await;
    }
    if reason_is(&preamble.data, "assign_rejected_busy") {
        return run_failed_requeue(&pool, &ports, tx, runner, run.id, true).await;
    }
    if reason_is(&preamble.data, "agent_auth_missing") {
        let detail = preamble
            .data
            .get("detail")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        return run_failed_agent_auth_missing(&pool, &ports, tx, runner, run.id, detail).await;
    }
    let detail = preamble.data.get("detail").cloned().unwrap_or(Value::Null);
    let tokens = frame_tokens(&preamble.data);
    let model = preamble.data.get("model").cloned().unwrap_or(Value::Null);
    if reason_is(&preamble.data, "refusal") {
        let category = preamble
            .data
            .get("category")
            .cloned()
            .unwrap_or(Value::Null);
        let effects = match execute_finalize_terminal(
            &mut tx,
            runner,
            run.id,
            AgentRunStatus::Refused,
            &Value::Null,
            &detail,
            &category,
            &tokens,
            &model,
            &Value::Null,
        )
        .await
        {
            Ok(effects) => effects,
            Err(response) => return response,
        };
        if commit_tx(tx).await.is_err() {
            return server_error();
        }
        if !effects.is_empty()
            && drain_lifecycle_effects(&pool, &ports, effects, Some(runner.owner_id))
                .await
                .is_err()
        {
            return server_error();
        }
        return json_response(StatusCode::OK, r#"{"ok":true,"refused":true}"#.to_owned());
    }
    // `runner_failure_reason=request.data.get("reason") or ""`
    // (PDASHOSS01-183): the runner's structured reason feeds the
    // write-time classification.
    let reason = preamble.data.get("reason").cloned().unwrap_or(Value::Null);
    let effects = match execute_finalize_terminal(
        &mut tx,
        runner,
        run.id,
        AgentRunStatus::Failed,
        &Value::Null,
        &detail,
        &Value::Null,
        &tokens,
        &model,
        &reason,
    )
    .await
    {
        Ok(effects) => effects,
        Err(response) => return response,
    };
    if commit_tx(tx).await.is_err() {
        return server_error();
    }
    if !effects.is_empty()
        && drain_lifecycle_effects(&pool, &ports, effects, Some(runner.owner_id))
            .await
            .is_err()
    {
        return server_error();
    }
    json_response(StatusCode::OK, r#"{"ok":true}"#.to_owned())
}

/// The shared `resume_unavailable` / `assign_rejected_busy` branch
/// (`run_endpoints.py:356-398`): lock (terminal answers commit with
/// the answer), a pending cancel finalizes `CANCELLED`, otherwise
/// the requeue (with the `BUSY` flip for the NACK branch).
async fn run_failed_requeue(
    pool: &PgPool,
    ports: &LivePorts,
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    runner: &DaemonRunner,
    run_id: Uuid,
    busy_flip: bool,
) -> Response {
    // Daemon request: the crum user is the runner owner.
    let terminal_created_by = Some(runner.owner_id);
    let locked = match lock_non_terminal(&mut tx, run_id).await {
        Ok(locked) => locked,
        Err(closed) => {
            if commit_tx(tx).await.is_err() {
                return server_error();
            }
            return closed;
        }
    };
    if locked.status == AgentRunStatus::CancelRequested.value() {
        // The daemon proved it has no resumable process (or never
        // started one) for this run: the cancellation barrier is
        // satisfied.
        let effects = match execute_finalize_terminal(
            &mut tx,
            runner,
            run_id,
            AgentRunStatus::Cancelled,
            &Value::Null,
            &Value::Null,
            &Value::Null,
            &Value::Null,
            &Value::Null,
            &Value::Null,
        )
        .await
        {
            Ok(effects) => effects,
            Err(response) => return response,
        };
        if commit_tx(tx).await.is_err() {
            return server_error();
        }
        if !effects.is_empty()
            && drain_lifecycle_effects(pool, ports, effects, terminal_created_by)
                .await
                .is_err()
        {
            return server_error();
        }
        return json_response(StatusCode::OK, r#"{"ok":true,"cancelled":true}"#.to_owned());
    }
    let effects = if busy_flip {
        match execute_assign_rejected_busy(&mut tx, runner.id, &locked).await {
            Ok(effects) => effects,
            Err(response) => return response,
        }
    } else {
        match execute_requeue(&mut tx, &locked).await {
            Ok(effects) => effects,
            Err(response) => return response,
        }
    };
    if commit_tx(tx).await.is_err() {
        return server_error();
    }
    if !effects.is_empty()
        && drain_lifecycle_effects(pool, ports, effects, terminal_created_by)
            .await
            .is_err()
    {
        return server_error();
    }
    json_response(
        StatusCode::OK,
        r#"{"ok":true,"rescheduled":true}"#.to_owned(),
    )
}

/// `agent_auth_missing` NACK path: lock, a pending cancel finalizes
/// `CANCELLED`, otherwise BUSY-flip + requeue + failure comment with
/// the detail (agent/runner/machine/fix). The run is re-queued without
/// tick charge and the comment is posted synchronously, so a pod of
/// credential-less runners does not loop silently.
async fn run_failed_agent_auth_missing(
    pool: &PgPool,
    ports: &LivePorts,
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    runner: &DaemonRunner,
    run_id: Uuid,
    detail: String,
) -> Response {
    let terminal_created_by = Some(runner.owner_id);
    let locked = match lock_non_terminal(&mut tx, run_id).await {
        Ok(locked) => locked,
        Err(closed) => {
            if commit_tx(tx).await.is_err() {
                return server_error();
            }
            return closed;
        }
    };
    if locked.status == AgentRunStatus::CancelRequested.value() {
        let effects = match execute_finalize_terminal(
            &mut tx,
            runner,
            run_id,
            AgentRunStatus::Cancelled,
            &Value::Null,
            &Value::Null,
            &Value::Null,
            &Value::Null,
            &Value::Null,
            &Value::Null,
        )
        .await
        {
            Ok(effects) => effects,
            Err(response) => return response,
        };
        if commit_tx(tx).await.is_err() {
            return server_error();
        }
        if !effects.is_empty()
            && drain_lifecycle_effects(pool, ports, effects, terminal_created_by)
                .await
                .is_err()
        {
            return server_error();
        }
        return json_response(StatusCode::OK, r#"{"ok":true,"cancelled":true}"#.to_owned());
    }
    let effects = match execute_agent_auth_missing(
        &mut tx,
        runner.id,
        &locked,
        ports,
        &detail,
        terminal_created_by,
    )
    .await
    {
        Ok(effects) => effects,
        Err(response) => return response,
    };
    if commit_tx(tx).await.is_err() {
        return server_error();
    }
    if !effects.is_empty()
        && drain_lifecycle_effects(pool, ports, effects, terminal_created_by)
            .await
            .is_err()
    {
        return server_error();
    }
    json_response(
        StatusCode::OK,
        r#"{"ok":true,"rescheduled":true}"#.to_owned(),
    )
}

/// `POST runs/<run_id>/cancelled/` (`run_endpoints.py:425-442`):
/// dedupe, then the terminal finalize (own lock, no cancel check).
pub async fn run_cancelled(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    view_response(
        run_cancelled_inner(State(state), Path(run_id), req).await,
        ALLOW_RUN_DAEMON,
    )
}

async fn run_cancelled_inner(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    let (pool, preamble) = match daemon_preamble(&state, &run_id, req).await {
        Ok(preamble) => preamble,
        Err(response) => return response,
    };
    let run = match resolve_run(&pool, preamble.run_id, preamble.runner.as_ref()).await {
        Ok(run) => run,
        Err(response) => return response,
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return server_error(),
    };
    match record_dedupe(&mut tx, run.id, &preamble.key).await {
        Ok(true) => {}
        Ok(false) => {
            if commit_tx(tx).await.is_err() {
                return server_error();
            }
            return json_response(StatusCode::OK, r#"{"ok":true,"duplicate":true}"#.to_owned());
        }
        Err(response) => return response,
    }
    let mut effects = Vec::new();
    if let Some(runner) = preamble.runner.as_ref() {
        // A non-dict body is the source's `AttributeError` on `.get`
        // (500) — but only *here*, after the dedupe and the runner
        // check (`run_endpoints.py:431-441`).
        if preamble.data.as_object().is_none() {
            return server_error();
        }
        let tokens = frame_tokens(&preamble.data);
        let model = preamble.data.get("model").cloned().unwrap_or(Value::Null);
        effects = match execute_finalize_terminal(
            &mut tx,
            runner,
            run.id,
            AgentRunStatus::Cancelled,
            &Value::Null,
            &Value::Null,
            &Value::Null,
            &tokens,
            &model,
            &Value::Null,
        )
        .await
        {
            Ok(effects) => effects,
            Err(response) => return response,
        };
    }
    if commit_tx(tx).await.is_err() {
        return server_error();
    }
    if !effects.is_empty() {
        let ports = LivePorts::new(pool.clone(), &state);
        // Daemon request: the crum user is the runner owner.
        let terminal_created_by = preamble.runner.as_ref().map(|runner| runner.owner_id);
        if drain_lifecycle_effects(&pool, &ports, effects, terminal_created_by)
            .await
            .is_err()
        {
            return server_error();
        }
    }
    json_response(StatusCode::OK, r#"{"ok":true}"#.to_owned())
}

/// `POST runs/<run_id>/resumed/` (`run_endpoints.py:445-459`):
/// dedupe, lock, cancel check, then `RUNNING`.
pub async fn run_resumed(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    view_response(
        run_resumed_inner(State(state), Path(run_id), req).await,
        ALLOW_RUN_DAEMON,
    )
}

async fn run_resumed_inner(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    let (pool, _runner, run_id, key) = match daemon_preamble_nobody(&state, &run_id, req).await {
        Ok(preamble) => preamble,
        Err(response) => return response,
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return server_error(),
    };
    match record_dedupe(&mut tx, run_id, &key).await {
        Ok(true) => {}
        Ok(false) => {
            if commit_tx(tx).await.is_err() {
                return server_error();
            }
            return json_response(StatusCode::OK, r#"{"ok":true,"duplicate":true}"#.to_owned());
        }
        Err(response) => return response,
    }
    let locked = match lock_non_terminal(&mut tx, run_id).await {
        Ok(locked) => locked,
        Err(closed) => {
            if commit_tx(tx).await.is_err() {
                return server_error();
            }
            return closed;
        }
    };
    if let Some(pending) = cancellation_pending_response(&locked) {
        if commit_tx(tx).await.is_err() {
            return server_error();
        }
        return pending;
    }
    if run_status_update(AgentRunStatus::Running, locked.id)
        .exec(&TxConn::new(&mut tx))
        .await
        .is_err()
    {
        return server_error();
    }
    if commit_tx(tx).await.is_err() {
        return server_error();
    }
    json_response(StatusCode::OK, r#"{"ok":true}"#.to_owned())
}

/// `POST runs/<run_id>/stream/upgrade/` (`run_endpoints.py:462-510`):
/// resolve, validate the stream name, then mint a 60s ticket into
/// Redis. No transaction (nothing writes to Postgres); any Redis
/// failure — missing client included — is 503 `redis_unavailable`.
pub async fn run_stream_upgrade(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    view_response(
        run_stream_upgrade_inner(State(state), Path(run_id), req).await,
        ALLOW_RUN_DAEMON,
    )
}

async fn run_stream_upgrade_inner(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    let (pool, preamble) = match daemon_preamble(&state, &run_id, req).await {
        Ok(preamble) => preamble,
        Err(response) => return response,
    };
    let run = match resolve_run(&pool, preamble.run_id, preamble.runner.as_ref()).await {
        Ok(run) => run,
        Err(response) => return response,
    };
    let stream = match stream_param(&preamble.data) {
        Some(Ok(stream)) => stream,
        Some(Err(FrameError)) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                r#"{"error":"invalid_stream"}"#.to_owned(),
            );
        }
        None => return server_error(),
    };
    let ports = LivePorts::new(pool.clone(), &state);
    let Some(client) = ports.redis_client() else {
        return json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            r#"{"error":"redis_unavailable"}"#.to_owned(),
        );
    };
    let ticket = Uuid::new_v4().simple().to_string();
    let payload = ticket_payload(
        &run.id,
        &stream,
        preamble.runner.as_ref().map(|runner| &runner.id),
        &Utc::now(),
    );
    let stored: Result<(), redis::RedisError> = async {
        use redis::AsyncCommands;
        let mut connection = client.get_multiplexed_async_connection().await?;
        connection
            .set_ex::<_, _, ()>(&ticket_key(&ticket), &payload, 60)
            .await
    }
    .await;
    if let Err(error) = stored {
        tracing::error!(%error, run_id = %run.id, "failed to mint ws upgrade ticket");
        return json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            r#"{"error":"redis_unavailable"}"#.to_owned(),
        );
    }
    json_response(
        StatusCode::OK,
        serde_json::json!({"ticket": ticket, "expires_in_secs": 60}).to_string(),
    )
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

/// An owned path: POST serves from Rust, every other method falls
/// through to Django (the `app_scheduler` precedent).
fn owned(
    handler: axum::routing::MethodRouter<AppState>,
    unowned: &[&str],
) -> axum::routing::MethodRouter<AppState> {
    let mut router = handler;
    for method in unowned {
        router = match *method {
            "POST" => router.post(crate::edge::proxy),
            "PUT" => router.put(crate::edge::proxy),
            "PATCH" => router.patch(crate::edge::proxy),
            "DELETE" => router.delete(crate::edge::proxy),
            "OPTIONS" => router.options(crate::edge::proxy),
            _ => router.get(crate::edge::proxy),
        };
    }
    router
}

/// Register the 12 run daemon routes (`runner/urls.py:142-201`).
/// Sibling handler issues merge their routers at the F-10 seam;
/// merges keep both sides.
pub fn routes() -> Router<AppState> {
    use axum::routing::post;
    const UNOWNED: &[&str] = &["GET", "PUT", "PATCH", "DELETE", "OPTIONS"];
    Router::new()
        .route(
            "/api/v1/runner/runs/{run_id}/capacity/",
            owned(post(crate::runner_runs::capacity::run_capacity), UNOWNED),
        )
        .route(
            "/api/v1/runner/runs/{run_id}/accept/",
            owned(post(run_accept), UNOWNED),
        )
        .route(
            "/api/v1/runner/runs/{run_id}/queued/",
            owned(post(run_queued), UNOWNED),
        )
        .route(
            "/api/v1/runner/runs/{run_id}/started/",
            owned(post(run_started), UNOWNED),
        )
        .route(
            "/api/v1/runner/runs/{run_id}/events/",
            owned(post(run_events), UNOWNED),
        )
        .route(
            "/api/v1/runner/runs/{run_id}/approvals/",
            owned(post(run_approval), UNOWNED),
        )
        .route(
            "/api/v1/runner/runs/{run_id}/awaiting-reauth/",
            owned(post(run_awaiting_reauth), UNOWNED),
        )
        .route(
            "/api/v1/runner/runs/{run_id}/complete/",
            owned(post(run_completed), UNOWNED),
        )
        .route(
            "/api/v1/runner/runs/{run_id}/pause/",
            owned(post(run_paused), UNOWNED),
        )
        .route(
            "/api/v1/runner/runs/{run_id}/fail/",
            owned(post(run_failed), UNOWNED),
        )
        .route(
            "/api/v1/runner/runs/{run_id}/cancelled/",
            owned(post(run_cancelled), UNOWNED),
        )
        .route(
            "/api/v1/runner/runs/{run_id}/resumed/",
            owned(post(run_resumed), UNOWNED),
        )
        .route(
            "/api/v1/runner/runs/{run_id}/stream/upgrade/",
            owned(post(run_stream_upgrade), UNOWNED),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    static FIXTURE: &str =
        include_str!("../../../../fixtures/runner_runs/fx-run-09-handlers-daemon.golden.json");

    fn daemon_runs() -> Value {
        let fx: Value = serde_json::from_str(FIXTURE).expect("fixture parses");
        fx.get("daemon_runs").expect("daemon_runs").clone()
    }

    fn fx_body(section: &Value, case: &str) -> Value {
        section
            .get(case)
            .unwrap_or_else(|| panic!("{case}"))
            .get("body")
            .unwrap_or_else(|| panic!("{case}.body"))
            .clone()
    }

    #[test]
    fn fx_shared_answer_bodies_match() {
        let runs = daemon_runs();
        // `_resolve` denials (404/403 × mismatch/runnerless/no-auth).
        assert_eq!(
            fx_body(&runs, "resolve_404"),
            json!({"error": "run_not_found"})
        );
        for case in [
            "resolve_403_mismatch",
            "resolve_403_runnerless",
            "resolve_403_noauth",
        ] {
            assert_eq!(
                fx_body(&runs, case),
                json!({"error": "run_not_owned_by_runner"}),
                "{case}"
            );
        }
        // Dedupe / terminal / cancel-pending / retired-queue answers.
        assert_eq!(
            fx_body(&runs, "accept_dup"),
            json!({"ok": true, "duplicate": true})
        );
        assert_eq!(
            fx_body(&runs, "events_dup_batch"),
            json!({"ok": true, "duplicate": true})
        );
        assert_eq!(
            fx_body(&runs, "approval_dup"),
            json!({"ok": true, "duplicate": true})
        );
        assert_eq!(
            fx_body(&runs, "accept_terminal"),
            json!({"ok": true, "terminal": true})
        );
        assert_eq!(
            fx_body(&runs, "resumed_terminal"),
            json!({"ok": true, "terminal": true})
        );
        assert_eq!(
            fx_body(&runs, "accept_cancel_pending"),
            json!({"ok": true, "cancel_requested": true, "ignored": true})
        );
        assert_eq!(
            fx_body(&runs, "queued"),
            json!({"ok": true, "ignored": true})
        );
        // The terminal events batch acknowledges with `accepted: 0`.
        assert_eq!(
            fx_body(&runs, "events_terminal"),
            json!({"ok": true, "terminal": true, "accepted": 0})
        );
        // Failed-branch answers.
        assert_eq!(
            fx_body(&runs, "failed_resume"),
            json!({"ok": true, "rescheduled": true})
        );
        assert_eq!(
            fx_body(&runs, "failed_busy"),
            json!({"ok": true, "rescheduled": true})
        );
        assert_eq!(
            fx_body(&runs, "failed_resume_cancel"),
            json!({"ok": true, "cancelled": true})
        );
        assert_eq!(
            fx_body(&runs, "failed_busy_cancel"),
            json!({"ok": true, "cancelled": true})
        );
        assert_eq!(
            fx_body(&runs, "failed_refusal"),
            json!({"ok": true, "refused": true})
        );
        // Stream-upgrade denials.
        assert_eq!(
            fx_body(&runs, "stream_bad"),
            json!({"error": "invalid_stream"})
        );
        assert_eq!(
            fx_body(&runs, "stream_no_redis"),
            json!({"error": "redis_unavailable"})
        );
        assert_eq!(
            fx_body(&runs, "stream_blowup"),
            json!({"error": "redis_unavailable"})
        );
        // The literals above are the exact strings the handlers
        // render (serde_json compact == DRF compact); a drift here
        // fails loudly against the recorded goldens.
        assert_eq!(runs["stream_bad"]["status"], 400);
        assert_eq!(runs["stream_no_redis"]["status"], 503);
        assert_eq!(runs["resolve_404"]["status"], 404);
        assert_eq!(runs["resolve_403_mismatch"]["status"], 403);
    }

    #[test]
    fn py_int_matches_cpython() {
        assert_eq!(py_int(&json!(0)).expect("zero"), 0);
        assert_eq!(py_int(&json!(7)).expect("int"), 7);
        assert_eq!(py_int(&json!(-7)).expect("neg"), -7);
        assert_eq!(py_int(&json!(true)).expect("true"), 1);
        assert_eq!(py_int(&json!(false)).expect("false"), 0);
        assert_eq!(py_int(&json!(3.99)).expect("trunc"), 3);
        assert_eq!(py_int(&json!(-3.99)).expect("neg trunc"), -3);
        assert_eq!(py_int(&json!(" 42 ")).expect("padded"), 42);
        assert_eq!(py_int(&json!("+5")).expect("plus"), 5);
        assert!(py_int(&json!("3.5")).is_err());
        assert!(py_int(&json!("abc")).is_err());
        assert!(py_int(&json!("")).is_err());
        assert!(py_int(&json!(null)).is_err());
        assert!(py_int(&json!([1])).is_err());
        assert!(py_int(&json!({"n": 1})).is_err());
    }

    #[test]
    fn event_batch_shapes_match_python() {
        // An `events` batch passes through element-wise.
        let batch = json!({"events": [{"seq": 0}, {"seq": 1}]});
        let items = event_batch_items(&batch).expect("batch");
        assert_eq!(items.len(), 2);
        // A missing or falsy `events` reads the whole body as one event.
        let solo = json!({"seq": 9, "kind": "solo"});
        let items = event_batch_items(&solo).expect("solo");
        assert_eq!(items, vec![&solo]);
        let empty_batch = json!({"events": []});
        assert_eq!(event_batch_items(&empty_batch).expect("empty").len(), 1);
        // Non-dict bodies and non-list batches are the source's errors.
        assert!(event_batch_items(&json!([1])).is_err());
        assert!(event_batch_items(&json!("x")).is_err());
        assert!(event_batch_items(&json!({"events": "ab"})).is_err());
        assert!(event_batch_items(&json!({"events": 5})).is_err());
    }

    #[test]
    fn truncation_marker_matches_fixture_rule() {
        // Small payloads pass through untouched.
        let small = json!({"m": 1});
        assert_eq!(truncate_event_payload(&small), small);
        // The fixture pins `original_size_bytes: 65558` for its big
        // row; the marker shape (keys + order) is what replays here.
        let big = json!({"pad": "x".repeat(70_000)});
        let truncated = truncate_event_payload(&big);
        let marker = truncated.as_object().expect("marker");
        let keys: Vec<&str> = marker.keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["_truncated", "original_size_bytes"]);
        assert_eq!(marker["_truncated"], json!(true));
        assert!(marker["original_size_bytes"].as_u64().expect("size") > 65_536);
        // The boundary is strict-greater-than.
        let boundary = format!("\"{}\"", "y".repeat(65_536 - 2));
        let at_limit: Value = serde_json::from_str(&boundary).expect("json");
        assert_eq!(truncate_event_payload(&at_limit), at_limit);
    }

    #[test]
    fn approval_kind_map_is_case_insensitive_with_other_default() {
        for (raw, expected) in [
            ("command_execution", "command_execution"),
            ("COMMAND_EXECUTION", "command_execution"),
            ("File_Change", "file_change"),
            ("network_access", "network_access"),
            ("shell", "other"),
            ("", "other"),
        ] {
            assert_eq!(
                run_approval_kind(&json!({"kind": raw})).expect("kind"),
                expected,
                "{raw}"
            );
        }
        assert_eq!(run_approval_kind(&json!({})).expect("missing"), "other");
        assert!(run_approval_kind(&json!({"kind": 5})).is_err());
        assert!(run_approval_kind(&json!([1])).is_err());
    }

    #[test]
    fn reason_matching_ignores_falsy_and_non_strings() {
        assert!(reason_is(
            &json!({"reason": "resume_unavailable"}),
            "resume_unavailable"
        ));
        assert!(!reason_is(
            &json!({"reason": "resume_unavailable"}),
            "refusal"
        ));
        assert!(!reason_is(&json!({}), "refusal"));
        assert!(!reason_is(&json!({"reason": null}), "refusal"));
        assert!(!reason_is(&json!({"reason": true}), "refusal"));
        assert!(!reason_is(&json!({"reason": 5}), "refusal"));
        assert!(!reason_is(&json!(["refusal"]), "refusal"));
    }

    #[test]
    fn frame_tokens_prefers_tokens_then_usage() {
        assert_eq!(
            frame_tokens(&json!({"tokens": {"a": 1}, "usage": {"b": 2}})),
            json!({"a": 1})
        );
        assert_eq!(
            frame_tokens(&json!({"tokens": null, "usage": {"b": 2}})),
            json!({"b": 2})
        );
        assert_eq!(frame_tokens(&json!({})), Value::Null);
        assert_eq!(frame_tokens(&json!([1])), Value::Null);
    }

    #[test]
    fn stream_param_defaults_validates_and_500s() {
        assert_eq!(
            stream_param(&json!({})).expect("dict"),
            Ok("events".to_owned())
        );
        assert_eq!(
            stream_param(&json!({"stream": "LOG"})).expect("dict"),
            Ok("log".to_owned())
        );
        assert_eq!(
            stream_param(&json!({"stream": "video"})).expect("dict"),
            Err(FrameError)
        );
        assert!(stream_param(&json!({"stream": 5})).is_none());
        assert!(stream_param(&json!([1])).is_none());
    }

    #[test]
    fn ticket_key_and_payload_match_source_shape() {
        assert_eq!(ticket_key("abc"), "ws_upgrade_ticket:abc");
        let run_id: Uuid = "0192d3b4-8c1c-7a2e-9f4b-6d5c8b7a6e5d"
            .parse()
            .expect("uuid");
        let runner_id: Uuid = "a11f797c-8430-44f9-8ae2-d3aef1c2cffc"
            .parse()
            .expect("uuid");
        let now: DateTime<Utc> = "2026-10-03T12:00:00Z".parse().expect("dt");
        let raw = ticket_payload(&run_id, "log", Some(&runner_id), &now);
        // Byte-exact `json.dumps`: spaced separators, source key order.
        assert_eq!(
            raw,
            r#"{"run_id": "0192d3b4-8c1c-7a2e-9f4b-6d5c8b7a6e5d", "stream": "log", "runner_id": "a11f797c-8430-44f9-8ae2-d3aef1c2cffc", "expires_at": "2026-10-03T12:01:00.000000+00:00"}"#
        );
        let payload: Value = serde_json::from_str(&raw).expect("json");
        // Python dict order: run_id, stream, runner_id, expires_at.
        let keys: Vec<&str> = payload
            .as_object()
            .expect("obj")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, vec!["run_id", "stream", "runner_id", "expires_at"]);
        assert_eq!(
            payload["run_id"],
            json!("0192d3b4-8c1c-7a2e-9f4b-6d5c8b7a6e5d")
        );
        assert_eq!(payload["stream"], json!("log"));
        assert_eq!(
            payload["runner_id"],
            json!("a11f797c-8430-44f9-8ae2-d3aef1c2cffc")
        );
        assert_eq!(
            payload["expires_at"],
            json!("2026-10-03T12:01:00.000000+00:00")
        );
        // Anonymous minting renders `runner_id` empty (unreachable
        // past `_resolve`, kept for exactness).
        let anon: Value =
            serde_json::from_str(&ticket_payload(&run_id, "events", None, &now)).expect("json");
        assert_eq!(anon["runner_id"], json!(""));
        // Tickets are hex32 (`uuid4().hex`).
        let ticket = Uuid::new_v4().simple().to_string();
        assert_eq!(ticket.len(), 32);
        assert!(ticket.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }

    #[test]
    fn approval_id_mints_parses_and_rejects() {
        let minted = approval_id(&json!({})).expect("minted");
        assert_eq!(minted.get_version(), Some(uuid::Version::Random));
        let minted_null = approval_id(&json!({"approval_id": null})).expect("null mints");
        assert_eq!(minted_null.get_version(), Some(uuid::Version::Random));
        let parsed = approval_id(&json!({"approval_id": "0192d3b4-8c1c-7a2e-9f4b-6d5c8b7a6e5d"}))
            .expect("parsed");
        assert_eq!(parsed.to_string(), "0192d3b4-8c1c-7a2e-9f4b-6d5c8b7a6e5d");
        assert!(approval_id(&json!({"approval_id": "nope"})).is_err());
        assert!(approval_id(&json!({"approval_id": 5})).is_err());
        assert!(approval_id(&json!(5)).is_err());
    }

    #[test]
    fn expires_at_text_nulls_and_rejects() {
        assert_eq!(expires_at_text(&json!({})).expect("missing"), None);
        assert_eq!(
            expires_at_text(&json!({"expires_at": null})).expect("null"),
            None
        );
        assert_eq!(
            expires_at_text(&json!({"expires_at": "2026-01-01T00:00:00Z"})).expect("iso"),
            Some("2026-01-01T00:00:00Z".to_owned())
        );
        // `DateTimeField.to_python` on the raw value: `""` is a
        // `ValidationError`, `[]`/`{}` a `TypeError` — all 500.
        assert!(expires_at_text(&json!({"expires_at": ""})).is_err());
        assert!(expires_at_text(&json!({"expires_at": []})).is_err());
        assert!(expires_at_text(&json!({"expires_at": {}})).is_err());
        assert!(expires_at_text(&json!({"expires_at": 5})).is_err());
        assert!(expires_at_text(&json!({"expires_at": [1]})).is_err());
        assert!(expires_at_text(&json!({"expires_at": {"a": 1}})).is_err());
    }

    #[test]
    fn started_truncation_lengths_match_fixture() {
        let runs = daemon_runs();
        let trunc = &runs["started_trunc"];
        assert_eq!(trunc["thread_len"], 128);
        assert_eq!(trunc["agent_kind_len"], 24);
        assert_eq!(trunc["model_len"], 128);
        // The helpers the `started` handler truncates through.
        let long = "é".repeat(200);
        assert_eq!(
            frame_text(&json!(long.clone()), 128)
                .expect("thread")
                .chars()
                .count(),
            128
        );
        assert_eq!(
            frame_text(&json!(long.clone()), 24)
                .expect("kind")
                .chars()
                .count(),
            24
        );
        assert_eq!(truncate_chars(&long, 128).chars().count(), 128);
    }

    #[test]
    fn terminal_matrix_matches_python_membership() {
        for status in ["completed", "failed", "cancelled", "blocked", "refused"] {
            assert!(is_terminal_status(status), "{status}");
        }
        for status in [
            "queued",
            "assigned",
            "waiting_for_worktree",
            "running",
            "cancel_requested",
            "awaiting_approval",
            "awaiting_reauth",
            "paused_awaiting_input",
            "",
            "bogus",
        ] {
            assert!(!is_terminal_status(status), "{status}");
        }
    }

    #[test]
    fn idempotency_key_strips_and_defaults_empty() {
        use axum::http::HeaderMap;
        let headers = HeaderMap::new();
        assert_eq!(idempotency_key(&headers), "");
        let mut headers = HeaderMap::new();
        headers.insert("idempotency-key", "  abc  ".parse().expect("header"));
        assert_eq!(idempotency_key(&headers), "abc");
    }
}

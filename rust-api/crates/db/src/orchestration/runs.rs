#![forbid(unsafe_code)]

//! Run lookups + done-signal ingest (D-12 L2, stage 5).
//!
//! Ports `orchestration/service.py:84-107` (`_active_run_for`,
//! `_latest_prior_run`) and `orchestration/done_signal.py:141-181`
//! (`ingest_into_run`):
//!
//! * [`active_run_for`] — newest run for the work item whose status is
//!   one of the 7 active values, or `None`.
//! * [`latest_prior_run`] — newest run for the work item, any status.
//! * [`ingest_into_run`] — parse the agent's terminal text with the L1
//!   parser and persist the outcome onto the run with a single `UPDATE`.
//!
//! Rows reuse the D-11 [`AgentRun`] read shape and [`AgentRunStatus`]
//! (`opendash_db::agent_runs`, never re-ported): the lookup `SELECT`s
//! project [`READ_COLUMNS`] (22 columns) where Django selects the full
//! 39-column row — same row-selection semantics, narrower projection.
//! The fixture (`active_run.sql`) pins the 39-column Django text; the
//! tests pin our projection against [`READ_COLUMNS`] and the
//! `WHERE`/`ORDER BY`/`LIMIT` tails against the fixture.
//!
//! [`AgentRun`]: crate::agent_runs::agent_run::AgentRun
//! [`AgentRunStatus`]: crate::agent_runs::status::AgentRunStatus
//! [`READ_COLUMNS`]: crate::agent_runs::agent_run::READ_COLUMNS
//!
//! Fixture: `rust-api/fixtures/orchestration/fx02_reads/` (FX-ORCH-02:
//! `active_run.sql`, `active_run.rows.json`, `latest_prior_run.sql`,
//! `ingest.before_after.json`).
//!
//! Ported from `01a93e17216faea7bfc156b0f864cbbe420d1c52`.

use sea_orm::prelude::DateTimeWithTimeZone;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ColumnTrait, ConnectionTrait, EntityTrait, FromQueryResult, QueryFilter, QueryOrder,
    QuerySelect,
};
use serde_json::Value;

use crate::agent_runs::agent_run::{AgentRun, READ_COLUMNS};
use crate::agent_runs::status::AgentRunStatus;
use crate::entity::agent_run;
use crate::orm_tx;
use crate::runner_runs::agent_run::merge_error_details;
use opendash_types::agent_runs::AgentExecutorKind;
use opendash_types::orchestration::{parse, DoneSignal};

/// The 7 statuses that occupy the single-active-run slot
/// (`service.py:89-99`, fixture order).
pub const ACTIVE_STATUSES: &[AgentRunStatus; 7] = &[
    AgentRunStatus::Queued,
    AgentRunStatus::Assigned,
    AgentRunStatus::WaitingForWorktree,
    AgentRunStatus::Running,
    AgentRunStatus::CancelRequested,
    AgentRunStatus::AwaitingApproval,
    AgentRunStatus::AwaitingReauth,
];

/// `AgentRun.is_terminal` (`runner/models.py:1136-1145`) over the
/// dispatch status enum. The dispatch port deliberately left
/// `is_terminal`/`is_active` for the layer that needs them
/// (`dispatch/status.rs` docs); the ingest error path is that layer.
/// `PAUSED_AWAITING_INPUT` is not terminal — a follow-up run resumes it.
pub fn is_terminal_status(status: AgentRunStatus) -> bool {
    matches!(
        status,
        AgentRunStatus::Completed
            | AgentRunStatus::Failed
            | AgentRunStatus::Cancelled
            | AgentRunStatus::Blocked
            | AgentRunStatus::Refused
    )
}

/// `_active_run_for` (`service.py:84-103`): the dispatch projection of
/// the newest active run for the work item. The status set is a literal
/// `IN` list, as Django renders it; `$1` is the work-item id.
pub fn active_run_sql() -> String {
    let statuses: Vec<String> = ACTIVE_STATUSES
        .iter()
        .map(|status| format!("'{status}'"))
        .collect();
    format!(
        "SELECT {} FROM agent_run WHERE work_item_id = $1 AND status IN ({}) ORDER BY created_at DESC LIMIT 1",
        READ_COLUMNS.join(", "),
        statuses.join(", ")
    )
}

/// `_latest_prior_run` (`service.py:106-107`): the dispatch projection
/// of the newest run for the work item, any status. `$1` is the
/// work-item id.
pub fn latest_prior_run_sql() -> String {
    format!(
        "SELECT {} FROM agent_run WHERE work_item_id = $1 ORDER BY created_at DESC LIMIT 1",
        READ_COLUMNS.join(", ")
    )
}

fn decode_error(column: &str, value: &str) -> sqlx::Error {
    sqlx::Error::Decode(format!("unknown agent_run.{column} {value:?}").into())
}

/// One [`READ_COLUMNS`] lookup row, decoded by name into the dispatch
/// read shape. The trigger rides through unparsed: Django's
/// `TextChoices` are choices-only (no DB check), so the stored value
/// may sit outside `AgentRunTrigger` (runner migration 0029) and
/// every read path must tolerate it.
#[derive(Debug, Clone, FromQueryResult)]
struct RunProjection {
    id: uuid::Uuid,
    workspace_id: uuid::Uuid,
    created_by_id: uuid::Uuid,
    pod_id: uuid::Uuid,
    pinned_runner_id: Option<uuid::Uuid>,
    work_item_id: Option<uuid::Uuid>,
    scheduler_binding_id: Option<uuid::Uuid>,
    status: String,
    executor_kind: String,
    dispatch_attempts: i32,
    cancel_requested_at: Option<DateTimeWithTimeZone>,
    cancel_reason: String,
    tool_plan: Value,
    prompt: String,
    trigger: String,
    lease_expires_at: Option<DateTimeWithTimeZone>,
    started_at: Option<DateTimeWithTimeZone>,
    llm_model: String,
    usage: Value,
    done_payload: Option<Value>,
    error_details: Value,
}

/// Map one lookup row onto the dispatch read shape. The strict
/// status/executor decode (unknown stored values fail loudly) is the
/// same rule the former `sqlx` row mapper applied.
fn map_run_projection(row: RunProjection) -> Result<AgentRun, sqlx::Error> {
    let status = AgentRunStatus::from_value(&row.status)
        .ok_or_else(|| decode_error("status", &row.status))?;
    let executor_kind = AgentExecutorKind::from_value(&row.executor_kind)
        .ok_or_else(|| decode_error("executor_kind", &row.executor_kind))?;
    Ok(AgentRun {
        id: row.id,
        workspace_id: row.workspace_id,
        created_by_id: row.created_by_id,
        pod_id: row.pod_id,
        pinned_runner_id: row.pinned_runner_id,
        work_item_id: row.work_item_id,
        scheduler_binding_id: row.scheduler_binding_id,
        status,
        executor_kind,
        dispatch_attempts: row.dispatch_attempts,
        cancel_requested_at: row
            .cancel_requested_at
            .map(|at| at.with_timezone(&chrono::Utc)),
        cancel_reason: row.cancel_reason,
        tool_plan: row.tool_plan,
        prompt: row.prompt,
        trigger: row.trigger,
        lease_expires_at: row
            .lease_expires_at
            .map(|at| at.with_timezone(&chrono::Utc)),
        started_at: row.started_at.map(|at| at.with_timezone(&chrono::Utc)),
        llm_model: row.llm_model,
        usage: row.usage,
        done_payload: row.done_payload,
        error_details: row.error_details,
    })
}

/// The newest run for the work item (`_active_run_for` when
/// `active_only`, else `_latest_prior_run`): the [`READ_COLUMNS`]
/// projection, newest-first, one row.
fn newest_run_statement(
    work_item_id: uuid::Uuid,
    active_only: bool,
) -> sea_orm::Select<agent_run::Entity> {
    let mut statement = agent_run::Entity::find()
        .select_only()
        .columns([
            agent_run::Column::Id,
            agent_run::Column::WorkspaceId,
            agent_run::Column::CreatedById,
            agent_run::Column::PodId,
            agent_run::Column::PinnedRunnerId,
            agent_run::Column::WorkItemId,
            agent_run::Column::SchedulerBindingId,
            agent_run::Column::Status,
            agent_run::Column::ExecutorKind,
            agent_run::Column::DispatchAttempts,
            agent_run::Column::CancelRequestedAt,
            agent_run::Column::CancelReason,
            agent_run::Column::ToolPlan,
            agent_run::Column::Prompt,
            agent_run::Column::Trigger,
            agent_run::Column::LeaseExpiresAt,
            agent_run::Column::StartedAt,
            agent_run::Column::LlmModel,
            agent_run::Column::Usage,
            agent_run::Column::DonePayload,
            agent_run::Column::ErrorDetails,
        ])
        .filter(agent_run::Column::WorkItemId.eq(work_item_id));
    if active_only {
        statement = statement.filter(
            agent_run::Column::Status.is_in(
                ACTIVE_STATUSES
                    .iter()
                    .map(|status| status.value().to_string())
                    .collect::<Vec<_>>(),
            ),
        );
    }
    statement
        .order_by_desc(agent_run::Column::CreatedAt)
        .limit(1)
}

/// Newest active run for the work item, or `None`
/// (`service.py:84-103`).
pub async fn active_run_for(
    db: &impl ConnectionTrait,
    work_item_id: uuid::Uuid,
) -> Result<Option<AgentRun>, sqlx::Error> {
    let row = newest_run_statement(work_item_id, true)
        .into_model::<RunProjection>()
        .one(db)
        .await
        .map_err(orm_tx::into_sqlx)?;
    row.map(map_run_projection).transpose()
}

/// Newest run for the work item regardless of status, or `None`
/// (`service.py:106-107`).
pub async fn latest_prior_run(
    db: &impl ConnectionTrait,
    work_item_id: uuid::Uuid,
) -> Result<Option<AgentRun>, sqlx::Error> {
    let row = newest_run_statement(work_item_id, false)
        .into_model::<RunProjection>()
        .one(db)
        .await
        .map_err(orm_tx::into_sqlx)?;
    row.map(map_run_projection).transpose()
}

/// State [`ingest_into_run`] re-reads: Python holds the run instance
/// in memory (`done_signal.py:141`), so it issues only the `UPDATE`;
/// the stateless port re-reads the decision columns (`error_details`
/// is merged, not overwritten — PDASHOSS01-187; `failure_reason` since
/// PDASHOSS01-183).
#[derive(Debug, Clone, FromQueryResult)]
struct IngestState {
    status: String,
    ended_at: Option<DateTimeWithTimeZone>,
    error_details: Value,
    failure_reason: String,
}

/// The pure half of [`ingest_into_run`]: the parsed signal (if any)
/// plus the columns the `UPDATE` writes. `failure_reason` is `Some`
/// exactly on the parse-error path.
#[derive(Debug, Clone, PartialEq)]
pub struct IngestPlan {
    pub signal: Option<DoneSignal>,
    pub status: AgentRunStatus,
    pub done_payload: Option<Value>,
    pub error_details: Value,
    pub failure_reason: Option<String>,
    pub ended_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// Decide the ingest outcome without touching the database
/// (`done_signal.py:153-181`).
///
/// * Parse error: `error` (the `message` key of `error_details`)
///   records `done-signal parse error: {exc}`,
///   `done_payload` is cleared, `ended_at` is stamped, and the status
///   becomes `FAILED` unless the run is already terminal (kept).
/// * `completed`/`blocked`/`noop`: payload stored, `error` cleared,
///   `ended_at` stamped; `noop` lands the run in `COMPLETED`.
/// * `paused`: non-terminal — `ended_at` keeps its previous value
///   (`NULL` in practice) so observability does not treat the row as
///   finished.
pub fn plan_ingest(
    current_status: AgentRunStatus,
    current_ended_at: Option<chrono::DateTime<chrono::Utc>>,
    current_error_details: &Value,
    current_failure_reason: &str,
    text: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> IngestPlan {
    let signal = match parse(text) {
        Err(err) => {
            let status = if is_terminal_status(current_status) {
                current_status
            } else {
                AgentRunStatus::Failed
            };
            let error = format!("done-signal parse error: {err}");
            let failure_reason =
                if status == AgentRunStatus::Failed && current_failure_reason.is_empty() {
                    opendash_types::runner_runs::classify_failure(&error, "", "")
                        .value()
                        .to_owned()
                } else {
                    current_failure_reason.to_owned()
                };
            return IngestPlan {
                signal: None,
                status,
                done_payload: None,
                error_details: merge_error_details(
                    current_error_details,
                    &[("error", Value::String(error))],
                ),
                failure_reason: Some(failure_reason),
                ended_at: Some(now),
            };
        }
        Ok(signal) => signal,
    };
    // The `elif` chain (`:165-179`): `parse` only returns the four
    // `VALID_STATUSES`, so the fall-through mirrors Python's implicit
    // no-`else` (status/ended_at untouched) and is unreachable.
    let (status, ended_at) = match signal.status.as_str() {
        "completed" => (AgentRunStatus::Completed, Some(now)),
        "blocked" => (AgentRunStatus::Blocked, Some(now)),
        "noop" => (AgentRunStatus::Completed, Some(now)),
        "paused" => (AgentRunStatus::PausedAwaitingInput, current_ended_at),
        _ => (current_status, current_ended_at),
    };
    IngestPlan {
        status,
        done_payload: Some(signal.payload.clone()),
        error_details: merge_error_details(
            current_error_details,
            &[("error", Value::String(String::new()))],
        ),
        failure_reason: None,
        ended_at,
        signal: Some(signal),
    }
}

/// Parse `text` and persist the normalized payload onto the run
/// (`done_signal.py:141-181`). Returns the parsed signal, or `None`
/// when the text had no usable fence (the run is then failed or
/// annotated per [`plan_ingest`]).
///
/// Takes a [`ConnectionTrait`] (the pool connection or a
/// transaction-held [`TxConn`](crate::orm_tx::TxConn)): the re-read
/// plus the write are two statements on one session.
pub async fn ingest_into_run(
    db: &impl ConnectionTrait,
    run_id: uuid::Uuid,
    text: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<DoneSignal>, sqlx::Error> {
    let state = agent_run::Entity::find_by_id(run_id)
        .select_only()
        .columns([
            agent_run::Column::Status,
            agent_run::Column::EndedAt,
            agent_run::Column::ErrorDetails,
            agent_run::Column::FailureReason,
        ])
        .into_model::<IngestState>()
        .one(db)
        .await
        .map_err(orm_tx::into_sqlx)?;
    // Python's `save()` on a deleted row would fall back to an
    // `INSERT`; that path is unreachable from live callers, so a
    // missing row surfaces as `RowNotFound` instead of recreating it.
    let Some(state) = state else {
        return Err(sqlx::Error::RowNotFound);
    };
    let current = AgentRunStatus::from_value(&state.status)
        .ok_or_else(|| decode_error("status", &state.status))?;
    let plan = plan_ingest(
        current,
        state.ended_at.map(|at| at.with_timezone(&chrono::Utc)),
        &state.error_details,
        &state.failure_reason,
        text,
        now,
    );
    let mut update = agent_run::Entity::update_many()
        .col_expr(agent_run::Column::Status, Expr::value(plan.status.value()))
        .col_expr(
            agent_run::Column::DonePayload,
            Expr::value(plan.done_payload.clone()),
        )
        .col_expr(
            agent_run::Column::ErrorDetails,
            Expr::value(plan.error_details.clone()),
        )
        .col_expr(
            agent_run::Column::EndedAt,
            Expr::value(plan.ended_at.map(|at| at.fixed_offset())),
        );
    if let Some(reason) = &plan.failure_reason {
        update = update.col_expr(
            agent_run::Column::FailureReason,
            Expr::value(reason.clone()),
        );
    }
    update
        .filter(agent_run::Column::Id.eq(run_id))
        .exec(db)
        .await
        .map_err(orm_tx::into_sqlx)?;
    Ok(plan.signal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner_runs::agent_run::{error_details_text, ERROR_DETAILS_MESSAGE};
    use sqlx::postgres::PgRow;
    use sqlx::Row;

    static ACTIVE_RUN_SQL_FIXTURE: &str =
        include_str!("../../../../fixtures/orchestration/fx02_reads/active_run.sql");
    static LATEST_PRIOR_RUN_SQL_FIXTURE: &str =
        include_str!("../../../../fixtures/orchestration/fx02_reads/latest_prior_run.sql");
    static INGEST_FIXTURE: &str =
        include_str!("../../../../fixtures/orchestration/fx02_reads/ingest.before_after.json");

    fn fixture_sql(raw: &str) -> String {
        let parsed: Value = serde_json::from_str(raw).expect("fixture parses");
        parsed["executed_sql"][0]["sql"]
            .as_str()
            .expect("executed_sql[0].sql")
            .to_string()
    }

    /// The `IN (...)` literal list from the fixture's `WHERE` clause.
    fn fixture_in_list(sql: &str) -> Vec<String> {
        let start = sql.find("IN (").expect("IN (") + 4;
        let end = sql[start..].find(')').expect(")") + start;
        sql[start..end]
            .split(", ")
            .map(|entry| entry.trim_matches('\'').to_string())
            .collect()
    }

    /// Row-selection tail (`WHERE` onward) reduced to predicate order +
    /// values: quotes, parens, whitespace and table prefixes stripped,
    /// the uuid literal / `$1` bind folded to `X`. The `IN` contents are
    /// pinned separately (order-sensitive) by
    /// `active_statuses_match_fixture_in_list_in_order`.
    fn squashed_tail(sql: &str, literal_style: LiteralStyle) -> String {
        let mut tail = sql[sql.find("WHERE").expect("WHERE")..].to_string();
        match literal_style {
            LiteralStyle::Fixture => {
                let start = tail.find('\'').expect("uuid literal");
                let end = tail.find("::uuid").expect("uuid cast") + "::uuid".len();
                tail.replace_range(start..end, "X");
            }
            LiteralStyle::Bind => {
                tail = tail.replace("$1", "X");
            }
        }
        tail.replace('"', "")
            .replace("agent_run.", "")
            .replace(['(', ')', ' '], "")
    }

    enum LiteralStyle {
        Fixture,
        Bind,
    }

    #[test]
    fn active_statuses_match_fixture_in_list_in_order() {
        let sql = fixture_sql(ACTIVE_RUN_SQL_FIXTURE);
        let expected = fixture_in_list(&sql);
        let actual: Vec<String> = ACTIVE_STATUSES
            .iter()
            .map(|status| status.value().to_string())
            .collect();
        assert_eq!(actual, expected);
        assert_eq!(actual.len(), 7);
    }

    #[test]
    fn active_run_sql_projects_dispatch_columns_with_fixture_tail() {
        let sql = active_run_sql();
        let columns: Vec<String> = READ_COLUMNS.iter().map(|name| name.to_string()).collect();
        assert_eq!(columns.len(), 21);
        assert!(sql.starts_with(&format!(
            "SELECT {} FROM agent_run WHERE ",
            columns.join(", ")
        )));
        assert!(sql.contains(&format!(
            "status IN ({})",
            ACTIVE_STATUSES
                .iter()
                .map(|status| format!("'{status}'"))
                .collect::<Vec<_>>()
                .join(", ")
        )));
        assert!(sql.ends_with("ORDER BY created_at DESC LIMIT 1"));
        // Same row-selection tail as Django, modulo quoted idents and `$1`.
        let fixture = fixture_sql(ACTIVE_RUN_SQL_FIXTURE);
        assert_eq!(
            squashed_tail(&sql, LiteralStyle::Bind),
            squashed_tail(&fixture, LiteralStyle::Fixture)
        );
    }

    #[test]
    fn latest_prior_run_sql_matches_fixture_tail() {
        let sql = latest_prior_run_sql();
        assert!(sql.starts_with(&format!(
            "SELECT {} FROM agent_run WHERE ",
            READ_COLUMNS.join(", ")
        )));
        assert!(!sql.contains("status IN"));
        assert!(sql.ends_with("ORDER BY created_at DESC LIMIT 1"));
        let fixture = fixture_sql(LATEST_PRIOR_RUN_SQL_FIXTURE);
        assert_eq!(
            squashed_tail(&sql, LiteralStyle::Bind),
            squashed_tail(&fixture, LiteralStyle::Fixture)
        );
    }

    #[test]
    fn terminal_set_matches_runner_model() {
        // `runner/models.py:1137-1145` (terminal) and `:1146-1159`
        // (active); paused is in neither set.
        let terminal = [
            AgentRunStatus::Completed,
            AgentRunStatus::Failed,
            AgentRunStatus::Cancelled,
            AgentRunStatus::Blocked,
            AgentRunStatus::Refused,
        ];
        for status in terminal {
            assert!(is_terminal_status(status), "{status} is terminal");
        }
        for status in ACTIVE_STATUSES {
            assert!(!is_terminal_status(*status), "{status} is not terminal");
        }
        assert!(!is_terminal_status(AgentRunStatus::PausedAwaitingInput));
    }

    /// Paused runs keep their prior `ended_at` verbatim — the
    /// fixture only pins the `NULL` before-value, but Python writes
    /// back whatever the instance holds (`:175-180` never assigns
    /// `ended_at`).
    #[test]
    fn plan_ingest_paused_keeps_prior_ended_at() {
        let now = fixture_time(&serde_json::json!("2026-10-03T12:00:00+00:00")).expect("T0");
        let prior = fixture_time(&serde_json::json!("2026-10-02T08:00:00+00:00")).expect("prior");
        let plan = plan_ingest(
            AgentRunStatus::Running,
            Some(prior),
            &serde_json::json!({}),
            "",
            "x\n```pi-dash-done\n{\"status\": \"paused\", \"autonomy\": {\"question_for_human\": \"q?\"}}\n```\n",
            now,
        );
        assert_eq!(plan.status, AgentRunStatus::PausedAwaitingInput);
        assert_eq!(plan.ended_at, Some(prior));
        assert_eq!(plan.error_details, serde_json::json!({}));
    }

    fn ingest_cases() -> Value {
        let parsed: Value = serde_json::from_str(INGEST_FIXTURE).expect("fixture parses");
        parsed["cases"].clone()
    }

    fn fixture_time(value: &Value) -> Option<chrono::DateTime<chrono::Utc>> {
        value.as_str().map(|raw| {
            raw.parse::<chrono::DateTime<chrono::Utc>>()
                .expect("fixture timestamp parses")
        })
    }

    /// Every ingest case replays: same returned signal, same four
    /// written columns as the fixture's before/after rows.
    #[test]
    fn plan_ingest_replays_all_six_fixture_cases() {
        let now = fixture_time(&serde_json::json!("2026-10-03T12:00:00+00:00")).expect("T0");
        for case in ingest_cases().as_array().expect("cases") {
            let name = case["name"].as_str().expect("name");
            let before_status = AgentRunStatus::from_value(
                case["before"]["status"].as_str().expect("before.status"),
            )
            .expect("known status");
            let plan = plan_ingest(
                before_status,
                fixture_time(&case["before"]["ended_at"]),
                &case["before"]["error_details"],
                case["before"]
                    .get("failure_reason")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or(""),
                case["input_text"].as_str().expect("input_text"),
                now,
            );
            match &case["returned"] {
                Value::Null => assert_eq!(plan.signal, None, "{name}: no signal"),
                returned => {
                    let signal = plan.signal.as_ref().expect("{name}: signal");
                    assert_eq!(signal.status, returned["status"], "{name}: status");
                    assert_eq!(signal.payload, returned["payload"], "{name}: payload");
                }
            }
            assert_eq!(
                plan.status.value(),
                case["after"]["status"],
                "{name}: status"
            );
            let expected_payload = if case["after"]["done_payload"].is_null() {
                None
            } else {
                Some(case["after"]["done_payload"].clone())
            };
            assert_eq!(plan.done_payload, expected_payload, "{name}: done_payload");
            assert_eq!(
                plan.error_details, case["after"]["error_details"],
                "{name}: error_details"
            );
            // PDASHOSS01-183: `Some` exactly on the parse-error path
            // (the classified reason, or the kept current value when
            // the status was already terminal).
            if plan.signal.is_none() {
                assert!(plan.failure_reason.is_some(), "{name}: failure_reason");
            } else {
                assert_eq!(plan.failure_reason, None, "{name}: no failure_reason");
            }
            assert_eq!(
                plan.ended_at,
                fixture_time(&case["after"]["ended_at"]),
                "{name}: ended_at"
            );
        }
    }

    // -- live scratch-DB tests (env-gated) -------------------------------

    /// Scratch Postgres for the Done-when row replay. Unset (plain
    /// `cargo test`) skips these; CI sets no database either, so the
    /// suite stays green offline. Run with e.g.
    /// `export DATABASE_URL=postgresql://127.0.0.1:55432/pidash_554_scratch`
    /// for the real check.
    async fn scratch_pool() -> Option<sqlx::PgPool> {
        match std::env::var("DATABASE_URL") {
            Ok(url) => Some(
                sqlx::PgPool::connect(&url)
                    .await
                    .expect("connect to scratch DATABASE_URL"),
            ),
            Err(_) => {
                eprintln!("skipping live-db test: DATABASE_URL is not set");
                None
            }
        }
    }

    /// Temp `agent_run`: the 21 dispatch columns plus `ended_at` (the
    /// ingest re-read) and `created_at` (the ordering key).
    const LIVE_DDL: &str = "CREATE TEMPORARY TABLE agent_run (
        id UUID PRIMARY KEY, workspace_id UUID NOT NULL, created_by_id UUID NOT NULL,
        pod_id UUID NOT NULL, pinned_runner_id UUID, work_item_id UUID,
        scheduler_binding_id UUID, status TEXT NOT NULL, executor_kind TEXT NOT NULL,
        dispatch_attempts INTEGER NOT NULL, cancel_requested_at TIMESTAMPTZ,
        cancel_reason TEXT NOT NULL, tool_plan JSONB NOT NULL,
        prompt TEXT NOT NULL, trigger TEXT NOT NULL, lease_expires_at TIMESTAMPTZ,
        started_at TIMESTAMPTZ, llm_model TEXT NOT NULL, usage JSONB NOT NULL,
        done_payload JSONB, error_details JSONB NOT NULL, ended_at TIMESTAMPTZ,
        created_at TIMESTAMPTZ NOT NULL)";

    async fn live_tx(pool: &sqlx::PgPool) -> sqlx::Transaction<'_, sqlx::Postgres> {
        let mut tx = pool.begin().await.expect("begin scratch tx");
        sqlx::query(LIVE_DDL)
            .execute(&mut *tx)
            .await
            .expect("create temp agent_run");
        tx
    }

    fn live_uuid(n: u32) -> uuid::Uuid {
        uuid::Uuid::parse_str(&format!("11111111-2222-3333-4444-{n:012}")).expect("fixed uuid")
    }

    fn live_time(minute: u32) -> chrono::DateTime<chrono::Utc> {
        format!("2026-10-03T11:{minute:02}:00+00:00")
            .parse()
            .expect("fixed time")
    }

    /// Seed one run; returns its id.
    async fn seed_run(
        conn: &mut sqlx::PgConnection,
        tag: u32,
        work_item: uuid::Uuid,
        status: &str,
        created_at: chrono::DateTime<chrono::Utc>,
    ) -> uuid::Uuid {
        let id = live_uuid(tag);
        sqlx::query(
            "INSERT INTO agent_run (id, workspace_id, created_by_id, pod_id, work_item_id,
             status, executor_kind, dispatch_attempts, cancel_reason, tool_plan,
             prompt, trigger, llm_model, usage, error_details, created_at)
             VALUES ($1, $2, $2, $2, $3, $4, 'local_runner', 0, '', '{}', '', 'direct',
             '', '{}', '{}', $5)",
        )
        .bind(id)
        .bind(live_uuid(9000 + tag))
        .bind(work_item)
        .bind(status)
        .bind(created_at)
        .execute(&mut *conn)
        .await
        .expect("seed run");
        id
    }

    /// `active_run.rows.json` replay: each of the 7 active statuses
    /// resolves on its own issue; the terminal-newest, paused-only and
    /// empty issues resolve per the fixture.
    #[tokio::test]
    async fn live_lookup_matrix_replays_fixture() {
        let Some(pool) = scratch_pool().await else {
            return;
        };
        let mut tx = live_tx(&pool).await;
        for (index, status) in [
            "queued",
            "assigned",
            "waiting_for_worktree",
            "running",
            "cancel_requested",
            "awaiting_approval",
            "awaiting_reauth",
        ]
        .iter()
        .enumerate()
        {
            let issue = live_uuid(3100 + index as u32);
            let id = seed_run(
                &mut tx,
                4001 + index as u32,
                issue,
                status,
                live_time(50 + index as u32),
            )
            .await;
            let active = active_run_for(&crate::orm_tx::TxConn::new(&mut tx), issue)
                .await
                .expect("active lookup")
                .expect("one active run");
            assert_eq!(active.id, id);
            assert_eq!(active.status.value(), *status);
            let latest = latest_prior_run(&crate::orm_tx::TxConn::new(&mut tx), issue)
                .await
                .expect("latest lookup");
            assert_eq!(latest.map(|run| run.id), Some(id));
        }
        // Terminal-newest issue: active skips the newer terminal row.
        let term_issue = live_uuid(3110);
        seed_run(&mut tx, 4010, term_issue, "queued", live_time(10)).await;
        seed_run(&mut tx, 4011, term_issue, "failed", live_time(9)).await;
        let newest = seed_run(&mut tx, 4012, term_issue, "completed", live_time(30)).await;
        let active = active_run_for(&crate::orm_tx::TxConn::new(&mut tx), term_issue)
            .await
            .expect("active lookup");
        assert_eq!(active.map(|run| run.id), Some(live_uuid(4010)));
        let latest = latest_prior_run(&crate::orm_tx::TxConn::new(&mut tx), term_issue)
            .await
            .expect("latest lookup");
        assert_eq!(latest.map(|run| run.id), Some(newest));
        // Paused-only issue: no active run, latest is the paused row.
        let paused_issue = live_uuid(3120);
        let paused = seed_run(
            &mut tx,
            4013,
            paused_issue,
            "paused_awaiting_input",
            live_time(30),
        )
        .await;
        assert!(
            active_run_for(&crate::orm_tx::TxConn::new(&mut tx), paused_issue)
                .await
                .expect("active lookup")
                .is_none()
        );
        let latest = latest_prior_run(&crate::orm_tx::TxConn::new(&mut tx), paused_issue)
            .await
            .expect("latest lookup");
        assert_eq!(latest.map(|run| run.id), Some(paused));
        // Empty issue: both lookups are `None`.
        let empty_issue = live_uuid(3130);
        assert!(
            active_run_for(&crate::orm_tx::TxConn::new(&mut tx), empty_issue)
                .await
                .expect("active lookup")
                .is_none()
        );
        assert!(
            latest_prior_run(&crate::orm_tx::TxConn::new(&mut tx), empty_issue)
                .await
                .expect("latest lookup")
                .is_none()
        );
    }

    /// Unknown stored status / executor values fail the mapping
    /// loudly instead of silently defaulting. (The unfiltered lookup
    /// reads them: the active lookup's `IN` list would simply not
    /// match.) The trigger is exempt: it rides through unparsed (see
    /// the next test).
    #[tokio::test]
    async fn live_unknown_status_value_is_a_decode_error() {
        let Some(pool) = scratch_pool().await else {
            return;
        };
        let mut tx = live_tx(&pool).await;
        let issue = live_uuid(3200);
        seed_run(&mut tx, 4020, issue, "bogus", live_time(30)).await;
        let err = latest_prior_run(&crate::orm_tx::TxConn::new(&mut tx), issue)
            .await
            .expect_err("bogus status fails");
        assert!(matches!(err, sqlx::Error::Decode(_)), "got {err:?}");
        // Same for the remaining mapped enum.
        let kind_issue = live_uuid(3202);
        let kind_run = seed_run(&mut tx, 4022, kind_issue, "queued", live_time(32)).await;
        sqlx::query("UPDATE agent_run SET executor_kind = 'bogus' WHERE id = $1")
            .bind(kind_run)
            .execute(&mut *tx)
            .await
            .expect("stage bogus kind");
        let err = latest_prior_run(&crate::orm_tx::TxConn::new(&mut tx), kind_issue)
            .await
            .expect_err("bogus kind fails");
        assert!(matches!(err, sqlx::Error::Decode(_)), "got {err:?}");
    }

    /// Unknown stored trigger values ride through verbatim: Django's
    /// `TextChoices` are choices-only (no DB check), so legacy rows
    /// (runner migration 0029 kept `blocker_completed` values) and
    /// hand-written rows (the contract harness seeds `human`) must
    /// read back instead of failing to decode.
    #[tokio::test]
    async fn live_unknown_trigger_values_carry_raw() {
        let Some(pool) = scratch_pool().await else {
            return;
        };
        let mut tx = live_tx(&pool).await;
        for (index, trigger) in ["human", "blocker_completed", "tick"].iter().enumerate() {
            let issue = live_uuid(3210 + index as u32);
            let id = seed_run(
                &mut tx,
                4040 + index as u32,
                issue,
                "running",
                live_time(30),
            )
            .await;
            sqlx::query("UPDATE agent_run SET trigger = $1 WHERE id = $2")
                .bind(*trigger)
                .bind(id)
                .execute(&mut *tx)
                .await
                .expect("stage trigger");
            let active = active_run_for(&crate::orm_tx::TxConn::new(&mut tx), issue)
                .await
                .expect("active read tolerates unknown trigger")
                .expect("one active run");
            assert_eq!(active.id, id);
            assert_eq!(active.trigger, *trigger);
            let latest = latest_prior_run(&crate::orm_tx::TxConn::new(&mut tx), issue)
                .await
                .expect("latest read tolerates unknown trigger")
                .expect("one run");
            assert_eq!(latest.trigger, *trigger);
        }
    }

    /// `ingest.before_after.json` replay against live rows: completed
    /// (payload + cleared error + stamped end), paused (`ended_at`
    /// stays `NULL`), parse-error on a running row (`FAILED` + error
    /// text), parse-error on a terminal row (status kept).
    #[tokio::test]
    async fn live_ingest_roundtrip_replays_fixture() {
        let Some(pool) = scratch_pool().await else {
            return;
        };
        let mut tx = live_tx(&pool).await;
        let now = fixture_time(&serde_json::json!("2026-10-03T12:00:00+00:00")).expect("T0");
        let completed_text = "some agent chatter\n```pi-dash-done\n{\"status\": \"completed\", \"summary\": \"did the thing\"}\n```\n";
        let paused_text = "some agent chatter\n```pi-dash-done\n{\"status\": \"paused\", \"autonomy\": {\"question_for_human\": \"which approach?\"}}\n```\n";

        // Completed path.
        let issue = live_uuid(3300);
        let run = seed_run(&mut tx, 4030, issue, "running", live_time(30)).await;
        sqlx::query(
            "UPDATE agent_run SET error_details = '{\"code\": \"kept\", \"message\": \"prior error\"}' WHERE id = $1",
        )
            .bind(run)
            .execute(&mut *tx)
            .await
            .expect("stage prior error");
        let signal = ingest_into_run(
            &crate::orm_tx::TxConn::new(&mut tx),
            run,
            completed_text,
            now,
        )
        .await
        .expect("ingest completed");
        assert_eq!(
            signal.map(|signal| signal.status),
            Some("completed".to_string())
        );
        let row: PgRow = sqlx::query(
            "SELECT status, done_payload, error_details, ended_at FROM agent_run WHERE id = $1",
        )
        .bind(run)
        .fetch_one(&mut *tx)
        .await
        .expect("read back");
        let status: String = row.try_get("status").expect("status");
        let error_details: Value = row.try_get("error_details").expect("error_details");
        let ended_at: Option<chrono::DateTime<chrono::Utc>> =
            row.try_get("ended_at").expect("ended_at");
        let payload: Value = row.try_get("done_payload").expect("payload");
        assert_eq!(status, "completed");
        // The cleared message drops its key; the unrelated code survives
        // the merge.
        assert_eq!(error_details, serde_json::json!({"code": "kept"}));
        assert_eq!(ended_at, Some(now));
        assert_eq!(payload["status"], Value::String("completed".to_string()));
        assert_eq!(
            payload["summary"],
            Value::String("did the thing".to_string())
        );

        // Paused path: `ended_at` stays `NULL`.
        let paused_issue = live_uuid(3301);
        let paused_run = seed_run(&mut tx, 4031, paused_issue, "running", live_time(31)).await;
        let signal = ingest_into_run(
            &crate::orm_tx::TxConn::new(&mut tx),
            paused_run,
            paused_text,
            now,
        )
        .await
        .expect("ingest paused");
        assert_eq!(
            signal.map(|signal| signal.status),
            Some("paused".to_string())
        );
        let row: PgRow = sqlx::query("SELECT status, ended_at FROM agent_run WHERE id = $1")
            .bind(paused_run)
            .fetch_one(&mut *tx)
            .await
            .expect("read back");
        let status: String = row.try_get("status").expect("status");
        let ended_at: Option<chrono::DateTime<chrono::Utc>> =
            row.try_get("ended_at").expect("ended_at");
        assert_eq!(status, "paused_awaiting_input");
        assert_eq!(ended_at, None);

        // Parse-error on a non-terminal row: `FAILED` + error text.
        let failing = seed_run(&mut tx, 4032, live_uuid(3302), "running", live_time(32)).await;
        let signal = ingest_into_run(
            &crate::orm_tx::TxConn::new(&mut tx),
            failing,
            "no fence here",
            now,
        )
        .await
        .expect("ingest parse error");
        assert_eq!(signal, None);
        let row: PgRow = sqlx::query(
            "SELECT status, done_payload, error_details, ended_at FROM agent_run WHERE id = $1",
        )
        .bind(failing)
        .fetch_one(&mut *tx)
        .await
        .expect("read back");
        let status: String = row.try_get("status").expect("status");
        let error_details: Value = row.try_get("error_details").expect("error_details");
        let ended_at: Option<chrono::DateTime<chrono::Utc>> =
            row.try_get("ended_at").expect("ended_at");
        let payload: Option<Value> = row.try_get("done_payload").expect("payload");
        assert_eq!(status, "failed");
        assert_eq!(
            error_details_text(&error_details, ERROR_DETAILS_MESSAGE),
            "done-signal parse error: no pi-dash-done fenced block found"
        );
        assert_eq!(ended_at, Some(now));
        assert_eq!(payload, None);

        // Parse-error on a terminal row: status kept, error recorded.
        let kept = seed_run(&mut tx, 4033, live_uuid(3303), "completed", live_time(33)).await;
        let signal = ingest_into_run(
            &crate::orm_tx::TxConn::new(&mut tx),
            kept,
            "no fence here",
            now,
        )
        .await
        .expect("ingest parse error");
        assert_eq!(signal, None);
        let row: PgRow =
            sqlx::query("SELECT status, error_details, ended_at FROM agent_run WHERE id = $1")
                .bind(kept)
                .fetch_one(&mut *tx)
                .await
                .expect("read back");
        let status: String = row.try_get("status").expect("status");
        assert_eq!(status, "completed");
        let ended_at: Option<chrono::DateTime<chrono::Utc>> =
            row.try_get("ended_at").expect("ended_at");
        assert_eq!(ended_at, Some(now));
    }

    /// Ingesting into a missing run is `RowNotFound` (Python's
    /// `save()`-then-`INSERT` fallback is unreachable from live
    /// callers and deliberately not recreated).
    #[tokio::test]
    async fn live_ingest_missing_run_is_not_found() {
        let Some(pool) = scratch_pool().await else {
            return;
        };
        let mut tx = live_tx(&pool).await;
        let now = fixture_time(&serde_json::json!("2026-10-03T12:00:00+00:00")).expect("T0");
        let err = ingest_into_run(
            &crate::orm_tx::TxConn::new(&mut tx),
            live_uuid(9999),
            "no fence here",
            now,
        )
        .await
        .expect_err("missing run fails");
        assert!(matches!(err, sqlx::Error::RowNotFound), "got {err:?}");
    }
}

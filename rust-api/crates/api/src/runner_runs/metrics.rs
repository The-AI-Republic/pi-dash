//! Runner Prometheus metrics (D-15, stage 5, PIDASHCONV-542).
//!
//! Ports `apps/api/pi_dash/runner/views/metrics.py:1-105`
//! (`GET /api/v1/runner/metrics/`, [`metrics`]): six point-in-time
//! gauges plus the `open_dash_runs_failed_by_reason{reason}` family
//! (PDASHOSS01-183) rendered by hand in Prometheus text format. AllowAny with no
//! auth classes — the handler never touches the session — and the
//! response bypasses JSON rendering (`text/plain; version=0.0.4`).
//! Fully owned.

use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::Response;
use sea_orm::sea_query::{Asterisk, Expr, Func};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};

use opendash_db::entity as orm;
use opendash_db::pool::sea_orm_connection;
use opendash_types::runner_runs::{AgentRunStatus, ApprovalStatus};

use super::{pool_of, view_response, ALLOW_RUNNER_METRICS};
use crate::state::AppState;
use opendash_compat::response::server_error;

/// Exact content type (`metrics.py:105`): scrapers require it.
pub const METRICS_CONTENT_TYPE: &str = "text/plain; version=0.0.4";

/// In-flight run statuses (`ACTIVE_RUN_STATUSES`, `metrics.py:40-46`).
/// Note `queued` is NOT active here.
pub const ACTIVE_RUN_STATUSES: [&str; 5] = [
    "assigned",
    "running",
    "cancel_requested",
    "awaiting_approval",
    "awaiting_reauth",
];

/// Runner status counts with the per-status paused count
/// (`values("status").annotate(c=Count("id"), paused=Count("id",
/// filter=Q(paused_at__isnull=False, revoked_at__isnull=True)))`,
/// `09738d222` adds the `paused` arm). The filtered count is
/// `COUNT(CASE WHEN .. THEN id END)` — the same non-null count as
/// Django's `FILTER (WHERE ..)` rendering.
pub fn runner_status_counts_select(
) -> sea_orm::Selector<sea_orm::SelectGetableTuple<(String, i64, i64)>> {
    use orm::runner::{Column, Entity};
    let paused = Expr::col((Entity, Column::PausedAt))
        .is_not_null()
        .and(Expr::col((Entity, Column::RevokedAt)).is_null());
    Entity::find()
        .select_only()
        .column(Column::Status)
        .column_as(Expr::col((Entity, Column::Id)).count(), "c")
        .expr_as(
            Func::count(Expr::case(paused, Expr::col((Entity, Column::Id)))),
            "paused",
        )
        .group_by(Column::Status)
        .into_tuple::<(String, i64, i64)>()
}

/// In-flight run count over the [`ACTIVE_RUN_STATUSES`].
pub fn active_runs_count_select() -> sea_orm::Selector<sea_orm::SelectGetableTuple<i64>> {
    use orm::agent_run::{Column, Entity};
    Entity::find()
        .select_only()
        .expr_as(Func::count(Expr::col(Asterisk)), "count")
        .filter(Column::Status.is_in(ACTIVE_RUN_STATUSES))
        .into_tuple::<i64>()
}

/// Pending-approval count.
pub fn pending_approvals_count_select() -> sea_orm::Selector<sea_orm::SelectGetableTuple<i64>> {
    use orm::agent_run_approval::{Column, Entity};
    Entity::find()
        .select_only()
        .expr_as(Func::count(Expr::col(Asterisk)), "count")
        .filter(Column::Status.eq(ApprovalStatus::Pending.value()))
        .into_tuple::<i64>()
}

/// FAILED-run counts per canonical `failure_reason` (`metrics.py`,
/// PDASHOSS01-183): `filter(status=FAILED).exclude(failure_reason="")
/// .values_list("failure_reason").annotate(Count("id"))` — rows that
/// predate the taxonomy backfill (blank reason) are omitted. Sorted by
/// the caller (Python `sorted()` over the tuples).
pub fn failed_by_reason_counts_sql() -> String {
    r#"SELECT "agent_run"."failure_reason", COUNT("agent_run"."id") FROM "agent_run" WHERE ("agent_run"."status" = 'failed' AND NOT ("agent_run"."failure_reason" = '')) GROUP BY "agent_run"."failure_reason""#
        .to_owned()
}

/// SeaORM twin of [`failed_by_reason_counts_sql`]: the `(reason, count)`
/// rows the `open_dash_runs_failed_by_reason` gauge renders.
pub fn failed_by_reason_counts_select(
) -> sea_orm::Selector<sea_orm::SelectGetableTuple<(String, i64)>> {
    use orm::agent_run::{Column, Entity};
    Entity::find()
        .select_only()
        .column(Column::FailureReason)
        .expr_as(Func::count(Expr::col(Column::Id)), "c")
        .filter(Column::Status.eq(AgentRunStatus::Failed.value()))
        .filter(Column::FailureReason.ne(""))
        .group_by(Column::FailureReason)
        .into_tuple::<(String, i64)>()
}

/// One gauge family with a single label (`_labeled_gauge`, `metrics.py`):
/// `rows` are `(label_key, label_value, value)`; label values escaped per
/// the Prometheus text format (`\` then `"`). An empty `rows` still
/// renders the `HELP`/`TYPE` header.
pub fn labeled_gauge(name: &str, help: &str, rows: &[(&str, &str, i64)]) -> String {
    let mut lines = vec![
        format!("# HELP {name} {help}"),
        format!("# TYPE {name} gauge"),
    ];
    for (key, value, count) in rows {
        let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
        lines.push(format!("{name}{{{key}=\"{escaped}\"}} {count}"));
    }
    lines.join("\n") + "\n"
}

/// One gauge block (`_gauge`, `metrics.py:49-54`).
pub fn gauge(name: &str, help: &str, value: i64) -> String {
    format!("# HELP {name} {help}\n# TYPE {name} gauge\n{name} {value}\n")
}

/// The metrics body (`metrics.py:78-104`), in source order.
/// `online` is already net of paused runners (`09738d222`); `paused`
/// counts non-revoked paused runners in any connectivity state;
/// `failed_by_reason` is the sorted `(reason, count)` list.
pub fn metrics_body(
    online: i64,
    busy: i64,
    offline: i64,
    paused: i64,
    active_runs: i64,
    pending_approvals: i64,
    failed_by_reason: &[(String, i64)],
) -> String {
    let reason_rows: Vec<(&str, &str, i64)> = failed_by_reason
        .iter()
        .map(|(reason, count)| ("reason", reason.as_str(), *count))
        .collect();
    [
        gauge(
            "open_dash_runner_online",
            "Runners online and accepting work (excludes paused).",
            online,
        ),
        gauge(
            "open_dash_runner_busy",
            "Runners currently executing a run.",
            busy,
        ),
        gauge(
            "open_dash_runner_offline",
            "Runners that have dropped their heartbeat (excludes revoked).",
            offline,
        ),
        gauge(
            "open_dash_runner_paused",
            "Non-revoked runners paused by an operator, in any connectivity state.",
            paused,
        ),
        gauge(
            "open_dash_runs_active",
            "AgentRuns in an in-flight status.",
            active_runs,
        ),
        gauge(
            "open_dash_approvals_pending",
            "ApprovalRequests waiting for a decision.",
            pending_approvals,
        ),
        labeled_gauge(
            "open_dash_runs_failed_by_reason",
            "FAILED AgentRuns per canonical failure_reason.",
            &reason_rows,
        ),
    ]
    .concat()
}

/// `GET /api/v1/runner/metrics/`: the gauges as `text/plain`.
/// AllowAny — no session lookup at all (`authentication_classes = []`).
pub async fn metrics(State(state): State<AppState>) -> Response {
    view_response(metrics_inner(State(state)).await, ALLOW_RUNNER_METRICS)
}

async fn metrics_inner(State(state): State<AppState>) -> Response {
    let pool = match pool_of(&state) {
        Ok(pool) => pool,
        Err(response) => return response,
    };
    let db = sea_orm_connection(pool);
    let status_rows: Vec<(String, i64, i64)> = match runner_status_counts_select().all(&db).await {
        Ok(rows) => rows,
        Err(_) => return server_error(),
    };
    let mut online = 0;
    let mut busy = 0;
    let mut offline = 0;
    let mut paused = 0;
    for (status, count, paused_count) in status_rows {
        // The paused gauge sums every status group (`metrics.py:78`); the
        // COUNT filter already excludes revoked runners.
        paused += paused_count;
        // Revoked runners are retired, not a health signal: counted in
        // their own group and ignored here (`metrics.py:14-15`).
        match status.as_str() {
            // The online gauge nets out paused-ONLINE runners
            // (`metrics.py:79-80`, `09738d222`); busy/offline keep
            // their raw counts, as in Python.
            "online" => online = count - paused_count,
            "busy" => busy = count,
            "offline" => offline = count,
            _ => {}
        }
    }
    let active_runs: i64 = match active_runs_count_select().one(&db).await {
        Ok(Some(count)) => count,
        Ok(None) | Err(_) => return server_error(),
    };
    let pending_approvals: i64 = match pending_approvals_count_select().one(&db).await {
        Ok(Some(count)) => count,
        Ok(None) | Err(_) => return server_error(),
    };
    let mut failed_by_reason: Vec<(String, i64)> =
        match failed_by_reason_counts_select().all(&db).await {
            Ok(rows) => rows,
            Err(_) => return server_error(),
        };
    // Python `sorted()` over `(reason, count)` tuples.
    failed_by_reason.sort();
    let body = metrics_body(
        online,
        busy,
        offline,
        paused,
        active_runs,
        pending_approvals,
        &failed_by_reason,
    );
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, METRICS_CONTENT_TYPE)
        .body(axum::body::Body::from(body))
        .expect("metrics response")
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendash_types::runner_runs::AgentRunStatus;
    use serde_json::Value;

    fn fx08() -> Value {
        let raw =
            include_str!("../../../../fixtures/runner_runs/fx-run-08-handlers-web.golden.json");
        serde_json::from_str(raw).expect("valid fixture")
    }

    #[test]
    fn body_matches_fx08_byte_for_byte() {
        let fx = fx08();
        // Fixture rows: 1 online, 1 busy, 2 offline, 0 paused, 8 active,
        // 2 pending, no FAILED run with a stored reason (header-only family).
        let body = metrics_body(1, 1, 2, 0, 8, 2, &[]);
        assert_eq!(body, fx["metrics"]["body"].as_str().expect("body"));
        assert_eq!(
            METRICS_CONTENT_TYPE,
            fx["metrics"]["content_type"].as_str().expect("ct")
        );
        assert!(fx["metrics"]["auth_classes"]
            .as_array()
            .expect("auth")
            .is_empty());
        assert_eq!(
            fx["metrics"]["perm_classes"],
            serde_json::json!(["AllowAny"])
        );
    }

    #[test]
    fn failed_by_reason_family_renders_and_escapes() {
        let rows = vec![
            ("agent_error.provider_network".to_owned(), 4),
            ("timeout".to_owned(), 1),
        ];
        let body = metrics_body(0, 0, 0, 0, 0, 0, &rows);
        assert!(body.ends_with(
            "# HELP open_dash_runs_failed_by_reason FAILED AgentRuns per canonical failure_reason.\n\
             # TYPE open_dash_runs_failed_by_reason gauge\n\
             open_dash_runs_failed_by_reason{reason=\"agent_error.provider_network\"} 4\n\
             open_dash_runs_failed_by_reason{reason=\"timeout\"} 1\n"
        ));
        assert_eq!(
            labeled_gauge("g", "h", &[("reason", "a\"b\\c", 1)]),
            "# HELP g h\n# TYPE g gauge\ng{reason=\"a\\\"b\\\\c\"} 1\n"
        );
    }

    #[test]
    fn gauge_statement_shapes() {
        let counts = runner_status_counts_select()
            .into_statement(sea_orm::DbBackend::Postgres)
            .to_string();
        assert_eq!(
            counts,
            "SELECT \"runner\".\"status\", COUNT(\"runner\".\"id\") AS \"c\", \
             COUNT((CASE WHEN (\"runner\".\"paused_at\" IS NOT NULL AND \
             \"runner\".\"revoked_at\" IS NULL) THEN \"runner\".\"id\" END)) AS \"paused\" \
             FROM \"runner\" GROUP BY \"runner\".\"status\""
        );
        let active = active_runs_count_select()
            .into_statement(sea_orm::DbBackend::Postgres)
            .to_string();
        assert_eq!(
            active,
            "SELECT COUNT(*) AS \"count\" FROM \"agent_run\" WHERE \"agent_run\".\"status\" IN \
             ('assigned', 'running', 'cancel_requested', 'awaiting_approval', 'awaiting_reauth')"
        );
        let pending = pending_approvals_count_select()
            .into_statement(sea_orm::DbBackend::Postgres)
            .to_string();
        assert_eq!(
            pending,
            "SELECT COUNT(*) AS \"count\" FROM \"agent_run_approval\" WHERE \
             \"agent_run_approval\".\"status\" = 'pending'"
        );
    }

    #[test]
    fn active_statuses_match_source_tuple() {
        use AgentRunStatus::{
            Assigned, AwaitingApproval, AwaitingReauth, CancelRequested, Running,
        };
        assert_eq!(
            ACTIVE_RUN_STATUSES,
            [
                Assigned.value(),
                Running.value(),
                CancelRequested.value(),
                AwaitingApproval.value(),
                AwaitingReauth.value()
            ]
        );
    }
}

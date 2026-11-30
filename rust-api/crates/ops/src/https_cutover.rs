//! `https_cutover --yes` (PDASHOSS01-402): end every credential issued
//! while the instance served plain HTTP.
//!
//! Ports `apps/api/pi_dash/runner/management/commands/https_cutover.py`
//! and `runner/services/https_cutover.py`. Run once, after the instance
//! answers on its `https://` origin. Anything a client obtained before
//! that may have crossed the network in clear text, so it all stops
//! working:
//!
//! * browser sessions (everyone signs in again);
//! * pending approvals, and the runs waiting on them;
//! * machine tokens, engine credentials, unredeemed desktop hand-off codes
//!   and legacy per-runner refresh/access tokens;
//! * open runner and machine control sessions. Their long-polls are woken
//!   and answer `session_evicted`, and the runners go offline so the
//!   matcher hands them no work until their machine signs in again.
//!
//! Idempotent: a second run finds nothing left to revoke. Personal API
//! tokens are left alone (not on the issue's list).
//!
//! Output: one stdout line, Python's `json.dumps({"origin": …, **counts})`
//! bytes (`", "` / `": "` separators, ASCII-escaped strings). Refusals are
//! Django `CommandError`s: `CommandError: {msg}` on stderr, exit 1.

use chrono::{DateTime, Utc};
use clap::Args;
use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, Condition, EntityTrait, QueryFilter, QuerySelect};
use uuid::Uuid;

use pidash_db::entity::{
    agent_chat_approval, agent_run_approval, desktop_handoff_code, engine_credential,
    machine_session, machine_token, runner, runner_force_refresh, runner_session, sessions,
};
use pidash_db::orm_tx::TxConn;
use pidash_services::runner_runs::{finalization, SetValue};
use pidash_types::runner_runs::AgentRunStatus;

use crate::InstanceFailure;

/// Stored on revoked sessions, expired approvals and cancelled runs.
pub const REASON: &str = "https_cutover";

/// The engine-credential revoke reason (`EngineCredentialRevokeReason.SIGNED_OUT`).
const ENGINE_REVOKE_REASON: &str = "signed_out";

/// The cancelled run's `error` text (`https_cutover.py`).
const RUN_CANCEL_ERROR: &str = "approval request ended by the move to HTTPS";

/// `--yes` for `https_cutover`.
#[derive(Debug, Args)]
pub struct HttpsCutoverArgs {
    /// Confirm: every user and every computer has to sign in again.
    #[arg(long)]
    pub yes: bool,
}

/// What one cutover revoked, in the Django dataclass's field order (the
/// stdout JSON keeps it).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CutoverResult {
    pub browser_sessions_deleted: u64,
    pub approvals_expired: u64,
    pub runs_cancelled: u64,
    pub machine_tokens_revoked: u64,
    pub engine_credentials_revoked: u64,
    pub handoff_codes_expired: u64,
    pub legacy_runner_tokens_revoked: u64,
    pub runner_sessions_closed: u64,
    pub machine_sessions_closed: u64,
    pub runners_set_offline: u64,
}

impl CutoverResult {
    fn fields(&self) -> [(&'static str, u64); 10] {
        [
            ("browser_sessions_deleted", self.browser_sessions_deleted),
            ("approvals_expired", self.approvals_expired),
            ("runs_cancelled", self.runs_cancelled),
            ("machine_tokens_revoked", self.machine_tokens_revoked),
            (
                "engine_credentials_revoked",
                self.engine_credentials_revoked,
            ),
            ("handoff_codes_expired", self.handoff_codes_expired),
            (
                "legacy_runner_tokens_revoked",
                self.legacy_runner_tokens_revoked,
            ),
            ("runner_sessions_closed", self.runner_sessions_closed),
            ("machine_sessions_closed", self.machine_sessions_closed),
            ("runners_set_offline", self.runners_set_offline),
        ]
    }
}

/// The guard in `Command.handle`: the canonical origin must already be
/// `https://` (case-insensitive), then `--yes` must be given.
pub fn check_preconditions(web_url: Option<&str>, yes: bool) -> Result<String, String> {
    let origin = web_url.unwrap_or_default();
    if !origin.to_ascii_lowercase().starts_with("https://") {
        let shown = if origin.is_empty() { "(unset)" } else { origin };
        return Err(format!(
            "WEB_URL is {shown}; switch the instance to its https:// origin first, then run this."
        ));
    }
    if !yes {
        return Err(
            "This signs out every user and computer. Re-run with --yes to proceed.".to_owned(),
        );
    }
    Ok(origin.to_owned())
}

/// Python `json.dumps` string encoding (`ensure_ascii=True`).
fn py_json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (c as u32) > 0x7e => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The stdout line: `json.dumps({"origin": origin, **result.as_dict()})`.
pub fn render_summary(origin: &str, result: &CutoverResult) -> String {
    let mut line = format!("{{\"origin\": {}", py_json_string(origin));
    for (key, value) in result.fields() {
        line.push_str(&format!(", \"{key}\": {value}"));
    }
    line.push('}');
    line
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

fn fatal(error: impl std::fmt::Display) -> InstanceFailure {
    InstanceFailure::Fatal(error.to_string())
}

fn at(now: DateTime<Utc>) -> sea_orm::prelude::DateTimeWithTimeZone {
    now.into()
}

/// `https_cutover [--yes]`: guard, revoke, print the summary.
pub async fn run(args: HttpsCutoverArgs) -> Result<(), InstanceFailure> {
    let settings = pidash_db::config::Settings::from_env().map_err(fatal)?;
    let origin = check_preconditions(settings.urls.web_url.as_deref(), args.yes)
        .map_err(InstanceFailure::Command)?;
    let pool = crate::connect_primary().await?;
    let redis = pidash_db::redis::client_from_settings(&settings);
    let result = run_https_cutover(&pool, redis.as_ref(), &settings.runner, Utc::now())
        .await
        .map_err(fatal)?;
    crate::emit(&render_summary(&origin, &result));
    Ok(())
}

/// `run_https_cutover()`: one transaction for the session/token/runner
/// writes, then one per machine for the engine credential, one per run
/// for the cancellations, then the post-commit eviction signals.
pub async fn run_https_cutover(
    pool: &sqlx::PgPool,
    redis: Option<&redis::Client>,
    runner_settings: &pidash_db::config::RunnerSettings,
    now: DateTime<Utc>,
) -> Result<CutoverResult, BoxError> {
    let mut result = CutoverResult::default();

    let mut tx = pool.begin().await?;
    let (runner_sessions, machine_sessions) = {
        let conn = TxConn::new(&mut tx);
        result.browser_sessions_deleted = sessions::Entity::delete_many()
            .exec(&conn)
            .await?
            .rows_affected;
        result.machine_tokens_revoked = machine_token::Entity::update_many()
            .col_expr(machine_token::Column::RevokedAt, Expr::value(at(now)))
            .filter(machine_token::Column::RevokedAt.is_null())
            .exec(&conn)
            .await?
            .rows_affected;
        result.handoff_codes_expired = desktop_handoff_code::Entity::update_many()
            .col_expr(
                desktop_handoff_code::Column::ExpiresAt,
                Expr::value(at(now)),
            )
            .filter(desktop_handoff_code::Column::ConsumedAt.is_null())
            .filter(desktop_handoff_code::Column::ExpiresAt.gt(at(now)))
            .exec(&conn)
            .await?
            .rows_affected;
        result.legacy_runner_tokens_revoked = revoke_legacy_runner_tokens(&conn, now).await?;

        let runner_sessions: Vec<(Uuid, Uuid)> = runner_session::Entity::find()
            .filter(runner_session::Column::RevokedAt.is_null())
            .select_only()
            .column(runner_session::Column::Id)
            .column(runner_session::Column::RunnerId)
            .into_tuple()
            .all(&conn)
            .await?;
        if !runner_sessions.is_empty() {
            runner_session::Entity::update_many()
                .col_expr(runner_session::Column::RevokedAt, Expr::value(at(now)))
                .col_expr(runner_session::Column::RevokedReason, Expr::value(REASON))
                .filter(runner_session::Column::Id.is_in(runner_sessions.iter().map(|(id, _)| *id)))
                .exec(&conn)
                .await?;
        }
        result.runner_sessions_closed = runner_sessions.len() as u64;

        let machine_sessions: Vec<(Uuid, Uuid)> = machine_session::Entity::find()
            .filter(machine_session::Column::RevokedAt.is_null())
            .select_only()
            .column(machine_session::Column::Id)
            .column(machine_session::Column::DevMachineId)
            .into_tuple()
            .all(&conn)
            .await?;
        if !machine_sessions.is_empty() {
            machine_session::Entity::update_many()
                .col_expr(machine_session::Column::RevokedAt, Expr::value(at(now)))
                .col_expr(machine_session::Column::RevokedReason, Expr::value(REASON))
                .filter(
                    machine_session::Column::Id.is_in(machine_sessions.iter().map(|(id, _)| *id)),
                )
                .exec(&conn)
                .await?;
        }
        result.machine_sessions_closed = machine_sessions.len() as u64;

        // A runner without a live session must not be picked for new work.
        result.runners_set_offline = runner::Entity::update_many()
            .col_expr(runner::Column::Status, Expr::value("offline"))
            .filter(runner::Column::Status.is_in(["online", "busy"]))
            .exec(&conn)
            .await?
            .rows_affected;
        (runner_sessions, machine_sessions)
    };
    tx.commit().await?;

    // Each machine is updated on its own (sign-in state, pause).
    let machine_ids: Vec<Uuid> = engine_credential::Entity::find()
        .filter(engine_credential::Column::RevokedAt.is_null())
        .select_only()
        .column(engine_credential::Column::DevMachineId)
        .distinct()
        .into_tuple()
        .all(&pidash_db::pool::sea_orm_connection(pool))
        .await?;
    for machine_id in machine_ids {
        let mut tx = pool.begin().await?;
        let (revoked, effects) =
            pidash_services::domain::pidash_agent_credential::revoke_pidash_agent_credential(
                &TxConn::new(&mut tx),
                machine_id,
                ENGINE_REVOKE_REASON,
                now,
            )
            .await
            .map_err(|error| format!("engine credential revoke failed: {error:?}"))?;
        tx.commit().await?;
        if revoked {
            result.engine_credentials_revoked += 1;
        }
        // The pause flip's on-commit drains, like Django's.
        for pod_id in &effects.drain_pod_ids {
            let _ = pidash_services::runner_sessions::live_drains::drain_pod_by_id(
                pool,
                redis,
                runner_settings,
                *pod_id,
            )
            .await;
        }
        for runner_id in &effects.drain_runner_ids {
            let _ = pidash_services::runner_sessions::live_drains::drain_for_runner_by_id(
                pool,
                redis,
                runner_settings,
                *runner_id,
            )
            .await;
        }
    }

    let (expired, cancelled) = expire_pending_approvals(pool, now).await?;
    result.approvals_expired = expired;
    result.runs_cancelled = cancelled;

    wake_closed_sessions(redis, &runner_sessions, &machine_sessions).await;
    Ok(result)
}

/// Refresh tokens of pre-machine-token installs, and their access tokens.
///
/// Clearing both hashes stops refresh; a force-refresh row one
/// generation ahead makes every access token already minted fail
/// verification (`update_or_create`: an existing row keeps its
/// `created_at`).
async fn revoke_legacy_runner_tokens(
    conn: &TxConn<'_>,
    now: DateTime<Utc>,
) -> Result<u64, BoxError> {
    // `.exclude(refresh_token_hash="", previous_refresh_token_hash="")`.
    let legacy: Vec<(Uuid, i32)> = runner::Entity::find()
        .filter(
            Condition::all()
                .add(runner::Column::RefreshTokenHash.eq(""))
                .add(runner::Column::PreviousRefreshTokenHash.eq(""))
                .not(),
        )
        .select_only()
        .column(runner::Column::Id)
        .column(runner::Column::RefreshTokenGeneration)
        .into_tuple()
        .all(conn)
        .await?;
    for (runner_id, generation) in &legacy {
        let row = runner_force_refresh::ActiveModel {
            runner_id: sea_orm::Set(*runner_id),
            min_rtg: sea_orm::Set(generation + 1),
            reason: sea_orm::Set(REASON.to_owned()),
            created_at: sea_orm::Set(at(now)),
        };
        runner_force_refresh::Entity::insert(row)
            .on_conflict(
                sea_orm::sea_query::OnConflict::column(runner_force_refresh::Column::RunnerId)
                    .update_columns([
                        runner_force_refresh::Column::MinRtg,
                        runner_force_refresh::Column::Reason,
                    ])
                    .to_owned(),
            )
            .exec_without_returning(conn)
            .await?;
    }
    if !legacy.is_empty() {
        runner::Entity::update_many()
            .col_expr(runner::Column::RefreshTokenHash, Expr::value(""))
            .col_expr(runner::Column::PreviousRefreshTokenHash, Expr::value(""))
            .filter(runner::Column::Id.is_in(legacy.iter().map(|(id, _)| *id)))
            .exec(conn)
            .await?;
    }
    Ok(legacy.len() as u64)
}

/// Expire pending run and chat approvals; cancel the runs that were
/// waiting on one (only while still `awaiting_approval`). Returns
/// `(approvals expired, runs cancelled)`.
async fn expire_pending_approvals(
    pool: &sqlx::PgPool,
    now: DateTime<Utc>,
) -> Result<(u64, u64), BoxError> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    let mut expired = agent_chat_approval::Entity::update_many()
        .col_expr(agent_chat_approval::Column::Status, Expr::value("expired"))
        .col_expr(agent_chat_approval::Column::DecidedAt, Expr::value(at(now)))
        .col_expr(
            agent_chat_approval::Column::DecisionSource,
            Expr::value(REASON),
        )
        .filter(agent_chat_approval::Column::Status.eq("pending"))
        .exec(&db)
        .await?
        .rows_affected;

    let pending: Vec<(Uuid, Uuid)> = agent_run_approval::Entity::find()
        .filter(agent_run_approval::Column::Status.eq("pending"))
        .select_only()
        .column(agent_run_approval::Column::Id)
        .column(agent_run_approval::Column::AgentRunId)
        .into_tuple()
        .all(&db)
        .await?;
    if !pending.is_empty() {
        expired += agent_run_approval::Entity::update_many()
            .col_expr(agent_run_approval::Column::Status, Expr::value("expired"))
            .col_expr(agent_run_approval::Column::DecidedAt, Expr::value(at(now)))
            .col_expr(
                agent_run_approval::Column::DecisionSource,
                Expr::value(REASON),
            )
            .filter(agent_run_approval::Column::Id.is_in(pending.iter().map(|(id, _)| *id)))
            .filter(agent_run_approval::Column::Status.eq("pending"))
            .exec(&db)
            .await?
            .rows_affected;
    }

    let mut run_ids: Vec<Uuid> = pending.into_iter().map(|(_, run_id)| run_id).collect();
    run_ids.sort();
    run_ids.dedup();
    let mut cancelled = 0;
    for run_id in run_ids {
        if cancel_waiting_run(pool, run_id).await? {
            cancelled += 1;
        }
    }
    Ok((expired, cancelled))
}

/// `finalize_agent_run(run_id, CANCELLED, updates, expected_status=AWAITING_APPROVAL)`:
/// first writer wins; the terminal effects go out after commit.
async fn cancel_waiting_run(pool: &sqlx::PgPool, run_id: Uuid) -> Result<bool, BoxError> {
    let values = finalization::plan_finalize_values(
        AgentRunStatus::Cancelled,
        &[
            ("error_code", SetValue::Text(REASON.to_owned())),
            ("error", SetValue::Text(RUN_CANCEL_ERROR.to_owned())),
            ("cancel_reason", SetValue::Text(REASON.to_owned())),
        ],
    )
    .map_err(|error| format!("finalize plan: {error:?}"))?;
    let mut tx = pool.begin().await?;
    let won = {
        let conn = TxConn::new(&mut tx);
        let locked = finalization::lock_run_for_finalize(
            &conn,
            run_id,
            None,
            Some(AgentRunStatus::AwaitingApproval),
        )
        .await?;
        if locked.is_some() {
            finalization::finalize_update(&conn, &values, run_id, Utc::now()).await?;
        }
        locked.is_some()
    };
    // A lock miss (already terminal, or no longer waiting) commits empty
    // and loses, like the source.
    tx.commit().await?;
    if !won {
        return Ok(false);
    }
    let job = pidash_jobs::runner_runs::sweeps_runs::terminal_effects_job(&run_id);
    if let Err(error) = pidash_jobs::queue::enqueue(pool, &job).await {
        eprintln!("https_cutover: failed to publish terminal effects for run {run_id}: {error}");
    }
    Ok(true)
}

/// Wake open long-polls so they answer `session_evicted` now. Failures
/// are reported and skipped, never fatal (the revocation is committed).
async fn wake_closed_sessions(
    redis: Option<&redis::Client>,
    runner_sessions: &[(Uuid, Uuid)],
    machine_sessions: &[(Uuid, Uuid)],
) {
    use pidash_db::runner_sessions::{machine_outbox, outbox};
    for (sid, runner_id) in runner_sessions {
        let sid = sid.to_string();
        let woke = async {
            outbox::clear_session_marker(redis, &sid).await?;
            outbox::publish_session_eviction(redis, &runner_id.to_string(), Some(&sid), "").await
        };
        if let Err(error) = woke.await {
            eprintln!("https_cutover: eviction signal failed for runner {runner_id}: {error}");
        }
    }
    for (sid, machine_id) in machine_sessions {
        let sid = sid.to_string();
        let woke = async {
            machine_outbox::clear_session_marker(redis, &sid).await?;
            machine_outbox::publish_session_eviction(redis, &machine_id.to_string(), Some(&sid), "")
                .await
        };
        if let Err(error) = woke.await {
            eprintln!("https_cutover: eviction signal failed for machine {machine_id}: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_while_the_origin_is_still_http() {
        let error = check_preconditions(Some("http://pidash.example.com"), true).unwrap_err();
        assert_eq!(
            error,
            "WEB_URL is http://pidash.example.com; switch the instance to its https:// origin first, then run this."
        );
        let error = check_preconditions(None, true).unwrap_err();
        assert!(error.starts_with("WEB_URL is (unset);"), "{error}");
        let error = check_preconditions(Some(""), true).unwrap_err();
        assert!(error.starts_with("WEB_URL is (unset);"), "{error}");
    }

    #[test]
    fn origin_check_comes_before_confirmation() {
        let error = check_preconditions(Some("http://x"), false).unwrap_err();
        assert!(error.contains("https://"), "{error}");
    }

    #[test]
    fn refuses_without_confirmation() {
        assert_eq!(
            check_preconditions(Some("https://pidash.example.com"), false).unwrap_err(),
            "This signs out every user and computer. Re-run with --yes to proceed."
        );
    }

    #[test]
    fn accepts_https_case_insensitively() {
        assert_eq!(
            check_preconditions(Some("HTTPS://Pidash.example.com"), true).unwrap(),
            "HTTPS://Pidash.example.com"
        );
    }

    #[test]
    fn summary_matches_python_json_dumps() {
        let result = CutoverResult {
            browser_sessions_deleted: 2,
            machine_tokens_revoked: 1,
            ..CutoverResult::default()
        };
        assert_eq!(
            render_summary("https://pidash.example.com", &result),
            "{\"origin\": \"https://pidash.example.com\", \"browser_sessions_deleted\": 2, \
             \"approvals_expired\": 0, \"runs_cancelled\": 0, \"machine_tokens_revoked\": 1, \
             \"engine_credentials_revoked\": 0, \"handoff_codes_expired\": 0, \
             \"legacy_runner_tokens_revoked\": 0, \"runner_sessions_closed\": 0, \
             \"machine_sessions_closed\": 0, \"runners_set_offline\": 0}"
        );
    }

    #[test]
    fn origin_string_is_ascii_escaped_like_python() {
        assert_eq!(
            py_json_string("https://bücher.de/\"x\""),
            "\"https://b\\u00fccher.de/\\\"x\\\"\""
        );
        assert_eq!(py_json_string("https://😀"), "\"https://\\ud83d\\ude00\"");
    }

    #[test]
    fn parses_django_argv() {
        use clap::Parser;
        #[derive(Debug, Parser)]
        struct Cli {
            #[command(subcommand)]
            command: crate::OpsCommand,
        }
        let cli = Cli::try_parse_from(["pidash-api", "https_cutover"]).expect("bare");
        assert!(matches!(
            cli.command,
            crate::OpsCommand::HttpsCutover(HttpsCutoverArgs { yes: false })
        ));
        let cli = Cli::try_parse_from(["pidash-api", "https_cutover", "--yes"]).expect("--yes");
        assert!(matches!(
            cli.command,
            crate::OpsCommand::HttpsCutover(HttpsCutoverArgs { yes: true })
        ));
    }
}

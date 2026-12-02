#![forbid(unsafe_code)]

//! API-side D-12 creation runtime: factory + post-commit drain (PIDASHCONV-743).
//!
//! The D-12 creation drivers (`orchestration::creation`) run against the
//! pool [`CreationSeam`][pidash_services::orchestration::creation::CreationSeam]
//! and [`FinalizeAgentRunSeam`][pidash_services::orchestration::creation::FinalizeAgentRunSeam]
//! twin that lives in `project_move_handoff` (the api-side twin of
//! `jobs::LiveCreationStore`). The move domain service creates handoff
//! runs inside its own transaction span; its
//! [`crate::domain_hooks::AppMovePostCommitHook`] drains them through the
//! public [`MoveHook`][pidash_jobs::hooks::MoveHook], which calls back
//! into this module for the api-only legs:
//!
//! - [`SpanCreationDeps::from_state`] builds the runtime facts
//!   (executor settings, admission cache, clock) from the request's
//!   [`AppState`].
//! - [`drain_terminal_effects`] runs finalized runs' terminal publish
//!   pairs after the caller's span commits, inline with the ambient
//!   user.
//!
//! The caller drains creation outboxes before its own post-commit
//! work: the creation registers its `on_commit` entries first (the
//! move's dispatch precedes its cancel send and pod drains,
//! `issue_move.py:353-372`).

use chrono::Utc;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
use serde_json::{Map, Value};
use sqlx::PgPool;
use uuid::Uuid;

use pidash_db::config::RunnerSettings;
use pidash_db::runner_sessions::machine_outbox::{self, MachineOutboxError};
use pidash_db::runner_sessions::outbox as runner_outbox;
use pidash_db::runner_sessions::outbox::OutboxError;
use pidash_db::runner_sessions::RunnerSession;
use pidash_services::domain::issues_move::MoveDrainError;
use pidash_services::runner_runs::finalization as finalize_kernel;
use pidash_services::runner_sessions::drain::{
    drain_pod_idle_list_stmt, drain_pod_log, next_for_runner_stmt, plan_assignment,
    AssignmentFacts, DispatchFacts, DrainEffect,
};
use pidash_services::runner_sessions::guards::alive_threshold;
use pidash_services::runner_sessions::pubsub::{send_to_runner, PubsubStore};

use crate::state::AppState;

/// Drain finalized runs' terminal publish pairs after the caller's
/// span commits: one emit + inline apply per run, each isolated with
/// its failure log (the old `drain_creation_outboxes` terminal leg;
/// the dispatch + deferred legs moved to the public
/// [`MoveHook`][pidash_jobs::hooks::MoveHook], OVL-16).
/// `terminal_created_by` is the ambient crum request user for the
/// inline terminal effects.
pub(crate) async fn drain_terminal_effects(
    pool: &PgPool,
    state: &AppState,
    run_ids: &[Uuid],
    terminal_created_by: Option<Uuid>,
) {
    if run_ids.is_empty() {
        return;
    }
    let mut pairs = Vec::with_capacity(run_ids.len() * 2);
    for id in run_ids {
        pairs.extend(finalize_kernel::plan_publish_effects(*id));
    }
    let ports = crate::runner_runs::LivePorts::new(pool.clone(), state);
    pidash_jobs::orchestration::drain_publish_effects(pairs, |effect| {
        crate::runner_runs::run_endpoints::drain_lifecycle_effects(
            pool,
            &ports,
            vec![effect],
            terminal_created_by,
        )
    })
    .await;
}

// Shared with both move drivers (app + v1): one copy of the twins that
// lived in each move handler file. Failures answer `MoveDrainError`
// (every site was `Denial::ServerError` in both twins); the move chain
// maps them to its `PodDrain` stop.
// ---------------------------------------------------------------------------
// Move post-commit: cancel send + pod drain
// ---------------------------------------------------------------------------

/// The 552 [`PubsubStore`] over the pool + Redis (the delete-cmds
/// shape): same verbs, same outbox helpers, no runner-enroll
/// dependency.
pub(crate) struct MovePubsub<'p> {
    pub(crate) pool: &'p PgPool,
    pub(crate) redis: Option<&'p redis::Client>,
    pub(crate) runner: &'p RunnerSettings,
}

/// The `CLOSE_ACTIVE_SESSIONS_SQL` read (`pubsub.py:95-99`): active
/// sessions for one runner, newest first — same guards, same order,
/// full-row projection, no `LIMIT`.
fn active_sessions_select(
    runner_id: Uuid,
) -> sea_orm::Select<pidash_db::entity::runner_session::Entity> {
    use pidash_db::entity::runner_session;
    runner_session::Entity::find()
        .filter(runner_session::Column::RunnerId.eq(runner_id))
        .filter(runner_session::Column::RevokedAt.is_null())
        .order_by_desc(runner_session::Column::CreatedAt)
}

fn session_from_model(
    model: pidash_db::entity::runner_session::Model,
) -> Result<RunnerSession, OutboxError> {
    Ok(RunnerSession {
        id: model.id,
        runner_id: model.runner_id,
        protocol_version: model.protocol_version,
        created_at: model.created_at.with_timezone(&Utc),
        last_seen_at: model.last_seen_at.map(|at| at.with_timezone(&Utc)),
        revoked_at: model.revoked_at.map(|at| at.with_timezone(&Utc)),
        revoked_reason: model.revoked_reason,
        capabilities: model.capabilities,
    })
}

impl PubsubStore for MovePubsub<'_> {
    async fn enqueue_for_runner(
        &self,
        runner_id: Uuid,
        message: &Map<String, Value>,
    ) -> Result<Option<String>, OutboxError> {
        runner_outbox::enqueue_for_runner(self.redis, self.pool, self.runner, runner_id, message)
            .await
    }

    async fn enqueue_for_machine(
        &self,
        dev_machine_id: Uuid,
        message: &Map<String, Value>,
    ) -> Result<Option<String>, MachineOutboxError> {
        machine_outbox::enqueue_for_machine(
            self.redis,
            self.pool,
            self.runner,
            dev_machine_id,
            message,
        )
        .await
    }

    async fn active_runner_sessions(
        &self,
        runner_id: Uuid,
    ) -> Result<Vec<RunnerSession>, OutboxError> {
        let db = pidash_db::pool::sea_orm_connection(self.pool);
        let rows = active_sessions_select(runner_id)
            .all(&db)
            .await
            .map_err(|error| OutboxError::from(pidash_db::orm_tx::into_sqlx(error)))?;
        rows.into_iter().map(session_from_model).collect()
    }

    async fn revoke_runner_session(
        &self,
        session_id: Uuid,
        reason: &str,
    ) -> Result<(), OutboxError> {
        pidash_services::domain::tokens::revoke_runner_session(
            &pidash_db::pool::sea_orm_connection(self.pool),
            session_id,
            Utc::now(),
            reason,
        )
        .await
        .map_err(OutboxError::from)
    }

    async fn clear_session_marker(&self, session_id: Uuid) -> Result<(), OutboxError> {
        runner_outbox::clear_session_marker(self.redis, &session_id.to_string()).await
    }

    async fn publish_session_eviction(
        &self,
        runner_id: Uuid,
        old_session_id: Uuid,
        new_session_id: &str,
    ) -> Result<(), OutboxError> {
        runner_outbox::publish_session_eviction(
            self.redis,
            &runner_id.to_string(),
            Some(&old_session_id.to_string()),
            new_session_id,
        )
        .await
    }
}

/// The `drain_pod_by_id` executor (`runner/services/matcher.py`,
/// through the 552 recipe): miss → 0 with no transaction; else one
/// transaction over the idle list, one `next_for_runner` claim per
/// runner, the `ASSIGN_RUN_UPDATE_SQL` write per claim — then, past
/// the commit, one `assign` send per claim. Effects dispatch in
/// idle-list order; the log line fires only when claims happened.
///
/// A dispatch failure propagates (the drain contract: the offline
/// error must not be swallowed) — rows already committed, mirroring
/// `on_commit` raising past the commit.
pub(crate) async fn drain_pod_by_id(
    pool: &PgPool,
    pubsub: &MovePubsub<'_>,
    pod_id: Uuid,
) -> Result<(), MoveDrainError> {
    use pidash_db::entity::{agent_run, dev_machine, pod};
    use sea_orm::{
        ColumnTrait, ConnectionTrait, DbBackend, EntityTrait, QueryFilter, QueryOrder,
        TransactionTrait,
    };

    let map = |error: sea_orm::DbErr| MoveDrainError(error.to_string());
    let db = pidash_db::pool::sea_orm_connection(pool);
    let pod = pod::Entity::find()
        .filter(pod::Column::Id.eq(pod_id))
        .filter(pod::Column::DeletedAt.is_null())
        .order_by(pod::Column::IsDefault, sea_orm::Order::Desc)
        .order_by(pod::Column::CreatedAt, sea_orm::Order::Asc)
        .one(&db)
        .await
        .map_err(map)?;
    if pod.is_none() {
        return Ok(());
    }
    let txn = db.begin().await.map_err(map)?;
    let threshold = alive_threshold(Utc::now());
    let runners = txn
        .query_all(DbBackend::Postgres.build(&drain_pod_idle_list_stmt(threshold, pod_id)))
        .await
        .map_err(map)?;
    let mut effects = Vec::new();
    // A claim can make work available to a runner already visited: once a
    // pinned runner takes one of its locality pins, its other pins become
    // borrowable (PDASHOSS01-425, `matcher.drain_pod`). Revisit the
    // runners left without a run until a pass assigns nothing.
    let mut waiting: Vec<&sea_orm::QueryResult> = runners.iter().collect();
    while !waiting.is_empty() {
        let mut unassigned: Vec<&sea_orm::QueryResult> = Vec::new();
        for runner_row in waiting.iter().copied() {
            let runner_id: Uuid = runner_row.try_get("", "id").map_err(map)?;
            let owner_id: Uuid = runner_row.try_get("", "owner_id").map_err(map)?;
            let provisioning: String = runner_row.try_get("", "provisioning").map_err(map)?;
            let pod_dispatch: String = runner_row.try_get("", "pod_dispatch").map_err(map)?;
            let machine_id: Option<Uuid> = runner_row.try_get("", "dev_machine_id").map_err(map)?;
            let visibility: i32 = runner_row.try_get("", "visibility").map_err(map)?;
            // §10.2 alternation input: the runner's most recent
            // assigned run (by `assigned_at`) had a dedicated pin.
            let last = agent_run::Entity::find()
                .filter(agent_run::Column::RunnerId.eq(runner_id))
                .filter(agent_run::Column::AssignedAt.is_not_null())
                .order_by_desc(agent_run::Column::AssignedAt)
                .one(&txn)
                .await
                .map_err(map)?;
            let last_dedicated = matches!(last, Some(run) if run.pinned_runner_id.is_some() && run.pin_kind == "dedicated");
            let facts = {
                let is_pidash_agent = provisioning == "desktop_bundled";
                let pod_member = pod_dispatch == "pod_member";
                if !is_pidash_agent {
                    DispatchFacts {
                        is_pidash_agent: false,
                        pod_member,
                        paused: false,
                        team_runs: true,
                        last_dedicated,
                    }
                } else {
                    let (paused, team_runs) = match machine_id {
                        Some(id) => {
                            let machine = dev_machine::Entity::find_by_id(id)
                                .one(&txn)
                                .await
                                .map_err(map)?;
                            match machine {
                                Some(machine) => (
                                    machine.engine_paused_by_owner
                                        || !machine.engine_auto_pause_reason.is_empty(),
                                    machine.engine_team_runs,
                                ),
                                None => (false, false),
                            }
                        }
                        None => (false, false),
                    };
                    DispatchFacts {
                        is_pidash_agent: true,
                        pod_member,
                        paused,
                        team_runs,
                        last_dedicated,
                    }
                }
            };
            let Some(next_stmt) =
                next_for_runner_stmt(visibility, pod_id, runner_id, owner_id, threshold, &facts)
            else {
                unassigned.push(runner_row);
                continue;
            };
            let run = txn
                .query_one(DbBackend::Postgres.build(&next_stmt))
                .await
                .map_err(map)?;
            let Some(run) = run else {
                unassigned.push(runner_row);
                continue;
            };
            let run_id: Uuid = run.try_get("", "id").map_err(map)?;
            let work_item_id: Option<Uuid> = run.try_get("", "work_item_id").map_err(map)?;
            let prompt: String = run.try_get("", "prompt").map_err(map)?;
            let run_config: Option<Value> = run.try_get("", "run_config").map_err(map)?;
            let run_config = run_config
                .and_then(|config| config.as_object().cloned())
                .ok_or_else(|| {
                    MoveDrainError("move pod drain: run_config is not an object".to_owned())
                })?;
            let assignment_token = Uuid::new_v4();
            let assignment_protocol = 0; // Legacy for move-path; capacity drain mints protocol-1 via active session
            let plan = plan_assignment(&AssignmentFacts {
                run_id,
                runner_id,
                owner_id,
                work_item_id,
                prompt,
                run_config,
                assignment_token,
                assignment_protocol,
            });
            use sea_orm::sea_query::Expr;
            agent_run::Entity::update_many()
                .col_expr(agent_run::Column::OwnerId, Expr::value(owner_id))
                .col_expr(agent_run::Column::RunnerId, Expr::value(runner_id))
                .col_expr(agent_run::Column::Status, Expr::value("assigned"))
                .col_expr(agent_run::Column::AssignedAt, Expr::value(Utc::now()))
                .col_expr(
                    agent_run::Column::AssignmentToken,
                    Expr::value(Some(assignment_token)),
                )
                .col_expr(
                    agent_run::Column::AssignmentProtocol,
                    Expr::value(assignment_protocol),
                )
                .col_expr(
                    agent_run::Column::CapacityWait,
                    Expr::val(None::<serde_json::Value>).into(),
                )
                .filter(agent_run::Column::Id.eq(run_id))
                .exec(&txn)
                .await
                .map_err(map)?;
            pidash_services::runner_sessions::live_drains::release_borrowed_pin(
                &txn, &run, run_id, runner_id,
            )
            .await
            .map_err(map)?;
            effects.push(plan.after_commit);
        }
        if unassigned.len() == waiting.len() {
            break;
        }
        waiting = unassigned;
    }
    txn.commit().await.map_err(map)?;
    for effect in &effects {
        let DrainEffect::SendAssign { runner_id, message } = effect;
        send_to_runner(pubsub, *runner_id, message)
            .await
            .map_err(|error| MoveDrainError(error.to_string()))?;
    }
    if !effects.is_empty() {
        tracing::info!("{}", drain_pod_log(&pod_id, effects.len()));
    }
    Ok(())
}

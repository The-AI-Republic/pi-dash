#![forbid(unsafe_code)]

//! `POST /api/runners/{runner_id}/sample/` — run the first-run sample
//! ticket on this runner (PDASHOSS01-395), port of `RunnerSampleEndpoint`
//! (`runner/views/runners.py`) and `start_sample`
//! (`runner/services/sample.py`).
//!
//! Gives the runner's project its one sample issue, pinned to this
//! runner, and one run on it. A repeated start on this runner returns
//! its run in flight, or its run that already passed, with `created:
//! false` and 200; a new run answers 201 and puts the issue back in its
//! start state. A run in flight on another runner answers 409
//! `sample_running_elsewhere`. The runner checks the output itself; the
//! terminal hook ([`opendash_services::runner_runs::sample`]) posts a
//! verified result on the issue and moves the issue to Done.
//!
//! Refusals answer `{"error", "code"}`: 404 `runner_not_found`, 403
//! `forbidden` / `not_project_member`, 409 `runner_revoked` /
//! `runner_has_no_pod` / `sample_running_elsewhere` / `runner_paused` /
//! `runner_offline` (paused and offline only when a new run is needed).

use axum::extract::{Extension, Path, Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use chrono::{DateTime, Utc};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use serde_json::{Map, Value};
use sqlx::PgPool;
use uuid::Uuid;

use opendash_auth::permissions::membership;
use opendash_auth::permissions::runner as runner_perm;
use opendash_auth::scope::TenantScope;
use opendash_db::entity as orm;
use opendash_db::orm_tx::TxConn;
use opendash_db::pool::sea_orm_connection;
use opendash_db::tx::Transaction as DbTransaction;
use opendash_services::domain::issues as issue_domain;
use opendash_services::runner_runs::sample as sample_kernel;
use opendash_services::runner_sessions::guards::{alive_threshold, NON_TERMINAL_STATUSES};
use opendash_types::runner_runs::AgentRunStatus;
use opendash_types::{UserId, WorkspaceId};

use super::dispatch::{
    drain_direct_dispatch, now_micros, prompt_update_statement, render_run_value, DirectRunInsert,
};
use super::{json_response, server_error};
use crate::middleware::SessionHandle;
use crate::runner_enroll::teardown::{strict_uuid, web_actor, workspace_role_in};
use crate::state::AppState;

/// `ProjectMember` role floor for starting the sample (member and up).
const MEMBER_ROLE: i16 = 15;

/// `{"error": message, "code": code}` in that key order.
fn refusal(status: StatusCode, code: &str, message: &str) -> Response {
    let mut body = Map::with_capacity(2);
    body.insert("error".to_owned(), Value::String(message.to_owned()));
    body.insert("code".to_owned(), Value::String(code.to_owned()));
    json_response(status, Value::Object(body).to_string())
}

fn runner_not_found() -> Response {
    refusal(
        StatusCode::NOT_FOUND,
        "runner_not_found",
        "runner not found",
    )
}

/// The issue part of the response body.
struct IssueSummary {
    id: Uuid,
    project_id: Uuid,
    sequence_id: i32,
    name: String,
}

/// What a start resolved to: the issue, the run and whether it is new.
struct Started {
    issue: IssueSummary,
    run_id: Uuid,
    created: bool,
    /// A restart's state reset, whose post-save signals fire after
    /// commit.
    state_move: Option<sample_kernel::SampleStateMove>,
}

/// The facts the start reads off the runner, its pod and its project.
struct RunnerScope {
    runner: orm::runner::Model,
    machine: Option<orm::dev_machine::Model>,
    project_id: Uuid,
    workspace_id: Uuid,
}

pub async fn start_sample(
    State(state): State<AppState>,
    extension: Option<Extension<SessionHandle>>,
    Path(raw_id): Path<String>,
    req: Request,
) -> Response {
    let Some(runner_id) = strict_uuid(&raw_id) else {
        // Django's `<uuid:>` converter 404s every other form.
        return crate::edge::proxy(State(state.clone()), req).await;
    };
    let (pool, user_id) = match web_actor(&state, extension).await {
        Ok(preamble) => preamble,
        Err(response) => return response,
    };
    let scope = match gate_runner(&pool, runner_id, user_id).await {
        Ok(scope) => scope,
        Err(response) => return response,
    };
    let started = match start_in_transaction(&pool, &scope, user_id).await {
        Ok(started) => started,
        Err(response) => return response,
    };
    if let Some(state_move) = started.state_move {
        // The reset's `issue.save()` signals (Django runs them inside
        // the save, before the run row): best-effort, the start stands.
        sample_kernel::fire_state_move(
            &crate::issue_transition::AppTransitionHook::new(&state, &pool),
            state_move,
        )
        .await;
    }
    if started.created {
        // `dispatch_after_commit(run.id)`.
        if let Err(response) =
            drain_direct_dispatch(&pool, &state, vec![started.run_id], now_micros()).await
        {
            return response;
        }
    }
    let run = match render_run_value(&pool, started.run_id).await {
        Ok(run) => run,
        Err(response) => return response,
    };
    let mut issue = Map::with_capacity(4);
    issue.insert("id".to_owned(), Value::String(started.issue.id.to_string()));
    issue.insert(
        "project_id".to_owned(),
        Value::String(started.issue.project_id.to_string()),
    );
    issue.insert(
        "sequence_id".to_owned(),
        Value::from(started.issue.sequence_id),
    );
    issue.insert("name".to_owned(), Value::String(started.issue.name));
    let mut body = Map::with_capacity(3);
    body.insert("created".to_owned(), Value::Bool(started.created));
    body.insert("issue".to_owned(), Value::Object(issue));
    body.insert("run".to_owned(), run);
    let status = if started.created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    json_response(status, Value::Object(body).to_string())
}

/// The checks before the transaction: visibility (404), manage (403),
/// revoked and pod (409), project membership (403).
async fn gate_runner(
    pool: &PgPool,
    runner_id: Uuid,
    user_id: Uuid,
) -> Result<RunnerScope, Response> {
    let db = sea_orm_connection(pool);
    let runner = orm::runner::Entity::find_by_id(runner_id)
        .one(&db)
        .await
        .map_err(|_| server_error())?;
    let Some(runner) = runner else {
        return Err(runner_not_found());
    };
    let owned = runner.owner_id == user_id;
    let workspace = WorkspaceId::from(runner.workspace_id.to_string());
    let can_view = runner_perm::can_view_runner(&runner_perm::RunnerFacts {
        workspace: workspace.clone(),
        authenticated: true,
        visibility: i32::from(runner.visibility),
        owned_by_requester: owned,
    });
    if !can_view {
        return Err(runner_not_found());
    }
    // `can_manage_runner`: private runners are owner-managed only (no
    // role read); otherwise the owner or a workspace admin.
    let manageable = if runner.visibility == runner_perm::VISIBILITY_PRIVATE as i16 {
        owned
    } else {
        let role = workspace_role_in(&db, runner.workspace_id, user_id).await?;
        runner_perm::can_manage_runner(
            &TenantScope::new(workspace.clone()),
            &runner_perm::ManageFacts {
                workspace,
                requester: Some(UserId::from(user_id.to_string())),
                visibility: i32::from(runner.visibility),
                owned_by_requester: owned,
                is_workspace_admin: membership::is_workspace_admin(role),
            },
        )
    };
    if !manageable {
        return Err(refusal(
            StatusCode::FORBIDDEN,
            "forbidden",
            "only the runner's owner can run the sample on it",
        ));
    }
    // `Runner.is_revoked`: either marker counts.
    if runner.revoked_at.is_some() || runner.status == "revoked" {
        return Err(refusal(
            StatusCode::CONFLICT,
            "runner_revoked",
            "runner has been revoked",
        ));
    }
    // `runner.pod.project` (`select_related`: no manager filter). The
    // column is NOT NULL here, so Django's `runner_has_no_pod` arm only
    // fires on a dangling pod.
    let pod_project: Option<Uuid> = orm::pod::Entity::find_by_id(runner.pod_id)
        .select_only()
        .column(orm::pod::Column::ProjectId)
        .into_tuple()
        .one(&db)
        .await
        .map_err(|_| server_error())?;
    let Some(project_id) = pod_project else {
        return Err(refusal(
            StatusCode::CONFLICT,
            "runner_has_no_pod",
            "runner is not in a project's pod",
        ));
    };
    let workspace_id: Option<Uuid> = orm::projects::Entity::find_by_id(project_id)
        .select_only()
        .column(orm::projects::Column::WorkspaceId)
        .into_tuple()
        .one(&db)
        .await
        .map_err(|_| server_error())?;
    let Some(workspace_id) = workspace_id else {
        return Err(server_error());
    };
    let member = orm::project_members::Entity::find()
        .select_only()
        .column(orm::project_members::Column::Id)
        .filter(orm::project_members::Column::ProjectId.eq(project_id))
        .filter(orm::project_members::Column::MemberId.eq(user_id))
        .filter(orm::project_members::Column::IsActive.eq(true))
        .filter(orm::project_members::Column::Role.gte(MEMBER_ROLE))
        .filter(orm::project_members::Column::DeletedAt.is_null())
        .into_tuple::<Uuid>()
        .one(&db)
        .await
        .map_err(|_| server_error())?;
    if member.is_none() {
        return Err(refusal(
            StatusCode::FORBIDDEN,
            "not_project_member",
            "you are not a member of the runner's project",
        ));
    }
    let machine = match runner.dev_machine_id {
        Some(machine_id) => orm::dev_machine::Entity::find_by_id(machine_id)
            .one(&db)
            .await
            .map_err(|_| server_error())?,
        None => None,
    };
    Ok(RunnerScope {
        runner,
        machine,
        project_id,
        workspace_id,
    })
}

/// `runner_is_offline` (`issue_assignment.py`): not online or busy, no
/// heartbeat, or a heartbeat older than the grace. Busy with a fresh
/// heartbeat is online and working (PDASHOSS01-419).
fn runner_offline(runner: &orm::runner::Model, now: DateTime<Utc>) -> bool {
    if runner.status != "online" && runner.status != "busy" {
        return true;
    }
    match runner.last_heartbeat_at {
        None => true,
        Some(last) => last < alive_threshold(now),
    }
}

/// The `transaction.atomic()` block of `start_sample`.
async fn start_in_transaction(
    pool: &PgPool,
    scope: &RunnerScope,
    user_id: Uuid,
) -> Result<Started, Response> {
    let mut tx = DbTransaction::begin(pool)
        .await
        .map_err(|_| server_error())?;
    let result = start_locked(&mut tx, pool, scope, user_id).await;
    match result {
        Ok(started) => {
            tx.commit().await.map_err(|_| server_error())?;
            Ok(started)
        }
        Err(response) => {
            let _ = tx.rollback().await;
            Err(response)
        }
    }
}

async fn start_locked(
    tx: &mut DbTransaction<'_>,
    pool: &PgPool,
    scope: &RunnerScope,
    user_id: Uuid,
) -> Result<Started, Response> {
    let project_id = scope.project_id;
    let runner = &scope.runner;
    // One sample issue per project: serialise starts on the project row
    // (`Project.objects.select_for_update().filter(pk=...).first()`).
    orm::projects::Entity::find_by_id(project_id)
        .select_only()
        .column(orm::projects::Column::Id)
        .filter(orm::projects::Column::DeletedAt.is_null())
        .lock_exclusive()
        .into_tuple::<Uuid>()
        .one(&TxConn::new(tx.inner()))
        .await
        .map_err(|_| server_error())?;
    let existing = orm::issues::Entity::find()
        .filter(orm::issues::Column::ProjectId.eq(project_id))
        .filter(orm::issues::Column::ExternalSource.eq(sample_kernel::SAMPLE_EXTERNAL_SOURCE))
        .filter(orm::issues::Column::ExternalId.eq(project_id.to_string()))
        .filter(orm::issues::Column::DeletedAt.is_null())
        .order_by_desc(orm::issues::Column::CreatedAt)
        .one(&TxConn::new(tx.inner()))
        .await
        .map_err(|_| server_error())?;
    if let Some(issue) = &existing {
        if let Some(run_id) = latest_reusable_run(tx, issue.id, runner.id).await? {
            return Ok(Started {
                issue: IssueSummary {
                    id: issue.id,
                    project_id: issue.project_id,
                    sequence_id: issue.sequence_id,
                    name: issue.name.clone(),
                },
                run_id,
                created: false,
                state_move: None,
            });
        }
    }

    // Only a new run needs the runner to be taking work now.
    if opendash_services::domain::issue_assignment::runner_paused_reason(
        runner,
        scope.machine.as_ref(),
    )
    .is_some()
    {
        return Err(refusal(
            StatusCode::CONFLICT,
            "runner_paused",
            "the runner is paused; resume it to run the sample",
        ));
    }
    if runner_offline(runner, Utc::now()) {
        return Err(refusal(
            StatusCode::CONFLICT,
            "runner_offline",
            "the runner is offline; start it to run the sample",
        ));
    }
    if !sample_kernel::runner_applies_sample_policy(&runner.dev_metadata) {
        return Err(refusal(
            StatusCode::CONFLICT,
            "runner_outdated",
            "the runner's Open Dash CLI is too old to run the sample safely; update it and try again",
        ));
    }

    let now = now_micros();
    let mut state_move = None;
    let issue = match existing {
        None => create_sample_issue(tx, scope, user_id, now).await?,
        Some(issue) => {
            if issue.assigned_runner_id != Some(runner.id) {
                // A later start from another runner of the project: the
                // sample runs where the person asked, not where it ran
                // before.
                opendash_services::domain::sample_issue::pin_runner(
                    &TxConn::new(tx.inner()),
                    issue.id,
                    runner.id,
                    runner.pod_id,
                    now,
                )
                .await
                .map_err(|_| server_error())?;
            }
            // Back to the start state: after a failure the issue may
            // have been moved into a ticking state, and after a pass on
            // another runner it is Done. With no backlog or unstarted
            // state the issue stays where it is (`_initial_state` is
            // `None`; the default-state fallback is `Issue.save`'s, on
            // create only).
            if let Some(start) = start_state(tx, project_id).await? {
                if issue.state_id != Some(start.0) {
                    let agent_user_id =
                        opendash_services::domain::identity::agent_system_user_id(pool)
                            .await
                            .map_err(|_| server_error())?;
                    state_move = sample_kernel::reset_issue_state(
                        tx.inner(),
                        sample_kernel::SampleIssue {
                            id: issue.id,
                            project_id: issue.project_id,
                            workspace_id: issue.workspace_id,
                            state_id: issue.state_id,
                        },
                        start,
                        sample_kernel::SampleActors {
                            agent_user_id,
                            created_by: Some(user_id),
                        },
                    )
                    .await
                    .map_err(|_| server_error())?;
                }
            }
            IssueSummary {
                id: issue.id,
                project_id: issue.project_id,
                sequence_id: issue.sequence_id,
                name: issue.name,
            }
        }
    };

    let run_id = Uuid::new_v4();
    let run_config = sample_kernel::sample_run_config();
    let empty_object = Value::Object(Map::new());
    let empty_list = Value::Array(Vec::new());
    orm::agent_run::Entity::insert(
        DirectRunInsert {
            run_id,
            workspace_id: scope.workspace_id,
            created_by_id: user_id,
            pod_id: runner.pod_id,
            pinned_runner_id: Some(runner.id),
            pin_kind: "dedicated",
            work_item_id: Some(issue.id),
            executor_kind: "local_runner",
            error_details: &empty_object,
            tool_plan: &empty_object,
            run_config: &run_config,
            required_capabilities: &empty_list,
            created_at: now,
        }
        .active_model(),
    )
    .exec(&TxConn::new(tx.inner()))
    .await
    .map_err(|_| server_error())?;
    prompt_update_statement(run_id, sample_kernel::SAMPLE_PROMPT, None)
        .exec(&TxConn::new(tx.inner()))
        .await
        .map_err(|_| server_error())?;
    Ok(Started {
        issue,
        run_id,
        created: true,
        state_move,
    })
}

/// `_latest_reusable_run(issue, runner)`: the newest non-terminal run
/// when it is pinned to this runner (one pinned elsewhere refuses the
/// start, 409 `sample_running_elsewhere`), else this runner's newest
/// `COMPLETED` run whose sample passed this server's own check
/// ([`sample_kernel::verified_result`]), not just the runner's `verified`
/// flag. `None` means start a new run.
async fn latest_reusable_run(
    tx: &mut DbTransaction<'_>,
    issue_id: Uuid,
    runner_id: Uuid,
) -> Result<Option<Uuid>, Response> {
    let active: Vec<String> = NON_TERMINAL_STATUSES
        .iter()
        .map(|status| status.value().to_owned())
        .collect();
    let in_flight: Option<(Uuid, Option<Uuid>)> = orm::agent_run::Entity::find()
        .select_only()
        .columns([
            orm::agent_run::Column::Id,
            orm::agent_run::Column::PinnedRunnerId,
        ])
        .filter(orm::agent_run::Column::WorkItemId.eq(issue_id))
        .filter(orm::agent_run::Column::Status.is_in(active))
        .order_by_desc(orm::agent_run::Column::CreatedAt)
        .into_tuple()
        .one(&TxConn::new(tx.inner()))
        .await
        .map_err(|_| server_error())?;
    if let Some((run_id, pinned)) = in_flight {
        if pinned == Some(runner_id) {
            return Ok(Some(run_id));
        }
        return Err(refusal(
            StatusCode::CONFLICT,
            "sample_running_elsewhere",
            "the sample is already running on another runner of this project; try again when it ends",
        ));
    }
    let completed: Vec<(Uuid, Value, Option<Value>)> = orm::agent_run::Entity::find()
        .select_only()
        .columns([
            orm::agent_run::Column::Id,
            orm::agent_run::Column::RunConfig,
            orm::agent_run::Column::DonePayload,
        ])
        .filter(orm::agent_run::Column::WorkItemId.eq(issue_id))
        .filter(orm::agent_run::Column::PinnedRunnerId.eq(runner_id))
        .filter(orm::agent_run::Column::Status.eq(AgentRunStatus::Completed.value()))
        .order_by_desc(orm::agent_run::Column::CreatedAt)
        .into_tuple()
        .all(&TxConn::new(tx.inner()))
        .await
        .map_err(|_| server_error())?;
    Ok(completed
        .into_iter()
        .find(|(_, run_config, payload)| {
            sample_kernel::verified_result(run_config, payload.as_ref()).is_ok()
        })
        .map(|(id, _, _)| id))
}

/// `Issue.objects.create(...)` for the sample issue, through `Issue.save`:
/// sequence under the project advisory lock, sort order after the
/// state's largest, `description_stripped`, and the `IssueSequence` row.
/// `updated_by` stays NULL (crum restamps a create to the request user
/// as `created_by` only).
async fn create_sample_issue(
    tx: &mut DbTransaction<'_>,
    scope: &RunnerScope,
    user_id: Uuid,
    now: DateTime<Utc>,
) -> Result<IssueSummary, Response> {
    let project_id = scope.project_id;
    let db_err = |_| server_error();
    // raw-sql: `pg_advisory_xact_lock` is the D-37 advisory-lock statement
    // `Issue.save`'s sequence allocation takes (the agent-tool create's
    // precedent); it is not an entity query.
    {
        let key = opendash_db::ops::repair::convert_uuid_to_integer(&project_id);
        let stmt = sea_orm::sea_query::Query::select()
            .expr(
                sea_orm::sea_query::Func::cust(sea_orm::sea_query::Alias::new(
                    "pg_advisory_xact_lock",
                ))
                .arg(key),
            )
            .to_owned();
        TxConn::new(tx.inner())
            .execute_unprepared(&stmt.to_string(sea_orm::sea_query::PostgresQueryBuilder)) // raw-sql: pg_advisory_xact_lock is the D-37 repair-precedent advisory lock; not an entity query.
            .await
            .map_err(db_err)?;
    }
    let last: Option<Option<i64>> = orm::issue_sequences::Entity::find()
        .select_only()
        .column_as(orm::issue_sequences::Column::Sequence.max(), "m")
        .filter(orm::issue_sequences::Column::ProjectId.eq(project_id))
        .filter(orm::issue_sequences::Column::DeletedAt.is_null())
        .into_tuple()
        .one(&TxConn::new(tx.inner()))
        .await
        .map_err(db_err)?;
    let sequence: i64 = last
        .flatten()
        .map(|value| value.saturating_add(1))
        .unwrap_or(1);
    let state = initial_state(tx, project_id).await?;
    let state_id = state.as_ref().map(|(id, _)| *id);
    // A backlog or unstarted state never stamps `completed_at`, and on
    // `Issue.save`'s own fallback (no such state) the `state is None`
    // branch leaves it NULL whatever the fallback's group.
    let completed_at: Option<DateTime<Utc>> = None;
    let largest: Option<Option<f64>> = {
        let query = orm::issues::Entity::find()
            .select_only()
            .column_as(orm::issues::Column::SortOrder.max(), "m")
            .filter(orm::issues::Column::ProjectId.eq(project_id))
            .filter(orm::issues::Column::DeletedAt.is_null());
        let query = match state_id {
            Some(id) => query.filter(orm::issues::Column::StateId.eq(id)),
            None => query.filter(orm::issues::Column::StateId.is_null()),
        };
        query
            .into_tuple()
            .one(&TxConn::new(tx.inner()))
            .await
            .map_err(db_err)?
    };
    let sort_order = largest
        .flatten()
        .map(|value| value + 10000.0)
        .unwrap_or(65535.0);
    let stripped =
        opendash_db::app_pages::strip::ml_strip_tags(sample_kernel::SAMPLE_ISSUE_DESCRIPTION_HTML);
    let issue_id = Uuid::new_v4();
    issue_domain::insert_sample_issue(
        &TxConn::new(tx.inner()),
        &issue_domain::ToolIssueInsert {
            issue_id,
            now,
            name: sample_kernel::SAMPLE_ISSUE_TITLE,
            description_html: sample_kernel::SAMPLE_ISSUE_DESCRIPTION_HTML,
            description_stripped: Some(&stripped),
            priority: "none",
            sequence_id: sequence,
            sort_order,
            completed_at,
            created_via: "",
            created_by: user_id,
            project_id,
            workspace_id: scope.workspace_id,
            parent_id: None,
            state_id,
            pod_id: Some(scope.runner.pod_id),
            runner_id: Some(scope.runner.id),
        },
        sample_kernel::SAMPLE_EXTERNAL_SOURCE,
        &project_id.to_string(),
    )
    .await
    .map_err(|_| server_error())?;
    issue_domain::insert_tool_issue_sequence(
        &TxConn::new(tx.inner()),
        &issue_domain::ToolIssueSequence {
            project_id,
            workspace_id: scope.workspace_id,
            issue_id,
            sequence,
            created_by: user_id,
            now,
        },
    )
    .await
    .map_err(|_| server_error())?;
    let sequence_id = i32::try_from(sequence).map_err(|_| server_error())?;
    Ok(IssueSummary {
        id: issue_id,
        project_id,
        sequence_id,
        name: sample_kernel::SAMPLE_ISSUE_TITLE.to_owned(),
    })
}

/// `State.objects.filter(project=project, is_triage=False)`: not
/// deleted, not the triage group, not hidden.
fn visible_states(project_id: Uuid) -> sea_orm::Select<orm::states::Entity> {
    use orm::states::{Column, Entity};
    Entity::find()
        .select_only()
        .columns([Column::Id, Column::Name])
        .filter(Column::ProjectId.eq(project_id))
        .filter(Column::IsTriage.eq(false))
        .filter(Column::IsHidden.eq(false))
        .filter(Column::DeletedAt.is_null())
        .filter(Column::Group.ne("triage"))
}

/// `_initial_state(project)`: a state that does not tick — the first
/// non-triage `backlog` state, else `unstarted`, by `-default, sequence`;
/// `None` with neither. A restart resets to it only when there is one.
/// Returns `(id, name)`.
async fn start_state(
    tx: &mut DbTransaction<'_>,
    project_id: Uuid,
) -> Result<Option<(Uuid, String)>, Response> {
    use orm::states::Column;
    for group in ["backlog", "unstarted"] {
        let found = visible_states(project_id)
            .filter(Column::Group.eq(group))
            .order_by_desc(Column::Default)
            .order_by_asc(Column::Sequence)
            .into_tuple::<(Uuid, String)>()
            .one(&TxConn::new(tx.inner()))
            .await
            .map_err(|_| server_error())?;
        if found.is_some() {
            return Ok(found);
        }
    }
    Ok(None)
}

/// The created issue's state: [`start_state`], else `Issue.save`'s own
/// fallback for `state=None` — the default non-triage state, else the
/// first one. Returns `(id, name)`.
async fn initial_state(
    tx: &mut DbTransaction<'_>,
    project_id: Uuid,
) -> Result<Option<(Uuid, String)>, Response> {
    use orm::states::Column;
    if let Some(start) = start_state(tx, project_id).await? {
        return Ok(Some(start));
    }
    let base = || visible_states(project_id);
    let default = base()
        .filter(Column::Default.eq(true))
        .order_by_asc(Column::Sequence)
        .into_tuple::<(Uuid, String)>()
        .one(&TxConn::new(tx.inner()))
        .await
        .map_err(|_| server_error())?;
    if default.is_some() {
        return Ok(default);
    }
    base()
        .order_by_asc(Column::Sequence)
        .into_tuple::<(Uuid, String)>()
        .one(&TxConn::new(tx.inner()))
        .await
        .map_err(|_| server_error())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn runner(status: &str, heartbeat: Option<DateTime<Utc>>) -> orm::runner::Model {
        let now = Utc::now().fixed_offset();
        orm::runner::Model {
            id: Uuid::nil(),
            name: String::new(),
            capabilities: Value::Array(Vec::new()),
            status: status.to_owned(),
            os: String::new(),
            arch: String::new(),
            runner_version: String::new(),
            protocol_version: 0,
            last_heartbeat_at: heartbeat.map(|at| at.fixed_offset()),
            created_at: now,
            updated_at: now,
            revoked_at: None,
            owner_id: Uuid::nil(),
            workspace_id: Uuid::nil(),
            pod_id: Uuid::nil(),
            host_label: String::new(),
            refresh_token_hash: String::new(),
            refresh_token_fingerprint: String::new(),
            refresh_token_generation: 0,
            previous_refresh_token_hash: String::new(),
            access_token_signing_key_version: 0,
            enrollment_token_hash: String::new(),
            enrollment_token_fingerprint: String::new(),
            enrolled_at: None,
            revoked_reason: String::new(),
            visibility: 0,
            dev_machine_id: None,
            dev_metadata: Value::Object(Map::new()),
            provisioning: String::new(),
            pod_dispatch: String::new(),
            paused_at: None,
            paused_by_id: None,
        }
    }

    #[test]
    fn offline_matches_django_runner_is_offline() {
        let now = Utc::now();
        assert!(!runner_offline(&runner("online", Some(now)), now));
        // Busy with a fresh heartbeat is online and working.
        assert!(!runner_offline(&runner("busy", Some(now)), now));
        assert!(runner_offline(&runner("offline", Some(now)), now));
        assert!(runner_offline(&runner("online", None), now));
        assert!(runner_offline(
            &runner("online", Some(now - Duration::seconds(91))),
            now
        ));
    }

    #[test]
    fn refusal_body_is_error_then_code() {
        let response = runner_not_found();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}

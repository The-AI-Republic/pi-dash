//! Web update-response rendering from the snapshots the shared issue-update
//! operation loads (`UpdateGrant::issue` and `IssueUpdated::after`).
//!
//! The handlers keep the HTTP shell; these helpers own the reads the
//! old handler-side renderers used (ticker, clock policy, runs, blocker
//! summary, sync probe, epic flag, runner detail, saved m2m rows) and turn
//! a [`LoadedIssue`] into the web detail `current_instance` image and the
//! 43-key PUT response.

use chrono_tz::Tz;
use pidash_db::entity::{
    issue_assignees, issue_labels, issue_types, labels, projects, runner, users,
};
use pidash_db::tasks_ticker::models::issue_agent_ticker::{tickers_for_issue, IssueAgentTicker};
use sea_orm::{
    ColumnTrait, EntityTrait, JoinType, QueryFilter, QueryOrder, QuerySelect, RelationTrait,
};
use serde_json::Value;
use uuid::Uuid;

use crate::domain::issues::to_spaced_json;
use crate::operations::error::OpError;
use crate::orchestration::clock::ProjectClockPolicy;
use crate::read::{self, LoadedIssue};

use super::agent_runs::{self, RenderedAgentRun};
use super::serializers_create::{issue_create_to_representation, IssueCreateRow};
use super::serializers_detail::{
    issue_detail_to_representation, AgentTickerInput, IssueDetailBaseRow, IssueDetailRow,
};
use super::serializers_engage;

fn internal() -> OpError {
    OpError::Internal
}

fn orm(pool: &sqlx::PgPool) -> sea_orm::DatabaseConnection {
    pidash_db::pool::sea_orm_connection(pool)
}

async fn fetch_ticker(
    pool: &sqlx::PgPool,
    issue_id: Uuid,
) -> Result<Option<IssueAgentTicker>, OpError> {
    let rows = tickers_for_issue(&orm(pool), issue_id)
        .await
        .map_err(|_| internal())?;
    Ok(rows.into_iter().find(|ticker| ticker.deleted_at.is_none()))
}

async fn fetch_clock_policy(
    pool: &sqlx::PgPool,
    project_id: Uuid,
) -> Result<ProjectClockPolicy, OpError> {
    let row: Option<(bool, i32, i32, i32, i32, Value)> = projects::Entity::find()
        .select_only()
        .columns([
            projects::Column::AgentTickingEnabled,
            projects::Column::AgentDefaultMaxTicks,
            projects::Column::AgentDefaultIntervalSeconds,
            projects::Column::AgentReviewDefaultIntervalSeconds,
            projects::Column::AgentTestDefaultIntervalSeconds,
            projects::Column::Settings,
        ])
        .filter(projects::Column::Id.eq(project_id))
        .filter(projects::Column::DeletedAt.is_null())
        .into_tuple()
        .one(&orm(pool))
        .await
        .map_err(|_| internal())?;
    let Some((ticking, max_ticks, interval, review_interval, test_interval, settings)) = row else {
        return Err(internal());
    };
    Ok(ProjectClockPolicy {
        agent_ticking_enabled: Some(ticking),
        agent_default_max_ticks: Some(max_ticks),
        agent_default_interval_seconds: Some(i64::from(interval)),
        agent_review_default_interval_seconds: Some(i64::from(review_interval)),
        agent_test_default_interval_seconds: Some(i64::from(test_interval)),
        ..Default::default()
    }
    .with_stages(&settings))
}

async fn fetch_is_epic(pool: &sqlx::PgPool, type_id: Option<Uuid>) -> Result<bool, OpError> {
    let Some(id) = type_id else {
        return Ok(false);
    };
    let value: Option<bool> = issue_types::Entity::find()
        .select_only()
        .column(issue_types::Column::IsEpic)
        .filter(issue_types::Column::Id.eq(id))
        .into_tuple()
        .one(&orm(pool))
        .await
        .map_err(|_| internal())?;
    value.ok_or_else(internal)
}

async fn fetch_assigned_runner_detail(
    pool: &sqlx::PgPool,
    runner_id: Option<Uuid>,
) -> Result<Option<Value>, OpError> {
    let Some(runner_id) = runner_id else {
        return Ok(None);
    };
    let db = orm(pool);
    let Some(row) = runner::Entity::find_by_id(runner_id)
        .one(&db)
        .await
        .map_err(|_| internal())?
    else {
        return Ok(None);
    };
    crate::domain::issue_assignment::assigned_runner_detail(&db, &row)
        .await
        .map(Some)
        .map_err(|_| internal())
}

async fn detail_map(
    pool: &sqlx::PgPool,
    issue: &LoadedIssue,
    timezone: &Tz,
    with_subscribed: bool,
) -> Result<serde_json::Map<String, Value>, OpError> {
    let model = &issue.model;
    let annotations = issue.annotations.clone().unwrap_or_default();
    let ticker = fetch_ticker(pool, model.id).await?;
    let policy = match ticker {
        Some(_) => fetch_clock_policy(pool, model.project_id).await?,
        None => ProjectClockPolicy::default(),
    };
    let state_ref = match (
        issue.refs.state_group.as_deref(),
        issue.refs.state_name.as_deref(),
    ) {
        (Some(group), Some(name)) => Some(pidash_types::orchestration::StateRef { group, name }),
        _ => None,
    };
    let runs = agent_runs::issue_agent_runs(pool, model.id)
        .await
        .map_err(|_| internal())?;
    let blockers = read::fetch_blocker_summary(pool, &model.id)
        .await
        .map_err(|_| internal())?;
    let synced = if model
        .external_source
        .as_deref()
        .is_some_and(|source| !source.is_empty())
    {
        let db = orm(pool);
        serializers_engage::git_issue_synced(&db, model.id)
            .await
            .map_err(|_| internal())?
    } else {
        false
    };
    let id = model.id.to_string();
    let state_id = model.state_id.map(|value| value.to_string());
    let estimate_point = model.estimate_point_id.map(|value| value.to_string());
    let project_id = model.project_id.to_string();
    let parent_id = model.parent_id.map(|value| value.to_string());
    let cycle_id = annotations.cycle_id.map(|value| value.to_string());
    let type_id = model.type_id.map(|value| value.to_string());
    let is_epic = fetch_is_epic(pool, model.type_id).await?;
    let assigned_pod_id = model.assigned_pod_id.map(|value| value.to_string());
    let assigned_runner_id = model.assigned_runner_id.map(|value| value.to_string());
    let assigned_runner_detail =
        fetch_assigned_runner_detail(pool, model.assigned_runner_id).await?;
    let module_ids: Vec<String> = annotations
        .module_ids
        .iter()
        .map(ToString::to_string)
        .collect();
    let label_ids: Vec<String> = annotations
        .label_ids
        .iter()
        .map(ToString::to_string)
        .collect();
    let assignee_ids_vec: Vec<String> = annotations
        .assignee_ids
        .iter()
        .map(ToString::to_string)
        .collect();
    let module_refs: Vec<&str> = module_ids.iter().map(String::as_str).collect();
    let label_refs: Vec<&str> = label_ids.iter().map(String::as_str).collect();
    let assignee_refs: Vec<&str> = assignee_ids_vec.iter().map(String::as_str).collect();
    let render = |dt: &sea_orm::entity::prelude::DateTimeWithTimeZone| {
        pidash_compat::datetime::render_datetime_in(dt, timezone)
    };
    let created_at = render(&model.created_at);
    let updated_at = render(&model.updated_at);
    let completed_at = model.completed_at.as_ref().map(render);
    let archived_at = model.archived_at.map(|date| date.to_string());
    let start_date = model.start_date.map(|date| date.to_string());
    let target_date = model.target_date.map(|date| date.to_string());
    let created_by = model.created_by_id.map(|value| value.to_string());
    let updated_by = model.updated_by_id.map(|value| value.to_string());
    let base = IssueDetailBaseRow {
        id: id.as_str(),
        name: model.name.as_str(),
        state_id: state_id.as_deref(),
        sort_order: model.sort_order,
        completed_at: completed_at.as_deref(),
        estimate_point: estimate_point.as_deref(),
        priority: model.priority.as_str(),
        complexity_score: model.complexity_score,
        start_date: start_date.as_deref(),
        target_date: target_date.as_deref(),
        sequence_id: model.sequence_id,
        project_id: project_id.as_str(),
        parent_id: parent_id.as_deref(),
        cycle_id: Some(cycle_id.as_deref()),
        type_id: type_id.as_deref(),
        is_epic,
        assigned_pod_id: assigned_pod_id.as_deref(),
        assigned_runner_id: assigned_runner_id.as_deref(),
        agent_executor: model.agent_executor.as_deref(),
        work_type: model.work_type.as_deref(),
        module_ids: Some(module_refs),
        label_ids: Some(label_refs),
        assignee_ids: Some(assignee_refs),
        sub_issues_count: Some(annotations.sub_issues_count),
        created_at: created_at.as_str(),
        updated_at: updated_at.as_str(),
        created_by: created_by.as_deref(),
        updated_by: updated_by.as_deref(),
        attachment_count: Some(annotations.attachment_count),
        link_count: Some(annotations.link_count),
        is_draft: model.is_draft,
        archived_at: archived_at.as_deref(),
        is_synced: synced,
    };
    let ticker_input = ticker.as_ref().map(|ticker| AgentTickerInput {
        ticker,
        policy: &policy,
        state: state_ref,
    });
    let latest_row = runs.latest.as_ref().map(RenderedAgentRun::detail_row);
    let active_row = runs.active.as_ref().map(RenderedAgentRun::detail_row);
    let detail = IssueDetailRow {
        base,
        description_html: model.description_html.as_str(),
        is_subscribed: annotations.is_subscribed.unwrap_or(false),
        is_intake: None,
        ticker: ticker_input,
        latest_run: latest_row,
        active_run: active_row,
        run_count: runs.count,
        run_total_tokens: runs.total_tokens,
        blockers: &blockers,
        assigned_runner_detail,
    };
    let view = issue_detail_to_representation(&detail);
    let value = serde_json::to_value(&view).map_err(|_| internal())?;
    let Value::Object(mut body) = value else {
        return Err(internal());
    };
    if !with_subscribed {
        body.remove("is_subscribed");
    }
    Ok(body)
}

/// Render the PATCH `current_instance` before-image: the 36-key detail form
/// (no `is_subscribed`), spaced exactly like Python's `json.dumps`.
pub async fn current_instance(
    pool: &sqlx::PgPool,
    issue: &LoadedIssue,
    timezone: &Tz,
) -> Result<String, OpError> {
    let body = detail_map(pool, issue, timezone, false).await?;
    to_spaced_json(&Value::Object(body)).ok_or_else(internal)
}

pub async fn put_m2m(
    pool: &sqlx::PgPool,
    issue_id: Uuid,
) -> Result<(Vec<Uuid>, Vec<Uuid>), OpError> {
    let db = orm(pool);
    let assignees: Vec<Uuid> = users::Entity::find()
        .select_only()
        .column(users::Column::Id)
        .join(
            JoinType::InnerJoin,
            issue_assignees::Relation::Users3.def().rev(),
        )
        .filter(issue_assignees::Column::IssueId.eq(issue_id))
        .order_by_desc(users::Column::CreatedAt)
        .into_tuple()
        .all(&db)
        .await
        .map_err(|_| internal())?;
    let labels: Vec<Uuid> = labels::Entity::find()
        .select_only()
        .column(labels::Column::Id)
        .join(
            JoinType::InnerJoin,
            issue_labels::Relation::Labels.def().rev(),
        )
        .filter(issue_labels::Column::IssueId.eq(issue_id))
        .filter(labels::Column::DeletedAt.is_null())
        .order_by_desc(labels::Column::CreatedAt)
        .into_tuple()
        .all(&db)
        .await
        .map_err(|_| internal())?;
    Ok((assignees, labels))
}

/// Render `serializer.data` after a PUT save off the post-write snapshot:
/// the 43-key create representation plus the fresh m2m members, datetimes
/// in the request user's zone, `assignee_ids`/`label_ids` echoed from the
/// raw input.
pub async fn put_response(
    pool: &sqlx::PgPool,
    issue: &LoadedIssue,
    timezone: &Tz,
    initial_assignees: Option<&Value>,
    initial_labels: Option<&Value>,
) -> Result<String, OpError> {
    let model = &issue.model;
    let (assignees, labels) = put_m2m(pool, model.id).await?;
    let render = |dt: &sea_orm::entity::prelude::DateTimeWithTimeZone| {
        pidash_compat::datetime::render_datetime_in(dt, timezone)
    };
    let id = model.id.to_string();
    let project = model.project_id.to_string();
    let workspace = model.workspace_id.to_string();
    let state = model.state_id.map(|value| value.to_string());
    let state_id = model.state_id.map(|value| value.to_string());
    let parent = model.parent_id.map(|value| value.to_string());
    let parent_id = model.parent_id.map(|value| value.to_string());
    let estimate_point = model.estimate_point_id.map(|value| value.to_string());
    let issue_type = model.type_id.map(|value| value.to_string());
    let assigned_pod_id = model.assigned_pod_id.map(|value| value.to_string());
    let assigned_runner_id = model.assigned_runner_id.map(|value| value.to_string());
    let created_at = render(&model.created_at);
    let updated_at = render(&model.updated_at);
    let deleted_at = model.deleted_at.as_ref().map(render);
    let completed_at = model.completed_at.as_ref().map(render);
    let archived_at = model.archived_at.map(|date| date.to_string());
    let start_date = model.start_date.map(|date| date.to_string());
    let target_date = model.target_date.map(|date| date.to_string());
    let created_by = model.created_by_id.map(|value| value.to_string());
    let updated_by = model.updated_by_id.map(|value| value.to_string());
    let assignee_strs: Vec<String> = assignees.iter().map(ToString::to_string).collect();
    let label_strs: Vec<String> = labels.iter().map(ToString::to_string).collect();
    let assignee_refs: Vec<&str> = assignee_strs.iter().map(String::as_str).collect();
    let label_refs: Vec<&str> = label_strs.iter().map(String::as_str).collect();
    let create_row = IssueCreateRow {
        id: id.as_str(),
        project: project.as_str(),
        workspace: workspace.as_str(),
        project_id: project.as_str(),
        workspace_id: workspace.as_str(),
        state: state.as_deref(),
        state_id: state_id.as_deref(),
        estimate_point: estimate_point.as_deref(),
        parent: parent.as_deref(),
        parent_id: parent_id.as_deref(),
        issue_type: issue_type.as_deref(),
        assigned_pod_id: assigned_pod_id.as_deref(),
        assigned_runner_id: assigned_runner_id.as_deref(),
        assignees: &assignee_refs,
        labels: &label_refs,
        name: model.name.as_str(),
        description_json: &model.description_json,
        description_html: model.description_html.as_str(),
        description_stripped: model.description_stripped.as_deref(),
        description_binary: model.description_binary.as_deref(),
        priority: model.priority.as_str(),
        complexity_score: model.complexity_score,
        start_date: start_date.as_deref(),
        target_date: target_date.as_deref(),
        sequence_id: model.sequence_id,
        sort_order: model.sort_order,
        completed_at: completed_at.as_deref(),
        archived_at: archived_at.as_deref(),
        is_draft: model.is_draft,
        external_source: model.external_source.as_deref(),
        external_id: model.external_id.as_deref(),
        git_work_branch: model.git_work_branch.as_str(),
        created_via: model.created_via.as_deref(),
        agent_executor: model.agent_executor.as_deref(),
        work_type: model.work_type.as_deref(),
        point: model.point,
        deleted_at: deleted_at.as_deref(),
        created_at: created_at.as_str(),
        updated_at: updated_at.as_str(),
        created_by: created_by.as_deref(),
        updated_by: updated_by.as_deref(),
    };
    let view = issue_create_to_representation(&create_row, initial_assignees, initial_labels);
    serde_json::to_string(&view).map_err(|_| internal())
}

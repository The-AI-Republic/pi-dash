//! Read loaders for the web issue-update response renderers.
//!
//! The presentation module (`app_issues::render`) is wire-only: these
//! loaders own the queries it used to run (ticker, clock policy, runs,
//! blocker summary, sync probe, epic flag, runner detail, saved m2m rows)
//! and hand back owned values the serializer consumes.

use pidash_db::entity::{issue_assignees, issue_labels, issue_types, labels, projects, users};
use pidash_db::tasks_ticker::models::issue_agent_ticker::{tickers_for_issue, IssueAgentTicker};
use sea_orm::{
    ColumnTrait, EntityTrait, JoinType, QueryFilter, QueryOrder, QuerySelect, RelationTrait,
};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::app_issues::agent_runs::{self, IssueAgentRuns};
use crate::app_issues::serializers_engage;
use crate::orchestration::blockers::RelationsSummary;
use crate::orchestration::clock::ProjectClockPolicy;

use super::{fetch_blocker_summary, work_items::fetch_assigned_runner_detail, Error, LoadedIssue};

fn orm(pool: &PgPool) -> sea_orm::DatabaseConnection {
    pidash_db::pool::sea_orm_connection(pool)
}

/// The detail reads the web update response renders from one issue
/// snapshot.
pub struct WebIssueReads {
    ticker: Option<IssueAgentTicker>,
    policy: ProjectClockPolicy,
    runs: IssueAgentRuns,
    blockers: RelationsSummary,
    synced: bool,
    is_epic: bool,
    assigned_runner_detail: Option<Value>,
}

impl WebIssueReads {
    pub fn ticker(&self) -> Option<&IssueAgentTicker> {
        self.ticker.as_ref()
    }

    pub fn policy(&self) -> &ProjectClockPolicy {
        &self.policy
    }

    pub fn runs(&self) -> &IssueAgentRuns {
        &self.runs
    }

    pub fn blockers(&self) -> &RelationsSummary {
        &self.blockers
    }

    pub fn synced(&self) -> bool {
        self.synced
    }

    pub fn is_epic(&self) -> bool {
        self.is_epic
    }

    pub fn assigned_runner_detail(&self) -> Option<&Value> {
        self.assigned_runner_detail.as_ref()
    }
}

/// The saved assignee/label ids the PUT response echoes via `m2m`.
pub struct SavedM2m {
    pub assignees: Vec<Uuid>,
    pub labels: Vec<Uuid>,
}

async fn fetch_ticker(pool: &PgPool, issue_id: Uuid) -> Result<Option<IssueAgentTicker>, Error> {
    let rows = tickers_for_issue(&orm(pool), issue_id)
        .await
        .map_err(|_| Error::Failed("web-issue-reads:ticker"))?;
    Ok(rows.into_iter().find(|ticker| ticker.deleted_at.is_none()))
}

async fn fetch_clock_policy(pool: &PgPool, project_id: Uuid) -> Result<ProjectClockPolicy, Error> {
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
        .map_err(|_| Error::Failed("web-issue-reads:clock-policy"))?;
    let Some((ticking, max_ticks, interval, review_interval, test_interval, settings)) = row else {
        return Err(Error::Failed("web-issue-reads:clock-policy"));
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

async fn fetch_is_epic(pool: &PgPool, type_id: Option<Uuid>) -> Result<bool, Error> {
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
        .map_err(|_| Error::Failed("web-issue-reads:is-epic"))?;
    value.ok_or(Error::Failed("web-issue-reads:is-epic"))
}

/// Load the detail reads the web update response renders for `issue`.
pub async fn load_web_issue_reads(
    pool: &PgPool,
    issue: &LoadedIssue,
) -> Result<WebIssueReads, Error> {
    let model = &issue.model;
    let ticker = fetch_ticker(pool, model.id).await?;
    let policy = match ticker {
        Some(_) => fetch_clock_policy(pool, model.project_id).await?,
        None => ProjectClockPolicy::default(),
    };
    let runs = agent_runs::issue_agent_runs(pool, model.id)
        .await
        .map_err(|_| Error::Failed("web-issue-reads:runs"))?;
    let blockers = fetch_blocker_summary(pool, &model.id).await?;
    let synced = if model
        .external_source
        .as_deref()
        .is_some_and(|source| !source.is_empty())
    {
        let db = orm(pool);
        serializers_engage::git_issue_synced(&db, model.id)
            .await
            .map_err(|_| Error::Failed("web-issue-reads:synced"))?
    } else {
        false
    };
    let is_epic = fetch_is_epic(pool, model.type_id).await?;
    let assigned_runner_detail =
        fetch_assigned_runner_detail(pool, model.assigned_runner_id).await?;
    Ok(WebIssueReads {
        ticker,
        policy,
        runs,
        blockers,
        synced,
        is_epic,
        assigned_runner_detail,
    })
}

/// Load the saved assignee/label ids (through rows included, newest-first)
/// the PUT response renders.
pub async fn load_saved_m2m(pool: &PgPool, issue_id: Uuid) -> Result<SavedM2m, Error> {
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
        .map_err(|_| Error::Failed("web-issue-reads:put-assignees"))?;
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
        .map_err(|_| Error::Failed("web-issue-reads:put-labels"))?;
    Ok(SavedM2m { assignees, labels })
}

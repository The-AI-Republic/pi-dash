//! Scheduler read loaders: the shared queries the web scheduler list, the
//! v1 workspace list and their operations read.
//!
//! Each function keeps the SQL semantics of the handler copies it replaces:
//! live schedulers ordered by name, the workspace list's visible bindings
//! (soft-delete scope, `select_related` legs, active project membership,
//! non-archived projects) and the workspace-lite row the v1 `expand=workspace`
//! renders.

use chrono::{DateTime, Utc};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ColumnTrait, EntityTrait, FromQueryResult, JoinType, QueryFilter, QueryOrder, QuerySelect,
    RelationTrait,
};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use pidash_db::entity::{
    agent_run, pod, project_members, projects, scheduler_bindings, schedulers, workspaces,
};

use super::{DbError, Error};

/// One `schedulers` row: the columns the scheduler serializers render.
#[derive(Debug, Clone, PartialEq, FromQueryResult)]
pub struct SchedulerRow {
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub prompt: String,
    pub source: String,
    pub is_enabled: bool,
    pub color: String,
}

/// One binding row with its `select_related("scheduler", "last_run", "pod")`
/// legs: the columns the binding serializer renders.
#[derive(Debug, Clone, PartialEq, FromQueryResult)]
pub struct BindingRow {
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub project_id: Uuid,
    pub scheduler_id: Uuid,
    pub dtstart: DateTime<Utc>,
    pub tzid: String,
    pub rrule: String,
    pub rdates: Value,
    pub exdates: Value,
    pub extra_context: String,
    pub enabled: bool,
    pub outcome_mode: String,
    pub next_run_at: Option<DateTime<Utc>>,
    pub last_run_id: Option<Uuid>,
    pub last_error: String,
    pub pod_id: Option<Uuid>,
    pub scheduler_slug: String,
    pub scheduler_name: String,
    pub pod_name: Option<String>,
    pub last_run_status: Option<String>,
    pub last_run_started_at: Option<DateTime<Utc>>,
    pub last_run_ended_at: Option<DateTime<Utc>>,
}

/// The workspace-lite row (`WorkspaceLiteSerializer`): name and slug, with
/// the id supplied by the caller's grant.
#[derive(Debug, Clone, PartialEq, Eq, FromQueryResult)]
pub struct WorkspaceLiteRow {
    pub name: String,
    pub slug: String,
}

/// The `schedulers` columns every read projects.
const SCHEDULER_COLUMNS: [schedulers::Column; 11] = [
    schedulers::Column::CreatedAt,
    schedulers::Column::UpdatedAt,
    schedulers::Column::Id,
    schedulers::Column::WorkspaceId,
    schedulers::Column::Slug,
    schedulers::Column::Name,
    schedulers::Column::Description,
    schedulers::Column::Prompt,
    schedulers::Column::Source,
    schedulers::Column::IsEnabled,
    schedulers::Column::Color,
];

/// The `scheduler_bindings` columns every binding render projects.
const BINDING_COLUMNS: [scheduler_bindings::Column; 18] = [
    scheduler_bindings::Column::CreatedAt,
    scheduler_bindings::Column::UpdatedAt,
    scheduler_bindings::Column::Id,
    scheduler_bindings::Column::WorkspaceId,
    scheduler_bindings::Column::ProjectId,
    scheduler_bindings::Column::SchedulerId,
    scheduler_bindings::Column::Dtstart,
    scheduler_bindings::Column::Tzid,
    scheduler_bindings::Column::Rrule,
    scheduler_bindings::Column::Rdates,
    scheduler_bindings::Column::Exdates,
    scheduler_bindings::Column::ExtraContext,
    scheduler_bindings::Column::Enabled,
    scheduler_bindings::Column::OutcomeMode,
    scheduler_bindings::Column::NextRunAt,
    scheduler_bindings::Column::LastRunId,
    scheduler_bindings::Column::LastError,
    scheduler_bindings::Column::PodId,
];

/// The workspace list's scheduler statement: live schedulers of one
/// workspace ordered by name.
pub fn workspace_schedulers_query(workspace_id: Uuid) -> sea_orm::Select<schedulers::Entity> {
    schedulers::Entity::find()
        .select_only()
        .columns(SCHEDULER_COLUMNS)
        .filter(schedulers::Column::DeletedAt.is_null())
        .filter(schedulers::Column::WorkspaceId.eq(workspace_id))
        .order_by_asc(schedulers::Column::Name)
}

/// The binding render select with its `select_related` legs (`scheduler`,
/// `last_run`, `pod`): every output name is unique by construction.
pub fn binding_select() -> sea_orm::Select<scheduler_bindings::Entity> {
    scheduler_bindings::Entity::find()
        .select_only()
        .columns(BINDING_COLUMNS)
        .column_as(
            Expr::col((schedulers::Entity, schedulers::Column::Slug)),
            "scheduler_slug",
        )
        .column_as(
            Expr::col((schedulers::Entity, schedulers::Column::Name)),
            "scheduler_name",
        )
        .column_as(Expr::col((pod::Entity, pod::Column::Name)), "pod_name")
        .column_as(
            Expr::col((agent_run::Entity, agent_run::Column::Status)),
            "last_run_status",
        )
        .column_as(
            Expr::col((agent_run::Entity, agent_run::Column::StartedAt)),
            "last_run_started_at",
        )
        .column_as(
            Expr::col((agent_run::Entity, agent_run::Column::EndedAt)),
            "last_run_ended_at",
        )
        .join(
            JoinType::InnerJoin,
            scheduler_bindings::Relation::Schedulers.def(),
        )
        .join(JoinType::LeftJoin, scheduler_bindings::Relation::Pod.def())
        .join(
            JoinType::LeftJoin,
            scheduler_bindings::Relation::AgentRun.def(),
        )
}

/// The workspace-list visible bindings: live bindings of the given
/// schedulers on non-archived projects where the caller holds an active
/// project membership (the membership span is a plain join, as in the
/// handler query), newest first.
pub fn workspace_bindings_query(
    scheduler_ids: &[Uuid],
    actor_id: Uuid,
) -> sea_orm::Select<scheduler_bindings::Entity> {
    binding_select()
        .join(
            JoinType::InnerJoin,
            scheduler_bindings::Relation::Projects.def(),
        )
        .join(
            JoinType::InnerJoin,
            projects::Entity::belongs_to(project_members::Entity)
                .from(projects::Column::Id)
                .to(project_members::Column::ProjectId)
                .into(),
        )
        .filter(scheduler_bindings::Column::DeletedAt.is_null())
        .filter(scheduler_bindings::Column::SchedulerId.is_in(scheduler_ids.iter().copied()))
        .filter(projects::Column::ArchivedAt.is_null())
        .filter(project_members::Column::MemberId.eq(actor_id))
        .filter(project_members::Column::IsActive.eq(true))
        .order_by_desc(scheduler_bindings::Column::CreatedAt)
}

/// Load the live schedulers of a workspace ordered by name.
pub async fn load_workspace_schedulers(
    pool: &PgPool,
    workspace_id: Uuid,
) -> Result<Vec<SchedulerRow>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    Ok(workspace_schedulers_query(workspace_id)
        .into_model::<SchedulerRow>()
        .all(&db)
        .await
        .map_err(|error| DbError::from_orm("schedulers-list", error))?)
}

/// Load the caller-visible workspace bindings for the given schedulers,
/// newest first. An empty scheduler set reads no bindings rows.
pub async fn load_visible_workspace_bindings(
    pool: &PgPool,
    scheduler_ids: &[Uuid],
    actor_id: Uuid,
) -> Result<Vec<BindingRow>, Error> {
    if scheduler_ids.is_empty() {
        return Ok(Vec::new());
    }
    let db = pidash_db::pool::sea_orm_connection(pool);
    Ok(workspace_bindings_query(scheduler_ids, actor_id)
        .into_model::<BindingRow>()
        .all(&db)
        .await
        .map_err(|error| DbError::from_orm("bindings-list", error))?)
}

/// Load the workspace name and slug for the v1 `expand=workspace` value.
pub async fn load_workspace_lite(
    pool: &PgPool,
    workspace_id: Uuid,
) -> Result<Option<WorkspaceLiteRow>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    workspaces::Entity::find_by_id(workspace_id)
        .select_only()
        .columns([workspaces::Column::Name, workspaces::Column::Slug])
        .into_model::<WorkspaceLiteRow>()
        .one(&db)
        .await
        .map_err(|error| DbError::from_orm("expand-workspace", error))
        .map_err(Error::from)
}

#[cfg(test)]
mod tests {
    use sea_orm::{DbBackend, QueryTrait};

    use super::*;

    #[test]
    fn workspace_schedulers_statement_scopes_live_rows_and_orders_by_name() {
        let workspace_id = Uuid::nil();
        let sql = workspace_schedulers_query(workspace_id)
            .build(DbBackend::Postgres)
            .to_string();
        assert!(sql.contains("\"deleted_at\" IS NULL"), "{sql}");
        assert!(
            sql.contains("ORDER BY \"schedulers\".\"name\" ASC"),
            "{sql}"
        );
        assert!(sql.contains("\"workspace_id\""), "{sql}");
    }

    #[test]
    fn workspace_bindings_statement_filters_visibility_and_orders_newest() {
        let ids = [Uuid::nil()];
        let actor_id = Uuid::nil();
        let sql = workspace_bindings_query(&ids, actor_id)
            .build(DbBackend::Postgres)
            .to_string();
        assert!(sql.contains("project_members"), "{sql}");
        assert!(sql.contains("\"is_active\" = TRUE"), "{sql}");
        assert!(sql.contains("\"archived_at\" IS NULL"), "{sql}");
        assert!(
            sql.contains("ORDER BY \"scheduler_bindings\".\"created_at\" DESC"),
            "{sql}"
        );
    }
}

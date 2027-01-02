//! Cycle-issue bridge write-path loaders: the live bridge row a cycle
//! issue removal validates and soft-deletes, read from the caller's
//! connection or locked under the transaction that owns the write.

use sea_orm::sea_query::LockType;
use sea_orm::{
    ColumnTrait, ConnectionTrait, EntityTrait, FromQueryResult, QueryFilter, QuerySelect,
    QueryTrait,
};
use sqlx::PgPool;
use uuid::Uuid;

use pidash_db::entity::cycle_issues;

use super::{DbError, Error};

/// The live bridge fields the remove-issue write needs from the row.
#[derive(Debug, Clone, PartialEq, Eq, FromQueryResult)]
pub struct CycleIssueWriteRow {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub project_id: Uuid,
    pub cycle_id: Uuid,
    pub issue_id: Uuid,
}

fn cycle_issue_write_select(
    workspace_id: Uuid,
    project_id: Uuid,
    cycle_id: Uuid,
    issue_id: Uuid,
) -> sea_orm::Select<cycle_issues::Entity> {
    cycle_issues::Entity::find()
        .select_only()
        .columns([
            cycle_issues::Column::Id,
            cycle_issues::Column::WorkspaceId,
            cycle_issues::Column::ProjectId,
            cycle_issues::Column::CycleId,
            cycle_issues::Column::IssueId,
        ])
        .filter(cycle_issues::Column::WorkspaceId.eq(workspace_id))
        .filter(cycle_issues::Column::ProjectId.eq(project_id))
        .filter(cycle_issues::Column::CycleId.eq(cycle_id))
        .filter(cycle_issues::Column::IssueId.eq(issue_id))
        .filter(cycle_issues::Column::DeletedAt.is_null())
}

/// Load one live cycle-issue bridge row scoped to its workspace, project,
/// cycle and issue.
pub async fn load_cycle_issue_for_write(
    pool: &PgPool,
    workspace_id: Uuid,
    project_id: Uuid,
    cycle_id: Uuid,
    issue_id: Uuid,
) -> Result<Option<CycleIssueWriteRow>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    Ok(
        cycle_issue_write_select(workspace_id, project_id, cycle_id, issue_id)
            .into_model::<CycleIssueWriteRow>()
            .one(&db)
            .await
            .map_err(|error| DbError::from_orm("load-cycle-issue-write", error))?,
    )
}

fn cycle_issue_lock_select(
    workspace_id: Uuid,
    project_id: Uuid,
    bridge_id: Uuid,
) -> sea_orm::Select<cycle_issues::Entity> {
    cycle_issues::Entity::find()
        .select_only()
        .columns([
            cycle_issues::Column::Id,
            cycle_issues::Column::WorkspaceId,
            cycle_issues::Column::ProjectId,
            cycle_issues::Column::CycleId,
            cycle_issues::Column::IssueId,
        ])
        .filter(cycle_issues::Column::Id.eq(bridge_id))
        .filter(cycle_issues::Column::WorkspaceId.eq(workspace_id))
        .filter(cycle_issues::Column::ProjectId.eq(project_id))
        .filter(cycle_issues::Column::DeletedAt.is_null())
}

/// [`load_cycle_issue_for_write`] by bridge id, holding the row under
/// `FOR NO KEY UPDATE OF cycle_issues` until the surrounding transaction
/// ends.
pub async fn lock_cycle_issue_for_write_on<C: ConnectionTrait>(
    db: &C,
    workspace_id: Uuid,
    project_id: Uuid,
    bridge_id: Uuid,
) -> Result<Option<CycleIssueWriteRow>, Error> {
    let mut select = cycle_issue_lock_select(workspace_id, project_id, bridge_id);
    QueryTrait::query(&mut select).lock_with_tables(LockType::NoKeyUpdate, [cycle_issues::Entity]);
    Ok(select
        .into_model::<CycleIssueWriteRow>()
        .one(db)
        .await
        .map_err(|error| DbError::from_orm("lock-cycle-issue-write", error))?)
}

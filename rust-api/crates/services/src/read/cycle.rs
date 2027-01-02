//! Cycle write-path loaders: the live row a cycle write validates and
//! stamps, read from the caller's connection or locked under the
//! transaction that owns the write.

use chrono::{DateTime, Utc};
use sea_orm::sea_query::LockType;
use sea_orm::{
    ColumnTrait, ConnectionTrait, EntityTrait, FromQueryResult, QueryFilter, QuerySelect,
    QueryTrait,
};
use sqlx::PgPool;
use uuid::Uuid;

use pidash_db::entity::cycles;

use super::{DbError, Error};

/// The live cycle fields the archive/unarchive writes need from the row:
/// the end date the archive guard reads, plus the tenant columns the
/// write scopes to.
#[derive(Debug, Clone, PartialEq, Eq, FromQueryResult)]
pub struct CycleWriteRow {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub project_id: Uuid,
    pub end_date: Option<DateTime<Utc>>,
    pub archived_at: Option<DateTime<Utc>>,
}

fn cycle_write_select(
    workspace_id: Uuid,
    project_id: Uuid,
    cycle_id: Uuid,
) -> sea_orm::Select<cycles::Entity> {
    cycles::Entity::find()
        .select_only()
        .columns([
            cycles::Column::Id,
            cycles::Column::WorkspaceId,
            cycles::Column::ProjectId,
            cycles::Column::EndDate,
            cycles::Column::ArchivedAt,
        ])
        .filter(cycles::Column::Id.eq(cycle_id))
        .filter(cycles::Column::WorkspaceId.eq(workspace_id))
        .filter(cycles::Column::ProjectId.eq(project_id))
        .filter(cycles::Column::DeletedAt.is_null())
}

/// Load one live cycle row scoped to its workspace and project.
///
/// `None` when no live row matches (including a row moved to another
/// project or deleted).
pub async fn load_cycle_for_write(
    pool: &PgPool,
    workspace_id: Uuid,
    project_id: Uuid,
    cycle_id: Uuid,
) -> Result<Option<CycleWriteRow>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    Ok(cycle_write_select(workspace_id, project_id, cycle_id)
        .into_model::<CycleWriteRow>()
        .one(&db)
        .await
        .map_err(|error| DbError::from_orm("load-cycle-write", error))?)
}

/// [`load_cycle_for_write`] holding the row under `FOR NO KEY UPDATE OF
/// cycles` until the surrounding transaction ends.
pub async fn lock_cycle_for_write_on<C: ConnectionTrait>(
    db: &C,
    workspace_id: Uuid,
    project_id: Uuid,
    cycle_id: Uuid,
) -> Result<Option<CycleWriteRow>, Error> {
    let mut select = cycle_write_select(workspace_id, project_id, cycle_id);
    QueryTrait::query(&mut select).lock_with_tables(LockType::NoKeyUpdate, [cycles::Entity]);
    Ok(select
        .into_model::<CycleWriteRow>()
        .one(db)
        .await
        .map_err(|error| DbError::from_orm("lock-cycle-write", error))?)
}

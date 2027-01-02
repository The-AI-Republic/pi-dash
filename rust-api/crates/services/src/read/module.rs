//! Module write-path loaders: the live row a module write validates and
//! stamps, read from the caller's connection or locked under the
//! transaction that owns the write.

use chrono::{DateTime, Utc};
use sea_orm::sea_query::LockType;
use sea_orm::{
    ColumnTrait, ConnectionTrait, EntityTrait, FromQueryResult, QueryFilter, QueryOrder,
    QuerySelect, QueryTrait,
};
use sqlx::PgPool;
use uuid::Uuid;

use pidash_db::entity::{module_issues, modules};

use super::{DbError, Error};

/// The live module fields the archive/unarchive writes need from the row:
/// the status the archive guard reads, plus the tenant columns the write
/// scopes to.
#[derive(Debug, Clone, PartialEq, Eq, FromQueryResult)]
pub struct ModuleWriteRow {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    pub status: String,
    pub archived_at: Option<DateTime<Utc>>,
}

fn module_write_select(
    workspace_id: Uuid,
    project_id: Uuid,
    module_id: Uuid,
) -> sea_orm::Select<modules::Entity> {
    modules::Entity::find()
        .select_only()
        .columns([
            modules::Column::Id,
            modules::Column::WorkspaceId,
            modules::Column::ProjectId,
            modules::Column::Name,
            modules::Column::Status,
            modules::Column::ArchivedAt,
        ])
        .filter(modules::Column::Id.eq(module_id))
        .filter(modules::Column::WorkspaceId.eq(workspace_id))
        .filter(modules::Column::ProjectId.eq(project_id))
        .filter(modules::Column::DeletedAt.is_null())
}

/// Load one live module row scoped to its workspace and project.
///
/// `None` when no live row matches (including a row moved to another
/// project or deleted).
pub async fn load_module_for_write(
    pool: &PgPool,
    workspace_id: Uuid,
    project_id: Uuid,
    module_id: Uuid,
) -> Result<Option<ModuleWriteRow>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    Ok(module_write_select(workspace_id, project_id, module_id)
        .into_model::<ModuleWriteRow>()
        .one(&db)
        .await
        .map_err(|error| DbError::from_orm("load-module-write", error))?)
}

/// [`load_module_for_write`] holding the row under `FOR NO KEY UPDATE OF
/// modules` until the surrounding transaction ends.
pub async fn lock_module_for_write_on<C: ConnectionTrait>(
    db: &C,
    workspace_id: Uuid,
    project_id: Uuid,
    module_id: Uuid,
) -> Result<Option<ModuleWriteRow>, Error> {
    let mut select = module_write_select(workspace_id, project_id, module_id);
    QueryTrait::query(&mut select).lock_with_tables(LockType::NoKeyUpdate, [modules::Entity]);
    Ok(select
        .into_model::<ModuleWriteRow>()
        .one(db)
        .await
        .map_err(|error| DbError::from_orm("lock-module-write", error))?)
}

/// The live bridge issue ids of one module, newest bridge first.
///
/// The delete activity payload reads these before the module and its
/// bridges are soft-deleted.
pub async fn load_module_issue_ids(pool: &PgPool, module_id: Uuid) -> Result<Vec<Uuid>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    load_module_issue_ids_on(&db, module_id).await
}

/// [`load_module_issue_ids`] on a caller's connection or transaction.
pub async fn load_module_issue_ids_on<C: ConnectionTrait>(
    db: &C,
    module_id: Uuid,
) -> Result<Vec<Uuid>, Error> {
    module_issues::Entity::find()
        .select_only()
        .column(module_issues::Column::IssueId)
        .filter(module_issues::Column::ModuleId.eq(module_id))
        .filter(module_issues::Column::DeletedAt.is_null())
        .order_by_desc(module_issues::Column::CreatedAt)
        .into_tuple::<Uuid>()
        .all(db)
        .await
        .map_err(|error| DbError::from_orm("load-module-issue-ids", error).into())
}

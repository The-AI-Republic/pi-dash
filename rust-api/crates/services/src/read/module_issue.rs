//! Module-issue bridge write-path loaders: the live bridge row a module
//! issue removal validates and soft-deletes, read from the caller's
//! connection or locked under the transaction that owns the write.

use sea_orm::sea_query::LockType;
use sea_orm::{
    ColumnTrait, ConnectionTrait, EntityTrait, FromQueryResult, QueryFilter, QuerySelect,
    QueryTrait,
};
use sqlx::PgPool;
use uuid::Uuid;

use pidash_db::entity::{module_issues, modules};

use super::{DbError, Error};

/// The live bridge fields the remove-issue write needs from the row.
#[derive(Debug, Clone, PartialEq, Eq, FromQueryResult)]
pub struct ModuleIssueWriteRow {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub project_id: Uuid,
    pub module_id: Uuid,
    pub issue_id: Uuid,
}

fn module_issue_write_select(
    workspace_id: Uuid,
    project_id: Uuid,
    module_id: Uuid,
    issue_id: Uuid,
) -> sea_orm::Select<module_issues::Entity> {
    module_issues::Entity::find()
        .select_only()
        .columns([
            module_issues::Column::Id,
            module_issues::Column::WorkspaceId,
            module_issues::Column::ProjectId,
            module_issues::Column::ModuleId,
            module_issues::Column::IssueId,
        ])
        .filter(module_issues::Column::WorkspaceId.eq(workspace_id))
        .filter(module_issues::Column::ProjectId.eq(project_id))
        .filter(module_issues::Column::ModuleId.eq(module_id))
        .filter(module_issues::Column::IssueId.eq(issue_id))
        .filter(module_issues::Column::DeletedAt.is_null())
}

/// Load one live module-issue bridge row scoped to its workspace, project,
/// module and issue.
pub async fn load_module_issue_for_write(
    pool: &PgPool,
    workspace_id: Uuid,
    project_id: Uuid,
    module_id: Uuid,
    issue_id: Uuid,
) -> Result<Option<ModuleIssueWriteRow>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    Ok(
        module_issue_write_select(workspace_id, project_id, module_id, issue_id)
            .into_model::<ModuleIssueWriteRow>()
            .one(&db)
            .await
            .map_err(|error| DbError::from_orm("load-module-issue-write", error))?,
    )
}

fn module_issue_lock_select(
    workspace_id: Uuid,
    project_id: Uuid,
    bridge_id: Uuid,
) -> sea_orm::Select<module_issues::Entity> {
    module_issues::Entity::find()
        .select_only()
        .columns([
            module_issues::Column::Id,
            module_issues::Column::WorkspaceId,
            module_issues::Column::ProjectId,
            module_issues::Column::ModuleId,
            module_issues::Column::IssueId,
        ])
        .filter(module_issues::Column::Id.eq(bridge_id))
        .filter(module_issues::Column::WorkspaceId.eq(workspace_id))
        .filter(module_issues::Column::ProjectId.eq(project_id))
        .filter(module_issues::Column::DeletedAt.is_null())
}

/// [`load_module_issue_for_write`] by bridge id, holding the row under
/// `FOR NO KEY UPDATE OF module_issues` until the surrounding transaction
/// ends.
pub async fn lock_module_issue_for_write_on<C: ConnectionTrait>(
    db: &C,
    workspace_id: Uuid,
    project_id: Uuid,
    bridge_id: Uuid,
) -> Result<Option<ModuleIssueWriteRow>, Error> {
    let mut select = module_issue_lock_select(workspace_id, project_id, bridge_id);
    QueryTrait::query(&mut select).lock_with_tables(LockType::NoKeyUpdate, [module_issues::Entity]);
    Ok(select
        .into_model::<ModuleIssueWriteRow>()
        .one(db)
        .await
        .map_err(|error| DbError::from_orm("lock-module-issue-write", error))?)
}

/// Load the live module name for one module scoped to workspace/project.
pub async fn load_module_name_for_write(
    pool: &PgPool,
    workspace_id: Uuid,
    project_id: Uuid,
    module_id: Uuid,
) -> Result<Option<String>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    modules::Entity::find()
        .select_only()
        .column(modules::Column::Name)
        .filter(modules::Column::Id.eq(module_id))
        .filter(modules::Column::WorkspaceId.eq(workspace_id))
        .filter(modules::Column::ProjectId.eq(project_id))
        .filter(modules::Column::DeletedAt.is_null())
        .into_tuple::<String>()
        .one(&db)
        .await
        .map_err(|error| Error::Db(DbError::from_orm("load-module-name-write", error)))
}

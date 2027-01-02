//! Transactional module writes for the shared module operations.
//!
//! The caller holds the module row lock on its transaction; every statement
//! here runs on that transaction's connection (`TxnConn`).

use chrono::{DateTime, Utc};
use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use uuid::Uuid;

use pidash_db::entity::{module_issues, modules, user_favorites, user_recent_visits};

use super::ctx::WriteCtx;
use super::error::DomainError;
use super::txn::WriteTxn;

/// Stamp a module's archive state: `archived_at` is `Some(now)` on archive
/// and `None` on unarchive, with `updated_at`/`updated_by_id` moving in
/// both directions. Archiving also soft-deletes the module's live
/// `user_favorites` rows for the same workspace and project (the
/// soft-deletion manager's queryset `delete()`, `db/mixins.py:48-53`); the
/// favorite rows are left untouched on unarchive.
pub async fn set_module_archive(
    ctx: &WriteCtx,
    txn: &mut WriteTxn,
    module_id: Uuid,
    workspace_id: Uuid,
    project_id: Uuid,
    archived_at: Option<DateTime<Utc>>,
    updated_at: DateTime<Utc>,
) -> Result<(), DomainError> {
    let db = txn.connection();
    let updated_stamp: sea_orm::prelude::DateTimeWithTimeZone = updated_at.into();
    let archived_stamp = archived_at.map(sea_orm::prelude::DateTimeWithTimeZone::from);
    let result = modules::Entity::update_many()
        .col_expr(modules::Column::ArchivedAt, Expr::value(archived_stamp))
        .col_expr(modules::Column::UpdatedAt, Expr::value(updated_stamp))
        .col_expr(
            modules::Column::UpdatedById,
            Expr::value(Some(ctx.actor.user_id)),
        )
        .filter(modules::Column::Id.eq(module_id))
        .filter(modules::Column::WorkspaceId.eq(workspace_id))
        .filter(modules::Column::ProjectId.eq(project_id))
        .filter(modules::Column::DeletedAt.is_null())
        .exec(&db)
        .await?;
    if result.rows_affected == 0 {
        return Err(DomainError::Db(sea_orm::DbErr::RecordNotFound(
            "modules".to_owned(),
        )));
    }
    if archived_at.is_some() {
        user_favorites::Entity::update_many()
            .col_expr(
                user_favorites::Column::DeletedAt,
                Expr::value(Some(updated_stamp)),
            )
            .filter(user_favorites::Column::WorkspaceId.eq(workspace_id))
            .filter(user_favorites::Column::ProjectId.eq(project_id))
            .filter(user_favorites::Column::EntityType.eq("module"))
            .filter(user_favorites::Column::EntityIdentifier.eq(Some(module_id)))
            .filter(user_favorites::Column::DeletedAt.is_null())
            .exec(&db)
            .await?;
    }
    Ok(())
}

/// Soft-delete one live module-issue bridge with the standard delete stamps:
/// `deleted_at` and `updated_at` take the operation time and
/// `updated_by_id` the acting user. A bridge that is already gone raises a
/// not-found domain error.
pub async fn soft_delete_module_issue(
    ctx: &WriteCtx,
    txn: &mut WriteTxn,
    bridge_id: Uuid,
    workspace_id: Uuid,
    project_id: Uuid,
    deleted_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
) -> Result<(), DomainError> {
    let db = txn.connection();
    let deleted_stamp: sea_orm::prelude::DateTimeWithTimeZone = deleted_at.into();
    let updated_stamp: sea_orm::prelude::DateTimeWithTimeZone = updated_at.into();
    let result = module_issues::Entity::update_many()
        .col_expr(
            module_issues::Column::DeletedAt,
            Expr::value(Some(deleted_stamp)),
        )
        .col_expr(module_issues::Column::UpdatedAt, Expr::value(updated_stamp))
        .col_expr(
            module_issues::Column::UpdatedById,
            Expr::value(Some(ctx.actor.user_id)),
        )
        .filter(module_issues::Column::Id.eq(bridge_id))
        .filter(module_issues::Column::WorkspaceId.eq(workspace_id))
        .filter(module_issues::Column::ProjectId.eq(project_id))
        .filter(module_issues::Column::DeletedAt.is_null())
        .exec(&db)
        .await?;
    if result.rows_affected == 0 {
        return Err(DomainError::Db(sea_orm::DbErr::RecordNotFound(
            "module_issues".to_owned(),
        )));
    }
    Ok(())
}

/// Soft-delete a module and run the delete fan-out in one transaction.
///
/// Stamps the module (`deleted_at`, `updated_at`, `updated_by_id`),
/// soft-deletes its live project-scoped bridge rows, soft-deletes the
/// project-scoped module favorites of every user, and hard-deletes the
/// workspace/project-scoped recent visits for the module. A missing live
/// module is `RecordNotFound("modules")`.
pub async fn delete_module(
    ctx: &WriteCtx,
    txn: &mut WriteTxn,
    module_id: Uuid,
    workspace_id: Uuid,
    project_id: Uuid,
    deleted_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
) -> Result<(), DomainError> {
    let db = txn.connection();
    let deleted_stamp: sea_orm::prelude::DateTimeWithTimeZone = deleted_at.into();
    let updated_stamp: sea_orm::prelude::DateTimeWithTimeZone = updated_at.into();
    let result = modules::Entity::update_many()
        .col_expr(modules::Column::DeletedAt, Expr::value(Some(deleted_stamp)))
        .col_expr(modules::Column::UpdatedAt, Expr::value(updated_stamp))
        .col_expr(
            modules::Column::UpdatedById,
            Expr::value(Some(ctx.actor.user_id)),
        )
        .filter(modules::Column::Id.eq(module_id))
        .filter(modules::Column::WorkspaceId.eq(workspace_id))
        .filter(modules::Column::ProjectId.eq(project_id))
        .filter(modules::Column::DeletedAt.is_null())
        .exec(&db)
        .await?;
    if result.rows_affected == 0 {
        return Err(DomainError::Db(sea_orm::DbErr::RecordNotFound(
            "modules".to_owned(),
        )));
    }
    module_issues::Entity::update_many()
        .col_expr(
            module_issues::Column::DeletedAt,
            Expr::value(Some(deleted_stamp)),
        )
        .filter(module_issues::Column::ModuleId.eq(module_id))
        .filter(module_issues::Column::ProjectId.eq(project_id))
        .filter(module_issues::Column::DeletedAt.is_null())
        .exec(&db)
        .await?;
    user_favorites::Entity::update_many()
        .col_expr(
            user_favorites::Column::DeletedAt,
            Expr::value(Some(deleted_stamp)),
        )
        .filter(user_favorites::Column::WorkspaceId.eq(workspace_id))
        .filter(user_favorites::Column::ProjectId.eq(project_id))
        .filter(user_favorites::Column::EntityType.eq("module"))
        .filter(user_favorites::Column::EntityIdentifier.eq(Some(module_id)))
        .filter(user_favorites::Column::DeletedAt.is_null())
        .exec(&db)
        .await?;
    user_recent_visits::Entity::delete_many()
        .filter(user_recent_visits::Column::WorkspaceId.eq(workspace_id))
        .filter(user_recent_visits::Column::ProjectId.eq(Some(project_id)))
        .filter(user_recent_visits::Column::EntityIdentifier.eq(Some(module_id)))
        .filter(user_recent_visits::Column::EntityName.eq("module"))
        .exec(&db)
        .await?;
    Ok(())
}

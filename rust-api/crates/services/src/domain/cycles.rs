//! Transactional cycle writes for the shared cycle operations.
//!
//! The caller holds the cycle row lock on its transaction; every statement
//! here runs on that transaction's connection (`TxnConn`).

use chrono::{DateTime, Utc};
use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use uuid::Uuid;

use pidash_db::entity::{cycle_issues, cycles, user_favorites, user_recent_visits};

use super::ctx::WriteCtx;
use super::error::DomainError;
use super::txn::WriteTxn;

/// Stamp a cycle's archive state: `archived_at` is `Some(now)` on archive
/// and `None` on unarchive, with `updated_at`/`updated_by_id` moving in
/// both directions. Archiving also soft-deletes the cycle's live
/// `user_favorites` rows for the same workspace and project (the
/// soft-deletion manager's queryset `delete()`, `db/mixins.py:48-53`); the
/// favorite rows are left untouched on unarchive.
pub async fn set_cycle_archive(
    ctx: &WriteCtx,
    txn: &mut WriteTxn,
    cycle_id: Uuid,
    workspace_id: Uuid,
    project_id: Uuid,
    archived_at: Option<DateTime<Utc>>,
    updated_at: DateTime<Utc>,
) -> Result<(), DomainError> {
    let db = txn.connection();
    let updated_stamp: sea_orm::prelude::DateTimeWithTimeZone = updated_at.into();
    let archived_stamp = archived_at.map(sea_orm::prelude::DateTimeWithTimeZone::from);
    let result = cycles::Entity::update_many()
        .col_expr(cycles::Column::ArchivedAt, Expr::value(archived_stamp))
        .col_expr(cycles::Column::UpdatedAt, Expr::value(updated_stamp))
        .col_expr(
            cycles::Column::UpdatedById,
            Expr::value(Some(ctx.actor.user_id)),
        )
        .filter(cycles::Column::Id.eq(cycle_id))
        .filter(cycles::Column::WorkspaceId.eq(workspace_id))
        .filter(cycles::Column::ProjectId.eq(project_id))
        .filter(cycles::Column::DeletedAt.is_null())
        .exec(&db)
        .await?;
    if result.rows_affected == 0 {
        return Err(DomainError::Db(sea_orm::DbErr::RecordNotFound(
            "cycles".to_owned(),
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
            .filter(user_favorites::Column::EntityType.eq("cycle"))
            .filter(user_favorites::Column::EntityIdentifier.eq(Some(cycle_id)))
            .filter(user_favorites::Column::DeletedAt.is_null())
            .exec(&db)
            .await?;
    }
    Ok(())
}

/// Soft-delete a cycle and run the delete fan-out in one transaction.
///
/// Stamps the cycle (`deleted_at`, `updated_at`, `updated_by_id`),
/// soft-deletes its live bridge rows by cycle id (the reverse-FK cascade
/// includes bridges that kept an old project id), soft-deletes the
/// project-scoped cycle favorites of every user, and hard-deletes the
/// workspace/project-scoped recent visits for the cycle. A missing live
/// cycle is `RecordNotFound("cycles")`.
pub async fn delete_cycle(
    ctx: &WriteCtx,
    txn: &mut WriteTxn,
    cycle_id: Uuid,
    workspace_id: Uuid,
    project_id: Uuid,
    deleted_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
) -> Result<(), DomainError> {
    let db = txn.connection();
    let deleted_stamp: sea_orm::prelude::DateTimeWithTimeZone = deleted_at.into();
    let updated_stamp: sea_orm::prelude::DateTimeWithTimeZone = updated_at.into();
    let result = cycles::Entity::update_many()
        .col_expr(cycles::Column::DeletedAt, Expr::value(Some(deleted_stamp)))
        .col_expr(cycles::Column::UpdatedAt, Expr::value(updated_stamp))
        .col_expr(
            cycles::Column::UpdatedById,
            Expr::value(Some(ctx.actor.user_id)),
        )
        .filter(cycles::Column::Id.eq(cycle_id))
        .filter(cycles::Column::WorkspaceId.eq(workspace_id))
        .filter(cycles::Column::ProjectId.eq(project_id))
        .filter(cycles::Column::DeletedAt.is_null())
        .exec(&db)
        .await?;
    if result.rows_affected == 0 {
        return Err(DomainError::Db(sea_orm::DbErr::RecordNotFound(
            "cycles".to_owned(),
        )));
    }
    cycle_issues::Entity::update_many()
        .col_expr(
            cycle_issues::Column::DeletedAt,
            Expr::value(Some(deleted_stamp)),
        )
        .filter(cycle_issues::Column::CycleId.eq(cycle_id))
        .filter(cycle_issues::Column::DeletedAt.is_null())
        .exec(&db)
        .await?;
    user_favorites::Entity::update_many()
        .col_expr(
            user_favorites::Column::DeletedAt,
            Expr::value(Some(deleted_stamp)),
        )
        .filter(user_favorites::Column::ProjectId.eq(project_id))
        .filter(user_favorites::Column::EntityType.eq("cycle"))
        .filter(user_favorites::Column::EntityIdentifier.eq(Some(cycle_id)))
        .filter(user_favorites::Column::DeletedAt.is_null())
        .exec(&db)
        .await?;
    user_recent_visits::Entity::delete_many()
        .filter(user_recent_visits::Column::WorkspaceId.eq(workspace_id))
        .filter(user_recent_visits::Column::ProjectId.eq(Some(project_id)))
        .filter(user_recent_visits::Column::EntityIdentifier.eq(Some(cycle_id)))
        .filter(user_recent_visits::Column::EntityName.eq("cycle"))
        .exec(&db)
        .await?;
    Ok(())
}

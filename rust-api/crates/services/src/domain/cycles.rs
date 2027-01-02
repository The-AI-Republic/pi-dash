//! Transactional cycle writes for the shared cycle operations.
//!
//! The caller holds the cycle row lock on its transaction; every statement
//! here runs on that transaction's connection (`TxnConn`).

use chrono::{DateTime, Utc};
use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use uuid::Uuid;

use pidash_db::entity::{cycles, user_favorites};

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

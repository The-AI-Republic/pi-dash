//! Transactional cycle-issue bridge writes for the shared cycle operations.
//!
//! The caller holds the bridge row lock on its transaction; every statement
//! here runs on that transaction's connection (`TxnConn`).

use chrono::{DateTime, Utc};
use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use uuid::Uuid;

use pidash_db::entity::cycle_issues;

use super::ctx::WriteCtx;
use super::error::DomainError;
use super::txn::WriteTxn;

/// Soft-delete one live cycle-issue bridge row: stamp `deleted_at`,
/// `updated_at` and `updated_by_id` on the tenant-scoped row.
pub async fn soft_delete_cycle_issue(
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
    let result = cycle_issues::Entity::update_many()
        .col_expr(
            cycle_issues::Column::DeletedAt,
            Expr::value(Some(deleted_stamp)),
        )
        .col_expr(cycle_issues::Column::UpdatedAt, Expr::value(updated_stamp))
        .col_expr(
            cycle_issues::Column::UpdatedById,
            Expr::value(Some(ctx.actor.user_id)),
        )
        .filter(cycle_issues::Column::Id.eq(bridge_id))
        .filter(cycle_issues::Column::WorkspaceId.eq(workspace_id))
        .filter(cycle_issues::Column::ProjectId.eq(project_id))
        .filter(cycle_issues::Column::DeletedAt.is_null())
        .exec(&db)
        .await?;
    if result.rows_affected == 0 {
        return Err(DomainError::Db(sea_orm::DbErr::RecordNotFound(
            "cycle_issues".to_owned(),
        )));
    }
    Ok(())
}

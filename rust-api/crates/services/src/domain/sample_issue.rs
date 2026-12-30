//! First-run sample issue writes (PDASHOSS01-395): the two `issues`
//! updates the sample start and its terminal hook make, kept in the
//! domain layer per the ORM write rule (design D7). The callers keep their
//! own reads, the state `IssueActivity` and the comments.
//!
//! Both writers take a SeaORM [`ConnectionTrait`], so a caller passes its
//! open sqlx transaction as `opendash_db::orm_tx::TxConn::new(&mut tx)`.

use chrono::{DateTime, Utc};
use opendash_db::entity as orm;
use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, ConnectionTrait, DbErr, EntityTrait, QueryFilter};
use uuid::Uuid;

/// `issue.save(update_fields=["state", "completed_at", "updated_at"])`:
/// the new state, `completed_at` (set for a completed group, cleared
/// otherwise) and `updated_at`.
pub async fn set_state(
    db: &impl ConnectionTrait,
    issue_id: Uuid,
    state_id: Uuid,
    completed_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Result<(), DbErr> {
    orm::issues::Entity::update_many()
        .col_expr(orm::issues::Column::StateId, Expr::value(state_id))
        .col_expr(orm::issues::Column::CompletedAt, Expr::value(completed_at))
        .col_expr(orm::issues::Column::UpdatedAt, Expr::value(now))
        .filter(orm::issues::Column::Id.eq(issue_id))
        .exec(db)
        .await?;
    Ok(())
}

/// Pin the sample issue to the runner a later start ran on:
/// `assigned_runner`, `assigned_pod` and `updated_at`.
pub async fn pin_runner(
    db: &impl ConnectionTrait,
    issue_id: Uuid,
    runner_id: Uuid,
    pod_id: Uuid,
    now: DateTime<Utc>,
) -> Result<(), DbErr> {
    orm::issues::Entity::update_many()
        .col_expr(
            orm::issues::Column::AssignedRunnerId,
            Expr::value(runner_id),
        )
        .col_expr(orm::issues::Column::AssignedPodId, Expr::value(pod_id))
        .col_expr(orm::issues::Column::UpdatedAt, Expr::value(now))
        .filter(orm::issues::Column::Id.eq(issue_id))
        .exec(db)
        .await?;
    Ok(())
}

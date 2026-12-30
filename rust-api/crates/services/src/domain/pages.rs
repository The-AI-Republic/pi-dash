//! `domain::pages`: the writes of a cross-project page move
//! (PDASHOSS01-347). Both drivers call [`move_to_project`]: the app
//! `page_move` (`app_pages`) and the v1 `page_move_inner`
//! (`v1_work_items::handlers_labels_pages`). The drivers own the request
//! contract (NEWPIDASH-240: body parse, target resolution, 404/409/400
//! answers, the read-back) and the permission gates; this module re-checks
//! the membership rule inside the transaction and does the writes.
//!
//! Permission rule: the caller must be an active ADMIN or MEMBER of BOTH
//! the source and the target project. A guest or viewer of either side, or
//! a member of only one side, is refused (403).
//!
//! A page reaches a project through its `project_pages` row, so a move
//! relinks that row; the `pages` row keeps its id, owner, body, labels and
//! versions, and only gains `moved_to_project` (plus a cleared `parent_id`
//! when the moved page had a parent). The subtree moves along; favourites
//! scoped to the source project are soft-deleted; the move is logged as a
//! `page_logs` row (`entity_name="moved_to_project"`). A locked page is
//! refused before anything is written.
//!
//! Reads and writes run on the [`WriteTxn`]'s SeaORM transaction through the
//! `pages`/`project_pages`/`user_favorites`/`page_logs` entities. The one
//! raw statement is the recursive subtree CTE ([`SUBTREE_SQL`]): SeaORM 1.1
//! has no recursive-CTE builder (`sea-query` 0.32's `WithClause` cannot
//! drive an entity select), so it stays SQL text, read-only.

use chrono::{DateTime, Utc};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, ConnectionTrait, DbBackend, EntityTrait,
    QueryFilter, QuerySelect, Statement,
};
use uuid::Uuid;

use opendash_db::entity::{page_logs, pages, project_members, project_pages, user_favorites};

use super::error::DomainError;
use super::txn::WriteTxn;
use super::WriteCtx;

/// `PageLog.entity_name` of a move (`page_move.py`, `MOVE_LOG_ENTITY_NAME`).
pub const MOVE_LOG_ENTITY_NAME: &str = "moved_to_project";
/// `PageLog.entity_type` of a move (`MOVE_LOG_ENTITY_TYPE`).
pub const MOVE_LOG_ENTITY_TYPE: &str = "project";
/// `UserFavorite.entity_type` of a page favourite.
const FAVORITE_ENTITY_TYPE: &str = "page";

/// `ROLE.ADMIN` / `ROLE.MEMBER`: the roles that may write pages.
const ROLE_ADMIN: i16 = 20;
const ROLE_MEMBER: i16 = 15;

/// `_subtree_ids`: the page plus every live descendant (`UNION`, so a
/// parent cycle terminates). The root itself is not liveness-filtered —
/// the caller already resolved it as a visible, live page.
pub const SUBTREE_SQL: &str = "WITH RECURSIVE descendants AS (SELECT id FROM pages WHERE id = $1 UNION SELECT pages.id FROM pages JOIN descendants ON pages.parent_id = descendants.id WHERE pages.deleted_at IS NULL) SELECT id FROM descendants";

/// Why a move is refused. Each driver renders it in its own envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveRefusal {
    /// Caller is not an active admin/member of the source project (403).
    NotSourceMember,
    /// Caller is not an active admin/member of the target project (403).
    NoTargetWriteAccess,
    /// Page locked (400).
    Locked,
}

/// Message of the locked-page refusal (`{"error": ...}`).
pub const LOCKED_MESSAGE: &str = "Page is locked";

/// One move request, after the driver's gate and page lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageMove {
    /// The page, already resolved as visible in the source project.
    pub page_id: Uuid,
    /// `page.workspace_id`.
    pub workspace_id: Uuid,
    /// The URL project (after the identifier rewrite).
    pub source_project_id: Uuid,
    /// The resolved, live, unarchived target project (never the source).
    pub target_project_id: Uuid,
}

/// The membership re-check, the lock check and the writes, in one
/// transaction. Answers the target project id, or the first refusal
/// (nothing written then). The driver has already refused a same-project,
/// cross-workspace, missing or archived target.
///
/// The actor is `ctx.actor.user_id`; `now` is the single write stamp
/// (`timezone.now()`, microsecond precision).
pub async fn move_to_project(
    ctx: &WriteCtx,
    txn: &mut WriteTxn,
    input: PageMove,
    now: DateTime<Utc>,
) -> Result<Result<Uuid, MoveRefusal>, DomainError> {
    let actor = ctx.actor.user_id;
    let db = txn.connection();
    let PageMove {
        page_id,
        workspace_id,
        source_project_id,
        target_project_id,
    } = input;

    let writers = [ROLE_ADMIN, ROLE_MEMBER];
    if !is_member(&db, source_project_id, actor, &writers).await? {
        return Ok(Err(MoveRefusal::NotSourceMember));
    }
    if !is_member(&db, target_project_id, actor, &writers).await? {
        return Ok(Err(MoveRefusal::NoTargetWriteAccess));
    }
    // The row lock also serialises concurrent moves of the same page.
    let current = pages::Entity::find_by_id(page_id)
        .filter(pages::Column::DeletedAt.is_null())
        .lock_exclusive()
        .one(&db)
        .await?
        .ok_or_else(|| DomainError::Db(sea_orm::DbErr::RecordNotFound("pages".to_owned())))?;
    if current.is_locked {
        return Ok(Err(MoveRefusal::Locked));
    }

    let stamp: sea_orm::prelude::DateTimeWithTimeZone = now.into();
    let subtree: Vec<Uuid> = db
        // raw-sql: SeaORM 1.1 / sea-query 0.32 has no recursive-CTE query builder; the subtree read is a single read-only statement (see module docs).
        .query_all(Statement::from_sql_and_values(
            DbBackend::Postgres,
            SUBTREE_SQL,
            [page_id.into()],
        ))
        .await?
        .iter()
        .map(|row| row.try_get::<Uuid>("", "id"))
        .collect::<Result<_, _>>()?;

    let live_links = |project: Uuid, ids: Vec<Uuid>| {
        project_pages::Entity::find()
            .filter(project_pages::Column::ProjectId.eq(project))
            .filter(project_pages::Column::PageId.is_in(ids))
            .filter(project_pages::Column::DeletedAt.is_null())
    };
    let moved: Vec<Uuid> = live_links(source_project_id, subtree.clone())
        .all(&db)
        .await?
        .into_iter()
        .map(|link| link.page_id)
        .collect();
    let already_in_target: Vec<Uuid> = live_links(target_project_id, moved.clone())
        .all(&db)
        .await?
        .into_iter()
        .map(|link| link.page_id)
        .collect();

    // A page already linked to the target keeps that link; its source link
    // is soft-deleted instead of relinked (one live link per pair).
    if !already_in_target.is_empty() {
        project_pages::Entity::update_many()
            .col_expr(project_pages::Column::DeletedAt, Expr::value(stamp))
            .filter(project_pages::Column::ProjectId.eq(source_project_id))
            .filter(project_pages::Column::PageId.is_in(already_in_target))
            .filter(project_pages::Column::DeletedAt.is_null())
            .exec(&db)
            .await?;
    }
    project_pages::Entity::update_many()
        .col_expr(
            project_pages::Column::ProjectId,
            Expr::value(target_project_id),
        )
        .col_expr(project_pages::Column::UpdatedAt, Expr::value(stamp))
        .col_expr(project_pages::Column::UpdatedById, Expr::value(actor))
        .filter(project_pages::Column::ProjectId.eq(source_project_id))
        .filter(project_pages::Column::PageId.is_in(moved.clone()))
        .filter(project_pages::Column::DeletedAt.is_null())
        .exec(&db)
        .await?;

    pages::Entity::update_many()
        .col_expr(
            pages::Column::MovedToProject,
            Expr::value(target_project_id),
        )
        .col_expr(pages::Column::UpdatedAt, Expr::value(stamp))
        .col_expr(pages::Column::UpdatedById, Expr::value(actor))
        .filter(pages::Column::Id.is_in(moved.clone()))
        .filter(pages::Column::DeletedAt.is_null())
        .exec(&db)
        .await?;
    // A page moved on its own leaves its parent behind (a parent must be in
    // the same project). Only `parent_id` is written; children keep theirs.
    if current.parent_id.is_some() {
        pages::Entity::update_many()
            .col_expr(pages::Column::ParentId, Expr::value(Option::<Uuid>::None))
            .filter(pages::Column::Id.eq(page_id))
            .filter(pages::Column::DeletedAt.is_null())
            .exec(&db)
            .await?;
    }

    // Queryset `.delete()` on the soft-delete manager: `deleted_at` only.
    user_favorites::Entity::update_many()
        .col_expr(user_favorites::Column::DeletedAt, Expr::value(stamp))
        .filter(user_favorites::Column::EntityType.eq(FAVORITE_ENTITY_TYPE))
        .filter(user_favorites::Column::EntityIdentifier.is_in(moved))
        .filter(user_favorites::Column::ProjectId.eq(source_project_id))
        .filter(user_favorites::Column::WorkspaceId.eq(workspace_id))
        .filter(user_favorites::Column::DeletedAt.is_null())
        .exec(&db)
        .await?;

    // `PageLog(...).save(created_by_id=user.id)`: `updated_by` stays NULL.
    page_logs::ActiveModel {
        id: ActiveValue::Set(Uuid::new_v4()),
        created_at: ActiveValue::Set(stamp),
        updated_at: ActiveValue::Set(stamp),
        created_by_id: ActiveValue::Set(Some(actor)),
        updated_by_id: ActiveValue::Set(None),
        deleted_at: ActiveValue::Set(None),
        transaction: ActiveValue::Set(Uuid::new_v4()),
        page_id: ActiveValue::Set(page_id),
        entity_identifier: ActiveValue::Set(Some(target_project_id)),
        entity_name: ActiveValue::Set(MOVE_LOG_ENTITY_NAME.to_owned()),
        entity_type: ActiveValue::Set(Some(MOVE_LOG_ENTITY_TYPE.to_owned())),
        workspace_id: ActiveValue::Set(workspace_id),
    }
    .insert(&db)
    .await?;

    Ok(Ok(target_project_id))
}

/// An active, live `project_members` row with one of `roles`.
async fn is_member<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    user_id: Uuid,
    roles: &[i16],
) -> Result<bool, DomainError> {
    let row = project_members::Entity::find()
        .filter(project_members::Column::ProjectId.eq(project_id))
        .filter(project_members::Column::MemberId.eq(user_id))
        .filter(project_members::Column::IsActive.eq(true))
        .filter(project_members::Column::DeletedAt.is_null())
        .filter(project_members::Column::Role.is_in(roles.iter().copied()))
        .one(db)
        .await?;
    Ok(row.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtree_sql_unions_live_descendants() {
        assert!(SUBTREE_SQL.contains(" UNION SELECT "));
        assert!(!SUBTREE_SQL.contains("UNION ALL"));
        assert!(SUBTREE_SQL.contains("WHERE pages.deleted_at IS NULL"));
    }
}

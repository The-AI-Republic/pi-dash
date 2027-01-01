//! Read-side probes shared by the issue-get frontends: project lookup by
//! identifier, the `is_intake` / `is_epic` / `is_synced` flags of the web
//! identifier renderers, and the type lookup they need.
//!
//! Each probe is one small statement, matching the SQL the frontends ran
//! before the read moved behind the shared operation.

use sea_orm::sea_query::{Alias, Expr, Func, Order};
use sea_orm::{
    ColumnTrait, ConnectionTrait, EntityTrait, JoinType, QueryFilter, QueryOrder, QuerySelect,
    RelationTrait,
};
use sqlx::PgPool;
use uuid::Uuid;

use pidash_db::entity::{intake_issues, issue_types, projects, workspaces};

use super::{DbError, Error};

/// How a project identifier is compared to the stored `projects.identifier`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentifierMatch {
    /// Exact, case-sensitive equality (the v1 work-items lookup).
    Exact,
    /// Case-insensitive equality (the web identifier lookup's
    /// `identifier__iexact`, which compares `UPPER(identifier::text)`).
    IgnoreCase,
}

/// Resolve the live project with `identifier` in the workspace `slug`.
///
/// Mirrors the web identifier project gate: live project rows only, newest
/// first, first match. `None` when no row matches.
pub async fn find_project_by_identifier(
    pool: &PgPool,
    workspace_slug: &str,
    identifier: &str,
    match_mode: IdentifierMatch,
) -> Result<Option<Uuid>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    find_project_by_identifier_on(&db, workspace_slug, identifier, match_mode).await
}

/// [`find_project_by_identifier`] on a caller-supplied connection.
pub async fn find_project_by_identifier_on<C: ConnectionTrait>(
    db: &C,
    workspace_slug: &str,
    identifier: &str,
    match_mode: IdentifierMatch,
) -> Result<Option<Uuid>, Error> {
    let mut query = projects::Entity::find()
        .select_only()
        .column(projects::Column::Id)
        .join(JoinType::InnerJoin, projects::Relation::Workspaces.def())
        .filter(projects::Column::DeletedAt.is_null())
        .filter(workspaces::Column::Slug.eq(workspace_slug));
    query = match match_mode {
        IdentifierMatch::Exact => {
            query.filter(projects::Column::Identifier.eq(identifier.to_owned()))
        }
        IdentifierMatch::IgnoreCase => query.filter(
            Expr::expr(Func::upper(
                Expr::col((projects::Entity, projects::Column::Identifier))
                    .cast_as(Alias::new("text")),
            ))
            .eq(Func::upper(Expr::val(identifier.to_owned()))),
        ),
    };
    query
        .order_by(projects::Column::CreatedAt, Order::Desc)
        .limit(1)
        .into_tuple::<Uuid>()
        .one(db)
        .await
        .map_err(|error| Error::Db(DbError::from_orm("find-project-by-identifier", error)))
}

/// Whether the issue has a pending (`-2`) or snoozed (`0`) live intake row
/// in its project and workspace (the identifier `is_intake` probe).
pub async fn issue_is_intake(
    pool: &PgPool,
    workspace_slug: &str,
    project_id: Uuid,
    issue_id: Uuid,
) -> Result<bool, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    issue_is_intake_on(&db, workspace_slug, project_id, issue_id).await
}

/// [`issue_is_intake`] on a caller-supplied connection.
pub async fn issue_is_intake_on<C: ConnectionTrait>(
    db: &C,
    workspace_slug: &str,
    project_id: Uuid,
    issue_id: Uuid,
) -> Result<bool, Error> {
    let hit: Option<Uuid> = intake_issues::Entity::find()
        .select_only()
        .column(intake_issues::Column::Id)
        .join(
            JoinType::InnerJoin,
            intake_issues::Relation::Workspaces.def(),
        )
        .filter(intake_issues::Column::DeletedAt.is_null())
        .filter(intake_issues::Column::IssueId.eq(issue_id))
        .filter(intake_issues::Column::ProjectId.eq(project_id))
        .filter(intake_issues::Column::Status.is_in([-2, 0]))
        .filter(workspaces::Column::Slug.eq(workspace_slug))
        .limit(1)
        .into_tuple::<Uuid>()
        .one(db)
        .await
        .map_err(|error| Error::Db(DbError::from_orm("issue-is-intake", error)))?;
    Ok(hit.is_some())
}

/// `IssueType.is_epic` by id; `None` when the type row is missing.
pub async fn issue_type_is_epic(pool: &PgPool, type_id: Uuid) -> Result<Option<bool>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    issue_type_is_epic_on(&db, type_id).await
}

/// [`issue_type_is_epic`] on a caller-supplied connection.
pub async fn issue_type_is_epic_on<C: ConnectionTrait>(
    db: &C,
    type_id: Uuid,
) -> Result<Option<bool>, Error> {
    issue_types::Entity::find()
        .select_only()
        .column(issue_types::Column::IsEpic)
        .filter(issue_types::Column::Id.eq(type_id))
        .into_tuple::<bool>()
        .one(db)
        .await
        .map_err(|error| Error::Db(DbError::from_orm("issue-type-is-epic", error)))
}

/// Whether a live git sync row exists for the issue.
pub async fn issue_git_synced(pool: &PgPool, issue_id: Uuid) -> Result<bool, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    crate::app_issues::serializers_engage::git_issue_synced(&db, issue_id)
        .await
        .map_err(|error| Error::Db(DbError::from_orm("issue-git-synced", error)))
}

/// `_issue_is_actively_synced` with a live probe: false without a source,
/// otherwise whether git syncs cover the issue.
///
/// The caller reads `external_source` from the loaded issue; both frontends
/// that render `is_synced` (lite and full identifier) use this same answer.
pub async fn issue_synced(
    pool: &PgPool,
    issue_id: Uuid,
    external_source: Option<&str>,
) -> Result<bool, Error> {
    let Some(source) = external_source else {
        return Ok(false);
    };
    if source.is_empty() {
        return Ok(false);
    }
    let git_hit = issue_git_synced(pool, issue_id).await?;
    Ok(
        crate::app_issues::serializers_engage::issue_is_actively_synced(Some(source), None, || {
            git_hit
        }),
    )
}
